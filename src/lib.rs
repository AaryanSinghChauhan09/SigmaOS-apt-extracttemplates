//! SigmaOS-apt-extracttemplates — faithful port of apt 2.8.x
//! `apt-extracttemplates(1)` (`cmdline/apt-extracttemplates.cc`).
//!
//! Extracts `control`/`config`/`templates` members from Debian binary
//! packages (`.deb`), filters them through the installed `debconf`
//! version's dependency requirements, writes the payloads to temporary
//! files and prints `<package> <installed-version> <template> <config>`
//! lines for `debconf(1)`.
//!
//! Covered reference semantics:
//! - `debDebFile` ar-archive member checks (`debian-binary`,
//!   `control.tar*`, `data.tar*`) and their exact diagnostics
//! - `ARArchive::LoadHeaders` (`!<arch>\n` magic, `#1/` long names,
//!   odd-size padding, last-member-wins lookup)
//! - `ExtractTarmember` compressor resolution over
//!   `APT::Compressor::*` config (`.zst`, `.lz4`, `.gz`, `.xz`, `.bz2`,
//!   `.lzma` order) and `ExtractTar::Go` tar parsing (checksum, base-256
//!   fields, GNU long names, `./` stripping, unknown-type warnings)
//! - `DebFile::ParseInfo` deb822 stanza scan, `Depends`/`Pre-Depends`
//!   `debconf` dependency extraction (`debListParser::ParseDepends`
//!   with strip-multi-arch) and `debVS::CheckDep` version comparison
//! - `pkgCache`-equivalent installed-version lookup from
//!   `Dir::State::status` (Status 3rd word not `not-installed` /
//!   `config-files`, `Architecture: all` → native arch)
//! - `GetTempFile`/`GetTempDir` (`TMPDIR` validation, `<pkg>.XXXXXX`
//!   mkstemp naming)

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod config;
pub mod defaults;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;

use config::Config;

// ---------------------------------------------------------------------------
// Diagnostics (GlobalError port): ordered E:/W:/N:/D: messages
// ---------------------------------------------------------------------------

/// Diagnostic severity, mirroring `GlobalError::MsgType` ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// `D:` debug message.
    Debug = 0,
    /// `N:` notice.
    Notice = 10,
    /// `W:` warning.
    Warning = 20,
    /// `E:` error — sets the pending-error flag (exit 100).
    Error = 30,
    /// `F:` fatal error.
    Fatal = 40,
}

impl Level {
    fn tag(self) -> char {
        match self {
            Level::Debug => 'D',
            Level::Notice => 'N',
            Level::Warning => 'W',
            Level::Error | Level::Fatal => 'E',
        }
    }
}

/// Ordered diagnostic sink; `dump` renders like `DumpErrors`.
/// Interior mutability mirrors `GlobalError`'s global sink so `&Diags`
/// can be shared like the reference's `_error`.
#[derive(Debug, Default)]
pub struct Diags {
    msgs: std::cell::RefCell<Vec<(Level, String)>>,
    pending_error: std::cell::Cell<bool>,
}

impl Diags {
    /// Create an empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&self, level: Level, msg: String) {
        if level >= Level::Error {
            self.pending_error.set(true);
        }
        self.msgs.borrow_mut().push((level, msg));
    }

    /// `E:` diagnostic (also marks pending error).
    pub fn error(&self, msg: impl Into<String>) {
        self.push(Level::Error, msg.into());
    }

    /// `W:` warning.
    pub fn warning(&self, msg: impl Into<String>) {
        self.push(Level::Warning, msg.into());
    }

    /// `N:` notice.
    pub fn notice(&self, msg: impl Into<String>) {
        self.push(Level::Notice, msg.into());
    }

    /// `D:` debug message.
    pub fn debug(&self, msg: impl Into<String>) {
        self.push(Level::Debug, msg.into());
    }

    /// Whether an `E:`/`F:` diagnostic was recorded (PendingFlag —
    /// stays set until the final `DumpErrors`, matching the reference).
    pub fn has_error(&self) -> bool {
        self.pending_error.get()
    }

    /// Render messages at or above `threshold` to `out`, like
    /// `DumpErrors`: `X: msg` lines with `   ` continuation indent.
    /// Does not clear state (the reference's Discard happens after).
    pub fn dump(&self, out: &mut dyn std::io::Write, threshold: Level) {
        for (lvl, text) in self.msgs.borrow().iter() {
            if *lvl < threshold {
                continue;
            }
            let _ = writeln!(out, "{}: {}", lvl.tag(), indent_continuation(text));
        }
    }
}

fn indent_continuation(text: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
            out.push_str("   ");
        }
        out.push_str(line);
    }
    out
}

// ---------------------------------------------------------------------------
// errno-style diagnostic helpers
// ---------------------------------------------------------------------------

fn errno_of(e: &std::io::Error) -> i32 {
    e.raw_os_error().unwrap_or(0)
}

fn errno_text(e: &std::io::Error) -> String {
    // Rust's Display appends " (os error N)"; strerror(3) does not.
    let msg = e.to_string();
    if let Some(p) = msg.rfind(" (os error ") {
        if msg.ends_with(')') {
            return msg[..p].to_string();
        }
    }
    msg
}

/// `<desc> - <func> (<errno>: <strerror>)` like `GlobalError::InsertErrno`.
fn errno_msg(desc: &str, func: &str, e: &std::io::Error) -> String {
    format!("{} - {} ({}: {})", desc, func, errno_of(e), errno_text(e))
}

// ---------------------------------------------------------------------------
// deb822 stanza parsing (pkgTagSection subset)
// ---------------------------------------------------------------------------

/// One parsed stanza: ordered fields, last occurrence wins per tag
/// (case-insensitive), values keep interior newlines.
#[derive(Debug, Default)]
pub struct Stanza {
    fields: Vec<(String, String)>,
}

impl Stanza {
    /// First stanza in `text` parsed like `pkgTagSection::Scan`.
    /// Returns `None` when no record terminator/fields exist.
    pub fn first(text: &[u8]) -> Option<Stanza> {
        // Find the first record: fields until a blank line.
        let mut fields: Vec<(String, String)> = Vec::new();
        let mut pos = 0usize;
        let n = text.len();
        // Skip leading blank lines / CR.
        while pos < n {
            let line_end = find_lf(text, pos);
            let line = &text[pos..line_end];
            if line
                .iter()
                .all(|&b| b == b'\r' || b == b'\n' || b == b' ' || b == b'\t')
            {
                pos = next_line(text, line_end);
                continue;
            }
            break;
        }
        while pos < n {
            let line_end = find_lf(text, pos);
            let mut line = &text[pos..line_end];
            // strip trailing \r\n
            while line.last() == Some(&b'\n') || line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            if line.is_empty() {
                break; // blank line ends the record
            }
            if line[0] == b' ' || line[0] == b'\t' {
                // continuation of previous field value
                if let Some(idx) = fields.len().checked_sub(1) {
                    fields[idx].1.push('\n');
                    fields[idx].1.push_str(&String::from_utf8_lossy(line));
                }
            } else {
                // new field: Tag: value — find ':'
                let colon = line.iter().position(|&b| b == b':');
                let Some(colon) = colon else {
                    // no colon: Scan() fails -> treat whole buffer as failed
                    return None;
                };
                // tag = up to colon, trailing whitespace trimmed
                let mut tag_end = colon;
                while tag_end > 0
                    && (text[pos + tag_end - 1] == b' ' || text[pos + tag_end - 1] == b'\t')
                {
                    tag_end -= 1;
                }
                let tag = String::from_utf8_lossy(&line[..tag_end]).to_string();
                // value starts after colon, skipping spaces/tabs (not \n)
                let mut vstart = colon + 1;
                while vstart < line.len() && (line[vstart] == b' ' || line[vstart] == b'\t') {
                    vstart += 1;
                }
                let value = String::from_utf8_lossy(&line[vstart..]).to_string();
                fields.push((tag, value));
            }
            pos = next_line(text, line_end);
        }
        if fields.is_empty() {
            return None;
        }
        Some(Stanza { fields })
    }

    /// Field lookup, last occurrence wins, case-insensitive tag.
    pub fn find(&self, tag: &str) -> Option<&str> {
        self.fields
            .iter()
            .rev()
            .find(|(t, _)| t.eq_ignore_ascii_case(tag))
            .map(|(_, v)| v.as_str())
    }
}

fn find_lf(text: &[u8], pos: usize) -> usize {
    text[pos..]
        .iter()
        .position(|&b| b == b'\n')
        .map(|i| pos + i)
        .unwrap_or(text.len())
}

fn next_line(text: &[u8], line_end: usize) -> usize {
    if line_end >= text.len() {
        text.len()
    } else {
        line_end + 1
    }
}

// ---------------------------------------------------------------------------
// ar archive parsing (ARArchive port)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ArMember {
    name: String,
    start: u64,
    size: u64,
}

fn str_to_num(s: &[u8], base: u32) -> Option<u64> {
    // strtoull semantics on the NUL-terminated field copy: embedded
    // NULs terminate the string; skip leading spaces; "-" fails; stop
    // at first invalid char; all-spaces/NUL => 0.
    let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
    let s = &s[..end];
    let mut i = 0;
    while i < s.len() && s[i] == b' ' {
        i += 1;
    }
    if i >= s.len() {
        return Some(0);
    }
    if s[i] == b'-' {
        return None;
    }
    if s[i] == b'+' {
        i += 1;
    }
    let mut val: u64 = 0;
    let mut any = false;
    while i < s.len() {
        let d = (s[i] as char).to_digit(base);
        match d {
            Some(d) => {
                val = val.checked_mul(base as u64)?.checked_add(d as u64)?;
                any = true;
                i += 1;
            }
            None => break,
        }
    }
    if !any {
        return None;
    }
    Some(val)
}

/// Parse an ar archive; returns members in file order with data offsets.
/// Errors mirror `ARArchive::LoadHeaders` diagnostics.
fn ar_members(data: &[u8], diags: &Diags) -> (Vec<ArMember>, bool) {
    // Members parsed before a failure stay in the list (LoadHeaders
    // returns false but List retains what was prepended).
    let mut members = Vec::new();
    if data.len() < 8 {
        // 8-byte magic read fails: silent false, no diagnostic.
        return (members, false);
    }
    if &data[..8] != b"!<arch>\n" {
        diags.error("Invalid archive signature");
        return (members, false);
    }
    let mut pos = 8usize;
    let left_total = data.len() as i64 - 8;
    let mut left = left_total;
    while left > 0 {
        if pos + 60 > data.len() {
            diags.error("Error reading archive member header");
            return (members, false);
        }
        let head = &data[pos..pos + 60];
        pos += 60;
        left -= 60;
        let name_raw = &head[0..16];
        let mtime = str_to_num(&head[16..28], 10);
        let uid = str_to_num(&head[28..34], 10);
        let gid = str_to_num(&head[34..40], 10);
        let mode = str_to_num(&head[40..48], 8);
        let size = str_to_num(&head[48..58], 10);
        let (mtime, uid, gid, mode, size) = match (mtime, uid, gid, mode, size) {
            (Some(a), Some(b), Some(c), Some(d), Some(e)) => (a, b, c, d, e),
            _ => {
                diags.error("Invalid archive member header");
                return (members, false);
            }
        };
        let _ = (mtime, uid, gid, mode);
        if left < 0 || (size as i64) > left {
            diags.error("Invalid archive member header");
            return (members, false);
        }
        let name: String;
        let mut data_size = size;
        if name_raw.starts_with(b"#1/") {
            let len = match str_to_num(&name_raw[3..], 10) {
                Some(l) if l < 300 => l as usize,
                _ => {
                    diags.error("Invalid archive member header");
                    return (members, false);
                }
            };
            if (len as u64) > data_size {
                diags.error("Invalid archive member header");
                return (members, false);
            }
            if pos + len > data.len() {
                // File.Read(S, Len) fails -> silent false.
                return (members, false);
            }
            name = String::from_utf8_lossy(&data[pos..pos + len]).into_owned();
            pos += len;
            data_size -= len as u64;
            left -= len as i64;
        } else {
            // Strip trailing ' ' and '/' from the 16-byte field; all
            // space/slash names are invalid.
            let mut end = 15usize;
            loop {
                if name_raw[end] != b' ' && name_raw[end] != b'/' {
                    break;
                }
                if end == 0 {
                    diags.error("Invalid archive member header");
                    return (members, false);
                }
                end -= 1;
            }
            name = String::from_utf8_lossy(&name_raw[..=end]).into_owned();
        }
        // Account for the AR header alignment.
        let skip = data_size % 2;
        // Add it to the list (prepended -> later FindMember wins, which
        // our reversed ar_find reproduces).
        members.push(ArMember {
            name,
            start: pos as u64,
            size: data_size,
        });
        if pos + data_size as usize + skip as usize > data.len() {
            // File.Skip fails -> silent false.
            return (members, false);
        }
        if left < (data_size + skip) as i64 {
            diags.error("Archive is too short");
            return (members, false);
        }
        pos += data_size as usize + skip as usize;
        left -= (data_size + skip) as i64;
    }
    if left != 0 {
        diags.error("Failed to read the archive headers");
        return (members, false);
    }
    (members, true)
}

/// `ARArchive::FindMember` — members were prepended, so the LAST
/// occurrence in file order wins.
fn ar_find<'a>(members: &'a [ArMember], name: &str) -> Option<&'a ArMember> {
    members.iter().rev().find(|m| m.name == name)
}

// ---------------------------------------------------------------------------
// tar parsing (ExtractTar::Go port)
// ---------------------------------------------------------------------------

const APT_LONGNAME_LIMIT: u64 = 1_048_576;
const APT_FILESIZE_LIMIT: u64 = 1 << 37;

fn base256_to_num(s: &[u8]) -> Option<u64> {
    if s.is_empty() || (s[0] & 0x80) == 0 {
        return None;
    }
    let mut res: u64 = (s[0] & 0x7f) as u64;
    for &b in &s[1..] {
        res = (res << 8) | b as u64;
    }
    Some(res)
}

/// Parse a tar stream; for each regular-file-looking entry invoke
/// `on_item(name, data)`. Mirrors `ExtractTar::Go` control flow for the
/// item types `DebFile::DoItem` cares about; unknown typeflags warn.
/// `ExtractTar::Go` — walk a tar stream. `on_item(name, data)` mirrors
/// `DebFile::DoItem`/`Process`: called for every known-typeflag member
/// (data may be empty for non-regular types, matching the reference's
/// size-driven Process calls). Long name/link state persists across
/// exactly one following item; unknown typeflags warn and skip data.
/// Truncated reads fail silently like `InFd.Read(...) == false`.
fn tar_extract(data: &[u8], diags: &Diags, mut on_item: impl FnMut(&str, &[u8])) -> Result<(), ()> {
    let mut pos = 0usize;
    let mut last_long_name = String::new();
    let mut last_long_link: Option<String> = None;
    while pos + 512 <= data.len() {
        let block = &data[pos..pos + 512];
        pos += 512;
        // Checksum: blank the field with spaces, sum the whole block.
        let stored = match str_to_num(&block[148..156], 8) {
            Some(v) => v,
            None => {
                diags.error("Corrupted archive");
                return Err(());
            }
        };
        let mut newsum: u64 = 0;
        for (i, &b) in block.iter().enumerate() {
            newsum += if (148..156).contains(&i) { b' ' } else { b } as u64;
        }
        // NewSum == ' '*8 means an all-zero block -> Done().
        if newsum == b' ' as u64 * 8 {
            return Ok(());
        }
        if newsum != stored {
            diags.error("Tar checksum failed, archive corrupted");
            return Err(());
        }
        // Numeric fields: Mode/Major/Minor are octal-only StrToNum;
        // UID/GID/Size/MTime try base256 first, then octal.
        let mode = str_to_num(&block[100..108], 8);
        let uid = num_field(&block[108..116]);
        let gid = num_field(&block[116..124]);
        let size = num_field(&block[124..136]);
        let mtime = num_field(&block[136..148]);
        let major = str_to_num(&block[329..337], 8);
        let minor = str_to_num(&block[337..345], 8);
        let (mode, uid, gid, size, mtime, major, minor) =
            match (mode, uid, gid, size, mtime, major, minor) {
                (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f), Some(g)) => {
                    (a, b, c, d, e, f, g)
                }
                _ => {
                    diags.error("Corrupted archive");
                    return Err(());
                }
            };
        let _ = (mode, uid, gid, mtime, major, minor);
        if size > APT_FILESIZE_LIMIT {
            diags.error(format!(
                "Tar member too large: {} > {} bytes",
                size, APT_FILESIZE_LIMIT
            ));
            return Err(());
        }
        // Name / link target.
        let raw_name = if !last_long_name.is_empty() {
            last_long_name.clone()
        } else {
            cstr(&block[0..100]).to_string()
        };
        let name = if raw_name.starts_with("./") && raw_name.len() > 2 {
            &raw_name[2..]
        } else {
            raw_name.as_str()
        };
        let _link = last_long_link
            .clone()
            .unwrap_or_else(|| cstr(&block[157..257]).to_string());
        let typeflag = block[156];
        let data_len = size as usize;
        let padded = data_len.div_ceil(512) * 512;
        let avail = data.len().saturating_sub(pos);
        let member_data: &[u8] = if avail >= padded {
            &data[pos..pos + data_len]
        } else {
            // InFd.Read of the padded member body fails -> silent false.
            return Err(());
        };
        pos += padded;
        match typeflag {
            0 | b'0' | b'1' | b'2' | b'3' | b'4' | b'5' | b'6' => {
                // Known member types: DoItem matches by name; non-file
                // types still deliver `size` bytes through Process when
                // the name matches control/config/templates.
                on_item(name, member_data);
            }
            b'L' | b'K' => {
                // GNU long name/link: read ceil(size/512) blocks; the
                // reference appends full 512-byte blocks and relies on
                // NUL termination, equivalent to our size-bounded slice
                // truncated at the first NUL.
                if size > APT_LONGNAME_LIMIT {
                    diags.error(format!(
                        "Long name to large: {} bytes > {} bytes",
                        size, APT_LONGNAME_LIMIT
                    ));
                    return Err(());
                }
                let mut s = String::from_utf8_lossy(member_data).into_owned();
                if let Some(z) = s.find('\0') {
                    s.truncate(z);
                }
                if typeflag == b'L' {
                    last_long_name = s;
                } else {
                    last_long_link = Some(s);
                }
                // `continue` in the reference: long-name state persists
                // and is NOT cleared this iteration.
                continue;
            }
            _ => {
                diags.warning(format!("Unknown TAR header type {}", typeflag));
            }
        }
        last_long_name.clear();
        last_long_link = None;
    }
    Ok(())
}

fn cstr(field: &[u8]) -> &str {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    std::str::from_utf8(&field[..end]).unwrap_or("")
}

fn num_field(field: &[u8]) -> Option<u64> {
    // Base256ToNum first, then StrToNum octal (tar numeric fields).
    if let Some(v) = base256_to_num(field) {
        return Some(v);
    }
    str_to_num(field, 8)
}

// ---------------------------------------------------------------------------
// Decompression (APT::Compressor resolution + in-process decoders)
// ---------------------------------------------------------------------------

/// `getCompressors()` reduced to (name, extension) pairs in list order:
/// the six builtins plus `APT::Compressor`-configured extras. Extension
/// defaults live in `APT::Compressor::<name>::Extension` config.
fn compressor_list(cfg: &Config) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let builtins: [(&str, &str); 7] = [
        (".", ""),
        ("zstd", ".zst"),
        ("lz4", ".lz4"),
        ("gzip", ".gz"),
        ("xz", ".xz"),
        ("bzip2", ".bz2"),
        ("lzma", ".lzma"),
    ];
    for (name, default_ext) in builtins {
        let ext = if name == "." {
            String::new()
        } else {
            cfg.find(&format!("APT::Compressor::{name}::Extension"), default_ext)
        };
        out.push((name.to_string(), ext));
    }
    // Config-defined extra compressors (`APT::Compressor::<c>` entries).
    for c in cfg.find_vector("APT::Compressor", "", true) {
        if c.is_empty() || builtins.iter().any(|(n, _)| *n == c) {
            continue;
        }
        let ext = cfg.find(
            &format!("APT::Compressor::{c}::Extension"),
            &format!(".{c}"),
        );
        out.push((c, ext));
    }
    out
}

/// `debDebFile::ExtractTarMember(,"control.tar")` member+compressor
/// resolution. Returns (member data offset range, compressor name).
fn locate_control_member<'a>(
    members: &'a [ArMember],
    cfg: &Config,
) -> Result<(&'a ArMember, String), String> {
    let compressors = compressor_list(cfg);
    // Literal "control.tar" first; a compressor applies only when the
    // member NAME itself ends with that compressor's extension.
    if let Some(m) = ar_find(members, "control.tar") {
        let compressor = compressors
            .iter()
            .find(|(_, ext)| !ext.is_empty() && "control.tar".ends_with(ext.as_str()))
            .map(|(n, _)| n.clone())
            .unwrap_or_default();
        return Ok((m, compressor));
    }
    for (name, ext) in &compressors {
        if ext.is_empty() {
            continue;
        }
        let cand = format!("control.tar{ext}");
        if let Some(m) = ar_find(members, &cand) {
            return Ok((m, name.clone()));
        }
    }
    // "Internal error, could not locate member control.tar{...}"
    let mut msg = String::from("control.tar{");
    for (_, ext) in &compressors {
        if !ext.is_empty() {
            msg.push_str(ext);
            msg.push(',');
        }
    }
    msg.push('}');
    Err(msg)
}

fn decompress(name: &str, data: &[u8], diags: &Diags) -> Option<Vec<u8>> {
    use std::io::Read;
    let result: Result<Vec<u8>, ()> = match name {
        "" | "." => Ok(data.to_vec()),
        "gzip" => {
            let mut d = flate2::read::GzDecoder::new(data);
            let mut out = Vec::new();
            d.read_to_end(&mut out).map(|_| out).map_err(|_| ())
        }
        "xz" => {
            let mut d = xz2::read::XzDecoder::new(data);
            let mut out = Vec::new();
            d.read_to_end(&mut out).map(|_| out).map_err(|_| ())
        }
        "lzma" => {
            let mut input = std::io::BufReader::new(data);
            let mut out = Vec::new();
            lzma_rs::lzma_decompress(&mut input, &mut out)
                .map(|_| out)
                .map_err(|_| ())
        }
        "bzip2" => {
            let mut d = bzip2::read::BzDecoder::new(data);
            let mut out = Vec::new();
            d.read_to_end(&mut out).map(|_| out).map_err(|_| ())
        }
        "lz4" => {
            let mut d = lz4_flex::frame::FrameDecoder::new(data);
            let mut out = Vec::new();
            d.read_to_end(&mut out).map(|_| out).map_err(|_| ())
        }
        "zstd" => match zstd::stream::read::Decoder::new(data) {
            Ok(mut d) => {
                let mut out = Vec::new();
                d.read_to_end(&mut out).map(|_| out).map_err(|_| ())
            }
            Err(_) => Err(()),
        },
        _ => {
            // Config-defined compressors decompress via an external
            // `APT::Compressor::<name>::Binary` program in the
            // reference; spawning arbitrary configured programs is out
            // of scope, so report a read failure.
            diags.error("Cannot find a configured compressor");
            return None;
        }
    };
    match result {
        Ok(v) => Some(v),
        Err(()) => {
            // Decompressor failure ~ PipedFileFd Read error; exact
            // text varies by backend (zlib "gzread", libzstd "ZSTD:",
            // external binary stderr).
            diags.error("Read error");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Dependency parsing (debListParser::ParseDepends port, defaults:
// ParseArchFlags=false, StripMultiArch=true, ParseRestrictionsList=false)
// ---------------------------------------------------------------------------

/// `depType` flag: no version constraint.
pub const DEP_NOOP: u32 = 0;
/// `depType` flag: `<=`.
pub const DEP_LESSEQ: u32 = 0x1;
/// `depType` flag: `>=`.
pub const DEP_GREATEREQ: u32 = 0x2;
/// `depType` flag: `<`.
pub const DEP_LESS: u32 = 0x3;
/// `depType` flag: `>`.
pub const DEP_GREATER: u32 = 0x4;
/// `depType` flag: `=`.
pub const DEP_EQUALS: u32 = 0x5;
/// `depType` flag: `!=`.
pub const DEP_NOTEQUALS: u32 = 0x6;
/// `depType` flag: `|` alternative separator.
pub const DEP_OR: u32 = 0x10;

#[derive(Debug, Default)]
struct Dep {
    package: String,
    version: String,
    op: u32,
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn convert_relation(s: &str, pos: &mut usize) -> u32 {
    let b = s.as_bytes()[*pos];
    match b {
        b'<' => {
            *pos += 1;
            if s.as_bytes().get(*pos) == Some(&b'=') {
                *pos += 1;
                DEP_LESSEQ
            } else if s.as_bytes().get(*pos) == Some(&b'<') {
                *pos += 1;
                DEP_LESS
            } else {
                DEP_LESSEQ
            }
        }
        b'>' => {
            *pos += 1;
            if s.as_bytes().get(*pos) == Some(&b'=') {
                *pos += 1;
                DEP_GREATEREQ
            } else if s.as_bytes().get(*pos) == Some(&b'>') {
                *pos += 1;
                DEP_GREATER
            } else {
                DEP_GREATEREQ
            }
        }
        b'=' => {
            *pos += 1;
            DEP_EQUALS
        }
        b'!' => {
            if s.as_bytes().get(*pos + 1) == Some(&b'=') {
                *pos += 2;
                DEP_NOTEQUALS
            } else {
                *pos += 1;
                DEP_EQUALS
            }
        }
        _ => DEP_EQUALS,
    }
}

/// `debListParser::ParseDepends` static form on a byte string.
/// Returns (dep, next_pos) or None on malformed input.
fn parse_depends(s: &str, mut i: usize, arch: &str) -> Option<(Dep, usize)> {
    let b = s.as_bytes();
    while i < b.len() && is_space(b[i]) {
        i += 1;
    }
    let start = i;
    while i < b.len()
        && !is_space(b[i])
        && b[i] != b'('
        && b[i] != b')'
        && b[i] != b','
        && b[i] != b'|'
        && b[i] != b'['
        && b[i] != b']'
        && b[i] != b'<'
        && b[i] != b'>'
    {
        i += 1;
    }
    if i < b.len() && b[i] == b')' {
        return None;
    }
    if i == start {
        return None;
    }
    let mut package = s[start..i].to_string();
    // StripMultiArch: drop :any, :native, :<arch>
    if let Some(colon) = package.rfind(':') {
        let suffix = &package[colon..];
        if suffix == ":any" || suffix == ":native" || &package[colon + 1..] == arch {
            package.truncate(colon);
        }
    }
    while i < b.len() && is_space(b[i]) {
        i += 1;
    }
    let mut version = String::new();
    let mut op = DEP_NOOP;
    if i < b.len() && b[i] == b'(' {
        i += 1;
        while i < b.len() && is_space(b[i]) {
            i += 1;
        }
        if i + 3 >= b.len() {
            return None;
        }
        op = convert_relation(s, &mut i);
        while i < b.len() && is_space(b[i]) {
            i += 1;
        }
        let vstart = i;
        let close = s[i..].find(')')? + i;
        if close == vstart {
            return None;
        }
        let mut vend = close;
        while vend > vstart && is_space(b[vend - 1]) {
            vend -= 1;
        }
        version = s[vstart..vend].to_string();
        i = close + 1;
    }
    while i < b.len() && is_space(b[i]) {
        i += 1;
    }
    let mut op_flag = op;
    if i < b.len() && b[i] == b'|' {
        op_flag |= DEP_OR;
    }
    if i >= b.len() || b[i] == b',' || b[i] == b'|' {
        if i < b.len() {
            i += 1;
            while i < b.len() && is_space(b[i]) {
                i += 1;
            }
        }
        return Some((
            Dep {
                package,
                version,
                op: op_flag,
            },
            i,
        ));
    }
    None
}

/// Iterate dependency alternatives in a field value; calls `f` for each
/// parsed dep. `f` returning false stops iteration early (like the
/// reference's `break` on `P == "debconf"`). Returns `Err(())` on
/// malformed input (`ParseDepends` returned 0 → ParseInfo fails) and
/// `Ok(stopped_early)` otherwise.
fn for_each_dep(field: &str, arch: &str, mut f: impl FnMut(&Dep) -> bool) -> Result<bool, ()> {
    let mut i = 0usize;
    loop {
        let Some((dep, next)) = parse_depends(field, i, arch) else {
            return Err(());
        };
        i = next;
        if !f(&dep) {
            return Ok(true);
        }
        if i >= field.len() {
            return Ok(false);
        }
    }
}

// ---------------------------------------------------------------------------
// Debian version comparison (debversion.cc port)
// ---------------------------------------------------------------------------

fn order(c: u8) -> i64 {
    if c.is_ascii_digit() {
        0
    } else if c.is_ascii_alphabetic() {
        c as i64
    } else if c == b'~' {
        -1
    } else if c != 0 {
        c as i64 + 256
    } else {
        0
    }
}

fn cmp_fragment(a: &[u8], b: &[u8]) -> i64 {
    let (mut lhs, mut rhs) = (0usize, 0usize);
    while lhs < a.len() && rhs < b.len() {
        let mut first_diff: i64 = 0;
        while lhs < a.len()
            && rhs < b.len()
            && !(a[lhs].is_ascii_digit() && b[rhs].is_ascii_digit())
        {
            let vc = order(a[lhs]);
            let rc = order(b[rhs]);
            if vc != rc {
                return vc - rc;
            }
            lhs += 1;
            rhs += 1;
        }
        while lhs < a.len() && a[lhs] == b'0' {
            lhs += 1;
        }
        while rhs < b.len() && b[rhs] == b'0' {
            rhs += 1;
        }
        while lhs < a.len() && rhs < b.len() && a[lhs].is_ascii_digit() && b[rhs].is_ascii_digit() {
            if first_diff == 0 {
                first_diff = a[lhs] as i64 - b[rhs] as i64;
            }
            lhs += 1;
            rhs += 1;
        }
        if lhs < a.len() && a[lhs].is_ascii_digit() {
            return 1;
        }
        if rhs < b.len() && b[rhs].is_ascii_digit() {
            return -1;
        }
        if first_diff != 0 {
            return first_diff;
        }
    }
    if lhs == a.len() && rhs == b.len() {
        return 0;
    }
    if lhs == a.len() {
        if rhs < b.len() && b[rhs] == b'~' {
            return 1;
        }
        return -1;
    }
    if rhs == b.len() {
        if lhs < a.len() && a[lhs] == b'~' {
            return -1;
        }
        return 1;
    }
    1
}

fn cmp_version(a: &str, b: &str) -> i64 {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    // epoch split at first ':'
    let (mut al, mut bl) = (ab.len(), bb.len());
    let ac = ab.iter().position(|&c| c == b':');
    let bc = bb.iter().position(|&c| c == b':');
    let (ae, be) = (ac.unwrap_or(ab.len()), bc.unwrap_or(bb.len()));
    let _ = (al, bl);
    al = ae;
    bl = be;
    // strip zero epoch
    let (mut as_, mut bs) = (0usize, 0usize);
    let (mut ae2, mut be2) = (al, bl);
    if ac.is_some() {
        while as_ < ae2 && ab[as_] == b'0' {
            as_ += 1;
        }
        if as_ == ae2 {
            as_ += 1;
            ae2 += 1;
        }
    } else {
        ae2 = 0;
    }
    if bc.is_some() {
        while bs < be2 && bb[bs] == b'0' {
            bs += 1;
        }
        if bs == be2 {
            bs += 1;
            be2 += 1;
        }
    } else {
        be2 = 0;
    }
    let res = cmp_fragment(&ab[as_..ae2], &bb[bs..be2]);
    if res != 0 {
        return res;
    }
    // skip ':'
    let (mut lhs, mut rhs) = (ae2, be2);
    if ac.is_some() {
        lhs += 1;
    }
    if bc.is_some() {
        rhs += 1;
    }
    let lhs_end = ab.len();
    let rhs_end = bb.len();
    // last '-' in upstream part
    let dlhs = ab[lhs..lhs_end]
        .iter()
        .rposition(|&c| c == b'-')
        .map(|i| lhs + i);
    let drhs = bb[rhs..rhs_end]
        .iter()
        .rposition(|&c| c == b'-')
        .map(|i| rhs + i);
    let (dl, dr) = (dlhs.unwrap_or(lhs_end), drhs.unwrap_or(rhs_end));
    let res = cmp_fragment(&ab[lhs..dl], &bb[rhs..dr]);
    if res != 0 {
        return res;
    }
    let lhas_rev = dlhs.is_some();
    let rhas_rev = drhs.is_some();
    let (dl2, dr2) = (
        if lhas_rev { dl + 1 } else { dl },
        if rhas_rev { dr + 1 } else { dr },
    );
    match (lhas_rev, rhas_rev) {
        (true, true) => cmp_fragment(&ab[dl2..lhs_end], &bb[dr2..rhs_end]),
        (true, false) => cmp_fragment(&ab[dl2..lhs_end], b"0"),
        (false, true) => cmp_fragment(b"0", &bb[dr2..rhs_end]),
        (false, false) => 0,
    }
}

/// `debVersioningSystem::CheckDep`.
pub fn check_dep(pkg_ver: &str, op: u32, dep_ver: &str) -> bool {
    if dep_ver.is_empty() {
        return true;
    }
    if pkg_ver.is_empty() {
        return false;
    }
    let op = op & 0x0f;
    let res = cmp_version(pkg_ver, dep_ver);
    match op {
        DEP_LESSEQ => res <= 0,
        DEP_GREATEREQ => res >= 0,
        DEP_LESS => res < 0,
        DEP_GREATER => res > 0,
        DEP_EQUALS => res == 0,
        DEP_NOTEQUALS => res != 0,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Status file / installed versions (pkgCache status subset)
// ---------------------------------------------------------------------------

/// Installed package versions from a dpkg status file.
/// Returns name -> version for stanzas whose `Status:` third word is
/// not `not-installed` or `config-files`. `Architecture: all` maps to
/// the native arch; the native-arch stanza wins on duplicates.
pub fn installed_versions(status_path: &str, native_arch: &str) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, (String, bool)> = BTreeMap::new(); // name -> (version, is_native)
    let Ok(data) = fs::read(status_path) else {
        return BTreeMap::new();
    };
    for stanza_bytes in split_stanzas(&data) {
        let Some(st) = Stanza::first(stanza_bytes) else {
            continue;
        };
        let Some(package) = st.find("Package") else {
            continue;
        };
        let Some(version) = st.find("Version") else {
            continue;
        };
        // Status: want flag status — third word decides CurrentState
        let installed = match st.find("Status") {
            Some(status) => {
                let words: Vec<&str> = status.split_whitespace().collect();
                if words.len() < 3 {
                    false
                } else {
                    !matches!(words[2], "not-installed" | "config-files")
                }
            }
            None => false,
        };
        if !installed {
            continue;
        }
        let arch = st.find("Architecture").unwrap_or("");
        let is_native = arch == "all" || arch == native_arch || arch.is_empty();
        let name = package.to_string();
        match out.get(&name) {
            Some((_, true)) => {}
            _ => {
                out.insert(name, (version.to_string(), is_native));
            }
        }
    }
    out.into_iter().map(|(k, (v, _))| (k, v)).collect()
}

fn split_stanzas(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < data.len() {
        if data[i] == b'\n' {
            // blank line = two consecutive newlines (allow \r)
            let mut j = i + 1;
            if j < data.len() && data[j] == b'\r' {
                j += 1;
            }
            if j < data.len() && data[j] == b'\n' {
                out.push(&data[start..i]);
                i = j + 1;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    if start < data.len() {
        out.push(&data[start..]);
    }
    out
}

// ---------------------------------------------------------------------------
// Temp files (GetTempDir / GetTempFile port)
// ---------------------------------------------------------------------------

/// `GetTempDir()`: TMPDIR if set, non-empty, an existing directory the
/// user can rwx; otherwise "/tmp". `APT::ExtractTemplates::TempDir`
/// replaces TMPDIR (the reference `setenv`s it in `Go()`).
pub fn temp_dir(cfg: &Config) -> String {
    let configured = cfg.find("APT::ExtractTemplates::TempDir", "");
    let tmp = if !configured.is_empty() {
        configured
    } else {
        std::env::var("TMPDIR").unwrap_or_default()
    };
    if !tmp.is_empty() && is_writable_dir(&tmp) {
        return tmp;
    }
    "/tmp".to_string()
}

fn is_writable_dir(path: &str) -> bool {
    let Ok(md) = fs::metadata(path) else {
        return false;
    };
    if !md.is_dir() {
        return false;
    }
    // faccessat(R_OK|W_OK|X_OK): probe by creating+removing a file.
    let probe = format!("{}/.apt_extracttemplates_probe", path.trim_end_matches('/'));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// `GetTempFile(prefix, false)` — create `<tmpdir>/<prefix>.XXXXXX`
/// (mkstemp semantics), write `data` when present, return path.
pub fn temp_file(cfg: &Config, prefix: &str, data: Option<&[u8]>, diags: &Diags) -> Option<String> {
    let dir = temp_dir(cfg);
    let template = format!("{}/{}.XXXXXX", dir.trim_end_matches('/'), prefix);
    for _ in 0..100 {
        let candidate = randomize_template(&template);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut f) => {
                if let Some(d) = data {
                    if let Err(e) = f.write_all(d) {
                        diags.error(errno_msg(
                            &format!("Unable to write to {}", candidate),
                            "GetTempFile",
                            &e,
                        ));
                        return None;
                    }
                }
                return Some(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                diags.error(errno_msg(
                    &format!("Unable to mkstemp {}", candidate),
                    "GetTempFile",
                    &e,
                ));
                return None;
            }
        }
    }
    None
}

fn randomize_template(tpl: &str) -> String {
    // glibc mkstemp: 62 chars [a-zA-Z0-9]
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = tpl.as_bytes().to_vec();
    let n = bytes.len();
    // replace trailing XXXXXX
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 ^ (d.as_secs() << 20) ^ std::process::id() as u64)
        .unwrap_or(0x9e3779b9);
    for i in 0..6 {
        let pos = n - 6 + i;
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        bytes[pos] = CHARS[(seed >> 33) as usize % CHARS.len()];
    }
    String::from_utf8(bytes).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// DebFile (apt-extracttemplates.cc port)
// ---------------------------------------------------------------------------

/// Extracted package info.
#[derive(Debug, Default)]
pub struct DebInfo {
    /// `control` member bytes (with "\n\n" appended semantics applied
    /// during parse).
    pub control: Option<Vec<u8>>,
    /// `config` member bytes.
    pub config: Option<Vec<u8>>,
    /// `templates` member bytes.
    pub template: Option<Vec<u8>>,
    /// `Package:` field.
    pub package: String,
    /// Installed version of `package` (from status cache).
    pub version: String,
    /// debconf version required by `Depends:`.
    pub dep_ver: String,
    /// Compare op for `dep_ver`.
    pub dep_op: u32,
    /// debconf version required by `Pre-Depends:`.
    pub predep_ver: String,
    /// Compare op for `predep_ver`.
    pub predep_op: u32,
}

/// `DebFile::ParseInfo` — parse control stanza; returns false on
/// malformed dependency lists (caller skips the package silently).
pub fn parse_info(info: &mut DebInfo, installed: &BTreeMap<String, String>, arch: &str) -> bool {
    let Some(control) = &info.control else {
        return false;
    };
    // Control buffer gets "\n\n" appended in the reference; our stanza
    // parser terminates at blank line anyway — append for fidelity of
    // edge cases where the member lacks a trailing newline.
    let mut buf = control.clone();
    buf.extend_from_slice(b"\n\n");
    let Some(st) = Stanza::first(&buf) else {
        return false;
    };
    info.package = st.find("Package").unwrap_or("").to_string();
    info.version = installed.get(&info.package).cloned().unwrap_or_default();
    // Depends / Pre-Depends: find debconf dep
    for (key, is_pre) in [("Depends", false), ("Pre-Depends", true)] {
        let Some(field) = st.find(key) else {
            continue;
        };
        let field = field.to_string();
        let found = std::cell::RefCell::new(None::<(String, u32)>);
        if for_each_dep(&field, arch, |dep| {
            if dep.package == "debconf" {
                *found.borrow_mut() = Some((dep.version.clone(), dep.op));
                return false; // break like the reference
            }
            true
        })
        .is_err()
        {
            // ParseDepends returned 0 -> ParseInfo fails
            return false;
        }
        if let Some((v, op)) = found.into_inner() {
            if is_pre {
                info.predep_ver = v;
                info.predep_op = op;
            } else {
                info.dep_ver = v;
                info.dep_op = op;
            }
        }
    }
    true
}

/// Result of `DebFile::Go()` + the main-loop body for one .deb.
#[derive(Debug)]
pub enum DebOutcome {
    /// `DebFile::Go()` returned false — caller prints
    /// "Prior errors apply to <file>".
    GoFailed,
    /// `Go()` succeeded. `Some` is the WriteConfig stdout line
    /// (package, installed-version, template path, config path);
    /// `None` means the package was skipped (no templates member,
    /// ParseInfo failure, or unsatisfied debconf dependency) or
    /// WriteConfig bailed on a temp-file error.
    Done(Option<(String, String, String, String)>),
}

/// `strlen` semantics of `WriteFile`'s `f.Write(data, strlen(data))`.
fn cstrlen(data: &[u8]) -> usize {
    data.iter().position(|&b| b == 0).unwrap_or(data.len())
}

/// Full `DebFile file(path); file.Go()` + ParseInfo/WriteConfig
/// pipeline for one .deb path.
pub fn process_deb(
    path: &str,
    cfg: &Config,
    installed: &BTreeMap<String, String>,
    debconf_ver: &str,
    arch: &str,
    diags: &Diags,
) -> DebOutcome {
    let Some(mut info) = read_deb_cfg(path, cfg, diags) else {
        return DebOutcome::GoFailed;
    };
    // Template == NULL -> skip silently (ParseInfo not even called? the
    // reference checks `file.Template != 0 && file.ParseInfo()` —
    // ParseInfo only runs when Template exists).
    if info.template.is_none() {
        return DebOutcome::Done(None);
    }
    if !parse_info(&mut info, installed, arch) {
        return DebOutcome::Done(None);
    }
    // debconf dependency checks
    if !info.dep_ver.is_empty() && !check_dep(debconf_ver, info.dep_op, &info.dep_ver) {
        return DebOutcome::Done(None);
    }
    if !info.predep_ver.is_empty() && !check_dep(debconf_ver, info.predep_op, &info.predep_ver) {
        return DebOutcome::Done(None);
    }
    // WriteConfig
    let tpl_data = info.template.as_deref().map(|d| &d[..cstrlen(d)]);
    let tpl = temp_file(cfg, &format!("{}.template", info.package), tpl_data, diags);
    let cfg_data = info.config.as_deref().map(|d| &d[..cstrlen(d)]);
    let cfgpath = temp_file(cfg, &format!("{}.config", info.package), cfg_data, diags);
    match (tpl, cfgpath) {
        (Some(t), Some(c)) => DebOutcome::Done(Some((info.package, info.version, t, c))),
        _ => DebOutcome::Done(None),
    }
}

fn read_deb_cfg(path: &str, cfg: &Config, diags: &Diags) -> Option<DebInfo> {
    // debDebFile constructor + DebFile::Go (= ExtractTarMember).
    // Member-check errors set PendingError but do NOT abort the
    // extraction; only a failed open/ar-load/extract makes Go() false.
    let data = match fs::read(path) {
        Ok(d) => d,
        Err(e) => {
            diags.error(errno_msg(
                &format!("Could not open file {}", path),
                "open",
                &e,
            ));
            diags.error("Internal error, could not locate member control.tar{.zst,.lz4,.gz,.xz,.bz2,.lzma,}");
            return None;
        }
    };
    let (members, _ar_ok) = ar_members(&data, diags);
    // debDebFile ctor: skipped entirely when an error is already
    // pending (ar parse failure or a previous file's error).
    if !diags.has_error() {
        if ar_find(&members, "debian-binary").is_none() {
            diags.error("This is not a valid DEB archive, missing 'debian-binary' member");
            return extract_and_scan(&data, &members, cfg, diags);
        }
        // control.tar accepted suffixes (ctor list is fixed):
        // "", .gz, .xz, .zst — NOT .bz2/.lzma.
        let control_ok = ["", ".gz", ".xz", ".zst"]
            .iter()
            .any(|e| ar_find(&members, &format!("control.tar{e}")).is_some());
        if !control_ok {
            diags.error("This is not a valid DEB archive, missing 'control.tar' member");
            return extract_and_scan(&data, &members, cfg, diags);
        }
        // data.tar accepted suffixes: "", .gz, .bz2, .lzma, .xz, .zst.
        let data_ok = ["", ".gz", ".bz2", ".lzma", ".xz", ".zst"]
            .iter()
            .any(|e| ar_find(&members, &format!("data.tar{e}")).is_some());
        if !data_ok {
            diags.error("This is not a valid DEB archive, missing 'data.tar' member");
        }
    }
    extract_and_scan(&data, &members, cfg, diags)
}

/// `ExtractTarMember("control.tar")` + the tar member scan.
fn extract_and_scan(
    data: &[u8],
    members: &[ArMember],
    cfg: &Config,
    diags: &Diags,
) -> Option<DebInfo> {
    let (member, compressor) = match locate_control_member(members, cfg) {
        Ok(v) => v,
        Err(msg) => {
            diags.error(format!("Internal error, could not locate member {}", msg));
            return None;
        }
    };
    let start = member.start as usize;
    // `if (_error->PendingError()) return false;` — once ANY error is
    // pending (e.g. the debDebFile member checks), extraction aborts
    // here: no decompress, no tar walk, no output.
    if diags.has_error() {
        return None;
    }
    let end = (start + member.size as usize).min(data.len());
    let raw = &data[start..end];
    let tar_data = decompress(&compressor, raw, diags)?;
    let mut info = DebInfo::default();
    let res = tar_extract(&tar_data, diags, |name, payload| match name {
        "control" => info.control = Some(payload.to_vec()),
        "config" => info.config = Some(payload.to_vec()),
        "templates" => info.template = Some(payload.to_vec()),
        _ => {}
    });
    if res.is_err() {
        return None;
    }
    Some(info)
}

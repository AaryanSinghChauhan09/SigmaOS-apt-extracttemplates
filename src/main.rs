// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! SigmaOS-apt-extracttemplates — faithful port of apt 2.8.x
//! `apt-extracttemplates(1)` (`cmdline/apt-extracttemplates.cc`).
//!
//! `apt-extracttemplates file1 [file2 ...]` extracts `control`,
//! `config` and `templates` members from Debian binary packages,
//! filters them through the installed `debconf` version's dependency
//! requirements and prints `<package> <version> <template> <config>`
//! lines for `debconf(1)`.
//!
//! Command-line/config machinery (`pkgInitConfig`, `-c`/`-o`,
//! `pkgInitSystem`, `CommandLine::Parse`) mirrors the shared apt
//! private-cmndline implementation.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const PKG_NAME: &str = "apt-extracttemplates";

use apt_extracttemplates::config::{parse_config_text_full, Config, ParseResult};
use apt_extracttemplates::defaults;
use apt_extracttemplates::{installed_versions, process_deb, DebOutcome, Diags, Level};

fn diag(diags: &Diags, level: char, message: String) {
    match level {
        'D' => diags.debug(message),
        'N' => diags.notice(message),
        'W' => diags.warning(message),
        _ => diags.error(message),
    }
}

/// `DumpErrors()` — default WARNING threshold.
fn dump_errors(diags: &Diags) {
    diags.dump(&mut std::io::stderr().lock(), Level::Warning);
}

/// `DispatchCommandLine` threshold: `quiet > 0` shows warnings and
/// above, otherwise everything down to DEBUG.
fn dump_errors_dispatch(diags: &Diags, cfg: &Config) {
    let threshold = if cfg.find_i("quiet", 0) > 0 {
        Level::Warning
    } else {
        Level::Debug
    };
    diags.dump(&mut std::io::stderr().lock(), threshold);
}

fn has_error(diags: &Diags) -> bool {
    diags.has_error()
}

// ---------------------------------------------------------------------------
// errno → strerror table (common cases; fallback uses the OS message)
// ---------------------------------------------------------------------------

fn errno_str(errno: i32) -> String {
    let name = match errno {
        1 => "Operation not permitted",
        2 => "No such file or directory",
        5 => "Input/output error",
        12 => "Cannot allocate memory",
        13 => "Permission denied",
        20 => "Not a directory",
        21 => "Is a directory",
        27 => "File too large",
        30 => "Read-only file system",
        36 => "File name too long",
        40 => "Too many levels of symbolic links",
        _ => return String::new(),
    };
    name.to_string()
}

/// `WarningE("open", "Unable to read %s")` style message.
fn open_warning(path: &str, err: &std::io::Error) -> String {
    let errno = err.raw_os_error().unwrap_or(0);
    let text = errno_str(errno);
    if text.is_empty() {
        format!("Unable to read {path} - open ({errno}: {err})")
    } else {
        format!("Unable to read {path} - open ({errno}: {text})")
    }
}

// ---------------------------------------------------------------------------
// File loading (ReadConfigFile / ReadConfigDir / GetListOfFilesInDir)
// ---------------------------------------------------------------------------

/// `flExtension` — text after the last `.` (whole name when none).
fn fl_extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(p) => &name[p + 1..],
        None => name,
    }
}

/// `GetListOfFilesInDir(dir, ["conf", ""], sort)` — regular files whose
/// extension is `conf` or absent, run-parts-style name filter, sorted.
/// Emits `N:` notices for rejected extensions/non-regular files,
/// suppressed by `Dir::Ignore-Files-Silently` regexes.
fn list_config_files(cfg: &Config, diags: &Diags, dir: &str) -> Option<Vec<PathBuf>> {
    // SilentIgnore: POSIX ERE patterns, case-insensitive, unanchored.
    let ignore_pats = cfg.find_vector("Dir::Ignore-Files-Silently", "", false);
    let mut silent_ignore: Vec<String> = Vec::new();
    for pat in &ignore_pats {
        if apt_extracttemplates::config::ere_valid(pat) {
            silent_ignore.push(pat.clone());
        } else {
            diag(
                diags,
                'W',
                format!(
                    "Invalid regular expression '{pat}' in configuration option 'Dir::Ignore-Files-Silently' will be ignored."
                ),
            );
        }
    }
    let silent_matches = |name: &str| -> bool {
        silent_ignore
            .iter()
            .any(|p| apt_extracttemplates::config::ere_match(p, name).unwrap_or(false))
    };

    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            // DirectoryExists passed but opendir failed.
            if e.raw_os_error() == Some(13) {
                diag(
                    diags,
                    'W',
                    format!("Unable to read {dir} - opendir (13: Permission denied)"),
                );
            } else {
                diag(
                    diags,
                    'E',
                    format!("Unable to read {dir} - opendir ({})", e),
                );
            }
            return Some(Vec::new());
        }
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        // Hidden files skipped silently.
        if name.starts_with('.') {
            continue;
        }
        let p = ent.path();
        let md = std::fs::metadata(&p).ok();
        let is_reg = md.as_ref().map(|m| m.is_file()).unwrap_or(false);
        if !is_reg {
            // Non-regular: silent when it's a directory whose name has
            // no dot or an extension outside the accepted list.
            let is_dir = md.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let d_ext = fl_extension(name);
            if is_dir && (d_ext.is_empty() || d_ext == name || d_ext != "conf") {
                continue;
            }
            if !silent_matches(name) {
                diag(
                    diags,
                    'N',
                    format!("Ignoring '{name}' in directory '{dir}' as it is not a regular file"),
                );
            }
            continue;
        }
        // Extension filter.
        let ext = fl_extension(name);
        if ext == name {
            // No '.' at all — "" extension entry accepts these.
        } else if ext != "conf" {
            if !silent_matches(name) {
                diag(
                    diags,
                    'N',
                    format!(
                        "Ignoring file '{name}' in directory '{dir}' as it has an invalid filename extension"
                    ),
                );
            }
            continue;
        }
        // run-parts name filter: [A-Za-z0-9_:\-.], no trailing '.'.
        let mut ok = true;
        let mut bad = false;
        for (i, c) in name.chars().enumerate() {
            let good = c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.');
            if !good {
                bad = true;
                break;
            }
            if i == name.len() - 1 && c == '.' {
                ok = false;
            }
        }
        if bad || !ok {
            continue;
        }
        out.push(p);
    }
    out.sort();
    Some(out)
}

/// `ReadConfigDir` — parse every accepted file at `depth`.
/// Returns false when the listing fails or any file fails.
fn read_config_dir(cfg: &mut Config, diags: &Diags, dir: &str, depth: usize) -> bool {
    let Some(files) = list_config_files(cfg, diags, dir) else {
        diag(
            diags,
            'E',
            format!("List of files can't be created as '{dir}' is not a directory"),
        );
        return false;
    };
    let mut good = true;
    for f in files {
        let path = f.to_string_lossy().into_owned();
        if !read_config_file(cfg, diags, &path, depth) {
            good = false;
        }
    }
    good
}

/// `ReadConfigFile` — open, parse, resolve `#include` inline.
/// Missing/unreadable files produce a warning and return false.
fn read_config_file(cfg: &mut Config, diags: &Diags, path: &str, depth: usize) -> bool {
    // open(2) succeeds on directories but read(2) fails with EISDIR.
    // The reference pushes an ERROR but ReadConfigFile still returns
    // true (the failed read just ends the line loop), so parsing
    // continues and the pending error decides the exit status.
    if Path::new(path).is_dir() {
        diag(
            diags,
            'E',
            "Read error - read (21: Is a directory)".to_string(),
        );
        return true;
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            diag(diags, 'W', open_warning(path, &e));
            return false;
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    parse_into(cfg, diags, &text, path, depth)
}

/// Shared parse driver used by `read_config_file` and the
/// `#x-apt-configure-index` handler (which parses into a scratch
/// config, like `LoadConfigurationIndex`).
fn parse_into(cfg: &mut Config, diags: &Diags, text: &str, src_name: &str, depth: usize) -> bool {
    let d = diags;
    let mut include = move |c: &mut Config, target: &str, child_depth: usize| {
        let ok = if target.ends_with('/') {
            read_config_dir(c, d, target, child_depth)
        } else {
            read_config_file(c, d, target, child_depth)
        };
        if ok {
            Ok(())
        } else {
            Err(())
        }
    };
    let d2 = diags;
    let mut index = move |word: &str| {
        if word.is_empty() {
            return true;
        }
        let mut tmp = Config::new();
        read_config_file(&mut tmp, d2, word, 0)
    };
    let res: ParseResult =
        parse_config_text_full(cfg, text, src_name, depth, &mut include, &mut index);
    for w in &res.warnings {
        diag(diags, 'W', w.message.clone());
    }
    if res.failed {
        // Warning-level abort (e.g. failed configure index): parse
        // fails without an additional E: diagnostic.
        return false;
    }
    match res.error {
        Some(e) => {
            diag(
                diags,
                'E',
                format!("Syntax error {src_name}:{}: {}", e.line, e.message),
            );
            false
        }
        None => true,
    }
}

// ---------------------------------------------------------------------------
// pkgInitConfig
// ---------------------------------------------------------------------------

/// Debian arch name for the build host (`COMMON_ARCH`).
fn native_arch() -> String {
    if let Ok(out) = std::process::Command::new("dpkg")
        .arg("--print-architecture")
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    match std::env::consts::ARCH {
        "x86_64" => "amd64".to_string(),
        "aarch64" => "arm64".to_string(),
        "arm" => "armhf".to_string(),
        "riscv64" => "riscv64".to_string(),
        "ppc64le" => "ppc64le".to_string(),
        "s390x" => "s390x".to_string(),
        other => other.to_string(),
    }
}

fn apply_ops(cfg: &mut Config, ops: &[(&str, &str, bool)]) {
    for (name, value, cnd) in ops {
        let v = match *value {
            "@ARCH@" => native_arch(),
            "@BINARY@" => PKG_NAME.to_string(),
            other => other.to_string(),
        };
        if *cnd {
            cfg.cnd_set(name, &v);
        } else {
            cfg.set(name, &v);
        }
    }
}

/// `pkgInitConfig` — builtin ops, `APT_CONFIG`, parts dir, main file.
/// Returns false (with diagnostics recorded) on pending errors.
fn pkg_init_config(cfg: &mut Config, diags: &Diags) -> bool {
    apply_ops(cfg, defaults::INIT_OPS);

    // APT_CONFIG alternate config file.
    if let Ok(cfg_env) = std::env::var("APT_CONFIG") {
        if !cfg_env.is_empty() {
            if Path::new(&cfg_env).exists() {
                read_config_file(cfg, diags, &cfg_env, 0);
            } else {
                // WarningE with whatever errno RealFileExists left;
                // ENOENT is the overwhelmingly common case.
                diag(
                    diags,
                    'W',
                    format!(
                        "Unable to read {cfg_env} - RealFileExists (2: No such file or directory)"
                    ),
                );
            }
        }
    }

    // Parts dir.
    let parts = cfg.find_dir("Dir::Etc::parts", "/dev/null");
    if Path::new(&parts).is_dir() {
        read_config_dir(cfg, diags, &parts, 0);
    } else if !parts.ends_with("/dev/null") {
        diag(
            diags,
            'W',
            format!("Unable to read {parts} - DirectoryExists (2: No such file or directory)"),
        );
    }

    // Main config file.
    let fname = cfg.find_file("Dir::Etc::main", "/dev/null");
    if Path::new(&fname).exists() {
        read_config_file(cfg, diags, &fname, 0);
    }

    !has_error(diags)
}

// ---------------------------------------------------------------------------
// BinarySpecificConfiguration
// ---------------------------------------------------------------------------

fn is_tty_stdin() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

fn binary_specific_configuration(cfg: &mut Config, argv0: &str) {
    let binary = apt_extracttemplates::config::fl_not_dir(argv0);
    let name = binary.as_str();
    // The apt/apt-config block applies to ANY apt tool invoked under
    // those names (argv[0] basename), like the reference.
    if name == "apt" || name == "apt-config" {
        let no_color = std::env::var_os("NO_COLOR").is_some();
        let tty = is_tty_stdin();
        for (n, value, cnd) in defaults::BINARY_OPS {
            match *value {
                "@NO_COLOR@" => {
                    if !no_color {
                        cfg.cnd_set(n, "1");
                    }
                }
                "@TTY@" => {
                    cfg.cnd_set(n, if tty { "-1" } else { "120" });
                }
                "@BINARY@" => cfg.set(n, name),
                v => {
                    if *cnd {
                        cfg.cnd_set(n, v);
                    } else {
                        cfg.set(n, v);
                    }
                }
            }
        }
    }
    cfg.set("Binary", name);
}

// ---------------------------------------------------------------------------
// pkgInitSystem (debSystem::Initialize)
// ---------------------------------------------------------------------------

/// `flCombine` — join with a single '/'.
fn fl_combine(a: &str, b: &str) -> String {
    let mut r = a.trim_end_matches('/').to_string();
    r.push('/');
    r.push_str(b.trim_start_matches('/'));
    r
}

/// `getDpkgStatusLocation` — the dpkg status file path.
fn dpkg_status_location(cfg: &Config) -> String {
    // PathCnf mirrors the reference: Dir + Dir::State::status="status".
    let dir = cfg.find("Dir", "/");
    let cnf_state = cfg.find("Dir::State", "var/lib/apt");
    let statedir = if cnf_state.ends_with("/apt/") {
        // endswith "/apt/" → drop last 5 chars
        cnf_state[..cnf_state.len() - 5].to_string()
    } else if cnf_state.ends_with("/apt") {
        cnf_state[..cnf_state.len() - 4].to_string()
    } else {
        String::new()
    };
    let state = if statedir.is_empty() {
        "var/lib/dpkg".to_string()
    } else {
        fl_combine(&statedir, "dpkg")
    };
    // PathCnf.FindFile("Dir::State::status") with Dir=<dir>.
    let mut val = "status".to_string();
    // parent Dir::State = state
    if !state.ends_with('/') {
        val.insert(0, '/');
    }
    val.insert_str(0, &state);
    // parent Dir = dir
    if !dir.ends_with('/') {
        val.insert(0, '/');
    }
    val.insert_str(0, &dir);
    // flNormalize
    let mut f = val;
    while let Some(p) = f.find("/./") {
        f.replace_range(p..p + 3, "/");
    }
    while let Some(p) = f.find("//") {
        f.replace_range(p..p + 2, "/");
    }
    f
}

fn pkg_init_system(cfg: &mut Config) {
    apply_ops(cfg, defaults::SYSTEM_OPS);
    if !cfg.exists("Dir::State::status") {
        let loc = dpkg_status_location(cfg);
        cfg.set("Dir::State::status", &loc);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum OptKind {
    Bool,
    HasArg,
    IntLevel,
    ConfigFile,
    ArbItem,
}

#[derive(Clone, Copy)]
struct OptDef {
    short: Option<char>,
    long: Option<&'static str>,
    conf: &'static str,
    kind: OptKind,
}

/// `getCommandArgs(APT_EXTRACTTEMPLATES, nullptr)` + generic options.
fn opt_defs() -> Vec<OptDef> {
    vec![
        OptDef {
            short: Some('t'),
            long: Some("tempdir"),
            conf: "APT::ExtractTemplates::TempDir",
            kind: OptKind::HasArg,
        },
        OptDef {
            short: Some('h'),
            long: Some("help"),
            conf: "help",
            kind: OptKind::Bool,
        },
        OptDef {
            short: Some('v'),
            long: Some("version"),
            conf: "version",
            kind: OptKind::Bool,
        },
        OptDef {
            short: Some('q'),
            long: Some("quiet"),
            conf: "quiet",
            kind: OptKind::IntLevel,
        },
        OptDef {
            short: Some('q'),
            long: Some("silent"),
            conf: "quiet",
            kind: OptKind::IntLevel,
        },
        OptDef {
            short: Some('c'),
            long: Some("config-file"),
            conf: "",
            kind: OptKind::ConfigFile,
        },
        OptDef {
            short: Some('o'),
            long: Some("option"),
            conf: "",
            kind: OptKind::ArbItem,
        },
        OptDef {
            short: None,
            long: None,
            conf: "",
            kind: OptKind::Bool,
        },
    ]
}

struct ParseOutcome {
    files: Vec<String>,
    ok: bool,
}

/// `CommandLine::Parse` — options applied in argv order.
fn cmdline_parse(
    cfg: &mut Config,
    diags: &Diags,
    defs: &[OptDef],
    argc_argv: &[String],
) -> ParseOutcome {
    let mut files: Vec<String> = Vec::new();
    let args: Vec<&str> = argc_argv.iter().map(|s| s.as_str()).collect();
    let argc = args.len();
    let mut i = 1usize; // skip argv[0]
    while i < argc {
        let token = args[i];
        // Not an option (leading char other than '-').
        if !token.starts_with('-') {
            files.push(token.to_string());
            i += 1;
            continue;
        }
        // "--" ends option processing; rest are files.
        if token == "--" {
            i += 1;
            while i < argc {
                files.push(args[i].to_string());
                i += 1;
            }
            break;
        }
        if !token.starts_with("--") {
            // Short-option bundle.
            let mut j = 1usize;
            while j < token.len() {
                let c = token.as_bytes()[j] as char;
                let Some(a_pos) = defs.iter().position(|d| d.short == Some(c)) else {
                    diag(
                        diags,
                        'E',
                        format!(
                            "Command line option '{c}' [from {token}] is not understood in combination with the other options."
                        ),
                    );
                    return ParseOutcome { files, ok: false };
                };
                let a = defs[a_pos];
                let rest = &token[j + c.len_utf8()..];
                // Opt points at c; Opt[1] is rest's first char.
                let (argument, certain, inc_i) = opt_argument(&args, i, argc, rest);
                match handle_opt(cfg, diags, &a, token, argument, certain, inc_i, false) {
                    HandleResult::Fail => {
                        return ParseOutcome { files, ok: false };
                    }
                    HandleResult::Ok {
                        consumed_rest,
                        consumed_next,
                    } => {
                        if consumed_next {
                            i += 1;
                        }
                        if consumed_rest {
                            break; // Opt += strlen(Opt)
                        }
                        j += c.len_utf8();
                    }
                }
            }
            i += 1;
            continue;
        }
        // Long option.
        let body = &token[2..];
        let eq = body.find('=');
        let name_end = eq.unwrap_or(body.len());
        let name_part = &body[..name_end];
        let mut found = defs
            .iter()
            .position(|d| d.long.is_some() && d.long.unwrap().eq_ignore_ascii_case(name_part));
        let mut precede = false;
        if found.is_none() {
            // no-foo fallback: first '-' inside the name part.
            if let Some(dash) = name_part.find('-') {
                let sub = &name_part[dash + 1..];
                if let Some(p) = defs
                    .iter()
                    .position(|d| d.long.is_some() && d.long.unwrap().eq_ignore_ascii_case(sub))
                {
                    found = Some(p);
                } else if sub.chars().count() == 1 {
                    if let Some(p) = defs
                        .iter()
                        .position(|d| d.short == Some(sub.chars().next().unwrap()))
                    {
                        found = Some(p);
                    }
                }
                if found.is_some() {
                    precede = true;
                } else if sub.chars().count() != 1 {
                    diag(
                        diags,
                        'E',
                        format!(
                            "Command line option {token} is not understood in combination with the other options"
                        ),
                    );
                    return ParseOutcome { files, ok: false };
                }
            }
            if found.is_none() {
                diag(
                    diags,
                    'E',
                    format!(
                        "Command line option {token} is not understood in combination with the other options"
                    ),
                );
                return ParseOutcome { files, ok: false };
            }
            let a = defs[found.unwrap()];
            if a.kind != OptKind::Bool {
                diag(
                    diags,
                    'E',
                    format!("Command line option {token} is not boolean"),
                );
                return ParseOutcome { files, ok: false };
            }
        }
        let a = defs[found.unwrap()];
        // OptEnd-- model: Opt[1] is '=' when attached, else NUL.
        let (argument, certain, inc_i) = match eq {
            Some(p) => (Some(body[p + 1..].to_string()), true, 0usize),
            None => opt_argument(&args, i, argc, ""),
        };
        match handle_opt(cfg, diags, &a, token, argument, certain, inc_i, precede) {
            HandleResult::Fail => return ParseOutcome { files, ok: false },
            HandleResult::Ok { consumed_next, .. } => {
                if consumed_next {
                    i += 1;
                }
            }
        }
        i += 1;
    }
    save_in_config(cfg, &args);
    ParseOutcome { files, ok: true }
}

/// `CommandLine::SaveInConfig` — records the raw command line into
/// `CommandLine::AsString`, replicating the reference's quoting quirks
/// (quotes/newlines stripped; `'` inserted after `=` of an option-like
/// argument containing a space; `lastWasOption` latches on a trailing
/// 'o' and is never cleared).
fn save_in_config(cfg: &mut Config, args: &[&str]) {
    // cmdline buffer: 100 + argc*50 bytes in the reference.
    let cap = 100 + args.len() * 50;
    let mut cmdline: Vec<u8> = Vec::new();
    let mut last_was_option = false;
    let mut close_quote = false;
    'outer: for arg in args {
        let bytes = arg.as_bytes();
        let mut j = 0usize;
        while j < bytes.len() {
            if cmdline.len() + 2 >= cap {
                break 'outer;
            }
            let b = bytes[j];
            // Quotes and newlines are skipped entirely.
            if matches!(b, b'"' | b'\'' | b'\r' | b'\n') {
                j += 1;
                continue;
            }
            cmdline.push(b);
            if last_was_option && b == b'=' {
                // Possibly an option: quote the value if it contains a
                // space later in this same argument.
                if bytes[j + 1..].contains(&b' ') {
                    cmdline.push(b'\'');
                    close_quote = true;
                }
            }
            j += 1;
        }
        if close_quote {
            cmdline.push(b'\'');
            close_quote = false;
        }
        // Problem: detects also --hello (latches, never cleared).
        if cmdline.last() == Some(&b'o') {
            last_was_option = true;
        }
        cmdline.push(b' ');
    }
    // cmdline[--length] = '\0' — drop the trailing space.
    if !cmdline.is_empty() {
        cmdline.pop();
    }
    cfg.set("CommandLine::AsString", &String::from_utf8_lossy(&cmdline));
}

/// `Opt[1]`-based argument detection shared by short and long forms.
/// `rest` is the text after the option character(s) in the same token;
/// empty means `Opt[1] == 0` → peek at the next argv element.
fn opt_argument(args: &[&str], i: usize, argc: usize, rest: &str) -> (Option<String>, bool, usize) {
    if !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix('=') {
            (Some(stripped.to_string()), true, 0)
        } else {
            (Some(rest.to_string()), false, 0)
        }
    } else {
        // Opt[1] == 0: next argv is the argument if it doesn't start '-'.
        if i + 1 < argc && !args[i + 1].starts_with('-') {
            (Some(args[i + 1].to_string()), false, 1)
        } else {
            (None, false, 1)
        }
    }
}

enum HandleResult {
    Fail,
    Ok {
        consumed_rest: bool,
        consumed_next: bool,
    },
}

/// `CommandLine::HandleOpt`.
#[allow(clippy::too_many_arguments)]
fn handle_opt(
    cfg: &mut Config,
    diags: &Diags,
    a: &OptDef,
    orig_opt: &str,
    argument: Option<String>,
    certain_arg: bool,
    inc_i: usize,
    precede_match: bool,
) -> HandleResult {
    match a.kind {
        OptKind::HasArg | OptKind::ConfigFile | OptKind::ArbItem => {
            let Some(arg) = argument else {
                diag(
                    diags,
                    'E',
                    format!("Option {orig_opt} requires an argument."),
                );
                return HandleResult::Fail;
            };
            // Opt += strlen(Opt); I += IncI — bundle rest and possibly the
            // next argv element are consumed.
            let consumed_next = inc_i == 1;
            match a.kind {
                OptKind::ConfigFile => {
                    if !read_config_file(cfg, diags, &arg, 0) {
                        return HandleResult::Fail;
                    }
                }
                OptKind::ArbItem => match arg.find('=') {
                    Some(eq) => cfg.set(&arg[..eq], &arg[eq + 1..]),
                    None => {
                        // argv[I] was already advanced by IncI, so the
                        // message names the consumed argument when the
                        // option took its value from the next element.
                        let shown = if inc_i == 1 { arg.as_str() } else { orig_opt };
                        diag(
                            diags,
                            'E',
                            format!(
                                "Option {shown}: Configuration item specification must have an =<val>."
                            ),
                        );
                        return HandleResult::Fail;
                    }
                },
                _ => cfg.set(a.conf, &arg),
            }
            HandleResult::Ok {
                consumed_rest: true,
                consumed_next,
            }
        }
        OptKind::IntLevel => {
            if let Some(arg) = &argument {
                // strtol base-10; full-string success sets the value.
                let t = arg.trim_start_matches(|c: char| c.is_ascii_whitespace());
                let (neg, ds) = if let Some(r) = t.strip_prefix('-') {
                    (true, r)
                } else if let Some(r) = t.strip_prefix('+') {
                    (false, r)
                } else {
                    (false, t)
                };
                let lead = arg.len() - t.len();
                let digits_end = ds
                    .char_indices()
                    .find(|&(_, c)| !c.is_ascii_digit())
                    .map(|(ix, _)| ix)
                    .unwrap_or(ds.len());
                if digits_end > 0 && lead + (t.len() - ds.len()) + digits_end == arg.len() {
                    // Entire string converted.
                    let v: u64 = ds[..digits_end].parse().unwrap_or(0);
                    let stored = if neg { v.wrapping_neg() } else { v };
                    cfg.set(a.conf, &stored.to_string());
                    return HandleResult::Ok {
                        consumed_rest: true,
                        consumed_next: inc_i == 1,
                    };
                }
                if digits_end == 0 && certain_arg {
                    diag(
                        diags,
                        'E',
                        format!("Option {orig_opt} requires an integer argument, not '{arg}'"),
                    );
                    return HandleResult::Fail;
                }
            }
            // Increase the level; argument is NOT consumed.
            let cur = cfg.find_i(a.conf, 0);
            cfg.set(a.conf, &(cur + 1).to_string());
            HandleResult::Ok {
                consumed_rest: false,
                consumed_next: false,
            }
        }
        OptKind::Bool => {
            // Argument chain like the C++ while(1): the real argument
            // (attached `=`, or peeked next argv) is tried first; when
            // absent or unrecognized and this was a `--no-` match, the
            // synthetic "no" word (CertainArg, never consumes argv) is
            // tried next.
            let mut arg: Option<(String, bool, bool)> = argument.map(|a| (a, certain_arg, false));
            let mut tried_buffer = false;
            loop {
                if arg.is_none() {
                    if !precede_match || tried_buffer {
                        break;
                    }
                    tried_buffer = true;
                    arg = Some(("no".to_string(), true, true));
                }
                let (sa, certain, is_buffer) = arg.take().unwrap();
                if let Some(v) = apt_extracttemplates::config::string_to_bool_opt(&sa) {
                    cfg.set(a.conf, &if v { 1 } else { 0 }.to_string());
                    if is_buffer {
                        // Argument == Buffer → no Opt/I advancement.
                        return HandleResult::Ok {
                            consumed_rest: false,
                            consumed_next: false,
                        };
                    }
                    return HandleResult::Ok {
                        consumed_rest: true,
                        consumed_next: inc_i == 1,
                    };
                }
                if certain {
                    diag(
                        diags,
                        'E',
                        format!("Sense {sa} is not understood, try true or false."),
                    );
                    return HandleResult::Fail;
                }
                // Argument = 0 → loop again (buffer fallback or break).
            }
            // Indeterminate sense: InvBoolean → 0 else 1. apt-config has
            // no InvBoolean options.
            cfg.set(a.conf, "1");
            HandleResult::Ok {
                consumed_rest: false,
                consumed_next: false,
            }
        }
    }
}
// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Reference `apt-extracttemplates` reports the APT suite version.
const APT_VERSION: &str = "2.8.4";

fn package_version() -> String {
    format!("apt {APT_VERSION} ({})", native_arch())
}

fn show_common_help(version_only: bool) -> i32 {
    println!("{}", package_version());
    if version_only {
        return 0;
    }
    // ShowHelp(CmdL) — verbatim reference text.
    println!("Usage: {PKG_NAME} file1 [file2 ...]");
    println!();
    println!("{PKG_NAME} is used to extract config and template files");
    println!("from debian packages. It is used mainly by debconf(1) to prompt for");
    println!("configuration questions before installation of packages.");
    println!();
    println!("See {PKG_NAME}(1) for more information about the available commands.");
    println!("Configuration options and syntax is detailed in apt.conf(5).");
    println!("Information about how to configure sources can be found in sources.list(5).");
    println!("Package and version choices can be expressed via apt_preferences(5).");
    println!("Security details are available in apt-secure(8).");
    0
}

fn main() -> ExitCode {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let argv: Vec<String> = argv
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let diags = Diags::new();
    let mut cfg = Config::new();

    // Phase 1: pkgInitConfig.
    if !pkg_init_config(&mut cfg, &diags) {
        dump_errors(&diags);
        return ExitCode::from(100);
    }

    // Phase 2: BinarySpecificConfiguration (argv[0] basename keyed).
    let argv0 = argv.first().map(|s| s.as_str()).unwrap_or("");
    binary_specific_configuration(&mut cfg, argv0);

    // GetCommands() is empty of real commands: CmdCalled stays nullptr.
    cfg.move_subtree(&format!("Binary::{}", cfg.find("Binary", "")), None, false);

    // Phase 3: CommandLine::Parse + pkgInitSystem.
    let defs = opt_defs();
    let outcome = cmdline_parse(&mut cfg, &diags, &defs, &argv);
    if outcome.ok {
        pkg_init_system(&mut cfg);
    }

    if !outcome.ok {
        if cfg.find_b("version", false) {
            show_common_help(true);
        }
        dump_errors_dispatch(&diags, &cfg);
        return ExitCode::from(100);
    }

    // Help / version / "help" pseudo-command / no files.
    let help = cfg.find_b("help", false);
    let version = cfg.find_b("version", false);
    let file0 = outcome.files.first().map(|s| s.as_str());
    if help || version || file0 == Some("help") {
        let code = show_common_help(version);
        return ExitCode::from(code as u8);
    }
    if outcome.files.is_empty() {
        show_common_help(false);
        return ExitCode::from(1);
    }

    // Go(CmdL): resolve installed versions from Dir::State::status
    // (pkgCache equivalent) and require an installed debconf.
    let status = cfg.find("Dir::State::status", "/var/lib/dpkg/status");
    let arch = cfg.find("APT::Architecture", "");
    let installed = installed_versions(&status, &arch);
    let debconfver = installed.get("debconf").cloned().unwrap_or_default();
    if debconfver.is_empty() {
        diag(
            &diags,
            'E',
            "Cannot get debconf version. Is debconf installed?".to_string(),
        );
    } else {
        for f in &outcome.files {
            match process_deb(f, &cfg, &installed, &debconfver, &arch, &diags) {
                DebOutcome::GoFailed => {
                    diag(&diags, 'E', format!("Prior errors apply to {f}"));
                }
                DebOutcome::Done(Some((pkg, ver, tpl, cfgpath))) => {
                    println!("{pkg} {ver} {tpl} {cfgpath}");
                }
                DebOutcome::Done(None) => {}
            }
        }
    }

    // DispatchCommandLine: dump diagnostics, exit 100 on pending error.
    dump_errors_dispatch(&diags, &cfg);
    if has_error(&diags) {
        ExitCode::from(100)
    } else {
        ExitCode::SUCCESS
    }
}

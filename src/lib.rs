//! SigmaOS-apt-extracttemplates — debconf Templates file parser.
//!
//! SigmaOS-native component's `apt-extracttemplates` / `debconf`: parses the
//! `Templates` index (which ships package template text for `debconf`) into
//! structured records — `Template:` name, `Description:` short+long text,
//! optional `Description-md5`, and `Type`/`Section` fields — so templates can
//! be looked up by package or name.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::BTreeMap;

/// Errors raised by this component.
#[derive(Debug, thiserror::Error)]
pub enum ComponentError {
    /// A stanza was missing its `Template` field.
    #[error("stanza missing Template field")]
    MissingTemplate,
    /// A continuation line appeared with no active field.
    #[error("orphan continuation line")]
    OrphanContinuation,
}

/// Result alias for component operations.
pub type ComponentResult<T> = Result<T, ComponentError>;

/// One parsed template record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Template {
    /// Template name (`package/question` or `package/template`).
    pub name: String,
    /// Owning package name (part before `/`).
    pub package: String,
    /// `Package:` field (full binary package name, may differ in arch).
    pub package_field: Option<String>,
    /// `Source:` field (source package name).
    pub source: Option<String>,
    /// Short description (first line after `Description:`).
    pub short: String,
    /// Long description (continuation lines, joined).
    pub long: String,
    /// `Description-md5` checksum if present.
    pub md5: Option<String>,
    /// `Type` field if present.
    pub kind: Option<String>,
    /// `Section` field if present.
    pub section: Option<String>,
    /// `Choices:` values (debconf select/multiselect options).
    pub choices: Vec<String>,
    /// `Choices-C:` translated choice values.
    pub choices_c: Vec<String>,
    /// `Default:` debconf default value.
    pub default: Option<String>,
    /// `Priority:` debconf priority.
    pub priority: Option<String>,
    /// `Files:` template payload paths (space separated, may continue).
    pub files: Vec<String>,
}

impl Template {
    /// The full description text (short + long).
    pub fn description(&self) -> String {
        if self.long.is_empty() {
            self.short.clone()
        } else {
            format!("{}\n{}", self.short, self.long)
        }
    }

    /// debconf question type derived from the fields, mirroring debconf's
    /// inference: explicit `Type` wins; otherwise Choices → select,
    /// boolean-y short text handled by caller.
    pub fn inferred_type(&self) -> Option<&str> {
        if let Some(k) = self.kind.as_deref() {
            return Some(k);
        }
        if !self.choices.is_empty() {
            return Some("select");
        }
        None
    }
}

/// Parsed Templates index.
#[derive(Debug, Default)]
pub struct Templates {
    /// template name → record.
    by_name: BTreeMap<String, Template>,
    /// package → template names it provides.
    by_package: BTreeMap<String, Vec<String>>,
}

impl Templates {
    /// Empty index.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse `Templates` text. Stanzas are separated by blank lines;
    /// `Field: value` lines with space-indented continuations.
    pub fn parse(input: &str) -> ComponentResult<Self> {
        let mut t = Templates::new();
        let mut cur = Template::default();
        let mut have = false;
        // Track which field a continuation belongs to.
        let mut cont_field: Option<String> = None;

        for raw in input.lines() {
            let line = raw.trim_end();
            if line.trim().is_empty() {
                if have {
                    t.insert(std::mem::take(&mut cur));
                    have = false;
                }
                cont_field = None;
                continue;
            }
            if line.starts_with(' ') || line.starts_with('\t') {
                // Continuation of the previous field's value.
                let Some(f) = &cont_field else {
                    return Err(ComponentError::OrphanContinuation);
                };
                let add = line.trim();
                match f.as_str() {
                    "Description" => {
                        // extended description keeps its line structure
                        if cur.long.is_empty() {
                            cur.long = add.to_string();
                        } else {
                            cur.long.push('\n');
                            cur.long.push_str(add);
                        }
                    }
                    "Description-md5" => {
                        cur.md5 = Some(
                            format!("{} {}", cur.md5.take().unwrap_or_default(), add)
                                .trim()
                                .to_string(),
                        );
                    }
                    // Space-separated list fields continue on indented lines.
                    "Files" => cur.files.extend(add.split_whitespace().map(str::to_string)),
                    "Choices" => cur
                        .choices
                        .extend(add.split(',').map(|s| s.trim().to_string())),
                    "Choices-C" => cur
                        .choices_c
                        .extend(add.split(',').map(|s| s.trim().to_string())),
                    _ => {}
                }
                continue;
            }
            cont_field = None;
            let Some((key, val)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim();
            match key {
                "Template" => {
                    if have {
                        t.insert(std::mem::take(&mut cur));
                    }
                    cur.name = val.to_string();
                    cur.package = val.split('/').next().unwrap_or("").to_string();
                    have = true;
                }
                "Description" => {
                    cur.short = val.to_string();
                    cont_field = Some("Description".into());
                }
                "Description-md5" => {
                    cur.md5 = Some(val.to_string());
                    cont_field = Some("Description-md5".into());
                }
                "Type" => {
                    cur.kind = Some(val.to_string());
                }
                "Section" => {
                    cur.section = Some(val.to_string());
                }
                "Package" => {
                    cur.package_field = Some(val.to_string());
                }
                "Source" => {
                    cur.source = Some(val.to_string());
                }
                "Choices" => {
                    cur.choices
                        .extend(val.split(',').map(|s| s.trim().to_string()));
                    cont_field = Some("Choices".into());
                }
                "Choices-C" => {
                    cur.choices_c
                        .extend(val.split(',').map(|s| s.trim().to_string()));
                    cont_field = Some("Choices-C".into());
                }
                "Default" => {
                    cur.default = Some(val.to_string());
                }
                "Priority" => {
                    cur.priority = Some(val.to_string());
                }
                "Files" => {
                    cur.files.extend(val.split_whitespace().map(str::to_string));
                    cont_field = Some("Files".into());
                }
                _ => {}
            }
        }
        if have {
            t.insert(cur);
        }
        Ok(t)
    }

    fn insert(&mut self, t: Template) {
        if t.name.is_empty() {
            return;
        }
        self.by_package
            .entry(t.package.clone())
            .or_default()
            .push(t.name.clone());
        self.by_name.insert(t.name.clone(), t);
    }

    /// Look up a template by full name (`pkg/question`).
    pub fn get(&self, name: &str) -> Option<&Template> {
        self.by_name.get(name)
    }

    /// All templates owned by `package`.
    pub fn by_package(&self, package: &str) -> Vec<&Template> {
        self.by_package
            .get(package)
            .map(|names| names.iter().filter_map(|n| self.by_name.get(n)).collect())
            .unwrap_or_default()
    }

    /// All template names (sorted).
    pub fn names(&self) -> Vec<&str> {
        self.by_name.keys().map(String::as_str).collect()
    }

    /// Number of templates.
    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    /// Whether empty.
    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }
}

/// One `md5sums` control-file entry (`<md5> <size> <path>` — the format used
/// by `templates.md5sums` inside pool `.deb`s and `/var/lib/dpkg/info/*.md5sums`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Md5Entry {
    /// Hex md5 digest.
    pub md5: String,
    /// File size in bytes.
    pub size: u64,
    /// Path relative to the package root (often `./`-prefixed).
    pub path: String,
}

/// Parse an md5sums control file. Lines are `md5 size path` separated by
/// whitespace; `#` comments and blanks are skipped.
pub fn parse_md5sums(input: &str) -> Vec<Md5Entry> {
    input
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() || l.starts_with('#') {
                return None;
            }
            let mut it = l.split_whitespace();
            let md5 = it.next()?.to_string();
            let size = it.next()?.parse().ok()?;
            let path = it.next()?.to_string();
            Some(Md5Entry { md5, size, path })
        })
        .collect()
}

/// md5-hex of `bytes`.
pub fn md5_hex(bytes: &[u8]) -> String {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

/// Verify one `md5sums` entry against `root/path`. Returns `Ok(true)` on
/// match; `Ok(false)` on digest or size mismatch; `Err` on I/O failure.
pub fn verify_entry(root: &std::path::Path, e: &Md5Entry) -> std::io::Result<bool> {
    // dpkg paths are `./`-relative; normalise away the prefix.
    let rel = e.path.strip_prefix("./").unwrap_or(&e.path);
    let p = root.join(rel);
    let data = std::fs::read(&p)?;
    if data.len() as u64 != e.size {
        return Ok(false);
    }
    Ok(md5_hex(&data) == e.md5)
}

/// Verify every entry under `root`; returns the list of failed paths.
pub fn verify_all(root: &std::path::Path, entries: &[Md5Entry]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| !matches!(verify_entry(root, e), Ok(true)))
        .map(|e| e.path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TPL: &str = "Template: bash/bug\nDescription: Bash shell\n Bash is a shell. It does things.\nDescription-md5: abc123\n\nTemplate: apt/method\nDescription: APT acquisition method\n APT can acquire packages many ways.\nSection: admin\nType: string\n";

    #[test]
    fn parses_templates() {
        let t = Templates::parse(TPL).unwrap();
        assert_eq!(t.len(), 2);
        let b = t.get("bash/bug").unwrap();
        assert_eq!(b.package, "bash");
        assert_eq!(b.short, "Bash shell");
        assert!(b.long.contains("does things"));
        assert_eq!(b.md5.as_deref(), Some("abc123"));
    }

    #[test]
    fn by_package_lookup() {
        let t = Templates::parse(TPL).unwrap();
        let bash = t.by_package("bash");
        assert_eq!(bash.len(), 1);
        assert_eq!(t.by_package("apt")[0].name, "apt/method");
        assert!(t.by_package("nonexistent").is_empty());
    }

    #[test]
    fn names_sorted() {
        let t = Templates::parse(TPL).unwrap();
        assert_eq!(t.names(), vec!["apt/method", "bash/bug"]);
    }

    #[test]
    fn empty_ok() {
        assert!(Templates::parse("").unwrap().is_empty());
    }

    #[test]
    fn description_full() {
        let t = Templates::parse(TPL).unwrap();
        let d = t.get("bash/bug").unwrap().description();
        assert!(d.contains("Bash shell"));
        assert!(d.contains("does things"));
    }

    #[test]
    fn parses_extended_fields() {
        let input = "Template: foo/method\nPackage: foo\nSource: foo-src\n\
                     Files: templates/en/foo/templates\n \
                     templates/fr/foo/templates\n\
                     Choices: yes, no\nChoices-C: yes\\tyes\n\
                     Default: yes\nPriority: important\n\
                     Description: Foo\n Foo desc.\n";
        let t = Templates::parse(input).unwrap();
        let f = t.get("foo/method").unwrap();
        assert_eq!(f.package_field.as_deref(), Some("foo"));
        assert_eq!(f.source.as_deref(), Some("foo-src"));
        assert_eq!(
            f.files,
            vec!["templates/en/foo/templates", "templates/fr/foo/templates"]
        );
        assert_eq!(f.choices, vec!["yes", "no"]);
        assert_eq!(f.choices_c, vec!["yes\tyes"]);
        assert_eq!(f.default.as_deref(), Some("yes"));
        assert_eq!(f.priority.as_deref(), Some("important"));
        assert_eq!(f.inferred_type(), Some("select"));
    }

    #[test]
    fn choices_c_continuation() {
        let input = "Template: p/q\nDescription: d\nChoices: a, b\n \
                     c, d\n";
        let t = Templates::parse(input).unwrap();
        assert_eq!(t.get("p/q").unwrap().choices, vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn md5sums_roundtrip() {
        let entries = parse_md5sums(
            "d41d8cd98f00b204e9800998ecf8427e 0 ./empty\n\
             # comment\n\
             5eb63bbbe01eeed093cb22bb8f5acdc3 2 ./ab\n",
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].size, 0);
        assert_eq!(entries[1].path, "./ab");

        let dir = std::env::temp_dir().join(format!("tplmd5-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("empty"), b"").unwrap();
        std::fs::write(dir.join("ab"), b"ab").unwrap();
        let bad = parse_md5sums("00000000000000000000000000000000 2 ./ab\n");
        assert_eq!(verify_all(&dir, &entries), Vec::<String>::new());
        assert_eq!(verify_all(&dir, &bad), vec!["./ab".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

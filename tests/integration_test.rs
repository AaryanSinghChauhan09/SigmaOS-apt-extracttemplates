// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use apt_extracttemplates::config::Config;
use apt_extracttemplates::{
    check_dep, installed_versions, process_deb, temp_dir, temp_file, DebOutcome, Diags, DEP_EQUALS,
    DEP_GREATER, DEP_GREATEREQ, DEP_LESS, DEP_LESSEQ, DEP_NOTEQUALS,
};
use std::io::Write;
use std::process::Command;

// ---------------------------------------------------------------------------
// .deb fixture builder: ar archive + ustar tar members, gzip-compressed.
// ---------------------------------------------------------------------------

fn ar_member(name: &str, data: &[u8]) -> Vec<u8> {
    let mut h = [b' '; 60];
    h[0..name.len()].copy_from_slice(name.as_bytes());
    h[16..28].copy_from_slice(b"0           ");
    h[28..34].copy_from_slice(b"0     ");
    h[34..40].copy_from_slice(b"0     ");
    h[40..48].copy_from_slice(b"100644  ");
    let sz = format!("{:<10}", data.len());
    h[48..58].copy_from_slice(sz.as_bytes());
    h[58..60].copy_from_slice(b"`\n");
    let mut out = h.to_vec();
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(b'\n');
    }
    out
}

fn tar_member(name: &str, data: &[u8]) -> Vec<u8> {
    let mut h = [0u8; 512];
    h[0..name.len()].copy_from_slice(name.as_bytes());
    h[100..108].copy_from_slice(b"0000644\0");
    h[108..116].copy_from_slice(b"0000000\0");
    h[116..124].copy_from_slice(b"0000000\0");
    let sz = format!("{:011o}\0", data.len());
    h[124..136].copy_from_slice(sz.as_bytes());
    h[136..148].copy_from_slice(b"00000000000\0");
    h[148..156].copy_from_slice(b"        ");
    h[156] = b'0';
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    let sum: u32 = h.iter().map(|&b| b as u32).sum();
    let chk = format!("{:06o}\0 ", sum);
    h[148..156].copy_from_slice(chk.as_bytes());
    let mut out = h.to_vec();
    out.extend_from_slice(data);
    out.resize(out.len() + (512 - data.len() % 512) % 512, 0);
    out
}

fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in files {
        out.extend_from_slice(&tar_member(name, data));
    }
    out.resize(out.len() + 1024, 0);
    out
}

fn gz(data: &[u8]) -> Vec<u8> {
    use flate2::write::GzEncoder;
    use flate2::Compression;
    let mut e = GzEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn build_deb(control: &str, templates: Option<&str>, config: Option<&str>) -> Vec<u8> {
    let mut control_files: Vec<(&str, &[u8])> = vec![("./control", control.as_bytes())];
    if let Some(t) = templates {
        control_files.push(("./templates", t.as_bytes()));
    }
    if let Some(c) = config {
        control_files.push(("./config", c.as_bytes()));
    }
    let control_tar = gz(&tar_of(&control_files));
    let data_tar = gz(&tar_of(&[]));

    let mut out = b"!<arch>\n".to_vec();
    out.extend_from_slice(&ar_member("debian-binary", b"2.0\n"));
    out.extend_from_slice(&ar_member("control.tar.gz", &control_tar));
    out.extend_from_slice(&ar_member("data.tar.gz", &data_tar));
    out
}

fn temp_deb(name: &str, bytes: &[u8]) -> String {
    let dir =
        std::env::temp_dir().join(format!("sigmaos-aet-test-{}-{}", std::process::id(), name));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{name}.deb"));
    std::fs::write(&p, bytes).unwrap();
    p.to_string_lossy().into_owned()
}

fn test_cfg() -> Config {
    // Empty config tree: TempDir empty -> TMPDIR env -> /tmp fallback.
    Config::new()
}

// ---------------------------------------------------------------------------
// check_dep / cmp_version
// ---------------------------------------------------------------------------

#[test]
fn check_dep_truth_table() {
    // Arrange/Act/Assert: each operator against a fixed pair.
    assert!(check_dep("1.0", DEP_GREATEREQ, "1.0"));
    assert!(check_dep("1.0", DEP_LESSEQ, "1.0"));
    assert!(check_dep("1.0", DEP_EQUALS, "1.0"));
    assert!(!check_dep("1.0", DEP_NOTEQUALS, "1.0"));
    assert!(check_dep("1.1", DEP_GREATER, "1.0"));
    assert!(check_dep("1.0", DEP_LESS, "1.1"));
    assert!(check_dep("2:1.0", DEP_GREATEREQ, "1:9.9")); // epoch wins
    assert!(!check_dep("1.0~beta", DEP_GREATEREQ, "1.0")); // ~ sorts before
                                                           // Empty dep version always satisfies; empty installed never does.
    assert!(check_dep("", DEP_LESS, ""));
    assert!(!check_dep("", DEP_GREATEREQ, "1.0"));
    assert!(check_dep("1.0", DEP_LESS, ""));
}

// ---------------------------------------------------------------------------
// installed_versions (dpkg status subset)
// ---------------------------------------------------------------------------

#[test]
fn installed_versions_filters_and_arch() {
    // Arrange
    let status = "Package: debconf\nStatus: install ok installed\nVersion: 1.5.86\nArchitecture: all\n\n\
                  Package: gone\nStatus: deinstall ok config-files\nVersion: 9.9\nArchitecture: amd64\n\n\
                  Package: half\nStatus: install ok half-configured\nVersion: 2.0\nArchitecture: amd64\n\n";
    let dir = std::env::temp_dir().join(format!("aet-status-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("status");
    std::fs::write(&path, status).unwrap();

    // Act
    let m = installed_versions(&path.to_string_lossy(), "amd64");

    // Assert
    assert_eq!(m.get("debconf").map(String::as_str), Some("1.5.86"));
    assert!(!m.contains_key("gone")); // config-files state excluded
    assert_eq!(m.get("half").map(String::as_str), Some("2.0"));

    // Missing file -> empty map (debconf lookup fails -> E: at CLI level).
    assert!(installed_versions("/nonexistent/status", "amd64").is_empty());
}

// ---------------------------------------------------------------------------
// temp_file naming: <tmpdir>/<pkg>.<prefix>.XXXXXX
// ---------------------------------------------------------------------------

#[test]
fn temp_file_uses_pkg_prefix_and_suffix() {
    // Arrange
    let cfg = test_cfg();
    let diags = Diags::new();

    // Act
    let t = temp_file(&cfg, "mypkg.template", Some(b"hello"), &diags);
    let c = temp_file(&cfg, "mypkg.config", None, &diags);

    // Assert
    let t = t.expect("template temp file");
    let c = c.expect("config temp file");
    assert!(t.contains("mypkg.template."), "{t}");
    assert!(c.contains("mypkg.config."), "{c}");
    assert_ne!(t, c);
    assert_eq!(std::fs::read(&t).unwrap(), b"hello");
    assert!(std::fs::read(&c).unwrap().is_empty());
}

#[test]
fn temp_dir_prefers_configured_value() {
    // Arrange
    let mut cfg = test_cfg();
    cfg.set("APT::ExtractTemplates::TempDir", "/definitely/not/a/dir");

    // Act/Assert: nonexistent dir falls back to TMPDIR or /tmp.
    let d = temp_dir(&cfg);
    assert!(d == "/tmp" || !d.is_empty());
    assert_ne!(d, "/definitely/not/a/dir");
}

// ---------------------------------------------------------------------------
// process_deb end-to-end on synthetic .deb fixtures
// ---------------------------------------------------------------------------

const CONTROL_WITH_TPL: &str = "Package: testpkg\nVersion: 1.0\nArchitecture: amd64\nDepends: debconf (>= 1.0)\nDescription: x\n test\n";
const CONTROL_NODEP: &str =
    "Package: plainpkg\nVersion: 2.0\nArchitecture: amd64\nDescription: x\n test\n";
const TEMPLATES: &str =
    "Template: testpkg/question\nType: boolean\nDefault: true\nDescription: pick one\n";
const CONFIG: &str = "#!/bin/sh\necho hi\n";

fn installed_map() -> std::collections::BTreeMap<String, String> {
    let mut m = std::collections::BTreeMap::new();
    m.insert("debconf".to_string(), "1.5.86".to_string());
    m.insert("testpkg".to_string(), "1.0".to_string());
    m.insert("plainpkg".to_string(), "2.0".to_string());
    m
}

#[test]
fn process_deb_extracts_templates_and_config() {
    // Arrange
    let deb = build_deb(CONTROL_WITH_TPL, Some(TEMPLATES), Some(CONFIG));
    let path = temp_deb("withtpl", &deb);
    let cfg = test_cfg();
    let diags = Diags::new();

    // Act
    let out = process_deb(&path, &cfg, &installed_map(), "1.5.86", "amd64", &diags);

    // Assert
    match out {
        DebOutcome::Done(Some((pkg, ver, tpl, cfgp))) => {
            assert_eq!(pkg, "testpkg");
            assert_eq!(ver, "1.0"); // installed version, not control version
            assert_eq!(std::fs::read(&tpl).unwrap(), TEMPLATES.as_bytes());
            assert_eq!(std::fs::read(&cfgp).unwrap(), CONFIG.as_bytes());
        }
        other => panic!("expected Done(Some), got {other:?}"),
    }
    assert!(!diags.has_error());
}

#[test]
fn process_deb_without_templates_is_skipped() {
    // Arrange
    let deb = build_deb(CONTROL_NODEP, None, None);
    let path = temp_deb("notpl", &deb);
    let cfg = test_cfg();
    let diags = Diags::new();

    // Act
    let out = process_deb(&path, &cfg, &installed_map(), "1.5.86", "amd64", &diags);

    // Assert
    assert!(matches!(out, DebOutcome::Done(None)));
}

#[test]
fn process_deb_unsatisfied_debconf_dep_is_skipped() {
    // Arrange: Depends debconf (>= 9.9) cannot be satisfied by 1.5.86.
    let control = CONTROL_WITH_TPL.replace("(>= 1.0)", "(>= 9.9)");
    let deb = build_deb(&control, Some(TEMPLATES), None);
    let path = temp_deb("depfail", &deb);
    let cfg = test_cfg();
    let diags = Diags::new();

    // Act
    let out = process_deb(&path, &cfg, &installed_map(), "1.5.86", "amd64", &diags);

    // Assert
    assert!(matches!(out, DebOutcome::Done(None)));
}

#[test]
fn process_deb_missing_file_fails() {
    // Arrange/Act
    let cfg = test_cfg();
    let diags = Diags::new();
    let out = process_deb(
        "/nonexistent/nope.deb",
        &cfg,
        &installed_map(),
        "1.5.86",
        "amd64",
        &diags,
    );

    // Assert
    assert!(matches!(out, DebOutcome::GoFailed));
    assert!(diags.has_error());
}

#[test]
fn process_deb_missing_debian_binary_member() {
    // Arrange: ar archive without debian-binary.
    let control_tar = gz(&tar_of(&[("./control", CONTROL_NODEP.as_bytes())]));
    let data_tar = gz(&tar_of(&[]));
    let mut deb = b"!<arch>\n".to_vec();
    deb.extend_from_slice(&ar_member("control.tar.gz", &control_tar));
    deb.extend_from_slice(&ar_member("data.tar.gz", &data_tar));
    let path = temp_deb("nodebbin", &deb);
    let cfg = test_cfg();
    let diags = Diags::new();

    // Act
    let out = process_deb(&path, &cfg, &installed_map(), "1.5.86", "amd64", &diags);

    // Assert: ctor error pending -> extraction gated -> GoFailed.
    assert!(matches!(out, DebOutcome::GoFailed));
    assert!(diags.has_error());
}

// ---------------------------------------------------------------------------
// CLI smoke tests
// ---------------------------------------------------------------------------

#[test]
fn cli_help_version_and_no_args() {
    // Arrange
    let bin = env!("CARGO_BIN_EXE_apt-extracttemplates");

    // Act
    let help = Command::new(bin).arg("--help").output().unwrap();
    let version = Command::new(bin).arg("--version").output().unwrap();
    let no_args = Command::new(bin).output().unwrap();

    // Assert
    assert!(help.status.success());
    let out = String::from_utf8_lossy(&help.stdout);
    assert!(out.contains("Usage: apt-extracttemplates file1 [file2 ...]"));
    assert!(String::from_utf8_lossy(&version.stdout).contains("apt 2.8.4"));
    assert_eq!(no_args.status.code(), Some(1));
}

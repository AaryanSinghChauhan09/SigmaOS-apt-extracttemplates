// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use apt_extracttemplates::{md5_hex, parse_md5sums, verify_all};
use std::process::Command;

#[test]
fn md5sums_parse_and_verify_detects_tampering() {
    // Arrange
    let dir = std::env::temp_dir().join(format!(
        "sigmaos-apt-extracttemplates-it-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let payload = b"sigmaos-ok";
    std::fs::write(dir.join("ok.txt"), payload).unwrap();
    std::fs::write(dir.join("bad.txt"), b"tampered").unwrap();
    let sums = format!(
        "{} {} ./ok.txt\n00000000000000000000000000000000 8 ./bad.txt\n",
        md5_hex(payload),
        payload.len()
    );

    // Act
    let entries = parse_md5sums(&sums);
    let failed = verify_all(&dir, &entries);

    // Assert
    assert_eq!(entries.len(), 2);
    assert_eq!(failed, vec!["./bad.txt"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_help_and_missing_command_exit_codes() {
    // Arrange
    let bin = env!("CARGO_BIN_EXE_apt-extracttemplates");

    // Act
    let help = Command::new(bin).arg("--help").output().expect("help");
    let no_args = Command::new(bin).output().expect("no args");

    // Assert
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("names"));
    assert_eq!(no_args.status.code(), Some(2));
}

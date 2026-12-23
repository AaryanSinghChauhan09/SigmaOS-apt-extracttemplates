# SigmaOS-apt-extracttemplates Component Wiki

apt-extracttemplates(1)-compatible `.deb` template/config extractor —
faithful port of APT 2.8.4 `apt-extracttemplates`: walks the ar archive,
decompresses `control.tar` (gz/xz/zst/lz4/bz2/lzma/none), extracts
`templates`/`config` members, gates on the installed debconf version via
Depends/Pre-Depends, and writes mkstemp files under TMPDIR/
`APT::ExtractTemplates::TempDir`.

## Component contract

- **Provides:** `apt-extracttemplates`, `sigmaos-apt-extracttemplates`
- **Maturity:** Implemented
- **Language:** rust

## Parity status

Differential-verified against `apt-extracttemplates` 2.8.4ubuntu0.1:
~30 scenarios byte-identical (stdout+stderr+exit code) covering all
compressor variants, dependency operators (`<<`,`<=`,`=`,`!=`,`>=`,`>`,
empty), `-t`/`-o`/`-c` options, missing members, and malformed ar/tar
input. Known divergence: corrupt compressed-member diagnostics use a
generic `Read error` instead of codec-specific `gzread:`/`ZSTD:` text.
Re-run the sweep on apt point releases.

## Engineering principles

SigmaOS components follow fleet-wide rules: single responsibility,
fail-fast errors, secure defaults, SOLID/GRASP, DRY/KISS/YAGNI,
AAA + FIRST testing, SigmaOS identity only, GPL-3.0-or-later, and
`#![forbid(unsafe_code)]` outside kernel/driver modules.

## Development & verification

- Run the build/test/lint gates documented in `AGENTS.md` and `README.md`
  before committing (e.g. `cargo build`, `cargo test`,
  `cargo clippy -- -D warnings`, `cargo fmt --check` for Rust crates).
- Agents must read `.agents/skills/sigmaos-apt-extracttemplates-maintenance/SKILL.md` before changing code, tests, manifests, or docs.

## See Also

- [Home](Home.md)
- [SigmaOS connector](https://github.com/AaryanSinghChauhan09/SigmaOS) — fleet registry and hub

---

*This page summarizes registry metadata; implementation status is established from the component repository's source, CI, and release evidence.*

# SigmaOS-apt-extracttemplates

apt-extracttemplates(1)-compatible .deb template/config extractor for debconf; faithful port of the APT 2.8.4 tool.

**Status:** Implemented · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `apt-extracttemplates`, `sigmaos-apt-extracttemplates`
- **Depends on:** none declared
- **Test evidence:** `cargo test 10/10; differential vs apt-extracttemplates 2.8.4 byte-identical across ~30 scenarios (compressors, dep ops, malformed archives, -t/-o/-c)`
- **Next milestone:** Hardware and runtime integration

## Modules

- `config`
- `defaults`

## Overview

`apt-extracttemplates`-compatible `.deb` template/config extractor for
SigmaOS — a faithful port of the APT 2.8.4 tool used by debconf(1) to
decode `templates`/`config` members out of Debian packages.

- **Category:** Package Management
- **Engine:** package_manager
- **Language:** Rust

## Usage

```sh
apt-extracttemplates file1.deb [file2.deb ...]
apt-extracttemplates -t DIR file.deb     # temp output dir (TMPDIR fallback)
apt-extracttemplates -c FILE.deb         # extra apt.conf config file
apt-extracttemplates -o Opt::Key=Val.deb # ad-hoc config option
```

For each `.deb` the tool extracts the `templates` and `config` members
from `control.tar`, writes them to `<tmpdir>/<pkg>.template.XXXXXX` and
`<pkg>.config.XXXXXX`, and prints
`<pkg> <installed-version> <template-path> <config-path>` on stdout —
consumed directly by debconf(1). Packages whose `Depends:`/`Pre-Depends:`
on `debconf` cannot be satisfied by the installed debconf version are
skipped silently.

## Build & Test

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

Tests follow AAA pattern; where the component mirrors a standard Debian
tool, output is verified byte-identical against the reference
implementation.

## Packaging

`scripts/build-deb.sh` builds the binary with cargo and packs it as
`sigmaos-apt-extracttemplates_<ver>_<arch>.deb` via `dpkg-deb` for the SigmaOS Debian
overlay (`SigmaOS-pkgs-deb`, suite `trixie-sigmaos`). The binary
installs as `/usr/bin/sigmaos-apt-extracttemplates` — deliberately **not** the
upstream archive name — so it cannot collide with the corresponding
Debian package. `tests/build-deb.sh` verifies the package. Flags:
`--debug`, `--output=DIR`, `--version=VER` (default `0.1.0-1` from
`Cargo.toml`).

## Debian-track readiness

Ships as `sigmaos-apt-extracttemplates` in the `trixie-sigmaos` apt overlay — open
release gates (signed publish, HTTPS hosting, installed-system
verification) are tracked in `STATUS.md` "Debian-track readiness".

## What's next

- Declared next milestone: Hardware and runtime integration
- Harden edge cases, extend differential tests against the reference behavior, and wire the component into the ISO image / dependent suites.
- Agent entry points: `AGENTS.md` (rules), `STATUS.md` (current state + fleet connections), `COMPONENT.toml` (contract), `wiki/` (full docs).

## See Also

- [SigmaOS-pkgs-deb](https://github.com/AaryanSinghChauhan09/SigmaOS-pkgs-deb) — overlay publish pipeline
- [SigmaOS-apt](https://github.com/AaryanSinghChauhan09/SigmaOS-apt) — apt front-end
- [SigmaOS-dpkg](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg) — dpkg core

## Links

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-apt-extracttemplates)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)

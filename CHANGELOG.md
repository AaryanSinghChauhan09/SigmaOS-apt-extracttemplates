# Changelog

## Unreleased

### Added

- faithful port of apt-extracttemplates(1) — ar/tar walk, compressor chain, debconf dep gating, differential-verified vs APT 2.8.4 (2026-12-23)
- ship changelog.Debian.gz in .deb payload (2026-12-20, `0891110`)
- add .deb packaging for the SigmaOS Debian overlay (2026-12-20, `037628c`)
- real apt-extracttemplates CLI — names/show/pkg over Templates index (2026-12-04, `7debf36`)

### Fixed

- strip ELF payload and repair changelog test (2026-12-20, `3621d5d`)
- reference common-licenses/GPL-3 in copyright (2026-12-20, `3c6ecd9`)
- enforce forbid(unsafe_code) in bin, add SPDX, replace dummy test with AAA tests (2026-12-19, `9367d37`)
- --help prints usage to stdout and exits 0 (2026-12-14, `11aec40`)
- Fix md5 dep (md-5) and test fixtures (2026-12-09, `96e6111`)

### Changed

- Refresh AI-AGENT-STATUS.md (2026-12-09, `eea55c1`)
- Extend Templates parser to full index fields + md5sums verification (2026-12-09, `ecf11f4`)
- apt-extracttemplates: preserve extended-description line structure (2026-12-09, `6200567`)
- Remove wiki staging files (docs live in GitHub Wiki) (2026-11-21, `e5df896`)

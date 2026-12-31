# Changelog

Every notable change to VanSpeak, newest first. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the versions follow [Semantic Versioning](https://semver.org/). Each release's section is written by the release pull request from the conventional commits since the previous release ([release/README.md](release/README.md)); the release's own narrative is in `release/notes/`.

## [Unreleased]

## [6.25.0](https://github.com/peaink/peaink/compare/v6.24.1...v6.25.0) - 2026-12-31

### Added

- *(commit)* commit one settings file under a given message; the move to the Mac app reads only the current setting names ([#60](https://github.com/peaink/peaink/pull/60))

## [6.24.1](https://github.com/peaink/peaink/compare/v6.24.0...v6.24.1) - 2026-12-31

### Fixed

- *(keyterms)* commit changes made close together, one after the other ([#58](https://github.com/peaink/peaink/pull/58))

## [6.24.0](https://github.com/peaink/peaink/compare/v6.23.2...v6.24.0) - 2026-12-30

### Added

- *(dictation)* say that the microphone is very quiet, and log each recording's levels ([#56](https://github.com/peaink/peaink/pull/56))

## [6.23.2](https://github.com/peaink/peaink/compare/v6.23.1...v6.23.2) - 2026-12-30

### Fixed

- *(dictation)* the Mac's key-term panel stays at 25 MB; two D-Bus advisories closed on Linux; Rust 1.101.0 ([#54](https://github.com/peaink/peaink/pull/54))

### Other

- update Cargo.lock dependencies

## [6.23.1](https://github.com/peaink/peaink/compare/v6.23.0...v6.23.1) - 2026-12-28

### Fixed

- *(dictation)* keep a copy made while the app saves the clipboard; GNOME uninstall leaves no empty setting ([#52](https://github.com/peaink/peaink/pull/52))

## [6.23.0](https://github.com/peaink/peaink/compare/v6.22.2...v6.23.0) - 2026-12-27

### Added

- *(dictation)* three-finger trackpad press on the Mac; Linux screen-reader follow-up ([#50](https://github.com/peaink/peaink/pull/50))

## [6.22.2](https://github.com/peaink/peaink/compare/v6.22.1...v6.22.2) - 2026-12-26

### Fixed

- *(dictation)* whole dictations on macOS 27, whose voice trigger muted the built-in mic ([#48](https://github.com/peaink/peaink/pull/48))

## [6.22.1](https://github.com/peaink/peaink/compare/v6.22.0...v6.22.1) - 2026-12-23

### Fixed

- *(dictation)* app restart also restarts the agent when its settings changed ([#46](https://github.com/peaink/peaink/pull/46))

## [6.22.0](https://github.com/peaink/peaink/compare/v6.21.1...v6.22.0) - 2026-12-22

### Added

- *(dictation)* read and write only the app's own names ([#44](https://github.com/peaink/peaink/pull/44))

## [6.21.1](https://github.com/peaink/peaink/compare/v6.21.0...v6.21.1) - 2026-12-22

### Fixed

- *(mac)* say why the microphone was refused; carry a bare install's settings into the app ([#42](https://github.com/peaink/peaink/pull/42))

## [6.21.0](https://github.com/peaink/peaink/compare/v6.20.4...v6.21.0) - 2026-12-21

### Added

- proxy mode for the ChatGPT engine, a static key and no sign-in ([#40](https://github.com/peaink/peaink/pull/40))

## [6.20.4](https://github.com/peaink/peaink/compare/v6.20.3...v6.20.4) - 2026-12-16

### Fixed

- *(keyterm-panel)* the Mac panel never makes its helper the front process ([#38](https://github.com/peaink/peaink/pull/38))

## [6.20.3](https://github.com/peaink/peaink/compare/v6.20.2...v6.20.3) - 2026-12-16

### Fixed

- *(keyterm-panel)* a paste pressed right after the panel opens is never lost on the Mac ([#36](https://github.com/peaink/peaink/pull/36))

## [6.20.2](https://github.com/peaink/peaink/compare/v6.20.1...v6.20.2) - 2026-12-16

### Fixed

- *(keyterm-panel)* the panel's saves reach the app's log on the Mac ([#34](https://github.com/peaink/peaink/pull/34))

## [6.20.1](https://github.com/peaink/peaink/compare/v6.20.0...v6.20.1) - 2026-12-16

### Fixed

- *(keyterm-panel)* keys typed right after the panel opens are kept, in order ([#32](https://github.com/peaink/peaink/pull/32))

## [6.20.0](https://github.com/peaink/peaink/compare/v6.19.0...v6.20.0) - 2026-12-16

### Added

- *(keyterm-panel)* the kind menu filters the list, with the live search ([#30](https://github.com/peaink/peaink/pull/30))

## [6.19.0](https://github.com/peaink/peaink/compare/v6.18.0...v6.19.0) - 2026-12-15

### Added

- *(keyterm-panel)* paste, live search and adding terms while recording ([#28](https://github.com/peaink/peaink/pull/28))

## [6.18.0](https://github.com/peaink/peaink/compare/v6.17.0...v6.18.0) - 2026-12-15

### Changed

- the source as it was before the key-term panel's paste, live search and recording changes (tests, gates, the release command, and the secure connection resumed across dictations); the export pull request ([#26](https://github.com/peaink/peaink/pull/26)) was titled after changes that are in 6.19.0

## [6.17.0](https://github.com/peaink/peaink/compare/v6.16.0...v6.17.0) - 2026-12-13

### Added

- *(linux)* edit key terms from a panel under the dictation pill ([#24](https://github.com/peaink/peaink/pull/24))

## [6.16.0](https://github.com/peaink/peaink/compare/v6.15.0...v6.16.0) - 2026-12-13

### Added

- *(windows)* edit key terms from a panel beside the dictation pill ([#22](https://github.com/peaink/peaink/pull/22))

## [6.15.0](https://github.com/peaink/peaink/compare/v6.14.1...v6.15.0) - 2026-12-13

### Added

- *(mac)* edit key terms from a panel under the dictation pill ([#20](https://github.com/peaink/peaink/pull/20))

## [6.14.1](https://github.com/peaink/peaink/compare/v6.14.0...v6.14.1) - 2026-12-13

### Fixed

- *(keyterms)* lint and list read a host overlay's keyterms as the app does ([#18](https://github.com/peaink/peaink/pull/18))

## [6.14.0](https://github.com/peaink/peaink/compare/v6.13.10...v6.14.0) - 2026-12-13

### Added

- *(keyterms)* keep up to 300 names and terms ([#16](https://github.com/peaink/peaink/pull/16))

## [6.13.10](https://github.com/peaink/peaink/compare/v6.13.9...v6.13.10) - 2026-12-13

### Fixed

- *(mac)* the self-test's wakeups check reads a persistent rise, not one busy minute ([#14](https://github.com/peaink/peaink/pull/14))

## [6.13.9](https://github.com/peaink/peaink/compare/v6.13.8...v6.13.9) - 2026-12-12

### Fixed

- *(mac)* the app's status names the background agent that serves ([#12](https://github.com/peaink/peaink/pull/12))

## [6.13.8](https://github.com/peaink/peaink/compare/v6.13.7...v6.13.8) - 2026-12-12

### Fixed

- *(mac)* a Homebrew upgrade hands dictation to the new version with no gap ([#10](https://github.com/peaink/peaink/pull/10))

## [6.13.7](https://github.com/peaink/peaink/compare/v6.13.6...v6.13.7) - 2026-12-12

### Fixed

- *(linux)* the pill stays clear of panels and reports its cancel control where it is ([#8](https://github.com/peaink/peaink/pull/8))

## [6.13.6](https://github.com/peaink/peaink/compare/v6.13.5...v6.13.6) - 2026-12-12

### Fixed

- *(config)* config path names the file each customization is edited in ([#6](https://github.com/peaink/peaink/pull/6))

### Other

- update Cargo.lock dependencies

## [6.13.5](https://github.com/peaink/peaink/compare/v6.13.4...v6.13.5) - 2026-12-12

### Fixed

- *(mac)* an upgrade hands the background agent over with no gap ([#4](https://github.com/peaink/peaink/pull/4))

## [6.13.4](https://github.com/peaink/peaink/compare/v6.13.3...v6.13.4) - 2026-12-12

### Fixed

- *(mac)* a dictation's paste puts the person's clipboard back ([#2](https://github.com/peaink/peaink/pull/2))

## [6.13.3](https://github.com/peaink/peaink/releases/tag/v6.13.3) - 2026-12-11

### Other

- the first public tree of VanSpeak

## 6.13.2 - 2026-12-11

6.13.1 and 6.13.2 were published from this repository's second copy, which was recreated with a fresh history on 2026-12-11 because two of its commits were dated in a local time zone instead of UTC. Their release pages, downloads and attestations went with it, and the pull request their entries named is not this repository's; 6.13.3 is the first release of the third copy and carries everything they did.

### Fixed

- *(devices)* device profiles ship off; one settings line turns one on

## 6.13.1 - 2026-12-11

### Other

- the first public tree of VanSpeak

## 6.13.0 - 2026-12-11

6.12.0, 6.12.1 and 6.13.0 were published from this repository's first copy, which was recreated with a fresh history on 2026-12-11. Their release pages, downloads and attestations went with it, and the pull requests their entries named are not this repository's; 6.13.1 is the first release of the recreated repository and carries everything they did.

### Added

- device buttons through device profiles, and a cancel control on the recording pill

### Fixed

- *(release)* verify-brew trusts the tap; dictation-core passes clippy::all

## 6.12.1 - 2026-12-10

### Fixed

- *(inkwire)* the resource padding in build.rs uses is_multiple_of

## 6.12.0 - 2026-12-10

### Other

- the first public tree of VanSpeak

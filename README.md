# VanSpeak

Dictation for every app: speak, and the text is typed where you are writing.

VanSpeak runs quietly in the background on macOS, Windows and Linux. Start and stop a dictation with a double tap (Left Option on the Mac, Left Alt on Linux) or the Copilot key on Windows; the text is typed where your cursor is. Around the transcript it adds what dictation alone lacks: custom spellings for the words you use, a short list of keyterms, optional polish styles that turn speech into tidy text, text snippets, global hotkeys, and a display name of your own.

## Install

Every release on the Releases page (https://github.com/peaink/peaink/releases) lists the ways to install it on each system, with the checksums and build attestations to verify each download. The Mac app is signed with VanSpeak's own certificate and not yet notarised, so macOS asks once (System Settings, Privacy & Security, Open Anyway) and then asks for the microphone and Accessibility.

## Your settings

The app runs on built-in defaults; your own snippets, spellings, keyterms, polish styles and hotkeys go in your settings folder, never in this repository. `examples/SETTINGS.md` explains it: the settings folder first, a private repository from the starter template or a cloud-drive folder for several computers, and why you should never fork this repository for your settings.

## Building

You need a current stable Rust toolchain (rustup) and, for the tests, [Bun](https://bun.sh). The versions the maintainers use are in `.prototools`.

| System  | Build                                                                       | What it makes                                                                                                     |
| ------- | --------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| macOS   | `bash tool/build.sh`                                                        | the app's binary, staged as `.build/release/dictation`; `bash packaging/mac/bundle.sh` wraps it as the app bundle |
| Windows | `bash packaging/windows/build.sh` (on macOS or Linux, with cargo-xwin)      | `dist/dictation.exe`                                                                                              |
| Linux   | `bash linux/build-static.sh` (inside a Linux machine, with the musl target) | a static `dictation` binary                                                                                       |

The release itself is built, signed and published by `.github/workflows/release.yml`; `release/README.md` describes it.

## Testing

The local gate is `tool/gate smoke` (every change) and `tool/gate release` (before a release), which run the moon projects in `.moon/workspace.yml`; each task also runs on its own:

```sh
cargo test --locked -p dictation-core --features opus     # the shared core, on any system
cargo test --locked -p dictation -p dictation-win          # the Windows and Linux binary and the Windows adapters (host build)
cargo test --locked -p dictation-mac                       # macOS
cargo test --locked -p dictation-linux                     # Linux
bash tool/windows-under-wine.sh                            # the Windows build's own tests under Wine, on a Linux host
```

The Mac's black-box suites (`tool/test-*.sh`) drive the built binary with stand-ins for every outside service; `crates/mac/tool/gate.sh` runs them. On Linux, `linux/test/e2e.sh` runs a whole dictation in a throwaway desktop session; run it in a disposable Linux machine, never on your own desktop.

## The privacy check

Nothing personal and no secret goes into this repository: `tool/privacy-check` refuses it. It needs [Bun](https://bun.sh), [gitleaks](https://github.com/gitleaks/gitleaks), [trufflehog](https://github.com/trufflesecurity/trufflehog) and [uv](https://docs.astral.sh/uv/) (which runs detect-secrets at a pinned version); the release workflow installs the same versions from `release/tools.toml`.

```sh
git config core.hooksPath tool/hooks    # once per clone: the check runs before every commit (staged files) and push (whole tree)
tool/privacy-check                      # every tracked file as staged
tool/privacy-check --rev HEAD           # a commit's whole tree, as the pre-push hook and the release do
tool/privacy-check --help=json          # every flag
```

Its layers: text files only; in the shipped examples and the test fixtures, every value an approved placeholder and every name an invented one from `tool/privacy/vocabulary.toml`; no secret anywhere (gitleaks, trufflehog, detect-secrets). Maintainers add one more layer, which looks for text copied from their own customization files: they name those files once per clone (`git config --add privacy.exactSource ~/.config/dictation`), and the files are hashed in memory for each run, never written anywhere. A finding is fixed in the source; the check has no inline way to silence one.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Every commit is signed off under the Developer Certificate of Origin, and every change passes the privacy check before it is pushed.

## Security

See [SECURITY.md](SECURITY.md) to report a vulnerability privately.

## License

MIT, copyright 1489258 B.C. LTD.. See [LICENSE](LICENSE) and our [promise](PROMISES.md) that it stays MIT.

# The Mac shell's specifications, moved from the retired Swift bridge

The Swift bridge (`inkwire/Sources/inkwire/`) was retired on 2026-11-30; its sources are at tag `inkwire-mac/v6.1.0`. Several of its file headers were the written specification that docs, tests and the Rust ports pointed to ("the header of X.swift is the schema reference"). Those headers are here, verbatim, so the rules stay in the tree. Every other `X.swift` that a comment still names is provenance only: read it at the tag (`git show inkwire-mac/v6.1.0:inkwire/Sources/inkwire/X.swift`).

| Retired Swift file | Specification | Rust implementation |
| --- | --- | --- |
| `Hotkeys.swift` | [`hotkeys.md`](./hotkeys.md) | `crates/mac/src/hotkeys.rs`, `crates/mac/src/mac/hotkeys.rs` |
| `HotkeySteps.swift` | [`hotkeys.md`](./hotkeys.md) | `crates/mac/src/hotkeys.rs (steps)`, `crates/mac/src/mac/hotkeys.rs (runner)` |
| `HotkeyChooser.swift` | [`hotkeys.md`](./hotkeys.md) | `crates/mac/src/hotkeys.rs (choices)`, `crates/mac/src/mac/menu_helper.rs` |
| `SnippetSource.swift` | [`snippets-toml.md`](./snippets-toml.md) | `crates/mac/src/snippet_source.rs` |
| `AppleTextReplacements.swift` | [`snippets-toml.md`](./snippets-toml.md) | `crates/mac/src/snippet_source.rs (rules`, `planner)`, `crates/mac/src/mac/apple_tr.rs (the store)` |
| `SnippetRecognizer.swift` | [`snippet-matcher.md`](./snippet-matcher.md) | `crates/mac/src/recognizer.rs`, `crates/mac/src/mac/tap.rs` |
| `VoiceSend.swift` | [`voice-send.md`](./voice-send.md) | `crates/core/src/voice_send.rs` (in crates/mac until 2026-12-08), `crates/mac/src/mac/voice.rs` |
| `ChatGPTDictation.swift` | [`chatgpt-dictation.md`](./chatgpt-dictation.md) | `crates/mac/src/mac/dictation.rs`, `crates/mac/src/mac/gpt.rs`, `dictation-core dictation.rs and chatgpt/` |
| `RecorderGate.swift` | [`recorder-gate.md`](./recorder-gate.md) | `crates/mac/src/mac/recorder.rs`, `crates/mac/src/mac/daemon.rs (tap watchdog)` |
| `ClipboardKeeper.swift` | [`clipboard-keeper.md`](./clipboard-keeper.md) | `crates/mac/src/mac/keeper.rs` |
| `TranscribeFileCLI.swift` | [`transcribe-file.md`](./transcribe-file.md) | `crates/mac/src/mac/transcribe_cli.rs` |
| `LiveSelfTest.swift` | [`live-self-test.md`](./live-self-test.md) | `crates/mac/src/mac/self_test.rs` |

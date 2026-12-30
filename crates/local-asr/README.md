# The local speech engine

Qwen3-ASR run on the person's own computer by [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp), as an optional speech engine. **Not offered yet:** everything here is behind the Cargo feature `local-asr`, which no public build turns on. This file is the design in short; every rule lives in the code it names.

## What runs where

| Part              | Where                                   | What it does                                                                                                                                                                                                                                |
| ----------------- | --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The model catalog | `crates/core/src/local_asr/catalog.rs`  | Qwen3-ASR-0.6B (the default, preselected on every computer) and 1.7B (a choice for computers with 16 GB of memory or more), Q8_0 GGUF, each file pinned by repository revision, size and SHA-256; the words the picker shows (download size, memory need).                                    |
| The download      | `crates/core/src/local_asr/download.rs` | Only on the person's choice: HTTPS from the pinned revision, hashed while written to `<file>.part`, checked, synced and renamed; resumes after an interruption, refuses a full disk, deletes a damaged file. Checked again before each use. |
| The protocol      | `crates/core/src/local_asr/protocol.rs` | One JSON object per line between the app and the helper; the recording goes by path.                                                                                                                                                        |
| The engine        | `crates/core/src/local_asr/engine.rs`   | The `Transcriber` the dictation uses: starts the helper for the first dictation, enforces the deadlines, turns every failure into a sentence.                                                                                               |
| Long recordings   | `crates/core/src/local_asr/pieces.rs`   | Cuts a recording of more than 60 s at pauses into pieces of 10 to 60 s before the engine hears it; `engine.rs` joins their texts.                                                                                                                                          |
| The choice        | `crates/core/src/local_asr/choice.rs`   | config.toml's `[engine]` (`speech = "local"`, `local_model`, `local_idle_s`), where the helper is, one shared engine per process.                                                                                                           |
| The commands      | `crates/core/src/local_asr/cli.rs`      | `dictation local-engine list\|download\|remove\|transcribe`, the same in every binary.                                                                                                                                                      |
| The helper        | `crates/local-asr/` (this crate)        | `dictation-local-asr`: transcribe.cpp in a process of its own, the processor check, the idle exit.                                                                                                                                          |

## Lifetime

The helper never runs inside the app: it starts for the first dictation that uses the engine, transcribes one recording at a time (a second dictation waits its turn on the same helper), and exits after 300 s without a request, or when its standard input closes, so every byte of the model's memory goes back to the system. A crash, a stop or a lack of memory costs that attempt only; the recording is never touched, the person reads what happened and can try again or choose another engine, and the app never switches engines by itself. A transcription (each piece of a long recording by itself) that passes 60 s plus 3 s per second of audio is stopped.

## Long recordings

On minutes of speech in one go the engine makes far more errors than on the same speech in short pieces, sometimes gives no text at all, and needs about three times the memory. So the app cuts a recording of more than 60 s into pieces of 10 to 60 s and gives them to the helper one after the other; a shorter one goes as it is.

- **Where it cuts:** in the quietest half second between 10 and 60 s after the last cut, at its quietest moment. There is no volume limit, so a quiet microphone and a loud room are cut alike, and speech without a pause is cut at its weakest moment.
- **Nothing is dropped:** the pieces are the whole recording, sample for sample, silence and quiet speech included. The pieces do not overlap, so no word can be written twice.
- **The join:** the texts in order, with a space only between two characters that are not Chinese, Japanese or Korean.
- **When the engine fails on a piece,** the app tries it again in two halves, and each half once more. If a part still fails, the whole dictation fails with a sentence that names the part ("from 1:20 to 1:33"), and the recording is kept. A text with a gap is never handed over, because it could be sent before anyone notices. A piece the engine answers with no text at all is tried in two halves too, and only then taken as a part where nobody spoke.
- **The piece being heard** is a file of its own in the model's folder, readable by this user only and removed at once.

## Files

Models and the helper's log live in `local-asr/` in the app's own state folder: `~/Library/Application Support/dictation` on the Mac, `%LOCALAPPDATA%\dictation` on Windows, `~/.local/share/dictation` on Linux. Never the settings folder, which may be shared between computers.

## Building it

`bash release/local-asr/build.sh mac|windows|linux [--cpu v3|v2]`. The Mac helper uses Metal. The Windows helper is cross-built with cargo-xwin and the static C runtime, so it needs no VC++ runtime. The Linux helper is fully static against musl, built with a pinned musl C++ toolchain, since the -sys crate compiles ggml's C++ from source. Both x86-64 helpers are built for x86-64-v3 (AVX2, FMA, F16C), and the helper refuses an older processor with a sentence before it loads anything. Every build needs CMake.

## Licences

transcribe.cpp is MIT; it vendors ggml, miniz and Silero VAD, each MIT, and the build copies its `THIRD-PARTY-LICENSES.md` beside the helper. The Qwen3-ASR weights are Apache-2.0; their `LICENSE` and `NOTICE` (the GGUF conversion's notice) are pinned in the catalog and downloaded with them.

## The gate

A public build compiles none of this: `tool/test-local-asr-hidden.sh` checks that the shipped binary holds none of the engine's words (its command, its download host, its helper's name) and that `config check` calls `[engine]` an unknown key, and that a build with `--features local-asr` holds all of them.

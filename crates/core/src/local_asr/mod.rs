//! The local speech engine: Qwen3-ASR run on the person's own computer by a helper process, never inside the
//! resident (design: `crates/local-asr/README.md`). Built only with the `local-asr`
//! feature, which no public release turns on yet (stage 1 of the owner's 2026-12-25 approval).
//!
//! The parts, each with its own tests:
//! - [`catalog`]: the models a person may choose, pinned by repository revision, size and SHA-256, with the plain
//!   words the picker shows (download size, memory need) and the choice by the computer's memory.
//! - [`download`]: fetching a model on the person's choice: HTTPS from the pinned revision, hashed while it is
//!   written to `<file>.part`, checked against the pin, then renamed into place. Progress, cancel, resume after an
//!   interruption, and a full disk that leaves the person a clear message.
//! - [`protocol`]: the helper's protocol, one JSON object per line on its standard input and output.
//! - [`engine`]: [`engine::LocalEngine`], the [`crate::transcriber::Transcriber`] that starts the helper for the first
//!   dictation, hands it the recording's path, and lets it exit after an idle time. A helper that crashes, is
//!   stopped or runs out of memory costs that one attempt, never the recording: the error says so and the person
//!   can try again or choose another engine. The engine never switches to another engine by itself.
//! - [`choice`]: config.toml's `[engine]` setting, where the helper is, and the one shared engine per process.
//! - [`cli`]: `dictation local-engine list|status|download|use|stop-using|remove|transcribe`, the same verbs in every binary.
//! - [`fit`]: whether this computer can run it (processor, memory, disk), checked before anything is fetched.
//! - [`helper`]: the helper program, downloaded with the model from this app's own release, pinned by SHA-256 in the
//!   app, kept in step across app updates.
//! - [`pieces`]: a long recording cut at pauses into short pieces before the engine hears it.
//! - [`setting`]: writing the person's choice into config.toml's `[engine]`, only on their press.
//! - [`screen`]: the engine's screen, the same on every system; each shell draws its [`screen::View`].
//!
//! Nothing here reads the environment or picks folders: each shell passes its own state folder and the helper's
//! path, as for every other backend.

pub mod catalog;
pub mod choice;
pub mod cli;
pub mod download;
pub mod engine;
pub mod fit;
pub mod helper;
pub mod pieces;
pub mod protocol;
pub mod screen;
pub mod setting;
#[cfg(unix)]
pub mod sys;

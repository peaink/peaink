//! dictation-core: the logic the Mac, Windows and Linux binaries share, written once.
//! Decision 2026-11-26 (operator): two hand-written implementations of one contract drift
//! (the first Windows port of the custom spelling disagreed with the Mac on 1.1 % of
//! realistic texts), so each shared rule lives here and every binary runs it.
//!
//! - [`custom_spelling`]: `custom-spelling.toml`, its validation, matcher and canonical writer.
//! - [`cli`]: the `dictation custom-spelling lint|apply|export|check|write` verbs, so the Snippets
//!   app's Custom spelling view gets the same bytes from either binary.
//! - [`add`]: `dictation add <kind>`: one entry checked and written as a file of its own in a drop-in
//!   folder, committed and pushed when the settings folder is a git clone.
//! - [`audio`]: the silence gate, measured on a recording before it is uploaded.
//! - `opus` (feature `opus`): the upload in Ogg Opus, about an eighth of the WAV's bytes.
//! - [`chatgpt`]: the person's own ChatGPT account: device-code sign-in, token refresh and
//!   transcription, behind two seams each shell fills in (HTTP and the secret store).
//! - [`chunk_join`]: the long recording's chunk plan and the join of its chunks' transcripts
//!   (Smith-Waterman on normalised words), from the Mac's ChunkJoin.swift.
//! - [`display_name`]: the name the app shows on every surface (default brand.toml's display name), a user
//!   setting in the config folder: its rules (trim, 32 visible characters, no control
//!   characters), the file and the `dictation display-name` verbs.
//! - [`double_metaphone`]: a word's Double Metaphone codes for the keyterms' "sounds like" score.
//! - [`double_tap`]: the double tap of Option (Alt) that starts and stops a dictation, from the
//!   Mac's Swift, for every shell with such a key.
//! - [`folders`]: where the settings folder is (`DICTATION_CONFIG_DIR`, the app's setting in the state folder,
//!   the default) and how a folder in a cloud drive is read (placeholders, sync-conflict copies).
//! - [`env`]: environment variables (`DICTATION_X`, brand.toml's prefix); the shells read every variable through it.
//! - [`dictation`]: the dictation lifecycle (record, transcribe, polish, deliver, cancel) as a
//!   pure state machine each shell drives.
//! - [`actions`]: the named actions every trigger calls (`toggle`, `start`, `stop`, `cancel`) and
//!   what each does in the present state.
//! - [`abort`]: one job's abort handle, which closes the sockets of its requests in flight.
//! - [`polish`]: `polish.toml` (shared rules, templates, models), the request body, the streamed
//!   answer and the backstop, moved from the Mac shell (2026-11-29) so Windows polishes from the same file.
//! - [`polish_models`]: every polish style on the newest model of its family in the account's own
//!   Codex model list (fetched at most daily, cached; the configured name as the fallback).
//! - [`polish_styles`]: the polish styles (the templates plus Raw) every pill shows, their numbers,
//!   next/previous, the capture's quick keys and the stop line.
//! - [`layers`]: the settings folder: built-in defaults compiled in from `inkwire/examples/`, the person's
//!   files layered over them (merge rules, versions, file:line:column problems), `config.toml`, `adopt`.
//! - [`kept`]: a value built from files, kept until one of them changes (path, size, time).
//! - [`digital_silence`]: stretches of exact zero samples in a recording (a muted input, not a quiet room).
//! - [`idle_drop`]: a value shared while in use and briefly after, then dropped (the HTTP adapters' one agent).
//! - [`queue`]: the file names and text of the queue the Mac writes for another machine to
//!   type.
//! - [`time`]: the clock port (wall and monotonic time) and RFC 3339 timestamps.
//! - [`transcriber`]: the transcription seam: the `Transcriber` port, its error kinds, and
//!   the rules every backend shares (silence gate, trimming, an empty answer).
//! - [`gpt_chain`]: what a shell does with the person's ChatGPT account around one recording, behind its
//!   [`gpt_chain::Shell`] port: a recording of any length transcribed (one request, or ffmpeg's chunks joined), and
//!   the polish with the model fallback (the newest of each family, refused models remembered per account).
//! - [`switches`]: the switch files (`gpt-dictate`, `voice-send`, `snippets-*`) and their environment overrides.
//! - [`voice_send`]: a closing thank-you found, scrubbed when it is pure courtesy, and voice-send's verdict.
//! - [`unicode_props`]: the few Unicode properties voice-send and the Mac's snippet checks look up, as tables.
//! - `speech_server` (feature `speech-server`, Unix): the OpenAI-compatible speech endpoint Orca's microphone uses
//!   (`orca-speech serve`), the Mac's and the Linux binary's one implementation.
//!
//! Proof that both binaries behave as the Swift original did: `conformance/` (golden
//! vectors written by the Swift implementation, the Mac's own test suite, a live diff).

pub mod abort;
pub mod actions;
pub mod add;
pub mod audio;
pub mod brand;
pub mod chatgpt;
pub mod chunk_join;
pub mod cli;
mod commit_queue;
pub mod custom_spelling;
pub mod devices;
pub mod dictation;
pub mod display_name;
pub mod double_metaphone;
pub mod double_tap;
pub mod env;
pub mod folders;
pub mod gpt_chain;
pub mod digital_silence;
pub mod idle_drop;
pub mod keyterm_panel;
pub mod keyterms;
pub mod last_good;
pub mod layers;
pub mod kept;
#[cfg(feature = "local-asr")]
pub mod local_asr;
#[cfg(feature = "opus")]
pub mod opus;
pub mod pill_spot;
pub mod placement;
pub mod trackpad;
pub mod tray;
pub mod polish;
pub mod polish_models;
pub mod polish_styles;
pub mod queue;
pub mod speech_endpoint;
#[cfg(all(feature = "speech-server", unix))]
pub mod speech_server;
pub mod switches;
pub mod time;
pub mod transcriber;
pub mod trigger_prefix;
pub mod unicode_props;
pub mod voice_send;

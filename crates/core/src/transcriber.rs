//! The transcription seam (owner's decision 5.7, 2026-11-28): every Inkwire asks a
//! [`Transcriber`] for text, and ChatGPT ([`crate::chatgpt::ChatGpt`]) is the first backend.
//! The ChatGPT endpoint is undocumented and the OAuth client is Codex's, so a replacement must
//! stay cheap: a new backend is one `impl Transcriber`, and the rules every backend shares
//! (the silence gate, trimming, an empty answer) live here in [`transcribe`].
//!
//! Errors keep apart what the person must do about them: the provider failing (retry later),
//! the sign-in being missing or spent (sign in again), the device's own sign-in store or its
//! lock failing (retry; signing in again would not help), and nothing having been heard.
//! Each shell maps [`ErrorKind`] to its own exit codes and messages; the core has none.

use crate::audio::{Levels, Rejection};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The provider was unreachable, timed out or answered with an error: retry later.
    Provider,
    /// The sign-in is missing, spent or refused: sign in again.
    SignIn,
    /// The device's sign-in store or its lock failed: retry once it is fixed.
    Store,
    /// Nothing was heard: a silent or very quiet recording ([`Cause::VeryQuiet`]), or the provider found no speech.
    NothingHeard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    /// What happened on the wire, when the backend knows: a shell that words each case for its
    /// person (the Linux seat's Chinese messages) reads this, never the English message.
    pub cause: Cause,
}

/// The cause of an error, on the wire or in the recording (independent of [`ErrorKind`], which says what to do).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Cause {
    #[default]
    Unknown,
    /// The device's own settings for the backend are missing or unreadable.
    Settings,
    /// No answer in time.
    Timeout,
    /// No connection (network down, the tailnet not up, a refused port).
    Unreachable,
    /// The server answered with this HTTP status.
    Http(u16),
    /// The recording was not sent: it holds some sound, but too quiet for the silence gate
    /// ([`Rejection::VeryQuiet`]). Its kind is [`ErrorKind::NothingHeard`].
    VeryQuiet,
}

/// What the person is told about a very quiet recording. It states what was measured and what helps, and stays true
/// when nobody spoke in an ordinary room; a shell with its own language words [`Cause::VeryQuiet`] with this meaning.
pub const VERY_QUIET: &str = "Microphone very quiet: move closer or raise its input volume";

/// The silence gate (audio.rs), the one place that words it: nothing is uploaded from a dead or muted microphone, or
/// from silence in a quiet room.
pub fn gate(levels: &Levels) -> Result<(), Error> {
    match levels.rejection() {
        None => Ok(()),
        Some(Rejection::Silent) => Err(Error::new(ErrorKind::NothingHeard, format!("nothing heard: the microphone was silent ({})", levels.describe()))),
        Some(Rejection::VeryQuiet) => Err(Error::new(ErrorKind::NothingHeard, format!("{VERY_QUIET} ({})", levels.describe())).with_cause(Cause::VeryQuiet)),
    }
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Error { kind, message: message.into(), cause: Cause::Unknown }
    }
    pub fn with_cause(mut self, cause: Cause) -> Self {
        self.cause = cause;
        self
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// A recording to transcribe, described by the caller: the core reads no file. The caller
/// measures the levels ([`crate::audio::wav_file_levels`]) and the size; the shell's HTTP
/// adapter streams the file.
pub struct Upload<'a> {
    /// The recording: a 16 kHz mono 16-bit WAV from a recorder, or (the Mac's long recordings
    /// and its `gpt-dictate transcribe <file>`) any audio file the provider takes; its
    /// extension names the type ([`crate::chatgpt::upload_type`]).
    pub file: &'a Path,
    pub bytes: u64,
    /// None when the file could not be measured: no verdict, and it is sent as before.
    pub levels: Option<&'a Levels>,
}

pub trait Transcriber {
    /// The provider's text for the recording, as it answered (not yet trimmed).
    fn transcribe(&self, upload: &Upload) -> Result<String, Error>;
}

/// Transcribe through `backend` with the rules every backend shares. Ok(text) is trimmed and
/// not empty.
pub fn transcribe(backend: &dyn Transcriber, upload: &Upload) -> Result<String, Error> {
    if let Some(levels) = upload.levels {
        gate(levels)?;
    }
    let text = backend.transcribe(upload)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(Error::new(ErrorKind::NothingHeard, "ChatGPT heard nothing"));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Canned(Result<String, Error>, Cell<u32>);
    impl Transcriber for Canned {
        fn transcribe(&self, _: &Upload) -> Result<String, Error> {
            self.1.set(self.1.get() + 1);
            self.0.clone()
        }
    }

    fn upload<'a>(levels: Option<&'a Levels>) -> Upload<'a> {
        Upload { file: Path::new("a.wav"), bytes: 10, levels }
    }

    #[test]
    fn the_shared_rules_apply_to_any_backend() {
        let b = Canned(Ok("  hello \n".into()), Cell::new(0));
        assert_eq!(transcribe(&b, &upload(None)).unwrap(), "hello");
        let b = Canned(Ok(" \n ".into()), Cell::new(0));
        assert_eq!(transcribe(&b, &upload(None)).unwrap_err().kind, ErrorKind::NothingHeard);
        let b = Canned(Err(Error::new(ErrorKind::Provider, "down")), Cell::new(0));
        assert_eq!(transcribe(&b, &upload(None)).unwrap_err().kind, ErrorKind::Provider);
    }

    #[test]
    fn a_silent_recording_never_reaches_the_backend() {
        let silent = crate::audio::wav_levels(&crate::audio::tests::wav(&[(2000, 0.0)], None)[..]).unwrap();
        let b = Canned(Ok("x".into()), Cell::new(0));
        let e = transcribe(&b, &upload(Some(&silent))).unwrap_err();
        assert_eq!(e.kind, ErrorKind::NothingHeard);
        assert!(e.message.starts_with("nothing heard: the microphone was silent (2000 ms of audio, 0 ms above"), "{}", e.message);
        assert_eq!((b.1.get(), e.cause), (0, Cause::Unknown));
        // Some sound, but under the gate: not sent either, and the message says what helps.
        let quiet = crate::audio::wav_levels(&crate::audio::tests::wav(&[(2000, 0.003)], None)[..]).unwrap();
        let e = transcribe(&b, &upload(Some(&quiet))).unwrap_err();
        assert_eq!((e.kind, e.cause, b.1.get()), (ErrorKind::NothingHeard, Cause::VeryQuiet, 0));
        assert!(e.message.starts_with("Microphone very quiet: move closer or raise its input volume (2000 ms of audio, 0 ms above -45 dBFS"), "{}", e.message);
        let speech = crate::audio::wav_levels(&crate::audio::tests::wav(&[(1000, 0.5)], None)[..]).unwrap();
        assert_eq!(transcribe(&b, &upload(Some(&speech))).unwrap(), "x");
    }
}

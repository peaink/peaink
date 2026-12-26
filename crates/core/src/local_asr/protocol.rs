//! The helper's protocol: one JSON object per line, requests on its standard input, answers on its standard output
//! (its standard error is for its log, which never holds transcript text). The recording travels by path, never by
//! value, so neither process holds a copy of the audio it does not need.
//!
//! ```text
//! helper → {"ready":true,"protocol":1,"model":"Qwen3-ASR-0.6B-Q8_0.gguf","backend":"MTL0","load_ms":730,"mem_kib":322560}
//!       or {"ready":false,"kind":"cpu","message":"…"}               (it exits after saying why)
//! app    → {"id":1,"op":"transcribe","wav":"/…/recording.wav"}
//! helper → {"id":1,"ok":true,"text":"…","audio_ms":6025,"wall_ms":393,"mem_kib":322560,"peak_kib":547000}
//!       or {"id":1,"ok":false,"kind":"audio","message":"…"}
//! app    → {"op":"quit"}                                              (or closes the helper's standard input)
//! helper → {"bye":"idle"}                                             (it exits by itself after its idle time)
//! ```
//!
//! `mem_kib` and `peak_kib` are the helper's private memory now and at its peak, each system's own measure (the Mac's
//! footprint, Windows' private bytes, Linux's anonymous resident memory); the weights the runtime maps are file cache
//! and are not in them.
//!
//! A helper started with an older or newer protocol says so in its ready line (`"protocol"`), and the app refuses it
//! rather than guess.

use serde::{Deserialize, Serialize};

/// The protocol version both sides must speak.
pub const VERSION: u32 = 1;

/// What the app asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Request {
    /// Transcribe a 16 kHz mono 16-bit WAV.
    Transcribe { id: u64, wav: String },
    /// Leave now (the helper also leaves when its standard input closes).
    Quit,
}

/// Why something failed, as the person must hear it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The model file is missing, unreadable or not a model this helper runs.
    Model,
    /// The recording could not be read or is not 16 kHz mono 16-bit PCM.
    Audio,
    /// The processor lacks an instruction set this build needs.
    Cpu,
    /// The computer could not find the memory the model needs.
    Memory,
    /// The runtime failed in another way.
    Runtime,
}

/// The helper's first line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ready {
    pub ready: bool,
    #[serde(default)]
    pub protocol: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_kib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// One answer, or the idle goodbye.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Answer {
    Done { id: u64, ok: bool, #[serde(default)] text: String, #[serde(default)] audio_ms: u64, #[serde(default)] wall_ms: u64, #[serde(default)] mem_kib: u64, #[serde(default)] peak_kib: u64, #[serde(default, skip_serializing_if = "Option::is_none")] kind: Option<Kind>, #[serde(default, skip_serializing_if = "Option::is_none")] message: Option<String> },
    Bye { bye: String },
}

impl Answer {
    pub fn text(id: u64, text: String, audio_ms: u64, wall_ms: u64, mem_kib: u64, peak_kib: u64) -> Answer {
        Answer::Done { id, ok: true, text, audio_ms, wall_ms, mem_kib, peak_kib, kind: None, message: None }
    }
    pub fn failed(id: u64, kind: Kind, message: impl Into<String>) -> Answer {
        Answer::Done { id, ok: false, text: String::new(), audio_ms: 0, wall_ms: 0, mem_kib: 0, peak_kib: 0, kind: Some(kind), message: Some(message.into()) }
    }
}

impl Ready {
    pub fn ok(model: String, backend: String, load_ms: u64, mem_kib: u64) -> Ready {
        Ready { ready: true, protocol: VERSION, model: Some(model), backend: Some(backend), load_ms: Some(load_ms), mem_kib: Some(mem_kib), kind: None, message: None }
    }
    pub fn refused(kind: Kind, message: impl Into<String>) -> Ready {
        Ready { ready: false, protocol: VERSION, model: None, backend: None, load_ms: None, mem_kib: None, kind: Some(kind), message: Some(message.into()) }
    }
}

/// One line of JSON for `v`, newline included.
pub fn line<T: Serialize>(v: &T) -> String {
    let mut s = serde_json::to_string(v).expect("protocol values always serialize");
    s.push('\n');
    s
}

/// A 16 kHz mono 16-bit PCM WAV as samples in [-1, 1], the only audio the helper takes (what every recorder writes,
/// [`crate::audio::wav_header`]). Chunks other than `fmt ` and `data` are skipped.
pub fn wav_samples(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut i = 12;
    let mut fmt_ok = false;
    while i + 8 <= bytes.len() {
        let id = &bytes[i..i + 4];
        let n = u32::from_le_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]]) as usize;
        let body = &bytes[i + 8..(i + 8).saturating_add(n).min(bytes.len())];
        if id == b"fmt " {
            if body.len() < 16 {
                return Err("a WAV format chunk too short".into());
            }
            let format = u16::from_le_bytes([body[0], body[1]]);
            let channels = u16::from_le_bytes([body[2], body[3]]);
            let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            let bits = u16::from_le_bytes([body[14], body[15]]);
            if format != 1 || channels != 1 || rate != 16_000 || bits != 16 {
                return Err(format!("the recording is {rate} Hz, {channels} channel(s), {bits}-bit (format {format}); the local engine takes 16 kHz mono 16-bit PCM"));
            }
            fmt_ok = true;
        } else if id == b"data" {
            if !fmt_ok {
                return Err("a WAV data chunk before its format".into());
            }
            return Ok(body.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect());
        }
        i = i.saturating_add(8).saturating_add(n).saturating_add(n & 1);
    }
    Err("a WAV file with no audio".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_round_trip() {
        let r = Request::Transcribe { id: 7, wav: "/tmp/a b.wav".into() };
        assert_eq!(line(&r), "{\"op\":\"transcribe\",\"id\":7,\"wav\":\"/tmp/a b.wav\"}\n");
        assert_eq!(serde_json::from_str::<Request>(line(&r).trim()).unwrap(), r);
        assert_eq!(line(&Request::Quit), "{\"op\":\"quit\"}\n");
        let a = Answer::text(7, "你好\nworld".into(), 6025, 393, 1, 2);
        let l = line(&a);
        assert_eq!(l.matches('\n').count(), 1, "one line whatever the text: {l}");
        assert_eq!(serde_json::from_str::<Answer>(l.trim()).unwrap(), a);
        let f = Answer::failed(8, Kind::Memory, "no room");
        assert_eq!(serde_json::from_str::<Answer>(line(&f).trim()).unwrap(), f);
        assert_eq!(serde_json::from_str::<Answer>("{\"bye\":\"idle\"}").unwrap(), Answer::Bye { bye: "idle".into() });
        let ready = Ready::ok("m.gguf".into(), "CPU".into(), 12, 3);
        assert_eq!(serde_json::from_str::<Ready>(line(&ready).trim()).unwrap(), ready);
        let no = serde_json::from_str::<Ready>("{\"ready\":false,\"kind\":\"cpu\",\"message\":\"no AVX2\"}").unwrap();
        assert_eq!((no.ready, no.kind, no.protocol), (false, Some(Kind::Cpu), 0));
    }

    #[test]
    fn only_16_khz_mono_16_bit_is_taken() {
        let speech = crate::audio::tests::wav(&[(100, 0.5)], None);
        let s = wav_samples(&speech).unwrap();
        assert_eq!(s.len(), 1600);
        assert!(s.iter().any(|v| v.abs() > 0.4));
        let mut stereo = speech.clone();
        stereo[22] = 2;
        assert!(wav_samples(&stereo).unwrap_err().contains("2 channel(s)"));
        assert_eq!(wav_samples(b"RIFF\0\0\0\0WAVE").unwrap_err(), "a WAV file with no audio");
        assert_eq!(wav_samples(b"hello").unwrap_err(), "not a WAV file");
    }
}

//! The cue settings (`cues.toml` in the config folder, read again whenever it changes) and the
//! sound-file scaling behind their volume. Platform-free; `mac/cues.rs` plays the cues.
//!
//! ```toml
//! volume = 0.4   # 0 (no cues) to 1 (the alert volume), default 1
//! ```
//!
//! WHY scaled copies: the cues play through System Sound Services, which plays in
//! systemsoundserverd at the alert volume and has no volume of its own ("Sounds play at the
//! current system audio volume, with no programmatic volume control available", Apple's
//! AudioServicesPlaySystemSound reference). Playing in-process instead (NSSound's `volume`,
//! AVAudioPlayer) costs audio I/O in the bridge (NSSound measured 3.6 MB and blocked the main
//! thread, Cues.swift's WHY). So a volume below 1 plays a copy of the sound with every sample
//! scaled, written once per sound and level and registered like the original: the bridge still
//! holds no audio I/O, and the system's own levels are never touched.

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CueSettings {
    /// 0..=1 of the alert volume.
    pub volume: f32,
}

impl CueSettings {
    /// No file: every cue at the alert volume (the bridge before cues.toml).
    pub const DEFAULT: CueSettings = CueSettings { volume: 1.0 };

    /// For the log: "volume 40%".
    pub fn describe(&self) -> String {
        format!("volume {}%", percent(self.volume))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    volume: Option<f64>,
}

/// cues.toml's text. An unknown key or a volume outside 0..=1 is an error (the caller keeps the
/// settings it had), never a silent default.
pub fn parse(text: &str) -> Result<CueSettings, String> {
    let f: File = toml::from_str(text).map_err(|e| e.message().to_string())?;
    let volume = match f.volume {
        None => 1.0,
        Some(v) if (0.0..=1.0).contains(&v) => v as f32,
        Some(v) => return Err(format!("volume = {v}: wants 0 to 1")),
    };
    Ok(CueSettings { volume })
}

/// The level a cue plays at (whole percent, 1..=100), or why it does not play:
/// `DICTATION_CUES=off` (`env_off`), else the settings' volume.
pub fn decide(env_off: bool, s: &CueSettings) -> Result<u8, String> {
    if env_off {
        return Err("DICTATION_CUES=off".into());
    }
    match percent(s.volume) {
        0 => Err("volume 0 in cues.toml".into()),
        p => Ok(p),
    }
}

/// A volume as whole percent (the scaled copies' key).
pub fn percent(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 100.0).round() as u8
}

/// A copy of an uncompressed integer-PCM AIFF or WAV file (the system sounds are 24-bit AIFF)
/// with every sample multiplied by `factor` (0..=1). Anything else (AIFF-C, float, a truncated
/// file) is an error: the caller then plays nothing rather than the sound at full level.
pub fn scale_sound(bytes: &[u8], factor: f32) -> Result<Vec<u8>, String> {
    let f = factor.clamp(0.0, 1.0);
    let mut out = bytes.to_vec();
    let (data, width, big_endian, unsigned8) = match bytes.get(0..4).zip(bytes.get(8..12)) {
        Some((b"FORM", b"AIFF")) => {
            let comm = chunk(bytes, 12, b"COMM", true).ok_or("AIFF without COMM")?;
            let bits = u16::from_be_bytes(field(bytes, comm.0 + 6)?);
            let ssnd = chunk(bytes, 12, b"SSND", true).ok_or("AIFF without SSND")?;
            let offset = u32::from_be_bytes(field(bytes, ssnd.0)?) as usize;
            ((ssnd.0 + 8 + offset, ssnd.1), bits, true, false)
        }
        Some((b"RIFF", b"WAVE")) => {
            let fmt = chunk(bytes, 12, b"fmt ", false).ok_or("WAV without fmt")?;
            let tag = u16::from_le_bytes(field(bytes, fmt.0)?);
            let sub = field(bytes, fmt.0 + 24).ok().map(u16::from_le_bytes);
            if !(tag == 1 || tag == 0xFFFE && sub == Some(1)) {
                return Err(format!("WAV format {tag:#x}: only integer PCM is scaled"));
            }
            let bits = u16::from_le_bytes(field(bytes, fmt.0 + 14)?);
            let d = chunk(bytes, 12, b"data", false).ok_or("WAV without data")?;
            (d, bits, false, bits == 8)
        }
        Some((b"FORM", b"AIFC")) => return Err("AIFF-C (compressed or float): not scaled".into()),
        _ => return Err("neither AIFF nor WAV".into()),
    };
    let w = match width {
        8 | 16 | 24 | 32 => width as usize / 8,
        b => return Err(format!("{b}-bit samples: not scaled")),
    };
    let (start, end) = data;
    if start > end || end > bytes.len() {
        return Err("sample data runs past the end of the file".into());
    }
    for s in out[start..end].chunks_exact_mut(w) {
        let mut v: i64 = 0;
        for i in 0..w {
            let byte = if big_endian { s[i] } else { s[w - 1 - i] };
            v = (v << 8) | byte as i64;
        }
        let bias = if unsigned8 { 128 } else { 0 };
        let full = 1i64 << (8 * w);
        if !unsigned8 && v >= full / 2 {
            v -= full; // sign-extend
        }
        let scaled = (((v - bias) as f64) * f as f64).round() as i64 + bias;
        let u = scaled.rem_euclid(full);
        for i in 0..w {
            let byte = ((u >> (8 * (w - 1 - i))) & 0xff) as u8;
            if big_endian { s[i] = byte } else { s[w - 1 - i] = byte }
        }
    }
    Ok(out)
}

/// N bytes at `at`, or the truncated-file error.
fn field<const N: usize>(b: &[u8], at: usize) -> Result<[u8; N], String> {
    b.get(at..at + N).and_then(|s| s.try_into().ok()).ok_or_else(|| "truncated header".to_string())
}

/// The body (start, end) of the first chunk named `id` at or after `at` (AIFF: big-endian sizes;
/// WAV: little-endian). Chunks are padded to an even length.
fn chunk(b: &[u8], mut at: usize, id: &[u8; 4], big_endian: bool) -> Option<(usize, usize)> {
    while at + 8 <= b.len() {
        let raw: [u8; 4] = b[at + 4..at + 8].try_into().ok()?;
        let size = if big_endian { u32::from_be_bytes(raw) } else { u32::from_le_bytes(raw) } as usize;
        let body = at + 8;
        let end = body.checked_add(size)?.min(b.len());
        if &b[at..at + 4] == id {
            return Some((body, end));
        }
        at = end + (size & 1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse_and_reject() {
        assert_eq!(parse("").unwrap(), CueSettings::DEFAULT);
        let s = parse("volume = 0.4\n").unwrap();
        assert_eq!(s.volume, 0.4);
        assert_eq!(s.describe(), "volume 40%");
        for bad in ["volume = 1.5", "volume = -0.1", "loud = true", "volume = \"half\""] {
            assert!(parse(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn who_silences_a_cue() {
        let s = parse("volume = 0.4").unwrap();
        assert_eq!(decide(false, &s), Ok(40));
        assert_eq!(decide(true, &s), Err("DICTATION_CUES=off".into()));
        assert_eq!(decide(false, &parse("volume = 0").unwrap()), Err("volume 0 in cues.toml".into()));
        assert_eq!(decide(false, &CueSettings::DEFAULT), Ok(100), "no file: as before");
        assert_eq!(decide(false, &parse("volume = 0.004").unwrap()), Err("volume 0 in cues.toml".into()), "below half a percent rounds to silence, never to 1%");
    }

    /// A 2-channel AIFF with the given big-endian 24-bit samples.
    fn aiff24(samples: &[i32]) -> Vec<u8> {
        let mut ssnd = vec![0u8; 8];
        for s in samples {
            ssnd.extend_from_slice(&s.to_be_bytes()[1..]);
        }
        let mut comm = vec![0, 2];
        comm.extend_from_slice(&((samples.len() / 2) as u32).to_be_bytes());
        comm.extend_from_slice(&[0, 24, 0x40, 0x0E, 0xBB, 0x80, 0, 0, 0, 0, 0, 0]);
        let mut body = b"AIFF".to_vec();
        for (id, c) in [(b"COMM", &comm), (b"SSND", &ssnd)] {
            body.extend_from_slice(id);
            body.extend_from_slice(&(c.len() as u32).to_be_bytes());
            body.extend_from_slice(c);
        }
        let mut f = b"FORM".to_vec();
        f.extend_from_slice(&(body.len() as u32).to_be_bytes());
        f.extend(body);
        f
    }

    fn samples24(f: &[u8]) -> Vec<i32> {
        // FORM header 12, COMM 8 + 18, SSND header 8, offset and block size 8.
        f[54..].chunks_exact(3).map(|c| i32::from_be_bytes([if c[0] & 0x80 != 0 { 0xff } else { 0 }, c[0], c[1], c[2]])).collect()
    }

    #[test]
    fn aiff_samples_scale_and_the_header_stays() {
        let src = aiff24(&[8_388_607, -8_388_608, 1000, -1000, 0, 3]);
        let half = scale_sound(&src, 0.5).unwrap();
        assert_eq!(half.len(), src.len());
        assert_eq!(&half[..54], &src[..54], "header and chunk layout unchanged");
        assert_eq!(samples24(&half), vec![4_194_304, -4_194_304, 500, -500, 0, 2]);
        assert_eq!(samples24(&scale_sound(&src, 0.0).unwrap()), vec![0; 6]);
        assert_eq!(scale_sound(&src, 1.0).unwrap(), src);
    }

    #[test]
    fn wav_16_and_8_bit() {
        let wav = |bits: u16, data: &[u8]| {
            let mut fmt = vec![1, 0, 1, 0];
            fmt.extend_from_slice(&8000u32.to_le_bytes());
            fmt.extend_from_slice(&(8000u32 * bits as u32 / 8).to_le_bytes());
            fmt.extend_from_slice(&(bits / 8).to_le_bytes());
            fmt.extend_from_slice(&bits.to_le_bytes());
            let mut b = b"WAVEfmt ".to_vec();
            b.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
            b.extend(fmt);
            b.extend_from_slice(b"data");
            b.extend_from_slice(&(data.len() as u32).to_le_bytes());
            b.extend_from_slice(data);
            let mut f = b"RIFF".to_vec();
            f.extend_from_slice(&(b.len() as u32).to_le_bytes());
            f.extend(b);
            f
        };
        let mut d16 = Vec::new();
        for s in [20000i16, -20000, 1] {
            d16.extend_from_slice(&s.to_le_bytes());
        }
        let out = scale_sound(&wav(16, &d16), 0.25).unwrap();
        let got: Vec<i16> = out[out.len() - 6..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(got, vec![5000, -5000, 0]);
        let out8 = scale_sound(&wav(8, &[255, 0, 128]), 0.5).unwrap();
        assert_eq!(&out8[out8.len() - 3..], &[192, 64, 128], "8-bit WAV is unsigned around 128");
    }

    #[test]
    fn what_is_not_scaled() {
        let mut aifc = aiff24(&[1, 2]);
        aifc[8..12].copy_from_slice(b"AIFC");
        assert!(scale_sound(&aifc, 0.5).is_err());
        assert!(scale_sound(b"OggS....", 0.5).is_err());
        let src = aiff24(&[1, 2, 3, 4]);
        assert!(scale_sound(&src[..20], 0.5).is_err(), "no SSND in a truncated file");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_system_cues_scale() {
        for name in ["Pop", "Bottle", "Basso", "Tink", "Glass"] {
            let Ok(b) = std::fs::read(format!("/System/Library/Sounds/{name}.aiff")) else { continue };
            let s = scale_sound(&b, 0.3).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(s.len(), b.len());
            assert_ne!(s, b, "{name}: some sample changed");
        }
    }
}

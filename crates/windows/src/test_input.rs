//! The recorder's test input (`DICTATION_TEST_INPUT_WAV`, the scratch resident under validate-live
//! only; ../../inkwire/src/config.rs § THE TEST HOOK): a 16 kHz mono 16-bit WAV handed to the
//! recorder in the microphone's own 100 ms buffers, then silence until the recording stops, so
//! everything after the microphone (the WAV and Ogg Opus files, the level, the upload) runs as
//! it does for a person. Pure, so tested on any host; audio.rs paces it at real time.

use dictation_core::audio::{wav_pcm, CHANNELS, SAMPLE_RATE};
use std::io::{BufReader, Read};
use std::path::Path;

pub struct TestInput {
    samples: std::io::Take<BufReader<std::fs::File>>,
    ended: bool,
}

impl TestInput {
    /// The file, refused unless it is the recorder's own format (no resampler here either).
    pub fn open(path: &Path) -> Result<TestInput, String> {
        let f = std::fs::File::open(path).map_err(|e| format!("test input {}: {e}", path.display()))?;
        let pcm = wav_pcm(BufReader::new(f)).map_err(|e| format!("test input {}: {e}", path.display()))?;
        if pcm.channels != CHANNELS || pcm.rate != SAMPLE_RATE {
            return Err(format!("test input {}: {} Hz, {} channel(s); the recorder takes {SAMPLE_RATE} Hz mono 16-bit", path.display(), pcm.rate, pcm.channels));
        }
        Ok(TestInput { samples: pcm.samples, ended: false })
    }

    /// Fills `buf` with the next samples, zeros once the file has ended; the number of bytes
    /// that came from the file (0 after its end).
    pub fn fill(&mut self, buf: &mut [u8]) -> usize {
        let mut got = 0;
        while !self.ended && got < buf.len() {
            match self.samples.read(&mut buf[got..]) {
                Ok(0) | Err(_) => self.ended = true,
                Ok(n) => got += n,
            }
        }
        got -= got % 2; // whole samples only
        buf[got..].fill(0);
        got
    }

    pub fn ended(&self) -> bool {
        self.ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictation_core::audio::wav_header;

    fn wav_file(name: &str, header: &[u8], samples: &[i16]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("inkwire-test-input-{name}-{}.wav", std::process::id()));
        let mut b = header.to_vec();
        for s in samples {
            b.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(&p, b).unwrap();
        p
    }

    #[test]
    fn hands_the_file_in_buffers_then_silence() {
        let samples: Vec<i16> = (1..=2500).map(|i| i as i16).collect(); // 2,500 samples = 156.25 ms
        let p = wav_file("ok", &wav_header(5000), &samples);
        let mut t = TestInput::open(&p).unwrap();
        let mut buf = vec![0u8; 3200]; // 100 ms
        assert_eq!(t.fill(&mut buf), 3200);
        assert_eq!(i16::from_le_bytes([buf[0], buf[1]]), 1);
        assert_eq!(i16::from_le_bytes([buf[3198], buf[3199]]), 1600);
        assert_eq!(t.fill(&mut buf), 1800); // the last 900 samples, then zeros
        assert_eq!(i16::from_le_bytes([buf[0], buf[1]]), 1601);
        assert!(buf[1800..].iter().all(|&b| b == 0));
        assert!(t.ended());
        buf.fill(7);
        assert_eq!(t.fill(&mut buf), 0);
        assert!(buf.iter().all(|&b| b == 0), "after the end: silence, for as long as the recording runs");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn refuses_another_format_and_a_file_that_is_not_a_wav() {
        let mut h = wav_header(4);
        h[24..28].copy_from_slice(&22_050u32.to_le_bytes());
        let p = wav_file("rate", &h, &[1, 2]);
        assert!(TestInput::open(&p).err().unwrap().contains("22050 Hz"));
        let mut h = wav_header(4);
        h[22..24].copy_from_slice(&2u16.to_le_bytes());
        let p2 = wav_file("stereo", &h, &[1, 2]);
        assert!(TestInput::open(&p2).err().unwrap().contains("2 channel"));
        let p3 = wav_file("junk", b"not a wav at all", &[]);
        assert!(TestInput::open(&p3).is_err());
        assert!(TestInput::open(Path::new("/no/such/test.wav")).is_err());
        for f in [p, p2, p3] {
            let _ = std::fs::remove_file(f);
        }
    }
}

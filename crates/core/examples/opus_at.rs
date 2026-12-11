//! One WAV to Ogg Opus at a chosen complexity, for the paired accuracy test
//! (tool/opus-accuracy/run.ts): `opus_at IN.wav OUT.ogg COMPLEXITY [BITRATE]`. The WAV must be
//! 16-bit PCM at a rate Opus takes; the encode is the core's own (src/opus.rs), streamed in
//! 100 ms buffers as a recorder hands them over. Prints one JSON line: bytes and the encode's
//! time (one thread, CPU-bound, so wall time is its CPU time).
use std::io::Read;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        eprintln!("usage: opus_at IN.wav OUT.ogg COMPLEXITY [BITRATE]");
        std::process::exit(2);
    }
    let complexity: i32 = a[2].parse().expect("COMPLEXITY 0 to 10");
    let bitrate: i32 = a.get(3).map(|b| b.parse().expect("BITRATE in bits a second")).unwrap_or(dictation_core::opus::BITRATE_BPS);
    let mut pcm = dictation_core::audio::wav_pcm(std::io::BufReader::new(std::fs::File::open(&a[0]).unwrap())).unwrap();
    let (channels, rate) = (pcm.channels, pcm.rate);
    let mut raw = Vec::new();
    pcm.samples.read_to_end(&mut raw).unwrap();
    let samples: Vec<i16> = raw.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let out = std::io::BufWriter::new(std::fs::File::create(&a[1]).unwrap());
    let t0 = std::time::Instant::now();
    let mut s = dictation_core::opus::OggOpusStream::with_settings(out, channels, rate, bitrate, complexity).unwrap();
    for buf in samples.chunks((rate as usize / 10) * channels as usize) {
        s.push(buf).unwrap();
    }
    let (e, _) = s.finish().unwrap();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let secs = samples.len() as f64 / channels as f64 / rate as f64;
    println!("{}", serde_json::json!({"complexity": complexity, "bitrate": bitrate, "audio_s": secs, "bytes": e.bytes, "ms": (ms * 100.0).round() / 100.0}));
}

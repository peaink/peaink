//! What one upload costs, measured: `cargo run --release -q -p dictation-core --features opus
//! --example upload_cost -- FILE.wav [OUT.ogg]`. For the WAV as recorded and the Ogg Opus the
//! core would send instead (src/opus.rs): bytes on the wire (the multipart body, header and
//! trailer included), time, heap allocations and the heap's peak while the step ran (a
//! counting global allocator), as one JSON line.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

struct Counting;
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        let live = LIVE.fetch_add(l.size() as u64, Relaxed) + l.size() as u64;
        PEAK.fetch_max(live, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as u64, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;

fn step<T>(f: impl FnOnce() -> T) -> (T, serde_json::Value) {
    let (a0, base) = (ALLOCS.load(Relaxed), LIVE.load(Relaxed));
    PEAK.store(base, Relaxed);
    let t = Instant::now();
    let v = f();
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    (v, serde_json::json!({"ms": (ms * 100.0).round() / 100.0, "allocs": ALLOCS.load(Relaxed) - a0, "heap_peak_bytes": PEAK.load(Relaxed) - base}))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let wav = std::path::PathBuf::from(&args[0]);
    let out = args.get(1).map(std::path::PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("inkwire-upload-cost.ogg"));
    let (h, t) = dictation_core::chatgpt::multipart_parts("inkwire-0123456789abcdef", "audio.wav", "audio/wav");
    let overhead = (h.len() + t.len()) as u64;
    let wav_bytes = std::fs::metadata(&wav).unwrap().len();
    let (levels, gate) = step(|| dictation_core::audio::wav_file_levels(&wav).unwrap());
    let (enc, encode) = step(|| dictation_core::opus::wav_file_to_ogg_opus(&wav, &out).unwrap());
    let secs = levels.duration_ms as f64 / 1000.0;
    println!("{}", serde_json::json!({
        "file": wav.file_name().unwrap().to_string_lossy(), "audio_s": secs,
        "wav": {"wire_bytes": wav_bytes + overhead, "bytes_per_s": ((wav_bytes as f64) / secs).round(), "silence_gate": gate},
        "ogg_opus": {"wire_bytes": enc.bytes + overhead, "bytes_per_s": ((enc.bytes as f64) / secs).round(), "encode_and_gate": encode,
                     "realtime_factor": (secs * 1000.0 / encode["ms"].as_f64().unwrap()).round(), "same_levels": enc.levels == levels},
        "ratio": ((wav_bytes + overhead) as f64 / (enc.bytes + overhead) as f64 * 100.0).round() / 100.0,
        "out": out,
    }));
    // `--chain CUSTOM_SPELLING KEYTERMS...`: what Windows does to every transcript after it
    // arrives (main.rs finish_transcript: load and compile both lists, apply, correct), on a
    // 300-character dictation, then the same with the lists compiled once and kept.
    if let Some(i) = args.iter().position(|a| a == "--chain") {
        let cs_file = std::path::PathBuf::from(&args[i + 1]);
        let kt_files: Vec<std::path::PathBuf> = args[i + 2..].iter().take_while(|a| !a.starts_with("--")).map(Into::into).collect();
        let text = "Please send the quarterly report to Alex by Thursday afternoon, and remind the team that the gold and crude oil review moves to Friday morning. Also check whether the click house build still pastes into the terminal with control shift V, thank you.";
        let ((), per_dictation) = step(|| {
            let cs = dictation_core::custom_spelling::CustomSpelling::parse(&std::fs::read_to_string(&cs_file).unwrap()).unwrap();
            let kt = dictation_core::keyterms::Keyterms::compile(&dictation_core::cli::load_keyterms(&kt_files).unwrap());
            let (t, _) = cs.apply(text);
            std::hint::black_box(kt.correct(&t, Default::default()));
        });
        let cs = dictation_core::custom_spelling::CustomSpelling::parse(&std::fs::read_to_string(&cs_file).unwrap()).unwrap();
        let kt = dictation_core::keyterms::Keyterms::compile(&dictation_core::cli::load_keyterms(&kt_files).unwrap());
        let ((), kept) = step(|| {
            let (t, _) = cs.apply(text);
            std::hint::black_box(kt.correct(&t, Default::default()));
        });
        println!("{}", serde_json::json!({"chain": {"load_compile_apply_correct": per_dictation, "apply_correct_with_lists_kept": kept, "chars": text.len()}}));
    }
    // `--sweep`: the same WAV at each complexity and three bitrates, in memory (time and size only).
    if args.iter().any(|a| a == "--sweep") {
        let pcm: Vec<i16> = {
            let mut p = dictation_core::audio::wav_pcm(std::io::BufReader::new(std::fs::File::open(&wav).unwrap())).unwrap();
            let mut b = Vec::new();
            std::io::Read::read_to_end(&mut p.samples, &mut b).unwrap();
            b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
        };
        for bitrate in [16_000, 24_000, 32_000] {
            for complexity in [0, 2, 5, 7, 9] {
                let t = Instant::now();
                let mut s = dictation_core::opus::OggOpusStream::with_settings(Vec::new(), 1, 16_000, bitrate, complexity).unwrap();
                s.push(&pcm).unwrap();
                let (e, _) = s.finish().unwrap();
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                println!("{}", serde_json::json!({"bitrate": bitrate, "complexity": complexity, "bytes": e.bytes, "ms": (ms * 10.0).round() / 10.0, "realtime_factor": (secs * 1000.0 / ms).round()}));
            }
        }
    }
}

//! The silence gate's verdict on WAV files, one JSON line each (to check thresholds on
//! real recordings): `cargo run -q --example wav_levels -- FILE.wav...`
fn main() {
    for a in std::env::args().skip(1) {
        match dictation_core::audio::wav_file_levels(std::path::Path::new(&a)) {
            Ok(l) => println!("{}", serde_json::json!({"file": a, "silent": l.silent(), "levels": l.describe()})),
            Err(e) => println!("{}", serde_json::json!({"file": a, "error": e})),
        }
    }
}

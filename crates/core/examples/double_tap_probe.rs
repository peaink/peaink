//! The Mac's `--probe-option-double-tap` on dictation-core's double tap: the event lines on
//! stdin (`down <t>`, `down <t> dirty`, `up <t>`, `rdown`, `rup`, `key <t>`), one `fire <t>` or
//! `fire-right <t>` per double tap on stdout. Run by `tool/double-tap-parity.ts`.
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    for line in dictation_core::double_tap::probe(&input) {
        println!("{line}");
    }
}

//! Heap cost of loading custom spelling and keyterms, the way each build does it (2026-12-02, the "Memory first"
//! measurement): `direct` parses the person's file and compiles it (the build before the settings folder, every
//! dictation), `layered` goes through dictation-core's layers (the built-in layer, the merge, the merged text
//! parsed again) and compiles the result (the build after, once, kept). A counting allocator gives, per path,
//! the peak live bytes while loading and the bytes still live once only the compiled list is kept.
//!   cargo run --example mem_layers -- N_SPELLINGS N_KEYTERMS
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let n = LIVE.fetch_add(l.size() as isize, Relaxed) + l.size() as isize;
            PEAK.fetch_max(n, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size() as isize, Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            let n = LIVE.fetch_add(new as isize - l.size() as isize, Relaxed) + new as isize - l.size() as isize;
            PEAK.fetch_max(n, Relaxed);
        }
        q
    }
}
#[global_allocator]
static A: Counting = Counting;

/// (peak while running f, live after f with its result kept) in bytes, both over the live count before.
fn cost<T>(f: impl FnOnce() -> T) -> (isize, isize, T) {
    let base = LIVE.load(Relaxed);
    PEAK.store(base, Relaxed);
    let v = f();
    (PEAK.load(Relaxed) - base, LIVE.load(Relaxed) - base, v)
}

fn main() {
    use dictation_core::layers::{self, Kind, Resolved, Source};
    let a: Vec<usize> = std::env::args().skip(1).filter_map(|v| v.parse().ok()).collect();
    let (ns, nk) = (a.first().copied().unwrap_or(300), a.get(1).copied().unwrap_or(90));
    let dir = std::env::temp_dir().join(format!("mem-layers-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cs = String::from("schema = 1\n");
    for i in 0..ns {
        cs.push_str(&format!("\n[[term]]\nreplace = \"Zentrova{i:03}\"\nheard = [\"zen trova {i:03}\", \"zentro va {i:03}\"]\n"));
    }
    let mut kt = String::from("schema = 1\n");
    for i in 0..nk {
        kt.push_str(&format!("\n[[keyterm]]\nterm = \"Quillmark Varden {i:02}\"\nkind = \"term\"\n"));
    }
    let (csp, ktp) = (dir.join("custom-spelling.toml"), dir.join("keyterms.toml"));
    std::fs::write(&csp, &cs).unwrap();
    std::fs::write(&ktp, &kt).unwrap();
    let r_cs = Resolved { kind: Kind::CustomSpelling, builtin: true, files: vec![csp.clone()], dir: dir.clone(), own_file: csp.clone(), contacts: None, dirs: vec![], warnings: vec![], source: Source::Default, ignored: None };
    let r_kt = Resolved { kind: Kind::Keyterms, builtin: true, files: vec![dir.join("absent-common.toml"), ktp.clone(), dir.join("absent-contacts.toml")], dir: dir.clone(), own_file: ktp.clone(), contacts: Some(dir.join("absent-contacts.toml")), dirs: vec![], warnings: vec![], source: Source::Default, ignored: None };

    let (p, k, v) = cost(|| dictation_core::custom_spelling::CustomSpelling::parse(&std::fs::read_to_string(&csp).unwrap()).unwrap());
    println!("custom spelling direct : peak {:>8} B, kept {:>8} B", p, k);
    drop(v);
    let (p, k, v) = cost(|| layers::custom_spelling(&r_cs).map(|(t, _)| dictation_core::custom_spelling::CustomSpelling::compile(&t)).unwrap());
    println!("custom spelling layered: peak {:>8} B, kept {:>8} B", p, k);
    drop(v);
    let (p, k, v) = cost(|| dictation_core::keyterms::Keyterms::compile(&dictation_core::keyterms::parse(&std::fs::read_to_string(&ktp).unwrap()).unwrap()));
    println!("keyterms direct        : peak {:>8} B, kept {:>8} B", p, k);
    drop(v);
    let (p, k, v) = cost(|| layers::keyterms(&r_kt).map(|(l, _)| dictation_core::keyterms::Keyterms::compile(&l)).unwrap());
    println!("keyterms layered       : peak {:>8} B, kept {:>8} B", p, k);
    drop(v);
    let _ = std::fs::remove_dir_all(&dir);
}

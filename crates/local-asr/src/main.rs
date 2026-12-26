//! dictation-local-asr: the local speech engine's helper. The app (dictation-core's `local_asr::engine`) starts it for
//! the first dictation, hands it each recording's path on its standard input, reads one answer per line on its
//! standard output, and lets it leave after `--idle-exit-ms` without a request, so the model's memory goes back to
//! the system. It also leaves when its standard input closes (the app quit or crashed). Protocol:
//! `dictation_core::local_asr::protocol`.
//!
//!   dictation-local-asr --model FILE.gguf [--idle-exit-ms N] [--backend auto|cpu] [--verbose]
//!   dictation-local-asr --transcribe FILE.gguf REC.wav...     (one line per recording, for benchmarks; no protocol)
//!
//! Before it loads anything it checks the processor (x86-64 builds need AVX2, FMA and F16C: release/local-asr/build.sh
//! builds ggml for x86-64-v3), so an older processor gets a sentence instead of an illegal-instruction crash. The
//! runtime's own log is silent unless `--verbose` (it goes to the app's helper log, never with transcript text).

use dictation_core::local_asr::protocol::{self, Answer, Kind, Ready, Request};
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};
use transcribe_cpp::{Backend, Model, ModelOptions, RunOptions};

const USAGE: &str = "usage: dictation-local-asr --model FILE.gguf [--idle-exit-ms N] [--backend auto|cpu] [--verbose]\n       dictation-local-asr --transcribe FILE.gguf REC.wav...";

fn out(line: String) {
    let mut o = std::io::stdout().lock();
    // A closed output means the app has gone: nothing is left to do.
    if o.write_all(line.as_bytes()).and_then(|_| o.flush()).is_err() {
        std::process::exit(0);
    }
}

/// The x86-64 level ggml was built for: `DICTATION_LOCAL_ASR_CPU` at build time (release/local-asr/build.sh sets it:
/// v3, or v2 for a machine without AVX), v3 when unset.
const CPU_LEVEL: &str = match option_env!("DICTATION_LOCAL_ASR_CPU") {
    Some(v) => v,
    None => "v3",
};

/// What this build needs from the processor, missing on this one, if anything.
fn cpu_missing() -> Option<String> {
    #[cfg(target_arch = "x86_64")]
    {
        if CPU_LEVEL == "v2" {
            return (!std::arch::is_x86_feature_detected!("sse4.2")).then(|| "it needs a processor with SSE4.2, and this one lacks it.".to_string());
        }
        let need = [("AVX", std::arch::is_x86_feature_detected!("avx")), ("AVX2", std::arch::is_x86_feature_detected!("avx2")), ("FMA", std::arch::is_x86_feature_detected!("fma")), ("F16C", std::arch::is_x86_feature_detected!("f16c"))];
        let missing: Vec<&str> = need.iter().filter(|(_, ok)| !ok).map(|(n, _)| *n).collect();
        if !missing.is_empty() {
            return Some(format!("it needs a processor with AVX2, FMA and F16C (most made since 2013), and this one lacks {}.", missing.join(", ")));
        }
    }
    None
}

/// The helper's private memory now and its peak, in KiB, each system's own measure (what the memory-first rule
/// judges by): on the Mac the footprint and its lifetime maximum (`proc_pid_rusage`, the counters
/// `/usr/bin/footprint` reads), on Windows the private bytes and their peak, on Linux the anonymous resident memory
/// (`RssAnon`) and the highest of it seen by [`Sampler`] while transcribing. Mapped weights are file cache on every
/// system and are not in these numbers.
fn mem_kib() -> (u64, u64) {
    #[cfg(target_os = "macos")]
    {
        let mut r: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&mut r as *mut libc::rusage_info_v4).cast()) } == 0;
        if !ok {
            return (0, 0);
        }
        (r.ri_phys_footprint / 1024, r.ri_lifetime_max_phys_footprint / 1024)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let now = rss_anon_kib();
        let peak = PEAK.fetch_max(now, std::sync::atomic::Ordering::Relaxed).max(now);
        (now, peak)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb) } == 0 {
            return (0, 0);
        }
        (c.PrivateUsage as u64 / 1024, c.PeakPagefileUsage as u64 / 1024)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
static PEAK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(all(unix, not(target_os = "macos")))]
fn rss_anon_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status").ok().and_then(|s| s.lines().find_map(|l| l.strip_prefix("RssAnon:").and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok()))).unwrap_or(0)
}

/// Linux keeps no peak of private memory, so a transcription samples it every 20 ms on a thread of its own.
struct Sampler(Option<(std::sync::Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>)>);

impl Sampler {
    fn start() -> Sampler {
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let s = stop.clone();
            let h = std::thread::Builder::new()
                .stack_size(32 * 1024)
                .spawn(move || {
                    while !s.load(std::sync::atomic::Ordering::Relaxed) {
                        PEAK.fetch_max(rss_anon_kib(), std::sync::atomic::Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(20));
                    }
                })
                .ok();
            return Sampler(h.map(|h| (stop, h)));
        }
        #[allow(unreachable_code)]
        Sampler(None)
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        if let Some((stop, h)) = self.0.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = h.join();
        }
    }
}

fn load(model: &Path, backend: Backend) -> Result<(Model, u64), (Kind, String)> {
    if !model.is_file() {
        return Err((Kind::Model, format!("no model file at {}", model.display())));
    }
    let t0 = Instant::now();
    let m = Model::load_with(model, &ModelOptions { backend, ..Default::default() }).map_err(|e| match e {
        transcribe_cpp::Error::OutOfMemory(why) => (Kind::Memory, why),
        e => (Kind::Model, e.to_string()),
    })?;
    Ok((m, t0.elapsed().as_millis() as u64))
}

fn transcribe(session: &mut transcribe_cpp::Session, id: u64, wav: &str) -> Answer {
    let t0 = Instant::now();
    let samples = match std::fs::read(wav).map_err(|e| format!("the recording could not be read ({e})")).and_then(|b| protocol::wav_samples(&b)) {
        Ok(s) => s,
        Err(why) => return Answer::failed(id, Kind::Audio, why),
    };
    let audio_ms = samples.len() as u64 / 16;
    let sampler = Sampler::start();
    let r = session.run(&samples, &RunOptions::default());
    drop(sampler);
    drop(samples);
    let (mem, peak) = mem_kib();
    match r {
        Ok(t) => Answer::text(id, t.text.trim().to_string(), audio_ms, t0.elapsed().as_millis() as u64, mem, peak),
        Err(transcribe_cpp::Error::OutOfMemory(why)) => Answer::failed(id, Kind::Memory, why),
        Err(e) => Answer::failed(id, Kind::Runtime, e.to_string()),
    }
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") || args.is_empty() {
        println!("{USAGE}");
        return;
    }
    if !args.iter().any(|a| a == "--verbose") {
        transcribe_cpp::disable_logging();
    }
    let backend = match arg_after(&args, "--backend") {
        None | Some("auto") => Backend::Auto,
        Some("cpu") => Backend::Cpu,
        Some(other) => {
            eprintln!("dictation-local-asr: --backend is auto or cpu, not {other}\n{USAGE}");
            std::process::exit(64);
        }
    };
    if let Some(i) = args.iter().position(|a| a == "--transcribe") {
        std::process::exit(bench(&args[i + 1..], backend));
    }
    let Some(model) = arg_after(&args, "--model") else {
        eprintln!("{USAGE}");
        std::process::exit(64);
    };
    let idle = Duration::from_millis(arg_after(&args, "--idle-exit-ms").and_then(|v| v.parse().ok()).unwrap_or(300_000));
    if let Some(why) = cpu_missing() {
        out(protocol::line(&Ready::refused(Kind::Cpu, why)));
        std::process::exit(3);
    }
    let (m, load_ms) = match load(Path::new(model), backend) {
        Ok(v) => v,
        Err((kind, why)) => {
            out(protocol::line(&Ready::refused(kind, why)));
            std::process::exit(4);
        }
    };
    let mut session = match m.session() {
        Ok(s) => s,
        Err(e) => {
            let kind = if matches!(e, transcribe_cpp::Error::OutOfMemory(_)) { Kind::Memory } else { Kind::Runtime };
            out(protocol::line(&Ready::refused(kind, e.to_string())));
            std::process::exit(4);
        }
    };
    let name = Path::new(model).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    out(protocol::line(&Ready::ok(name, m.backend(), load_ms, mem_kib().0)));

    // Standard input on a thread of its own, so the idle timer runs while nothing arrives.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("stdin".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
        .expect("a thread for standard input");
    loop {
        let line = match rx.recv_timeout(idle) {
            Ok(l) => l,
            Err(RecvTimeoutError::Timeout) => {
                out(protocol::line(&Answer::Bye { bye: "idle".into() }));
                return;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match serde_json::from_str::<Request>(&line) {
            Ok(Request::Transcribe { id, wav }) => out(protocol::line(&transcribe(&mut session, id, &wav))),
            Ok(Request::Quit) => return,
            Err(e) => eprintln!("dictation-local-asr: skipped a request it could not read ({e})"),
        }
    }
}

/// `--transcribe MODEL REC.wav...`: one tab-separated line per recording (file, wall ms, audio ms, text), then the
/// load time and peak memory on standard error. For the benchmarks: the same load and run as the protocol path.
fn bench(rest: &[String], backend: Backend) -> i32 {
    let Some((model, recs)) = rest.split_first() else {
        eprintln!("{USAGE}");
        return 64;
    };
    if let Some(why) = cpu_missing() {
        eprintln!("dictation-local-asr: {why}");
        return 3;
    }
    let (m, load_ms) = match load(Path::new(model), backend) {
        Ok(v) => v,
        Err((_, why)) => {
            eprintln!("dictation-local-asr: {why}");
            return 4;
        }
    };
    let mut session = match m.session() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("dictation-local-asr: {e}");
            return 4;
        }
    };
    let mut rc = 0;
    for (i, r) in recs.iter().enumerate() {
        match transcribe(&mut session, i as u64, r) {
            Answer::Done { ok: true, text, wall_ms, audio_ms, .. } => println!("{r}\t{wall_ms}\t{audio_ms}\t{}", text.replace(['\t', '\n'], " ")),
            Answer::Done { message, .. } => {
                eprintln!("dictation-local-asr: {r}: {}", message.unwrap_or_default());
                rc = 1;
            }
            Answer::Bye { .. } => {}
        }
    }
    let (mem, peak) = mem_kib();
    eprintln!("load_ms {load_ms} backend {} mem_kib {mem} peak_kib {peak}", m.backend());
    rc
}

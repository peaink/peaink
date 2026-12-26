//! A dictation's recorder (RecorderGate.swift's rules, AVAudioRecorder replaced by an AudioQueue):
//! 16 kHz mono 16-bit PCM written straight into a WAV file whose sizes are filled in at the stop,
//! the level meter computed from the samples themselves.
//!
//! THE RULES (incident 2026-11-29: the Swift bridge's main thread hung in prepareToRecord while
//! the default input changed, and every tap died with it):
//!   1. Every CoreAudio call (the device lookup, creating, starting, stopping and disposing the
//!      queue) runs on the recorder's OWN thread; a call stuck in CoreAudio blocks that thread
//!      only. The meter never calls CoreAudio: the queue's callback adds each buffer's samples to
//!      sums the pill reads under a short lock.
//!   2. Starting is bounded (`DICTATION_GPT_RECORDER_START_TIMEOUT_S`, 3 s); a start that answers
//!      late is stopped and its file removed on its own thread. `STUCK` counts the starts still
//!      out.
//!   3. Stopping is bounded too (`DICTATION_GPT_RECORDER_STOP_TIMEOUT_S`, 5 s): a stop that never
//!      returns leaves the file for a retry.
//!   4. Default-input changes are observed on a thread of their own (`watch_default_input`).
//!
//! THE INPUT OVERRIDE. `DICTATION_INPUT_DEVICE` (a device's name or UID) records from that device
//! through the queue's own CurrentDevice property: the system's default input is never changed
//! (the 2026-11-29 hang began with a harness switching it). A named device that does not exist
//! fails the start; the recorder never falls back to another input.
//!
//! Why an AudioQueue: it converts to 16 kHz mono itself (the HAL unit does not resample input),
//! takes a device by UID, and is what AVAudioRecorder runs on, without AVFoundation in the
//! process.

use super::counters::log;
use super::sys;
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type AudioQueueRef = *mut c_void;
type OSStatus = i32;

#[repr(C)]
struct Asbd {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioQueueBuffer {
    capacity: u32,
    data: *mut c_void,
    size: u32,
    user: *mut c_void,
    pd_capacity: u32,
    pd: *mut c_void,
    pd_count: u32,
}

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

type InputCallback = extern "C" fn(*mut c_void, AudioQueueRef, *mut AudioQueueBuffer, *const c_void, u32, *const c_void);
type OutputCallback = extern "C" fn(*mut c_void, AudioQueueRef, *mut AudioQueueBuffer);
type PropertyListener = extern "C" fn(u32, u32, *const Address, *mut c_void) -> OSStatus;

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewInput(format: *const Asbd, cb: InputCallback, user: *mut c_void, run_loop: *const c_void, mode: *const c_void, flags: u32, out: *mut AudioQueueRef) -> OSStatus;
    fn AudioQueueNewOutput(format: *const Asbd, cb: OutputCallback, user: *mut c_void, run_loop: *const c_void, mode: *const c_void, flags: u32, out: *mut AudioQueueRef) -> OSStatus;
    fn AudioQueueAllocateBuffer(q: AudioQueueRef, size: u32, out: *mut *mut AudioQueueBuffer) -> OSStatus;
    fn AudioQueueEnqueueBuffer(q: AudioQueueRef, b: *mut AudioQueueBuffer, n: u32, descs: *const c_void) -> OSStatus;
    fn AudioQueueStart(q: AudioQueueRef, at: *const c_void) -> OSStatus;
    fn AudioQueueStop(q: AudioQueueRef, immediate: u8) -> OSStatus;
    fn AudioQueueDispose(q: AudioQueueRef, immediate: u8) -> OSStatus;
    fn AudioQueueSetProperty(q: AudioQueueRef, id: u32, data: *const c_void, size: u32) -> OSStatus;
}

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyDataSize(id: u32, addr: *const Address, qsize: u32, q: *const c_void, size: *mut u32) -> OSStatus;
    fn AudioObjectGetPropertyData(id: u32, addr: *const Address, qsize: u32, q: *const c_void, size: *mut u32, data: *mut c_void) -> OSStatus;
    fn AudioObjectAddPropertyListener(id: u32, addr: *const Address, l: PropertyListener, user: *mut c_void) -> OSStatus;
    fn AudioObjectSetPropertyData(id: u32, addr: *const Address, qsize: u32, q: *const c_void, size: u32, data: *const c_void) -> OSStatus;
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) << 24 | (s[1] as u32) << 16 | (s[2] as u32) << 8 | s[3] as u32
}
const SYSTEM: u32 = 1;
const GLOBAL: u32 = fourcc(b"glob");
const INPUT: u32 = fourcc(b"inpt");
const OUTPUT: u32 = fourcc(b"outp");
const TRANSPORT: u32 = fourcc(b"tran");
const BUILT_IN: u32 = fourcc(b"bltn");
const DEFAULT_INPUT: u32 = fourcc(b"dIn ");
const DEVICES: u32 = fourcc(b"dev#");
const NAME: u32 = fourcc(b"lnam");
const UID: u32 = fourcc(b"uid ");
const STREAMS: u32 = fourcc(b"stm#");
const AQ_CURRENT_DEVICE: u32 = fourcc(b"aqcd");

const RATE: f64 = 16_000.0;
/// 50 ms of 16 kHz mono 16-bit: one buffer per meter tick.
const BUFFER_BYTES: u32 = 1600;
const BUFFERS: usize = 4;

fn start_timeout() -> f64 {
    dictation_core::env::var("DICTATION_GPT_RECORDER_START_TIMEOUT_S").ok().and_then(|v| v.parse().ok()).unwrap_or(3.0)
}

pub fn stop_timeout() -> f64 {
    dictation_core::env::var("DICTATION_GPT_RECORDER_STOP_TIMEOUT_S").ok().and_then(|v| v.parse().ok()).unwrap_or(5.0)
}

/// Recorder starts that timed out and have not answered yet.
pub static STUCK: AtomicUsize = AtomicUsize::new(0);
/// Recorder threads still running (the probes check a cancelled recording's thread has ended).
pub static LIVE: AtomicUsize = AtomicUsize::new(0);

struct Live;
impl Drop for Live {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}
/// Test seam (`--probe-recorder-gate` only): the recorder's thread sleeps this long and fails
/// without opening CoreAudio. Always 0 in the daemon.
pub static TEST_DELAY_MS: AtomicU64 = AtomicU64::new(0);

// ── devices (recorder and watcher threads only) ────────────────────────────

fn prop_cfstring(id: u32, selector: u32) -> Option<String> {
    let a = Address { selector, scope: GLOBAL, element: 0 };
    let mut v: *const c_void = std::ptr::null();
    let mut size = std::mem::size_of::<*const c_void>() as u32;
    // SAFETY: the property is a CFStringRef we own (+1) on success.
    let st = unsafe { AudioObjectGetPropertyData(id, &a, 0, std::ptr::null(), &mut size, &mut v as *mut _ as *mut c_void) };
    if st != 0 || v.is_null() {
        return None;
    }
    // SAFETY: a CFString returned +1 by CoreAudio; wrapped once, released on drop.
    let s = unsafe { objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(v as *mut objc2_core_foundation::CFString)?) };
    Some(s.to_string())
}

fn default_input() -> Option<u32> {
    let a = Address { selector: DEFAULT_INPUT, scope: GLOBAL, element: 0 };
    let mut id: u32 = 0;
    let mut size = 4u32;
    // SAFETY: a UInt32 device id.
    let st = unsafe { AudioObjectGetPropertyData(SYSTEM, &a, 0, std::ptr::null(), &mut size, &mut id as *mut u32 as *mut c_void) };
    (st == 0 && id != 0).then_some(id)
}

fn input_devices() -> Vec<u32> {
    devices_with_streams(INPUT)
}

/// Every device with at least one stream in `scope` (INPUT or OUTPUT).
fn devices_with_streams(scope: u32) -> Vec<u32> {
    let a = Address { selector: DEVICES, scope: GLOBAL, element: 0 };
    let mut size = 0u32;
    // SAFETY: sizes and an array of UInt32 ids, as documented.
    unsafe {
        if AudioObjectGetPropertyDataSize(SYSTEM, &a, 0, std::ptr::null(), &mut size) != 0 {
            return Vec::new();
        }
        let mut ids = vec![0u32; size as usize / 4];
        if AudioObjectGetPropertyData(SYSTEM, &a, 0, std::ptr::null(), &mut size, ids.as_mut_ptr() as *mut c_void) != 0 {
            return Vec::new();
        }
        ids.retain(|&id| {
            let s = Address { selector: STREAMS, scope, element: 0 };
            let mut n = 0u32;
            AudioObjectGetPropertyDataSize(id, &s, 0, std::ptr::null(), &mut n) == 0 && n > 0
        });
        ids
    }
}

/// A device's transport type (`bltn` for the Mac's own microphone and speakers).
fn transport(id: u32) -> Option<u32> {
    let a = Address { selector: TRANSPORT, scope: GLOBAL, element: 0 };
    let mut t: u32 = 0;
    let mut size = 4u32;
    // SAFETY: a UInt32 property.
    let st = unsafe { AudioObjectGetPropertyData(id, &a, 0, std::ptr::null(), &mut size, &mut t as *mut u32 as *mut c_void) };
    (st == 0).then_some(t)
}

/// Every input device as (name, uid) (`--self-test-dictation`'s loopback check).
pub fn inputs() -> Vec<(Option<String>, Option<String>)> {
    input_devices().into_iter().map(|d| (prop_cfstring(d, NAME), prop_cfstring(d, UID))).collect()
}

/// The default input's UID.
pub fn default_input_uid() -> Option<String> {
    default_input().and_then(|d| prop_cfstring(d, UID))
}

/// Makes the input with that UID or name the default INPUT (never an output). Only
/// `--self-test-dictation --live` calls it, for its one recording, on a Mac reached over ssh;
/// no test of this crate does (the dictation tests use `DICTATION_INPUT_DEVICE` instead).
pub fn set_default_input(want: &str) -> bool {
    let Some(mut dev) = input_devices().into_iter().find(|&d| prop_cfstring(d, UID).as_deref() == Some(want) || prop_cfstring(d, NAME).as_deref() == Some(want)) else { return false };
    let a = Address { selector: DEFAULT_INPUT, scope: GLOBAL, element: 0 };
    // SAFETY: a UInt32 device id for the system object's default-input property.
    unsafe { AudioObjectSetPropertyData(SYSTEM, &a, 0, std::ptr::null(), 4, &mut dev as *mut u32 as *const c_void) == 0 }
}

/// The input override (`DICTATION_INPUT_DEVICE`: a name or UID), if set.
pub fn override_name() -> Option<String> {
    dictation_core::env::var("DICTATION_INPUT_DEVICE").ok().filter(|v| !v.trim().is_empty())
}

/// The device to record from: (name, Some(uid) for an override, its device id). Err when an
/// override names no input.
fn chosen() -> Result<(Option<String>, Option<String>, Option<u32>), String> {
    match override_name() {
        None => {
            let d = default_input();
            Ok((d.and_then(|d| prop_cfstring(d, NAME)), None, d))
        }
        Some(want) => {
            for d in input_devices() {
                let (name, uid) = (prop_cfstring(d, NAME), prop_cfstring(d, UID));
                if name.as_deref() == Some(want.as_str()) || uid.as_deref() == Some(want.as_str()) {
                    return Ok((name, uid, Some(d)));
                }
            }
            Err(format!("no input device named {want:?} (DICTATION_INPUT_DEVICE); not recording from another"))
        }
    }
}

extern "C" fn input_changed(_id: u32, _n: u32, _a: *const Address, _user: *mut c_void) -> OSStatus {
    let cb = WATCH.lock().map(|g| g.clone()).ok().flatten();
    if let Some(f) = cb {
        sys::on_main(move || f());
    }
    0
}

static WATCH: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

/// Calls `f` on the main run loop after every change of the default input device; registered on
/// a thread of its own, so even the registration never runs CoreAudio on main.
pub fn watch_default_input(f: impl Fn() + Send + Sync + 'static) {
    if let Ok(mut g) = WATCH.lock() {
        *g = Some(Arc::new(f));
    }
    let _ = std::thread::Builder::new().name("inkwire-input-watch".into()).spawn(|| {
        let a = Address { selector: DEFAULT_INPUT, scope: GLOBAL, element: 0 };
        // SAFETY: a plain C listener with no user data, registered once for the process.
        let st = unsafe { AudioObjectAddPropertyListener(SYSTEM, &a, input_changed, std::ptr::null_mut()) };
        if st != 0 {
            log(&format!("[gpt-dictate] could not watch the default input (OSStatus {st}); an input change mid-dictation is not noticed"));
        }
    });
}

// ── the speaker keep-alive (2026-12-25) ────────────────────────────────────
//
// THE INCIDENT. On macOS 27.3.1 (2026-12-23) every dictation from the built-in
// microphone kept only its first 2.8 s: the transcript was the opening words, and nothing failed.
// coreaudiod's log showed why. While Siri's voice trigger is on, `corespeechd` listens on the
// always-on processor whenever the built-in speakers are idle, and handing the microphone to it
// mutes the microphone's driver for every other client (`bcvl` mute 1): the recording runs on,
// every sample zero. While the built-in speakers run, it listens on the main processor instead
// ("VoiceTrigger AOP mode cannot be turned on since builtIn speaker is active") and the
// microphone is unmuted. The start cue woke the speakers, and 2.7 s after it ended the
// microphone went silent; a 28-minute recording held sound only in 11-second bursts after other
// sounds. A 15 s silent file played on the speakers held the microphone unmuted for its whole
// length (measured 2026-12-25).
//
// So while a dictation records from a built-in microphone, a queue of our own plays silence on
// the built-in speakers. Nothing is heard; no volume, mute or default device is changed; the
// queue is the recorder thread's and goes with the recording. `DICTATION_MIC_KEEPALIVE=off`
// turns it off. Any recording that still holds stretches of exact zeros says so in the log
// (dictation-core's `digital_silence`).

/// Whether the keep-alive is turned off (`DICTATION_MIC_KEEPALIVE=off`; anything else is on).
pub fn keepalive_off() -> bool {
    dictation_core::env::var("DICTATION_MIC_KEEPALIVE").is_ok_and(|v| v.trim().eq_ignore_ascii_case("off"))
}

/// The rule: keep the built-in speakers running while recording from a built-in input.
pub fn keepalive_wanted(off: bool, input_transport: Option<u32>) -> bool {
    !off && input_transport == Some(BUILT_IN)
}

/// The built-in speakers' UID (the first built-in output device), if this Mac has them.
fn built_in_speakers() -> Option<(u32, String)> {
    devices_with_streams(OUTPUT).into_iter().filter(|&d| transport(d) == Some(BUILT_IN)).find_map(|d| prop_cfstring(d, UID).map(|u| (d, u)))
}

/// Whether any process is running IO on the device (`gone`, kAudioDevicePropertyDeviceIsRunningSomewhere).
fn running_somewhere(id: u32) -> Option<bool> {
    let a = Address { selector: fourcc(b"gone"), scope: GLOBAL, element: 0 };
    let mut v: u32 = 0;
    let mut size = 4u32;
    // SAFETY: a UInt32 property.
    let st = unsafe { AudioObjectGetPropertyData(id, &a, 0, std::ptr::null(), &mut size, &mut v as *mut u32 as *mut c_void) };
    (st == 0).then_some(v != 0)
}

/// 100 ms of 16 kHz mono 16-bit silence per buffer.
const SILENCE_BYTES: u32 = 3200;

extern "C" fn on_silence(_user: *mut c_void, q: AudioQueueRef, b: *mut AudioQueueBuffer) {
    let guard = AbortOnUnwind;
    // SAFETY: a buffer of this queue; zeroed to its capacity and enqueued again.
    unsafe {
        let b2 = &mut *b;
        std::ptr::write_bytes(b2.data as *mut u8, 0, b2.capacity as usize);
        b2.size = b2.capacity;
        AudioQueueEnqueueBuffer(q, b, 0, std::ptr::null());
    }
    std::mem::forget(guard);
}

/// Silence playing on the built-in speakers until dropped.
pub struct KeepAlive {
    q: AudioQueueRef,
    speakers: u32,
}

// SAFETY: the queue is only started, stopped and disposed, from whichever thread holds this.
unsafe impl Send for KeepAlive {}

impl KeepAlive {
    pub fn start() -> Result<KeepAlive, String> {
        let (speakers, uid) = built_in_speakers().ok_or("this Mac has no built-in speakers")?;
        let fmt = Asbd { sample_rate: RATE, format_id: fourcc(b"lpcm"), format_flags: 4 | 8, bytes_per_packet: 2, frames_per_packet: 1, bytes_per_frame: 2, channels_per_frame: 1, bits_per_channel: 16, reserved: 0 };
        let mut q: AudioQueueRef = std::ptr::null_mut();
        // SAFETY: a valid format; no user data; callbacks on the queue's own thread.
        let st = unsafe { AudioQueueNewOutput(&fmt, on_silence, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), 0, &mut q) };
        if st != 0 || q.is_null() {
            return Err(format!("AudioQueueNewOutput failed (OSStatus {st})"));
        }
        let k = KeepAlive { q, speakers };
        let cf = objc2_core_foundation::CFString::from_str(&uid);
        let ptr = objc2_core_foundation::CFRetained::as_ptr(&cf).as_ptr() as *const c_void;
        // SAFETY: the property takes a CFStringRef (the queue retains it).
        let st = unsafe { AudioQueueSetProperty(q, AQ_CURRENT_DEVICE, &ptr as *const *const c_void as *const c_void, std::mem::size_of::<*const c_void>() as u32) };
        if st != 0 {
            return Err(format!("selecting the built-in speakers failed (OSStatus {st})"));
        }
        for _ in 0..3 {
            let mut b: *mut AudioQueueBuffer = std::ptr::null_mut();
            // SAFETY: the queue's own buffers, zeroed before they are enqueued.
            unsafe {
                let st = AudioQueueAllocateBuffer(q, SILENCE_BYTES, &mut b);
                if st != 0 {
                    return Err(format!("AudioQueueAllocateBuffer failed (OSStatus {st})"));
                }
                std::ptr::write_bytes((*b).data as *mut u8, 0, SILENCE_BYTES as usize);
                (*b).size = SILENCE_BYTES;
                AudioQueueEnqueueBuffer(q, b, 0, std::ptr::null());
            }
        }
        // SAFETY: start now.
        let st = unsafe { AudioQueueStart(q, std::ptr::null()) };
        if st != 0 {
            return Err(format!("AudioQueueStart failed (OSStatus {st})"));
        }
        Ok(k)
    }

    /// Whether the built-in speakers are running (ours or anyone's).
    pub fn speakers_running(&self) -> Option<bool> {
        running_somewhere(self.speakers)
    }
}

impl Drop for KeepAlive {
    fn drop(&mut self) {
        // SAFETY: our queue; after Dispose(immediate) no callback runs again.
        unsafe {
            AudioQueueStop(self.q, 1);
            AudioQueueDispose(self.q, 1);
        }
    }
}

/// `--probe-mic-keepalive SECONDS`: the rule for this Mac's default input, then the keep-alive
/// held for SECONDS with the built-in speakers' running state read before, during and after.
/// Plays silence only; records nothing, so it needs no microphone grant. Exit 0 when the speakers
/// ran while it was held (or the Mac has none: `skip`), 1 when they did not.
pub fn probe_keepalive(seconds: f64) -> i32 {
    let input = default_input();
    let t = input.and_then(transport);
    println!("default-input={} transport-built-in={} wanted={} off={}", input.and_then(|d| prop_cfstring(d, NAME)).unwrap_or_else(|| "none".into()), t == Some(BUILT_IN), keepalive_wanted(keepalive_off(), t), keepalive_off());
    let Some((speakers, uid)) = built_in_speakers() else {
        println!("skip: no built-in speakers");
        return 0;
    };
    println!("speakers={uid} running-before={:?}", running_somewhere(speakers));
    let k = match KeepAlive::start() {
        Ok(k) => k,
        Err(e) => {
            println!("FAIL: {e}");
            return 1;
        }
    };
    std::thread::sleep(Duration::from_secs_f64(0.3));
    let during = k.speakers_running();
    std::thread::sleep(Duration::from_secs_f64((seconds - 0.3).max(0.0)));
    let late = k.speakers_running();
    drop(k);
    std::thread::sleep(Duration::from_millis(300));
    println!("running-during={during:?} running-late={late:?} running-after={:?}", running_somewhere(speakers));
    if during == Some(true) && late == Some(true) {
        println!("PASS: the built-in speakers ran for the whole hold");
        0
    } else {
        println!("FAIL: the built-in speakers were not running while the keep-alive was held");
        1
    }
}

// ── the queue ──────────────────────────────────────────────────────────────

#[derive(Default)]
struct Meter {
    sum_sq: f64,
    n: u64,
    peak: i32,
    last: Option<(f32, f32)>,
}

struct Ctx {
    file: Mutex<std::fs::File>,
    bytes: AtomicU64,
    running: AtomicBool,
    meter: Mutex<Meter>,
    /// Stretches of exact zero samples (`digital_silence`): a muted input, not a quiet room.
    silence: Mutex<dictation_core::digital_silence::Tracker>,
}

impl Ctx {
    fn new(file: std::fs::File) -> Arc<Ctx> {
        Arc::new(Ctx { file: Mutex::new(file), bytes: AtomicU64::new(0), running: AtomicBool::new(true), meter: Mutex::new(Meter::default()), silence: Mutex::new(dictation_core::digital_silence::Tracker::new(RATE as u32)) })
    }
}

extern "C" fn on_buffer(user: *mut c_void, q: AudioQueueRef, b: *mut AudioQueueBuffer, _t: *const c_void, _n: u32, _d: *const c_void) {
    let guard = AbortOnUnwind;
    // SAFETY: `user` is the Ctx the recorder thread keeps alive until the queue is disposed; `b` a
    // buffer of this queue holding `size` bytes of 16-bit samples.
    let (ctx, data) = unsafe {
        let ctx = &*(user as *const Ctx);
        let b = &*b;
        (ctx, std::slice::from_raw_parts(b.data as *const u8, b.size as usize))
    };
    feed_pcm(ctx, data);
    if ctx.running.load(Ordering::Acquire) {
        // SAFETY: re-enqueue this queue's own buffer.
        unsafe { AudioQueueEnqueueBuffer(q, b, 0, std::ptr::null()) };
    }
    std::mem::forget(guard);
}

/// One buffer of 16-bit samples: appended to the file, added to the meter's sums.
fn feed_pcm(ctx: &Ctx, data: &[u8]) {
    if !data.is_empty() {
        if let Ok(mut f) = ctx.file.lock() {
            if f.write_all(data).is_ok() {
                ctx.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
            }
        }
        let (mut sum, mut peak) = (0.0f64, 0i32);
        for c in data.as_chunks::<2>().0 {
            let s = i16::from_le_bytes([c[0], c[1]]) as i32;
            sum += (s * s) as f64;
            peak = peak.max(s.abs());
        }
        if let Ok(mut z) = ctx.silence.lock() {
            z.feed_le_bytes(data);
        }
        if let Ok(mut m) = ctx.meter.lock() {
            m.sum_sq += sum;
            m.n += (data.len() / 2) as u64;
            m.peak = m.peak.max(peak);
        }
        notify_meter();
    }
}

/// One meter tick per buffer, on the main thread (pill::audio_tick's WHY); ticks still queued
/// when the next buffer arrives are merged (the meter sums every sample since the last read).
static METER_PENDING: AtomicBool = AtomicBool::new(false);

fn notify_meter() {
    if !METER_PENDING.swap(true, Ordering::AcqRel) {
        sys::on_main(|| {
            METER_PENDING.store(false, Ordering::Release);
            super::pill::audio_tick();
        });
    }
}

struct AbortOnUnwind;
impl Drop for AbortOnUnwind {
    fn drop(&mut self) {
        std::process::abort();
    }
}

enum Cmd {
    Stop(u64),
    Discard,
}

/// One recorder: its thread holds the queue; this end lives on the main thread.
pub struct Handle {
    ctx: Arc<Ctx>,
    cmd: Sender<Cmd>,
    started: Instant,
    /// What the recorder did beyond recording, for the dictation's log (the speaker keep-alive).
    note: Option<String>,
}

impl Handle {
    pub fn elapsed(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// The recorder's note for the log, once.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// The stretches of exact zero samples so far (None: none of at least half a second).
    pub fn digital_silence(&self) -> Option<dictation_core::digital_silence::Report> {
        self.ctx.silence.lock().ok()?.report()
    }

    /// The pill's sample: average and peak dBFS of the samples since the last call (the last
    /// sample again when none came), and the seconds recorded. No CoreAudio call.
    pub fn meters(&self) -> Option<(f32, f32, f64)> {
        let mut m = self.ctx.meter.lock().ok()?;
        if m.n > 0 {
            let rms = (m.sum_sq / m.n as f64).sqrt();
            let db = |v: f64| if v <= 0.0 { -160.0 } else { (20.0 * (v / 32768.0).log10()).max(-160.0) as f32 };
            m.last = Some((db(rms), db(m.peak as f64)));
            m.sum_sq = 0.0;
            m.n = 0;
            m.peak = 0;
        }
        m.last.map(|(a, p)| (a, p, self.elapsed()))
    }

    /// Stops on the recorder's thread; `done(true)` on the main run loop once the file is
    /// complete, `done(false)` if that did not happen within the bound (the file is left as is).
    pub fn stop(&self, done: impl FnOnce(bool) + 'static) {
        let key = next_key();
        PENDING_STOP.with(|p| p.borrow_mut().insert(key, Box::new(done)));
        let _ = self.cmd.send(Cmd::Stop(key));
        let _ = sys::add_timer(stop_timeout(), 0.0, move || resolve_stop(key, false));
    }

    /// Stops and removes the file, entirely off the main thread (an abandoned or aborted start).
    pub fn discard(&self) {
        let _ = self.cmd.send(Cmd::Discard);
    }
}

pub enum Start {
    Ready(Handle, Option<String>),
    Failed(String),
    TimedOut,
}

type StartDone = Box<dyn FnOnce(Start)>;
type StopDone = Box<dyn FnOnce(bool)>;
thread_local! {
    static PENDING: std::cell::RefCell<HashMap<u64, StartDone>> = std::cell::RefCell::new(HashMap::new());
    static PENDING_STOP: std::cell::RefCell<HashMap<u64, StopDone>> = std::cell::RefCell::new(HashMap::new());
}

fn next_key() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

fn resolve_stop(key: u64, ok: bool) {
    if let Some(f) = PENDING_STOP.with(|p| p.borrow_mut().remove(&key)) {
        f(ok);
    }
}

/// The recorder thread's answer arrives (main thread): first answer wins; a late Ready is undone.
fn resolve_start(key: u64, r: Start) {
    match PENDING.with(|p| p.borrow_mut().remove(&key)) {
        Some(done) => done(r),
        None => {
            if !matches!(r, Start::TimedOut) {
                STUCK.fetch_sub(1, Ordering::SeqCst);
                if let Start::Ready(h, _) = r {
                    h.discard();
                }
                log("[gpt-dictate] a recorder that timed out started late; stopped and discarded");
            }
        }
    }
}

fn finish_wav(f: &mut std::fs::File, bytes: u64) -> std::io::Result<()> {
    let data = (bytes / 2 * 2).min(u32::MAX as u64 - 36) as u32;
    f.flush()?;
    f.seek(SeekFrom::Start(0))?;
    f.write_all(&dictation_core::audio::wav_header(data))?;
    f.sync_data()
}

/// Opens the queue on a new thread; `done` runs on the main run loop exactly once: with the
/// recorder and the input's name, a failure, or TimedOut after the bound.
pub fn start(path: &Path, done: impl FnOnce(Start) + 'static) {
    start_bounded(path, start_timeout(), done)
}

pub fn start_bounded(path: &Path, timeout: f64, done: impl FnOnce(Start) + 'static) {
    let key = next_key();
    PENDING.with(|p| p.borrow_mut().insert(key, Box::new(done)));
    let path: PathBuf = path.to_path_buf();
    let name = format!("inkwire-recorder-{}", path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
    let delay = TEST_DELAY_MS.load(Ordering::SeqCst);
    let spawned = std::thread::Builder::new().name(name).spawn(move || run(key, path, delay));
    if let Err(e) = spawned {
        if let Some(d) = PENDING.with(|p| p.borrow_mut().remove(&key)) {
            d(Start::Failed(format!("could not start the recorder's thread: {e}")));
        }
        return;
    }
    let _ = sys::add_timer(timeout, 0.0, move || {
        if let Some(d) = PENDING.with(|p| p.borrow_mut().remove(&key)) {
            STUCK.fetch_add(1, Ordering::SeqCst);
            d(Start::TimedOut);
        }
    });
}

fn post_start(key: u64, r: Start) {
    let slot = Mutex::new(Some(r));
    sys::on_main(move || {
        if let Some(r) = slot.lock().ok().and_then(|mut s| s.take()) {
            resolve_start(key, r);
        }
    });
}

/// Test seam (`--probe-dictation --from-wav FILE` only): the recorder plays this 16 kHz mono WAV's
/// samples into the recording in real time instead of opening CoreAudio. Never set in the daemon.
pub static TEST_SOURCE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The test seam's recorder: the file's PCM, 50 ms at a time, through the same callback path.
fn run_from_file(key: u64, path: PathBuf, src: &Path) {
    // Streamed, 50 ms at a time: reading the whole file would put the WAV's size on the heap and
    // into every footprint figure a probe takes (a 6-minute source is 11 MB).
    let mut pcm = match std::fs::File::open(src).and_then(|mut f| {
        let mut header = [0u8; 44];
        std::io::Read::read_exact(&mut f, &mut header).map(|_| f)
    }) {
        Ok(f) => f,
        Err(_) => return post_start(key, Start::Failed(format!("test seam: cannot read {}", src.display()))),
    };
    let file = match std::fs::File::create(&path).and_then(|mut f| f.write_all(&dictation_core::audio::wav_header(0)).map(|_| f)) {
        Ok(f) => f,
        Err(e) => return post_start(key, Start::Failed(format!("{}: {e}", path.display()))),
    };
    let ctx = Ctx::new(file);
    let (tx, rx) = channel::<Cmd>();
    post_start(key, Start::Ready(Handle { ctx: ctx.clone(), cmd: tx, started: Instant::now(), note: None }, Some("test seam (a WAV file)".into())));
    let feeder = {
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = vec![0u8; BUFFER_BYTES as usize];
            while ctx.running.load(Ordering::Acquire) {
                // The file's next 50 ms (a short read is topped up), then silence once it is played out.
                let mut n = 0;
                while n < buf.len() {
                    match pcm.read(&mut buf[n..]) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => n += k,
                    }
                }
                buf[n..].fill(0);
                feed_pcm(&ctx, &buf);
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    let cmd = rx.recv().unwrap_or(Cmd::Discard);
    ctx.running.store(false, Ordering::Release);
    let _ = feeder.join();
    finish(cmd, &ctx, &path);
}

fn finish(cmd: Cmd, ctx: &Ctx, path: &Path) {
    match cmd {
        Cmd::Discard => {
            let _ = std::fs::remove_file(path);
        }
        Cmd::Stop(k) => {
            let bytes = ctx.bytes.load(Ordering::Relaxed);
            let ok = ctx.file.lock().map(|mut f| finish_wav(&mut f, bytes).is_ok()).unwrap_or(false);
            if !ok {
                log(&format!("[gpt-dictate] could not finish {} ({bytes} bytes)", path.display()));
            }
            sys::on_main(move || resolve_stop(k, true));
        }
    }
}

/// The recorder's thread: opens the queue, answers, then waits for its one command.
fn run(key: u64, path: PathBuf, test_delay_ms: u64) {
    LIVE.fetch_add(1, Ordering::SeqCst);
    let _live = Live;
    if test_delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(test_delay_ms));
        return post_start(key, Start::Failed(format!("test seam: a start that hung {} s", test_delay_ms as f64 / 1000.0)));
    }
    if let Some(src) = TEST_SOURCE.get() {
        return run_from_file(key, path, src);
    }
    let (input, uid, device) = match chosen() {
        Ok(x) => x,
        Err(e) => return post_start(key, Start::Failed(e)),
    };
    // Before the microphone opens, so the speakers already run when its first buffer arrives. Held
    // to the end of this function: after the input queue is disposed, and on every early return.
    let (keep, note) = if keepalive_wanted(keepalive_off(), device.and_then(transport)) {
        match KeepAlive::start() {
            Ok(k) => (Some(k), Some("built-in microphone: silence plays on the built-in speakers while it records, so macOS's voice trigger leaves the microphone unmuted".to_string())),
            Err(e) => (None, Some(format!("built-in microphone: the speaker keep-alive did not start ({e}); macOS may mute the microphone after 3 s"))),
        }
    } else {
        (None, None)
    };
    let file = match std::fs::OpenOptions::new().create(true).truncate(true).write(true).read(true).open(&path) {
        Ok(mut f) => {
            if let Err(e) = f.write_all(&dictation_core::audio::wav_header(0)) {
                return post_start(key, Start::Failed(format!("{}: {e}", path.display())));
            }
            f
        }
        Err(e) => return post_start(key, Start::Failed(format!("{}: {e}", path.display()))),
    };
    let ctx = Ctx::new(file);
    let fmt = Asbd { sample_rate: RATE, format_id: fourcc(b"lpcm"), format_flags: 4 | 8, bytes_per_packet: 2, frames_per_packet: 1, bytes_per_frame: 2, channels_per_frame: 1, bits_per_channel: 16, reserved: 0 };
    let mut q: AudioQueueRef = std::ptr::null_mut();
    let user = Arc::as_ptr(&ctx) as *mut c_void;
    // SAFETY: the format is valid; `user` stays alive (ctx is held below) until the queue is disposed.
    let st = unsafe { AudioQueueNewInput(&fmt, on_buffer, user, std::ptr::null(), std::ptr::null(), 0, &mut q) };
    if st != 0 || q.is_null() {
        let _ = std::fs::remove_file(&path);
        return post_start(key, Start::Failed(format!("AudioQueueNewInput failed (OSStatus {st})")));
    }
    let fail = |what: &str, st: OSStatus| {
        // SAFETY: our queue, never used again.
        unsafe { AudioQueueDispose(q, 1) };
        let _ = std::fs::remove_file(&path);
        post_start(key, Start::Failed(format!("{what} failed (OSStatus {st})")));
    };
    if let Some(uid) = &uid {
        let cf = objc2_core_foundation::CFString::from_str(uid);
        let ptr = objc2_core_foundation::CFRetained::as_ptr(&cf).as_ptr() as *const c_void;
        // SAFETY: the property takes a CFStringRef (the queue retains it).
        let st = unsafe { AudioQueueSetProperty(q, AQ_CURRENT_DEVICE, &ptr as *const *const c_void as *const c_void, std::mem::size_of::<*const c_void>() as u32) };
        if st != 0 {
            return fail("selecting the input override", st);
        }
    }
    for _ in 0..BUFFERS {
        let mut b: *mut AudioQueueBuffer = std::ptr::null_mut();
        // SAFETY: allocating and enqueueing the queue's own buffers.
        let st = unsafe { AudioQueueAllocateBuffer(q, BUFFER_BYTES, &mut b) };
        if st != 0 {
            return fail("AudioQueueAllocateBuffer", st);
        }
        unsafe { AudioQueueEnqueueBuffer(q, b, 0, std::ptr::null()) };
    }
    // SAFETY: start now.
    let st = unsafe { AudioQueueStart(q, std::ptr::null()) };
    if st != 0 {
        return fail("AudioQueueStart", st);
    }
    let (tx, rx) = channel::<Cmd>();
    post_start(key, Start::Ready(Handle { ctx: ctx.clone(), cmd: tx, started: Instant::now(), note }, input));
    let cmd = rx.recv().unwrap_or(Cmd::Discard);
    ctx.running.store(false, Ordering::Release);
    // SAFETY: stop and dispose our queue; after Dispose(immediate) no callback runs again.
    unsafe {
        AudioQueueStop(q, 1);
        AudioQueueDispose(q, 1);
    }
    drop(keep);
    finish(cmd, &ctx, &path);
}

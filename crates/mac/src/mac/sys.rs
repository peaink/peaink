//! The shell's hand-written `unsafe`, as safe wrappers, apart from small places named where they
//! are (the tap callbacks' one-line event borrow, the probes that call a callback through its fn
//! pointer). `tool/count-unsafe.ts` counts every line; the gate prints the count.

use objc2_application_services::{AXError, AXIsProcessTrusted, AXUIElement};
use objc2_core_foundation::{kCFRunLoopCommonModes, CFMachPort, CFRetained, CFRunLoop, CFRunLoopMode, CFRunLoopTimer, CFString, CFType, CFAbsoluteTimeGetCurrent};
use objc2_core_graphics::{CGEvent, CGEventMask, CGEventTapCallBack, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement};
use std::ptr::NonNull;

/// The kernel's own accounting of a process (proc_pid_rusage, RUSAGE_INFO_V4): the figures
/// macOS uses for memory pressure and the benchmark's bench.ts reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub footprint: u64,
    pub peak_footprint: u64,
    pub resident: u64,
    pub instructions: u64,
    pub cpu_ns: u64,
    pub idle_wakeups: u64,
    pub interrupt_wakeups: u64,
}

pub fn usage(pid: i32) -> Option<Usage> {
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&mut info as *mut libc::rusage_info_v4).cast()) };
    (rc == 0).then_some(Usage {
        footprint: info.ri_phys_footprint,
        peak_footprint: info.ri_lifetime_max_phys_footprint,
        resident: info.ri_resident_size,
        instructions: info.ri_instructions,
        cpu_ns: ticks_to_ns(info.ri_user_time + info.ri_system_time),
        idle_wakeups: info.ri_pkg_idle_wkups,
        interrupt_wakeups: info.ri_interrupt_wkups,
    })
}

/// rusage's CPU times are mach ticks (41.67 ns each on Apple silicon), as bench.ts converts.
#[allow(deprecated)] // libc points at the mach2 crate; one call is not worth a dependency
fn ticks_to_ns(t: u64) -> u64 {
    let mut tb = libc::mach_timebase_info { numer: 0, denom: 0 };
    unsafe { libc::mach_timebase_info(&mut tb) };
    if tb.denom == 0 { t } else { t * tb.numer as u64 / tb.denom as u64 }
}

pub fn host_name() -> String {
    let mut b = [0u8; 256];
    if unsafe { libc::gethostname(b.as_mut_ptr().cast(), b.len()) } != 0 {
        return "?".into();
    }
    String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(0)]).into_owned()
}

pub fn getpid() -> i32 {
    std::process::id() as i32
}

extern "C" {
    static mach_task_self_: u32;
    fn task_info(task: u32, flavor: i32, info: *mut u32, count: *mut u32) -> i32;
}

/// task_info(mach_task_self(), flavor, ...): the caller sizes `info` for the flavor.
///
/// # Safety
/// `info` must hold `*count` natural_t.
pub unsafe fn task_info_self(flavor: i32, info: *mut u32, count: &mut u32) -> i32 {
    task_info(mach_task_self_, flavor, info, count)
}

/// Bytes this process has allocated and not freed, over every malloc zone (malloc_zone_statistics with no zone sums
/// them). Unlike the footprint it does not move when the kernel compresses, drops or recounts pages.
pub fn heap_in_use() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct Stats {
        blocks: u32,
        in_use: usize,
        max_in_use: usize,
        allocated: usize,
    }
    extern "C" {
        fn malloc_zone_statistics(zone: *mut std::ffi::c_void, stats: *mut Stats);
    }
    let mut s = Stats::default();
    unsafe { malloc_zone_statistics(std::ptr::null_mut(), &mut s) };
    s.in_use as u64
}

/// Bytes of memory this process has written and still holds, resident or compressed (vmmap's DIRTY + SWAPPED), split
/// into (malloc's regions, everything else), from a walk of its own regions. A page the system compresses moves from
/// one count to the other, so the sum stays. For probes: a few thousand system calls.
pub fn held() -> (u64, u64) {
    extern "C" {
        fn mach_vm_region_recurse(task: u32, addr: *mut u64, size: *mut u64, depth: *mut u32, info: *mut u32, count: *mut u32) -> i32;
    }
    // struct vm_region_submap_info_64 (packed to 4 bytes) as natural_t: [5] user_tag, [8] pages_swapped_out,
    // [9] pages_dirtied, [12] is_submap; 19 in all.
    const COUNT: u32 = 19;
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    let (mut addr, mut depth, mut heap, mut other) = (0u64, 0u32, 0u64, 0u64);
    loop {
        let (mut size, mut info, mut count) = (0u64, [0u32; COUNT as usize], COUNT);
        if unsafe { mach_vm_region_recurse(mach_task_self_, &mut addr, &mut size, &mut depth, info.as_mut_ptr(), &mut count) } != 0 {
            return (heap, other);
        }
        if info[12] != 0 {
            depth += 1; // the shared region: go into it, not over it
            continue;
        }
        let bytes = (info[8] as u64 + info[9] as u64) * page;
        // VM_MEMORY_MALLOC (1) to VM_MEMORY_MALLOC_PROB_GUARD (13), but for VM_MEMORY_SBRK (5) and ANALYSIS_TOOL (10).
        if matches!(info[5], 1..=4 | 6..=9 | 11..=13) { heap += bytes } else { other += bytes }
        addr += size;
    }
}

/// `--probe-gpt-memory --plant-leak`: `bytes` written and never freed, half from malloc, half mapped.
pub fn plant_leak(bytes: usize) {
    std::mem::forget(vec![1u8; bytes / 2]);
    let n = bytes / 2;
    unsafe {
        let p = libc::mmap(std::ptr::null_mut(), n, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_ANON | libc::MAP_PRIVATE, -1, 0);
        if p != libc::MAP_FAILED {
            std::ptr::write_bytes(p.cast::<u8>(), 1, n);
        }
    }
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    unsafe { libc::arc4random_buf(v.as_mut_ptr().cast(), n) };
    v
}

/// SIGKILL to this process's whole group, as launchd does to a dead job's (a probe only).
pub fn kill_own_group() -> ! {
    unsafe { libc::kill(0, libc::SIGKILL) };
    std::process::exit(137)
}

pub fn is_group_leader() -> bool {
    unsafe { libc::getpgrp() == libc::getpid() }
}

/// Leave the parent's process group; false with errno text when it fails.
pub fn new_session() -> Result<(), String> {
    if unsafe { libc::setsid() } == -1 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

/// A probe that writes into ssh's stdin must see a broken pipe as an error.
pub fn ignore_sigpipe() {
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
}

// ── Core Graphics / Core Foundation ─────────────────────────────────────────

/// `CGEventTapCreate`. The callback must be a correct tap callback: every one in tap.rs returns
/// the event it was given, unretained (pass-through), which `--probe-tap-retain` pins.
pub fn tap_create(at: CGEventTapLocation, place: CGEventTapPlacement, mask: CGEventMask, cb: CGEventTapCallBack) -> Option<CFRetained<CFMachPort>> {
    unsafe { CGEvent::tap_create(at, place, CGEventTapOptions::Default, mask, cb, std::ptr::null_mut()) }
}

pub fn common_modes() -> Option<&'static CFRunLoopMode> {
    unsafe { kCFRunLoopCommonModes }
}

/// Runs `f` on the main run loop's thread, soon (CFRunLoopPerformBlock + wake up). Thread-safe.
pub fn on_main(f: impl Fn() + 'static) {
    let Some(rl) = CFRunLoop::main() else { return };
    perform_on(&rl, f);
}

/// Runs `f` on `rl`'s thread, soon. CFRunLoopPerformBlock and CFRunLoopWakeUp are thread-safe.
pub fn perform_on(rl: &CFRunLoop, f: impl Fn() + 'static) {
    let block = block2::RcBlock::new(f);
    unsafe { rl.perform_block(common_modes().map(|m| m.as_ref()), Some(&block)) };
    rl.wake_up();
}

/// A timer on the current run loop, every `interval` s (0 = once) after `delay` s, with 10 %
/// tolerance so wakeups coalesce.
pub fn add_timer(delay: f64, interval: f64, f: impl Fn() + 'static) -> Option<CFRetained<CFRunLoopTimer>> {
    let block = block2::RcBlock::new(move |_t: *mut CFRunLoopTimer| f());
    let at = CFAbsoluteTimeGetCurrent() + delay;
    let t = unsafe { CFRunLoopTimer::with_handler(None, at, interval, 0, 0, Some(&block)) }?;
    unsafe { t.set_tolerance(if interval > 0.0 { interval } else { delay } * 0.1) };
    CFRunLoop::current()?.add_timer(Some(&t), common_modes());
    Some(t)
}

// ── Accessibility ───────────────────────────────────────────────────────────

/// Whether this binary holds the Accessibility grant. Never prompts and never adds a row to
/// System Settings (AXIsProcessTrusted, not ...WithOptions).
pub fn ax_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// Input Monitoring (ListenEvent) and PostEvent, as TCC has them for this process; neither
/// call prompts.
pub fn preflight() -> (bool, bool) {
    (objc2_core_graphics::CGPreflightListenEventAccess(), objc2_core_graphics::CGPreflightPostEventAccess())
}

/// The focused window of app `pid` (AXFocusedWindow), or None: no grant, no window, or the app
/// does not answer. A read only.
pub fn focused_window(pid: i32) -> Option<CFRetained<AXUIElement>> {
    let app = unsafe { AXUIElement::new_application(pid) };
    // An app that does not answer costs 0.5 s here, not Accessibility's default 6 s.
    unsafe { app.set_messaging_timeout(0.5) };
    let attr = CFString::from_static_str("AXFocusedWindow");
    let mut value: *const CFType = std::ptr::null();
    let err = unsafe { app.copy_attribute_value(&attr, NonNull::from(&mut value)) };
    let value = NonNull::new(value as *mut CFType)?;
    let value = unsafe { CFRetained::from_raw(value) };
    if err != AXError::Success {
        return None;
    }
    value.downcast::<AXUIElement>().ok()
}

/// `-[NSPasteboard releaseGlobally]`, which objc2-app-kit 0.3.2 does not bind.
pub fn pasteboard_release_globally(pb: &objc2_app_kit::NSPasteboard) {
    let _: () = unsafe { objc2::msg_send![pb, releaseGlobally] };
}


#[link(name = "AVFoundation", kind = "framework")]
extern "C" {}

/// AVCaptureDevice's microphone authorization for this process (AVMediaTypeAudio is "soun"):
/// "authorized", "denied", "restricted", "not-determined". Never prompts.
pub fn microphone_status() -> &'static str {
    let Some(cls) = objc2::runtime::AnyClass::get(c"AVCaptureDevice") else { return "unknown" };
    let media = objc2_foundation::NSString::from_str("soun");
    let s: isize = unsafe { objc2::msg_send![cls, authorizationStatusForMediaType: &*media] };
    match s {
        0 => "not-determined",
        1 => "restricted",
        2 => "denied",
        3 => "authorized",
        _ => "unknown",
    }
}

/// Opens `url` with its default app (NSWorkspace), on the main run loop.
pub fn open_url_on_main(url: &str) {
    let url = url.to_string();
    on_main(move || {
        let Some(u) = objc2_foundation::NSURL::URLWithString(&objc2_foundation::NSString::from_str(&url)) else { return };
        objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&u);
    });
}

/// `f` once, `delay` s from now, on the main run loop (from any thread).
pub fn add_timer_on_main(delay: f64, f: impl Fn() + Send + Sync + 'static) {
    let f = std::sync::Arc::new(f);
    on_main(move || {
        let f = f.clone();
        let _ = add_timer(delay, 0.0, move || f());
    });
}

/// A timer on the current run loop with an explicit tolerance (`add_timer`'s is 10 %).
pub fn add_timer_tolerance(delay: f64, interval: f64, tolerance: f64, f: impl Fn() + 'static) -> Option<CFRetained<CFRunLoopTimer>> {
    let t = add_timer(delay, interval, f)?;
    // SAFETY: a plain setter on a timer we own.
    unsafe { t.set_tolerance(tolerance) };
    Some(t)
}

/// Milliseconds since 1970 (Orca's lastOutputAt clock).
pub fn epoch_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

/// Asks macOS for the microphone (AVCaptureDevice requestAccessForMediaType:, the system's own
/// prompt, first use only); `done(granted)` runs on the main run loop.
pub fn request_microphone(done: impl Fn(bool) + Send + Sync + 'static) {
    let Some(cls) = objc2::runtime::AnyClass::get(c"AVCaptureDevice") else { return done(false) };
    let media = objc2_foundation::NSString::from_str("soun");
    let done = std::sync::Arc::new(done);
    let block = block2::RcBlock::new(move |granted: objc2::runtime::Bool| {
        let d = done.clone();
        let g = granted.as_bool();
        on_main(move || d(g));
    });
    let _: () = unsafe { objc2::msg_send![cls, requestAccessForMediaType: &*media, completionHandler: &*block] };
}

/// `f` on the main queue whenever the Mac is about to sleep (NSWorkspaceWillSleepNotification).
pub fn on_will_sleep(f: impl Fn() + 'static) {
    on_workspace_note("NSWorkspaceWillSleepNotification", move |_| f());
}

/// `f` on the main queue whenever the Mac has woken from sleep (NSWorkspaceDidWakeNotification).
pub fn on_did_wake(f: impl Fn() + 'static) {
    on_workspace_note("NSWorkspaceDidWakeNotification", move |_| f());
}

/// `f(bundle id)` on the main queue whenever an app becomes frontmost
/// (NSWorkspaceDidActivateApplicationNotification's NSWorkspaceApplicationKey).
pub fn on_app_activated(f: impl Fn(String) + 'static) {
    on_workspace_note("NSWorkspaceDidActivateApplicationNotification", move |n| {
        // SAFETY: userInfo is an NSDictionary; its application key holds an NSRunningApplication.
        let bundle = unsafe {
            let info: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> = objc2::msg_send![n, userInfo];
            let key = objc2_foundation::NSString::from_str("NSWorkspaceApplicationKey");
            let app: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> = match &info {
                Some(i) => objc2::msg_send![&**i, objectForKey: &*key],
                None => None,
            };
            let b: Option<objc2::rc::Retained<objc2_foundation::NSString>> = match &app {
                Some(a) => objc2::msg_send![&**a, bundleIdentifier],
                None => None,
            };
            b.map(|b| b.to_string()).unwrap_or_default()
        };
        f(bundle)
    });
}

/// `f(notification)` on the main queue for each of NSWorkspace's notifications called `name`.
fn on_workspace_note(name: &str, f: impl Fn(&objc2::runtime::AnyObject) + 'static) {
    let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
    let center: objc2::rc::Retained<objc2::runtime::AnyObject> = unsafe { objc2::msg_send![&*ws, notificationCenter] };
    let Some(qcls) = objc2::runtime::AnyClass::get(c"NSOperationQueue") else { return };
    let main: objc2::rc::Retained<objc2::runtime::AnyObject> = unsafe { objc2::msg_send![qcls, mainQueue] };
    observe(&center, name, Some(&main), f);
}

/// `f(notification)` for each of this process's own notifications called `name` (the default center: NSApplication's
/// launch and activation notifications, for one), on the thread that posts it, before the poster goes on.
pub fn on_app_note(name: &str, f: impl Fn(&objc2::runtime::AnyObject) + 'static) {
    let Some(ccls) = objc2::runtime::AnyClass::get(c"NSNotificationCenter") else { return };
    let center: objc2::rc::Retained<objc2::runtime::AnyObject> = unsafe { objc2::msg_send![ccls, defaultCenter] };
    observe(&center, name, None, f);
}

/// One block observer on `center` for `name`, on `queue` (None: the posting thread, synchronously).
fn observe(center: &objc2::runtime::AnyObject, name: &str, queue: Option<&objc2::runtime::AnyObject>, f: impl Fn(&objc2::runtime::AnyObject) + 'static) {
    let name = objc2_foundation::NSString::from_str(name);
    let queue = queue.map_or(std::ptr::null(), |q| q as *const objc2::runtime::AnyObject);
    // SAFETY: the notification outlives the block's call.
    let block = block2::RcBlock::new(move |n: std::ptr::NonNull<objc2::runtime::AnyObject>| f(unsafe { n.as_ref() }));
    // SAFETY: NSNotificationCenter's block observer; a null object and a null queue are allowed by its contract.
    let token: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> = unsafe { objc2::msg_send![center, addObserverForName: &*name, object: std::ptr::null::<objc2::runtime::AnyObject>(), queue: queue, usingBlock: &*block] };
    // The observer lives as long as the process.
    std::mem::forget(token);
}

/// Turns on an Electron app's accessibility tree once per pid (AXManualAccessibility), waiting
/// 0.4 s the first time; a messaging timeout of 0.25 s on the app element.
fn ax_app(pid: i32) -> CFRetained<AXUIElement> {
    static ENABLED: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    let app = unsafe { AXUIElement::new_application(pid) };
    unsafe { app.set_messaging_timeout(0.25) };
    let mut e = ENABLED.lock().unwrap_or_else(|x| x.into_inner());
    if !e.contains(&pid) {
        e.push(pid);
        let attr = CFString::from_static_str("AXManualAccessibility");
        let yes = objc2_core_foundation::CFBoolean::new(true);
        unsafe { app.set_attribute_value(&attr, yes) };
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    app
}

pub fn ax_attr(el: &AXUIElement, name: &'static str) -> Option<CFRetained<CFType>> {
    let attr = CFString::from_static_str(name);
    let mut value: *const CFType = std::ptr::null();
    let err = unsafe { el.copy_attribute_value(&attr, NonNull::from(&mut value)) };
    let v = NonNull::new(value as *mut CFType)?;
    let v = unsafe { CFRetained::from_raw(v) };
    (err == AXError::Success).then_some(v)
}

/// The focused text element's value and the caret's UTF-16 offset (Accessibility), or None.
pub fn focused_text_and_caret(pid: i32) -> Option<(String, usize)> {
    let app = ax_app(pid);
    let el = ax_attr(&app, "AXFocusedUIElement")?.downcast::<AXUIElement>().ok()?;
    let text = ax_attr(&el, "AXValue")?.downcast::<CFString>().ok()?.to_string();
    let range = ax_attr(&el, "AXSelectedTextRange")?.downcast::<objc2_application_services::AXValue>().ok()?;
    let mut r = objc2_core_foundation::CFRange { location: 0, length: 0 };
    let ok = unsafe { range.value(objc2_application_services::AXValueType::CFRange, NonNull::from(&mut r).cast()) };
    (ok && r.location >= 0).then_some((text, r.location as usize))
}

/// Whether the focused element of a web-hosted app is an xterm.js terminal (its DOM class list).
pub fn focus_is_xterm(pid: i32) -> bool {
    let app = ax_app(pid);
    let Some(el) = ax_attr(&app, "AXFocusedUIElement").and_then(|v| v.downcast::<AXUIElement>().ok()) else { return false };
    let Some(list) = ax_attr(&el, "AXDOMClassList").and_then(|v| v.downcast::<objc2_core_foundation::CFArray>().ok()) else { return false };
    let n = list.count();
    (0..n).any(|i| {
        let p = unsafe { list.value_at_index(i) };
        !p.is_null() && unsafe { &*(p as *const CFString) }.to_string() == "xterm-helper-textarea"
    })
}

/// Presses the menu-bar item at `path` (exact titles, menu bar down) of app `pid` with AXPress on
/// the item itself, never opening a menu on screen (HotkeySteps.swift pressMenuItem). None =
/// pressed; else why not.
pub fn press_menu_item(pid: i32, path: &[String]) -> Option<String> {
    let app = unsafe { AXUIElement::new_application(pid) };
    unsafe { app.set_messaging_timeout(0.5) };
    let children = |el: &AXUIElement| -> Vec<CFRetained<AXUIElement>> {
        let Some(list) = ax_attr(el, "AXChildren").and_then(|v| v.downcast::<objc2_core_foundation::CFArray>().ok()) else { return Vec::new() };
        (0..list.count())
            .filter_map(|i| {
                let p = unsafe { list.value_at_index(i) } as *mut AXUIElement;
                // SAFETY: the array holds AXUIElements; retained for our own copy.
                NonNull::new(p).map(|p| unsafe { CFRetained::retain(p) })
            })
            .collect()
    };
    let title = |el: &AXUIElement| ax_attr(el, "AXTitle").and_then(|v| v.downcast::<CFString>().ok()).map(|s| s.to_string());
    let Some(mut container) = ax_attr(&app, "AXMenuBar").and_then(|v| v.downcast::<AXUIElement>().ok()) else {
        return Some("the app has no readable menu bar".into());
    };
    for (i, want) in path.iter().enumerate() {
        let Some(item) = children(&container).into_iter().find(|c| title(c).as_deref() == Some(want.as_str())) else {
            return Some(format!("no menu item '{want}' at level {}", i + 1));
        };
        if i == path.len() - 1 {
            let enabled = ax_attr(&item, "AXEnabled").and_then(|v| v.downcast::<objc2_core_foundation::CFBoolean>().ok()).map(|b| b.as_bool());
            if enabled == Some(false) {
                return Some(format!("menu item '{want}' is disabled"));
            }
            let st = unsafe { item.perform_action(&CFString::from_static_str("AXPress")) };
            return if st == AXError::Success { None } else { Some(format!("AXPress on '{want}' failed ({})", st.0)) };
        }
        // A menu-bar item or a submenu item holds one AXMenu whose children are the items.
        let Some(menu) = children(&item).into_iter().next() else { return Some(format!("'{want}' has no submenu")) };
        container = menu;
    }
    Some("empty menu path".into())
}

/// This user's login name (NSUserName).
pub fn user_name() -> String {
    // SAFETY: getpwuid's record is read at once, before any other call could reuse it.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_name.is_null() {
            return dictation_core::env::var("USER").unwrap_or_default();
        }
        std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
    }
}

/// This user's temporary folder (confstr _CS_DARWIN_USER_TEMP_DIR), as a spawned child's TMPDIR.
pub fn user_temp_dir() -> Option<String> {
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: buf is writable for its length.
    let n = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), buf.len()) };
    if n == 0 || n > buf.len() {
        return None;
    }
    std::ffi::CStr::from_bytes_until_nul(&buf).ok().map(|c| c.to_string_lossy().into_owned())
}

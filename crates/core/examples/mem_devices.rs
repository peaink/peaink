//! Memory of the device profiles' press matcher (item 474, the test-memory-budget pattern): a counting allocator
//! around 1,000 synthetic HID values fed to one opened device's `Buttons` (500 presses of the DJI receiver's Link
//! button, down and up), plus 1,000 values of a usage the profile does not bind. The values must allocate nothing:
//! no allocation, no growth of live bytes. Exit 0 within budget, 1 over it.
//!   cargo run --example mem_devices
use dictation_core::devices::{self, Action, Buttons};
use dictation_core::layers::builtin;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering::Relaxed};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        LIVE.fetch_add(l.size() as isize, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;

fn main() {
    // Every catalog profile ships off (item 474); the person's one line turns the DJI receiver's on.
    let mut profiles = devices::parse(builtin::DEVICES).expect("the catalog parses");
    profiles.iter_mut().filter(|p| p.id == "dji-mic-mini-2s").for_each(|p| p.enabled = true);
    let mut b = Buttons::for_device(&profiles, 0x2CA3, 0x4011).expect("the receiver is bound");
    let (allocs, live) = (ALLOCS.load(Relaxed), LIVE.load(Relaxed));
    let mut toggles = 0;
    for i in 0..1_000 {
        if b.hid(0x0C, 0xE9, (i % 2 == 0) as i64) == Some(Action::Toggle) {
            toggles += 1;
        }
    }
    for i in 0..1_000 {
        assert!(b.hid(0x0C, 0xEA, (i % 2) as i64).is_none());
    }
    let (d_allocs, d_live) = (ALLOCS.load(Relaxed) - allocs, LIVE.load(Relaxed) - live);
    println!("mem_devices: 2,000 HID values, {toggles} toggles, {d_allocs} allocations, {d_live} bytes of growth");
    let ok = toggles == 500 && d_allocs == 0 && d_live == 0;
    if !ok {
        eprintln!("mem_devices: over budget (want 500 toggles, 0 allocations, 0 bytes)");
    }
    std::process::exit(if ok { 0 } else { 1 });
}

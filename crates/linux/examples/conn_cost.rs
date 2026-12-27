//! Where a session-bus connection's memory goes (the idle cost of the screen-reader bridge): this process's private
//! dirty memory by kind of mapping (the heap, anonymous maps, the binary's own data, the rest), before and after a
//! first, second and third `Conn::session()`, and after the first is dropped. A first connection that costs much
//! more than the second is one-time setup (code paths and statics touched once per process), which any other D-Bus
//! use in the process pays anyway; the second's cost is what each connection keeps.
//!
//!   conn_cost            (needs a session bus: DBUS_SESSION_BUS_ADDRESS or $XDG_RUNTIME_DIR/bus)
fn main() {
    #[cfg(target_os = "linux")]
    {
        use dictation_linux::dbus::Conn;
        fn dirty() -> [u64; 4] {
            // [heap, anonymous, the binary's data, the rest], Private_Dirty in KiB.
            let s = std::fs::read_to_string("/proc/self/smaps").unwrap_or_default();
            let exe = std::fs::read_link("/proc/self/exe").map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let mut out = [0u64; 4];
            let mut kind = 3;
            for l in s.lines() {
                let f: Vec<&str> = l.split_whitespace().collect();
                if f.len() >= 5 && f[0].contains('-') && !f[0].ends_with(':') {
                    let name = f.get(5).copied().unwrap_or("");
                    kind = if name == "[heap]" { 0 } else if name.is_empty() { 1 } else if !exe.is_empty() && name == exe { 2 } else { 3 };
                } else if f.first() == Some(&"Private_Dirty:") {
                    out[kind] += f.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
                }
            }
            out
        }
        // What the allocator itself holds in use (glibc's count; none on musl), against the pages the kernel counts:
        // under an emulator that translates code (Rosetta in a Mac's Linux VM), the translations of code run for the
        // first time are anonymous memory of the process too, which a native machine does not have.
        fn in_use() -> i64 {
            #[cfg(target_env = "gnu")]
            {
                // SAFETY: mallinfo2 only reads the allocator's counters.
                (unsafe { libc::mallinfo2() }.uordblks / 1024) as i64
            }
            #[cfg(not(target_env = "gnu"))]
            {
                -1
            }
        }
        fn show(what: &str, before: [u64; 4], now: [u64; 4]) {
            let d: Vec<i64> = (0..4).map(|i| now[i] as i64 - before[i] as i64).collect();
            println!("{what:<34} heap {:+5}  anon {:+5}  binary {:+5}  rest {:+5}  (KiB; total now {} KiB; allocator in use {} KiB)", d[0], d[1], d[2], d[3], now.iter().sum::<u64>(), in_use());
        }
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        println!("emulated by rosetta: {}", maps.lines().any(|l| l.contains("rosetta")));
        let start = dirty();
        println!("{:<34} heap {:5}  anon {:5}  binary {:5}  rest {:5}  (allocator in use {} KiB)", "start", start[0], start[1], start[2], start[3], in_use());
        let a = Conn::session().expect("a session bus");
        let one = dirty();
        show("first connection", start, one);
        let b = Conn::session().expect("a session bus");
        let two = dirty();
        show("second connection", one, two);
        let c = Conn::session().expect("a session bus");
        let three = dirty();
        show("third connection", two, three);
        drop(a);
        let dropped = dirty();
        show("first dropped", three, dropped);
        drop((b, c));
        show("all dropped (against start)", start, dirty());
    }
}

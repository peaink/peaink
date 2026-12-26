//! The smallest program that offers one window through the app's own AT-SPI bridge (`dictation_linux::atspi`), then
//! idles on its sockets: the item 912 measurement against AccessKit's Unix adapter (memory, threads, binary size),
//! with a screen reader on and off. `atspi_idle` prints its pid, then serves until killed.
fn main() {
    #[cfg(target_os = "linux")]
    {
        use dictation_linux::atspi::{role, state, Bridge, Obj, Tree};
        fn log(m: &str) {
            eprintln!("{m}");
        }
        let mut b = Bridge::new("probe", log);
        let mut t = Tree::new("window", role::FRAME, "probe window", (0, 0, 300, 100));
        let mut d = Obj::new("button", role::PUSH_BUTTON, "Download");
        d.set(state::FOCUSABLE, true);
        d.actions = vec!["click"];
        d.rect = Some((10, 10, 100, 30));
        let i = t.push(0, d);
        t.focus = Some(i);
        t.active = true;
        b.set(1, t, true);
        eprintln!("atspi_idle ready, pid {}", std::process::id());
        loop {
            let mut fds: Vec<libc::pollfd> = b.fds().into_iter().map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
            if !b.pending() {
                // SAFETY: pollfds on the bridge's own sockets; without any (no session bus), a plain sleep.
                unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, if fds.is_empty() { 3_600_000 } else { -1 }) };
            }
            b.pump();
        }
    }
}

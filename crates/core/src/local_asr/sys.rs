//! What the local engine asks of a Unix system (the Mac and Linux shells; Windows answers in its own shell): the
//! computer's memory, for the recommendation, and the free space where a model is downloaded.

use std::path::Path;

/// The computer's memory in whole GiB, rounded to the nearest (an "8 GB" Mac reports 8), or 0 when unknown.
pub fn total_memory_gib() -> u64 {
    let bytes = total_memory_bytes().unwrap_or(0);
    (bytes + (1 << 29)) >> 30
}

#[cfg(target_os = "macos")]
fn total_memory_bytes() -> Option<u64> {
    let mut v: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    let r = unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), (&mut v as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0) };
    (r == 0).then_some(v)
}

#[cfg(not(target_os = "macos"))]
fn total_memory_bytes() -> Option<u64> {
    let mut i: libc::sysinfo = unsafe { std::mem::zeroed() };
    if unsafe { libc::sysinfo(&mut i) } != 0 {
        return None;
    }
    Some(i.totalram as u64 * i.mem_unit as u64)
}

/// The bytes an unprivileged process may still write on the volume holding `dir` (or its nearest existing parent).
pub fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let mut d = dir;
    while !d.exists() {
        d = d.parent()?;
    }
    let c = std::ffi::CString::new(d.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

/// Ctrl-C for `dictation local-engine`: the first sets [`super::cli::CANCEL`] (the download stops at its next chunk,
/// what was fetched kept); a second ends the command at once (exit 130), for a download stuck waiting on the network.
pub fn on_interrupt() {
    extern "C" fn handler(_: libc::c_int) {
        use std::sync::atomic::Ordering;
        if super::cli::CANCEL.swap(true, Ordering::SeqCst) {
            // SAFETY: _exit is async-signal-safe.
            unsafe { libc::_exit(130) };
        }
    }
    // SAFETY: installs a handler that only touches an atomic and calls _exit.
    unsafe { libc::signal(libc::SIGINT, handler as extern "C" fn(libc::c_int) as libc::sighandler_t) };
}

/// Ends the helper named in the engine's pid file (`<pid>\n<path>\n`, [`super::choice::PID_FILE`]), only while that
/// process is still running that program (a process id the system has since given to another program is left
/// alone), and waits up to 3 s for it to go. True when no helper of ours runs any more.
pub fn end_helper(pid_file: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(pid_file) else { return true };
    let mut l = text.lines();
    let (Some(Ok(pid)), Some(path)) = (l.next().map(|p| p.trim().parse::<i32>()), l.next()) else { return true };
    // Both sides resolved, so a link in either path (macOS's /var and /private/var) never hides our own helper.
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let want = real(Path::new(path.trim()));
    let runs = |pid: i32| exe_of(pid).map(|e| real(&e)).as_deref() == Some(want.as_path());
    if pid <= 1 || !runs(pid) {
        let _ = std::fs::remove_file(pid_file);
        return true;
    }
    unsafe { libc::kill(pid, libc::SIGTERM) };
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !runs(pid) {
            let _ = std::fs::remove_file(pid_file);
            return true;
        }
    }
    unsafe { libc::kill(pid, libc::SIGKILL) };
    std::thread::sleep(std::time::Duration::from_millis(100));
    !runs(pid)
}

/// The program a running process runs, if the system says (None for a process that is gone or a zombie).
fn exe_of(pid: i32) -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut buf = vec![0u8; 4096];
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        use std::os::unix::ffi::OsStringExt;
        Some(std::path::PathBuf::from(std::ffi::OsString::from_vec(buf)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_computer_has_memory_and_room() {
        assert!(super::total_memory_gib() >= 1);
        assert!(super::free_bytes(&std::env::temp_dir().join("no/such/folder")).unwrap() > 0);
    }

    #[test]
    fn stand_in_sleeper() {
        if std::env::var("DICTATION_TEST_SLEEPER").is_ok() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    #[test]
    fn only_a_process_still_running_the_helper_is_ended() {
        let d = std::env::temp_dir().join(format!("dictation-end-helper-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let pf = d.join("helper.pid");
        // This test program, run again as a sleeper, stands in for the helper (its path is what is checked).
        let exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(&exe).args(["--exact", "local_asr::sys::tests::stand_in_sleeper", "--test-threads=1"]).env("DICTATION_TEST_SLEEPER", "1").stdout(std::process::Stdio::null()).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let real = exe.canonicalize().unwrap();
        std::fs::write(&pf, format!("{}\n{}\n", child.id(), real.display())).unwrap();
        // The same pid named with another program is not ours: left alone.
        std::fs::write(&pf, format!("{}\n/bin/other\n", child.id())).unwrap();
        assert!(super::end_helper(&pf));
        assert!(child.try_wait().unwrap().is_none(), "a process running another program is never ended");
        std::fs::write(&pf, format!("{}\n{}\n", child.id(), real.display())).unwrap();
        let t = std::thread::spawn(move || child.wait().unwrap());
        assert!(super::end_helper(&pf));
        assert!(!t.join().unwrap().success());
        assert!(!pf.exists());
        assert!(super::end_helper(&pf), "no pid file: nothing runs");
    }
}

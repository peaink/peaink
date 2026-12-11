//! The pill menu's "Settings folder…" (dictation-core folders) on Windows: the system's folder picker,
//! shown by a single-use process of this binary (`dictation pick-folder`), so the shell's dialog and
//! COM never stay in the resident. The resident stores the choice as the app's setting and starts
//! itself again on it (the settings folder is read once, at start): the new process waits for this
//! one to exit (`DICTATION_RESTART_AFTER_PID`) before it takes the single-instance mutexes.

/// The variable the restarted resident reads: the old resident's process id.
pub const RESTART_AFTER_PID: &str = "DICTATION_RESTART_AFTER_PID";

/// `dictation pick-folder`: the folder picker; the chosen folder's path on stdout, nothing when
/// cancelled. Exit 0.
#[cfg(windows)]
pub fn run_helper() -> i32 {
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::UI::Shell::{ILFree, SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW};
    let title: Vec<u16> = format!("Choose {}'s settings folder: a git clone of your settings or a folder in your cloud drive\0", dictation_core::brand::DISPLAY_NAME).encode_utf16().collect();
    // SAFETY: COM for this thread only; BROWSEINFOW is fully initialised and outlives the call; the
    // returned item list is freed once, with ILFree (shell32.dll), which Microsoft documents as able
    // to "free any such structure returned by the Shell -- for example, the ITEMIDLIST structure
    // returned by SHBrowseForFolder" (shlobj_core ILFree, Remarks). Not CoTaskMemFree: windows-sys
    // 0.61 binds it to combase.dll, which packaging/windows/pe-imports.ts does not allow, and that
    // import stopped packaging/windows/build.sh after #358.
    unsafe {
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let mut bi: BROWSEINFOW = std::mem::zeroed();
        bi.lpszTitle = title.as_ptr();
        bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return 0;
        }
        let mut buf = [0u16; 32_768];
        let ok = SHGetPathFromIDListW(pidl, buf.as_mut_ptr());
        ILFree(pidl);
        if ok != 0 {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            println!("{}", String::from_utf16_lossy(&buf[..end]));
        }
    }
    0
}

/// The menu pick: the picker in its helper (a thread waits for it), then the setting, then a restart.
#[cfg(windows)]
pub fn choose(cfg: &crate::config::Config) {
    let (start, state, home) = (cfg.settings_dir.clone(), cfg.state_dir.clone(), crate::config::Config::home_or(&cfg.state_dir));
    let _ = std::thread::Builder::new().name("folder-pick".into()).spawn(move || {
        let Ok(exe) = std::env::current_exe() else { return crate::log::line("[settings] folder picker: no path to this binary") };
        let out = match std::process::Command::new(&exe).arg("pick-folder").stdin(std::process::Stdio::null()).output() {
            Ok(o) => o,
            Err(e) => return crate::log::line(&format!("[settings] folder picker failed: {e}")),
        };
        let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if picked.is_empty() || std::path::Path::new(&picked) == start {
            return;
        }
        match dictation_core::folders::set(&state, std::path::Path::new(&picked), &home) {
            Ok(stored) => {
                crate::log::line(&format!("[settings] folder set to {stored} from the menu: starting again on it"));
                restart(&exe);
            }
            Err(e) => crate::log::line(&format!("[settings] *** folder not changed: {e} ***")),
        }
    });
}

/// Starts this binary's resident again (same arguments, same environment, plus the variable that
/// makes it wait for this process), then exits.
#[cfg(windows)]
fn restart(exe: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let args: Vec<String> = std::env::args().skip(1).collect();
    match std::process::Command::new(exe).args(&args).env(RESTART_AFTER_PID, std::process::id().to_string()).creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP).spawn() {
        Ok(_) => std::process::exit(0),
        Err(e) => crate::log::line(&format!("[settings] *** could not start again ({e}): the new folder applies at the next start ***")),
    }
}

/// A restarted resident: waits (at most 15 s) for the one that started it to exit, so its mutexes
/// are free.
#[cfg(windows)]
pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    let Some(pid) = dictation_core::env::var(RESTART_AFTER_PID).ok().and_then(|v| v.parse::<u32>().ok()) else { return };
    // SAFETY: a handle opened for waiting only, closed after the wait.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !h.is_null() {
            WaitForSingleObject(h, 15_000);
            CloseHandle(h);
        }
    }
}

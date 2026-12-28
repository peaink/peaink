//! Paste text where the user is typing: put it on the clipboard (Unicode, excluded from
//! Windows' clipboard history and cloud clipboard), send Ctrl+V (Ctrl+Shift+V in a
//! terminal window), then put the person's clipboard back as it was. The same sequence and
//! timings as the PowerShell receiver it replaced (windows/typing/daemon.ps1 at tag v5.6.0): save,
//! set, verify, settle, chord, settle, restore.
//!
//! The save is every format the clipboard lists, byte for byte ([`Saved`], as the Mac's keeper
//! saves every pasteboard type): an empty clipboard is put back empty, an image or a file list
//! comes back, and so does the HTML and rich text beside a copied passage. Until 6.6.0 only the
//! text was saved and only a clipboard that held text was put back, so an empty clipboard kept
//! the dictation, an image was lost and a browser copy came back as plain text (validate-live's
//! clipboard_restored on a Windows 11 PC, 2026-11-30T19:58Z). Formats whose data is a GDI handle are not
//! copied; Windows synthesizes them again from the ones that are (CF_BITMAP from CF_DIB,
//! CF_METAFILEPICT from CF_ENHMETAFILE, whose bits are copied). Over [`SAVE_CAP_BYTES`] only the
//! text is kept, the old behaviour; and when another program copied between the paste and the
//! restore, its copy is left alone, as on Linux. A copy made between the save and the write is kept too: the sequence
//! number is compared in the same open as the write and the restore, so nothing can land in between ([`save_and_set`]).
//!
//! One delivery thread owns the clipboard (a message-only window as its owner), so the
//! receiver and dictation never interleave.

use crate::text::needs_ctrl_shift_v;
use crate::keys::{key_input, send};
use crate::window::wide;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{DeleteEnhMetaFile, GetEnhMetaFileBits, SetEnhMetaFileBits, HENHMETAFILE};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CF_UNICODETEXT: u32 = 13;
const CF_ENHMETAFILE: u32 = 14;

/// The largest clipboard saved whole (the Mac's MAC_CLIPBOARD_SAVE_CAP_BYTES): an 8K RGBA image fits.
pub const SAVE_CAP_BYTES: usize = 256 << 20;

const COPIED_MEANWHILE: &str = "no (another program copied meanwhile)";

/// What a delivery did: the paste chord, and what became of the person's clipboard
/// (`yes`, `yes (it was empty)`, `text only (...)`, `no (...)`), logged after "clipboard restored=".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pasted {
    pub chord: &'static str,
    pub restored: String,
}

type Job = (String, mpsc::Sender<Result<Pasted, String>>);
static QUEUE: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();

struct Clip;
impl Clip {
    fn open(owner: HWND) -> Option<Clip> {
        for _ in 0..10 {
            if unsafe { OpenClipboard(owner) } != 0 {
                return Some(Clip);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        None
    }
}
impl Drop for Clip {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

pub(crate) fn read_text(owner: HWND) -> Option<String> {
    let _c = Clip::open(owner)?;
    open_text()
}

/// The clipboard's text, the clipboard open.
fn open_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            return None;
        }
        let p = GlobalLock(h) as *const u16;
        if p.is_null() {
            return None;
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        GlobalUnlock(h);
        Some(s)
    }
}

unsafe fn put(format: u32, bytes: &[u8]) -> bool {
    let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
    if h.is_null() {
        return false;
    }
    let p = GlobalLock(h) as *mut u8;
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    GlobalUnlock(h);
    if SetClipboardData(format, h).is_null() {
        GlobalFree(h);
        return false;
    }
    true
}

/// Formats whose data is not an HGLOBAL of bytes: GDI handles (CF_BITMAP, CF_METAFILEPICT,
/// CF_PALETTE, and their display twins), owner display, and the private and GDI-object ranges,
/// whose handles only their owner understands. CF_ENHMETAFILE is a handle too, copied by its bits.
fn not_bytes(f: u32) -> bool {
    matches!(f, 2 | 3 | 9 | 0x80 | 0x82 | 0x83 | 0x8E) || (0x200..=0x3FF).contains(&f)
}

/// The person's clipboard, every format that can be copied, in the order it lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    formats: Vec<(u32, Vec<u8>)>,
    /// Formats listed but not copied (GDI handles, or data that would not come).
    skipped: usize,
    /// Over the cap, only the text was kept.
    over_cap: bool,
}

impl Saved {
    /// Read the clipboard. None when it could not be opened.
    pub fn capture(owner: HWND, cap: usize) -> Option<Saved> {
        Saved::capture_at(owner, cap).map(|(s, _)| s)
    }

    /// [`Saved::capture`], and the sequence number of what was read: taken once everything is read, the clipboard still
    /// open, because reading a format its owner renders on demand moves the number itself.
    fn capture_at(owner: HWND, cap: usize) -> Option<(Saved, u32)> {
        let _c = Clip::open(owner)?;
        let mut formats = Vec::new();
        let (mut skipped, mut total, mut over_cap) = (0, 0usize, false);
        let mut f = 0;
        loop {
            f = unsafe { EnumClipboardFormats(f) };
            if f == 0 {
                break;
            }
            // Past the cap only the text is read, so a huge clipboard is never held whole.
            if not_bytes(f) || (over_cap && f != CF_UNICODETEXT) {
                skipped += 1;
                continue;
            }
            match unsafe { format_bytes(f) } {
                Some(b) => {
                    total += b.len();
                    formats.push((f, b));
                }
                None => skipped += 1,
            }
            if total > cap && !over_cap {
                over_cap = true;
                formats.retain(|(f, b)| *f == CF_UNICODETEXT && b.len() <= cap);
            }
        }
        if over_cap {
            formats.retain(|(f, b)| *f == CF_UNICODETEXT && b.len() <= cap);
        }
        Some((Saved { formats, skipped, over_cap }, sequence()))
    }

    pub fn is_empty(&self) -> bool {
        self.formats.is_empty() && self.skipped == 0
    }

    pub fn byte_count(&self) -> usize {
        self.formats.iter().map(|(_, b)| b.len()).sum()
    }

    /// Put it back, whatever is on the clipboard now.
    pub fn restore(&self, owner: HWND) -> String {
        self.back(owner, None)
    }

    /// Put it back if the clipboard is still at `ours`.
    fn restore_if(&self, owner: HWND, ours: u32) -> String {
        self.back(owner, Some(ours))
    }

    /// Compare the sequence number, empty the clipboard, then every saved format in its order, all in one open. A
    /// description for the log ([`Pasted::restored`]).
    fn back(&self, owner: HWND, ours: Option<u32>) -> String {
        let Some(_c) = Clip::open(owner) else { return "no (the clipboard stayed busy)".into() };
        if ours.is_some_and(|n| n != sequence()) {
            return COPIED_MEANWHILE.into();
        }
        let mut failed = 0;
        unsafe {
            EmptyClipboard();
            for (f, b) in &self.formats {
                if !(if *f == CF_ENHMETAFILE { put_emf(b) } else { put(*f, b) }) {
                    failed += 1;
                }
            }
        }
        let n = self.formats.len();
        match (self.over_cap, failed) {
            (_, k) if k > 0 => format!("partly ({k} of {n} formats would not go back)"),
            (true, _) => format!("text only (the clipboard held more than the {} MB it saves whole)", SAVE_CAP_BYTES >> 20),
            (false, _) if self.is_empty() => "yes (it was empty)".into(),
            (false, _) if n == 0 => format!("no (its {} formats were not data that can be copied)", self.skipped),
            (false, _) => format!("yes ({n} formats, {} bytes)", self.byte_count()),
        }
    }
}

/// One format's bytes, the clipboard open: an HGLOBAL's contents, or an enhanced metafile's bits.
unsafe fn format_bytes(f: u32) -> Option<Vec<u8>> {
    let h = GetClipboardData(f);
    if h.is_null() {
        return None;
    }
    if f == CF_ENHMETAFILE {
        let n = GetEnhMetaFileBits(h as HENHMETAFILE, 0, std::ptr::null_mut());
        if n == 0 {
            return None;
        }
        let mut b = vec![0u8; n as usize];
        return (GetEnhMetaFileBits(h as HENHMETAFILE, n, b.as_mut_ptr()) == n).then_some(b);
    }
    let n = GlobalSize(h);
    let p = GlobalLock(h) as *const u8;
    if p.is_null() {
        return None;
    }
    let b = std::slice::from_raw_parts(p, n).to_vec();
    GlobalUnlock(h);
    Some(b)
}

unsafe fn put_emf(bits: &[u8]) -> bool {
    let h = SetEnhMetaFileBits(bits.len() as u32, bits.as_ptr());
    if h.is_null() {
        return false;
    }
    if SetClipboardData(CF_ENHMETAFILE, h as HANDLE).is_null() {
        DeleteEnhMetaFile(h);
        return false;
    }
    true
}

pub(crate) fn write_text(owner: HWND, text: &str, transient: bool) -> bool {
    let Some(_c) = Clip::open(owner) else { return false };
    put_text(text, transient)
}

/// The clipboard emptied and `text` put on it, the clipboard open.
fn put_text(text: &str, transient: bool) -> bool {
    unsafe {
        EmptyClipboard();
        let utf16: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
        if !put(CF_UNICODETEXT, &utf16) {
            return false;
        }
        if transient {
            // Keep a dictation out of Win+V history and the cloud clipboard.
            let zero = 0u32.to_le_bytes();
            put(RegisterClipboardFormatW(wide("ExcludeClipboardContentFromMonitorProcessing").as_ptr()), &zero);
            put(RegisterClipboardFormatW(wide("CanIncludeInClipboardHistory").as_ptr()), &zero);
            put(RegisterClipboardFormatW(wide("CanUploadToCloudClipboard").as_ptr()), &zero);
        }
        true
    }
}

fn foreground_class() -> String {
    unsafe {
        let h = GetForegroundWindow();
        let mut buf = [0u16; 256];
        let n = GetClassNameW(h, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

/// The clipboard's sequence number: it moves with every change, whoever makes it.
fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// What [`write_if`] did.
enum Wrote {
    /// The text is on.
    Yes,
    /// Another program had copied since `expected`: its copy is untouched.
    NewerCopy,
    /// Nothing was changed: the clipboard stayed busy.
    Busy,
    /// It was emptied, but the text would not go on; the sequence number it was left at.
    Failed(u32),
}

/// Put `text` on the clipboard if it is still at `expected` (None: whatever it holds). Compared and written while the
/// clipboard is open, when no other program can change it, so nothing can land in between.
fn write_if(owner: HWND, text: &str, expected: Option<u32>) -> Wrote {
    let Some(_c) = Clip::open(owner) else { return Wrote::Busy };
    if expected.is_some_and(|e| e != sequence()) {
        return Wrote::NewerCopy;
    }
    if put_text(text, true) {
        Wrote::Yes
    } else {
        Wrote::Failed(sequence())
    }
}

/// The clipboard's sequence number if it holds the text we put there, both read in one open: `Some(Some(n))`; another
/// text is there: `Some(None)`; the clipboard stayed busy: None. Whose it is does not matter: a clipboard manager may
/// put our text back under its own name at once, and that is no copy of the person's.
fn ours_on(owner: HWND, text: &str) -> Option<Option<u32>> {
    let _c = Clip::open(owner)?;
    Some((open_text().as_deref() == Some(text)).then(sequence))
}

/// How often a clipboard that keeps changing is saved again before the dictation goes on all the same, the latest save
/// the one put back (the same number on every system).
const SAVE_TRIES: usize = 5;

/// The person's clipboard saved and the dictation put on and read back: the save, and the clipboard's sequence number
/// with ours on it, so the restore can tell whether anyone copied since. A copy another program makes after the save is
/// the person's clipboard now, so it is saved in its place (until 2026-12-27 it was overwritten, and the older one put
/// back). `saved_hook` runs after each save, before anything is written (the tests' other program; nothing in the app).
fn save_and_set(owner: HWND, text: &str, cap: usize, saved_hook: &mut dyn FnMut()) -> Result<(Option<Saved>, u32), String> {
    let mut saves = 0;
    let (mut saved, mut at) = (None, None);
    let mut save_again = true;
    for _ in 0..2 * SAVE_TRIES {
        if save_again {
            // A clipboard that could not be read (at: None) is written over, as before.
            (saved, at) = Saved::capture_at(owner, cap).map_or((None, None), |(s, n)| (Some(s), Some(n)));
            saves += 1;
            save_again = false;
            saved_hook();
        }
        match write_if(owner, text, at.filter(|_| saves < SAVE_TRIES)) {
            Wrote::Yes => {}
            Wrote::NewerCopy => {
                save_again = true;
                continue;
            }
            Wrote::Busy => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Wrote::Failed(n) => {
                at = Some(n);
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        }
        match ours_on(owner, text) {
            Some(Some(ours)) => return Ok((saved, ours)),
            // Copied over before we looked: that copy is the newer one.
            Some(None) => save_again = saves < SAVE_TRIES,
            // Busy: ours is on, but another program is reading or writing. Written again only if still ours.
            None => at = unsafe { (GetClipboardOwner() == owner).then(sequence) }.or(at),
        }
    }
    // Emptied by us and never filled: the person's clipboard back, unless someone has copied since.
    if let (Some(s), Some(n)) = (&saved, at) {
        s.restore_if(owner, n);
    }
    Err("could not set the clipboard".into())
}

/// After the paste: the person's clipboard back, unless another program copied since ours went on.
fn put_back(owner: HWND, saved: &Option<Saved>, ours: u32) -> String {
    match saved {
        Some(s) => s.restore_if(owner, ours),
        None if sequence() != ours => COPIED_MEANWHILE.into(),
        None => "no (the clipboard could not be read before the paste)".into(),
    }
}

fn paste_with(owner: HWND, text: &str, settle_ms: u64) -> Result<Pasted, String> {
    // Windows' clipboard convention is CRLF; the Mac sends LF, which many edit controls
    // show as no line break at all.
    let crlf = crate::text::to_crlf(text);
    let text = crlf.as_str();
    let (saved, ours) = save_and_set(owner, text, SAVE_CAP_BYTES, &mut || {})?;
    std::thread::sleep(Duration::from_millis(settle_ms));
    let terminal = needs_ctrl_shift_v(&foreground_class());
    let (chord, inputs): (&'static str, Vec<_>) = if terminal {
        ("Ctrl+Shift+V", vec![key_input(VK_CONTROL, false), key_input(VK_SHIFT, false), key_input(0x56, false), key_input(0x56, true), key_input(VK_SHIFT, true), key_input(VK_CONTROL, true)])
    } else {
        ("Ctrl+V", vec![key_input(VK_CONTROL, false), key_input(0x56, false), key_input(0x56, true), key_input(VK_CONTROL, true)])
    };
    if send(&inputs) != inputs.len() as u32 {
        put_back(owner, &saved, ours);
        return Err("SendInput was blocked (an elevated window in front?)".into());
    }
    std::thread::sleep(Duration::from_millis(settle_ms));
    Ok(Pasted { chord, restored: put_back(owner, &saved, ours) })
}

fn message_window() -> HWND {
    unsafe {
        let class = wide("STATIC");
        CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null())
    }
}

/// Start the delivery thread (the resident).
pub fn start(settle_ms: u64) {
    let (tx, rx) = mpsc::channel::<Job>();
    let _ = QUEUE.set(Mutex::new(tx));
    std::thread::spawn(move || {
        let owner = message_window();
        for (text, reply) in rx {
            // A key-term panel opened during the recording (item 644) is gone, and the foreground given
            // back to the window the text is for, before anything is pasted.
            let _ = crate::keyterm_panel::hide_before_delivery();
            let _ = reply.send(paste_with(owner, &text, settle_ms));
        }
    });
}

/// Paste through the resident's delivery thread and wait for the outcome.
pub fn deliver(text: String) -> Result<Pasted, String> {
    let (rtx, rrx) = mpsc::channel();
    QUEUE.get().ok_or("delivery thread not started")?.lock().map_err(|_| "delivery lock poisoned")?.send((text, rtx)).map_err(|_| "delivery thread gone")?;
    rrx.recv().map_err(|_| "delivery thread gone".to_string())?
}

/// Paste from a one-off command (`dictation deliver <file>`), without the resident.
pub fn paste_now(text: &str, settle_ms: u64) -> Result<Pasted, String> {
    paste_with(message_window(), text, settle_ms)
}

// Run on Windows, and on Linux under Wine (inkwire/tool/windows-under-wine.sh, `moon run inkwire-windows:wine`).
// The clipboard half of a delivery only (no SendInput: a paste needs a window in front to land in).
#[cfg(test)]
mod tests {
    use super::*;

    /// The clipboard is one per session and tests run on parallel threads: one at a time.
    static CLIPBOARD: Mutex<()> = Mutex::new(());
    fn lock() -> std::sync::MutexGuard<'static, ()> {
        CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn text_goes_on_the_clipboard_and_comes_back_exactly() {
        let _one = lock();
        let owner = message_window();
        assert!(!owner.is_null(), "a message-only window");
        for text in ["plain", "两行\r\nline two 🙂", "tab\tand \"quotes\""] {
            assert!(write_text(owner, text, true), "write {text:?}");
            assert_eq!(read_text(owner).as_deref(), Some(text));
        }
        assert!(write_text(owner, "the person's own text", false));
        assert_eq!(read_text(owner).as_deref(), Some("the person's own text"));
    }

    /// Every format on the clipboard and its bytes, sorted by format (the synthesized ones
    /// Windows lists after the rest may come in another order once they are set explicitly).
    fn listing(owner: HWND) -> Vec<(u32, Vec<u8>)> {
        let mut v = Saved::capture(owner, usize::MAX).expect("open").formats;
        v.sort();
        v
    }

    fn formats(owner: HWND) -> Vec<u32> {
        let _c = Clip::open(owner).expect("open");
        let (mut v, mut f) = (Vec::new(), 0);
        loop {
            f = unsafe { EnumClipboardFormats(f) };
            if f == 0 {
                break;
            }
            v.push(f);
        }
        v.sort();
        v
    }

    fn set(owner: HWND, items: &[(u32, &[u8])]) {
        let _c = Clip::open(owner).expect("open");
        unsafe {
            EmptyClipboard();
            for (f, b) in items {
                assert!(put(*f, b), "put format {f}");
            }
        }
    }

    /// One delivery's clipboard half: save, the dictation on and verified, (the paste), put back.
    fn round_trip(owner: HWND, cap: usize) -> String {
        let (saved, ours) = save_and_set(owner, "the dictation", cap, &mut || {}).expect("dictation set");
        put_back(owner, &saved, ours)
    }

    fn utf16z(s: &str) -> Vec<u8> {
        s.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect()
    }

    // A Windows 11 PC, 2026-11-30T19:58Z: an empty clipboard kept the dictation (only text was put back).
    #[test]
    fn an_empty_clipboard_is_put_back_empty() {
        let _one = lock();
        let owner = message_window();
        set(owner, &[]);
        let said = round_trip(owner, SAVE_CAP_BYTES);
        assert_eq!(formats(owner), Vec::<u32>::new(), "the dictation was left on an empty clipboard");
        assert_eq!(said, "yes (it was empty)");
    }

    // A browser copy: the text, its HTML and an app's own format all come back, byte for byte.
    #[test]
    fn a_rich_copy_comes_back_whole() {
        let _one = lock();
        let owner = message_window();
        let html = unsafe { RegisterClipboardFormatW(wide("HTML Format").as_ptr()) };
        let own = unsafe { RegisterClipboardFormatW(wide("InkwireTest Private Bytes").as_ptr()) };
        let text = utf16z("copied passage");
        set(owner, &[(CF_UNICODETEXT, &text), (html, b"Version:0.9\r\n<b>copied</b> passage\0"), (own, &[0, 1, 2, 255])]);
        let (before, ids) = (listing(owner), formats(owner));
        let said = round_trip(owner, SAVE_CAP_BYTES);
        assert_eq!(formats(owner), ids, "the same formats");
        assert_eq!(listing(owner), before, "the same bytes in every format");
        assert_eq!(read_text(owner).as_deref(), Some("copied passage"));
        assert!(said.starts_with("yes ("), "{said}");
    }

    // An image (a DIB; Windows lists CF_BITMAP beside it): not lost to the dictation.
    #[test]
    fn an_image_comes_back() {
        let _one = lock();
        let owner = message_window();
        // A 1 x 1 24-bit BITMAPINFOHEADER and one padded pixel row.
        let mut dib = Vec::new();
        for v in [40u32, 1, 1] {
            dib.extend_from_slice(&v.to_le_bytes());
        }
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        for v in [0u32, 4, 2835, 2835, 0, 0] {
            dib.extend_from_slice(&v.to_le_bytes());
        }
        dib.extend_from_slice(&[0x11, 0x22, 0x33, 0]);
        set(owner, &[(8 /* CF_DIB */, &dib)]);
        let ids = formats(owner);
        let said = round_trip(owner, SAVE_CAP_BYTES);
        assert_eq!(formats(owner), ids, "the same formats, CF_BITMAP synthesized again");
        let back = Saved::capture(owner, usize::MAX).unwrap();
        let got = back.formats.iter().find(|(f, _)| *f == 8).map(|(_, b)| &b[..dib.len()]);
        assert_eq!(got, Some(&dib[..]), "the DIB's bytes");
        assert_eq!(read_text(owner), None, "no dictation left beside the image");
        assert!(said.starts_with("yes ("), "{said}");
    }

    // Someone copied between the paste and the restore: their copy stays.
    #[test]
    fn a_copy_made_meanwhile_is_left_alone() {
        let _one = lock();
        let owner = message_window();
        set(owner, &[(CF_UNICODETEXT, &utf16z("before"))]);
        let (saved, ours) = save_and_set(owner, "the dictation", SAVE_CAP_BYTES, &mut || {}).unwrap();
        assert!(write_text(owner, "copied meanwhile", false));
        assert_eq!(put_back(owner, &saved, ours), "no (another program copied meanwhile)");
        assert_eq!(read_text(owner).as_deref(), Some("copied meanwhile"));
    }

    // Someone copied once the clipboard was saved, before the dictation was on it (2026-12-27): the dictation is
    // pasted and their copy comes back, not the older one that was saved.
    #[test]
    fn a_copy_made_while_saving_comes_back() {
        let _one = lock();
        let (owner, other) = (message_window(), message_window());
        set(other, &[(CF_UNICODETEXT, &utf16z("before"))]);
        let mut copies = 0;
        let (saved, ours) = save_and_set(owner, "the dictation", SAVE_CAP_BYTES, &mut || {
            copies += 1;
            if copies == 1 {
                assert!(write_text(other, "copied while saving", false));
            }
        })
        .expect("dictation set");
        assert_eq!(read_text(owner).as_deref(), Some("the dictation"));
        let said = put_back(owner, &saved, ours);
        assert_eq!(read_text(owner).as_deref(), Some("copied while saving"), "the newer copy was lost ({said})");
        assert!(said.starts_with("yes ("), "{said}");
    }

    // A clipboard manager that puts the dictation back under its own name is not the person copying.
    #[test]
    fn our_text_rewritten_by_a_clipboard_manager_is_still_ours() {
        let _one = lock();
        let (owner, manager) = (message_window(), message_window());
        set(manager, &[(CF_UNICODETEXT, &utf16z("the dictation"))]);
        let ours = ours_on(owner, "the dictation").expect("open").expect("our text");
        assert_eq!(ours, sequence());
        set(manager, &[(CF_UNICODETEXT, &utf16z("another copy"))]);
        assert_eq!(ours_on(owner, "the dictation"), Some(None));
    }

    // A program that copies at every save cannot hold a dictation up: after five it goes on, the latest save kept.
    #[test]
    fn a_clipboard_that_never_rests_still_gets_the_dictation() {
        let _one = lock();
        let (owner, other) = (message_window(), message_window());
        set(other, &[(CF_UNICODETEXT, &utf16z("before"))]);
        let mut copies = 0;
        let (saved, ours) = save_and_set(owner, "the dictation", SAVE_CAP_BYTES, &mut || {
            copies += 1;
            assert!(write_text(other, &format!("copy {copies}"), false));
        })
        .expect("dictation set");
        assert_eq!(copies, SAVE_TRIES);
        assert_eq!(read_text(owner).as_deref(), Some("the dictation"));
        put_back(owner, &saved, ours);
        assert_eq!(read_text(owner).as_deref(), Some("copy 4"), "the latest copy that was saved");
    }

    // Over the cap only the text is saved (what every delivery did until this fix).
    #[test]
    fn over_the_cap_only_the_text_comes_back() {
        let _one = lock();
        let owner = message_window();
        let html = unsafe { RegisterClipboardFormatW(wide("HTML Format").as_ptr()) };
        let text = utf16z("short");
        set(owner, &[(CF_UNICODETEXT, &text), (html, &[b'x'; 4096])]);
        let said = round_trip(owner, 1024);
        assert!(said.starts_with("text only"), "{said}");
        assert_eq!(read_text(owner).as_deref(), Some("short"));
        assert!(!formats(owner).contains(&html));
    }
}

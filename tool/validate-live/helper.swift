// validate-live-helper -- the guarded key poster: the Mac half of the tests that post real
// keys (tool/lib/live-keys-gate.sh decides when they may) and of the maintainers' live check.
//
// WHAT IT IS FOR
// A live check dictates once, as a person would: a throwaway TextEdit document,
// Left ⌥⌥ (or the mic button's F13) pressed at the HID point, a sentence played through the
// speakers, ⌥⌥ again, and checks on what arrived. Everything that needs a system API lives
// here, so the scripts around it stay plain text handling.
//
// WHY A SEPARATE PROCESS POSTS THE KEYS
// The bridge's firewall is a HID tap; an event must ENTER the chain at the HID point to
// cross it, exactly as a finger's would (an osascript keystroke is posted downstream of
// every HID tap and would test nothing). macOS does not deliver a process's posted events
// to that process's own taps, so this must not be the bridge. Same reasoning as
// tool/synthetic-keys.swift.
//
// THE GUARD (hard rule, owner 2026-11-29): no key is ever posted while the screen is
// locked or into any window but the throwaway one. `post` re-checks, immediately before
// every key-down: the session is unlocked, the frontmost app is the given pid, and that
// app's focused window has the given title. One failed check stops the sequence (exit 3);
// a modifier already pressed is always released first, so Option is never left held.
//
// SUBCOMMANDS (one JSON line on stdout each; nothing personal is ever printed)
//   preflight                          locked, HID idle seconds, post-event and AX access, frontmost app, display asleep
//   plan option|f13                    the exact event sequence `post` would send (the dry run)
//   post option|f13 --pid P --title T [--dry-run] [--tag]   guarded post; --dry-run runs every guard, posts nothing;
//                                      --tag stamps Inkwire's event tag on every key (validate-live --scratch-bin:
//                                      only a scratch copy started with DICTATION_TEST_TAGGED_TRIGGERS=1 answers it,
//                                      and the live bridge ignores it); untagged keys are a keyboard's to the bridge.
//                                      Prints each event's post time (at_ms, from the first) and, for a double tap,
//                                      the hold and gap it actually took (hold_ms, gap_ms; the bridge allows 250 and 350)
//   clip-hash                          SHA-256 over every pasteboard item, type and byte
//   clip-save --dir D / clip-restore --dir D   every item and type, byte for byte (the harness puts the clipboard back)
//   clip-state                         the clipboard's state, never its content: "empty" (no item, no type), "text" (only
//                                      plain-text types) or "other", with the sorted type names (format names only) and the item count
//   clip-clear                         empty the clipboard (clearContents), then its state: the empty-clipboard run's start
//                                      (every clip-* takes --pasteboard NAME, a private named pasteboard, for the hermetic test)
//   wait-window --pid P --title T [--timeout S]     wait until that app has a window with that title
//   focus --pid P --title T            activate the app and raise that window, then report the guard
//   guard --pid P --title T            the guard `post` runs before every key-down, alone, for a caller that posts
//                                      its own keys (tool/test-hotkeys.sh's chords): exit 0 clear, 3 refused
//   activate --pid P                   bring that app back to the front (the one frontmost before the throwaway)
//   read-text --pid P --title T --out F   the window's text area value into F (mode 0600); prints its length
//   close --pid P --title T            close that window without saving (Revert / Don't Save / Delete)
//   default-input [--set NAME]         the default input device (and the device names); --set selects one
//   leftovers --pid P                  this harness's own throwaway windows still open (by title prefix only)
//   pick --keyterms F[,F...] --spelling F --out DIR [--keyterm-index N]
//                                      choose one keyterm and up to three custom-spelling entries a TTS voice can say;
//                                      writes keyterm.txt and up to three heard-N.txt / replace-N.txt (0600) into DIR, prints counts only
//   cancel-point --owner P [--skip-siblings] | --frame X,Y,W,H
//                                      the pill's cancel control (item 473) as the bridge reports it: the pill of process P
//                                      found through Accessibility, showing the control only while its view carries the
//                                      "Cancel this dictation" action (pill.rs, dictation-core's CANCEL_LABEL), its frame
//                                      (AXPosition, AXSize: global points, top-left origin) and the control's centre in it
//                                      (pill.rs cancel_rect), and whether the pill's window is the topmost one there
//                                      (topmost_window: the window found there; --skip-siblings passes over other
//                                      processes of the same executable, the gate's suites side by side);
//                                      --frame: the centre alone, for the hermetic test
//   click-cancel --owner P --pid T --title T [--wait-gone MS] [--when-log F --from OFFSET --pattern RE --timeout S
//                [--settle-ms MS]] [--dry-run]
//                                      a real left click on that centre at the HID point (never the AX action), only while
//                                      the screen is unlocked, the throwaway is the frontmost app's focused window, the
//                                      control shows and the pill's window is topmost there; the pointer is put back. With
//                                      --when-log it first waits (20 ms polls) for RE in F past byte OFFSET, so a click
//                                      while a request is in flight comes as soon as the log says it went out (and
//                                      --settle-ms after). --unless-log RE2 (with --when-log): right before the click, RE2
//                                      in F past OFFSET means the request is no longer in flight (the recording was found
//                                      silent and never sent, or the service already answered): no click, exit 5, the
//                                      line that matched in `not_in_flight`. Then how
//                                      long until the pill's frame is gone (gone_ms) and the guard again (focus_kept)
//
// Exit codes: 0 ok · 2 usage · 3 a guard refused (nothing posted after it) · 4 not found / timed out · 5 not in flight
// (click-cancel --unless-log) · 1 other.

import AppKit
import ApplicationServices
import CoreAudio
import CoreGraphics
import CryptoKit
import Foundation

// ── output ──────────────────────────────────────────────────────────────────

func jsonLine(_ obj: [String: Any]) {
    let data = (try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys])) ?? Data("{}".utf8)
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write(Data("\n".utf8))
}

func die(_ msg: String, _ code: Int32) -> Never {
    FileHandle.standardError.write(Data("validate-live-helper: \(msg)\n".utf8))
    exit(code)
}

var argv = Array(CommandLine.arguments.dropFirst())
guard let cmd = argv.first else { die("usage: see the header of helper.swift", 2) }
argv.removeFirst()

func opt(_ name: String) -> String? {
    guard let i = argv.firstIndex(of: name), i + 1 < argv.count else { return nil }
    return argv[i + 1]
}
func flag(_ name: String) -> Bool { argv.contains(name) }
func need(_ name: String) -> String {
    if let v = opt(name) { return v }
    die("\(cmd) needs \(name)", 2)
}

// ── state readers ───────────────────────────────────────────────────────────

/// The console session's lock state, from the window server itself.
func screenLocked() -> Bool {
    guard let d = CGSessionCopyCurrentDictionary() as? [String: Any] else { return true }   // no session: treat as locked
    if let locked = d["CGSSessionScreenIsLocked"] as? Bool, locked { return true }
    if let onConsole = d["kCGSSessionOnConsoleKey"] as? Bool, !onConsole { return true }
    return NSWorkspace.shared.frontmostApplication?.bundleIdentifier == "com.apple.loginwindow"
}

/// Seconds since the last HID input (IOHIDSystem's HIDIdleTime, nanoseconds).
func hidIdleSeconds() -> Double {
    let service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOHIDSystem"))
    guard service != 0 else { return -1 }
    defer { IOObjectRelease(service) }
    guard let v = IORegistryEntryCreateCFProperty(service, "HIDIdleTime" as CFString, kCFAllocatorDefault, 0)?
        .takeRetainedValue() else { return -1 }
    if let n = v as? NSNumber { return n.doubleValue / 1e9 }
    if let d = v as? Data, d.count >= 8 { return Double(d.withUnsafeBytes { $0.load(as: UInt64.self) }) / 1e9 }
    return -1
}

func axAttr(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: AnyObject?
    return AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success ? v : nil
}
func axString(_ el: AXUIElement, _ name: String) -> String? { axAttr(el, name) as? String }
func axChildren(_ el: AXUIElement) -> [AXUIElement] { (axAttr(el, kAXChildrenAttribute) as? [AXUIElement]) ?? [] }

func windows(pid: pid_t) -> [AXUIElement] {
    (axAttr(AXUIElementCreateApplication(pid), kAXWindowsAttribute) as? [AXUIElement]) ?? []
}
/// TextEdit shows a file name with or without its extension (Finder's setting).
func titleMatches(_ t: String?, _ title: String) -> Bool {
    guard let t else { return false }
    return t == title || title.hasPrefix(t + ".") || t.hasPrefix(title + ".")
}
func window(pid: pid_t, title: String) -> AXUIElement? {
    windows(pid: pid).first { titleMatches(axString($0, kAXTitleAttribute), title) }
}
func focusedWindowTitle(pid: pid_t) -> String? {
    guard let w = axAttr(AXUIElementCreateApplication(pid), kAXFocusedWindowAttribute) else { return nil }
    return axString(w as! AXUIElement, kAXTitleAttribute)
}

/// The guard every post passes. nil = all clear; otherwise why not.
func guardRefusal(pid: pid_t, title: String) -> String? {
    if screenLocked() { return "the screen is locked" }
    guard let front = NSWorkspace.shared.frontmostApplication else { return "no frontmost app" }
    if front.processIdentifier != pid { return "frontmost app is \(front.bundleIdentifier ?? "?"), not the throwaway's" }
    guard let t = focusedWindowTitle(pid: pid) else { return "cannot read the focused window (Accessibility)" }
    if !titleMatches(t, title) { return "the focused window is not the throwaway document" }
    return nil
}

func pidArg() -> pid_t {
    if let p = pid_t(need("--pid")) { return p }
    die("--pid wants a number", 2)
}

// ── the key sequences ───────────────────────────────────────────────────────

/// One posted event. `keycode` is a virtual keycode; `flags` the event's whole flag word.
struct KeyEvent { let type: CGEventType; let keycode: CGKeyCode; let flags: UInt64; let down: Bool; let pauseAfterMs: Int }

let LEFT_OPTION: CGKeyCode = 58          // kVK_Option
let F13: CGKeyCode = 105                 // kVK_F13: the DJI mic button, as Karabiner sends it
let NX_NONCOALESCED: UInt64 = 0x100      // set on every real key event
let NX_DEVICELALTKEYMASK: UInt64 = 0x20  // which physical Option: the bridge reads this
let MASK_ALTERNATE = CGEventFlags.maskAlternate.rawValue
let MASK_FN = CGEventFlags.maskSecondaryFn.rawValue
/// Inside the bridge's window (ChatGPTDictation.swift: hold <= 0.25 s, gap <= 0.35 s), with
/// margin both ways, close to a person's quick double tap.
let TAP_HOLD_MS = 70, TAP_GAP_MS = 140

func sequence(_ which: String) -> [KeyEvent] {
    switch which {
    case "option":
        // flagsChanged, keycode 58: down carries Alternate + the left-device bit, up carries neither.
        let down = MASK_ALTERNATE | NX_DEVICELALTKEYMASK | NX_NONCOALESCED, up = NX_NONCOALESCED
        return [KeyEvent(type: .flagsChanged, keycode: LEFT_OPTION, flags: down, down: true, pauseAfterMs: TAP_HOLD_MS),
                KeyEvent(type: .flagsChanged, keycode: LEFT_OPTION, flags: up, down: false, pauseAfterMs: TAP_GAP_MS),
                KeyEvent(type: .flagsChanged, keycode: LEFT_OPTION, flags: down, down: true, pauseAfterMs: TAP_HOLD_MS),
                KeyEvent(type: .flagsChanged, keycode: LEFT_OPTION, flags: up, down: false, pauseAfterMs: 0)]
    case "f13":
        // One press, as Karabiner's virtual keyboard sends it (F-keys carry Fn).
        let f = MASK_FN | NX_NONCOALESCED
        return [KeyEvent(type: .keyDown, keycode: F13, flags: f, down: true, pauseAfterMs: 40),
                KeyEvent(type: .keyUp, keycode: F13, flags: f, down: false, pauseAfterMs: 0)]
    case let w where w.hasPrefix("style-"):
        // A polish style's quick key during a recording: hold Left Option, tap the top-row digit
        // (keyDown/keyUp carrying Alternate), release. The bridge consumes the digit (tap.rs
        // style_key) and the double tap resets on it, so this never counts as a ⌥ tap.
        guard let d = Int(w.dropFirst(6)), let code = DIGIT_KEYCODES[d] else { die("style-N wants a digit 0-9", 2) }
        let held = MASK_ALTERNATE | NX_DEVICELALTKEYMASK | NX_NONCOALESCED, up = NX_NONCOALESCED
        return [KeyEvent(type: .flagsChanged, keycode: LEFT_OPTION, flags: held, down: true, pauseAfterMs: 80),
                KeyEvent(type: .keyDown, keycode: code, flags: held, down: true, pauseAfterMs: 60),
                KeyEvent(type: .keyUp, keycode: code, flags: held, down: false, pauseAfterMs: 80),
                KeyEvent(type: .flagsChanged, keycode: LEFT_OPTION, flags: up, down: false, pauseAfterMs: 0)]
    default:
        die("unknown key sequence \(which) (option, f13, style-N)", 2)
    }
}

/// kVK_ANSI_0 ... kVK_ANSI_9 (Events.h), the top row whatever the layout prints on it.
let DIGIT_KEYCODES: [Int: CGKeyCode] = [1: 18, 2: 19, 3: 20, 4: 21, 5: 23, 6: 22, 7: 26, 8: 28, 9: 25, 0: 29]

func describe(_ seq: [KeyEvent]) -> [[String: Any]] {
    seq.map { ["type": $0.type == .flagsChanged ? "flagsChanged" : ($0.type == .keyDown ? "keyDown" : "keyUp"),
               "keycode": Int($0.keycode), "flags": String(format: "0x%llx", $0.flags), "pause_ms": $0.pauseAfterMs,
               "tap": "cghidEventTap", "source": "hidSystemState"] }
}

/// Inkwire's own event tag (SwaySnippetDelivery.swift DICTATION_EVENT_TAG, tap.rs's): set by `post --tag`.
let DICTATION_EVENT_TAG: Int64 = 0x0069_6e6b_7769_7265
var postTag: Int64? = nil

/// When each event of the last `post` went out, in ms from the first (the guard before a key-down is inside the gap).
var postTimes: [Double] = []

func post(_ seq: [KeyEvent], pid: pid_t, title: String, dryRun: Bool) -> (posted: Int, refused: String?) {
    guard let src = CGEventSource(stateID: .hidSystemState) else { return (0, "no event source") }
    var posted = 0
    var held: KeyEvent?   // a down without its up yet
    var t0: UInt64? = nil
    for ev in seq {
        if ev.down, let why = guardRefusal(pid: pid, title: title) {
            if let h = held, !dryRun { releaseHeld(h, src) }
            return (posted, why)
        }
        let now = DispatchTime.now().uptimeNanoseconds
        if t0 == nil { t0 = now }
        postTimes.append(Double(now - t0!) / 1e6)
        if !dryRun {
            guard let e = CGEvent(keyboardEventSource: src, virtualKey: ev.keycode, keyDown: ev.down) else { return (posted, "could not build an event") }
            e.type = ev.type
            e.flags = CGEventFlags(rawValue: ev.flags)
            if let t = postTag { e.setIntegerValueField(.eventSourceUserData, value: t) }
            e.post(tap: .cghidEventTap)
        }
        posted += 1
        held = ev.down ? ev : nil
        if ev.pauseAfterMs > 0 { usleep(useconds_t(ev.pauseAfterMs) * 1000) }
    }
    return (posted, nil)
}

func releaseHeld(_ h: KeyEvent, _ src: CGEventSource) {
    guard let e = CGEvent(keyboardEventSource: src, virtualKey: h.keycode, keyDown: false) else { return }
    e.type = h.type == .flagsChanged ? .flagsChanged : .keyUp
    e.flags = CGEventFlags(rawValue: NX_NONCOALESCED | (h.type == .flagsChanged ? 0 : MASK_FN))
    if let t = postTag { e.setIntegerValueField(.eventSourceUserData, value: t) }
    e.post(tap: .cghidEventTap)
}

// ── the throwaway window ────────────────────────────────────────────────────

func textArea(in el: AXUIElement, depth: Int = 0) -> AXUIElement? {
    if axString(el, kAXRoleAttribute) == (kAXTextAreaRole as String) { return el }
    guard depth < 6 else { return nil }
    for c in axChildren(el) { if let t = textArea(in: c, depth: depth + 1) { return t } }
    return nil
}

func pressButton(in el: AXUIElement, titles: [String], depth: Int = 0) -> String? {
    if axString(el, kAXRoleAttribute) == (kAXButtonRole as String), let t = axString(el, kAXTitleAttribute), titles.contains(t) {
        return AXUIElementPerformAction(el, kAXPressAction as CFString) == .success ? t : nil
    }
    guard depth < 5 else { return nil }
    for c in axChildren(el) { if let t = pressButton(in: c, titles: titles, depth: depth + 1) { return t } }
    return nil
}

// ── pick: a keyterm and a custom spelling a TTS voice can say ───────────────

/// The `key = "value"` and `key = ["a", "b"]` lines of one TOML table array, enough for
/// keyterms*.toml and custom-spelling.toml (flat tables, one key per line).
func tables(_ path: String, header: String) -> [[String: [String]]] {
    guard let text = try? String(contentsOfFile: path, encoding: .utf8) else { return [] }
    var out: [[String: [String]]] = []
    var cur: [String: [String]]?
    for raw in text.split(separator: "\n", omittingEmptySubsequences: false) {
        let line = raw.trimmingCharacters(in: .whitespaces)
        if line.hasPrefix("[") {
            if let c = cur { out.append(c) }
            cur = line == "[[\(header)]]" ? [:] : nil
            continue
        }
        guard cur != nil, let eq = line.firstIndex(of: "="), !line.hasPrefix("#") else { continue }
        let key = line[..<eq].trimmingCharacters(in: .whitespaces)
        let value = line[line.index(after: eq)...]
        var strings: [String] = []
        var inQuote = false, s = "", escaped = false
        for ch in value {
            if inQuote {
                if escaped { s.append(ch); escaped = false } else if ch == "\\" { escaped = true }
                else if ch == "\"" { strings.append(s); s = ""; inQuote = false } else { s.append(ch) }
            } else if ch == "\"" { inQuote = true } else if ch == "#" { break }
        }
        cur![key] = strings
    }
    if let c = cur { out.append(c) }
    return out
}

/// Letters, digits, spaces and hyphens only, so a TTS voice reads it as words.
func sayable(_ s: String, maxLen: Int) -> Bool {
    guard s.count >= 3, s.count <= maxLen, s.rangeOfCharacter(from: .letters) != nil else { return false }
    return s.unicodeScalars.allSatisfy { ($0.isASCII && (CharacterSet.alphanumerics.contains($0) || $0 == " " || $0 == "-")) }
}

func writePrivate(_ path: String, _ text: String) {
    FileManager.default.createFile(atPath: path, contents: Data(text.utf8), attributes: [.posixPermissions: 0o600])
}


// ── audio devices (the loopback leg; no output volume is ever read or changed) ──

func audioDevices() -> [AudioDeviceID] {
    var addr = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDevices, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size) == noErr else { return [] }
    var ids = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
    guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &ids) == noErr else { return [] }
    return ids
}
func deviceName(_ id: AudioDeviceID) -> String? {
    var addr = AudioObjectPropertyAddress(mSelector: kAudioObjectPropertyName, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var name: Unmanaged<CFString>?
    var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
    guard AudioObjectGetPropertyData(id, &addr, 0, nil, &size, &name) == noErr, let n = name else { return nil }
    return n.takeRetainedValue() as String
}
func deviceUID(_ id: AudioDeviceID) -> String? {
    var addr = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyDeviceUID, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var uid: Unmanaged<CFString>?
    var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
    guard AudioObjectGetPropertyData(id, &addr, 0, nil, &size, &uid) == noErr, let u = uid else { return nil }
    return u.takeRetainedValue() as String
}
/// Has input streams: two devices may share a name (a USB mic's input and output halves).
func hasInput(_ id: AudioDeviceID) -> Bool {
    var addr = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyStreams, mScope: kAudioDevicePropertyScopeInput, mElement: kAudioObjectPropertyElementMain)
    var size: UInt32 = 0
    return AudioObjectGetPropertyDataSize(id, &addr, 0, nil, &size) == noErr && size > 0
}

// ── the clipboard's state (format names only, never content) ───────────────────

/// The general pasteboard, or a private named one (--pasteboard NAME: the hermetic test's, never the person's).
func clipBoard() -> NSPasteboard {
    if let n = opt("--pasteboard") { return NSPasteboard(name: NSPasteboard.Name(n)) }
    return NSPasteboard.general
}
/// The plain-text types: a clipboard holding only these is "text"; anything else beside them is "other".
let TEXT_TYPES: Set<String> = ["public.utf8-plain-text", "public.utf16-plain-text", "public.utf16-external-plain-text",
                               "public.plain-text", "public.text", "NSStringPboardType", "com.apple.traditional-mac-plain-text"]
/// empty | text | other, with the type names (sorted, unique) and the item count. Reads types, never data.
func clipStateOf(types: [[String]]) -> [String: Any] {
    let all = Array(Set(types.flatMap { $0 })).sorted()
    let state = all.isEmpty ? "empty" : (all.allSatisfy { TEXT_TYPES.contains($0) } ? "text" : "other")
    return ["state": state, "formats": all, "items": types.count]
}
func clipState(_ pb: NSPasteboard) -> [String: Any] {
    clipStateOf(types: (pb.pasteboardItems ?? []).map { $0.types.map { $0.rawValue } })
}

// ── the pill's cancel control (item 473) ────────────────────────────────────

/// dictation-core's actions::CANCEL_LABEL: the pill's view carries an accessibility action of this name only while its
/// cancel control shows (pill.rs `cancellable`: recording, transcribing or polishing).
let CANCEL_LABEL = "Cancel this dictation"
/// pill.rs: `cancel_rect = rect(w - 8.0 - CANCEL_W, 4.0, CANCEL_W, CANCEL_W + 2.0)` with CANCEL_W 20, in the view's
/// top-left coordinates, so its centre is 18 points in from the right edge and 15 down from the top.
let CANCEL_W = 20.0, CANCEL_RIGHT = 8.0, CANCEL_TOP = 4.0
func cancelCentre(_ f: CGRect) -> CGPoint {
    CGPoint(x: f.maxX - CANCEL_RIGHT - CANCEL_W / 2, y: f.minY + CANCEL_TOP + (CANCEL_W + 2) / 2)
}
func axFrame(_ el: AXUIElement) -> CGRect? {
    guard let p = axAttr(el, kAXPositionAttribute), let s = axAttr(el, kAXSizeAttribute) else { return nil }
    var pt = CGPoint.zero, sz = CGSize.zero
    guard AXValueGetValue(p as! AXValue, .cgPoint, &pt), AXValueGetValue(s as! AXValue, .cgSize, &sz) else { return nil }
    return CGRect(origin: pt, size: sz)
}
/// Whether this element or one of its children carries the cancel action (the pill's view is the window's child).
func carriesCancel(_ el: AXUIElement, depth: Int = 0) -> Bool {
    var names: CFArray?
    if AXUIElementCopyActionNames(el, &names) == .success, let n = names as? [String], n.contains(where: { $0.hasPrefix("Name:\(CANCEL_LABEL)") }) { return true }
    return depth < 2 && axChildren(el).contains { carriesCancel($0, depth: depth + 1) }
}
/// The pill of process `owner`: its frame, and whether its cancel control shows. nil: no window of that process.
func pill(owner: pid_t) -> (frame: CGRect, cancellable: Bool)? {
    let ws = windows(pid: owner).compactMap { w in axFrame(w).map { (w, $0) } }
    // The pill is the bridge's one window; a menu-bar item (tray placement) is not in AXWindows.
    if let c = ws.first(where: { carriesCancel($0.0) }) { return (c.1, true) }
    return ws.max { $0.1.width * $0.1.height < $1.1.width * $1.1.height }.map { ($0.1, false) }
}
/// The window server's own answer: the frontmost on-screen window containing `p` belongs to `owner` and has the pill's
/// frame (CGWindowList lists on-screen windows front to back, in the same global top-left points as Accessibility).
func topmostIsPill(_ p: CGPoint, owner: pid_t, frame: CGRect) -> Bool { topmostAt(p, owner: owner, frame: frame).top }
/// A process's executable path ("" when it cannot be read).
func exePath(_ pid: pid_t) -> String {
    var buf = [CChar](repeating: 0, count: 4096)
    return proc_pidpath(pid, &buf, UInt32(buf.count)) > 0 ? String(cString: buf) : ""
}
/// The same answer with what the window server listed first at `p` (owner pid and name, layer, bounds), so a refusal
/// says which window was in the way: another app's, or the pill's own at another frame. `skipSiblings`: windows of
/// other processes running the owner's own executable are passed over and listed in `skipped` (the gate's suites run
/// the same build side by side, each with its pill at the same place; item 593). A person has one bridge, so only a
/// test asks for this, and click-cancel never does: a real click would land on the sibling.
func topmostAt(_ p: CGPoint, owner: pid_t, frame: CGRect, skipSiblings: Bool = false) -> (top: Bool, at: [String: Any], skipped: [[String: Any]]) {
    let list = (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]) ?? []
    let mine = skipSiblings ? exePath(owner) : ""
    var skipped: [[String: Any]] = []
    for w in list {
        guard let d = w[kCGWindowBounds as String] as? NSDictionary, let b = CGRect(dictionaryRepresentation: d), b.contains(p) else { continue }
        if (w[kCGWindowAlpha as String] as? Double ?? 1) == 0 { continue }
        let pid = (w[kCGWindowOwnerPID as String] as? Int).map { pid_t($0) }
        let at: [String: Any] = ["pid": Int(pid ?? 0), "name": w[kCGWindowOwnerName as String] as? String ?? "",
                                 "layer": w[kCGWindowLayer as String] as? Int ?? 0, "bounds": rectJSON(b)]
        if let q = pid, q != owner, !mine.isEmpty, exePath(q) == mine { skipped.append(at); continue }
        return (pid == owner && b.integral == frame.integral, at, skipped)
    }
    return (false, [:], skipped)
}
func rectJSON(_ r: CGRect) -> [Double] { [r.minX, r.minY, r.width, r.height] }

// ── dispatch ────────────────────────────────────────────────────────────────

switch cmd {
case "preflight":
    let front = NSWorkspace.shared.frontmostApplication
    jsonLine(["locked": screenLocked(), "idle_s": Int(hidIdleSeconds()),
              "post_access": CGPreflightPostEventAccess(), "ax_trusted": AXIsProcessTrusted(),
              "front_bundle": front?.bundleIdentifier ?? "", "front_pid": Int(front?.processIdentifier ?? 0),
              // For a screen saver check's preflight: the main display asleep (CGDisplayIsAsleep).
              "display_asleep": CGDisplayIsAsleep(CGMainDisplayID()) != 0])

case "plan":
    guard let which = argv.first else { die("plan option|f13", 2) }
    jsonLine(["sequence": which, "events": describe(sequence(which)), "tap_hold_ms": TAP_HOLD_MS, "tap_gap_ms": TAP_GAP_MS])

case "post":
    guard let which = argv.first, !which.hasPrefix("-") else { die("post option|f13 --pid P --title T", 2) }
    let pid = pidArg(), title = need("--title"), dry = flag("--dry-run")
    if flag("--tag") { postTag = DICTATION_EVENT_TAG }
    if !dry, !CGPreflightPostEventAccess() { jsonLine(["posted": 0, "refused": "no post-event access"]); exit(3) }
    let r = post(sequence(which), pid: pid, title: title, dryRun: dry)
    var line: [String: Any] = ["sequence": which, "posted": r.posted, "dry_run": dry, "refused": r.refused ?? NSNull(),
                               "at_ms": postTimes.map { ($0 * 10).rounded() / 10 }]
    // A double tap's hold (first down to its up) and gap (first up to the second down), as posted.
    if postTimes.count == 4, which == "option" {
        line["hold_ms"] = Int((postTimes[1] - postTimes[0]).rounded()); line["gap_ms"] = Int((postTimes[2] - postTimes[1]).rounded())
    }
    jsonLine(line)
    exit(r.refused == nil ? 0 : 3)

case "clip-hash":
    var h = SHA256()
    let items = clipBoard().pasteboardItems ?? []
    for item in items {
        for t in item.types {
            h.update(data: Data(t.rawValue.utf8))
            h.update(data: item.data(forType: t) ?? Data())
        }
    }
    jsonLine(["sha256": h.finalize().map { String(format: "%02x", $0) }.joined(), "items": items.count,
              "change_count": clipBoard().changeCount])

case "clip-state":
    jsonLine(clipState(clipBoard()))

case "clip-clear":
    // The empty-clipboard run (2026-12-01): the person's clipboard is saved first (clip-save), then
    // emptied here, and put back from the saved copy after the run.
    let pb = clipBoard()
    pb.clearContents()
    var st = clipState(pb)
    st["cleared"] = (st["state"] as? String) == "empty"
    jsonLine(st)
    exit((st["state"] as? String) == "empty" ? 0 : 1)

case "clip-save":
    // Every item and type, byte for byte, into DIR (0700 files 0600): the Mac bridge replaces the
    // clipboard with the transcript by design, so the harness puts the person's back itself.
    let dir = need("--dir")
    try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
    var index: [[String]] = []
    for (i, item) in (clipBoard().pasteboardItems ?? []).enumerated() {
        var types: [String] = []
        for (j, t) in item.types.enumerated() {
            guard let d = item.data(forType: t) else { continue }
            FileManager.default.createFile(atPath: "\(dir)/\(i)-\(j).bin", contents: d, attributes: [.posixPermissions: 0o600])
            types.append(t.rawValue)
        }
        index.append(types)
    }
    let idx = try! JSONSerialization.data(withJSONObject: index)
    FileManager.default.createFile(atPath: "\(dir)/index.json", contents: idx, attributes: [.posixPermissions: 0o600])
    jsonLine(["saved": true, "items": index.count])

case "clip-restore":
    let dir = need("--dir")
    guard let idx = FileManager.default.contents(atPath: "\(dir)/index.json"),
          let index = try? JSONSerialization.jsonObject(with: idx) as? [[String]] else { jsonLine(["restored": false]); exit(4) }
    let pb = clipBoard()
    pb.clearContents()
    var items: [NSPasteboardItem] = []
    for (i, types) in index.enumerated() {
        let item = NSPasteboardItem()
        for (j, t) in types.enumerated() {
            if let d = FileManager.default.contents(atPath: "\(dir)/\(i)-\(j).bin") { item.setData(d, forType: NSPasteboard.PasteboardType(t)) }
        }
        items.append(item)
    }
    let ok = items.isEmpty || pb.writeObjects(items)
    jsonLine(["restored": ok, "items": items.count])
    exit(ok ? 0 : 1)

case "default-input":
    // The loopback audio leg: the bridge records from the default input, so the harness points it
    // at an already-installed loopback (BlackHole) for one recording and back after.
    var addr = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDefaultInputDevice, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    if let want = opt("--set") {   // a UID (exact), else the name of a device with input streams
        let inputs = audioDevices().filter(hasInput)
        guard var dev = inputs.first(where: { deviceUID($0) == want }) ?? inputs.first(where: { deviceName($0) == want })
        else { jsonLine(["set": false, "why": "no input device with that UID or name"]); exit(4) }
        let st = AudioObjectSetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, UInt32(MemoryLayout<AudioDeviceID>.size), &dev)
        jsonLine(["set": st == noErr, "name": deviceName(dev) ?? "", "uid": deviceUID(dev) ?? ""]); exit(st == noErr ? 0 : 1)
    }
    var dev = AudioDeviceID(0), size = UInt32(MemoryLayout<AudioDeviceID>.size)
    let st = AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &dev)
    jsonLine(["name": st == noErr ? (deviceName(dev) ?? "") : "", "uid": st == noErr ? (deviceUID(dev) ?? "") : "",
              "inputs": audioDevices().filter(hasInput).compactMap(deviceName)])

case "leftovers":
    // This harness's own throwaway windows still open (a killed run), by their title prefix; no other title is printed.
    let pid = pidArg()
    let mine = windows(pid: pid).compactMap { axString($0, kAXTitleAttribute) }.filter { $0.hasPrefix("inkwire-validate-live-") }
    jsonLine(["titles": mine])

case "wait-window":
    let pid = pidArg(), title = need("--title"), timeout = Double(opt("--timeout") ?? "10") ?? 10
    let until = Date().addingTimeInterval(timeout)
    while Date() < until {
        if window(pid: pid, title: title) != nil { jsonLine(["found": true]); exit(0) }
        usleep(200_000)
    }
    jsonLine(["found": false]); exit(4)

case "focus":
    let pid = pidArg(), title = need("--title")
    guard let w = window(pid: pid, title: title) else { jsonLine(["focused": false, "why": "window not found"]); exit(4) }
    AXUIElementPerformAction(w, kAXRaiseAction as CFString)
    AXUIElementSetAttributeValue(w, kAXMainAttribute as CFString, kCFBooleanTrue)
    NSRunningApplication(processIdentifier: pid)?.activate()
    var why = guardRefusal(pid: pid, title: title)
    for _ in 0..<20 where why != nil { usleep(100_000); why = guardRefusal(pid: pid, title: title) }
    jsonLine(["focused": why == nil, "why": why ?? NSNull()])
    exit(why == nil ? 0 : 3)

case "guard":
    let pid = pidArg(), title = need("--title")
    let why = guardRefusal(pid: pid, title: title)
    jsonLine(["refused": why ?? NSNull()])
    exit(why == nil ? 0 : 3)

case "activate":
    let pid = pidArg()
    let ok = NSRunningApplication(processIdentifier: pid)?.activate() ?? false
    jsonLine(["activated": ok])
    exit(ok ? 0 : 4)

case "read-text":
    let pid = pidArg(), title = need("--title"), out = need("--out")
    guard let w = window(pid: pid, title: title), let ta = textArea(in: w) else { jsonLine(["read": false]); exit(4) }
    let v = axString(ta, kAXValueAttribute) ?? ""
    writePrivate(out, v)
    jsonLine(["read": true, "chars": v.count])

case "close":
    let pid = pidArg(), title = need("--title")
    guard let w = window(pid: pid, title: title) else { jsonLine(["closed": true, "how": "already gone"]); exit(0) }
    // Empty the text first, so whatever TextEdit autosaves into the throwaway file is nothing.
    if let ta = textArea(in: w) { AXUIElementSetAttributeValue(ta, kAXValueAttribute as CFString, "" as CFString) }
    guard let close = axAttr(w, kAXCloseButtonAttribute) else { jsonLine(["closed": false, "why": "no close button"]); exit(1) }
    AXUIElementPerformAction(close as! AXUIElement, kAXPressAction as CFString)
    var how = "close button"
    for _ in 0..<30 {
        usleep(100_000)
        guard let still = window(pid: pid, title: title) else { jsonLine(["closed": true, "how": how]); exit(0) }
        if let b = pressButton(in: still, titles: ["Revert Changes", "Don’t Save", "Don't Save", "Delete"]) { how = "close button, then \(b)" }
    }
    jsonLine(["closed": false, "why": "window still open"]); exit(1)

case "pick":
    let out = need("--out"), spelling = need("--spelling")
    let index = Int(opt("--keyterm-index") ?? "0") ?? 0
    var keyterms: [String] = []
    for f in need("--keyterms").split(separator: ",") {
        for t in tables(String(f), header: "keyterm") {
            let kind = t["kind"]?.first ?? "term"
            if kind == "term", let term = t["term"]?.first, sayable(term, maxLen: 24) { keyterms.append(term) }
        }
    }
    var entries: [(heard: String, replace: String)] = []
    for t in tables(spelling, header: "term") {
        guard let replace = t["replace"]?.first, sayable(replace, maxLen: 30) else { continue }
        for heard in t["heard"] ?? [] where sayable(heard, maxLen: 30) && heard.contains(" ")
            && heard.lowercased() != replace.lowercased() && !replace.lowercased().contains(heard.lowercased()) {
            entries.append((heard, replace))
        }
    }
    guard !keyterms.isEmpty, !entries.isEmpty else {
        jsonLine(["keyterms_eligible": keyterms.count, "spellings_eligible": entries.count]); exit(4)
    }
    // Up to three entries with different written forms, spread over the file. Plain lowercase
    // words first: ChatGPT may well hear a mishearing-prone phrase correctly (one of two words
    // came back otherwise on 2026-11-29), so one of three applying is the check.
    var seen = Set<String>()
    let plain = entries.filter { $0.heard == $0.heard.lowercased() && $0.heard.allSatisfy { $0.isLetter || $0 == " " } }
    let pool = (plain.count >= 3 ? plain : entries).filter { seen.insert($0.replace.lowercased()).inserted }
    let chosen = pool.count <= 3 ? pool : [pool[0], pool[pool.count / 3], pool[2 * pool.count / 3]]
    let k = keyterms[index % keyterms.count]
    writePrivate(out + "/keyterm.txt", k)
    for (i, e) in chosen.enumerated() {
        writePrivate(out + "/heard-\(i + 1).txt", e.heard)
        writePrivate(out + "/replace-\(i + 1).txt", e.replace)
    }
    jsonLine(["keyterms_eligible": keyterms.count, "spellings_eligible": entries.count, "keyterm_index": index % keyterms.count,
              "spellings_chosen": chosen.count])

case "cancel-point":
    if let f = opt("--frame") {
        let v = f.split(separator: ",").compactMap { Double($0) }
        guard v.count == 4 else { die("--frame wants X,Y,W,H", 2) }
        let c = cancelCentre(CGRect(x: v[0], y: v[1], width: v[2], height: v[3]))
        jsonLine(["point": [c.x, c.y]]); exit(0)
    }
    guard let o = pid_t(need("--owner")) else { die("--owner wants a pid", 2) }
    guard let p = pill(owner: o) else { jsonLine(["found": false]); exit(4) }
    let c = cancelCentre(p.frame)
    let t = topmostAt(c, owner: o, frame: p.frame, skipSiblings: flag("--skip-siblings"))
    jsonLine(["found": true, "frame": rectJSON(p.frame), "cancellable": p.cancellable, "point": [c.x, c.y],
              "topmost": p.cancellable && t.top, "topmost_window": t.at, "skipped_siblings": t.skipped])
    exit(p.cancellable ? 0 : 4)

case "click-cancel":
    guard let o = pid_t(need("--owner")) else { die("--owner wants a pid", 2) }
    let pid = pidArg(), title = need("--title"), dry = flag("--dry-run")
    let waitGone = Int(opt("--wait-gone") ?? "2000") ?? 2000
    var out: [String: Any] = ["clicked": false, "how": "real-click", "dry_run": dry]
    func finish(_ refused: String?, _ code: Int32) -> Never { out["refused"] = refused ?? NSNull(); jsonLine(out); exit(code) }
    // --when-log: the click as soon as the log line comes (a request in flight is answered in a second or two).
    if let logPath = opt("--when-log") {
        let from = UInt64(opt("--from") ?? "0") ?? 0, pattern = need("--pattern"), timeout = Double(opt("--timeout") ?? "10") ?? 10
        guard let re = try? NSRegularExpression(pattern: pattern) else { die("--pattern is not a regular expression", 2) }
        let until = Date().addingTimeInterval(timeout)
        var seen = false
        while !seen && Date() < until {
            if let h = FileHandle(forReadingAtPath: logPath) {
                let end = h.seekToEndOfFile()
                if end > from { h.seek(toFileOffset: from); let s = String(decoding: h.readDataToEndOfFile(), as: UTF8.self)
                    seen = re.firstMatch(in: s, range: NSRange(s.startIndex..., in: s)) != nil }
                h.closeFile()
            }
            if !seen { usleep(20_000) }
        }
        out["log_seen"] = seen
        if !seen { finish("the log line did not come within \(Int(timeout)) s", 4) }
        // --settle-ms: a moment for the request the line announces to be on its way.
        if let ms = Int(opt("--settle-ms") ?? "0"), ms > 0 { usleep(useconds_t(ms) * 1000) }
        // --unless-log: the request is no longer in flight (found silent and never sent, or already answered).
        if let unless = opt("--unless-log") {
            guard let re2 = try? NSRegularExpression(pattern: unless) else { die("--unless-log is not a regular expression", 2) }
            if let h = FileHandle(forReadingAtPath: logPath) {
                let end = h.seekToEndOfFile()
                if end > from {
                    h.seek(toFileOffset: from); let s = String(decoding: h.readDataToEndOfFile(), as: UTF8.self)
                    if let m = re2.firstMatch(in: s, range: NSRange(s.startIndex..., in: s)), let r = Range(m.range, in: s) {
                        let line = s[s.lineRange(for: r)].trimmingCharacters(in: .whitespacesAndNewlines)
                        // The log line's text after its timestamp, at most 200 characters (ids and levels, never a transcript).
                        out["not_in_flight"] = String(line.dropFirst(min(line.count, 21)).prefix(200))
                        h.closeFile()
                        finish("not in flight: the bridge had already logged the request's end before the click", 5)
                    }
                }
                h.closeFile()
            }
        }
    }
    if let why = guardRefusal(pid: pid, title: title) { finish(why, 3) }
    if !dry, !CGPreflightPostEventAccess() { finish("no post-event access", 3) }
    // The log's length now and at the click: a line before it was written before the pill was read (or clicked), so the
    // caller tells a request that ended first (no × left to click, or a click after the end) from a pill without one.
    func logBytes(_ key: String) {
        if let logPath = opt("--when-log"), let a = try? FileManager.default.attributesOfItem(atPath: logPath), let n = a[.size] as? NSNumber {
            out[key] = n.intValue
        }
    }
    guard let p = pill(owner: o) else { finish("the bridge has no pill window", 4) }
    logBytes("log_bytes_at_check")
    let c = cancelCentre(p.frame)
    out["frame"] = rectJSON(p.frame); out["point"] = [c.x, c.y]; out["cancellable"] = p.cancellable
    if !p.cancellable { finish("the pill shows no cancel control (its view has no \(CANCEL_LABEL) action)", 4) }
    let t = topmostAt(c, owner: o, frame: p.frame), top = t.top
    out["topmost"] = top; out["topmost_window"] = t.at
    if !top { finish("the pill's window is not the topmost one at its cancel control: a click there could land elsewhere", 3) }
    out["front_pid_before"] = Int(NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0)
    // Lines before this were written before the click (a transcription still in flight or a polish: whether the id's
    // "transcribed in" line is among them).
    logBytes("log_bytes_at_click")
    if dry { finish(nil, 0) }
    guard let src = CGEventSource(stateID: .hidSystemState) else { finish("no event source", 1) }
    let back = CGEvent(source: nil)?.location ?? c
    let t0 = Date()
    for type in [CGEventType.mouseMoved, .leftMouseDown, .leftMouseUp] {
        CGEvent(mouseEventSource: src, mouseType: type, mouseCursorPosition: c, mouseButton: .left)?.post(tap: .cghidEventTap)
        usleep(type == .leftMouseDown ? 60_000 : 40_000)
    }
    out["clicked"] = true
    CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: back, mouseButton: .left)?.post(tap: .cghidEventTap)
    // Gone: the pill no longer has the frame it had (it rests at the idle strip's size, or hides), or no cancel control.
    var gone: Int? = nil
    while gone == nil && Date().timeIntervalSince(t0) * 1000 < Double(waitGone) {
        let now = pill(owner: o)
        if now == nil || now!.frame.integral != p.frame.integral || !now!.cancellable { gone = Int(Date().timeIntervalSince(t0) * 1000); out["frame_after"] = now.map { rectJSON($0.frame) } ?? NSNull() }
        else { usleep(20_000) }
    }
    out["gone_ms"] = gone ?? NSNull()
    let after = guardRefusal(pid: pid, title: title)
    out["front_pid_after"] = Int(NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0)
    out["focus_kept"] = after == nil
    if let a = after { out["focus_after"] = a }
    finish(nil, 0)

default:
    die("unknown subcommand \(cmd) (see the header)", 2)
}

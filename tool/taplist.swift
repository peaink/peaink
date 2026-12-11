// taplist — enumerate every active CGEventTap on this login session.
//
// WHY
// "Typeless does not respond to a synthetic F13" has several possible causes and
// they need different fixes: its tap could be dead, it could be filtering
// synthetic events, or the binding could never have registered. Guessing between
// them is how an afternoon disappears.
//
// CGGetEventTapList is the public API nobody reaches for. It reports every tap
// on the session with its owning pid, its tap point, whether it is currently
// ENABLED, and the event mask it asked for -- so "is Typeless even listening for
// keyDown right now?" becomes a fact rather than an inference. It also shows
// where Synergy sits relative to us, which decides whether a key posted on this
// Mac can reach a local listener while the pointer is remote.
//
// Fields:
//   pid       owning process
//   point     tap location (HID = 0, session = 1, annotated session = 2)
//   enabled   macOS disables a tap that overruns its timeout; a dead hotkey
//             listener usually looks exactly like this
//   keyDown   whether the mask includes keyDown/keyUp/flagsChanged

import Foundation
import CoreGraphics
import AppKit

func procName(_ pid: pid_t) -> String {
    if let app = NSRunningApplication(processIdentifier: pid) {
        return app.localizedName ?? app.bundleIdentifier ?? "pid \(pid)"
    }
    var buf = [CChar](repeating: 0, count: 4096)
    if proc_pidpath(pid, &buf, UInt32(buf.count)) > 0 {
        return URL(fileURLWithPath: String(cString: buf)).lastPathComponent
    }
    return "pid \(pid)"
}

var count: UInt32 = 0
guard CGGetEventTapList(0, nil, &count) == .success, count > 0 else {
    print("no event taps reported")
    exit(0)
}
var taps = [CGEventTapInformation](repeating: CGEventTapInformation(), count: Int(count))
guard CGGetEventTapList(count, &taps, &count) == .success else {
    print("CGGetEventTapList failed")
    exit(1)
}

let kd = CGEventMask(1 << CGEventType.keyDown.rawValue)
let ku = CGEventMask(1 << CGEventType.keyUp.rawValue)
let fc = CGEventMask(1 << CGEventType.flagsChanged.rawValue)

func pad(_ s: String, _ w: Int) -> String {
    s.count >= w ? s : s + String(repeating: " ", count: w - s.count)
}

print(pad("OWNER", 26) + pad("PID", 8) + pad("POINT", 7) + pad("ENABLED", 9) + pad("KEYBOARD", 10) + "OPTIONS")
for t in taps.prefix(Int(count)) {
    let pid = pid_t(t.tappingProcess)
    let keyboard = (t.eventsOfInterest & (kd | ku | fc)) != 0
    // listenOnly taps cannot swallow an event; default taps can.
    let options = t.options == .listenOnly ? "listenOnly" : "default(can-filter)"
    print(pad(procName(pid), 26)
        + pad("\(pid)", 8)
        + pad("\(t.tapPoint.rawValue)", 7)
        + pad(t.enabled ? "yes" : "NO", 9)
        + pad(keyboard ? "yes" : "-", 10)
        + options)
}

// synthetic-keys -- type a keycode sequence at the HID tap point, for testing the
// BTT snippet mirror end to end.
//
// WHY A DEDICATED TOOL
// The mirror's recognizer is a HID tap ahead of synergy-core. To exercise it the
// way a real keyboard does, keystrokes must ENTER the chain at the HID point --
// then they pass the recognizer, and synergy-core forwards them to sway exactly
// like the operator's own typing. `osascript ... keystroke` posts at the session
// point, downstream of every HID tap, and would test nothing (the same trap
// the since-removed synthetic-paste.swift documented for the firewall).
//
// It must be a SEPARATE process from the bridge under test: macOS does not
// deliver a process's posted events to that process's own taps.
//
// SAFETY: whatever holds keyboard focus receives these keys -- on the Mac if the
// Synergy pointer is local. Callers (test-end-to-end-snippet.sh) refuse to run
// unless both pointer signals say the pointer is on sway, over a scratch sink.
//
//   synthetic-keys 17,12,0            # t q a, 120 ms apart
//   synthetic-keys 17,12,0 --gap-ms 80
//   synthetic-keys 38 --mods cmd,opt,ctrl,shift   # one chord (the hotkey tests)

import Foundation
import CoreGraphics

var args = Array(CommandLine.arguments.dropFirst())
var gapMs = 120
var codes: [CGKeyCode] = []
var mods: CGEventFlags = []
var i = 0
while i < args.count {
    switch args[i] {
    case "--gap-ms":
        i += 1
        guard i < args.count, let g = Int(args[i]), g >= 0, g <= 5000 else {
            FileHandle.standardError.write("--gap-ms wants 0...5000\n".data(using: .utf8)!); exit(2)
        }
        gapMs = g
    case "--mods":
        i += 1
        guard i < args.count else { FileHandle.standardError.write("--mods wants e.g. cmd,opt\n".data(using: .utf8)!); exit(2) }
        for m in args[i].split(separator: ",") {
            switch m {
            case "cmd": mods.insert(.maskCommand)
            case "opt": mods.insert(.maskAlternate)
            case "ctrl": mods.insert(.maskControl)
            case "shift": mods.insert(.maskShift)
            case "fn": mods.insert(.maskSecondaryFn)   // a real keyboard sets it on F-keys and Fn chords
            default: FileHandle.standardError.write("--mods: unknown modifier \(m) (cmd, opt, ctrl, shift, fn)\n".data(using: .utf8)!); exit(2)
            }
        }
    case "--help", "-h":
        print("usage: synthetic-keys <keycode,keycode,...> [--gap-ms N] [--mods cmd,opt,ctrl,shift,fn]"); exit(0)
    default:
        let parsed = args[i].split(separator: ",").compactMap { UInt16($0) }
        guard !parsed.isEmpty, parsed.count == args[i].split(separator: ",").count, parsed.count <= 32 else {
            FileHandle.standardError.write("bad keycode list: \(args[i]) (want e.g. 17,12,0; at most 32)\n".data(using: .utf8)!); exit(2)
        }
        codes = parsed
    }
    i += 1
}
guard !codes.isEmpty else {
    FileHandle.standardError.write("usage: synthetic-keys <keycode,keycode,...> [--gap-ms N] [--mods cmd,opt,ctrl,shift,fn]\n".data(using: .utf8)!); exit(2)
}
guard let src = CGEventSource(stateID: .hidSystemState) else {
    FileHandle.standardError.write("synthetic-keys: no event source\n".data(using: .utf8)!); exit(1)
}
for (n, code) in codes.enumerated() {
    guard let down = CGEvent(keyboardEventSource: src, virtualKey: code, keyDown: true),
          let up = CGEvent(keyboardEventSource: src, virtualKey: code, keyDown: false) else {
        FileHandle.standardError.write("synthetic-keys: could not build key \(code)\n".data(using: .utf8)!); exit(1)
    }
    down.flags = mods
    up.flags = mods
    down.post(tap: .cghidEventTap)
    usleep(15_000)
    up.post(tap: .cghidEventTap)
    if n < codes.count - 1 { usleep(useconds_t(gapMs) * 1000) }
}
print("synthetic-keys: posted \(codes.count) key(s) at the HID point, \(gapMs) ms apart")

// secure-input-hold -- hold macOS Secure Event Input for N seconds (default 30), then release it and exit.
//
// WHY: a test of the bridge's Secure Input watch (tool/test-hotkeys-secure-input.sh) needs the condition that
// silenced Option+S on 2026-12-03 (Google Chrome held it after a password fill) without a browser. Any process may
// call EnableSecureEventInput; while it is on, macOS types an Option-only chord's character instead of firing its
// registered hotkey, and every keyboard event tap goes blind. Prints "held <pid>" once it is on. SIGTERM releases it.
//
//   secure-input-hold [seconds]
import Carbon
import Foundation

let seconds = Double(CommandLine.arguments.dropFirst().first ?? "30") ?? 30
_ = EnableSecureEventInput()
signal(SIGTERM) { _ in _ = DisableSecureEventInput(); exit(0) }
print("held \(getpid())")
fflush(stdout)
Thread.sleep(forTimeInterval: seconds)
_ = DisableSecureEventInput()

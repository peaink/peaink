# Global hotkeys: hotkeys.toml's schema, step chains and choices

The schema reference of `hotkeys.toml` (chords, multi-press, `[[hotkey.step]]` chains, app scope, Fn, `[[hotkey.choice]]`). Moved verbatim on 2026-11-30 from the header comments of the retired Swift bridge (tag `inkwire-mac/v6.1.0`, `inkwire/Sources/inkwire/`), which the Rust shell ports rule for rule. This file is now where these rules are written down: change it with the Rust code it describes. Names in the text are the Swift's; the Rust module beside each part implements it.

## From `Hotkeys.swift` (implemented in `crates/mac/src/hotkeys.rs`, `crates/mac/src/mac/hotkeys.rs`)

```text
Hotkeys -- global hotkeys from hotkeys.toml, each one a system hotkey the bridge
registers with macOS (Carbon RegisterEventHotKey).

Replaces BetterTouchTool's keyboard shortcuts, starting with the Kokoro TTS trio
(operator decision 2026-10-31, after BTT twice stopped acting on Option+S while
its tap was still enabled).

WHY SYSTEM HOTKEYS, NOT THE BRIDGE'S KEYBOARD TAP
  - The WindowServer matches a registered hotkey and consumes the key itself, so
    there is no tap order to keep and no callback that can stall the keyboard.
  - An event tap goes blind under Secure Event Input (a password field), a
    registered hotkey does not -- EXCEPT a keyboard press of an Option-only or
    Option+Shift chord, which macOS types as its character instead (measured
    2026-12-03, item 173: Option+S typed ß under Chrome's hold; a synthetic press
    still fires, so only a real keyboard shows it). Every entry therefore also
    answers the Darwin notification com.vanjobber.dictation.hotkey.<id> (a
    Karabiner-Elements rule, which reads the keyboard below Secure Input, posts
    it), and the resident logs each Secure Input hold with the chords it silences.
  - It is the API every launcher uses (Raycast, Alfred, Hammerspoon's hs.hotkey).
  Measured 2026-10-31 on macOS 26.7.1: a registered hotkey fires from a
  synthetic press posted at the HID point by another process, Option-only
  chords included (registration status 0, fired) -- so the tests need nobody.

THE RUN LOOP MUST BE AN APP'S. Hotkey events are dispatched when an event loop
pulls them from the WindowServer; a bare CFRunLoopRun() never does. Measured
the same day: under CFRunLoopRun (with or without NSApplication.shared, with the
handler on either Carbon target) the hotkey never fired; under
NSApplication.run() it fired every time. So the daemon parks in
parkMainRunLoop() below, and so does --probe-main-queue.

FILE (schema 1):
  schema = 1
  [[hotkey]]
  id = "speak-selection"                  # unique, [a-z0-9-]; names it in logs
  name = "Speak the selection"            # optional, for people
  keys = "opt+s"                          # modifiers + one key, see parseChord
  copy_selection = true                   # Cmd+C to the front app first (optional)
  run = ["~/path/script.sh", "en"]        # argv; a leading ~/ expands in every argument; run[0] absolute, executable
  env = { NAME = "value" }                # optional extra environment
  enabled = true                          # optional; false = not registered
  repeat_run = [["~/x.sh", "b"], ["~/x.sh", "c"]]   # optional: 2nd, 3rd... tap
  repeat_window_ms = 400                  # optional: max gap between taps (100-2000)
  apps = ["com.google.Chrome"]            # optional: only while one of these is in front
  [[hotkey.step]]                         # instead of run: an ordered chain of
  key = "opt+cmd+1"                       #   key / delay / run / paste / menu
                                          #   (HotkeySteps.swift header)
An entry has `run` (with copy_selection, repeat_run) OR [[hotkey.step]], never both.

CHORDS: modifiers ctrl, opt, shift, cmd, fn + one key. `fn+` on a letter, digit
or symbol is registered with Carbon's Fn bit (fires only with Fn held,
measured 2026-11-12); on an F-key or a navigation key it is the key itself
(their events always carry the Fn flag), so `fn+home` is Home and is allowed
only with `apps`. Every process that registered a chord gets the press (two
probes on one chord both fired, 3 of 3): a registration never takes a chord
away from another app.

APP SCOPE: an entry with `apps` is registered only while one of those apps is
in front (re-registered on every app activation) and checked again at the
press. Two enabled entries may share a chord only with disjoint app scopes.
The command gets HOME, USER, LANG, PATH and TMPDIR (the per-user temporary
directory GUI apps get, so lock files under $TMPDIR match the ones a script
started from BTT or a terminal uses), then `env`. Its stderr is appended to
~/Library/Logs/dictation-hotkeys.log; stdout is discarded.

MULTI-PRESS (2026-11-01, operator: "Option+S+S vs Option+S+S+S", VS Code style).
The first tap runs `run` at once (no waiting to see whether more taps follow).
Each further tap of the same chord within repeat_window_ms of the previous one
stops the previous tap's command (SIGTERM to its whole process group: it was
started in its own session) and runs the next `repeat_run` entry, without a
second copy (the first tap already copied the selection). Taps past the last
entry are ignored. Option stays held between taps: a bare S would be typed.

Without repeat_run, a press within 250 ms of the previous one is ignored: one
press, one command. A changed file re-registers everything; an
invalid file keeps the last good set (logged), like snippets.toml.
At the start there is no good set to keep: a file whose only problems
are missing programs is then registered whole, those entries fail when
pressed, and a banner names them (2026-12-04).
```

## From `HotkeySteps.swift` (implemented in `crates/mac/src/hotkeys.rs (steps)`, `crates/mac/src/mac/hotkeys.rs (runner)`)

```text
HotkeySteps.swift -- a hotkey's ordered steps ([[hotkey.step]]) and the chain
runner that executes them, so BetterTouchTool's chained keyboard shortcuts
(send a key, wait, run a script, paste text, click a menu item) can move to
hotkeys.toml with the same behaviour (operator decision 2026-11-12; handoff
the hotkey engine's design note of 2026-11-12).

STEP KINDS -- the same names as snippets.toml's [[snippet.step]] where the
meaning is the same (paste, delay, key), plus run and menu. Each step has
exactly one of:
  key   = "opt+cmd+1"      a chord or a bare key (parseChord's names; a bare
                           key is fine here, it is sent, not registered)
  times = 16               key only: press it N times (1-256)
  gap_ms = 2               key only: ms between those presses (1-1000, default
                           20); Ghostty's Home/End replay 242 arrows at 2 ms
  delay = 0.3              seconds, (0, 5]
  run   = ["~/x.sh", "a"]  argv, as the entry-level `run`; the chain WAITS for
                           it (Control+Option+Cmd+U copies, a script rewrites
                           the clipboard, then it pastes). `timeout` (0.1-60 s,
                           default 10): past it the command's process group
                           gets SIGTERM and the rest of the chain is dropped
  paste = "text"           through a transient clipboard item (the snippet
                           expander's markers), restored after the chain
  paste_output = ["~/x", "a"]  paste what the command prints (stdout, as is;
                           5 s timeout; empty output or a failure stops the
                           chain): text computed at the press, a time stamp
  menu  = ["View", "Zoom In"]  AXPress on the front app's menu-bar item, by
                           exact titles from the menu bar down
Key names differ from snippets.toml in one place: here `delete` is the Mac's
Delete (BackSpace) and `forwarddelete` is Delete; snippets.toml says
BackSpace / Delete (sway's names).

HOW A CHAIN RUNS
  - On hotkeyChainQueue, one chain at a time, never on the main run loop (it
    services the keyboard taps) and never on the tap thread.
  - A press of a chord whose chain is still running is ignored (logged).
  - Every posted key is tagged (DICTATION_EVENT_TAG) so the bridge's own
    recognizer and firewall pass it, on a private event source with exactly
    the step's modifiers: the modifiers the operator still holds (the
    hotkey's own Option, say) do not leak in. F-keys and the navigation keys
    carry the Fn flag a real keyboard sets on them.
  - App-scoped (`apps`): the front app is checked before every step that
    acts on it (key, paste, menu); a change aborts the rest (fail closed,
    like snippet delivery). A global chain acts on whatever is in front.
  - The clipboard is saved by the clipboard keeper (ClipboardKeeper.swift)
    before the first paste step (refused over the snippet expander's cap) and
    restored after the last step only if it still holds our item: a `run`
    step that copies on purpose wins.
  - Logs name steps by kind and the chord sent, never paste text or argv.
```

## From `HotkeyChooser.swift` (implemented in `crates/mac/src/hotkeys.rs (choices)`, `crates/mac/src/mac/menu_helper.rs`)

Verbatim except one example account address, replaced with `name@example.com`.

```text
HotkeyChooser.swift -- [[hotkey.choice]]: one chord, a menu of commands at the
pointer. Built for BetterTouchTool's Control+Shift+T, where thirteen triggers on
one chord made BTT show a chooser of Chrome profiles (operator, 2026-11-12:
"shows a chooser menu"; choice of UI by AskUserQuestion: a native menu at the
pointer).

FILE:
  [[hotkey]]
  id = "chrome-profile"
  keys = "ctrl+shift+t"
  [[hotkey.choice]]
  label = "name@example.com"            # shown in the menu; unique in the entry
  run = ["~/.local/bin/app-launcher", "name@example.com"]
  (2-40 choices; `run` as the entry-level `run`: argv, ~/ expands in every
  argument, absolute, executable. An entry has run, [[hotkey.step]] or
  [[hotkey.choice]], one of the three.)

HOW IT SHOWS. An NSMenu popped up at the mouse pointer. The bridge is an app
with activation policy .prohibited (no Dock icon, never active), and a menu of
an inactive app takes clicks but not the keyboard, so for the menu's life the
policy is .accessory (still no Dock icon) and the bridge activates itself; after
the menu closes the policy goes back and, if nothing was chosen, the app that
was in front is activated again. Arrows, type-to-select, Return and Esc work.
NSMenu.popUp runs a tracking loop on the main thread until the menu closes;
every bridge source is on the run loop's common modes, which include event
tracking, so the keyboard taps keep running meanwhile.

The chosen command runs like an entry-level `run` (own session, the hotkey's
env, stderr to inkwire-hotkeys.log). Logs name the choice by its label.
```

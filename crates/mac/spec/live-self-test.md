# The bridge's own live self-test

`--self-test-dictation [--live]`: every gate and audio rule of a validate-live run inside the installed binary, for Macs reached only over ssh. Moved verbatim on 2026-11-30 from the header comments of the retired Swift bridge (tag `inkwire-mac/v6.1.0`, `inkwire/Sources/inkwire/`), which the Rust shell ports rule for rule. This file is now where these rules are written down: change it with the Rust code it describes. Names in the text are the Swift's; the Rust module beside each part implements it.

## From `LiveSelfTest.swift` (implemented in `crates/mac/src/mac/self_test.rs`)

```text
LiveSelfTest.swift -- `dictation --self-test-dictation`: one real dictation, end to end, run by
the installed bridge binary itself, for Macs the operator reaches only over ssh.

WHY IT LIVES IN THE BRIDGE (2026-11-29)
A live-validation harness drives a dictation on this Mac with a small helper that posts the Left
Option double tap at the HID point. On a Mac reached only over ssh that cannot work: over ssh
nothing can open an app in the person's session (`launchctl asuser` is refused), and a helper
posting HID events needs an Accessibility grant of its own, which nobody gives it there. What
those Macs do have is this binary, already granted Accessibility (with PostEvent) by its
person, and `launchctl bootstrap gui/<uid>` from ssh. A one-shot LaunchAgent that starts THIS
binary with this verb is, to TCC, this binary: launchd is its parent, so the responsible
process is the executable itself, keyed by its path and designated requirement, the same as
the resident bridge's own LaunchAgent (measured on a developer's Mac: the same helper reports post access
from an Orca terminal, whose grant covers it, and none from a LaunchAgent). No new grant.
The harness's ssh side: bootstrap, wait, bootout, clean up.

The test process is a SECOND process; the resident bridge's firewall tap sees its posted keys
(macOS keeps only a process's own posted events from that process's own taps). The keys are
posted untagged, exactly as a keyboard's, so the firewall takes them as a person's.

GATES (owner, 2026-11-29; the same rules as the live-validation harness):
  - Nothing is posted without --live; without it the verb is a dry run (preconditions only).
  - Skipped, never failed, when: the screen is locked, the display asleep or the screen saver
    on; this binary has no Accessibility or may not post events; ChatGPT is not signed in;
    gpt-dictate is not live; the resident bridge is not running; the Synergy pointer is on
    sway; the person was active in the last --idle-min seconds (600; --force skips only this).
    No hour of the day is a skip (owner, 2026-12-03): the bridge's cues play at the output's
    own level.
  - Keys go only into the throwaway TextEdit document this verb opens: before every key-down,
    the screen is unlocked and that window is the frontmost app's focused window.
  - Audio: the sentence is said into the BlackHole 2ch loopback (the deterministic path: no
    room noise, no microphone level), chosen as the default INPUT for the one recording and put
    back by UID after it and on SIGTERM; with no loopback nothing is played ("audio path
    unverified"). No output device, volume or mute is ever read or changed.
  - The input never changes while a recording could be starting (incident 2026-11-29 05:52
    MST, RecorderGate.swift's header): the loopback is selected only while the bridge's log
    shows no recording starting or running, 1.5 s before the tap; it is put back only once
    this run's recording logged its stop, or once the start tap was answered (a failed or
    timed-out start, or a heartbeat after it). A bridge silent for 150 s is reported as not
    responding. An input it could not yet put back stays in
    ~/.local/state/dictation/validate-live.input-restore (shared with the live-validation harness), and
    the next run puts it back once the bridge is idle.
  - Real key or mouse input during the run (HIDIdleTime newer than our own last input or the
    bridge's paste) finishes the run guarded and reports "aborted: ...".
  - The clipboard is saved first and put back exactly; the window closes without keeping text.

OUTPUT: one JSON line, the live-validation harness's format (result pass | fail | audio-unverified |
skipped: ... | aborted: ... | dry-run), to stdout, to --result FILE (with FILE.started written
first), and appended to ~/.local/state/dictation/validate-live.jsonl. Exit 0 pass or
audio-unverified, 1 fail, 10 skipped or aborted, 64 usage. Nothing personal is printed: the
keyterm and spellings stay in 0600 files of a private folder, results are pass/fail and counts.
```

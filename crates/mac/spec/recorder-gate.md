# The recorder never runs CoreAudio on the main thread

The 2026-11-29 freeze and the rules that followed: the recorder's own queue, the start and stop bounds, the default-input watcher, the tap watchdog. Pinned by `tool/test-recorder-gate.sh`. Moved verbatim on 2026-11-30 from the header comments of the retired Swift bridge (tag `inkwire-mac/v6.1.0`, `inkwire/Sources/inkwire/`), which the Rust shell ports rule for rule. This file is now where these rules are written down: change it with the Rust code it describes. Names in the text are the Swift's; the Rust module beside each part implements it.

## From `RecorderGate.swift` (implemented in `crates/mac/src/mac/recorder.rs`, `crates/mac/src/mac/daemon.rs (tap watchdog)`)

```text
RecorderGate.swift -- a dictation's recorder never runs CoreAudio on the main thread.

WHY (incident 2026-11-29, a developer's Mac, twice in four minutes): the bridge's main thread hung for good
in AVAudioRecorder.prepareToRecord -> AudioQueueObject::DoIONodeConnect -> currentLatencySeconds,
called from GPTDictation.start right after a Left Option double tap, while the default input
device was being switched (a test harness had just selected BlackHole and put the microphone
back). coreaudiod spun at 73 % CPU; the bridge wrote no heartbeat again. Because every event-tap
callback runs on that same main thread, macOS then timed the firewall tap out, and the
"tap disabled" event the self-heal waits for sat in the same blocked run loop: Left ⌥⌥, F13,
snippets and hotkeys were all dead until a restart. A person plugging in AirPods or changing
the input in Control Center while a dictation starts would hit the same freeze.

THE RULES THIS FILE ENFORCES
  1. Every CoreAudio-touching recorder call (create, prepareToRecord, record, stop, the level
     meters, the default input's name) runs on the recorder's OWN serial queue. A call stuck in
     CoreAudio blocks that queue only: never the main thread (so never a tap callback), and
     never the next dictation's recorder, which gets a queue of its own.
  2. Starting is bounded (GPT_RECORDER_START_TIMEOUT_S, 3 s). On time-out the start is
     abandoned, the caller says so, and if the recorder ever does start it is stopped and its
     file removed, off the main thread.
  3. Stopping is bounded too (GPT_RECORDER_STOP_TIMEOUT_S, 5 s): a stop that never returns
     leaves the recording on disk for a retry, and the bridge goes on.
  4. The pill reads the last meter sample; a fresh one is fetched on the recorder's queue only
     when none is pending, so a stuck recorder can never pile work up.
  5. Default-input changes are observed (watchDefaultInput) on a queue of their own; what to do
     with one is the caller's decision (ChatGPTDictation.swift: abort a start, stop a recording).
```

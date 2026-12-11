# ChatGPT dictation: the chain on the Mac

Left ⌥⌥ and the mic button to text: recording, upload, transcription, delivery. Moved verbatim on 2026-11-30 from the header comments of the retired Swift bridge (tag `inkwire-mac/v6.1.0`, `inkwire/Sources/inkwire/`), which the Rust shell ports rule for rule. This file is now where these rules are written down: change it with the Rust code it describes. Names in the text are the Swift's; the Rust module beside each part implements it.

## From `ChatGPTDictation.swift` (implemented in `crates/mac/src/mac/dictation.rs`, `crates/mac/src/mac/gpt.rs`, `dictation-core dictation.rs and chatgpt/`)

```text
ChatGPTDictation.swift -- double-tap Left Option to dictate through ChatGPT.

The bridge's speech-to-text engine (operator, 2026-11-20; the only one since the
Typeless integration was removed on 2026-11-27): the operator's ChatGPT Plus seat
transcribes, and the text is delivered where the operator is working -- VNC to
a Windows PC, wtype to a Linux sway session, or a paste on the Mac -- with voice-send's
closing "thank you" pressing Return.

  Left ⌥ ⌥  -> start recording (cue "Pop"), from the macOS default input
  Left ⌥ ⌥  -> stop (cue "Bottle"), POST the WAV to ChatGPT's dictation
               backend, deliver the text where the operator is working now

The pieces, in the order a dictation crosses them:
  1. OptionDoubleTap: a pure state machine fed by the firewall's HID tap
     (inkwire.swift, firewallCallback). Two clean taps of LEFT Option -- each
     held at most GPT_TAP_MAX_HOLD_S, the second pressed within
     GPT_TAP_MAX_GAP_S of the first release, no other key or modifier between
     -- fire on the second release. The tap callback does no I/O: it only
     stamps times and hops to the main run loop. Option events are never
     consumed, so ⌥ still works as a modifier everywhere.
  2. GPTDictation (main actor): AVAudioRecorder to a 16 kHz mono 16-bit WAV in
     a private cache directory. The first use asks macOS for the microphone;
     Info.plist (embedded by Package.swift) carries the usage description that
     makes that question possible.
  3. gptTranscribeFile: inkwire-core's transcribe request (since 2026-11-29, the
     same Rust Windows runs, through InkwireCore.swift): POST multipart `file` to
     https://chatgpt.com/backend-api/transcribe -- the endpoint chatgpt.com's
     own dictation button and Codex Desktop use -- with a ChatGPT access
     token. Measured 2026-11-20: a 7 s clip answered 200 in 0.99-1.4 s from
     curl over HTTP/2, WAV or WebM/Opus, no client headers needed. The reply
     carries "asset_ttl":"30d": OpenAI keeps each clip for 30 days.
  4. The sign-in: inkwire-core's too. `dictation gpt-dictate login` signs in
     through the browser (loopback with PKCE; `--device` for a code) into a
     DEDICATED folder, ~/Library/Application Support/dictation/chatgpt/auth.json (Codex's layout, where
     `codex login` put it until 2026-11-29, so that sign-in is read in place),
     and the core refreshes it with Codex's own request under auth.json.lock,
     keeping every other field. Only this bridge uses that folder, so nothing
     else spends its rotating refresh token.
  5. deliverGPTTranscript: the delivery tiers (inkwire.swift). The Mac route is voice-send's takeover delivery (paste, then
     Return only into the app and window that were frontmost when recording
     started).

This is a private, undocumented endpoint used outside OpenAI's consumer terms
for scripted access; it can change or vanish without notice. Every failure
keeps the recording and says how to retry. Switch file
~/.config/dictation/gpt-dictate: off (code default; the tap ignores ⌥⌥) | live.
Spoke: ../../chatgpt-dictation-double-tap-left-option-transcribed-by-chatgpt-backend-api-transcribe/CLAUDE.md
```

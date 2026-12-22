# Voice-send: "thank you" sends a dictation

The full specification of what triggers a send, the phrase and scrub rules and the takeover delivery. Pinned by `tool/test-voice-send.sh`. Moved verbatim on 2026-11-30 from the header comments of the retired Swift bridge (tag `inkwire-mac/v6.1.0`, `inkwire/Sources/inkwire/`), which the Rust shell ports rule for rule. This file is now where these rules are written down: change it with the Rust code it describes. Names in the text are the Swift's; the Rust module beside each part implements it.

## From `VoiceSend.swift` (implemented in `crates/core/src/voice_send.rs` (in crates/mac until 2026-12-08), `crates/mac/src/mac/voice.rs`)

```text
VoiceSend.swift -- a mic-button dictation that ends with "thank you" means SEND.

WHAT IT IS FOR
The DJI Mic Mini 2S Link button toggles dictation (Karabiner maps it to F13;
spoke: ../../dji-mic-link-button-wireless-dictation-toggle-via-karabiner-consumer-volume-to-f13/).
Design, measurements, delivery routes and troubleshooting live in the voice-send
spoke: ../../voice-send-thank-you-ends-a-mic-button-dictation-and-sends-it/CLAUDE.md.
This header is the specification of the rules; the spoke must not restate them differently.
The operator wanted a hands-free "send". A double-press cannot carry it: the
transmitter's firmware takes a Link double-press and drops into linking mode,
and nothing reaches the Mac (measured 2026-10-07). So the closing words do it:
a dictation started with the mic button whose LAST sentence is any form of
"thank you" is followed by Return.

SCRUBBING the closing thank-you (operator request, 2026-10-07, after first
asking to keep it): deterministic, and never lossy. The closing clause is
removed only when it is pure courtesy -- "Thank you.", "Thanks a lot!",
"Thank you, Claude.", ", thanks." after "it works" -- i.e. nothing but
COURTESY_BEFORE words before the thanks and at most a short name or
intensifier after it. Anything carrying content ("It only worked thanks to
you.", "Thanks for going the extra mile to help.") is kept whole and still
sent. A thank-you inside a quotation never counts. `shadow` only logs what it
would remove; `live` delivers the scrubbed text (scheduleMacTakeoverDelivery on
the Mac, wtype on sway, the typing daemon on VNC) and then presses Return.

THE DECISIONS THIS ENCODES (operator, 2026-10-07)
  - phrase: any variant of thank-you in the final sentence, outside
    quotations (English and Chinese forms; see voiceSendMatch). "thanks to <cause>" is not gratitude
    and does not count. Thanks earlier in the text never counts: 202 of the
    operator's last 3,000 dictations mention thanks mid-text, 30 end with it.
  - scope: only dictations STARTED with the mic button. The bridge's HID tap
    stamps every F13 key-down (lastF13DownAt); nothing else on this Mac sends
    F13. A ChatGPT dictation the button started is mic-started; one started
    with the left-Option double tap never sends.
  - rollout: `shadow` logs "would send" and plays the cue; it presses
    nothing. `live` (stage 2, built 2026-10-07 at the operator's request to
    skip the soak) delivers the scrubbed text and presses Return.

SAFETY RULES FOR LIVE DELIVERY (from an independent GPT design review, 2026-10-07)
A send is a one-shot ticket for ONE transcript, released only after the
bridge has delivered it, through the same route (Mac / sway / VNC), and
cancelled if focus moved, on sleep, unplug or restart. Never retried: a
missed send is better than a duplicate.

SWITCH FILE ~/.config/dictation/voice-send  (env DICTATION_VOICE_SEND overrides)
  off | shadow | live      default: shadow. Re-read the moment it is written.
  (`capture`, which kept a Typeless transcript in Typeless's database, went
  with the Typeless integration on 2026-11-27; the word now reads as off.)

LOGGING never prints the transcript: only the row id, the route, the length
and the matched thank-you form.
```

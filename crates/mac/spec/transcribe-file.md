# dictation --transcribe-file: the machine-facing transcription

One media file in, one JSON line out, for scripts and agents: ffmpeg's narrowing, the private directory, the exit codes (sysexits.h) and the error line. Pinned by `tool/test-transcribe-file.sh`. Moved verbatim on 2026-11-30 from the header comments of the retired Swift bridge (tag `inkwire-mac/v6.1.0`, `inkwire/Sources/inkwire/`), which the Rust shell ports rule for rule. This file is now where these rules are written down: change it with the Rust code it describes. Names in the text are the Swift's; the Rust module beside each part implements it.

## From `TranscribeFileCLI.swift` (implemented in `crates/mac/src/mac/transcribe_cli.rs`)

```text
TranscribeFileCLI.swift -- `dictation --transcribe-file <audio>`: one audio or video
file in, ChatGPT's transcript out as one JSON object, for scripts and agents.

WHY (2026-11-25): a script relays screen-recording audio (one-minute MKV or FLAC
segments, Mandarin with English terms) to this Mac and needs the
transcript the ⌥⌥ dictation would give. ⌥⌥ needs a person, a hotkey and the GUI;
this needs none of them: no event tap, no Accessibility, no microphone, no pill,
no delivery, no corpus record. main.swift dispatches it before the daemon could
start, and it writes no switch file, so the running bridge and Typeless carry on
untouched. The one state it shares with the bridge is the ChatGPT sign-in
(auth.json), whose refresh inkwire-core locks across processes (auth.json.lock).

THE CHAIN
  1. ffmpeg (-nostdin, so it never reads the relay's stdin) decodes a media
     container (TRANSCRIBE_FILE_DEMUXERS, file protocol only: never a playlist
     that opens other files) and writes ONE audio stream (--audio-stream N, default the first)
     as 16 kHz mono 16-bit WAV, with the input's metadata dropped (a recording's
     title or device name is not uploaded), into a private 0700 directory under
     $TMPDIR (else the per-user temporary directory).
  2. gptTranscribeAny (ChatGPTDictation.swift), the exact path ⌥⌥ takes: one
     request up to 23 min, longer cut into overlapping chunks, 3 at a time, each
     retried once, joined by ChunkJoin.swift; a refused token refreshed once. A
     file sent in one request (every one-minute segment) is retried once here,
     since gptTranscribeAny retries only chunks.
     A long file's chunks are written to the same private directory (upload bodies are
     streamed from the audio, never staged; gptScratchDirOverride), which is removed on exit and on SIGINT, SIGTERM or
     SIGHUP: no copy of the audio is left behind. On a signal the running ffmpeg
     is stopped first (SIGTERM, 2 s, SIGKILL; RunningChildren in RunProcess.swift),
     because the signal reached this pid only (#176).
  3. Raw text by default: no polish, no custom spelling. --custom-spelling applies
     custom-spelling.toml (CustomSpelling.swift) as ⌥⌥ does before voice-send;
     --custom-spelling-file F names another file. The file is checked before the
     upload, so a broken one never spends a request.

OUTPUT  stdout, one JSON object on one line, keys sorted:
  {"chunks":1,"duration_s":60.012,"engine":"chatgpt-backend-api-transcribe",
   "file":"/abs/seg-001.mkv","seams":[],"text":"...","wall_s":2.415}
  duration_s is the decoded audio's length; seams are ChunkJoin's (empty for one
  chunk); wall_s covers decoding, upload and join. Silence is not an error:
  nothing heard is exit 0 with "text":"", and a stderr line says why (nothing
  heard, or a very quiet microphone).
ERRORS  stderr's LAST line is one JSON object
  {"error":"<kind>","exit":<code>,"file":"...","message":"..."}; lines before it
  are the shared code's log lines. Neither stream ever carries a token.

EXIT CODES (sysexits.h; the error line's "error" kind in brackets)
  0     transcribed (text "" when nothing was heard)
  64    usage [usage]
  65    the file holds no decodable audio stream N [bad-input]
  66    no such file, or not readable [no-input]
  69    ffmpeg is not installed [no-ffmpeg]
  70    the result could not be encoded [internal]
  73    cannot make the private directory [scratch]
  75    network, server or rate limit (after one retry), or ffmpeg failing for a
        reason that is not the file (not started, killed, disk full): retry later [transient]
  77    ChatGPT sign-in missing or spent: `dictation gpt-dictate login` on this Mac [auth]
  78    --custom-spelling given, custom spelling file missing or invalid [custom-spelling]
  128+N killed by signal N; the private directory is removed first [signal]

Privacy: OpenAI keeps each uploaded clip for 30 days (the spoke § Privacy and terms).
Test: tool/test-transcribe-file.sh (hermetic, the fake OpenAI of test-gpt-dictate.sh).
```

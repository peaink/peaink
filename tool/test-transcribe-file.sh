#!/usr/bin/env bash
# test-transcribe-file -- `dictation --transcribe-file <audio>` (TranscribeFileCLI.swift),
# through the shipped binary. Hermetic: a local fake stands in for OpenAI
# (tool/lib/gpt-dictate-fake-server.ts) and ffmpeg makes the media.
#
# WHAT IS UNDER TEST (2026-11-25; file transcription for scripts)
#   - Any input ffmpeg reads (an MKV screen recording with video and stereo AAC,
#     FLAC) is uploaded as 16 kHz mono 16-bit WAV, read from the WAV header the
#     fake receives; --audio-stream N picks the stream.
#   - stdout is ONE JSON line with exactly {chunks, duration_s, engine, file,
#     seams, text, wall_s}; Mandarin with English terms comes back as UTF-8.
#   - Raw by default: no polish request, no custom spelling; --custom-spelling and
#     --custom-spelling-file opt in; a missing custom spelling exits 78 before any upload.
#   - Exit codes, each with a JSON error line last on stderr: 66 no such file,
#     65 no decodable audio (junk, video only, a missing stream), 77 sign-in,
#     75 transient (HTTP 500, no server), 69 no ffmpeg, 64 usage; nothing heard
#     is 0 with "text":"".
#   - No token on either stream; no copy of the audio left in the temporary
#     directory, after success, failure, a 25-minute chunked file, or SIGTERM
#     mid-upload (exit 143).
# Run: bash tool/test-transcribe-file.sh   (needs bun and ffmpeg)
# shellcheck disable=SC2016,SC2034  # check() evals its condition later: it stays unexpanded, and the variables it reads look unused
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
command -v bun >/dev/null || { echo "bun not found" >&2; exit 1; }
FF="$(command -v ffmpeg || true)"
[ -n "$FF" ] || { [ -x /opt/homebrew/bin/ffmpeg ] && FF=/opt/homebrew/bin/ffmpeg; } || true
[ -n "$FF" ] || { echo "ffmpeg not found (brew install ffmpeg)" >&2; exit 1; }

PASS=0; FAIL=0
ok()   { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
bad()  { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }
check() { if eval "$1"; then ok "$2"; else bad "$2 [$1]"; fi; }
# The 25-minute file (chunked in the private directory, then a SIGTERM while its chunks upload: about 10 s) is the
# release tier's (owner, 2026-11-29); the
# SIGTERM-during-decoding case (#176, the orphaned ffmpeg) stays in every run. DICTATION_TEST_LONG: 1 (default, by hand)
# runs everything; 0 (moon's inkwire:test-transcribe-file, the smoke tier) all but the 25-minute file; only (moon's
# inkwire:test-transcribe-file-long, in check) that file alone, after the shared fixtures.
LONG="${DICTATION_TEST_LONG:-1}"
case "$LONG" in 0 | 1 | only) ;; *) echo "DICTATION_TEST_LONG must be 0, 1 or only, not $LONG" >&2; exit 64 ;; esac

WORK="$(mktemp -d "${TMPDIR:-/tmp}/test-transcribe-file.XXXXXX")"; chmod 700 "$WORK"
# The CLI reports a standardized path: no "//" (TMPDIR ends in a slash), and a leading
# /private dropped, so WORK stays on /var/folders/... with its slashes collapsed.
WORK="$(printf '%s' "$WORK" | tr -s /)"
SERVER_PID=""
cleanup() { if [ -n "$SERVER_PID" ]; then kill "$SERVER_PID" 2>/dev/null || true; fi; rm -rf "$WORK"; }
trap cleanup EXIT
mkdir -p "$WORK/tmp" "$WORK/media"   # $WORK/tmp: the CLI's own TMPDIR, so leftovers are visible

echo "=== media (ffmpeg) ==="
ffm() { "$FF" -nostdin -loglevel error -y "$@"; }
ffm -f lavfi -i testsrc=size=160x120:rate=5 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 3 \
    -c:v mpeg4 -c:a aac -ac 2 "$WORK/media/screen.mkv"
ffm -f lavfi -i sine=frequency=330:sample_rate=44100 -t 2 -c:a flac "$WORK/media/seg.flac"
ffm -f lavfi -t 3 -i testsrc=size=160x120:rate=5 -f lavfi -t 3 -i sine=frequency=440:sample_rate=48000 \
    -f lavfi -t 5 -i sine=frequency=550:sample_rate=48000 -map 0 -map 1 -map 2 -c:v mpeg4 -c:a aac "$WORK/media/two-tracks.mkv"
ffm -f lavfi -i testsrc=size=160x120:rate=5 -t 2 -an -c:v mpeg4 "$WORK/media/video-only.mkv"
printf 'not a media file\n' > "$WORK/media/junk.mkv"
# A playlist naming another local file: plain ffmpeg follows it (the control below),
# so a caller could make the command transcribe a file it never sent.
ffm -f lavfi -i sine=frequency=500:sample_rate=48000 -t 2 -c:a aac -f mpegts "$WORK/media/other.ts"
printf '#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\nother.ts\n#EXT-X-ENDLIST\n' > "$WORK/media/seg.m3u8"
check '[ -s "$WORK/media/screen.mkv" ] && [ -s "$WORK/media/seg.flac" ] && [ -s "$WORK/media/two-tracks.mkv" ]' "fixtures made"

b64url() { printf '%s' "$1" | base64 | tr '+/' '-_' | tr -d '='; }
jwt_exp() { printf '%s.%s.sig' "$(b64url '{"alg":"none"}')" "$(b64url "{\"exp\":$1}")"; }
now=$(date +%s)
FRESH="$(jwt_exp $((now + 9 * 86400)))"

start_fake() { # SCENARIO
  if [ -n "$SERVER_PID" ]; then kill "$SERVER_PID" 2>/dev/null || true; wait "$SERVER_PID" 2>/dev/null || true; fi
  : > "$WORK/requests.jsonl"
  # Emptied here, not only by the server's own redirection: that runs in the background, and on a busy Mac the wait
  # below read the previous server's NEW_ACCESS line, stopped at once and found no port (2026-12-30).
  : > "$WORK/server.out"
  bun "$ROOT/tool/lib/gpt-dictate-fake-server.ts" "$1" "$WORK/requests.jsonl" > "$WORK/server.out" 2>&1 &
  SERVER_PID=$!
  for _ in $(seq 1 50); do grep -q '^NEW_ACCESS ' "$WORK/server.out" 2>/dev/null && break; sleep 0.1; done
  PORT="$(awk '/^PORT /{print $2}' "$WORK/server.out")"
  [ -n "$PORT" ] || { echo "fake server did not start: $(cat "$WORK/server.out")" >&2; exit 1; }
}
write_auth() { # ACCESS_TOKEN
  mkdir -p "$WORK/codex-home"; chmod 700 "$WORK/codex-home"
  cat > "$WORK/codex-home/auth.json" <<JSON
{"auth_mode": "chatgpt", "last_refresh": "2026-11-01T00:00:00Z",
 "tokens": {"access_token": "$1", "account_id": "acct-keep-me", "id_token": "idt-old", "refresh_token": "rt-1"}}
JSON
  chmod 600 "$WORK/codex-home/auth.json"
}
EXTRA_ENV=()
run() { # ARGS... (the whole argv after the binary)
  rc=0
  out="$(env TMPDIR="$WORK/tmp/" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" \
         DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
         DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" \
         DICTATION_GPT_POLISH_URL="http://127.0.0.1:$PORT/backend-api/codex/responses" \
         DICTATION_CUSTOM_SPELLING_FILE="$WORK/custom-spelling.toml" ${EXTRA_ENV[@]+"${EXTRA_ENV[@]}"} \
         "$BIN" "$@" 2>"$WORK/stderr")" || rc=$?
}
j()       { printf '%s' "$out" | /usr/bin/jq -r "$1"; }
errj()    { tail -1 "$WORK/stderr" | /usr/bin/jq -r "$1" 2>/dev/null; }
uploads() { grep -c 'backend-api/transcribe' "$WORK/requests.jsonl" || true; }
near()    { awk -v a="$1" -v b="$2" 'BEGIN { d = a - b; if (d < 0) d = -d; exit !(d < 0.1) }'; }
tmp_empty() { [ -z "$(ls -A "$WORK/tmp")" ]; }

if [ "$LONG" != only ]; then
echo "=== an MKV screen recording (video + stereo AAC 48 kHz) ==="
start_fake fresh
write_auth "$FRESH"
run --transcribe-file "$WORK/media/screen.mkv"
check '[ "$rc" = 0 ]'                                                                     "exit 0"
check '[ "$(printf "%s\n" "$out" | wc -l | tr -d " ")" = 1 ]'                              "stdout is one line"
check 'printf "%s" "$out" | /usr/bin/jq -e "keys == [\"chunks\",\"duration_s\",\"engine\",\"file\",\"seams\",\"text\",\"wall_s\"]" >/dev/null' "exactly the seven keys"
check '[ "$(j .text)" = "fresh token ok" ] && [ "$(j .chunks)" = 1 ] && [ "$(j ".seams | length")" = 0 ]' "text, one chunk, no seams"
check '[ "$(j .engine)" = "chatgpt-backend-api-transcribe" ] && [ "$(j .file)" = "$WORK/media/screen.mkv" ]' "engine and the absolute file path"
check 'near "$(j .duration_s)" 3 && awk -v w="$(j .wall_s)" "BEGIN { exit !(w > 0) }"'   "duration_s about 3 ($(j .duration_s)), wall_s > 0"
check 'grep -q "\"name\":\"audio.wav\".*\"wav\":{\"channels\":1,\"rate\":16000,\"bits\":16}" "$WORK/requests.jsonl"' "uploaded as 16 kHz mono 16-bit WAV"
check '! grep -q "codex/responses" "$WORK/requests.jsonl"'                                "no polish request (the polish URL points at the fake)"
check '! grep -qF "$FRESH" "$WORK/stderr" && ! printf "%s" "$out" | grep -qF "$FRESH"'     "no token on stdout or stderr"
check 'tmp_empty'                                                                         "no audio copy or staged body left in TMPDIR"

echo "=== FLAC, a relative path ==="
rc=0; out="$(cd "$WORK/media" && env TMPDIR="$WORK/tmp/" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" \
  DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
  DICTATION_GPT_POLISH_URL="http://127.0.0.1:$PORT/backend-api/codex/responses" "$BIN" --transcribe-file seg.flac 2>"$WORK/stderr")" || rc=$?
check '[ "$rc" = 0 ] && near "$(j .duration_s)" 2'                                       "exit 0, duration_s about 2"
check 'case "$(j .file)" in /*/media/seg.flac) true ;; *) false ;; esac'                  "file is made absolute ($(j .file))"
check '[ "$(grep -c "\"wav\":{\"channels\":1,\"rate\":16000,\"bits\":16}" "$WORK/requests.jsonl")" = 2 ]' "the FLAC went up as 16 kHz mono WAV too"

echo "=== --audio-stream picks the track ==="
run --transcribe-file "$WORK/media/two-tracks.mkv"
check '[ "$rc" = 0 ] && near "$(j .duration_s)" 3'                                       "default: the first audio stream (3 s)"
run --transcribe-file "$WORK/media/two-tracks.mkv" --audio-stream 1
check '[ "$rc" = 0 ] && near "$(j .duration_s)" 5'                                       "--audio-stream 1: the second (5 s)"
n="$(uploads)"
run --transcribe-file "$WORK/media/two-tracks.mkv" --audio-stream 2
check '[ "$rc" = 65 ] && [ "$(errj .error)" = bad-input ] && [ "$(uploads)" = "$n" ]'      "a stream that is not there: 65, nothing uploaded"

echo "=== Mandarin with English terms ==="
start_fake mandarin
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 0 ] && [ "$(j .text)" = "我们先 push 到 GitHub，然后开 pull request。" ]'   "the text survives"
check 'printf "%s" "$out" | grep -qF "我们先 push 到 GitHub"'                               "as UTF-8 on stdout, not \\u escapes"

echo "=== raw by default; --custom-spelling opts in ==="
cat > "$WORK/custom-spelling.toml" <<'TOML'
schema = 1

[[term]]
replace = "Fresh-Token"
heard = ["fresh token"]
TOML
check '"$BIN" custom-spelling lint --file "$WORK/custom-spelling.toml" >/dev/null'                   "the fixture custom spelling lints"
start_fake fresh
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 0 ] && [ "$(j .text)" = "fresh token ok" ]'                              "no flag: raw text, though a custom spelling exists"
run --transcribe-file "$WORK/media/seg.flac" --custom-spelling
check '[ "$rc" = 0 ] && [ "$(j .text)" = "Fresh-Token ok" ]'                              "--custom-spelling applies custom-spelling.toml"
cp "$WORK/custom-spelling.toml" "$WORK/other.toml"
run --custom-spelling-file "$WORK/other.toml" --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 0 ] && [ "$(j .text)" = "Fresh-Token ok" ]'                              "--custom-spelling-file F, given before --transcribe-file"
rm "$WORK/custom-spelling.toml"
n="$(uploads)"
run --transcribe-file "$WORK/media/seg.flac" --custom-spelling
check '[ "$rc" = 78 ] && [ "$(errj .error)" = custom-spelling ] && [ "$(uploads)" = "$n" ]'     "missing custom spelling: 78 before any upload"

echo "=== bad input ==="
run --transcribe-file "$WORK/media/nope.mkv"
check '[ "$rc" = 66 ] && [ "$(errj .error)" = no-input ] && [ "$(errj .exit)" = 66 ]'     "no such file: 66, JSON error line last on stderr"
run --transcribe-file "$WORK/media"
check '[ "$rc" = 66 ]'                                                                    "a directory: 66"
run --transcribe-file "$WORK/media/junk.mkv"
check '[ "$rc" = 65 ] && [ "$(errj .error)" = bad-input ]'                                 "not media: 65"
run --transcribe-file "$WORK/media/video-only.mkv"
check '[ "$rc" = 65 ] && [ "$(uploads)" = "$n" ]'                                         "video without audio: 65, nothing uploaded"
check '"$FF" -nostdin -loglevel quiet -y -i "$WORK/media/seg.m3u8" -f null - '            "control: plain ffmpeg follows the playlist to other.ts"
run --transcribe-file "$WORK/media/seg.m3u8"
check '[ "$rc" = 65 ] && [ "$(uploads)" = "$n" ] && errj .message | grep -q "whitelist"'    "a playlist is refused (65, format whitelist), nothing uploaded"
check 'tmp_empty'                                                                         "nothing left in TMPDIR after the failures"

echo "=== nothing heard ==="
start_fake empty-text
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 0 ] && [ "$(j .text)" = "" ] && [ "$(j .chunks)" = 1 ]'                  "exit 0 with text \"\""
ffm -f lavfi -i anullsrc=r=16000:cl=mono -t 2 -c:a flac "$WORK/media/silent.flac"
n="$(uploads)"
run --transcribe-file "$WORK/media/silent.flac"
check '[ "$rc" = 0 ] && [ "$(j .text)" = "" ] && [ "$(uploads)" = "$n" ]'                 "a silent file: exit 0 with text \"\", never uploaded (the silence gate)"
check 'grep -q "\[transcribe-file\] nothing heard: the microphone was silent" "$WORK/stderr"' "and stderr says nothing was heard"
ffm -f lavfi -i "sine=frequency=440:sample_rate=16000:duration=2" -af volume=-32dB -c:a flac "$WORK/media/quiet.flac"
run --transcribe-file "$WORK/media/quiet.flac"
check '[ "$rc" = 0 ] && [ "$(j .text)" = "" ] && [ "$(uploads)" = "$n" ]'                 "a very quiet file: exit 0 with text \"\", never uploaded"
check 'grep -q "\[transcribe-file\] Microphone very quiet: move closer or raise its input volume" "$WORK/stderr"' "and stderr says what helps"

echo "=== sign-in ==="
start_fake refresh-denied
write_auth "$(jwt_exp $((now - 60)))"
expired="$(jwt_exp $((now - 60)))"
before="$(shasum "$WORK/codex-home/auth.json")"
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 77 ] && [ "$(errj .error)" = auth ] && errj .message | grep -q "gpt-dictate login"' "a spent sign-in: 77, the message names the login"
check '[ "$before" = "$(shasum "$WORK/codex-home/auth.json")" ]'                                "auth.json untouched"
check '! grep -qF -e "rt-1" -e "$expired" "$WORK/stderr" && [ -z "$out" ]'                "no token in the message, nothing on stdout"
rm -f "$WORK/codex-home/auth.json"
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 77 ]'                                                                    "no auth.json: 77"

echo "=== transient ==="
start_fake server-error
write_auth "$FRESH"
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 75 ] && [ "$(errj .error)" = transient ] && errj .message | grep -q "HTTP 500"' "HTTP 500 twice: 75"
check '[ "$(uploads)" = 2 ]'                                                              "exactly one retry (two uploads)"
start_fake flaky-once
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 0 ] && [ "$(j .text)" = "fresh token ok" ] && [ "$(uploads)" = 2 ]'      "one HTTP 500, then the retry answers: exit 0"
kill "$SERVER_PID" 2>/dev/null || true; wait "$SERVER_PID" 2>/dev/null || true; SERVER_PID=""
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 75 ]'                                                                    "no server listening: 75"

echo "=== no ffmpeg, usage ==="
start_fake fresh
EXTRA_ENV=(DICTATION_FFMPEG="$WORK/no-ffmpeg")
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 69 ] && [ "$(errj .error)" = no-ffmpeg ]'                                 "ffmpeg missing: 69"
mkdir -p "$WORK/bin"
printf '#!/bin/sh\nkill -9 $$\n' > "$WORK/bin/ffmpeg-killed"; chmod +x "$WORK/bin/ffmpeg-killed"
printf 'not a program\n' > "$WORK/bin/ffmpeg-unrunnable"; chmod +x "$WORK/bin/ffmpeg-unrunnable"
EXTRA_ENV=(DICTATION_FFMPEG="$WORK/bin/ffmpeg-killed")
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 75 ] && [ "$(errj .error)" = transient ]'                                 "ffmpeg killed: 75, not bad input"
EXTRA_ENV=(DICTATION_FFMPEG="$WORK/bin/ffmpeg-unrunnable")
run --transcribe-file "$WORK/media/seg.flac"
check '[ "$rc" = 75 ]'                                                                    "ffmpeg cannot start: 75"
EXTRA_ENV=()
run --transcribe-file
check '[ "$rc" = 64 ] && [ "$(errj .error)" = usage ]'                                     "no file argument: 64"
run --transcribe-file "$WORK/media/seg.flac" --bogus
check '[ "$rc" = 64 ]'                                                                    "an unknown flag: 64"
run --transcribe-file "$WORK/media/seg.flac" --audio-stream x
check '[ "$rc" = 64 ]'                                                                    "--audio-stream x: 64"
run --transcribe-file "$WORK/media/seg.flac" --custom-spelling --custom-spelling-file "$WORK/other.toml"
check '[ "$rc" = 64 ] && errj .message | grep -q "not both"'                              "--custom-spelling with --custom-spelling-file: 64 (one or the other)"
run --transcribe-file "$WORK/media/seg.flac" --help
check '[ "$rc" = 0 ] && printf "%s" "$out" | grep -q "^usage: dictation --transcribe-file"' "--help: usage on stdout, 0"

fi  # the short cases before the long one

if [ "$LONG" != 0 ]; then
echo "=== a file over 23 minutes is chunked in the private directory ==="
start_fake fresh
write_auth "$FRESH"
ffm -f lavfi -i sine=frequency=440:sample_rate=8000 -t 1500 -c:a flac "$WORK/media/long.flac"   # a tone: silence stops at the gate
run --transcribe-file "$WORK/media/long.flac"
check '[ "$rc" = 0 ] && [ "$(j .chunks)" = 2 ] && [ "$(j ".seams | length")" = 1 ] && [ "$(j .text)" = "fresh token ok fresh token ok" ]' "25 min: 2 chunks, one seam, both texts"
check '[ "$(grep -c "\"name\":\"audio.ogg\"" "$WORK/requests.jsonl")" = 2 ]'               "two Ogg chunk uploads"
check 'tmp_empty'                                                                         "chunks and staged bodies removed with the private directory"
# During a run: the chunks must be IN the private directory (gptTranscribeAny's own
# cleanup would hide a chunk directory made elsewhere), then SIGTERM removes them.
start_fake slow-transcribe
rc=0
env TMPDIR="$WORK/tmp/" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
  "$BIN" --transcribe-file "$WORK/media/long.flac" >/dev/null 2>"$WORK/stderr" &
pid=$!
for _ in $(seq 1 100); do [ "$(uploads)" -ge 1 ] && break; sleep 0.1; done
chunk_files="$(find "$WORK/tmp" -path "*/inkwire-transcribe-*/chunks-*/0*.ogg" | wc -l | tr -d ' ')"
kill -TERM "$pid"; wait "$pid" || rc=$?
check '[ "$chunk_files" = 2 ]'                                                            "while uploading, both chunks sit in the private directory ($chunk_files)"
check '[ "$rc" = 143 ] && tmp_empty'                                                      "SIGTERM removes them with it"

fi  # the 25-minute file

if [ "$LONG" != only ]; then
echo "=== SIGTERM mid-upload leaves no copy ==="
start_fake slow-transcribe
rc=0
env TMPDIR="$WORK/tmp/" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
  "$BIN" --transcribe-file "$WORK/media/seg.flac" >"$WORK/sig.out" 2>"$WORK/stderr" &
pid=$!
for _ in $(seq 1 50); do [ "$(uploads)" -ge 1 ] && break; sleep 0.1; done
had_copy=0; [ -n "$(ls -A "$WORK/tmp")" ] && had_copy=1
kill -TERM "$pid"; wait "$pid" || rc=$?
check '[ "$had_copy" = 1 ]'                                                               "while uploading, the copies are in the private directory"
check '[ "$rc" = 143 ] && [ "$(errj .error)" = signal ] && [ ! -s "$WORK/sig.out" ]'       "exit 143, a signal error line, nothing on stdout"
check 'tmp_empty'                                                                         "the private directory is gone"

echo "=== SIGTERM during decoding stops ffmpeg too (#176) ==="
# A relay stops the CLI by pid, and kill() signals only that pid, so the handler must
# stop its ffmpeg itself. ffmpeg -re decodes at the file's own speed, so a one-minute
# FLAC keeps it running long enough to be caught mid-decode.
printf '#!/bin/sh\nexec "%s" -re "$@"\n' "$FF" > "$WORK/bin/ffmpeg-realtime"; chmod +x "$WORK/bin/ffmpeg-realtime"
# 20 minutes (one request, under the 23-minute limit): ffmpeg decodes a minute in about
# 0.05 s, shorter than this test's 0.1 s poll, so with one minute SIGTERM sometimes came
# after the decode had already ended (a failure under moon's parallel gate, 2026-11-27).
ffm -f lavfi -i sine=frequency=440:sample_rate=48000 -t 1200 -c:a flac "$WORK/media/minute.flac"
start_fake fresh
rc=0; ff_seen=""
env TMPDIR="$WORK/tmp/" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_FFMPEG="$WORK/bin/ffmpeg-realtime" \
  DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
  "$BIN" --transcribe-file "$WORK/media/minute.flac" >/dev/null 2>"$WORK/stderr" &
pid=$!
for _ in $(seq 1 50); do ff_seen="$(pgrep -f "$WORK/tmp/inkwire-transcribe-" || true)"; [ -n "$ff_seen" ] && break; sleep 0.1; done
kill -TERM "$pid"; wait "$pid" || rc=$?
# Checked the moment the CLI is gone, no grace: the handler must stop ffmpeg BEFORE it
# exits, and an orphaned ffmpeg can die on its own a little later (a first draft with a
# 0.3 s sleep passed once against the unfixed binary).
survivors="$(pgrep -f "$WORK/tmp/inkwire-transcribe-" || true)"
# Never leave a decoder running past the test, whatever the verdict.
if [ -n "$survivors" ]; then printf '%s\n' "$survivors" | xargs kill -KILL 2>/dev/null || true; fi
check '[ -n "$ff_seen" ]'                                                                 "ffmpeg was decoding into the private directory when SIGTERM came"
check '[ "$rc" = 143 ] && [ -z "$survivors" ]'                                            "exit 143 and no ffmpeg with the scratch path survives (left: ${survivors:-none})"
check 'tmp_empty && [ "$(uploads)" = 0 ]'                                                 "the private directory is gone; nothing uploaded"
check 'errj .message | grep -q "stopped 1 child process"'                                 "the error line says the child was stopped"

echo "=== an ignored SIGHUP stays ignored (nohup) ==="
start_fake slow-transcribe
rc=0
( trap '' HUP; exec env TMPDIR="$WORK/tmp/" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" \
    DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
    "$BIN" --transcribe-file "$WORK/media/seg.flac" >"$WORK/hup.out" 2>"$WORK/stderr" ) &
pid=$!
for _ in $(seq 1 50); do [ "$(uploads)" -ge 1 ] && break; sleep 0.1; done
kill -HUP "$pid"; wait "$pid" || rc=$?
check '[ "$rc" = 0 ] && [ "$(/usr/bin/jq -r .text "$WORK/hup.out")" = "too late" ] && tmp_empty' "SIGHUP while ignored: the run completes (exit $rc)"

fi  # the short cases after the long one

echo
echo "test-transcribe-file: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

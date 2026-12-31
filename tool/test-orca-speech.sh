#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2016  # code/body/rc/i are read inside check's eval strings, which are single-quoted to expand there
# test-orca-speech.sh -- Orca IDE's microphone endpoint (dictation-core's speech_server, which the Mac binary and the
# Linux binary both run; OrcaSpeechEndpoint.swift before them).
# Hermetic: the shipped binary's `dictation orca-speech serve` on a free port, a local
# fake (tool/lib/gpt-dictate-fake-server.ts) standing in for ChatGPT, a scratch
# sign-in, key file, polish file and recordings folder. The same checks run against either binary: on this Mac the
# Mac binary (DICTATION_BIN, default .build/release/dictation); on Linux the Linux binary (DICTATION_BIN set to it,
# with bun on PATH for the fake). Only how a file's mode and the heap's peak are read
# differs by system (below). Requests are shaped like Orca 1.4.272's:
#   - the setup probe: an EMPTY multipart POST, which must not answer 404/405/401;
#   - a recording: multipart fields model, language, file=dictation.wav;
#   - errors as {"error":{"message":...}}, text as {"text":...}.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
command -v bun >/dev/null || { echo "bun not found" >&2; exit 1; }

PASS=0; FAIL=0
ok()   { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
bad()  { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }
check() { if eval "$1"; then ok "$2"; else bad "$2 [$1]"; fi; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/test-orca-speech.XXXXXX")"; chmod 700 "$WORK"
FAKE_PID=""; SERVE_PID=""
stop() { local p; for p in "$@"; do if [ -n "$p" ]; then kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; fi; done; }
cleanup() { stop "$SERVE_PID" "$FAKE_PID"; rm -rf "$WORK"; }
trap cleanup EXIT
# A scratch recordings folder (staged uploads, kept clips), removed with $WORK: the suite never reads or writes the
# real app's ~/Library/Caches/com.vanjobber.dictation/gpt-dictate. Until 2026-11-30 it did, and another session's
# orca-kept-*.wav clips there failed "no staged upload is left behind". The new name wins over an exported old one.
REC_DIR="$WORK/recordings"; mkdir -m 700 "$REC_DIR"
export DICTATION_GPT_RECORDINGS_DIR="$REC_DIR"

audio="$WORK/dictation.wav"
# 1 s of a quiet tone: the fake never decodes it, and silence would stop at the gate.
. "$ROOT/tool/lib/fixture-wav.sh"
fixture_wav "$audio" 1 0.1
cp "$ROOT/examples/polish.toml" "$WORK/polish.toml"
KEY="iw-$(printf '%048d' 7)"; printf '%s\n' "$KEY" > "$WORK/key"; chmod 600 "$WORK/key"

# A file's permission bits, and the process's memory that is not file pages, in KiB: macOS footprint's lifetime
# peak; on Linux the highest anonymous RSS sampled every 20 ms while a request runs (a mapped upload's pages are the
# file's own there too, so they count in RSS but not in RssAnon).
LINUX=0; [ "$(uname -s)" = Linux ] && LINUX=1
mode_of() { if [ "$LINUX" = 1 ]; then stat -c %a "$1"; else stat -f %Lp "$1"; fi; }
free_port() { /usr/bin/python3 -I -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])'; }

PROXY_ENV=() # proxy mode's pair, for the proxy section
start() { # SCENARIO [GPT_DICTATE_MODE]
  stop "$SERVE_PID" "$FAKE_PID"; SERVE_PID=""; FAKE_PID=""
  : > "$WORK/requests.jsonl"
  # Both outputs are emptied here, not only by the servers' own redirections: those run in the background, and on a
  # busy Mac a wait below could read the previous server's ready line and stop at once (2026-12-30).
  : > "$WORK/fake.out"; : > "$WORK/serve.out"
  bun "$ROOT/tool/lib/gpt-dictate-fake-server.ts" "$1" "$WORK/requests.jsonl" > "$WORK/fake.out" 2>&1 &
  FAKE_PID=$!
  local i
  for i in $(seq 1 50); do grep -q '^NEW_ACCESS ' "$WORK/fake.out" 2>/dev/null && break; sleep 0.1; done
  FPORT="$(awk '/^PORT /{print $2}' "$WORK/fake.out")"
  local access; access="$(awk '/^NEW_ACCESS /{print $2}' "$WORK/fake.out")"
  [ -n "$FPORT" ] || { echo "fake did not start: $(cat "$WORK/fake.out")" >&2; exit 1; }
  mkdir -p "$WORK/codex-home"; chmod 700 "$WORK/codex-home"
  printf '{"OPENAI_API_KEY":null,"auth_mode":"chatgpt","last_refresh":"2026-11-01T00:00:00Z","tokens":{"access_token":"%s","account_id":"acct-1","id_token":"idt","refresh_token":"rt-1"}}\n' "$access" > "$WORK/codex-home/auth.json"
  chmod 600 "$WORK/codex-home/auth.json"
  PORT="$(free_port)"
  DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_DICTATE="${2:-live}" \
  DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$FPORT/backend-api/transcribe" \
  DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$FPORT/oauth/token" \
  DICTATION_GPT_POLISH_URL="http://127.0.0.1:$FPORT/backend-api/codex/responses" \
  DICTATION_POLISH_FILE="$WORK/polish.toml" DICTATION_CUSTOM_SPELLING_FILE="$WORK/none.toml" \
  DICTATION_ORCA_SPEECH_KEY_FILE="$WORK/key" \
    env "${PROXY_ENV[@]}" "$BIN" orca-speech serve --port "$PORT" > "$WORK/serve.out" 2>&1 &
  SERVE_PID=$!
  for i in $(seq 1 50); do grep -q 'listening on' "$WORK/serve.out" 2>/dev/null && break; sleep 0.1; done
  grep -q 'listening on' "$WORK/serve.out" || { echo "listener did not start: $(cat "$WORK/serve.out")" >&2; exit 1; }
  URL="http://127.0.0.1:$PORT/v1/audio/transcriptions"
}
req() { # curl args... -> $code, $body
  code="$(curl -s -o "$WORK/body" -w '%{http_code}' --max-time 20 "$@")" || code="curl-failed"
  body="$(cat "$WORK/body" 2>/dev/null || true)"
}
jqr() { printf '%s' "$body" | /usr/bin/jq -r "$1" 2>/dev/null; }
dictate() { req -X POST -H "Authorization: Bearer $KEY" -F model=prompt -F language=en -F "file=@$audio;type=audio/wav;filename=dictation.wav" "$URL"; }

echo "=== the CLI ==="
rc=0; "$BIN" orca-speech >/dev/null 2>&1 || rc=$?
check '[ "$rc" = 64 ]' "no verb prints the usage, exit 64"
check '[ "$(DICTATION_ORCA_SPEECH_PORT=47999 "$BIN" orca-speech url)" = "http://127.0.0.1:47999/v1" ]' "url follows the port variable"
check '[ "$(DICTATION_ORCA_SPEECH_KEY_FILE="$WORK/key" "$BIN" orca-speech key)" = "$KEY" ]' "key prints the stored key"
DICTATION_ORCA_SPEECH_KEY_FILE="$WORK/newkey" "$BIN" orca-speech key > "$WORK/k1"
check '[ "$(wc -c < "$WORK/k1")" -ge 40 ] && [ "$(mode_of "$WORK/newkey")" = 600 ]' "a missing key is made, 0600"
check '[ "$(DICTATION_ORCA_SPEECH_KEY_FILE="$WORK/newkey" "$BIN" orca-speech key)" = "$(cat "$WORK/k1")" ]' "and kept on the next call"

echo "=== Orca's setup probe and refusals ==="
start refresh-ok
req -X POST "$URL"
check '[ "$code" = 401 ] && [ -n "$(jqr .error.message)" ]' "no key: 401 with an OpenAI-shaped error (Orca says 'needs an API key')"
req -X POST -H "Authorization: Bearer iw-wrong" "$URL"
check '[ "$code" = 401 ]' "a wrong key: 401"
req -X POST -H "Authorization: Bearer $KEY" -F "x=" "$URL"
check '[ "$code" = 400 ]' "the key with no file (Orca's empty-form probe shape): 400, which Orca accepts"
req -X POST -H "Authorization: Bearer $KEY" -H 'Content-Type: multipart/form-data; boundary=b' --data-binary $'--b--\r\n' "$URL"
check '[ "$code" = 400 ]' "a literally empty multipart body: 400"
req -H "Authorization: Bearer $KEY" "$URL"
check '[ "$code" = 405 ]' "GET: 405"
# No upload: the path is refused before the body is read, and the close then cuts an upload off, so curl reported an
# error instead of the 404 (about half of 60 tries on a busy Mac, 2026-12-27).
req -X POST -H "Authorization: Bearer $KEY" "http://127.0.0.1:$PORT/v1/chat/completions"
check '[ "$code" = 404 ]' "another path: 404"
req -X POST -H "Authorization: Bearer $KEY" -H 'Content-Type: multipart/form-data; boundary=b' -H 'Content-Length: 99999999' --data-binary 'x' "$URL"
check '[ "$code" = 413 ]' "a Content-Length over 32 MB: 413, before any upload"
check '[ "$(grep -c backend-api "$WORK/requests.jsonl")" = 0 ]' "none of these reached ChatGPT"

echo "=== a recording: transcribed, then polished with the prompt template ==="
dictate
check '[ "$code" = 200 ]' "200"
check '[ "$(jqr .text)" = "hello from the fake [polished]" ]' "the polished text, as {\"text\":...}"
check '[ "$(grep -c /backend-api/transcribe "$WORK/requests.jsonl")" = 1 ] && [ "$(grep -c /backend-api/codex/responses "$WORK/requests.jsonl")" = 1 ]' "one transcription, one polish"
check '[ "$(/usr/bin/jq -r "select(.path==\"/backend-api/codex/responses\") | .transcript" "$WORK/requests.jsonl")" = "hello from the fake" ]' "the polish got the transcript"
check 'grep -q "\[orca-speech\] id=.* prompt with" "$WORK/serve.out"' "the log names the prompt template"
check '! grep -q "hello from the fake" "$WORK/serve.out"' "the log never carries the text"
check '[ -z "$(ls "$REC_DIR" | grep "^orca-")" ]' "no staged upload is left behind"

echo "=== client choices (API 2): raw, a template, info, /v1/polish ==="
INFO="http://127.0.0.1:$PORT/v1/info"; POL="http://127.0.0.1:$PORT/v1/polish"
req -H "Authorization: Bearer $KEY" "$INFO"
check '[ "$code" = 200 ] && [ "$(jqr .api)" = 2 ] && [ "$(jqr .default_template)" = prompt ] && jqr ".templates[].id" | grep -qx structured' "GET /v1/info: api 2, default prompt, templates listed"
req "$INFO"
check '[ "$code" = 401 ]' "info needs the key"
req -X POST -H "Authorization: Bearer $KEY" "$INFO"
check '[ "$code" = 405 ]' "info is GET only"
: > "$WORK/requests.jsonl"
req -X POST -H "Authorization: Bearer $KEY" -F model=raw -F "file=@$audio;type=audio/wav;filename=dictation.wav" "$URL"
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "hello from the fake" ]' "model=raw: the transcript, unpolished"
check '[ "$(grep -c /backend-api/codex/responses "$WORK/requests.jsonl")" = 0 ]' "and no polish request was made"
req -X POST -H "Authorization: Bearer $KEY" -F model=structured -F "file=@$audio;type=audio/wav;filename=dictation.wav" "$URL"
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "hello from the fake [polished]" ] && grep -q "structured with" "$WORK/serve.out"' "model=structured: polished with that template"
n_prompt="$(grep -c "prompt with" "$WORK/serve.out")"; req -X POST -H "Authorization: Bearer $KEY" -F model=inkwire-structured -F "file=@$audio;type=audio/wav;filename=dictation.wav" "$URL"
check '[ "$code" = 200 ] && [ "$(grep -c "structured with" "$WORK/serve.out")" = 1 ] && [ "$(grep -c "prompt with" "$WORK/serve.out")" = $((n_prompt + 1)) ]' "an old inkwire- model name is no template: the default prompt (item 80)"
req -X POST -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' --data '{"text":"some words","template":"structured"}' "$POL"
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "some words [polished]" ]' "POST /v1/polish: text polished with the template"
req -X POST -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' --data '{"text":"some words","template":"raw"}' "$POL"
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "some words" ]' "/v1/polish with raw returns the text as is"
req -X POST -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' --data '{"text":"x","template":"nope"}' "$POL"
check '[ "$code" = 400 ] && jqr .error.message | grep -q "no template nope"' "/v1/polish refuses an unknown template (400, names /v1/info)"
req -X POST -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' --data 'not json' "$POL"
check '[ "$code" = 400 ]' "/v1/polish refuses a body that is not {text, template}"
req -X POST -H 'Content-Type: application/json' --data '{"text":"x"}' "$POL"
check '[ "$code" = 401 ]' "/v1/polish needs the key"

echo "=== fail-open and switches ==="
start polish-error
dictate
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "hello from the fake" ]' "polish fails: the raw text, still 200"
start polish-free
dictate
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "hello from the fake [polished]" ]' "free account: the polish falls back to the model it may use"
check '[ "$(/usr/bin/jq -r "select(.refused) | .model" "$WORK/requests.jsonl" | sort -u | tr "\n" " ")" = "gpt-6.1-terra gpt-6.2-sol " ]' "after terra and sol are refused (each tried once)"
check 'grep -q "prompt with luna-low in" "$WORK/serve.out"' "the log names the model that answered"
dictate
check '[ "$(/usr/bin/jq -r "select(.refused) | .model" "$WORK/requests.jsonl" | wc -l | tr -d " ")" = 2 ]' "a second dictation goes straight to luna (refusals remembered)"
start empty-text
dictate
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "" ]' "nothing heard: 200 with empty text"
check 'grep -q "\[orca-speech\] id=.* kept .*orca-kept-.*\.wav" "$WORK/serve.out"' "an empty result keeps the clip and logs its path"
check '[ -n "$(ls "$REC_DIR" | grep "^orca-kept-.*\.wav$")" ]' "and keeps it in the scratch recordings folder (DICTATION_GPT_RECORDINGS_DIR)"
check 'grep -q "bytes of audio, 1000 ms of audio, 1000 ms above -45 dBFS" "$WORK/serve.out"' "the log gives the clip's level (dictation-core's measure)"
silent="$WORK/silent.wav"; fixture_wav "$silent" 1 0
before="$(grep -c backend-api "$WORK/requests.jsonl" || true)"
req -X POST -H "Authorization: Bearer $KEY" -F model=raw -F "file=@$silent;type=audio/wav;filename=dictation.wav" "$URL"
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "" ]' "a silent clip: 200 with empty text"
check '[ "$(grep -c backend-api "$WORK/requests.jsonl" || true)" = "$before" ]' "and it never reached ChatGPT (the silence gate)"
check 'grep -q "is silent, not uploaded: 1000 ms of audio, 0 ms above -45 dBFS" "$WORK/serve.out"' "the log says why, in numbers"
quiet="$WORK/quiet.wav"; fixture_wav "$quiet" 1 0.003
req -X POST -H "Authorization: Bearer $KEY" -F model=raw -F "file=@$quiet;type=audio/wav;filename=dictation.wav" "$URL"
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "" ] && [ "$(grep -c backend-api "$WORK/requests.jsonl" || true)" = "$before" ]' "a very quiet clip: 200 with empty text, never sent"
check 'grep -q "Microphone very quiet: move closer or raise its input volume (1000 ms of audio, 0 ms above -45 dBFS" "$WORK/serve.out"' "and the log says the microphone was very quiet"
start refresh-ok off
dictate
check '[ "$code" = 503 ] && jqr .error.message | grep -q "dictation is off"' "gpt-dictate off: 503 with the reason"
check '[ "$(grep -c backend-api "$WORK/requests.jsonl")" = 0 ]' "and nothing was sent"
check '! grep -q " kept " "$WORK/serve.out"' "and a refused clip is not kept"

echo "=== a 6-minute recording never sits on the heap ==="
# 2026-11-29, 6.4.0's first hour live: one 6-minute Orca dictation (an 11.4 MB WAV) took the
# bridge from 15.6 to 27.3 MB, held for 7 minutes after the answer (malloc keeps a freed large
# block until the kernel reclaims it), because the staged body was read whole into memory. It is
# mapped now (file pages, outside the footprint). Measured: peak +12.8 MB read, +1.6 MB mapped.
anon_kib() { awk '/^RssAnon:/{print $2}' "/proc/$SERVE_PID/status" 2>/dev/null; }
peak_kib() {
  if [ "$LINUX" = 1 ]; then cat "$WORK/anon-peak" 2>/dev/null || anon_kib; return; fi
  footprint -f bytes --noCategories "$SERVE_PID" 2>/dev/null | awk '/phys_footprint_peak:/{print int($2/1024)}'
}
start refresh-ok
long="$WORK/long.wav"; fixture_wav "$long" 356 0.1
sleep 1; p0="$(peak_kib)"
SAMPLER=""
if [ "$LINUX" = 1 ]; then
  ( m=0; while kill -0 "$SERVE_PID" 2>/dev/null; do a="$(anon_kib)"; [ -n "$a" ] && [ "$a" -gt "$m" ] && { m=$a; echo "$m" > "$WORK/anon-peak"; }; sleep 0.02; done ) &
  SAMPLER=$!
fi
req -X POST -H "Authorization: Bearer $KEY" -F model=prompt -F "file=@$long;type=audio/wav;filename=dictation.wav" "$URL"
p1="$(peak_kib)"
stop "$SAMPLER"
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "hello from the fake [polished]" ]' "an 11.4 MB upload is answered"
check '[ -n "$p0" ] && [ -n "$p1" ] && [ $((p1 - p0)) -lt "${ORCA_BIG_PEAK_KIB:-6144}" ]' "its peak footprint rose under ${ORCA_BIG_PEAK_KIB:-6144} KiB (rose $((${p1:-0} - ${p0:-0})) KiB; read whole: about 12,800)"
rm -f "$long"

echo "=== proxy mode: transcribed by the proxy with its key, no sign-in, polish off ==="
# The sign-in is replaced by one that cannot work (an expired non-JWT, no refresh token): proxy mode never reads it.
printf '  proxy-key-0123456789abcdef\n' > "$WORK/proxy-key"; chmod 600 "$WORK/proxy-key"
start refresh-ok # the fake; its listener is replaced by one in proxy mode below
stop "$SERVE_PID"; SERVE_PID=""
printf '{"tokens":{"access_token":"not-a-jwt","refresh_token":""}}\n' > "$WORK/codex-home/auth.json"; chmod 600 "$WORK/codex-home/auth.json"
rm -f "$WORK/codex-home/auth.json.lock"
auth_sum="$(cksum < "$WORK/codex-home/auth.json")"
PROXY_ENV=(DICTATION_GPT_PROXY_URL="http://127.0.0.1:$FPORT/proxy/transcribe" DICTATION_GPT_PROXY_KEY_FILE="$WORK/proxy-key")
PORT="$(free_port)"
: > "$WORK/serve.out"   # emptied before the start, as in start()
DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_DICTATE=live \
DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$FPORT/backend-api/transcribe" DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$FPORT/oauth/token" \
DICTATION_GPT_POLISH_URL="http://127.0.0.1:$FPORT/backend-api/codex/responses" \
DICTATION_POLISH_FILE="$WORK/polish.toml" DICTATION_CUSTOM_SPELLING_FILE="$WORK/none.toml" DICTATION_ORCA_SPEECH_KEY_FILE="$WORK/key" \
  env "${PROXY_ENV[@]}" "$BIN" orca-speech serve --port "$PORT" > "$WORK/serve.out" 2>&1 &
SERVE_PID=$!
for i in $(seq 1 50); do grep -q 'listening on' "$WORK/serve.out" 2>/dev/null && break; sleep 0.1; done
URL="http://127.0.0.1:$PORT/v1/audio/transcriptions"
: > "$WORK/requests.jsonl"
dictate
check '[ "$code" = 200 ] && [ "$(jqr .text)" = "hello from the proxy" ]' "the proxy's transcript, unpolished (polish is off in proxy mode)"
check '[ "$(grep -c /proxy/transcribe "$WORK/requests.jsonl")" = 1 ] && grep -q "\"bearerIsProxyKey\":true" "$WORK/requests.jsonl"' "one request to the proxy, with the key as its Bearer"
check '! grep -q "backend-api\|oauth/token" "$WORK/requests.jsonl"' "no polish, no model list, no refresh, nothing to ChatGPT"
check 'grep -q "proxy mode: transcriptions go to http://127.0.0.1:$FPORT/proxy/transcribe" "$WORK/serve.out" && grep -q "polish is off in proxy mode" "$WORK/serve.out"' "the log says proxy mode and why polish is off"
check '! grep -q "proxy-key-0123456789abcdef" "$WORK/serve.out"' "the log never carries the key"
check '[ "$auth_sum" = "$(cksum < "$WORK/codex-home/auth.json")" ] && [ ! -e "$WORK/codex-home/auth.json.lock" ]' "the sign-in is never read for a token, written or locked"
stop "$SERVE_PID"; SERVE_PID=""
PROXY_ENV=()

echo
echo "orca-speech: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

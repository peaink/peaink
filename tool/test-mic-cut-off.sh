#!/usr/bin/env bash
# test-mic-cut-off -- a dictation from the built-in microphone comes out whole on macOS 27, and a recording the
# system cut off says so (2026-12-25).
#
# THE INCIDENT. On macOS 27.3.1 (2026-12-23) every dictation from the built-in microphone kept only its
# first 2.8 s: long dictations came out as their opening words. Siri's voice trigger listens on the
# always-on processor whenever the built-in speakers are idle, and handing it the microphone mutes the microphone's
# driver for every other client (coreaudiod: `bcvl` ... mute: 1): the recording ran on, every sample an exact zero.
# The start cue had woken the speakers, which kept the microphone on the main processor for 2.7 s more. The fix
# (crates/mac/src/mac/recorder.rs § the speaker keep-alive): while a dictation records from a built-in input, a
# queue plays silence on the built-in speakers. And every recording holding stretches of exact zeros says so in the
# log (dictation-core's digital_silence), whatever muted it.
#
# WHAT IS UNDER TEST (the shipped binary)
#   A. The log names a cut-off recording (hermetic: the recorder's WAV test seam, the local fake, delivered DRY into
#      a file). A 3 s clip recorded for 10 s: the seam plays the clip, then exact zeros, the incident's shape; the
#      log must say "*** id=... digital silence ... the first from 3.0 s ... to the end; the microphone was muted".
#      The same speech with a noise floor (as every live microphone has) recorded for 10 s: no such line.
#   B. The keep-alive runs the built-in speakers (`--probe-mic-keepalive 3`: silence only, no microphone grant):
#      they run 0.3 s after it starts and still at the end. A Mac without built-in speakers (a VM) skips.
#   C. --live (a Mac with a built-in microphone, needs Siri's voice trigger on): waits up to LIVE_WAIT_S for coreaudiod to mute the built-in
#      microphone (the speakers idle), then holds the keep-alive for LIVE_HOLD_S: the microphone must be unmuted
#      within 0.5 s and not muted again until the hold ends. Before the fix nothing unmuted it. Plays silence only;
#      never changes a volume, a mute or a default device.
# Run: bash tool/test-mic-cut-off.sh [--live]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

LIVE=0; [ "${1:-}" = --live ] && LIVE=1
# INVENTED-FALLBACK-OK: test bounds, not display values.
LIVE_WAIT_S="${LIVE_WAIT_S:-300}"
LIVE_HOLD_S="${LIVE_HOLD_S:-15}"
W="$(mktemp -d)"; SP=""
trap '[ -n "$SP" ] && kill "$SP" 2>/dev/null; rm -rf "$W"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }

echo "=== A. the log names a recording cut off by digital silence ==="
SENTENCE="The quick brown fox jumps over the lazy dog while the bridge records a passage for the cut off test."
say -o "$W/say.wav" --data-format=LEI16@16000 "$SENTENCE $SENTENCE $SENTENCE $SENTENCE"
# clean.wav: say's samples behind a plain 44-byte header, every sample moved by up to 3 (a microphone's noise floor:
# no run of exact zeros); cut.wav: its first 3 s.
bun -e '
const fs = require("fs");
const b = fs.readFileSync(process.argv[1]);
let o = 12, pcm = null;
while (o + 8 <= b.length) {
  const id = b.toString("ascii", o, o + 4), n = b.readUInt32LE(o + 4);
  if (id === "data") { pcm = b.subarray(o + 8, o + 8 + n); break; }
  o += 8 + n + (n & 1);
}
if (!pcm) throw new Error("no data chunk");
const out = (name, samples) => {
  const h = Buffer.alloc(44);
  h.write("RIFF", 0); h.writeUInt32LE(36 + samples * 2, 4); h.write("WAVEfmt ", 8); h.writeUInt32LE(16, 16);
  h.writeUInt16LE(1, 20); h.writeUInt16LE(1, 22); h.writeUInt32LE(16000, 24); h.writeUInt32LE(32000, 28);
  h.writeUInt16LE(2, 32); h.writeUInt16LE(16, 34); h.write("data", 36); h.writeUInt32LE(samples * 2, 40);
  const d = Buffer.alloc(samples * 2);
  let seed = 12345;
  for (let i = 0; i < samples; i++) {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff;
    const dither = (seed % 3) + 1, sign = seed & 0x10000 ? 1 : -1;
    const s = i * 2 + 1 < pcm.length ? pcm.readInt16LE(i * 2) : 0;
    d.writeInt16LE(Math.max(-32768, Math.min(32767, s + sign * dither)), i * 2);
  }
  fs.writeFileSync(process.argv[2] + "/" + name, Buffer.concat([h, d]));
};
out("clean.wav", Math.floor(pcm.length / 2));
out("cut.wav", 3 * 16000);
' "$W/say.wav" "$W"

bun "$ROOT/tool/lib/gpt-dictate-fake-server.ts" fresh "$W/requests.jsonl" > "$W/server.out" 2>&1 &
SP=$!
for _ in $(seq 1 50); do grep -q '^NEW_ACCESS ' "$W/server.out" 2>/dev/null && break; sleep 0.1; done
PORT="$(awk '/^PORT /{print $2}' "$W/server.out")"
[ -n "$PORT" ] || { echo "fake server did not start: $(cat "$W/server.out")"; exit 1; }
b64() { base64 | tr '+/' '-_' | tr -d '='; }
token="$(printf '{"alg":"none"}' | b64).$(printf '{"exp":%s}' $(( $(date +%s) + 864000 )) | b64).sig"

# dictate NAME WAV SECONDS: one dictation through the WAV seam into scratch folders of its own; its log in $W/NAME/log.
dictate() {
  local name="$1" wav="$2" secs="$3" d="$W/$1" rc=0
  mkdir -m 700 "$d" "$d/codex-home" "$d/cfg" "$d/state" "$d/local"
  printf '{"auth_mode":"chatgpt","tokens":{"access_token":"%s","account_id":"acct-probe","id_token":"x","refresh_token":"rt-1"}}' "$token" > "$d/codex-home/auth.json"
  chmod 600 "$d/codex-home/auth.json"
  : > "$d/log"
  DICTATION_GPT_CODEX_HOME="$d/codex-home" DICTATION_CONFIG_DIR="$d/cfg" DICTATION_STATE_DIR="$d/state" \
  DICTATION_LOCAL_STATE_DIR="$d/local" DICTATION_LOG_PATH="$d/log" \
  DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
  DICTATION_GPT_POLISH_URL="http://127.0.0.1:$PORT/backend-api/codex/responses" \
  DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" \
  DICTATION_GPT_DICTATION_LOG="$d/corpus.jsonl" DICTATION_CUES=off \
    "$BIN" --probe-dictation "$secs" --from-wav "$wav" --no-ticker --deliver-file "$d/delivered.jsonl" > "$d/out.json" 2>"$d/stderr" || rc=$?
  cat "$d/stderr" >> "$d/log"
  if [ "$rc" -ne 0 ]; then fail "$name: the probe failed (exit $rc): $(tail -2 "$d/stderr")"; return 1; fi
}

if dictate cut "$W/cut.wav" 10; then
  line="$(grep -m1 'digital silence' "$W/cut/log" || true)"
  echo "  log: ${line#*\[gpt-dictate\] }"
  if [[ "$line" == *"*** id=gpt-"*"the first from 3.0 s"*"to the end; the microphone was muted"* ]]; then
    pass "a recording silent after 3.0 s is named as cut off, from 3.0 s to the end"
  else
    fail "the log does not name the cut-off recording (want '*** id=... the first from 3.0 s ... to the end; the microphone was muted')"
  fi
fi
if dictate whole "$W/clean.wav" 10; then
  if grep -q 'digital silence' "$W/whole/log"; then
    fail "a recording with a noise floor throughout was called silent: $(grep -m1 'digital silence' "$W/whole/log")"
  elif grep -q 'transcribed in' "$W/whole/log"; then
    pass "a recording with a noise floor throughout: no digital silence reported"
  else
    fail "the whole recording was not transcribed: $(tail -3 "$W/whole/log")"
  fi
fi
kill "$SP" 2>/dev/null || true; wait "$SP" 2>/dev/null || true; SP=""

echo "=== B. the keep-alive runs the built-in speakers ==="
rc=0; "$BIN" --probe-mic-keepalive 3 > "$W/keep.out" 2>&1 || rc=$?
sed 's/^/  /' "$W/keep.out"
if grep -q '^skip:' "$W/keep.out"; then
  echo "  SKIP  this Mac has no built-in speakers"
elif [ "$rc" -eq 0 ] && grep -q '^PASS:' "$W/keep.out"; then
  pass "the built-in speakers ran 0.3 s after the keep-alive started and still at its end"
else
  fail "the keep-alive did not run the built-in speakers (exit $rc)"
fi

if [ "$LIVE" = 1 ]; then
  echo "=== C. live: the keep-alive unmutes the built-in microphone and holds it (Siri's voice trigger on) ==="
  # The microphone's driver mute as coreaudiod logs it: "<time> 0|1" per change.
  mutes() { /usr/bin/log show "$@" --predicate 'process == "coreaudiod" AND eventMessage CONTAINS "bcvl" AND eventMessage CONTAINS "BuiltInMicrophoneDevice"' --style compact 2>/dev/null | sed -nE 's/^[0-9-]+ ([0-9:.]+) .*mute: ([01])\..*/\1 \2/p'; }
  waited=0
  until [ "$(mutes --last 15m | tail -1 | cut -d' ' -f2)" = 1 ]; do
    [ "$waited" -ge "$LIVE_WAIT_S" ] && break
    sleep 10; waited=$((waited + 10))
  done
  if [ "$(mutes --last 15m | tail -1 | cut -d' ' -f2)" != 1 ]; then
    echo "  SKIP  the built-in microphone was not muted within $LIVE_WAIT_S s (speakers busy, or the voice trigger off)"
  else
    t0="$(date '+%Y-%m-%d %H:%M:%S')"
    "$BIN" --probe-mic-keepalive "$LIVE_HOLD_S" > "$W/live.out" 2>&1 || true
    s1="$(date +%s)"; t1="$(date -r "$s1" '+%Y-%m-%d %H:%M:%S')"
    sleep 1
    mutes --start "$t0" --end "$t1" > "$W/live.mutes" || true
    sed 's/^/  coreaudiod mute /' "$W/live.mutes"
    first="$(head -1 "$W/live.mutes")"
    if [ "${first#* }" = 0 ] && ! grep -q ' 1$' "$W/live.mutes"; then
      pass "unmuted at ${first% *} and not muted again during the ${LIVE_HOLD_S} s hold"
    else
      fail "the built-in microphone was not held unmuted while the keep-alive ran"
    fi
  fi
fi

echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

#!/usr/bin/env bash
# test-dictation-settle -- after a dictation is delivered, the footprint returns to idle.
#
# WHAT IS UNDER TEST (`--probe-dictation`, the shipped engine, no microphone by default)
#   Two whole dictations in one process, against the local fake (never OpenAI, never the real
#   sign-in), delivered DRY into a file (nothing typed or pasted): a short one (the frameworks'
#   one-time warm-up) and a longer one, each followed by SETTLE_S seconds at rest with the idle
#   pill on screen. The audio is a sentence `say` writes to a file (never played), fed through the
#   recorder's test seam; with --loopback it is spoken silently into the BlackHole loopback and
#   recorded by the real recorder through DICTATION_INPUT_DEVICE (the default input is never
#   changed), which also measures the recording's wakeups.
#
#   - After the second dictation, the footprint is back within IDLE_KIB of what it was before it
#     (the rest after the first) by the end of the settle, and stays there. A buffer, encoder,
#     body or string kept past the delivery fails this: they scale with the dictation.
#   - The first dictation's one-time cost over the idle pill is at most WARM_KIB (measured
#     2026-11-29: +2.4 MB through the test seam, +3.0-4.1 MB through the real recorder: CoreAudio's client and its threads, which stay loaded, and the
#     default zone's fragmentation; malloc_zone_pressure_relief returns 0-96 KiB of it).
#   - The recorder's buffers drive the pill's meter (no 20 Hz timer while recording).
#   - The pill's menus open in the menu helper, a process of its own (one popup in the bridge kept
#     8 MB): the helper rebuilds the template chip's menu and the right-click menu exactly (their
#     descriptions round-trip) and a pick comes back, in its "dry" and "pick" modes, never shown.
#   - --loopback only: recording-time wakeups at most REC_WAKEUPS a minute (measured: 1,310-1,320
#     with the 20 Hz meter timer, 180-192 driven by the buffers; the Swift bridge's 6-minute
#     recordings ran 1,261-1,291).
# Why it exists: 6.2.0 rested at 22.4-23.5 MB after a dictation against 12.3 MB idle (2026-11-29,
# its first hour live).
# Run: bash tool/test-dictation-settle.sh [--loopback]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

LOOPBACK=0; [ "${1:-}" = --loopback ] && LOOPBACK=1
IDLE_KIB="${IDLE_KIB:-2048}"
WARM_KIB="${WARM_KIB:-6144}"
REC_WAKEUPS="${REC_WAKEUPS:-600}"
# 15 s, not 30 (2026-11-29, measured): ten runs at
# each, interleaved, settled to the same footprint (medians within 24-136 KiB of each other, every 15 s run inside both
# bounds), against a criterion written before the first 15 s run; the suite 128 s -> 98 s. SETTLE_S=30 for the old rest.
SETTLE_S="${SETTLE_S:-15}"
LENGTHS="${LENGTHS:-3,20}"
W="$(mktemp -d)"; SP=""; SAYP=""
trap '[ -n "$SP" ] && kill "$SP" 2>/dev/null; [ -n "$SAYP" ] && kill "$SAYP" 2>/dev/null; rm -rf "$W"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }

bun "$ROOT/tool/lib/gpt-dictate-fake-server.ts" fresh "$W/requests.jsonl" > "$W/server.out" 2>&1 &
SP=$!
for _ in $(seq 1 50); do grep -q '^NEW_ACCESS ' "$W/server.out" 2>/dev/null && break; sleep 0.1; done
PORT="$(awk '/^PORT /{print $2}' "$W/server.out")"
[ -n "$PORT" ] || { echo "fake server did not start: $(cat "$W/server.out")"; exit 1; }
b64() { base64 | tr '+/' '-_' | tr -d '='; }
token="$(printf '{"alg":"none"}' | b64).$(printf '{"exp":%s}' $(( $(date +%s) + 864000 )) | b64).sig"
mkdir -m 700 "$W/codex-home" "$W/cfg" "$W/state" "$W/local"
printf '{"auth_mode":"chatgpt","tokens":{"access_token":"%s","account_id":"acct-probe","id_token":"x","refresh_token":"rt-1"}}' "$token" > "$W/codex-home/auth.json"
chmod 600 "$W/codex-home/auth.json"
SENTENCE="The quick brown fox jumps over the lazy dog while the bridge records a passage for the settle test."
for _ in 1 2 3 4 5 6; do SENTENCE="$SENTENCE $SENTENCE"; done   # longer than every recording

SRC=()
if [ "$LOOPBACK" = 1 ]; then
  ( sleep 1; exec say -a "BlackHole 2ch" "$SENTENCE" ) & SAYP=$!
  export DICTATION_INPUT_DEVICE="BlackHole 2ch"
else
  # Written to a file, never played.
  say -o "$W/speech.wav" --data-format=LEI16@16000 "$SENTENCE"
  SRC=(--from-wav "$W/speech.wav")
fi

echo "=== dictations of $LENGTHS s, each followed by $SETTLE_S s at rest ==="
rc=0
DICTATION_GPT_CODEX_HOME="$W/codex-home" DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" \
DICTATION_LOCAL_STATE_DIR="$W/local" DICTATION_LOG_PATH="$W/log" \
DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
DICTATION_GPT_POLISH_URL="http://127.0.0.1:$PORT/backend-api/codex/responses" \
DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" \
DICTATION_GPT_DICTATION_LOG="$W/corpus.jsonl" \
  "$BIN" --probe-dictation "$LENGTHS" "${SRC[@]}" --settle "$SETTLE_S" --no-ticker --menu-roundtrip > "$W/out.json" 2>"$W/stderr" || rc=$?
if [ "$rc" -ne 0 ] || ! [ -s "$W/out.json" ]; then
  fail "the probe gave no result (exit $rc): $(tail -2 "$W/stderr")"
  echo "=== RESULT: $PASS passed, $FAIL failed ==="; exit 1
fi
# One line per verdict input: idle, rest after d1, end of d1's settle, d2's readings, wakeups.
read -r idle d1rest d2end d2max d2best wpm audio menus <<<"$(bun -e '
const d = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
const p = d.phases, at = (n) => p.find((x) => x.phase === n);
const last = (pre) => p.filter((x) => x.phase.startsWith(pre)).at(-1);
const d2 = p.filter((x) => x.phase.startsWith("d2 settle"));
const rec = p.filter((x) => /^d2 (rec\+|recording)/.test(x.phase));
const r0 = p[p.indexOf(rec[0]) - 1], r1 = rec.at(-1);
const wpm = r1 && r0 ? Math.round(((r1.wakeups - r0.wakeups) / (r1.at_s - r0.at_s)) * 60) : -1;
console.log([at("idle").footprint_kib, last("d1 settle").footprint_kib, d2.at(-1).footprint_kib,
  Math.max(...d2.slice(-2).map((x) => x.footprint_kib)), Math.min(...d2.map((x) => x.footprint_kib)), wpm, d.meter_audio_driven,
  d.menu_roundtrip ? `${d.menu_roundtrip.chip}/${d.menu_roundtrip.right_click}` : "none"].join(" "));
' "$W/out.json")"
echo "  idle pill ${idle} KiB; after d1 ${d1rest} KiB; d2 settle min ${d2best} KiB, end ${d2end} KiB"
if [ $((d2end - d1rest)) -le "$IDLE_KIB" ] && [ $((d2max - d1rest)) -le "$IDLE_KIB" ]; then
  pass "after the second dictation: +$((d2end - d1rest)) KiB over the rest before it, <= $IDLE_KIB KiB within $SETTLE_S s"
else
  fail "after the second dictation: +$((d2end - d1rest)) KiB (last two readings up to +$((d2max - d1rest))) over the rest before it, > $IDLE_KIB KiB -- something of the dictation is kept"
fi
if [ $((d1rest - idle)) -le "$WARM_KIB" ]; then pass "first dictation's one-time cost: +$((d1rest - idle)) KiB over the idle pill <= $WARM_KIB KiB"
else fail "first dictation's one-time cost: +$((d1rest - idle)) KiB over the idle pill > $WARM_KIB KiB -- a new warm-up, or a leak"; fi
if [ "$audio" = true ]; then pass "the recorder's buffers drive the meter (no 20 Hz timer while recording)"
else fail "the meter ran on its 20 Hz timer while recording (pill.rs audio_tick's WHY)"; fi
if [ "$LOOPBACK" = 1 ]; then
  if [ "$wpm" -ge 0 ] && [ "$wpm" -le "$REC_WAKEUPS" ]; then pass "recording-time wakeups: $wpm a minute <= $REC_WAKEUPS"
  else fail "recording-time wakeups: $wpm a minute > $REC_WAKEUPS"; fi
fi
if [ "$menus" = true/true ]; then pass "the menu helper rebuilds the chip menu and the right-click menu exactly and hands a pick back (nothing shown)"
else fail "the menu helper round trip (chip/right-click): $menus -- a pill menu would open differently, or its pick would be lost (menu_helper.rs)"; fi
n="$(grep -c '"/backend-api/transcribe"' "$W/requests.jsonl" || true)"
if [ "$n" = "$(tr ',' '\n' <<<"$LENGTHS" | grep -c .)" ]; then pass "the fake saw $n transcriptions (the dictations really ran)"
else fail "the fake saw $n transcriptions"; fi

echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

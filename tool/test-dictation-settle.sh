#!/usr/bin/env bash
# test-dictation-settle -- after a dictation is delivered, the memory held returns to idle.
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
#   - After the second dictation, the memory held (pages written, resident or compressed, plus graphics) is back
#     within IDLE_KIB, and the live allocations within LIVE_KIB, of what they were before it
#     (the rest after the first) by the end of the settle, and stay there. A buffer, encoder,
#     body or string kept past the delivery fails this: they scale with the dictation.
#     A second probe beside it leaks PLANT_KIB in its second dictation and must fail both.
#     Not the footprint (2026-12-29): whenever the system's page scan fell between the two rests it added 2.0-2.1 MB
#     with nothing allocated, so this failed by turns against 2048 (test-gpt-memory.sh's header says why).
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
IDLE_KIB="${IDLE_KIB:-1024}" # held; measured +30..+160 (the footprint's budget was 2048)
LIVE_KIB="${LIVE_KIB:-512}"  # live allocations; measured +40..+60
PLANT_KIB=2048
WARM_KIB="${WARM_KIB:-6144}"
REC_WAKEUPS="${REC_WAKEUPS:-600}"
# 15 s, not 30 (2026-11-29, measured): ten runs at
# each, interleaved, settled to the same footprint (medians within 24-136 KiB of each other, every 15 s run inside both
# bounds), against a criterion written before the first 15 s run; the suite 128 s -> 98 s. SETTLE_S=30 for the old rest.
SETTLE_S="${SETTLE_S:-15}"
LENGTHS="${LENGTHS:-3,20}"
W="$(mktemp -d)"; SP=""; SP2=""; SAYP=""; CP=""
trap 'for p in $SP $SP2 $SAYP $CP; do kill "$p" 2>/dev/null || true; done; rm -rf "$W"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }

# port OUT: the port of the fake server writing OUT, once it answers.
port() { for _ in $(seq 1 50); do grep -q '^NEW_ACCESS ' "$1" 2>/dev/null && break; sleep 0.1; done; awk '/^PORT /{print $2}' "$1"; }
bun "$ROOT/tool/lib/gpt-dictate-fake-server.ts" fresh "$W/requests.jsonl" > "$W/server.out" 2>&1 &
SP=$!
bun "$ROOT/tool/lib/gpt-dictate-fake-server.ts" fresh "$W/control-requests.jsonl" > "$W/control-server.out" 2>&1 &
SP2=$!
PORT="$(port "$W/server.out")"; CPORT="$(port "$W/control-server.out")"
[ -n "$PORT" ] && [ -n "$CPORT" ] || { echo "fake server did not start: $(cat "$W/server.out" "$W/control-server.out")"; exit 1; }
b64() { base64 | tr '+/' '-_' | tr -d '='; }
token="$(printf '{"alg":"none"}' | b64).$(printf '{"exp":%s}' $(( $(date +%s) + 864000 )) | b64).sig"
mkdir -m 700 "$W/codex-home"
printf '{"auth_mode":"chatgpt","tokens":{"access_token":"%s","account_id":"acct-probe","id_token":"x","refresh_token":"rt-1"}}' "$token" > "$W/codex-home/auth.json"
chmod 600 "$W/codex-home/auth.json"
SENTENCE="The quick brown fox jumps over the lazy dog while the bridge records a passage for the settle test."
for _ in 1 2 3 4 5 6; do SENTENCE="$SENTENCE $SENTENCE"; done   # longer than every recording

# Written to a file, never played.
say -o "$W/speech.wav" --data-format=LEI16@16000 "$SENTENCE"
SRC=()
if [ "$LOOPBACK" = 1 ]; then
  ( sleep 1; exec say -a "BlackHole 2ch" "$SENTENCE" ) & SAYP=$!
  export DICTATION_INPUT_DEVICE="BlackHole 2ch"
else
  SRC=(--from-wav "$W/speech.wav")
fi

echo "=== dictations of $LENGTHS s, each followed by $SETTLE_S s at rest ==="
# probe NAME PORT ARGS...: one probe with settings, state, recordings, log and corpus of its own, against the fake on PORT.
probe() {
  local d="$W/$1" p="$2"; shift 2
  mkdir -m 700 "$d" "$d/cfg" "$d/state" "$d/local"
  DICTATION_GPT_CODEX_HOME="$W/codex-home" DICTATION_CONFIG_DIR="$d/cfg" DICTATION_STATE_DIR="$d/state" \
  DICTATION_LOCAL_STATE_DIR="$d/local" DICTATION_LOG_PATH="$d/log" DICTATION_GPT_RECORDINGS_DIR="$d/recordings" \
  DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$p/backend-api/transcribe" \
  DICTATION_GPT_POLISH_URL="http://127.0.0.1:$p/backend-api/codex/responses" \
  DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$p/oauth/token" \
  DICTATION_GPT_DICTATION_LOG="$d/corpus.jsonl" \
    "$BIN" --probe-dictation "$@" --settle "$SETTLE_S" --no-ticker
}
# The control: two short dictations from the file, the second leaking PLANT_KIB, beside the measured run.
probe control "$CPORT" 3,3 --from-wav "$W/speech.wav" --plant-leak "$PLANT_KIB" > "$W/control.json" 2> "$W/control.err" &
CP=$!
rc=0
probe measured "$PORT" "$LENGTHS" ${SRC[@]+"${SRC[@]}"} --menu-roundtrip > "$W/out.json" 2> "$W/stderr" || rc=$?
crc=0
wait "$CP" || crc=$?
CP=""
if [ "$rc" -ne 0 ] || ! [ -s "$W/out.json" ]; then
  fail "the probe gave no result (exit $rc): $(tail -2 "$W/stderr")"
  echo "=== RESULT: $PASS passed, $FAIL failed ==="; exit 1
fi
# figures JSON: held KiB at the idle pill, at the end of d1's settle, and the most over d2's last two readings; the live
# allocations at the end of d1's settle and the most over d2's last two; then the wakeups, the meter and the menus.
figures() { bun -e '
const d = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
const p = d.phases, at = (n) => p.find((x) => x.phase === n);
const rest = p.filter((x) => x.phase.startsWith("d1 settle")).at(-1);
const d2 = p.filter((x) => x.phase.startsWith("d2 settle")).slice(-2);
const most = (k) => Math.max(...d2.map((x) => x[k]));
const rec = p.filter((x) => /^d2 (rec\+|recording)/.test(x.phase));
const r0 = p[p.indexOf(rec[0]) - 1], r1 = rec.at(-1);
const wpm = r1 && r0 ? Math.round(((r1.wakeups - r0.wakeups) / (r1.at_s - r0.at_s)) * 60) : -1;
console.log([at("idle").held_kib, rest.held_kib, most("held_kib"), rest.live_kib, most("live_kib"), wpm, d.meter_audio_driven,
  d.menu_roundtrip ? `${d.menu_roundtrip.chip}/${d.menu_roundtrip.right_click}` : "none",
  rest.footprint_kib, most("footprint_kib"), rest.reusable_kib, d2.at(-1).reusable_kib, d2.at(-1).compressed_kib].join(" "));
' "$1"; }
read -r idle d1rest d2max live1 live2 wpm audio menus fp1 fp2 reus1 reus2 comp2 <<<"$(figures "$W/out.json")"
echo "  held: idle pill ${idle} KiB; after d1 ${d1rest} KiB; after d2 at most ${d2max} KiB"
if [ $((d2max - d1rest)) -le "$IDLE_KIB" ]; then
  pass "after the second dictation: +$((d2max - d1rest)) KiB held over the rest before it, <= $IDLE_KIB KiB within $SETTLE_S s"
else
  fail "after the second dictation: +$((d2max - d1rest)) KiB held over the rest before it, > $IDLE_KIB KiB -- something of the dictation is kept"
fi
if [ $((live2 - live1)) -le "$LIVE_KIB" ]; then pass "after the second dictation: +$((live2 - live1)) KiB of live allocations <= $LIVE_KIB KiB"
else fail "after the second dictation: +$((live2 - live1)) KiB of live allocations > $LIVE_KIB KiB -- never freed"; fi
echo "  INFO  the footprint: +$((fp2 - fp1)) KiB; reusable $reus1 -> $reus2, compressed $comp2 KiB (it moves with the system's page scan: the header)"
if [ $((d1rest - idle)) -le "$WARM_KIB" ]; then pass "first dictation's one-time cost: +$((d1rest - idle)) KiB held over the idle pill <= $WARM_KIB KiB"
else fail "first dictation's one-time cost: +$((d1rest - idle)) KiB held over the idle pill > $WARM_KIB KiB -- a new warm-up, or a leak"; fi
if [ "$crc" -ne 0 ] || ! [ -s "$W/control.json" ]; then fail "the control gave no result (exit $crc): $(tail -2 "$W/control.err")"
else
  read -r _ k1 k2 l1 l2 _ <<<"$(figures "$W/control.json")"
  if [ $((k2 - k1)) -gt "$IDLE_KIB" ] && [ $((l2 - l1)) -gt "$LIVE_KIB" ]; then pass "a planted leak of $PLANT_KIB KiB is caught by both: held +$((k2 - k1)), live +$((l2 - l1)) KiB"
  else fail "a planted leak of $PLANT_KIB KiB got through: held +$((k2 - k1)) (budget $IDLE_KIB), live +$((l2 - l1)) KiB (budget $LIVE_KIB)"; fi
fi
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

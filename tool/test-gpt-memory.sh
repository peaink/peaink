#!/usr/bin/env bash
# test-gpt-memory -- a ChatGPT dictation's layers do not grow memory per dictation.
#
# WHAT IS UNDER TEST (`--probe-gpt-memory`, the shipped code, no microphone)
#   Ten dictations' layers in one process, against the local fake (never OpenAI,
#   never the real sign-in): the start and stop cues, the pill through recording
#   -> transcribing -> done -> rest, the transcription upload and the polish
#   request. The first cycle is the frameworks' one-time warm-up (measured
#   2026-11-22: about +12.7 MB in all with the cues through System Sound
#   Services, +14.8 with NSSound; the recorder 2.2, pill 3.6-3.8, URLSession
#   7.5-7.7) and may cost at most WARM_KIB, the cues at most CUE_KIB, and a
#   cue's play call at most CUE_MS (median); after it, cycles 2..10 may grow
#   the memory the process HOLDS (pages written, resident or compressed, plus
#   graphics) by at most GROWTH_KIB and its live allocations by at most HEAP_KIB.
#   A leak scales with the dictations, warm-up does not. A second probe runs
#   beside the first with a planted leak (PLANT_KIB in all, half from malloc,
#   half mapped) and must fail both budgets, or this suite fails.
#   Not the footprint (2026-12-29): malloc hands freed pages back as "reusable",
#   which macOS leaves out of the footprint until its page scan reaches this
#   process, 30-45 s after the start on a busy Mac; then up to 2.7 MB of them come
#   back into it at once with nothing allocated. The old check read the
#   footprint at cycle 10, about then: -100..-220 KiB or +1100..+2000, by
#   turns. Over 100 dictations: one such step, then flat. The full-height pill on screen may add at
#   most PILL_KIB over the cues and hold at most PILL_GFX_KIB of graphics
#   memory (task_info ledger): from 2026-11-27 to 2026-11-29 its drawing put
#   197 MB of GPU memory on the bridge for every dictation and left idle
#   wakeups at 24 a minute (GPTRecordingPill.swift, GPTPillView's WHY); the
#   cycle rows are read after the pill rests, so only this catches it. The recorder needs the microphone grant, so it
#   is measured by hand as a one-shot launchd job (the resource guards in crates/mac/src/mac/daemon.rs, § Resource
#   guards), not here. The pill shows on screen for about 30 s.
# Why it exists: the bridge rests at 21-30 MB after its first ChatGPT dictation
# and 13 MB before it; this pins that as warm-up, not a leak.
# Run: bash tool/test-gpt-memory.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

WARM_KIB="${WARM_KIB:-24576}"
CUE_KIB="${CUE_KIB:-1024}"     # the cue layer's first use: 0.08-0.13 MB; NSSound was 3.6
CUE_MS="${CUE_MS:-5}"          # a cue's play call: median 0.09 ms; NSSound blocked 18
GROWTH_KIB="${GROWTH_KIB:-512}" # held memory, dictations 2..10 (the footprint's budget was 1024)
HEAP_KIB="${HEAP_KIB:-256}"     # live allocations, dictations 2..10
PLANT_KIB=2048                  # the control's leak over dictations 3..10
PILL_KIB="${PILL_KIB:-8192}"         # measured 2026-11-29: +3.8-4.0 MB (the GPU path: about +200 MB)
PILL_GFX_KIB="${PILL_GFX_KIB:-8192}" # measured: 16 KiB (the GPU path: 197-200 MB)
W="$(mktemp -d)"; SP=""; SP2=""; CP=""
trap 'for p in $SP $SP2 $CP; do kill "$p" 2>/dev/null; done; rm -rf "$W"' EXIT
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
# A scratch sign-in the fake accepts (scenario fresh takes any bearer); far from expiry, so no refresh.
b64() { base64 | tr '+/' '-_' | tr -d '='; }
token="$(printf '{"alg":"none"}' | b64).$(printf '{"exp":%s}' $(( $(date +%s) + 864000 )) | b64).sig"
mkdir -m 700 "$W/codex-home"
printf '{"auth_mode":"chatgpt","tokens":{"access_token":"%s","account_id":"acct-probe","id_token":"x","refresh_token":"rt-1"}}' "$token" > "$W/codex-home/auth.json"
chmod 600 "$W/codex-home/auth.json"
# probe PORT LOG ARGS...: ten dictations against the fake on PORT.
probe() {
  local p="$1" log="$2"; shift 2
  DICTATION_GPT_CODEX_HOME="$W/codex-home" \
    DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$p/backend-api/transcribe" \
    DICTATION_GPT_POLISH_URL="http://127.0.0.1:$p/backend-api/codex/responses" \
    DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$p/oauth/token" \
    DICTATION_GPT_DICTATION_LOG="$log" \
    "$BIN" --probe-gpt-memory 10 "$@"
}
# col ROWS CYCLE NAME: one figure of one dictation's row. held ROWS CYCLE: every page held, with the graphics.
col() { sed -n "s/^cycle $2: .* $3=\([0-9]*\).*/\1/p" <<<"$1"; }
held() { local h o g; h="$(col "$1" "$2" heldheap)"; o="$(col "$1" "$2" heldother)"; g="$(col "$1" "$2" gfx)"; [ -n "$h" ] && [ -n "$o" ] && [ -n "$g" ] && echo $((h + o + g)); }

echo "=== ten dictations' layers against the fake ==="
probe "$CPORT" "$W/control-corpus.jsonl" --plant-leak $((PLANT_KIB / 8)) > "$W/control.out" 2> "$W/control.err" &
CP=$!
rc=0
out="$(probe "$PORT" "$W/corpus.jsonl" 2> "$W/stderr")" || rc=$?
crc=0
wait "$CP" || crc=$?
CP=""
control="$(cat "$W/control.out")"
start="$(sed -n 's/^start=//p' <<<"$out")"; c1="$(col "$out" 1 pool)"; c2="$(col "$out" 2 pool)"; c10="$(col "$out" 10 pool)"
h2="$(held "$out" 2)" || h2=""; h10="$(held "$out" 10)" || h10=""; a2="$(col "$out" 2 heap)"; a10="$(col "$out" 10 heap)"
if [ "$rc" -ne 0 ] || [ -z "$start" ] || [ -z "$c1" ] || [ -z "$c2" ] || [ -z "$c10" ] ||
  [ -z "$h2" ] || [ -z "$h10" ] || [ -z "$a2" ] || [ -z "$a10" ]; then
  fail "the probe gave no result (exit $rc): $(tail -1 <<<"$out") $(tail -1 "$W/stderr")"
else
  if [ $((c1 - start)) -le "$WARM_KIB" ]; then pass "first dictation (warm-up): +$((c1 - start)) KiB <= $WARM_KIB KiB"
  else fail "first dictation (warm-up): +$((c1 - start)) KiB > $WARM_KIB KiB -- a new one-time cost"; fi
  cue1="$(sed -n 's/^cycle 1: .*cue=\([0-9]*\).*/\1/p' <<<"$out")"
  if [ -n "$cue1" ] && [ $((cue1 - start)) -le "$CUE_KIB" ]; then pass "cues' first use: +$((cue1 - start)) KiB <= $CUE_KIB KiB (System Sound Services)"
  else fail "cues' first use: +$((cue1 - start)) KiB > $CUE_KIB KiB -- a cue is playing in-process again (NSSound cost 3.6 MB)"; fi
  med="$(sed -n 's/^cue play call ms: median \([0-9.]*\).*/\1/p' <<<"$out")"
  if [ -n "$med" ] && awk -v m="$med" -v b="$CUE_MS" 'BEGIN { exit !(m <= b) }'; then pass "a cue's play call: median $med ms <= $CUE_MS ms"
  else fail "a cue's play call: median ${med:-no result} ms > $CUE_MS ms -- it blocks the main thread again"; fi
  full1="$(sed -n 's/^cycle 1: .* full=\([0-9]*\).*/\1/p' <<<"$out")"
  gfx1="$(sed -n 's/^cycle 1: .*fullgfx=\([0-9]*\).*/\1/p' <<<"$out")"
  if [ -n "$full1" ] && [ -n "$cue1" ] && [ $((full1 - cue1)) -le "$PILL_KIB" ]; then pass "the full pill on screen: +$((full1 - cue1)) KiB <= $PILL_KIB KiB"
  else fail "the full pill on screen: +$(( ${full1:-0} - ${cue1:-0} )) KiB > $PILL_KIB KiB -- its drawing costs memory again (GPTPillView's WHY)"; fi
  if [ -n "$gfx1" ] && [ "$gfx1" -le "$PILL_GFX_KIB" ]; then pass "the full pill's graphics memory: $gfx1 KiB <= $PILL_GFX_KIB KiB"
  else fail "the full pill's graphics memory: ${gfx1:-no result} KiB > $PILL_GFX_KIB KiB -- drawn on the GPU again (GPTPillView's WHY)"; fi
  if [ $((h10 - h2)) -le "$GROWTH_KIB" ]; then pass "dictations 2..10: $((h10 - h2)) KiB held <= $GROWTH_KIB KiB (no growth per dictation)"
  else fail "dictations 2..10 grew the memory held by $((h10 - h2)) KiB > $GROWTH_KIB KiB -- grows with the dictations: a leak"; fi
  if [ $((a10 - a2)) -le "$HEAP_KIB" ]; then pass "dictations 2..10: $((a10 - a2)) KiB of live allocations <= $HEAP_KIB KiB"
  else fail "dictations 2..10 left $((a10 - a2)) KiB of allocations > $HEAP_KIB KiB -- never freed: a leak"; fi
  echo "  INFO  the footprint over dictations 2..10: $((c10 - c2)) KiB; reusable $(col "$out" 2 reusable) -> $(col "$out" 10 reusable), compressed $(col "$out" 2 compressed) -> $(col "$out" 10 compressed) KiB (it moves with the system's page scan: the header)"
fi
# The control: the same ten dictations with PLANT_KIB leaked. A check that lets it through measures nothing.
k2="$(held "$control" 2)" || k2=""; k10="$(held "$control" 10)" || k10=""; l2="$(col "$control" 2 heap)"; l10="$(col "$control" 10 heap)"
if [ "$crc" -ne 0 ] || [ -z "$k2" ] || [ -z "$k10" ] || [ -z "$l2" ] || [ -z "$l10" ]; then
  fail "the control gave no result (exit $crc): $(tail -1 <<<"$control") $(tail -1 "$W/control.err")"
else
  if [ $((k10 - k2)) -gt "$GROWTH_KIB" ] && [ $((l10 - l2)) -gt "$HEAP_KIB" ]; then pass "a planted leak of $PLANT_KIB KiB is caught by both budgets: held +$((k10 - k2)), allocations +$((l10 - l2)) KiB"
  else fail "a planted leak of $PLANT_KIB KiB got through: held +$((k10 - k2)) (budget $GROWTH_KIB), allocations +$((l10 - l2)) KiB (budget $HEAP_KIB)"; fi
fi
n="$(grep -c '"/backend-api/transcribe"' "$W/requests.jsonl" || true)"
p="$(grep -c '"/backend-api/codex/responses"' "$W/requests.jsonl" || true)"
if [ "$n" = 10 ] && [ "$p" = 10 ]; then pass "the fake saw 10 transcriptions and 10 polish requests (the layers really ran)"
else fail "the fake saw $n transcriptions and $p polish requests, not 10 and 10"; fi

echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

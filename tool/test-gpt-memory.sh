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
#   cue's play call at most CUE_MS (median); after it,
#   cycles 2..10 may grow by at most GROWTH_KIB (measured: flat within 0.3 MB,
#   also with the recorder and over 12 cycles). A leak scales with the
#   dictations, warm-up does not. The full-height pill on screen may add at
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
GROWTH_KIB="${GROWTH_KIB:-1024}"
PILL_KIB="${PILL_KIB:-8192}"         # measured 2026-11-29: +3.8-4.0 MB (the GPU path: about +200 MB)
PILL_GFX_KIB="${PILL_GFX_KIB:-8192}" # measured: 16 KiB (the GPU path: 197-200 MB)
W="$(mktemp -d)"; SP=""
trap '[ -n "$SP" ] && kill "$SP" 2>/dev/null; rm -rf "$W"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }

bun "$ROOT/tool/lib/gpt-dictate-fake-server.ts" fresh "$W/requests.jsonl" > "$W/server.out" 2>&1 &
SP=$!
for _ in $(seq 1 50); do grep -q '^NEW_ACCESS ' "$W/server.out" 2>/dev/null && break; sleep 0.1; done
PORT="$(awk '/^PORT /{print $2}' "$W/server.out")"
[ -n "$PORT" ] || { echo "fake server did not start: $(cat "$W/server.out")"; exit 1; }
# A scratch sign-in the fake accepts (scenario fresh takes any bearer); far from expiry, so no refresh.
b64() { base64 | tr '+/' '-_' | tr -d '='; }
token="$(printf '{"alg":"none"}' | b64).$(printf '{"exp":%s}' $(( $(date +%s) + 864000 )) | b64).sig"
mkdir -m 700 "$W/codex-home"
printf '{"auth_mode":"chatgpt","tokens":{"access_token":"%s","account_id":"acct-probe","id_token":"x","refresh_token":"rt-1"}}' "$token" > "$W/codex-home/auth.json"
chmod 600 "$W/codex-home/auth.json"

echo "=== ten dictations' layers against the fake ==="
rc=0
out="$(DICTATION_GPT_CODEX_HOME="$W/codex-home" \
       DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
       DICTATION_GPT_POLISH_URL="http://127.0.0.1:$PORT/backend-api/codex/responses" \
       DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" \
       DICTATION_GPT_DICTATION_LOG="$W/corpus.jsonl" \
       "$BIN" --probe-gpt-memory 10 2>"$W/stderr")" || rc=$?
pool() { sed -n "s/^cycle $1: .*pool=\([0-9]*\).*/\1/p" <<<"$out"; }
start="$(sed -n 's/^start=//p' <<<"$out")"; c1="$(pool 1)"; c2="$(pool 2)"; c10="$(pool 10)"
if [ "$rc" -ne 0 ] || [ -z "$start" ] || [ -z "$c1" ] || [ -z "$c2" ] || [ -z "$c10" ]; then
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
  if [ $((c10 - c2)) -le "$GROWTH_KIB" ]; then pass "dictations 2..10: $((c10 - c2)) KiB <= $GROWTH_KIB KiB (no growth per dictation)"
  else fail "dictations 2..10 grew $((c10 - c2)) KiB > $GROWTH_KIB KiB -- grows with the dictations: a leak"; fi
fi
n="$(grep -c '"/backend-api/transcribe"' "$W/requests.jsonl" || true)"
p="$(grep -c '"/backend-api/codex/responses"' "$W/requests.jsonl" || true)"
if [ "$n" = 10 ] && [ "$p" = 10 ]; then pass "the fake saw 10 transcriptions and 10 polish requests (the layers really ran)"
else fail "the fake saw $n transcriptions and $p polish requests, not 10 and 10"; fi

echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

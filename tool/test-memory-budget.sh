#!/usr/bin/env bash
# test-memory-budget -- voice-send must not grow memory per dictation.
#
# WHAT IS UNDER TEST (`--probe-voice-send-budget`, the shipped code)
#   After a warm-up, 20,000 runs of the matcher + verdict over varied texts and
#   2,000 takeover deliveries created, started and cancelled (the 50 ms timer,
#   its invalidation and the deinit that guarantees no orphaned timer). The
#   footprint may grow by at most BUDGET_KIB, and running 3x the work may add at
#   most SLOPE_KIB more: a leak scales with the work, allocator slack does not
#   (measured 2026-10-07: 1,216 KiB at 20,000, 560 KiB at 60,000). The probe
#   drains an autorelease pool per iteration like the daemon's run loop does;
#   without that, autoreleased Foundation objects read as a 6 MB false leak.
#   A leak of one small object per dictation shows here long before it shows
#   in the heartbeat.
#
# Companion: test-tap-retain.sh is the same idea for the keyboard tap callbacks.
# Why it exists: the 2026-10-07 footprint audit (the resource guards in crates/mac/src/mac/daemon.rs, § Resource
# guards) found the only unbounded-growth path in a repeating timer that could
# outlive its delivery; this pins the fix.
# Run: bash tool/test-memory-budget.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

BUDGET_KIB="${BUDGET_KIB:-2048}"     # absolute growth allowed for one run
SLOPE_KIB="${SLOPE_KIB:-1024}"       # extra growth allowed for 3x the work
PASS=0; FAIL=0
measure() { # N -> prints delta KiB, or nothing
  local out line
  out="$("$BIN" --probe-voice-send-budget "$1" 2>/dev/null)"
  line="$(printf '%s\n' "$out" | grep '^before=' || true)"
  [ -n "$line" ] && printf '%s\n' "${line##*delta=}"
}
d1="$(measure 20000)"; d3="$(measure 60000)"
if [ -z "$d1" ] || [ -z "$d3" ]; then
  echo "  FAIL  probe printed no result line"; echo "=== RESULT: 0 passed, 1 failed ==="; exit 1
fi
if [ "$d1" -le "$BUDGET_KIB" ]; then PASS=$((PASS + 1)); echo "  PASS  20,000 runs grew ${d1} KiB <= ${BUDGET_KIB} KiB"
else FAIL=$((FAIL + 1)); echo "  FAIL  20,000 runs grew ${d1} KiB > ${BUDGET_KIB} KiB"; fi
# A leak scales with the work; allocator slack does not.
if [ "$d3" -le $((d1 + SLOPE_KIB)) ]; then PASS=$((PASS + 1)); echo "  PASS  60,000 runs grew ${d3} KiB: does not scale with the work (leak-free)"
else FAIL=$((FAIL + 1)); echo "  FAIL  60,000 runs grew ${d3} KiB vs ${d1} KiB for 20,000: growth scales with the work -- a leak"; fi
echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

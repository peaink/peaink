#!/usr/bin/env bash
# test-recorder-gate.sh -- the bridge's main thread never waits on CoreAudio, and a tap it lost
# while blocked comes back (incident 2026-11-29, crates/mac/spec/recorder-gate.md).
#
# 1. `--probe-recorder-gate`: a recorder start whose queue hangs 2 s against a 0.5 s bound
#    answers "timed out" on time, the main thread ticking every 20 ms throughout (longest gap
#    under 100 ms), one stuck start counted, and the count back to 0 once the late start
#    returns. The recorder's folder does not exist: the microphone is never opened.
# 2. The tap watchdog: a tap macOS disabled while the bridge's
# main thread was blocked gets no "tap disabled" callback event (that event waits in the same
# blocked run loop), so the minute heartbeat checks CGEventTapIsEnabled on each of our taps and
# re-enables one that is off, logging it. Drives the shipped binary's `--probe-tap-watchdog`:
# each of the three tap slots disabled in turn, one tick re-enables it with one log line; a tick
# over healthy taps logs nothing. Hermetic: a listen-only tap for an unused mouse button in the
# probe's own process; no event is posted and the live bridge is not touched.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=lib/inkwire-bin.sh
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
fails=0
check() {  # check DESCRIPTION TEST...: PASS when the test command succeeds
  local what="$1"; shift
  if "$@"; then echo "PASS  $what"; else echo "FAIL  $what"; fails=$((fails + 1)); fi
}

rc=0
out="$("$BIN" --probe-recorder-gate 2>/dev/null)" || rc=$?
check "recorder gate probe exits 0 ($out)" test "$rc" = 0
check "a hung start answers timed out" test "$(jq -r .timed_out <<< "$out")" = true
check "the main thread never waited (longest gap $(jq -r .max_main_gap_ms <<< "$out") ms < 100)" test "$(jq -r '.max_main_gap_ms < 100' <<< "$out")" = true
check "the late answer is cleaned up (stuck $(jq -r .stuck_after_timeout <<< "$out") -> $(jq -r .stuck_at_end <<< "$out"))" \
  test "$(jq -r '.stuck_after_timeout == 1 and .stuck_at_end == 0' <<< "$out")" = true

rc=0 errf="$(mktemp)"
out="$("$BIN" --probe-tap-watchdog 2>"$errf")" || rc=$?
err="$(cat "$errf")"; rm -f "$errf"
check "tap watchdog probe exits 0 ($out)" test "$rc" = 0
for name in firewall snippet local-evidence; do
  check "$name tap re-enabled by one tick" test "$(jq -r --arg n "$name" '.reenabled[$n]' <<< "$out")" = true
  n="$(grep -c "\[watchdog\] the $name tap was disabled with no callback event" <<< "$err" || true)"
  check "$name: exactly one log line (a healthy tick logs nothing; got $n)" test "$n" = 1
done
check "every line says re-enabled: yes" test "$(grep -c 're-enabled: yes' <<< "$err" || true)" = 3
echo "---"
if [ "$fails" = 0 ]; then echo "test-recorder-gate: all passed"; exit 0; fi
echo "test-recorder-gate: $fails failed"; exit 1

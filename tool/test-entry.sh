#!/usr/bin/env bash
# test-entry -- the process entry point: probes never fall through into the
# daemon, and the daemon's run loop drains the main dispatch queue.
#
# WHAT IS UNDER TEST
#   1. Any argument that is not a probe (`--unknown`, `-h`, a probe name without
#      dashes) exits 64: the daemon takes none. Before 2026-09-25 any flag the
#      binary did not know started the FULL daemon: probing an older binary for a
#      newer probe put a second bridge at the head of the HID chain, reading the
#      live DB and able to deliver a dictation twice.
#   2. `--probe-main-queue` runs the daemon's own entry function
#      (enterDaemonRunLoop) and requires a main-queue block and a MainActor task,
#      sent from the main thread inside a run-loop timer, to run. It guards that
#      the entry drains at all; it cannot tell it from the old Task-based entry,
#      which drained too when measured on 2026-09-25.
#   3. `--probe-footprint` reads another process and refuses an unreadable pid.
#   4. The heartbeat line reports footprint, CPU, wakeups and the fired sources.
#
# Run: bash tool/test-entry.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

PASS=0; FAIL=0
pass() { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
fail() { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }

echo "=== process entry ==="

# If the guard ever regressed, the daemon this would start is stopped by the timeout and the
# exit code (124, not 64) fails the case.
for arg in --probe-no-such-flag -h probe-footprint; do
  rc=0; out="$(timeout --foreground 10 "$BIN" "$arg" 2>&1)" || rc=$?
  if [ "$rc" -eq 64 ]; then pass "argument '$arg' -> exit 64, no daemon"; else fail "argument '$arg' -> exit 64 (got $rc: $out)"; fi
done

rc=0; out="$(timeout --foreground 10 "$BIN" --probe-main-queue 2>&1)" || rc=$?
if [ "$rc" -eq 0 ]; then pass "entry run loop runs main-queue blocks AND MainActor jobs"; else fail "main queue + MainActor drained (exit $rc: $out)"; fi

rc=0; out="$(timeout --foreground 10 "$BIN" --probe-footprint $$ 2>&1)" || rc=$?
case "$rc:$out" in
  "0:pid $$: phys_footprint "*" KiB, peak "*" KiB") pass "--probe-footprint reads another process (this shell)" ;;
  *) fail "--probe-footprint $$ (exit $rc: $out)" ;;
esac

rc=0; out="$(timeout --foreground 10 "$BIN" --probe-footprint 999999999 2>&1)" || rc=$?
if [ "$rc" -eq 2 ]; then pass "--probe-footprint on an unreadable pid -> exit 2"; else fail "--probe-footprint bad pid -> exit 2 (got $rc: $out)"; fi

# The heartbeat's idle-cost line (Counters.swift): footprint, the interval's CPU
# and kernel wakeups, and ONLY the sources that fired (the probe fires one spawn
# and two log events between two lines).
rc=0; out="$(timeout --foreground 10 "$BIN" --probe-heartbeat 2>&1)" || rc=$?
case "$rc:$out" in
  "0:heartbeat footprint="*"KiB peak="*"KiB cpu="*"s wakeups="*" logEvents=2 spawns=1") pass "heartbeat line: footprint, cpu, wakeups, and only the sources that fired" ;;
  *) fail "heartbeat line (exit $rc: $out)" ;;
esac

echo "=== the names it prints (brand.toml), never a typed old one ==="
# 6.8.0 printed "inkwire 6.8.0" after the switch (seen in a deploy, 2026-12-01): the version line and the usage errors
# name the command from brand.toml's [identity] name; the version stays the line's second word (remote-self-test.sh).
NAME="$(sed -n 's/^IDENTITY_NAME=.\(.*\).$/\1/p' "$ROOT/tool/lib/brand.sh")"
rc=0; out="$("$BIN" --version 2>&1)" || rc=$?
if [ "$rc" = 0 ] && [[ "$out" =~ ^$NAME\ [0-9]+\.[0-9]+\.[0-9]+$ ]]; then pass "--version says '$out'"; else fail "--version (exit $rc: $out; want '$NAME <version>')"; fi
rc=0; out="$(timeout --foreground 10 "$BIN" -h 2>&1)" || rc=$?
if [ -n "$NAME" ] && [[ "$out" == "$NAME: "* ]] && ! grep -qi inkwire <<<"$out"; then pass "a usage error is headed by $NAME"; else fail "usage error names the command (exit $rc: $out)"; fi

echo
echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

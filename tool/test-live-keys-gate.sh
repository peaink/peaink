#!/usr/bin/env bash
# test-live-keys-gate -- when a test may post real key chords on this Mac (tool/lib/live-keys-gate.sh).
#
# WHAT IS UNDER TEST
#   1. lkg_decide: the screen locked, the person active (idle < 600 s), an unreadable HIDIdleTime and the modes
#      (off, force, require, an unknown one) each refuse with their reason; unlocked and idle long enough goes.
#   2. lkg_real_input: HIDIdleTime shorter than the time since our last press (beyond the slack) is the person.
#   3. lkg_effective_idle + lkg_record_post: the person's idle clock kept across a harness's own posts through the
#      state file validate-live shares, and started again by real input in between.
#   4. lkg_mode: DICTATION_TEST_SCREEN_LOCKED=1 (the old switch) means off; lkg_in_run_capped sees run-capped's
#      watcher among its ancestors (a nested run-capped call would wait for its own parent's slot for ever) and
#      not a shell whose script text only mentions it.
#   4b. lkg_lock / lkg_unlock (2026-12-01): one live-key test at a time on this Mac. Taken once, refused to another
#      process with the holder named, re-entrant for its holder; a dead holder, a reused pid (alive, another command)
#      and an owner-less lock older than 10 s are stale and taken over; a fresh owner-less one is "starting"; unlock
#      removes only this process's lock.
#   5. The skip path of the real suite: test-hotkeys.sh with the idle rule out of reach (DICTATION_TEST_IDLE_MIN huge)
#      posts nothing and says why (one SKIP naming the 10 checks, `LIVE: skipped: user active ...`), exits 0, and 10
#      under DICTATION_TEST_LIVE_KEYS=require; with DICTATION_TEST_SCREEN_LOCKED=1 it says off. It never posts a key:
#      every path here stops before the helper is even built.
#
# Run: bash tool/test-live-keys-gate.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PASS=0; FAIL=0
pass() { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
fail() { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/inkwire-lkg.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# The variables this test depends on, under every era's name, cleared before anything sources env.sh: a caller's exported
# INKWIRE_TEST_SCREEN_LOCKED=1 (or VANSPEAK_ or DICTATION_) turned every skip-path run into "live keys off" until 2026-11-30.
# env.sh copies an exported old name into the new one, so unsetting only one name never reached the suite.
for v in TEST_SCREEN_LOCKED TEST_LIVE_KEYS TEST_IDLE_MIN IDLE_STATE LIVE_KEYS_LOCK; do unset "DICTATION_$v" "VANSPEAK_$v" "INKWIRE_$v"; done
export DICTATION_IDLE_STATE="$WORK/idle-state"
export DICTATION_LIVE_KEYS_LOCK="$WORK/live-keys.lock"   # never the Mac's real lock
# shellcheck source=lib/live-keys-gate.sh
. "$ROOT/tool/lib/live-keys-gate.sh"

decide() {  # <label> <want: go|substring> args...
  local label="$1" want="$2" out rc=0; shift 2
  out="$(lkg_decide "$@")" || rc=$?
  if [ "$want" = go ]; then
    if [ "$rc" -eq 0 ] && [ -z "$out" ]; then pass "$label"; else fail "$label (rc $rc: $out)"; fi
  elif [ "$rc" -eq 1 ] && [[ "$out" == *"$want"* ]]; then pass "$label ($out)"
  else fail "$label (rc $rc: $out; want '$want')"; fi
}

echo "=== lkg_decide ==="
decide "unlocked and idle 600 s goes" go auto false 600 600
decide "require goes like auto" go require false 900 600
decide "idle 599 s is the person" "user active (idle 599s < 600s" auto false 599 600
decide "require keeps the idle rule" "user active" require false 10 600
decide "force skips only the idle rule" go force false 3 600
decide "locked refuses, even forced" "the screen is locked" force true 9999 600
decide "locked refuses" "the screen is locked" auto true 9999 600
decide "off refuses" "live keys off" off false 9999 600
decide "an unreadable HIDIdleTime refuses" "HIDIdleTime unreadable" auto false -1 600
decide "an unknown mode refuses" "unknown DICTATION_TEST_LIVE_KEYS=sometimes" sometimes false 9999 600

echo "=== lkg_real_input ==="
if lkg_real_input 200 900; then pass "HID idle 200 ms, our press 900 ms ago: the person"; else fail "200/900 not seen as real input"; fi
if ! lkg_real_input 900 900; then pass "HID idle equal to the time since our press: only us"; else fail "900/900 seen as real input"; fi
if ! lkg_real_input 700 950; then pass "a gap inside the ${LKG_SLACK_MS} ms slack: only us"; else fail "700/950 seen as real input"; fi
if ! lkg_real_input -1 5000; then pass "an unreadable HIDIdleTime is not read as input"; else fail "-1 read as input"; fi

echo "=== the person's idle clock across harness posts ==="
T=1800000000
# shellcheck disable=SC2329  # the stubs replace the lib's clock, which its functions call
lkg_now_s() { echo "$T"; }
# shellcheck disable=SC2329
lkg_now_ms() { echo $(( T * 1000 )); }
rm -f "$DICTATION_IDLE_STATE"
lkg_effective_idle 700
if [ "$IDLE" = 700 ] && [ "$IDLE_BASIS" = $(( T - 700 )) ]; then pass "no state file: HIDIdleTime is the person's idle time"; else fail "no state file (IDLE=$IDLE)"; fi
lkg_record_post
if [ "$(cat "$DICTATION_IDLE_STATE")" = "$(( T - 700 )) $T" ]; then pass "a post records <the person's last input> <the post>"; else fail "state file: $(cat "$DICTATION_IDLE_STATE")"; fi
T=$(( T + 60 ))
lkg_effective_idle 60      # our post reset HIDIdleTime; nothing since
if [ "$IDLE" = 760 ]; then pass "60 s after our post, HIDIdleTime 60 s: the person is still idle 760 s"; else fail "kept clock (IDLE=$IDLE)"; fi
lkg_effective_idle 5       # someone touched the Mac 5 s ago
if [ "$IDLE" = 5 ]; then pass "input after our post starts the clock again (idle 5 s)"; else fail "restarted clock (IDLE=$IDLE)"; fi
echo "garbage" > "$DICTATION_IDLE_STATE"
lkg_effective_idle 42
if [ "$IDLE" = 42 ]; then pass "an unreadable state file falls back to HIDIdleTime"; else fail "garbage state (IDLE=$IDLE)"; fi
unset -f lkg_now_s lkg_now_ms
# shellcheck source=lib/live-keys-gate.sh
. "$ROOT/tool/lib/live-keys-gate.sh"

echo "=== lkg_mode ==="
m="$(DICTATION_TEST_SCREEN_LOCKED=1 DICTATION_TEST_LIVE_KEYS=force lkg_mode)"
if [ "$m" = off ]; then pass "DICTATION_TEST_SCREEN_LOCKED=1 means off, whatever the mode"; else fail "SCREEN_LOCKED=1 gave $m"; fi
m="$(unset DICTATION_TEST_LIVE_KEYS DICTATION_TEST_SCREEN_LOCKED; lkg_mode)"
if [ "$m" = auto ]; then pass "the default mode is auto"; else fail "default mode $m"; fi

echo "=== a nested Swift build does not wait on run-capped's one slot ==="
# A stand-in watcher with run-capped's command line runs the check as its child; outside it, the check says no.
mkdir -p "$WORK/fake/run-capped"
printf '#!/usr/bin/env bash\nshift 3\n"$@"\n' > "$WORK/fake/run-capped/run-capped"
if bash "$WORK/fake/run-capped/run-capped" __watch 1 1 bash -c ". '$ROOT/tool/lib/live-keys-gate.sh'; lkg_in_run_capped"; then
  pass "under run-capped's watcher: seen, so the build runs under the outer cap"
else fail "the stand-in watcher was not seen"; fi
# The command-line match alone (the ancestry check above may itself run under a real watcher, as in a gate run).
if lkg_is_watcher "bash /Users/example/.local/bin/run-capped/run-capped __watch 8388608 21600 bash -c tool/gate smoke"; then
  pass "the watcher's own command line matches"
else fail "the watcher's command line did not match"; fi
if ! lkg_is_watcher "bash -c : run-capped __watch 1 1 named in the script text only" \
   && ! lkg_is_watcher "bun /Users/example/.local/bin/gate-slot/gate-slot.ts --slots 1 -- /Users/example/.local/bin/run-capped/run-capped __watch 1 1 x"; then
  pass "run-capped named in a shell's script text, or as gate-slot's argument, is not the watcher"
else fail "a command mentioning run-capped was taken for the watcher"; fi

echo "=== one live-key test at a time (lkg_lock) ==="
L="$DICTATION_LIVE_KEYS_LOCK"
if [ "$LKG_LOCK" = "$L" ]; then pass "DICTATION_LIVE_KEYS_LOCK moves the lock (this test never touches the Mac's)"; else fail "lock path $LKG_LOCK"; fi
# The holder's name must be in its command line: this process is "bash …/test-live-keys-gate.sh".
if lkg_lock test-live-keys-gate && [ "$(cat "$L/owner" | cut -d' ' -f1-2)" = "$$ test-live-keys-gate" ] && [ "$LKG_LOCK_HELD" = 1 ]; then pass "taken: the owner file names this pid and test"
else fail "first take (owner: $(cat "$L/owner" 2>/dev/null))"; fi
other="$(bash -c '. "$1/tool/lib/live-keys-gate.sh"; if lkg_lock validate-live; then echo "TAKEN"; else echo "REFUSED $LKG_LOCK_WHY"; fi' _ "$ROOT")"
if [[ "$other" == "REFUSED another live-key test is running on this Mac: test-live-keys-gate, pid $$, since "*Z ]]; then pass "another process is refused, the holder named (${other#REFUSED })"
else fail "second process: $other"; fi
if lkg_lock test-live-keys-gate; then pass "re-entrant for its own holder"; else fail "holder refused itself: $LKG_LOCK_WHY"; fi
lkg_unlock
if [ ! -e "$L" ]; then pass "lkg_unlock removes it"; else fail "lock left after unlock"; fi
sleep 0 & dead=$!; wait "$dead"
mkdir "$L"; echo "$dead validate-live 1" > "$L/owner"
if lkg_lock test-live-keys-gate && [ "$(cut -d' ' -f1 "$L/owner")" = "$$" ]; then pass "a dead holder's lock is stale and taken over"; else fail "dead holder: $LKG_LOCK_WHY"; fi
lkg_unlock
sleep 30 & live=$!
mkdir "$L"; echo "$live validate-live 1" > "$L/owner"
if lkg_lock test-live-keys-gate; then pass "a reused pid (alive, but sleep, not validate-live) is stale"; else fail "reused pid: $LKG_LOCK_WHY"; fi
lkg_unlock; kill "$live" 2>/dev/null; wait "$live" 2>/dev/null
mkdir "$L"
if ! lkg_lock test-live-keys-gate && [[ "$LKG_LOCK_WHY" == *"is starting"* ]]; then pass "a fresh lock with no owner yet is a test starting: refused"; else fail "fresh owner-less lock taken ($LKG_LOCK_WHY)"; fi
touch -t 202001010000 "$L"
if lkg_lock test-live-keys-gate; then pass "an owner-less lock older than 10 s is stale and taken"; else fail "old owner-less lock: $LKG_LOCK_WHY"; fi
echo "1 validate-live 1" > "$L/owner"   # pid 1 (launchd): alive, another command; only the pid check matters to unlock
lkg_unlock
if [ -f "$L/owner" ]; then pass "lkg_unlock leaves a lock whose owner is another pid"; else fail "unlock removed another's lock"; fi
rm -f "$L/owner"; rmdir "$L"

echo "=== test-hotkeys.sh's skip path (posts nothing) ==="
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
if inkwire_bin_resolve "$ROOT"; then
  run_suite() { env -u DICTATION_TEST_SCREEN_LOCKED -u VANSPEAK_TEST_SCREEN_LOCKED -u INKWIRE_TEST_SCREEN_LOCKED -u DICTATION_TEST_LIVE_KEYS -u VANSPEAK_TEST_LIVE_KEYS -u INKWIRE_TEST_LIVE_KEYS DICTATION_IDLE_STATE="$WORK/suite-idle" "$@" bash "$ROOT/tool/test-hotkeys.sh" > "$WORK/suite.out" 2>&1; }
  rc=0; run_suite DICTATION_TEST_IDLE_MIN=99999999 || rc=$?
  # While this Mac's screen is really locked (a gate run at night), the suite skips for that reason first; it is the
  # same skip path, so either reason passes (found 2026-12-08: the check failed every locked-screen gate run).
  why='(user active \(idle [0-9]*s < 99999999s|the screen is locked: )'
  if [ "$rc" = 0 ] && grep -Eq "^  SKIP  the 10 HID-press checks: $why" "$WORK/suite.out" \
     && grep -Eq '^LIVE: skipped: (user active|the screen is locked)' "$WORK/suite.out" && grep -q ', 1 skipped$' "$WORK/suite.out"; then
    pass "person active: one SKIP naming the 10 checks and why, LIVE: skipped, exit 0"
  else fail "active skip (rc $rc): $(grep -E 'SKIP|LIVE|FAIL|hotkeys:' "$WORK/suite.out" | tr '\n' ' ')"; fi
  if [ ! -e "$WORK/suite-idle" ]; then pass "a skipped run writes no idle state (it posted nothing)"; else fail "a skipped run wrote $WORK/suite-idle"; fi
  rc=0; run_suite DICTATION_TEST_IDLE_MIN=99999999 DICTATION_TEST_LIVE_KEYS=require || rc=$?
  if [ "$rc" = 10 ]; then pass "require: a skipped live part exits 10"; else fail "require exit $rc"; fi
  rc=0; run_suite DICTATION_TEST_SCREEN_LOCKED=1 || rc=$?
  if [ "$rc" = 0 ] && grep -q '^LIVE: skipped: live keys off' "$WORK/suite.out"; then pass "DICTATION_TEST_SCREEN_LOCKED=1: skipped as off"
  else fail "SCREEN_LOCKED=1 (rc $rc): $(grep -E 'LIVE|FAIL' "$WORK/suite.out" | tr '\n' ' ')"; fi
else
  fail "no current binary for the suite's skip path"
fi

echo
echo "live-keys-gate: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

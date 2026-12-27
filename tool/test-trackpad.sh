#!/usr/bin/env bash
# test-trackpad -- the trackpad's three-finger click (crates/mac/src/mac/trackpad.rs; the gesture is dictation-core's
# trackpad, the switch the trackpad-three-finger-click device profile) through the shipped binary.
#
# Hermetic: no trackpad is read and no mouse tap is made. In a test run (tool/lib/test-scratch.sh) the binary never
# reads the real trackpad, so a scratch copy cannot hold a maintainer's clicks; the gesture is played from recordings
# (tool/fixtures/trackpad/*.jsonl, the format `dictation trackpad record` writes) through the same decision the
# callbacks make.
#
# Proves: the catalog as shipped leaves the gesture off; the one settings line turns it on with a hotkey, and a test run
# still never reads the trackpad; `config check` accepts that line and refuses a bad one; every fixture fires as its
# name says (fire-* once, nofire-* never: a light tap, a swipe, a drag, a press that turns into a drag, one, two, four
# and five fingers, a palm, a press held too long) and none loses a click; 200,000 touch frames grow nothing; the
# fixtures are what tool/trackpad-fixtures.ts writes; `trackpad` with no verb is a usage error.
#
# Run: bash tool/test-trackpad.sh
# shellcheck disable=SC2016 # check() evals its single-quoted condition
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
PASS=0; FAIL=0
check() { if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi; }
unset DICTATION_DEVICES_FILE
FIX="$ROOT/tool/fixtures/trackpad"

# probe FOLDER [FILES...] -> stdout in $W/out, the log in $W/log
probe() {
  local dir="$1"; shift
  mkdir -p "$dir"
  DICTATION_CONFIG_DIR="$dir" DICTATION_STATE_DIR="$dir.state" DICTATION_LOG_PATH="$W/log" "$BIN" --probe-trackpad "$@" >"$W/out" 2>>"$W/log"
}

echo "=== the catalog as shipped: off ==="
probe "$W/catalog"
check 'grep -qx "profile off" "$W/out"'                                                        "no settings: the three-finger click is off"
check '! grep -q "\[trackpad\]" "$W/log"'                                                      "and nothing about the trackpad is logged (nothing was started)"

echo "=== the one settings line, in a test run ==="
: >"$W/log"; mkdir -p "$W/on"
printf 'device = [{ id = "trackpad-three-finger-click", enabled = true, hotkey = "read-aloud" }]\n' >"$W/on/devices.toml"
probe "$W/on"
check 'grep -qx "profile on hotkey read-aloud" "$W/out"'                                       "one line turns it on, pressing the hotkey read-aloud"
check 'grep -q "test run: the trackpad is never read" "$W/log"'                                "a test run never reads the trackpad or makes the mouse tap"
check 'DICTATION_CONFIG_DIR="$W/on" DICTATION_STATE_DIR="$W/on.state" "$BIN" config check >"$W/cc" 2>&1' "config check accepts the line"
mkdir -p "$W/third"; printf 'device = [{ id = "trackpad-three-finger-click", enabled = true, hotkey = "read-aloud", presses = 3 }]\n' >"$W/third/devices.toml"
probe "$W/third"
check 'grep -qx "profile on hotkey read-aloud, press 3" "$W/out"'                              "presses = 3: the gesture is the hotkey's third press"
mkdir -p "$W/toggle"; printf 'device = [{ id = "trackpad-three-finger-click", enabled = true }]\n' >"$W/toggle/devices.toml"
probe "$W/toggle"
check 'grep -qx "profile on dictation action toggle" "$W/out"'                                 "without a hotkey: the catalog's dictation action"

echo "=== bad lines are refused with their reasons ==="
mkdir -p "$W/bad"; printf 'device = [{ id = "trackpad-three-finger-click", enabled = true, vendor = 1 }]\n' >"$W/bad/devices.toml"
check '! DICTATION_CONFIG_DIR="$W/bad" DICTATION_STATE_DIR="$W/bad.state" "$BIN" config check >"$W/cc" 2>&1'  "config check refuses a device id on the trackpad profile"
check 'grep -q "vendor does not apply to the three-finger click" "$W/cc"'                       "with its reason"
mkdir -p "$W/bad2"; printf 'device = [{ id = "dji-mic-mini-2s", enabled = true, hotkey = "x" }]\n' >"$W/bad2/devices.toml"
check '! DICTATION_CONFIG_DIR="$W/bad2" DICTATION_STATE_DIR="$W/bad2.state" "$BIN" config check >"$W/cc" 2>&1' "a device's button cannot press a hotkey (yet)"

echo "=== every fixture fires as its name says ==="
mapfile -t FILES < <(find "$FIX" -name '*.jsonl' | sort)
probe "$W/on" "${FILES[@]}"
n=0
for f in "${FILES[@]}"; do
  name="$(basename "$f" .jsonl)"; base="${name#recorded-}"
  want=0; [[ $base == fire-* ]] && want=1
  line="$(grep -F "$f fires=" "$W/out" || true)"
  check '[[ $line == *" fires=$want "* && $line == *" eaten=0" ]]' "$name: fires=$want, no click lost (${line#"$f "})"
  n=$((n + 1))
done
check '[ "$n" -ge 20 ]'                                                                        "$n fixtures played"
grew="$(sed -n 's/^frames [0-9]* grew_kib \([0-9]*\)$/\1/p' "$W/out")"
check '[ -n "$grew" ] && [ "$grew" -le 64 ]'                                                   "200,000 touch frames grow nothing (${grew:-?} KiB, budget 64: page granularity)"

echo "=== presses = N: one gesture is the hotkey's Nth press, at once ==="
# The trackpad's fire() calls hotkeys::trigger_press; --probe-hotkeys --press drives the same call against a scratch
# entry whose three presses each append their number to a marker (no key is posted: copy_selection is off).
PID_ID="tp-press-$$"
CHORD="ctrl+opt+shift+cmd+f16"  # a chord no test posts
cat > "$W/press.toml" <<EOT
schema = 1
[[hotkey]]
id = "$PID_ID"
keys = "$CHORD"
run = ["/bin/sh", "-c", "echo p1 >> $W/press-marker"]
repeat_run = [["/bin/sh", "-c", "echo p2 >> $W/press-marker"], ["/bin/sh", "-c", "echo p3 >> $W/press-marker"]]
repeat_window_ms = 400
EOT
press() {  # ID:N -> the probe's output in $W/press.out; the marker starts empty
  : >"$W/press-marker"
  DICTATION_LOG_PATH="$W/press.log" "$BIN" --probe-hotkeys --file "$W/press.toml" --run --press "$1" --seconds 1.5 >"$W/press.out" 2>&1 || true
  sleep 0.3
}
press "$PID_ID:3"
check 'grep -qx "press $PID_ID:3 ran" "$W/press.out" && [ "$(tr "\n" " " <"$W/press-marker")" = "p3 " ]' "presses = 3 runs the third press's command alone ($(tr '\n' ' ' <"$W/press-marker"))"
press "$PID_ID:2"
check '[ "$(tr "\n" " " <"$W/press-marker")" = "p2 " ]'                                     "presses = 2 runs the second press's command alone"
press "$PID_ID:1"
check '[ "$(tr "\n" " " <"$W/press-marker")" = "p1 " ]'                                     "presses = 1 is one press of the chord"
press "$PID_ID:4"
check 'grep -qx "press $PID_ID:4 ignored" "$W/press.out" && [ ! -s "$W/press-marker" ]'      "a press the entry has no command for runs nothing"
check 'grep -q "has no command for press 4" "$W/press.log" "$W/press.out" 2>/dev/null'         "and says why"

echo "=== the fixtures are the generator's ==="
check 'bun "$ROOT/tool/trackpad-fixtures.ts" --check >"$W/gen" 2>&1'                           "tool/trackpad-fixtures.ts --check"

echo "=== the CLI ==="
rc=0; "$BIN" trackpad >/dev/null 2>"$W/use" || rc=$?
check '[ "$rc" = 64 ] && grep -q "usage: dictation trackpad" "$W/use"'                        "no verb: usage, exit 64"
rc=0; "$BIN" trackpad record >/dev/null 2>&1 || rc=$?
check '[ "$rc" = 64 ]'                                                                         "record without --out: exit 64"
rc=0; "$BIN" trackpad watch --expect nothing --out "$W/w.jsonl" >/dev/null 2>"$W/use" || rc=$?
check '[ "$rc" = 64 ] && grep -q "press3" "$W/use"'                                            "watch with an unknown case: exit 64, the cases listed"

echo
echo "test-trackpad: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

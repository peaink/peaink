#!/usr/bin/env bash
# test-device-profiles -- the Mac's device-profile adapter (item 474; crates/mac/src/mac/devices.rs) through the shipped
# binary's --probe-devices: the profiles loaded from a scratch settings folder, the HID manager registered as the
# resident does it, and synthetic HID values fed through the same admission and dispatch the IOKit callbacks use.
#
# Hermetic: no real device is ever opened. In a test run the binary never opens a catalogued device (the DJI receiver a
# maintainer's Karabiner may hold), and every device here has a made-up vendor id (0xFFFF), so the registered manager
# matches nothing that exists; "attach" stands in for the matching callback without an IOKit open.
#
# Proves: the catalog as shipped (every profile off) gives no HID manager; the one-line enable turns the DJI profile on,
# and a test run still never opens it; with no enabled profile there is no HID manager; with one, the
# manager costs under 0.5 MiB; one press is one action (the release, a repeat and another usage none), a second press
# the next; another device's identical Volume Up is never bound; a remap applies; 1,000 values grow nothing.
#
# Run: bash tool/test-device-profiles.sh
# shellcheck disable=SC2016,SC2034,SC2094 # check() evals its single-quoted condition (the variables it reads); probe appends to the log it never reads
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

# probe FOLDER (stdin: commands) -> stdout in $W/out, the log in $W/log
probe() {
  mkdir -p "$1"
  DICTATION_CONFIG_DIR="$1" DICTATION_STATE_DIR="$1.state" DICTATION_LOG_PATH="$W/log" "$BIN" --probe-devices >"$W/out" 2>>"$W/log"
}
FAKE='[[device]]
id = "test-pedal"
vendor = 0xFFFF
product = 0xFFFE
page = 0x0C
usage = 0xE9
gesture = "press"
action = "toggle"'
OFF='[[device]]
id = "dji-mic-mini-2s"
enabled = false'

echo "=== the catalog as shipped: off by default ==="
probe "$W/catalog" </dev/null
check 'grep -q "^manager none wanted= " "$W/out"'                                               "no HID manager with no settings at all"
check 'grep -q "no enabled device profile: no HID manager" "$W/log"'                           "the log says no profile is on"
check '! grep -q "test run: catalogued devices are never opened" "$W/log"'                     "(off, not merely skipped as a test run)"

echo "=== the one-line enable, in a test run ==="
: >"$W/log"; mkdir -p "$W/enable"
printf 'device = [{ id = "dji-mic-mini-2s", enabled = true }]\n' >"$W/enable/devices.toml"
probe "$W/enable" </dev/null
check 'grep -q "^manager none wanted= " "$W/out"'                                               "no HID manager: a test run never opens a catalogued device"
check 'grep -q "test run: catalogued devices are never opened" "$W/log"'                       "the one line turned the profile on (the test-run guard is what refuses it)"

echo "=== no enabled profile ==="
printf 'schema = 1\n%s\n' "$OFF" >"$W/none.toml"; mkdir -p "$W/none"; cp "$W/none.toml" "$W/none/devices.toml"
probe "$W/none" </dev/null
check 'grep -q "^manager none wanted= " "$W/out"'                                               "the DJI profile turned off: no HID manager"
check 'grep -q "no enabled device profile: no HID manager" "$W/log"'                           "logged"

echo "=== one profile: the manager and one device's presses ==="
mkdir -p "$W/one"; printf 'schema = 1\n%s\n\n%s\n' "$OFF" "$FAKE" >"$W/one/devices.toml"
probe "$W/one" <<'EOF'
attach 0xFFFF 0xFFFE
value 0xFFFF 0xFFFE 12 233 1
value 0xFFFF 0xFFFE 12 233 1
value 0xFFFF 0xFFFE 12 233 0
value 0xFFFF 0xFFFE 12 234 1
value 0xFFFF 0xFFFE 12 233 1
attach 0x05AC 0x0250
value 0x05AC 0x0250 12 233 1
value 0xFFFF 0xFFFE 12 233 0
many 1000 0xFFFF 0xFFFE 12 233
EOF
mapfile -t L <"$W/out"
check '[[ ${L[0]} == "manager registered wanted=fffe:ffff "* || ${L[0]} == "manager registered wanted=ffff:fffe "* ]]' "a HID manager for the profile's device only (${L[0]})"
grew="$(sed -n 's/.*sync_grew_kib=\([0-9]*\).*/\1/p' <<<"${L[0]}")"
check '[ -n "$grew" ] && [ "$grew" -le 512 ]'                                                  "registering it costs under 0.5 MiB (${grew:-?} KiB)"
check '[ "${L[1]}" = "attach opened" ]'                                                       "the device connects: opened (exclusively, in the resident)"
check '[ "${L[2]}" = "action toggle" ]'                                                       "a press runs toggle"
check '[ "${L[3]}" = none ] && [ "${L[4]}" = none ]'                                          "a repeated down value and the release run nothing"
check '[ "${L[5]}" = none ]'                                                                  "another usage of the device (Volume Down) is not bound"
check '[ "${L[6]}" = "action toggle" ]'                                                       "the next press toggles again (start, then stop)"
check '[ "${L[7]}" = "attach ignored" ] && [ "${L[8]}" = none ]'                              "another device's identical Volume Up is never opened or bound"
actions="$(sed -n 's/^actions \([0-9]*\) grew_kib \([0-9]*\)$/\1/p' <<<"${L[10]:-}")"
grown="$(sed -n 's/^actions \([0-9]*\) grew_kib \([0-9]*\)$/\2/p' <<<"${L[10]:-}")"
check '[ "$actions" = 500 ]'                                                                   "1,000 values (500 presses): 500 actions"
check '[ -n "$grown" ] && [ "$grown" -le 64 ]'                                                "and no growth (${grown:-?} KiB, budget 64: page granularity)"
check 'grep -q "test-pedal (0xFFFF:0xFFFE) connected: opened exclusively; its button runs toggle" "$W/log"' "the open is logged with the action"

echo "=== a remap ==="
mkdir -p "$W/remap/devices.d"; printf 'schema = 1\n%s\n\n%s\n' "$OFF" "$FAKE" >"$W/remap/devices.toml"
printf 'schema = 1\n[[device]]\nid = "test-pedal"\naction = "cancel"\n' >"$W/remap/devices.d/01-mine.toml"
probe "$W/remap" <<'EOF'
attach 0xFFFF 0xFFFE
value 0xFFFF 0xFFFE 12 233 1
EOF
check 'grep -qx "action cancel" "$W/out"'                                                     "a drop-in's action = \"cancel\" remaps the button"

echo "=== a broken file ==="
mkdir -p "$W/bad"; printf 'schema = 1\n[[device]]\nid = "x"\ngesture = "double"\n' >"$W/bad/devices.toml"
probe "$W/bad" </dev/null
check 'grep -q "^manager none" "$W/out" && grep -q "gesture \\\"double\\\" is not known" "$W/log"' "refused with its reason; no device opened"

echo
echo "test-device-profiles: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

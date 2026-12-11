#!/usr/bin/env bash
# test-display-name -- the display name (default brand.toml's display name) on the Mac: its rules, its live reload
# and renaming it in place (the rules are dictation-core's
# display_name, unit-tested there).
#
# WHAT IS UNDER TEST (the shipped binary, scratch folders only; nothing of the live bridge)
#   - `dictation display-name get|set|reset|check`: the default, trimming, the 32-character limit
#     counted in visible characters (CJK, emoji), a control character refused, reset removes the file.
#   - The resident reads a change of the display-name file at once through the switch-file watcher
#     (no poll, no restart): a resident with no tap logs `[name] display name now "…"` after `set`,
#     and a set made before its watcher is armed (held back by DICTATION_TEST_WATCH_ARM_DELAY_MS) is read
#     when it arms.
#   - `--probe-gpt-pill-name` (the pill shows on screen): the name leads the idle strip and the
#     recording header with "ChatGPT" beside it, the menu is headed by it with Rename… under it, the
#     hover hint reads "Click to rename", the rename field (its own process) saves through Return
#     (its test hook types the text; no key is posted anywhere), and a dictation start with the field
#     open closes it unsaved.
# Run: bash tool/test-display-name.sh
# shellcheck disable=SC2016  # check() evals each condition later, so they are single-quoted on purpose
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
# shellcheck source=lib/brand.sh
. "$ROOT/tool/lib/brand.sh"   # BRAND_DISPLAY_NAME: the default display name (brand.toml)
DN="$BRAND_DISPLAY_NAME"
inkwire_bin_resolve "$ROOT" || exit 1
W="$(mktemp -d)"; DP=""
trap '[ -n "$DP" ] && kill "$DP" 2>/dev/null; rm -rf "$W"' EXIT
PASS=0; FAIL=0
check() {  # condition description
  if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi
}
mkdir -p "$W/cfg" "$W/state" "$W/local"
dn() { DICTATION_CONFIG_DIR="$W/cfg" "$BIN" display-name "$@"; }

echo "=== dictation display-name ==="
check '[ "$(dn)" = "$DN" ] && [ ! -e "$W/cfg/display-name" ]'               "no file: the default name"
check '[ "$(dn set "  My Dictation  ")" = "My Dictation" ] && [ "$(cat "$W/cfg/display-name")" = "My Dictation" ]' "set trims and saves"
check '[ "$(dn set "声笔语音输入一二三四五六七八九十一二三四五六七八九十一二三四五六")" = "声笔语音输入一二三四五六七八九十一二三四五六七八九十一二三四五六" ]' "32 CJK characters are allowed"
rc=0; out="$(dn set "声笔语音输入一二三四五六七八九十一二三四五六七八九十一二三四五六七" 2>&1)" || rc=$?
check '[ "$rc" = 2 ] && grep -q "33 characters; a name is at most 32" <<<"$out"'  "33 are refused, with the count"
rc=0; out="$(dn set "$(printf 'bad\tname')" 2>&1)" || rc=$?
check '[ "$rc" = 2 ] && grep -q "control character (U+0009)" <<<"$out"'         "a control character is refused"
check '[ "$(dn check "👩🏽‍💻 Talk")" = "👩🏽‍💻 Talk" ] && [ "$(dn)" != "👩🏽‍💻 Talk" ]' "check validates without saving"
check '[ "$(dn reset)" = "$DN" ] && [ ! -e "$W/cfg/display-name" ]'          "reset restores the default and removes the file"
check '[ "$(dn set "   ")" = "$DN" ]'                                         "whitespace resets to the default"

echo "=== the resident reloads it at once ==="
echo live > "$W/cfg/gpt-dictate"
DICTATION_NO_TAP=1 DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" DICTATION_LOCAL_STATE_DIR="$W/local" \
  DICTATION_LOG_PATH="$W/log" DICTATION_GPT_PILL_STATE="$W/local/pill.json" DICTATION_POLISH_SELECTION="$W/local/sel.json" \
  "$BIN" 2>>"$W/log" </dev/null >/dev/null &
DP=$!
for _ in $(seq 1 50); do grep -q "\[name\] display name \"$DN\"" "$W/log" 2>/dev/null && break; sleep 0.1; done
check 'grep -q "\[name\] display name \"$DN\"" "$W/log"'                     "the resident logs the name at start"
# The name is logged before the config folder's watcher is armed: wait for the watcher too, so this set reaches the
# resident through the watcher itself. (A set made in between used to be lost, which failed this suite under a
# loaded gate on 2026-11-29; the resident now reads the files again once armed, proved by the block below.)
for _ in $(seq 1 50); do grep -q '\[switch\] watching .*display-name' "$W/log" 2>/dev/null && break; sleep 0.1; done
dn set "Renamed Live" >/dev/null
for _ in $(seq 1 30); do grep -q 'display name now "Renamed Live"' "$W/log" 2>/dev/null && break; sleep 0.1; done
check 'grep -q "\[name\] display name now \"Renamed Live\"" "$W/log"'           "a set reaches the running resident within 3 s (the watcher, no restart)"
printf 'x\ny\n' > "$W/cfg/display-name"
for _ in $(seq 1 30); do grep -q 'keeping "Renamed Live"' "$W/log" 2>/dev/null && break; sleep 0.1; done
check 'grep -q "keeping \"Renamed Live\"" "$W/log"'                               "an invalid file keeps the name in force and says why"
kill "$DP" 2>/dev/null || true; wait "$DP" 2>/dev/null || true; DP=""
dn reset >/dev/null

# A set between the resident's start read and the watcher arming raises no event (nothing is watching yet); the
# resident reads the files again once armed. DICTATION_TEST_WATCH_ARM_DELAY_MS holds the arming back 1.5 s so the
# set lands in that window every time (under a loaded gate it did by chance, and the name was never seen).
echo "=== a set made before the watcher is armed is still seen ==="
: > "$W/log2"
DICTATION_NO_TAP=1 DICTATION_TEST_WATCH_ARM_DELAY_MS=1500 DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" DICTATION_LOCAL_STATE_DIR="$W/local" \
  DICTATION_LOG_PATH="$W/log2" DICTATION_GPT_PILL_STATE="$W/local/pill.json" DICTATION_POLISH_SELECTION="$W/local/sel.json" \
  "$BIN" 2>>"$W/log2" </dev/null >/dev/null &
DP=$!
for _ in $(seq 1 50); do grep -q "\[name\] display name \"$DN\"" "$W/log2" 2>/dev/null && break; sleep 0.1; done
dn set "Early Name" >/dev/null
armed_at_set="$(grep -c '\[switch\] watching .*display-name' "$W/log2" || true)"
for _ in $(seq 1 50); do grep -q 'display name now "Early Name"' "$W/log2" 2>/dev/null && break; sleep 0.1; done
check '[ "$armed_at_set" = 0 ] && grep -q "\[name\] display name now \"Early Name\"" "$W/log2"' "a set before the watcher is armed is read when it arms (armed at the set: $armed_at_set)"
kill "$DP" 2>/dev/null || true; wait "$DP" 2>/dev/null || true; DP=""
dn reset >/dev/null

echo "=== the pill (--probe-gpt-pill-name; it shows on screen) ==="
out="$(DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" DICTATION_LOCAL_STATE_DIR="$W/local" DICTATION_LOG_PATH="$W/plog" \
  DICTATION_GPT_PILL_STATE="$W/local/pill.json" DICTATION_POLISH_SELECTION="$W/local/sel.json" \
  "$BIN" --probe-gpt-pill-name --shots "$W/shots" --name "声笔 语音输入" --save "My Speaker" 2>/dev/null)" || true
check 'grep -qF "idle: name \"$DN\"" <<<"$out" && grep -qF "secondary \"ChatGPT\", clickable true, menu [\"$DN\", \"Rename…\"]" <<<"$out"' "the idle strip leads with the name, ChatGPT beside it; the menu is headed by it, Rename… under it"
check 'grep -qF "recording: name \"$DN\"" <<<"$out" && grep -qF "transcribing: name \"$DN\"" <<<"$out"' "the recording and transcribing headers lead with it too"
check 'grep -qF "hover hint: \"Click to rename\"" <<<"$out"'                      "the pointer on the name: Click to rename"
check 'grep -qF "saved by the field: \"My Speaker\" (file Some(\"My Speaker\\n\"))" <<<"$out"' "the rename field saves through Return (its own process)"
check 'grep -qF "a dictation start with the field open: field open after it false (name \"声笔 语音输入\")" <<<"$out"' "a dictation start closes an open field, unsaved"
# Behind a locked screen no window can be captured (found 2026-12-08: every night gate failed here, main's binary
# too), so the capture is checked only while the screen is unlocked; the probe's own lines above still are.
. "$ROOT/tool/lib/live-keys-gate.sh"
if lkg_screen_locked; then echo "  SKIP  the pill and the field were captured: the screen is locked, no window can be captured"
else check '[ -s "$W/shots/n0-1-idle.png" ] && [ -s "$W/shots/n0-3-rename-field.png" ]' "the pill and the field were captured (their own windows)"; fi
check '[ ! -e "$W/cfg/display-name" ]'                                          "the probe leaves the default behind"

echo
echo "RESULT: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

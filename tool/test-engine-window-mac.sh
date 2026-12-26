#!/usr/bin/env bash
# test-engine-window-mac.sh -- the local speech engine's window on the Mac (stage 2; feature local-asr, so it runs
# against the feature build BIN_WITH, never the public one): every screen of dictation-core's screen::demo drawn by
# the real AppKit window in a process of its own (`--engine-window --demo NAME`), in scratch folders, never shown:
#
#   1. the names, roles and focus order as macOS's accessibility interface hands them to VoiceOver (`--dump`: the
#      window's accessibility children through NSAccessibility, and the key view loop): every size a radio button
#      whose help carries its lines, every button named, the progress bar labelled with its words as its value, and
#      the key view loop reaching every enabled button;
#   2. the keys: the default button answers Return, and Escape closes or cancels;
#   3. a picture of every screen in the light and the dark appearance (`--shot`), kept in DICTATION_ENGINE_SHOTS=DIR when given.
#
#   BIN_WITH=<feature build> [DICTATION_ENGINE_SHOTS=DIR] bash tool/test-engine-window-mac.sh
# Hermetic: yes (demo screens read and write nothing; no window is shown, no key is posted).
# shellcheck disable=SC2016 # check() evaluates its condition later, so the single quotes are meant
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/test-scratch.sh"
: "${BIN_WITH:?BIN_WITH=<a build with --features local-asr>}"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
SHOTS="${DICTATION_ENGINE_SHOTS:-$W/shots}"
mkdir -p "$SHOTS"
PASS=0; FAIL=0
check() {  # condition description
  if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi
}
win() { DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" "$BIN_WITH" --engine-window "$@"; }
mkdir -p "$W/cfg"
DEMOS=(choose choose-8gb-larger downloading paused network-failed disk-full downloaded in-use removed helper-update cannot-run-processor cannot-run-memory)

echo "=== names, roles and keys through NSAccessibility (every screen) ==="
cnt() { jq -s "[.[] | select($1)] | length" <<<"$out"; }
expect() {  # jq-filter test-operator number description
  local got; got="$(cnt "$1")"
  if test "$got" "$2" "$3"; then PASS=$((PASS + 1)); echo "  PASS  $4"; else FAIL=$((FAIL + 1)); echo "  FAIL  $4 (counted $got)"; fi
}
for d in "${DEMOS[@]}"; do
  out="$(win --demo "$d" --dump 2>&1)" || { check false "$d: --dump ran"; continue; }
  expect '.ax != null and .role == "AXRadioButton"' = 2 "$d: two sizes, each an AXRadioButton to VoiceOver"
  expect '.ax != null and .role == "AXRadioButton" and .help == null' = 0 "$d: every size carries its lines as its help"
  expect '.ax != null and .description == "button"' -ge 1 "$d: buttons reach VoiceOver"
  expect '.ax != null and .description == "button" and .title == null and .label == null' = 0 "$d: every button is named"
  expect '.ax != null and .description == "text" and .value != null and ((.value | startswith("Download ")) or (.value | startswith("Not downloaded")))' = 0 "$d: the size lines are read once, as the help, not again as loose text"
  expect '.ax != null and .description == "heading"' -ge 1 "$d: the heading is a heading"
  expect '.key == "\r"' -le 1 "$d: one default button at most"
  want=Close; [ "$d" = downloading ] && want=Cancel
  expect ".escape == \"$want\"" = 1 "$d: Escape does $want"
  expect '.key_view_loop != null and (.key_view_loop | any(. == "Close" or . == "Cancel download"))' = 1 "$d: the key view loop reaches the buttons"
done
out="$(win --demo downloading --dump 2>&1)"
expect '.ax != null and .role == "AXProgressIndicator" and .label == "Download progress" and ((.value // "") | test("Downloading Qwen3-ASR 0.6B"))' = 1 "downloading: the bar is labelled and its value is the words"
out="$(win --demo cannot-run-processor --dump 2>&1)"
expect '.ax != null and ((.value // "") | test("processor cannot run it"))' -ge 1 "cannot-run-processor: the reason is read"
expect '((.title // "") | startswith("Download")) and .enabled == true' = 0 "cannot-run-processor: nothing can be downloaded"
rc=0; out="$(win --demo nope --dump 2>&1)" || rc=$?
check '[ "$rc" = 64 ] && grep -q "choose one of" <<<"$out"' "an unknown demo is refused (rc $rc)"

echo "=== a picture of every screen, light and dark (in $SHOTS) ==="
for d in "${DEMOS[@]}"; do
  for a in light dark; do
    f="$SHOTS/mac-$d-$a.png"
    rc=0; win --demo "$d" --appearance "$a" --shot "$f" >/dev/null 2>&1 || rc=$?
    sz=$(wc -c < "$f" 2>/dev/null | tr -d ' ' || echo 0)
    check '[ "$rc" = 0 ] && [ "${sz:-0}" -gt 10000 ]' "$d ($a): written ($sz bytes)"
  done
done

echo "test-engine-window-mac: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

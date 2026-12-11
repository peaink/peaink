#!/usr/bin/env bash
# test-switch-files -- the switch files (snippets-sway, voice-send) apply the moment
# they are written, through the SHIPPED SwitchFileWatcher (--probe-switch-watch).
#
# WHAT IS UNDER TEST
#   They were re-read on a 20 s tick until 2026-09-25, so the documented rollback
#   (`echo off > ~/.config/dictation/snippets-sway`) took up to 20 s. Now vnode sources
#   report each kind of change within the 100 ms coalescing window:
#     - an in-place write (`echo off > FILE`: same inode, the directory untouched)
#     - an atomic replace (write a temp file, rename it over: a NEW inode)
#     - a write to that replaced file (the watcher must have re-armed on the new inode)
#     - a delete, then a re-create
#   and nothing is reported while nothing changes.
#
# Hermetic: a temp directory. ~5 s.
# Run: bash tool/test-switch-files.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

TMP="$(mktemp -d)"
P=""
# shellcheck disable=SC2329  # invoked via `trap cleanup EXIT`; kills only the PID this script started.
cleanup() { [ -n "$P" ] && kill "$P" 2>/dev/null; rm -rf "$TMP"; }
trap cleanup EXIT
PASS=0; FAIL=0

D="$TMP/config"; mkdir -p "$D"
echo live > "$D/snippets-sway"
echo shadow > "$D/voice-send"
"$BIN" --probe-switch-watch 6 "$D/snippets-sway" "$D/voice-send" > "$TMP/out" 2>/dev/null & P=$!
sleep 0.6

n() { wc -l < "$TMP/out" | tr -d ' '; }
step() { # DESCRIPTION -- the step just taken must have produced at least one report
  sleep 0.4
  local now; now="$(n)"
  if [ "$now" -gt "$last" ]; then PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"
  else FAIL=$((FAIL+1)); printf '  FAIL  %s (no report)\n' "$1"; fi
  last="$now"
}

echo "=== switch files apply when written ==="
last="$(n)"
if [ "$last" -eq 0 ]; then PASS=$((PASS+1)); printf '  PASS  nothing reported while nothing changed\n'
else FAIL=$((FAIL+1)); printf '  FAIL  %s report(s) with no change\n' "$last"; fi

echo off > "$D/snippets-sway";                                   step "in-place write (echo off > snippets-sway)"
echo event > "$D/.voice-send.tmp" && mv -f "$D/.voice-send.tmp" "$D/voice-send"; step "atomic replace of voice-send (new inode)"
echo poll > "$D/voice-send";                                    step "in-place write to the REPLACED voice-send (re-armed on the new inode)"
rm -f "$D/snippets-sway";                                        step "delete snippets-sway"
echo shadow > "$D/snippets-sway";                                step "re-create snippets-sway"
echo live > "$D/snippets-sway";                                  step "in-place write to the re-created snippets-sway"

wait "$P" 2>/dev/null; P=""
echo
echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

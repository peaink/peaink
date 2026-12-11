#!/usr/bin/env bash
# test-clipboard-keeper -- a delivery's clipboard save costs the bridge no
# memory, and always leaves the right clipboard behind.
#
# WHAT IS UNDER TEST (`--probe-clipboard-memory`, the shipped keeper)
#   On a private named pasteboard (never the user's clipboard), with an 8K
#   uncompressed image (132,710,400 bytes, pseudo-random so memory compression
#   hides nothing) written by a separate helper process:
#   - delivered: the bridge's footprint after the delivery and at its peak stay
#     within SETTLED_KIB / PEAK_KIB of where it started, and the image reads
#     back byte-identical in another process. Budget fixed before the change
#     (2026-11-21); the save inside the bridge that it replaced measured
#     +260 MB after and +520 MB at peak.
#   - a save with short text on the clipboard takes at most SAVE_MS (best of 5).
#   - bridge-died: the hold dropped without a restore -> the keeper restores.
#   - user-copied: another app copies after our paste -> the newer copy stays.
#   - other-paste: another delivery writes its paste item, then this hold is
#     dropped -> the keeper leaves that item alone (it restores only at its own
#     delivery's changeCount; snippets and hotkey chains run on separate queues).
#   - bridge-killed: the probe SIGKILLs its own process group mid-delivery, as
#     launchd does to a dead job's group -> the keeper, leader of its own
#     process group, restores the image; no keeper warns that it is not.
#   - no keeper outlives the process that started it, and none that finished
#     is left unreaped (a zombie per delivery would pile up in the bridge).
# Why it exists: crates/mac/spec/clipboard-keeper.md.
# Run: bash tool/test-clipboard-keeper.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

SETTLED_KIB="${SETTLED_KIB:-8192}"
PEAK_KIB="${PEAK_KIB:-16384}"
SAVE_MS="${SAVE_MS:-10}"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }
field() { printf '%s\n' "$2" | tr ' ' '\n' | sed -n "s/^$1=//p"; }

echo "=== delivered ==="
rc=0; out="$("$BIN" --probe-clipboard-memory --scenario delivered 2>&1)" || rc=$?
line="$(printf '%s\n' "$out" | grep '^start=' || true)"
if [ -z "$line" ]; then
  fail "the probe printed no footprint line (exit $rc): $(printf '%s' "$out" | tail -1)"
else
  start="$(field start "$line")"; after="$(field delivered "$line")"; peak="$(field peak "$line")"
  if [ $((after - start)) -le "$SETTLED_KIB" ]; then pass "after the delivery: +$((after - start)) KiB <= $SETTLED_KIB KiB"
  else fail "after the delivery: +$((after - start)) KiB > $SETTLED_KIB KiB -- the bridge kept a copy of the clipboard"; fi
  if [ $((peak - start)) -le "$PEAK_KIB" ]; then pass "peak: +$((peak - start)) KiB <= $PEAK_KIB KiB"
  else fail "peak: +$((peak - start)) KiB > $PEAK_KIB KiB -- the bridge read the clipboard itself"; fi
fi
if grep -q '^scenario delivered: clipboard right' <<<"$out"; then pass "the image is back, byte-identical"
else fail "the image did not come back: $(printf '%s\n' "$out" | grep '^scenario' || printf '%s' "$out" | tail -1)"; fi
if grep -q '^\[clipboard-keeper\]' <<<"$out"; then fail "a keeper warned: $(grep -m1 '^\[clipboard-keeper\]' <<<"$out")"
else pass "no keeper warned (each starts outside the bridge's process group)"; fi
z="$(printf '%s\n' "$out" | sed -n 's/^zombie children: //p')"
if [ "$z" = 0 ]; then pass "finished keepers are reaped (no zombie children)"
else fail "zombie children after six keepers: ${z:-no result}"; fi
best="$(printf '%s\n' "$out" | sed -n 's/^text-save-ms best=\([0-9.]*\).*/\1/p')"
if [ -n "$best" ] && awk -v b="$best" -v m="$SAVE_MS" 'BEGIN { exit !(b <= m) }'; then pass "text save: ${best} ms <= ${SAVE_MS} ms (best of 5)"
else fail "text save: ${best:-no result} ms > ${SAVE_MS} ms"; fi

for sc in bridge-died user-copied other-paste; do
  echo "=== $sc ==="
  rc=0; out="$("$BIN" --probe-clipboard-memory --scenario "$sc" 2>&1)" || rc=$?
  if [ "$rc" -eq 0 ] && grep -q "^scenario $sc: clipboard right" <<<"$out"; then
    pass "$(printf '%s\n' "$out" | sed -n "s/^scenario $sc: clipboard right (\(.*\))/the clipboard holds \1/p")"
  else fail "exit $rc: $(printf '%s\n' "$out" | grep '^scenario' || printf '%s' "$out" | tail -1)"; fi
done

echo "=== bridge-killed ==="
# Its own process group, so the SIGKILL of the group takes the probe and its
# children, never this script (bash reports the probe "Killed: 9": expected).
/usr/bin/python3 -I -c 'import os, sys; os.setpgrp(); os.execv(sys.argv[1], sys.argv[1:])' \
  "$BIN" --probe-clipboard-memory --scenario bridge-killed > "$TMP/killed.out" 2>&1 || true
wrote="$(sed -n 's/^wrote \(.*\) pasteboard .*/\1/p' "$TMP/killed.out")"
name="$(sed -n 's/^wrote .* pasteboard \(.*\)$/\1/p' "$TMP/killed.out")"
if [ -z "$name" ]; then
  fail "the probe did not reach the kill: $(tail -1 "$TMP/killed.out")"
else
  now=""
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    now="$("$BIN" --probe-pasteboard-helper hash "$name" 2>/dev/null || true)"
    [ "$now" = "$wrote" ] && break
    sleep 0.3
  done
  if [ "$now" = "$wrote" ]; then pass "the keeper outlived the killed group and put the image back"
  else fail "after the kill the clipboard holds [${now:0:80}], not the image"; fi
  "$BIN" --probe-pasteboard-helper release "$name" >/dev/null 2>&1 || true
fi

echo "=== no keeper left behind ==="
# Only this run's binary's keepers (it starts them from its canonical path): the same suite run at once against
# another binary (another worktree, or inkwire-mac:gate beside inkwire:check in one moon run) has keepers of its own
# that are not ours to count (a false FAIL, 2026-11-29).
canon="$(cd "$(dirname "$BIN")" && pwd -P)/$(basename "$BIN")"
left=""
for _ in 1 2 3 4 5 6 7 8 9 10; do
  left="$(pgrep -f -- "^$canon --clipboard-keeper --pasteboard com.vanjobber.dictation.probe-memory-" || true)"
  [ -z "$left" ] && break
  sleep 0.3
done
if [ -z "$left" ]; then pass "every keeper exited"
else fail "keepers still running: $(printf '%s' "$left" | tr '\n' ' ')"; fi

echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

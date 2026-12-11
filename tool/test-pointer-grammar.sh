#!/usr/bin/env bash
# test-pointer-grammar — prove synergyPointerIsRemote() against crafted logs.
#
# WHY THIS EXISTS
# synergyPointerIsRemote() decides whether a dictated transcript is typed into
# the Linux machine's focused sway window or left on the Mac clipboard. The two errors are
# not symmetric:
#
#   false "local"  -> transcript sits on the Mac clipboard. Operator pastes it.
#   false "remote" -> the operator's SPEECH is typed into whatever sway had
#                     focused, which may be a shell prompt.
#
# So the function fails closed to "local", and every branch of that decision is
# pinned here rather than eyeballed. The third case motivated the whole
# design: Synergy's "leaving screen" and "entering screen" markers do not
# balance (63 vs 59 in the live log on 2026-09-17) because a server restart
# returns the pointer to the Mac WITHOUT narrating it. A reader that knows only
# those two markers latches on "remote" forever, and an earlier self-test built
# on exactly that read silently measured the wrong condition all the way to a
# conclusion.
#
# Run: bash tool/test-pointer-grammar.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
PASS=0; FAIL=0

LEAVE='core       [2026-09-17T08:44:05] - INFO    - leaving screen'
ENTER='core       [2026-09-17T09:10:21] - INFO    - entering screen'
START='core       [2026-09-17T08:40:13] - NOTE    - started server, waiting for clients'
DISCO='core       [2026-09-17T08:20:34] - NOTE    - client "laptop-5d19f4d6" has disconnected'
NOISE='core       [2026-09-17T09:15:21] - INFO    - screen "macos-efc21f4f" grabbed clipboard 0 from "macos-efc21f4f"'
EXITED='service    [2026-09-17T09:16:00] - WARNING - core process exited with code 1'
STOPPING='service    [2026-09-17T09:16:05] - INFO    - stopping core process'

# Synergy >= 3.7 writes synergy.jsonl, and narrates a restart and a disconnect
# through its service instead of 'started server' / 'has disconnected'. Real
# records from the live log, 2026-10-03.
J_LEAVE='{"ts":"2026-10-04T06:41:57.042Z","source":"core","level":"INFO","msg":"[2026-10-03T23:41:57.042] INFO: leaving screen"}'
J_ENTER='{"ts":"2026-10-04T06:41:57.509Z","source":"core","level":"INFO","msg":"[2026-10-03T23:41:57.508] INFO: entering screen"}'
J_IPC='{"ts":"2026-10-04T06:42:58.613Z","source":"service","level":"INFO","msg":"core ipc connected"}'
J_NONE='{"ts":"2026-10-04T06:49:39.133Z","source":"service","level":"INFO","msg":"core connected clients: none"}'
J_SOME='{"ts":"2026-10-04T06:49:50.265Z","source":"service","level":"INFO","msg":"core connected clients: laptop-5d19f4d6"}'
J_LISTEN='{"ts":"2026-10-04T06:49:39.132Z","source":"service","level":"INFO","msg":"core connection state: Listening"}'

check() {
  local name="$1" expect="$2" file="$3"
  local got
  got="$(DICTATION_SYNERGY_LOG="$file" "$BIN" --probe-pointer 2>/dev/null)"
  if [ "$expect" = "$got" ]; then
    PASS=$((PASS+1)); printf '  PASS  %-46s -> %s\n' "$name" "$got"
  else
    FAIL=$((FAIL+1)); printf '  FAIL  %-46s expected=%s got=%s\n' "$name" "$expect" "$got"
  fi
}

echo "=== synergyPointerIsRemote() grammar ==="

printf '%s\n' "$ENTER" "$LEAVE"                 > "$TMP/a"; check "last marker is 'leaving'"            remote "$TMP/a"
printf '%s\n' "$LEAVE" "$ENTER"                 > "$TMP/b"; check "last marker is 'entering'"           local  "$TMP/b"
printf '%s\n' "$LEAVE" "$START"                 > "$TMP/c"; check "crash while remote: restart resets"  local  "$TMP/c"
printf '%s\n' "$LEAVE" "$DISCO"                 > "$TMP/d"; check "client disconnect while remote"      local  "$TMP/d"
printf '%s\n' "$LEAVE" "$NOISE" "$NOISE"        > "$TMP/e"; check "clipboard noise does not reset"      remote "$TMP/e"
printf '%s\n' "$ENTER" "$LEAVE" "$ENTER" "$LEAVE" > "$TMP/f"; check "newest of several wins"            remote "$TMP/f"
printf '%s\n' "$NOISE"                          > "$TMP/g"; check "no marker at all -> fail closed"     local  "$TMP/g"
: >                                               "$TMP/h"; check "empty log -> fail closed"            local  "$TMP/h"
check "missing log -> fail closed" local "$TMP/does-not-exist"

# A core that dies while the pointer is remote forwards nothing: without these
# markers the last line stayed 'leaving screen' through a bind-failure loop.
printf '%s\n' "$LEAVE" "$EXITED"               > "$TMP/k"; check "core exited while remote -> local"      local  "$TMP/k"
printf '%s\n' "$LEAVE" "$STOPPING"             > "$TMP/l"; check "core stopping while remote -> local"    local  "$TMP/l"
printf '%s\n' "$EXITED" "$LEAVE"               > "$TMP/m"; check "leaving after a core restart -> remote" remote "$TMP/m"

# Synergy 3.7 JSONL. The disconnect case is the dangerous one: 3.7 logs no
# 'has disconnected', so without its own marker a client dropping while the
# pointer is remote would leave 'leaving screen' newest -- a false "remote".
printf '%s\n' "$J_ENTER" "$J_LEAVE"             > "$TMP/n"; check "3.7 jsonl: leaving -> remote"             remote "$TMP/n"
printf '%s\n' "$J_LEAVE" "$J_ENTER"             > "$TMP/o"; check "3.7 jsonl: entering -> local"             local  "$TMP/o"
printf '%s\n' "$J_LEAVE" "$J_LISTEN" "$J_NONE"  > "$TMP/p"; check "3.7 client drop while remote -> local"    local  "$TMP/p"
printf '%s\n' "$J_LEAVE" "$J_IPC"               > "$TMP/q"; check "3.7 core restart while remote -> local"   local  "$TMP/q"
printf '%s\n' "$J_NONE" "$J_SOME" "$J_LEAVE"    > "$TMP/r"; check "3.7 reconnect then leaving -> remote"     remote "$TMP/r"
printf '%s\n' "$J_LEAVE" "$J_SOME"              > "$TMP/s"; check "3.7 'clients: <name>' does not reset"     remote "$TMP/s"

# A 'leaving' older than the 256 KB tail window is invisible. That is a
# deliberate consequence of the bounded read, and it fails the SAFE way.
{ printf '%s\n' "$LEAVE"
  awk -v n=4000 -v s="$NOISE" 'BEGIN { for (i = 0; i < n; i++) print s }'
} > "$TMP/i"
check "marker beyond 256KB tail -> fail closed" local "$TMP/i"

# Partial first line from the tail cut must not crash or false-positive.
{ printf 'ING    - leaving scre'; printf '\n%s\n' "$ENTER"; } > "$TMP/j"
check "truncated leading line is inert" local "$TMP/j"

echo
echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

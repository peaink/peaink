#!/usr/bin/env bash
# test-pointer-watch -- prove the incremental Synergy log watcher.
#
# WHAT IS UNDER TEST
# SynergyLogWatcher, via `dictation --probe-pointer-watch`, tailing a FIXTURE log
# (DICTATION_SYNERGY_LOG) that this script appends to while it runs. The snippet
# recognizer buffers keys only while this watcher says "remote", so its errors
# matter in both directions: a missed 'leaving screen' makes the mirror deaf, a
# missed 'entering screen' keeps it listening on the Mac.
#
# Covers: initial state from the existing tail, leaving -> remote, noise
# ignored, 'started server' reported AND resetting to local (a restart returns
# the pointer unannounced), and log rotation (the file replaced by a new inode)
# picked up from the directory watch -- then a marker APPENDED to the new file,
# which only a watcher tailing the new inode can report. (Ending the rotation on
# "local" alone proved nothing: the fail-closed reopen prints the same line.)
# Then Synergy 3.7's service-narrated markers: a client drop while remote, and
# a core restart reported as a server start.
# The backstop is 60 s, far past this test, so nothing here rides on it.
#
# Hermetic: a temp file, no Synergy, no other machine. ~9 s.
# Run: bash tool/test-pointer-watch.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

TMP="$(mktemp -d)"
WATCH_PID=""
# shellcheck disable=SC2329  # invoked via `trap cleanup EXIT`; kills only the PID this script started.
cleanup() { [ -n "$WATCH_PID" ] && kill "$WATCH_PID" 2>/dev/null; rm -rf "$TMP"; }
trap cleanup EXIT

LOG="$TMP/synergy.log"
LEAVE='core       [2026-09-25T10:00:01] - INFO    - leaving screen'
ENTER='core       [2026-09-25T10:00:00] - INFO    - entering screen'
START='core       [2026-09-25T10:00:03] - NOTE    - started server, waiting for clients'
NOISE='core       [2026-09-25T10:00:02] - INFO    - screen "macos-efc21f4f" grabbed clipboard 0 from "macos-efc21f4f"'
# Synergy >= 3.7 (synergy.jsonl): its service narrates a client drop and a core
# restart; real records from the live log, 2026-10-03.
J_NONE='{"ts":"2026-10-04T06:49:39.133Z","source":"service","level":"INFO","msg":"core connected clients: none"}'
J_IPC='{"ts":"2026-10-04T06:42:58.613Z","source":"service","level":"INFO","msg":"core ipc connected"}'

printf '%s\n' "$ENTER" > "$LOG"
DICTATION_SYNERGY_LOG="$LOG" "$BIN" --probe-pointer-watch 9 > "$TMP/out" 2>/dev/null &
WATCH_PID=$!
sleep 0.8
printf '%s\n' "$LEAVE" >> "$LOG";  sleep 0.6
printf '%s\n' "$NOISE" >> "$LOG";  sleep 0.6
printf '%s\n' "$START" >> "$LOG";  sleep 0.6
printf '%s\n' "$LEAVE" >> "$LOG";  sleep 0.6
# Rotation: a NEW file (new inode) at the same path, ending local...
mv "$LOG" "$LOG.1"; printf '%s\n' "$ENTER" > "$LOG";  sleep 0.8
# ...and then written to: only a watcher tailing the NEW inode sees this.
printf '%s\n' "$LEAVE" >> "$LOG";  sleep 0.6
# Synergy 3.7: a client drop while remote resets to local, and a core restart
# is reported as a server start (the tap re-insert) as well as resetting.
printf '%s\n' "$J_NONE" >> "$LOG"; sleep 0.6
printf '%s\n' "$LEAVE" >> "$LOG";  sleep 0.6
printf '%s\n' "$J_IPC" >> "$LOG"
wait "$WATCH_PID" 2>/dev/null; WATCH_PID=""

cat > "$TMP/want" <<'EOF'
pointer local
pointer remote
server-started
pointer local
pointer remote
pointer local
pointer remote
pointer local
pointer remote
server-started
pointer local
EOF

echo "=== SynergyLogWatcher (incremental tail) ==="
if diff -u "$TMP/want" "$TMP/out" > "$TMP/diff"; then
  echo "  PASS  initial, leaving, noise ignored, started-server reset, leaving, rotation, tailing the rotated file, 3.7 client drop and core restart"
  echo
  echo "=== RESULT: 1 passed, 0 failed ==="
  exit 0
fi
echo "  FAIL  watcher event sequence"; sed 's/^/        /' "$TMP/diff"
echo
echo "=== RESULT: 0 passed, 1 failed ==="
exit 1

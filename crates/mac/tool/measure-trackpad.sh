#!/usr/bin/env bash
# measure-trackpad.sh -- what the trackpad's three-finger click costs the resident (the owner's "Memory first" rule):
# two scratch residents of one binary side by side, A with the profile off (the default) and B with it on, for the
# same minutes, so the trackpad use they see is the same. Footprint from the kernel's own accounting
# (`--probe-footprint PID`, read from outside) at the start and every minute; CPU and wakeups from each resident's
# own heartbeat line. Run it while the trackpad is idle for the idle figure, and while it is in normal use (touch
# frames arrive every few milliseconds then) for the busy figure.
#
#   bash crates/mac/tool/measure-trackpad.sh [--minutes 4] BIN
#
# B reads the real trackpad (MultitouchSupport) but its mouse tap only listens (DICTATION_TRACKPAD_LISTEN_ONLY=1, a
# measurement knob): no click is held, posted again or run, so the person using the Mac is never affected; a gesture
# B would have run is only logged, which also counts false gestures during normal use. Both run with
# DICTATION_NO_TAP=1 (no keyboard tap) and every folder in a temporary one; nothing of the live bridge is read or
# written; each is stopped by its PID (never pkill).
set -euo pipefail

MINUTES=4; BIN=""
while [ $# -gt 0 ]; do
  case "$1" in
    --minutes) MINUTES="$2"; shift ;;
    *) BIN="$1" ;;
  esac
  shift
done
[ -x "$BIN" ] || { echo "usage: measure-trackpad.sh [--minutes N] BIN" >&2; exit 64; }
SCR="$(mktemp -d -t inkwire-trackpad)"
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; done; rm -rf "$SCR"; }
trap cleanup EXIT

start() {  # name, devices.toml text or ""
  local d="$SCR/$1"
  mkdir -p "$d/config" "$d/state" "$d/local"
  [ -n "$2" ] && printf '%s\n' "$2" > "$d/config/devices.toml"
  DICTATION_CONFIG_DIR="$d/config" DICTATION_STATE_DIR="$d/state" DICTATION_LOG_PATH="$d/log" DICTATION_LOCAL_STATE_DIR="$d/local" \
    DICTATION_NO_TAP=1 DICTATION_TRACKPAD_LISTEN_ONLY=1 "$BIN" >/dev/null 2>>"$d/log" &
  PIDS+=("$!")
}

fp() {  # pid -> "footprint_kib peak_kib"
  local line
  line="$("$BIN" --probe-footprint "$1")" || { echo "? ?"; return; }
  printf '%s %s\n' "$(sed -n 's/.*phys_footprint \([0-9]*\) KiB.*/\1/p' <<<"$line")" "$(sed -n 's/.*peak \([0-9]*\) KiB.*/\1/p' <<<"$line")"
}

start off ""
start on 'device = [{ id = "trackpad-three-finger-click", enabled = true, hotkey = "measurement" }]'
reading() {  # label
  local a b
  a="$(fp "${PIDS[0]}")"; b="$(fp "${PIDS[1]}")"
  printf '{"reading":"%s","off_kib":%s,"off_peak_kib":%s,"on_kib":%s,"on_peak_kib":%s}\n' "$1" ${a% *} ${a#* } ${b% *} ${b#* }
}
sleep 5
for p in "${PIDS[@]}"; do kill -0 "$p" 2>/dev/null || { echo "a resident exited: $(tail -5 "$SCR"/*/log)" >&2; exit 1; }; done
reading fresh-5s
for m in $(seq 1 "$MINUTES"); do
  sleep 60
  reading "${m}m"
done
for n in off on; do
  echo "--- $n: heartbeats ---"
  grep -o 'heartbeat footprint=[^ ]* .*cpu=[^ ]* wakeups=[^ ]*' "$SCR/$n/log" | sed 's/heartbeat //; s/ gfx=.*cpu=/ cpu=/' || true
done
echo "--- on: trackpad lines ---"
grep '\[trackpad\]' "$SCR/on/log" | sed 's/^.*\[trackpad\]/[trackpad]/' | sort | uniq -c | sort -rn | head -20 || true

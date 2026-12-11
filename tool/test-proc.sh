#!/usr/bin/env bash
# test-proc -- the in-process process table (--probe-proc) gives the same answer
# as `pgrep -x`, which the bridge spawned about 21,600 times a day until
# 2026-09-25 to ask "is synergy-core / Typeless / BetterTouchTool running".
#
# WHAT IS UNDER TEST
#   - Same pid set as `pgrep -x NAME` for the three names the bridge asks about
#     (synergy-core, Typeless, BetterTouchTool), and for processes of root
#     (configd), of another user (WindowServer runs as _windowserver) and of this
#     user: the lookup must not silently skip processes it cannot fully read.
#     (Not launchd: macOS pgrep silently never lists pid 1, which the table does.
#     And pgrep matches argv[0], the table the executable's file name; they differ
#     only for symlinked or argv-rewriting executables -- none of the three.)
#   - A long name is never taken for its 15-byte prefix (the kernel's short name
#     is cut there; BTT's AppleScript helper once passed for BTT itself).
#   - A start time for every one of them, including root's and the other user's
#     (read with sysctl, not the same-user-only BSDINFO flavour); any
#     `start unknown` fails.
#   - `newest` is the most recently started of several same-name processes (two
#     `sleep`s started 300 ms apart), the one whose event tap sits at the head.
#   - An absent name gives an empty list and `newest none`; no name is a usage error.
#
# The process table changes under us (other `sleep`s come and go), so a set
# comparison is retried a few times before it counts as a failure.
# Run: bash tool/test-proc.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

PASS=0; FAIL=0
pass() { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
fail() { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; [ -n "${2:-}" ] && printf '%s\n' "$2" | sed 's/^/        /'; }

probe_pids() { "$BIN" --probe-proc "$1" 2>/dev/null | awk '$1 == "pid" { print $2 }' | sort -n; }
pgrep_pids() { pgrep -x "$1" | sort -n || true; }

same_as_pgrep() { # NAME -- the two pid sets match (retried: the table moves)
  local a b
  for _ in 1 2 3 4 5; do
    a="$(probe_pids "$1")"; b="$(pgrep_pids "$1")"
    [ "$a" = "$b" ] && return 0
    sleep 0.2
  done
  printf 'probe: %s\npgrep: %s\n' "$(tr '\n' ' ' <<< "$a")" "$(tr '\n' ' ' <<< "$b")"
  return 1
}

TMP_PROC="$(mktemp -d)"
L=""
# Two sleeps 300 ms apart: the second is the newest "sleep" we started.
sleep 30 & S1=$!
sleep 0.3
sleep 30 & S2=$!
trap 'kill "$S1" "$S2" ${L:+"$L"} 2>/dev/null; rm -rf "$TMP_PROC"' EXIT
sleep 0.2

echo "=== process table vs pgrep -x ==="
# The three the bridge asks about (equal-and-empty where one is not running), then
# a root process, another user's and this user's -- all long-lived, so the sets
# hold still. NOT `sleep`: under `moon run :check` the other suites start and end
# sleeps constantly, and a full-set comparison flaked (2026-09-25); the two sleeps
# this script started are checked by pid below instead.
for name in synergy-core Typeless BetterTouchTool configd WindowServer Dock; do
  if out="$(same_as_pgrep "$name")"; then pass "$name: same pids as pgrep -x"
  else fail "$name: pid sets differ" "$out"; fi
done
# Every listed process carries a start time -- the tap-order rule compares them,
# and a root process (configd) or another user's (WindowServer) is exactly where
# a same-user-only read would come back empty.
unknown=""
for name in synergy-core Typeless BetterTouchTool configd WindowServer Dock; do
  u="$("$BIN" --probe-proc "$name" 2>/dev/null | awk -v n="$name" '$1 == "pid" && $6 == "unknown" { print n, $2 }')"
  [ -n "$u" ] && unknown="$unknown$u"$'\n'
done
if [ -z "$unknown" ]; then pass "every listed process has a start time (root, other-user and own)"
else fail "start unknown for" "$unknown"; fi
ours="$(probe_pids sleep)"
if grep -qx "$S1" <<< "$ours" && grep -qx "$S2" <<< "$ours"; then pass "sleep: both sleeps this test started are listed"
else fail "sleep: ours ($S1, $S2) not both listed" "$ours"; fi

ws="$("$BIN" --probe-proc WindowServer 2>/dev/null)"
ws_uid="$(awk '$1 == "pid" { u = $4 } END { print u }' <<< "$ws")"
if [ -n "$ws_uid" ] && [ "$ws_uid" != 0 ] && [ "$ws_uid" != "$(id -u)" ] && [[ "$ws" != *"start unknown"* ]]; then
  pass "another user's process (WindowServer, uid $ws_uid) is listed WITH a start time"
else
  fail "WindowServer not listed as another user's process with a start time" "$ws"
fi

# `newest` comes from a second scan after the listing, so a `sleep` another suite
# starts or ends between the two can disagree for one run: retried like the sets.
newest_ok() {
  sl="$("$BIN" --probe-proc sleep 2>/dev/null)"
  newest="$(awk '$1 == "newest" { print $2 }' <<< "$sl")"
  max_start_pid="$(awk '$1 == "pid" && $6 != "unknown" { print $6, $2 }' <<< "$sl" | sort -n | awk 'END { print $2 }')"
  awk -v p="$S2" '$1 == "pid" && $2 == p { f = 1 } END { exit !f }' <<< "$sl" \
    && [ -n "$newest" ] && [ "$newest" = "$max_start_pid" ] && [ "$newest" != "$S1" ]
}
ok=1
for _ in 1 2 3; do newest_ok && { ok=0; break; }; sleep 0.2; done
if [ "$ok" -eq 0 ]; then
  pass "newest 'sleep' is the latest-started one (pid $newest), not the older one we started first"
else
  fail "newest is wrong (newest=$newest latest-start=$max_start_pid ours=$S1,$S2)" "$sl"
fi

# The kernel's short name is cut at 15 bytes: BetterTouchTool's helper
# "BetterTouchToolAppleScriptRunner3" read back as exactly "BetterTouchTool" and
# was taken for BTT itself. Reproduce with a copy of this binary under a long name,
# running a harmless probe (it tails a temp file; no taps, no DB).
LONG="$TMP_PROC/tlw-longprocname-helper"
cp "$BIN" "$LONG"
: > "$TMP_PROC/log"
DICTATION_SYNERGY_LOG="$TMP_PROC/log" "$LONG" --probe-pointer-watch 20 >/dev/null 2>&1 & L=$!
sleep 0.5
cut15="$("$BIN" --probe-proc tlw-longprocnam 2>/dev/null)"
full="$("$BIN" --probe-proc tlw-longprocname-helper 2>/dev/null)"
kill "$L" 2>/dev/null
if [ "$cut15" = "newest none" ] && [ "$(awk '$1 == "newest" { print $2 }' <<< "$full")" = "$L" ]; then
  pass "a 23-byte name is not taken for its 15-byte prefix, and is found by its full name"
else
  fail "15-byte cut collision (prefix query: $(tr '\n' ' ' <<< "$cut15"); full: $(tr '\n' ' ' <<< "$full"); pid $L)"
fi

# Lifecycle events (ProcessLifecycleWatcher): the tap-order check now runs when a
# watched process exits or starts, not on a 20 s poll. A copy of this binary as
# "tlw-lifecycle" runs 1.5 s, exits (a kernel exit source must report it), a second
# copy starts 1.5 s later (the post-exit rescan must report it) and exits in turn.
# The 12 s window leaves ~7 s of slack after the second exit: with 7 s and a 2.5 s second run it flaked
# under the parallel moon gate (a freshly copied binary starts slowly while every project runs, #89).
LC="$TMP_PROC/tlw-lifecycle"
cp "$BIN" "$LC"
DICTATION_SYNERGY_LOG="$TMP_PROC/log" "$LC" --probe-pointer-watch 1.5 >/dev/null 2>&1 & A=$!
sleep 0.3
"$BIN" --probe-proc-events 12 tlw-lifecycle > "$TMP_PROC/events" 2>/dev/null & E=$!
sleep 2.8
DICTATION_SYNERGY_LOG="$TMP_PROC/log" "$LC" --probe-pointer-watch 1.5 >/dev/null 2>&1 & B=$!
wait "$E" 2>/dev/null
ev="$(cat "$TMP_PROC/events")"
if grep -q "armed tlw-lifecycle newest=$A" <<< "$ev" \
   && grep -q "tlw-lifecycle exited (pid $A)" <<< "$ev" \
   && grep -q "tlw-lifecycle started (pid $B)" <<< "$ev" \
   && grep -q "tlw-lifecycle exited (pid $B)" <<< "$ev"; then
  pass "lifecycle: exit reported by the kernel source, the relaunch found by the post-exit rescan, its exit reported too"
else
  fail "lifecycle events wrong (first pid $A, second pid $B)" "$ev"
fi

none="$("$BIN" --probe-proc no-such-process-x 2>/dev/null)"
if [ "$none" = "newest none" ]; then pass "absent name: empty list, newest none"
else fail "absent name printed something" "$none"; fi

rc=0; "$BIN" --probe-proc >/dev/null 2>&1 || rc=$?
if [ "$rc" -eq 2 ]; then pass "no name: usage error (exit 2)"; else fail "no name: exit $rc, expected 2"; fi

echo
echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

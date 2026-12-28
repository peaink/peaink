#!/usr/bin/env bash
# test-clipboard-lock -- no two gate suites use this Mac's one clipboard at the same time (tool/lib/clipboard-lock.sh).
#
# WHAT IS UNDER TEST
#   1. The lock: two suites' sections, started together, never overlap, and one did wait for the other; the control,
#      the same sections without the lock, does overlap, so the check can fail. A section that cannot get the clipboard
#      in time is refused with the reason and holds nothing. A SIGKILLed holder leaves it free; a program it started
#      inside the section keeps it until that program is gone.
#   2. The suites: every gate suite that reads or writes the general clipboard does so between clip_lock and
#      clip_unlock, and no other suite touches it.
# Reads and writes no clipboard, posts nothing, and uses a lock file of its own, never the Mac's.
#
# Run: bash tool/test-clipboard-lock.sh
#      bash tool/test-clipboard-lock.sh --log FILE   the CLIPBOARD records of a finished gate run (tool/gate prints the
#                                                    log's path): each section's times; exit 1 when two overlap, 2 when none
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Records on stdin, anywhere in a line (moon prefixes the task). Prints them in order; exit 1 = two overlap, 2 = none.
overlaps() {
  sed -nE 's/^.*CLIPBOARD ([a-z-]+) ([0-9]+) ([0-9]+) waited ([0-9]+)$/\2 \3 \1 \4/p' | sort -n | awk '
    { n++; bad = (n > 1 && $1 < last) ? "  OVERLAPS the one before" : ""; if (bad) hit = 1
      if (n == 1) t0 = $1
      printf "%-20s %8.3f to %8.3f s, waited %d ms%s\n", $3, ($1 - t0) / 1000, ($2 - t0) / 1000, $4, bad
      if ($2 > last) last = $2 }
    END { exit n == 0 ? 2 : hit }'
}
if [ "${1:-}" = --log ]; then overlaps < "${2:?usage: test-clipboard-lock.sh --log FILE}"; exit $?; fi

PASS=0; FAIL=0
pass() { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
fail() { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }
WORK="$(mktemp -d "${TMPDIR:-/tmp}/inkwire-clipboard-lock.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
unset DICTATION_CLIPBOARD_LOCK_WAIT_S
export DICTATION_CLIPBOARD_LOCK="$WORK/clipboard.lock"   # never the Mac's real lock
. "$ROOT/tool/lib/clipboard-lock.sh"

echo "=== one section at a time ==="
# ROOT NAME MODE FOLDER: five sections of 0.1 s with 0.02 s between them, as a suite of its own; their records on stdout.
cat > "$WORK/sections.sh" <<'S'
. "$1/tool/lib/clipboard-lock.sh"
: > "$4/ready-$2"   # both start together, however late a loaded Mac starts either
for _ in $(seq 1 1000); do [ -e "$4/ready-suite-a" ] && [ -e "$4/ready-suite-b" ] && break; sleep 0.02; done
for _ in 1 2 3 4 5; do
  if [ "$3" = locked ]; then clip_lock "$2" || { echo "$CLIP_LOCK_WHY"; exit 1; }
  else CLIP_LOCK_HELD="$2"; CLIP_LOCK_START="$(/usr/bin/perl -MTime::HiRes=time -e 'printf "%d", time * 1000') 0"; fi
  sleep 0.1
  clip_unlock
  sleep 0.02
done
S
together() { # together MODE: two suites at once
  local p1 p2 rc=0
  rm -f "$WORK"/ready-suite-a "$WORK"/ready-suite-b
  bash "$WORK/sections.sh" "$ROOT" suite-a "$1" "$WORK" > "$WORK/$1-a" & p1=$!
  bash "$WORK/sections.sh" "$ROOT" suite-b "$1" "$WORK" > "$WORK/$1-b" & p2=$!
  wait "$p1" || rc=1
  wait "$p2" || rc=1
  cat "$WORK/$1-a" "$WORK/$1-b" > "$WORK/$1"
  return "$rc"
}
if together locked && [ "$(grep -c CLIPBOARD "$WORK/locked")" = 10 ] && overlaps < "$WORK/locked" > "$WORK/locked.out"; then
  pass "two suites, five sections each, started together: no two overlap"
else fail "sections under the lock: $(cat "$WORK/locked" "$WORK/locked.out")"; fi
waited="$(sed -nE 's/.*waited ([0-9]+)$/\1/p' "$WORK/locked" | sort -n | tail -1)"
if [ "${waited:-0}" -ge 20 ]; then pass "they did meet: one waited $waited ms for the other"; else fail "no section waited (most: ${waited:-none} ms), so nothing was proven"; fi
rc=0; together open; overlaps < "$WORK/open" > "$WORK/open.out" || rc=$?
if [ "$rc" = 1 ]; then pass "the control without the lock overlaps, so the check above can fail"; else fail "the control did not overlap (exit $rc): $(cat "$WORK/open.out")"; fi
rc=0; echo "no record here" | overlaps || rc=$?
if [ "$rc" = 2 ]; then pass "a log with no section is not read as a pass"; else fail "an empty log exits $rc"; fi

echo "=== not free, killed, still in use ==="
holder() { # holder [apart]: a suite that takes the clipboard and starts a program that runs on. Back once both are there
  # (never sooner: killed before its program started, the suite would leave nothing behind). Sets HOLDER and CHILD.
  rm -f "$WORK/child"
  if [ "${1:-}" = apart ]; then   # the program does not inherit the lock: only the suite itself holds it
    bash -c '. "$1/tool/lib/clipboard-lock.sh"; clip_lock holder && { sleep 60 6>&- & echo $! > "$2/child.new"; mv "$2/child.new" "$2/child"; wait; }' _ "$ROOT" "$WORK" &
  else                            # it does, as a probe does
    bash -c '. "$1/tool/lib/clipboard-lock.sh"; clip_lock holder && { sleep 60 & echo $! > "$2/child.new"; mv "$2/child.new" "$2/child"; wait; }' _ "$ROOT" "$WORK" &
  fi
  HOLDER=$!; CHILD=""
  for _ in $(seq 1 200); do [ -e "$WORK/child" ] && { CHILD="$(cat "$WORK/child")"; return 0; }; sleep 0.05; done
  fail "the holder never took the lock"
}
holder apart
if DICTATION_CLIPBOARD_LOCK_WAIT_S=1 clip_lock late; then fail "taken while another suite holds it"; clip_unlock
elif [[ "$CLIP_LOCK_WHY" == *"not free within 1 s"* ]] && [ -z "$CLIP_LOCK_HELD" ] && [ -z "$(clip_unlock)" ]; then pass "not free in time: refused with the reason, nothing held, no record"
else fail "refusal: why='$CLIP_LOCK_WHY' held='$CLIP_LOCK_HELD'"; fi
kill -9 "$HOLDER"; wait "$HOLDER" 2>/dev/null
if DICTATION_CLIPBOARD_LOCK_WAIT_S=20 clip_lock after-kill; then pass "a SIGKILLed holder leaves the clipboard free"; clip_unlock > /dev/null; else fail "after a SIGKILL: $CLIP_LOCK_WHY"; fi
kill "$CHILD" 2>/dev/null
holder
kill -9 "$HOLDER"; wait "$HOLDER" 2>/dev/null
if DICTATION_CLIPBOARD_LOCK_WAIT_S=1 clip_lock during-child; then fail "taken while a program the killed suite started still has it"; clip_unlock > /dev/null
elif kill -0 "$CHILD" 2>/dev/null; then pass "a program the killed suite started in its section keeps the clipboard"
else fail "the program was gone before the check"; fi
kill "$CHILD" 2>/dev/null
if DICTATION_CLIPBOARD_LOCK_WAIT_S=20 clip_lock after-child; then pass "  ... until it is gone"; clip_unlock > /dev/null; else fail "after the program ended: $CLIP_LOCK_WHY"; fi

echo "=== the gate suites use the clipboard only inside a section ==="
# What reaches the general clipboard from a suite: pbpaste and pbcopy, the search run that pastes, the panel run that
# pastes (its clip-restore line), the paste_output press (O), the binary's probes on the real clipboard.
USES='pbpaste|pbcopy|^run_search |echo clip-restore|press 31 |mac-deliver.*--post|pasteboard-helper"? (un)?stash|set the clipboard'
# Not on this Mac's clipboard in a gate: the live terminals' snippet test (by hand only), the Windows panel's suite
# (Wine, on a Linux host), this file.
APART=" test-end-to-end-mac-snippet.sh test-keyterm-panel-windows.sh test-clipboard-lock.sh "
outside() { # outside FILE: its clipboard lines that are not between clip_lock (or clip_section) and clip_unlock
  awk -v uses="$USES" '
    /^[[:space:]]*#/ || /^clip_section\(\)/ { next }
    /(^|[[:space:]])(clip_lock [a-z]|clip_section([[:space:]]|$))/ { held = 1; next }
    /(^|[[:space:]])clip_unlock([[:space:]]|$)/ { held = 0; next }
    { line = $0; sub(/[[:space:]]# .*$/, "", line) }
    line ~ uses && !held { print FNR ": " $0 }' "$1"
}
found="" users=""
for f in "$ROOT"/tool/test-*.sh "$ROOT"/crates/mac/tool/gate.sh; do
  n="$(basename "$f")"
  [[ "$APART" == *" $n "* ]] && continue
  if grep -Ev '^[[:space:]]*#' "$f" | grep -E 'pbpaste|pbcopy' > /dev/null; then users="$users $n"; fi
  o="$(outside "$f")"; [ -z "$o" ] || found="$found $n:$o"
done
if [ -z "$found" ]; then pass "no suite touches the general clipboard outside a section"; else fail "outside a section:$found"; fi
if [ "$users" = " test-hotkeys.sh test-keyterm-panel.sh" ]; then pass "the two that use it:$users"; else fail "the suites that use the clipboard changed:${users:- none}"; fi
for n in test-hotkeys.sh test-keyterm-panel.sh; do
  sed -E 's/clip_lock [a-z-]+/true/; s/^([[:space:]]*)clip_section$/\1true/' "$ROOT/tool/$n" > "$WORK/$n"
  if [ -n "$(outside "$WORK/$n")" ]; then pass "$n with its lock taken out is caught"; else fail "$n without its lock was not caught"; fi
done

echo
echo "test-clipboard-lock: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

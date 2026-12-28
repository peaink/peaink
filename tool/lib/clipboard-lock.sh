# shellcheck shell=bash
# shellcheck disable=SC2034  # CLIP_LOCK_WHY is read by the suites that source this
# clipboard-lock.sh -- one test at a time on this Mac's one clipboard (2026-12-27).
#
# Sourced, not executed, by every gate suite that writes the general clipboard or judges what is on it:
# tool/test-hotkeys.sh (paste_output) and tool/test-keyterm-panel.sh (its ⌘V tests). moon runs them side by side, and
# each saves the clipboard, puts its own text there and checks that the person's came back. Overlapped, one reads the
# other's text: "clipboard restored: NO" with nothing wrong in the app. tool/test-clipboard-lock.sh proves the
# exclusion, and that no other gate suite uses the clipboard outside it.
#
#   clip_lock NAME   wait for the clipboard (at most DICTATION_CLIPBOARD_LOCK_WAIT_S, 60 s); exit 1 = not taken,
#                    CLIP_LOCK_WHY says why, and the caller must fail without touching the clipboard
#   clip_unlock      release it, and print the section's record:
#                      CLIPBOARD <name> <start ms> <end ms> waited <ms>
#                    `bash tool/test-clipboard-lock.sh --log GATE_LOG` checks that no two sections in a log overlap
#
# Held for a section (a second or two), never for a suite. Call both in the suite's own shell, never in $(...).
# The lock is the kernel's (flock) on an open file, fd 6, which the programs started inside the section inherit: it is
# free when the last of them is gone, so a killed suite leaves nothing stale, and a probe still putting the clipboard
# back after its suite was killed keeps the next suite waiting until it is done.
# Order, where both are held: live-keys-gate.sh's lock first, then this one.

CLIP_LOCK="${DICTATION_CLIPBOARD_LOCK:-${DICTATION_HARNESS_DIR:-$HOME/.cache/dictation-harness}/clipboard.lock}"
CLIP_LOCK_HELD="" CLIP_LOCK_WHY="" CLIP_LOCK_START=""

clip_lock() {
  local wait_s="${DICTATION_CLIPBOARD_LOCK_WAIT_S:-60}" got="" rc=0
  [ -z "$CLIP_LOCK_HELD" ] || { CLIP_LOCK_WHY="the clipboard lock is already held by this suite ($CLIP_LOCK_HELD)"; return 1; }
  if ! mkdir -p "$(dirname "$CLIP_LOCK")" || ! touch "$CLIP_LOCK"; then CLIP_LOCK_WHY="cannot write $CLIP_LOCK"; return 1; fi
  exec 6>>"$CLIP_LOCK"
  # flock belongs to the open file, so it stays with fd 6 after perl exits. Prints "<ms now> <ms waited>".
  got="$(/usr/bin/perl -MFcntl=:flock -MTime::HiRes=time -e '
    my $t0 = time; open(my $f, ">&=", 6) or exit 74; $SIG{ALRM} = sub { exit 75 }; alarm $ARGV[0];
    flock($f, LOCK_EX) or exit 74; my $t = time; printf "%d %d", $t * 1000, ($t - $t0) * 1000' "$wait_s")" || rc=$?
  if [ "$rc" -ne 0 ]; then
    exec 6>&-
    CLIP_LOCK_WHY="the clipboard lock $CLIP_LOCK was not free within $wait_s s"; [ "$rc" -eq 75 ] || CLIP_LOCK_WHY="flock on $CLIP_LOCK failed (exit $rc)"
    return 1
  fi
  CLIP_LOCK_HELD="$1" CLIP_LOCK_START="$got" CLIP_LOCK_WHY=""
}

clip_unlock() {
  [ -n "$CLIP_LOCK_HELD" ] || return 0
  printf '  CLIPBOARD %s %s %s waited %s\n' "$CLIP_LOCK_HELD" "${CLIP_LOCK_START% *}" \
    "$(/usr/bin/perl -MTime::HiRes=time -e 'printf "%d", time * 1000')" "${CLIP_LOCK_START#* }"
  CLIP_LOCK_HELD=""
  exec 6>&-
}

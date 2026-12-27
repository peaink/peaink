#!/usr/bin/env bash
# trackpad-owner-check -- a person's check of the three-finger click on a real trackpad, before it is turned on.
#
# Nobody but a person can press a trackpad, so this guides one through the gestures, one at a time. Each step starts
# when the person presses Return, shows live how many fingers the trackpad reports, their pressure and the click,
# stops by itself once the hand is off the trackpad, and says at once what it saw (`dictation trackpad watch`: listen
# only, so nothing is kept from any app and nothing runs; only touch positions, pressure and the left mouse events are
# recorded, no keys, windows or text). After each step: Return goes on, r repeats it, q stops. Every attempt keeps its
# own recording.
#
#   bash tool/trackpad-owner-check.sh [--short] [BIN]
#
# The full check runs three firm presses first and stops there if none is recognised; the other steps pass only once a
# press has passed, and say INCONCLUSIVE until then or when the recording does not hold the gesture asked for.
# --short (the third try-out, 2026-12-26: the firm presses were proven in the second) asks for two light presses and
# the steps that must not run it. A light press that is not recognised is reported, not a reason to stop: missing a
# light press is the safe side of the pressure rule.
#
# The verdict of each step is read from the file `trackpad watch --result` writes, never from the binary's output:
# MultitouchSupport prints its own lines to standard output ("Recognized (0x6f) family"), which corrupted the second
# try-out's summary. tool/test-trackpad-owner-check.sh runs this script against recorded gestures (TRACKPAD_CHECK_INPUT
# names the keys to read instead of the terminal, TRACKPAD_CHECK_REPLAY a list of recordings, one per attempt).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SHORT=0
BIN="$ROOT/.build/release/dictation"
for a in "$@"; do
  case "$a" in
    --short) SHORT=1 ;;
    -h | --help) sed -n '2,24p' "$0"; exit 0 ;;
    *) BIN="$a" ;;
  esac
done
[ -x "$BIN" ] || { echo "no binary at $BIN (bash tool/build.sh)" >&2; exit 1; }
OUT="${TRACKPAD_CHECK_OUT:-$(mktemp -d -t trackpad-check)}"
mkdir -p "$OUT"
# The keys: the terminal, opened once (a test gives a file). Keys typed while a step records are dropped before the
# next question, so a stray Return never answers it.
exec 3<"${TRACKPAD_CHECK_INPUT:-/dev/tty}"
ask() {  # PROMPT -> the answer in $REPLY ("" once the input runs out)
  if [ -t 3 ]; then
    while read -r -t 0.05 -u 3 _; do :; done
  fi
  printf '%s' "$1"
  REPLY=""
  read -r -u 3 REPLY || { REPLY="q"; echo; return 0; }
  [ -t 3 ] || echo "$REPLY"
}
# TRACKPAD_CHECK_REPLAY: a file of recordings, one line per attempt, played instead of the trackpad (tests).
replay_next() {
  local f="${TRACKPAD_CHECK_REPLAY:-}" first
  [ -n "$f" ] || return 1
  first="$(head -n 1 "$f")"
  tail -n +2 "$f" >"$f.rest" && mv "$f.rest" "$f"
  printf '%s' "$first"
}

if [ -z "${TRACKPAD_CHECK_REPLAY:-}" ]; then
  "$BIN" trackpad status >/dev/null || { echo "the trackpad cannot be read on this Mac (dictation trackpad status)" >&2; exit 1; }
fi

# kind|case|instruction. kind: press (must run the action once), light (the same, may be missed), nofire.
if [ "$SHORT" = 1 ]; then
  STEPS=(
    "light|press3|Rest three fingers, then press as lightly as still makes the trackpad click, let go."
    "light|press3|Once more, as lightly as still makes it click."
  )
  PRESS_PROVEN="the firm presses passed in the second try-out (2026-12-26)"
else
  STEPS=(
    "press|press3|Rest three fingers on the trackpad, press until it clicks, let go."
    "press|press3|Again: three fingers, press until it clicks, let go."
    "press|press3|Rest three fingers for two seconds, then press until it clicks, let go."
  )
  PRESS_PROVEN=""
fi
STEPS+=(
  "nofire|tap3|Tap lightly with three fingers, without pressing (no click)."
  "nofire|swipe3|Swipe three fingers left or right across the trackpad."
  "nofire|drag3|With three fingers resting lightly, slide them a few centimetres, then lift."
  "nofire|press-drag3|Press three fingers until it clicks, keep pressing and slide them, then let go."
  "nofire|click1|Click once with one finger, somewhere harmless such as the desktop."
  "nofire|click2|Click once with two fingers, then press Escape if a menu opens."
  "nofire|click4|Press four fingers until it clicks, let go."
  "nofire|palm|Rest your palm on the trackpad and click with one finger."
)
FIRM=0
for s in "${STEPS[@]}"; do [ "${s%%|*}" = press ] && FIRM=$((FIRM + 1)); done

RESULTS=()
press_passed=0
[ -n "$PRESS_PROVEN" ] && press_passed=1
n=0
stopped=""
for s in "${STEPS[@]}"; do
  kind="${s%%|*}"; rest="${s#*|}"; case_="${rest%%|*}"; what="${rest#*|}"
  n=$((n + 1))
  if [ "$kind" = nofire ] && [ "$FIRM" -gt 0 ] && [ "$press_passed" = 0 ] && [ -z "$stopped" ]; then
    echo
    echo "None of the three presses was recognised as the three-finger click, so the check stops here."
    stopped=early
    break
  fi
  try=0
  while :; do
    try=$((try + 1))
    echo
    printf 'Step %d of %d (attempt %d): %s\n' "$n" "${#STEPS[@]}" "$try" "$what"
    ask '  Take your hand off the trackpad, press Return to start (s skips this step, q stops): '
    case "$REPLY" in
      q) stopped=q; break 2 ;;
      s) RESULTS+=("$(printf '%-13s step %d %s' SKIPPED "$n" "$case_")"); break ;;
    esac
    echo "  Now. It stops by itself when your hand is off the trackpad."
    file="$OUT/step$n-$case_-attempt$try.jsonl"
    res="$OUT/step$n-$case_-attempt$try.result"
    rm -f "$res"
    rc=0
    if rec="$(replay_next)"; then
      "$BIN" trackpad watch --expect "$case_" --out "$file" --result "$res" --replay "$rec" >/dev/null 2>&1 || rc=$?
    else
      "$BIN" trackpad watch --expect "$case_" --out "$file" --result "$res" >/dev/null || rc=$?
    fi
    if [ -s "$res" ]; then
      IFS=$'\t' read -r verdict detail <"$res"
    else
      verdict=ERROR; detail="the watch could not run (exit $rc); see the message above"
    fi
    case "$verdict:$kind" in
      PASS:press | PASS:light) shown=PASS ;;
      FAIL:light) shown="NOT RECOGNISED (a light press; acceptable)" ;;
      PASS:nofire) if [ "$press_passed" = 1 ]; then shown=PASS; else shown="INCONCLUSIVE (no press has passed yet)"; fi ;;
      NOT-SEEN:*) shown="INCONCLUSIVE (the recording does not hold the gesture asked for)" ;;
      *) shown="$verdict" ;;
    esac
    echo "  => $shown"
    echo "     $detail"
    ask '  Return goes on, r repeats this step, q stops: '
    [ "$REPLY" = r ] && { RESULTS+=("$(printf '%-13s step %d %s, attempt %d (repeated)' "${shown%% (*}" "$n" "$case_" "$try")"); continue; }
    if [ "$verdict" = PASS ] && [ "$kind" != nofire ]; then press_passed=1; fi
    RESULTS+=("$(printf '%-13s step %d %s, attempt %d' "${shown%% (*}" "$n" "$case_" "$try")")
    [ "$REPLY" = q ] && { stopped=q; break 2; }
    break
  done
done

echo
echo "=== the three-finger click ==="
[ -n "$PRESS_PROVEN" ] && echo "  ($PRESS_PROVEN)"
for r in "${RESULTS[@]}"; do echo "  $r"; done
[ "$stopped" = q ] && echo "  (stopped by the person)"
echo
echo "Recordings, one per attempt (touch positions, pressure and click events only): $OUT"
echo "Send this folder's path to the agent."

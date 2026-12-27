#!/usr/bin/env bash
# test-trackpad-owner-check -- tool/trackpad-owner-check.sh, the person's check of the three-finger click, run whole
# against recorded gestures, so the check is proven before a person's time is spent on it (the second try-out,
# 2026-12-26, stopped early with two presses passed: the framework's own standard output was read as the verdict).
#
# The binary is a stand-in that prints MultitouchSupport's line ("*** Recognized (0x6f) family***") to standard output
# and standard error on every call, then runs the shipped binary's `trackpad watch --replay` on the recording the test
# queued for that attempt (fixtures from tool/fixtures/trackpad/); the keys come from a file instead of the terminal.
#
# Proves: every press failing stops the check after the presses with that message and runs no other step; r repeats a
# step and both attempts keep their own recordings; s skips; q stops, at the start of a step and after it; the
# verdict lines are read from the result files whatever the binary prints; a step that must not run the action is
# INCONCLUSIVE until a press has passed and when its recording lacks the gesture; --short asks for two light presses,
# reports a missed one as acceptable, and judges the other steps on the earlier proof; the end of the keys stops it.
#
# Run: bash tool/test-trackpad-owner-check.sh
# shellcheck disable=SC2016 # check() evals its single-quoted condition
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders
inkwire_bin_resolve "$ROOT" || exit 1
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
PASS=0; FAIL=0
check() { if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi; }
FIX="$ROOT/tool/fixtures/trackpad"
PRESS="$FIX/recorded-fire-three-finger-press.jsonl"              # a firm three-finger press: PASS
REST="$FIX/nofire-resting-fingers-peak-120-with-three-finger-drags-down.jsonl" # three fingers and a down, no press: FAIL
ONE="$FIX/recorded-nofire-one-finger-click.jsonl"               # one finger: NOT-SEEN for a three-finger step
TAP="$FIX/nofire-light-tap-look-up.jsonl"                       # a light three-finger tap: PASS for tap3
SWIPE="$FIX/nofire-three-finger-swipe.jsonl"                    # a swipe: PASS for swipe3

cat >"$W/bin" <<EOS
#!/usr/bin/env bash
echo '*** Recognized (0x6f) family*** (30 cols X 22 rows)'
echo '*** Recognized (0x6f) family*** (30 cols X 22 rows)' >&2
exec "$BIN" "\$@"
EOS
chmod +x "$W/bin"

# run NAME [--short] -- KEYS... ; the recordings to play are in $W/NAME.queue; output in $W/NAME.out, recordings in $W/NAME/
run() {
  local name="$1"; shift
  local args=()
  while [ "$1" != -- ]; do args+=("$1"); shift; done
  shift
  printf '%s\n' "$@" >"$W/$name.keys"
  TRACKPAD_CHECK_INPUT="$W/$name.keys" TRACKPAD_CHECK_REPLAY="$W/$name.queue" TRACKPAD_CHECK_OUT="$W/$name" \
    bash "$ROOT/tool/trackpad-owner-check.sh" "${args[@]}" "$W/bin" >"$W/$name.out" 2>&1 || true
}
summary() { sed -n '/^=== the three-finger click ===/,$p' "$W/$1.out"; }

echo "=== every press fails: the check stops after the presses ==="
printf '%s\n' "$REST" "$REST" "$ONE" >"$W/early.queue"
run early -- "" "" "" "" "" ""
S="$(summary early)"
check 'grep -q "None of the three presses was recognised" "$W/early.out"'                      "the early-stop message"
check '! grep -q "^Step 4 of" "$W/early.out"'                                                    "no step after the presses is asked for"
check 'grep -q "FAIL          step 1 press3, attempt 1" <<<"$S" && grep -q "FAIL          step 2 press3, attempt 1" <<<"$S"' "two presses FAIL in the summary"
check 'grep -q "INCONCLUSIVE  step 3 press3, attempt 1" <<<"$S"'                                "a one-finger click for a press step: INCONCLUSIVE"
check '! grep -q "Recognized" <<<"$S"'                                                           "the framework's line is nowhere in the summary"
check '[ -s "$W/early/step1-press3-attempt1.jsonl" ] && [ -s "$W/early/step3-press3-attempt1.jsonl" ]' "each attempt has its recording"

echo "=== r repeats, s skips, q stops; the verdict comes from the result file ==="
printf '%s\n' "$REST" "$PRESS" "$PRESS" "$TAP" >"$W/flow.queue"
#              step 1: start, repeat | start, go on | step 2: start, go on | step 3: skip | step 4: start, go on | step 5: q
run flow -- "" r "" "" "" "" s "" "" q
S="$(summary flow)"
check 'grep -q "FAIL          step 1 press3, attempt 1 (repeated)" <<<"$S"'                     "r: the failed attempt is listed as repeated"
check 'grep -q "Step 1 of 11 (attempt 2)" "$W/flow.out"'                                         "r asks for the same step again"
check 'grep -q "PASS          step 1 press3, attempt 2" <<<"$S"'                                "the repeat passes"
check '[ -s "$W/flow/step1-press3-attempt1.jsonl" ] && [ -s "$W/flow/step1-press3-attempt2.jsonl" ] && ! cmp -s "$W/flow/step1-press3-attempt1.jsonl" "$W/flow/step1-press3-attempt2.jsonl"' "both attempts keep their own recording"
check 'grep -q "PASS          step 2 press3, attempt 1" <<<"$S"'                                "step 2 passes"
check 'grep -q "SKIPPED       step 3 press3" <<<"$S"'                                            "s skips step 3"
check 'grep -q "PASS          step 4 tap3, attempt 1" <<<"$S"'                                  "a light tap after a press passed: PASS"
check 'grep -q "(stopped by the person)" <<<"$S" && ! grep -q "step 5" <<<"$S"'                  "q at a step's start stops before it"
check '! grep -q "None of the three presses" "$W/flow.out"'                                      "no early stop once a press passed"

echo "=== q after a step keeps its result ==="
printf '%s\n' "$PRESS" >"$W/q.queue"
run q -- "" q
check 'grep -q "PASS          step 1 press3, attempt 1" <<<"$(summary q)" && grep -q "(stopped by the person)" <<<"$(summary q)"' "q after step 1: its PASS kept, then stopped"

echo "=== --short: two light presses, then the steps that must not run it ==="
printf '%s\n' "$REST" "$PRESS" "$TAP" "$SWIPE" "$ONE" >"$W/short.queue"
run short --short -- "" "" "" "" "" "" "" "" "" ""
S="$(summary short)"
check 'grep -q "Step 1 of 10" "$W/short.out" && grep -q "as lightly as still makes the trackpad click" "$W/short.out"' "the short check starts with a light press"
check 'grep -q "the firm presses passed in the second try-out" <<<"$S"'                         "it names the earlier proof"
check 'grep -q "NOT RECOGNISED step 1 press3, attempt 1" <<<"$S"'                               "a missed light press: reported, acceptable"
check '! grep -q "None of the three presses" "$W/short.out"'                                     "and no early stop"
check 'grep -q "PASS          step 2 press3, attempt 1" <<<"$S"'                                "a recognised light press: PASS"
check 'grep -q "PASS          step 3 tap3, attempt 1" <<<"$S" && grep -q "PASS          step 4 swipe3, attempt 1" <<<"$S"' "tap and swipe: PASS"
check 'grep -q "INCONCLUSIVE  step 5 drag3, attempt 1" <<<"$S"'                                 "a one-finger click for the drag step: INCONCLUSIVE"
check 'grep -q "(stopped by the person)" <<<"$S"'                                                "the end of the keys stops it"

echo "=== a step that must not run it, before any press has passed ==="
printf '%s\n' "$TAP" >"$W/gate.queue"
run gate -- s s s
check 'grep -q "None of the three presses was recognised" "$W/gate.out" && ! grep -q "tap3" <<<"$(summary gate)"' "presses skipped: stopped before the other steps"

echo
echo "test-trackpad-owner-check: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

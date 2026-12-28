#!/usr/bin/env bash
# test-hotkeys -- hotkeys.toml and its system-hotkey registration (Hotkeys.swift).
#
# WHAT IS UNDER TEST
#   1. The grammar: `dictation hotkeys lint` accepts the synthetic fixture and the
#      shipped hotkeys.toml (examples/, the built-in default), and refuses each broken file below with its reason
#      (unknown modifier or key, a bare letter, duplicate id, an enabled chord
#      used twice, a relative or missing command, a wrong schema).
#   2. The seam that matters: the SHIPPED binary registers the fixture's hotkeys
#      in the daemon's own run loop (--probe-hotkeys --run, parkMainRunLoop), and
#      a chord posted at the HID point by ANOTHER process (synthetic-keys) runs
#      the command once per press, with the entry's env and a TMPDIR; a second
#      press inside the 250 ms debounce runs nothing; a disabled entry sharing a
#      chord is not registered. This posts real key events (all four modifiers +
#      J/K, which nothing else on the Mac uses); whatever is frontmost receives
#      nothing, because a registered hotkey is consumed by the WindowServer.
#      While the screen is locked, macOS delivers no posted chord to a registered
#      hotkey, so this part (10 checks) is SKIPPED with one counted SKIP line instead
#      of failing 8 of them: a locked Mac used to stop `moon run inkwire:check` here and
#      hide every suite after it (measured 2026-11-25: 8 of 59 failed locked, same
#      on main; 59 of 59 passed unlocked).
#   3. WHEN THE CHORDS ARE POSTED (tool/lib/live-keys-gate.sh, validate-live's rule): only
#      with the screen unlocked, the person idle >= 600 s (DICTATION_TEST_IDLE_MIN), this
#      process allowed to post events and read windows, and a throwaway TextEdit document
#      this run opened as the frontmost app's focused window, re-checked before every
#      press. Real key or mouse input since the last press (HIDIdleTime shorter than the
#      time since it) stops the part: the probes are killed, the window closed, and the
#      checks not yet run are one SKIP saying so. (Blind only in the 1.2 s after the chain
#      and paste presses, whose probe posts a key of its own, which resets HIDIdleTime too.) Otherwise it is one SKIP that says why.
#      The probes are scratch processes of the built binary on fixture files; nothing here
#      touches the installed Inkwire, its LaunchAgent, its grants or the audio devices.
#      DICTATION_TEST_LIVE_KEYS=auto (default) | off | force (no idle rule, for the owner at
#      the Mac) | require (exit 10 unless all 10 ran; moon run inkwire:test-hotkeys-live).
#      DICTATION_TEST_SCREEN_LOCKED=1 still means off. The last line is `LIVE: ran`,
#      `LIVE: skipped: <why>` or `LIVE: aborted: <why>`.
#
# Run: bash tool/test-hotkeys.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

PASS=0; FAIL=0; SKIP=0
pass() { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
fail() { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }
skip() { SKIP=$((SKIP+1)); printf '  SKIP  %s\n' "$1"; }

. "$ROOT/tool/lib/live-keys-gate.sh"
. "$ROOT/tool/lib/clipboard-lock.sh"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/inkwire-hotkeys.XXXXXX")"
PROBE_PID="" SWALLOW_PID="" WITNESS_PID="" TE_PID="" TE_TITLE="" TE_WAS_RUNNING=1 HELPER="" FRONT_BEFORE=""
LIVE_STATUS="" LIVE_CHECKS=10
stop_probes() {
  local p
  for p in "$PROBE_PID" "$SWALLOW_PID" "$WITNESS_PID"; do [ -n "$p" ] && kill "$p" 2>/dev/null; done
  for p in "$PROBE_PID" "$SWALLOW_PID" "$WITNESS_PID"; do [ -n "$p" ] && wait "$p" 2>/dev/null; done
  PROBE_PID="" SWALLOW_PID="" WITNESS_PID=""
  return 0
}
close_throwaway() {  # only the window this run opened, and TextEdit only if this run started it
  [ -n "$TE_TITLE" ] && [ -n "$TE_PID" ] || return 0
  "$HELPER" close --pid "$TE_PID" --title "$TE_TITLE" >/dev/null 2>&1 || true
  if [ "$TE_WAS_RUNNING" = 0 ]; then sleep 0.5; kill -TERM "$TE_PID" 2>/dev/null || true; fi
  TE_TITLE=""
  # The app that was in front before the throwaway goes back in front, unless the person has since been at the Mac
  # (then focus is theirs to place).
  if [ -n "$FRONT_BEFORE" ] && ! lkg_real_input "$(lkg_hid_idle_ms)" $(( $(lkg_now_ms) - LAST_POST_MS )); then
    "$HELPER" activate --pid "$FRONT_BEFORE" >/dev/null 2>&1 || true
  fi
  FRONT_BEFORE=""
}
cleanup() {
  stop_probes
  clip_unlock
  close_throwaway
  lkg_unlock   # after the front is put back: that is the step another test must not overlap
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 143' TERM; trap 'exit 130' INT; trap 'exit 129' HUP   # so the EXIT trap runs on a kill too

FIXTURE="$ROOT/tool/fixtures/hotkeys/hotkeys.toml"
SHIPPED="$ROOT/examples/hotkeys.toml"

echo "=== hotkeys.toml grammar ==="
rc=0; "$BIN" hotkeys lint --file "$FIXTURE" >/dev/null 2>&1 || rc=$?
if [ "$rc" -eq 0 ]; then pass "synthetic fixture lints"; else fail "synthetic fixture lints (exit $rc)"; fi
rc=0; out="$("$BIN" hotkeys lint --file "$SHIPPED" 2>&1)" || rc=$?
if [ "$rc" -eq 0 ]; then pass "shipped hotkeys.toml lints ($out)"; else fail "shipped hotkeys.toml lints (exit $rc: $out)"; fi

# A leading ~/ (or a bare ~) expands in EVERY argument of run, not only in the
# command; a ~ elsewhere in an argument stays. Until 2026-11-12 only run[0]
# expanded, so `run = ["/usr/bin/osascript", "~/x.applescript"]` failed (Option+L).
printf 'schema = 1\n[[hotkey]]\nid = "tilde"\nkeys = "ctrl+opt+shift+cmd+j"\nrun = ["/bin/echo", "~/a", "x~/b", "~"]\n' > "$WORK/tilde.toml"
out="$("$BIN" hotkeys list --file "$WORK/tilde.toml" 2>&1)" || true
if [[ "$out" == *"/bin/echo $HOME/a x~/b $HOME"* ]]; then pass "a leading ~/ expands in every run argument, and only there"; else fail "tilde expansion in run arguments (got: $out)"; fi

# The shipped file is canonical: export then write (the Hotkeys view's save path)
# leaves it byte-identical, so an editor save diffs only what was edited.
cp "$SHIPPED" "$WORK/canon.toml"
"$BIN" hotkeys export --file "$WORK/canon.toml" > "$WORK/canon.json" 2>/dev/null
/usr/bin/sed -E 's/"digest":"([0-9a-f]{64})"/"digest":"\1","expect_digest":"\1"/' "$WORK/canon.json" | "$BIN" hotkeys write --file "$WORK/canon.toml" > "$WORK/canon.out" 2>&1
if cmp -s "$SHIPPED" "$WORK/canon.toml" && grep -q '"ok":true' "$WORK/canon.out"; then
  pass "shipped hotkeys.toml is canonical (export + write leaves it byte-identical)"
else
  fail "shipped hotkeys.toml is canonical ($(head -c 200 "$WORK/canon.out"); diff: $(diff "$SHIPPED" "$WORK/canon.toml" | head -3 | tr '\n' ' '))"
fi

# refuse <label> <expected substring> <toml body>
refuse() {
  local f="$WORK/bad.toml" rc=0 out
  printf '%s\n' "$3" > "$f"
  out="$("$BIN" hotkeys lint --file "$f" 2>&1)" || rc=$?
  if [ "$rc" -eq 2 ] && [[ "$out" == *"$2"* ]]; then pass "refuses $1"; else fail "refuses $1 (exit $rc: $out)"; fi
}
OK_RUN='run = ["/bin/echo"]'
refuse "an unknown modifier" "unknown modifier 'hyper'" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"hyper+s\"
$OK_RUN"
refuse "an unknown key" "unknown key 'sss'" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+sss\"
$OK_RUN"
refuse "a bare letter" "needs a modifier" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"s\"
$OK_RUN"
refuse "a modifier given twice" "'opt' given twice" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+alt+s\"
$OK_RUN"
refuse "a duplicate id" "id used twice" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
$OK_RUN
[[hotkey]]
id = \"a\"
keys = \"opt+d\"
$OK_RUN"
refuse "an enabled chord used twice (any spelling)" "is already hotkey 'a'" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"ctrl+opt+s\"
$OK_RUN
[[hotkey]]
id = \"b\"
keys = \"Option+Control+S\"
$OK_RUN"
refuse "a relative command" "must be an absolute path" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
run = [\"say\"]"
refuse "a missing command" "is not an executable file" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
run = [\"/nonexistent/cmd\"]"
refuse "a bad id" "id must be" "schema = 1
[[hotkey]]
id = \"Read Aloud\"
keys = \"opt+s\"
$OK_RUN"
refuse "another schema" "schema 2 is not 1" "schema = 2"
refuse "a multi-press window out of range" "repeat_window_ms must be 100-2000" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
$OK_RUN
repeat_run = [[\"/bin/echo\"]]
repeat_window_ms = 50"
refuse "a relative repeat command" "repeat_run[0][0] must be an absolute path" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
$OK_RUN
repeat_run = [[\"say\"]]"


# [[hotkey.step]] and apps (HotkeySteps.swift)
STEP_RUN='[[hotkey.step]]
run = ["/bin/echo"]'
refuse "both run and steps" "has both run and [[hotkey.step]]" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
$OK_RUN
$STEP_RUN"
refuse "neither run nor steps" "has neither run nor [[hotkey.step]]" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\""
refuse "an empty chain" "[[hotkey.step]] is empty" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
step = []"
refuse "a step with two kinds" "needs exactly one of key/delay/run/paste/paste_output/menu (has 2)" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
key = \"return\"
delay = 0.2"
refuse "an unknown step kind" "needs exactly one of key/delay/run/paste/paste_output/menu (has 0)" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
click = \"here\""
refuse "an unknown key in a step" "unknown key 'enterr'" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
key = \"enterr\""
refuse "times out of range" "times must be 1-256" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
key = \"left\"
times = 257"
refuse "gap_ms out of range" "gap_ms must be 1-1000" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
key = \"left\"
times = 2
gap_ms = 0"
refuse "gap_ms on a non-key step" "gap_ms is for key steps only" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
delay = 0.2
gap_ms = 5"
refuse "times on a non-key step" "times is for key steps only" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
delay = 0.2
times = 2"
refuse "a delay out of range" "delay 6.0 outside" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
delay = 6.0"
refuse "a run-step timeout out of range" "timeout must be 0.1-60 s" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
run = [\"/bin/echo\"]
timeout = 61.0"
refuse "a relative run step" "step #1: run[0] must be an absolute path" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
run = [\"say\"]"
refuse "an empty paste" "paste is empty" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
paste = \"\""
refuse "a menu path without an item" "menu needs the menu title and at least one item" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
menu = [\"View\"]"
refuse "a menu path with an empty item" "none empty" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
menu = [\"View\", \"\"]"
refuse "copy_selection on a chain" "copy_selection is for run" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
copy_selection = true
$STEP_RUN"
refuse "apps with a non-bundle-id" "is not a bundle id" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
apps = [\"Google Chrome\"]
$OK_RUN"
refuse "an empty apps list" "apps is empty" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
apps = []
$OK_RUN"
refuse "overlapping app scopes on one chord" "is already hotkey 'a' in an overlapping app scope" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"cmd+f1\"
apps = [\"com.google.Chrome\", \"com.apple.Safari\"]
$OK_RUN
[[hotkey]]
id = \"b\"
keys = \"cmd+f1\"
apps = [\"com.apple.Safari\"]
$OK_RUN"
refuse "a global and a scoped entry on one chord" "is already hotkey 'a' in an overlapping app scope" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"cmd+f1\"
$OK_RUN
[[hotkey]]
id = \"b\"
keys = \"cmd+f1\"
apps = [\"com.apple.Safari\"]
$OK_RUN"
refuse "a bare navigation key everywhere (fn+home is Home)" "is the bare key home -- only with apps" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"fn+home\"
$OK_RUN"
refuse "fn+f1 and f1 as two hotkeys (one chord)" "f1 is already hotkey 'a'" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"cmd+fn+f1\"
$OK_RUN
[[hotkey]]
id = \"b\"
keys = \"cmd+f1\"
$OK_RUN"
CHOICE2='[[hotkey.choice]]
label = "b"
run = ["/bin/echo"]'
refuse "a chooser with one choice" "needs 2-40 choices (has 1)" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"ctrl+shift+t\"
$CHOICE2"
refuse "a chooser with a duplicate label" "label 'b' used twice" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"ctrl+shift+t\"
$CHOICE2
$CHOICE2"
refuse "a chooser with an empty label" "label is empty" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"ctrl+shift+t\"
[[hotkey.choice]]
label = \" \"
run = [\"/bin/echo\"]
$CHOICE2"
refuse "a chooser with a relative command" "choice #1: run[0] must be an absolute path" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"ctrl+shift+t\"
[[hotkey.choice]]
label = \"x\"
run = [\"say\"]
$CHOICE2"
refuse "a chooser beside run" "has [[hotkey.choice]] and run or [[hotkey.step]]" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"ctrl+shift+t\"
$OK_RUN
[[hotkey.choice]]
label = \"x\"
run = [\"/bin/echo\"]
$CHOICE2"
refuse "an empty paste_output" "paste_output is empty" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
paste_output = []"
refuse "a relative paste_output command" "paste_output[0] must be an absolute path" "schema = 1
[[hotkey]]
id = \"a\"
keys = \"opt+s\"
[[hotkey.step]]
paste_output = [\"date\"]"
f="$WORK/disjoint.toml"
printf '%s\n' "schema = 1
[[hotkey]]
id = \"a\"
keys = \"cmd+f1\"
apps = [\"com.google.Chrome\"]
$OK_RUN
[[hotkey]]
id = \"b\"
keys = \"cmd+f1\"
apps = [\"com.apple.Safari\"]
[[hotkey.step]]
key = \"opt+cmd+1\"
[[hotkey.step]]
delay = 0.3
[[hotkey.step]]
paste = \"x\"
[[hotkey.step]]
menu = [\"View\", \"Zoom In\"]
[[hotkey.step]]
key = \"left\"
times = 3
gap_ms = 2" > "$f"
rc=0; out="$("$BIN" hotkeys list --file "$f" 2>&1)" || rc=$?
if [ "$rc" -eq 0 ] && [[ "$out" == *"b	cmd+f1	enabled	com.apple.Safari	-	key opt+cmd+1 > delay 0.3s > paste (1 chars) > menu View > Zoom In > key left x3 @2ms"* ]]; then
  pass "accepts one chord in disjoint app scopes; list shows every step kind, never paste text"
else
  fail "disjoint scopes / list (exit $rc: $out)"
fi

# Registration-only probes (the registry snapshot and the trigger notification below) register chords and post none,
# and they run whether or not the live part may post: in `tool/gate` the skip-path runs of this suite
# (test-live-keys-gate.sh) run beside its live run (test-hotkeys). macOS registers one chord for any number of
# processes and delivers a press to each of them, so a probe on a chord the live part posts (Hyper + J K M U N P I O Y)
# fires on that press: the trigger check saw a third `tap=1` from the live part's Hyper+J (2026-12-03, item 178).
# So they use Hyper + F13-F19, which no test posts, and registration_only refuses any other key there.
registration_only() { # registration_only FILE: every chord in FILE ends in F13-F19
  if grep -E '^keys *= ' "$1" | grep -Evq '\+f1[3-9]"$'; then
    fail "registration-only probe file $1 has a chord a live check may post: $(grep -E '^keys *= ' "$1" | grep -Ev '\+f1[3-9]"$' | tr '\n' ' ')"
    return 1
  fi
}

echo
echo "=== the registry snapshot another app reads for its shortcut tips ==="
# --registry-out writes what the daemon publishes to ~/.local/state/dictation/hotkeys-registered.json
# (FloatingClock's power rail reads it). No keys are pressed here; the probe exits after 2 s.
REGOUT="$WORK/registry.json"
# The fixture's entries on keys no test posts (J K M -> F14 F15 F16; spellings kept, the non-canonical one included).
sed "s|@MARKER@|$WORK/unused-marker|g; s|+j\"$|+f14\"|; s|+k\"$|+f15\"|; s|+m\"$|+f16\"|" "$FIXTURE" > "$WORK/registry-src.toml"
registration_only "$WORK/registry-src.toml" &&
"$BIN" --probe-hotkeys --file "$WORK/registry-src.toml" --seconds 2 --registry-out "$REGOUT" >"$WORK/registry-probe.out" 2>&1
got="$(/usr/bin/python3 -I - "$REGOUT" <<'PY' 2>&1
import json, sys
d = json.load(open(sys.argv[1]))
ids = [h["id"] for h in d["hotkeys"]]
raw = open(sys.argv[1]).read()
print("v=%s ids=%s keys=%s run0abs=%s env=%s" % (d["v"], ",".join(ids), d["hotkeys"][0]["keys"],
      all(h["run"] and h["run"][0].startswith("/") for h in d["hotkeys"]), "env" in raw or "env-ok" in raw))
PY
)"
if [ "$got" = "v=1 ids=probe-j,probe-k,probe-m keys=ctrl+opt+shift+cmd+f14 run0abs=True env=False" ]; then
  pass "--registry-out: schema 1, the registered entries only, canonical chords, absolute commands, no env"
else
  fail "registry snapshot (got: $got; probe: $(head -c 300 "$WORK/registry-probe.out"))"
fi
"$BIN" --probe-hotkeys --file "$WORK/registry-src.toml" --seconds 1 >/dev/null 2>&1
if [ -z "$(find "$WORK" -name 'registry*.json' -newer "$REGOUT" 2>/dev/null)" ]; then
  pass "without --registry-out the probe writes no snapshot"
else
  fail "a probe without --registry-out wrote a snapshot"
fi

echo
echo "=== a Darwin notification presses an entry as its chord does (no key posted) ==="
# Item 173 (2026-12-03): while an app holds Secure Event Input, macOS types an Option-only chord's
# character instead of firing its hotkey, so Option+S reaches the bridge through a Karabiner rule that
# posts com.vanjobber.dictation.hotkey.<id>. Ids carry this run's pid: the notification namespace is
# the whole login session (the live bridge, a parallel run in another worktree).
TID="trig-$$"
cat > "$WORK/trigger.toml" <<EOF
schema = 1
[[hotkey]]
id = "$TID"
keys = "ctrl+opt+shift+cmd+f14"
run = ["/bin/sh", "-c", "echo t1 >> $WORK/trigger-marker"]
repeat_run = [["/bin/sh", "-c", "echo t2 >> $WORK/trigger-marker"]]
repeat_window_ms = 400

[[hotkey]]
id = "$TID-off"
keys = "ctrl+opt+shift+cmd+f15"
run = ["/bin/sh", "-c", "echo off >> $WORK/trigger-marker"]
enabled = false
EOF
registration_only "$WORK/trigger.toml"
"$BIN" --probe-hotkeys --file "$WORK/trigger.toml" --seconds 3 >"$WORK/trigger.out" 2>&1 &
TRIG_PID=$!
for _ in $(seq 1 30); do grep -q '^registered' "$WORK/trigger.out" && break; sleep 0.1; done
/usr/bin/notifyutil -p "com.vanjobber.dictation.hotkey.$TID"; sleep 0.1
/usr/bin/notifyutil -p "com.vanjobber.dictation.hotkey.$TID"; sleep 0.6
/usr/bin/notifyutil -p "com.vanjobber.dictation.hotkey.$TID-off"
wait "$TRIG_PID"
got="$(grep '^fired' "$WORK/trigger.out" | tr '\n' '|')"
if [ "$got" = "fired $TID ctrl+opt+shift+cmd+f14 tap=1|fired $TID ctrl+opt+shift+cmd+f14 tap=2|" ]; then
  pass "the trigger notification presses the entry, multi-press included; a disabled entry has none"
else
  fail "trigger notification (want two taps of $TID, got '$got'; probe: $(head -c 400 "$WORK/trigger.out"))"
fi
if grep -q "\[hotkey\] $TID triggered by notification" "$WORK/trigger.out"; then
  pass "a triggered press is logged as one"
else
  fail "no 'triggered by notification' log line"
fi

echo
echo "=== registered hotkeys fire from a HID press by another process ==="
# Posted only under tool/lib/live-keys-gate.sh's rule (the header's part 3); every press goes through press().
KEYS="$WORK/synthetic-keys"

# live_gate: exit 0 = go (the throwaway is open and focused); else LIVE_STATUS says why not.
live_gate() {
  local mode locked=false raw_ms why pre
  mode="$(lkg_mode)"
  lkg_screen_locked && locked=true
  raw_ms="$(lkg_hid_idle_ms)"
  if [ "$raw_ms" -ge 0 ]; then lkg_effective_idle $(( raw_ms / 1000 )); else IDLE=-1; fi
  why="$(lkg_decide "$mode" "$locked" "$IDLE" "$LKG_IDLE_MIN")" || { LIVE_STATUS="skipped: $why"; return 1; }
  # One live-key test at a time (validate-live shares TextEdit and the front with us): held until cleanup.
  lkg_lock test-hotkeys || { LIVE_STATUS="skipped: $LKG_LOCK_WHY"; return 1; }
  # Only now anything is built or opened: an active owner costs nothing but the two reads above.
  lkg_helper_resolve "$ROOT" || { fail "build the validate-live helper"; LIVE_STATUS="skipped: the helper did not build"; return 1; }
  pre="$("$HELPER" preflight)"
  [[ "$pre" == *'"post_access":true'* ]] || { LIVE_STATUS="skipped: this process may not post events (Accessibility, the terminal's grant)"; return 1; }
  [[ "$pre" == *'"ax_trusted":true'* ]] || { LIVE_STATUS="skipped: this process may not read windows (Accessibility, the terminal's grant)"; return 1; }
  local rc=0
  lkg_swiftc -O "$ROOT/tool/synthetic-keys.swift" -o "$KEYS" >"$WORK/swiftc.err" 2>&1 || rc=$?
  [ "$rc" -eq 0 ] || { fail "build synthetic-keys ($(head -3 "$WORK/swiftc.err"))"; LIVE_STATUS="skipped: synthetic-keys did not build"; return 1; }
  FRONT_BEFORE="$(sed -n 's/.*"front_pid":\([0-9]*\).*/\1/p' <<< "$pre")"
  [ "$FRONT_BEFORE" != 0 ] || FRONT_BEFORE=""
  # The throwaway: an empty document in this run's private folder, named so validate-live's `leftovers` finds it.
  pgrep -x TextEdit >/dev/null || TE_WAS_RUNNING=0
  TE_TITLE="inkwire-validate-live-hotkeys-$(date +%Y%m%d-%H%M%S).txt"
  : > "$WORK/$TE_TITLE"
  open -a TextEdit "$WORK/$TE_TITLE"
  for _ in $(seq 1 40); do TE_PID="$(pgrep -x TextEdit | awk 'NR==1' || true)"; [ -n "$TE_PID" ] && break; sleep 0.25; done
  [ -n "$TE_PID" ] || { TE_TITLE=""; LIVE_STATUS="skipped: TextEdit did not start"; return 1; }
  "$HELPER" wait-window --pid "$TE_PID" --title "$TE_TITLE" --timeout 10 >/dev/null || { LIVE_STATUS="skipped: the throwaway window did not open"; return 1; }
  "$HELPER" focus --pid "$TE_PID" --title "$TE_TITLE" >/dev/null || { LIVE_STATUS="skipped: could not focus the throwaway window"; return 1; }
  # The person's last input, in ms: the reference for "real input since our last press".
  raw_ms="$(lkg_hid_idle_ms)"
  LAST_POST_MS=$(( $(lkg_now_ms) - raw_ms ))
  return 0
}

# press <synthetic-keys args>: re-check the person and the window, post, record. Exit 1 (nothing posted) = stop.
press() {
  local idle_ms since_ms g
  idle_ms="$(lkg_hid_idle_ms)"; since_ms=$(( $(lkg_now_ms) - LAST_POST_MS ))
  if lkg_real_input "$idle_ms" "$since_ms"; then
    LIVE_STATUS="aborted: real key or mouse input (HID idle ${idle_ms} ms, our last press ${since_ms} ms ago)"; return 1
  fi
  g="$("$HELPER" guard --pid "$TE_PID" --title "$TE_TITLE" 2>&1)" || { LIVE_STATUS="aborted: the guard refused ($g)"; return 1; }
  "$KEYS" "$@" >/dev/null
  lkg_record_post
}
# A key the probe itself posted at HID (a chain's key step, a paste's Cmd+V) resets HIDIdleTime too.
caused_post() { lkg_record_post; }

live_checks() {
  MARKER="$WORK/marker"
  sed "s|@MARKER@|$MARKER|g" "$FIXTURE" > "$WORK/hotkeys.toml"
  "$BIN" --probe-hotkeys --file "$WORK/hotkeys.toml" --seconds 12 --run >"$WORK/probe.out" 2>&1 &
  PROBE_PID=$!
  for _ in $(seq 1 30); do grep -q '^registered' "$WORK/probe.out" && break; sleep 0.1; done
  reg="$(grep '^registered' "$WORK/probe.out")"
  if [ "$reg" = "registered probe-j=ctrl+opt+shift+cmd+j probe-k=ctrl+opt+shift+cmd+k probe-m=ctrl+opt+shift+cmd+m" ]; then
    pass "registers the enabled entries only, chords canonical"
  else
    fail "registration line (got: $(cat "$WORK/probe.out"))"
  fi
  press 38 --mods cmd,opt,ctrl,shift || return 0      # J
  sleep 0.5
  press 40,40 --gap-ms 0 --mods cmd,opt,ctrl,shift || return 0   # K twice, inside the debounce
  sleep 0.5
  press 40 --mods cmd,opt,ctrl,shift || return 0      # K again, after it
  for _ in $(seq 1 30); do [ -f "$MARKER" ] && [ "$(wc -l < "$MARKER")" -ge 3 ] && break; sleep 0.1; done
  sleep 0.3
  got="$(tr '\n' '|' < "$MARKER" 2>/dev/null)"
  if [ "$got" = "j env-ok tmp=set|k|k|" ]; then
    pass "one command per press, entry env and TMPDIR passed, a repeat inside 250 ms ignored"
  else
    fail "commands run (want 'j env-ok tmp=set|k|k|', got '$got')"
  fi
  # Multi-press: four M taps 150 ms apart (the 4th past the last command), then one
  # more after the window has closed, which starts over at tap 1.
  : > "$MARKER"
  press 46,46,46,46 --gap-ms 150 --mods cmd,opt,ctrl,shift || return 0
  sleep 0.8
  press 46 --mods cmd,opt,ctrl,shift || return 0
  sleep 3.6
  got="$(tr '\n' '|' < "$MARKER" 2>/dev/null)"
  if [ "$got" = "m1|m2|m3|m1|m1-survived|" ]; then
    pass "multi-press: taps 1-3 run in turn, each stopping the last; a 4th is ignored; a late tap starts over"
  else
    fail "multi-press (want 'm1|m2|m3|m1|m1-survived|', got '$got')"
  fi
  stop_probes

  echo
  echo "=== chains and app scope through the shipped binary ==="
  # The front app's bundle id, one line: some apps (seen with com.xunlei.Thunder in front, 2026-12-25) make lsappinfo
  # print a [NULL] header and the key twice, and a multi-line value broke the fixture's sed and its TOML.
  FRONT="$(lsappinfo info -only bundleid "$(lsappinfo front)" | awk -F'"' '/bundleID=/ { print $2; exit }')"
  : > "$MARKER"
  sed "s|@MARKER@|$MARKER|g; s|@FRONT@|$FRONT|g" "$ROOT/tool/fixtures/hotkeys/hotkeys-steps.toml" > "$WORK/steps.toml"
  # The swallower: a probe that runs nothing holds the out-of-scope chord, so a
  # press the scoped entry does not take never reaches the front app.
  printf 'schema = 1\n[[hotkey]]\nid = "swallow-p"\nkeys = "ctrl+opt+shift+cmd+p"\nrun = ["/usr/bin/true"]\n[[hotkey]]\nid = "swallow-i"\nkeys = "ctrl+opt+shift+cmd+i"\nrun = ["/usr/bin/true"]\n' > "$WORK/swallow.toml"
  "$BIN" --probe-hotkeys --file "$WORK/swallow.toml" --seconds 8 >"$WORK/swallow.out" 2>&1 &
  SWALLOW_PID=$!
  "$BIN" --probe-hotkeys --file "$WORK/steps.toml" --seconds 8 --run >"$WORK/steps.out" 2>&1 &
  PROBE_PID=$!
  for _ in $(seq 1 30); do grep -q '^registered' "$WORK/steps.out" && grep -q '^registered' "$WORK/swallow.out" && break; sleep 0.1; done
  if grep -q "^registered .*probe-front=ctrl+opt+shift+cmd+n@$FRONT" "$WORK/steps.out"; then
    pass "a scoped entry is listed with its apps ($FRONT in front)"
  else
    fail "scoped registration line (got: $(cat "$WORK/steps.out"))"
  fi
  press 32 --mods cmd,opt,ctrl,shift || return 0     # U: the chain
  sleep 1.2
  caused_post   # the chain's own key step was posted at HID by the probe inside that 1.2 s
  got="$(tr '\n' '|' < "$MARKER" 2>/dev/null)"
  if [ "$got" = "c1 env-ok $HOME/tilde-arg|k|c2|" ]; then
    pass "a chain runs its steps in order (run > posted key > delay > run) with the entry env and ~/ expanded in a later argument, and a failing step drops the rest"
  else
    fail "chain order (want 'c1 env-ok $HOME/tilde-arg|k|c2|', got '$got')"
  fi
  if grep -q 'probe-chain chain \*\*\* FAILED .*step #5 (run sh): exit 3 -- rest of the chain dropped' "$WORK/steps.out"; then
    pass "the failing step is logged by number and kind"
  else
    fail "failing-step log line (got: $(grep 'probe-chain chain' "$WORK/steps.out"))"
  fi
  : > "$MARKER"
  press 45 --mods cmd,opt,ctrl,shift || return 0     # N: scoped to the front app
  sleep 0.5
  press 35 --mods cmd,opt,ctrl,shift || return 0     # P: scoped to an app not in front
  sleep 0.6
  got="$(tr '\n' '|' < "$MARKER" 2>/dev/null)"
  if [ "$got" = "front|" ] && grep -q '^fired swallow-p' "$WORK/swallow.out"; then
    pass "an app-scoped entry fires with its app in front and not with another app in front"
  else
    fail "app scope (want 'front|' and the swallower firing; got '$got', swallower: $(grep -c '^fired' "$WORK/swallow.out"))"
  fi
  : > "$MARKER"
  press 34 --mods cmd,opt,ctrl,shift || return 0      # Hyper+I without Fn: the swallower's
  sleep 0.5
  press 34 --mods cmd,opt,ctrl,shift,fn || return 0   # with Fn: probe-fn's
  sleep 0.6
  got="$(tr '\n' '|' < "$MARKER" 2>/dev/null)"
  if [ "$got" = "fn|" ] && [ "$(grep -c '^fired swallow-i' "$WORK/swallow.out")" = 1 ] \
     && grep -q "probe-fn=ctrl+opt+shift+cmd+fn+i" "$WORK/steps.out"; then
    pass "an fn+ chord (Carbon Fn bit) fires on a press carrying maskSecondaryFn, not on the same chord without it"
  else
    fail "fn chord (want 'fn|' and the swallower once; got '$got', swallower: $(grep -c '^fired swallow-i' "$WORK/swallow.out"))"
  fi
  stop_probes

  # paste_output: a witness holding Cmd+V records the clipboard at the paste; the
  # chain must then restore the clipboard (compared by hash, never printed). No other suite may use the clipboard
  # between the two reads (lib/clipboard-lock.sh).
  clip_lock test-hotkeys || { fail "paste_output: $CLIP_LOCK_WHY"; LIVE_STATUS="aborted: $CLIP_LOCK_WHY"; return 0; }
  CLIP_BEFORE="$(pbpaste 2>/dev/null | shasum | cut -c1-16)"
  printf 'schema = 1\n[[hotkey]]\nid = "witness-v"\nkeys = "cmd+v"\nrun = ["/bin/sh", "-c", "pbpaste > %s"]\n' "$WORK/pasted" > "$WORK/witness-v.toml"
  "$BIN" --probe-hotkeys --file "$WORK/witness-v.toml" --seconds 5 --run >"$WORK/witness-v.out" 2>&1 &
  WITNESS_PID=$!
  "$BIN" --probe-hotkeys --file "$WORK/steps.toml" --seconds 5 --run >"$WORK/po.out" 2>&1 &
  PROBE_PID=$!
  for _ in $(seq 1 30); do grep -q '^registered' "$WORK/po.out" && grep -q '^registered' "$WORK/witness-v.out" && break; sleep 0.1; done
  press 31 --mods cmd,opt,ctrl,shift || return 0      # O: paste_output
  sleep 1.2
  caused_post   # the paste's Cmd+V was posted at HID by the probe inside that 1.2 s
  CLIP_AFTER="$(pbpaste 2>/dev/null | shasum | cut -c1-16)"
  if [ "$(cat "$WORK/pasted" 2>/dev/null)" = "stamp-ok" ] && [ "$CLIP_BEFORE" = "$CLIP_AFTER" ]; then
    pass "paste_output pastes what the command printed, and the clipboard is restored afterwards"
  else
    fail "paste_output (pasted '$(cat "$WORK/pasted" 2>/dev/null)', clipboard restored: $([ "$CLIP_BEFORE" = "$CLIP_AFTER" ] && echo yes || echo NO))"
  fi
  stop_probes
  clip_unlock

  # The chooser: --choose 2 picks the second choice instead of showing the menu.
  : > "$MARKER"
  "$BIN" --probe-hotkeys --file "$WORK/steps.toml" --seconds 4 --run --choose 2 >"$WORK/choose.out" 2>&1 &
  PROBE_PID=$!
  for _ in $(seq 1 30); do grep -q '^registered' "$WORK/choose.out" && break; sleep 0.1; done
  press 16 --mods cmd,opt,ctrl,shift || return 0      # Y: the chooser
  sleep 0.8
  got="$(tr '\n' '|' < "$MARKER" 2>/dev/null)"
  if [ "$got" = "choice2|" ] && grep -q "probe-choice (ctrl+opt+shift+cmd+y) chose 'second'" "$WORK/choose.out"; then
    pass "a [[hotkey.choice]] press runs the chosen command (and logs the label)"
  else
    fail "chooser (want 'choice2|', got '$got'; log: $(grep probe-choice "$WORK/choose.out" | tail -1))"
  fi
  stop_probes
}

if live_gate; then
  done0=$((PASS + FAIL))
  live_checks
  stop_probes
  clip_unlock   # a stop inside the clipboard section leaves it held until here
  ran=$((PASS + FAIL - done0))
  if [ -z "$LIVE_STATUS" ]; then
    # Real input after the last press, before its result was read, may have disturbed it.
    idle_ms="$(lkg_hid_idle_ms)"; since_ms=$(( $(lkg_now_ms) - LAST_POST_MS ))
    if lkg_real_input "$idle_ms" "$since_ms"; then LIVE_STATUS="aborted: real key or mouse input after the last press (the results above stand)"
    else LIVE_STATUS="ran"; fi
  else
    skip "$((LIVE_CHECKS - ran)) of $LIVE_CHECKS HID-press checks not run: ${LIVE_STATUS}"
  fi
  close_throwaway
else
  skip "the $LIVE_CHECKS HID-press checks: ${LIVE_STATUS#skipped: }"
fi

echo
echo "hotkeys: $PASS passed, $FAIL failed, $SKIP skipped"
echo "LIVE: $LIVE_STATUS"
[ "$FAIL" -eq 0 ] || exit 1
if [ "$(lkg_mode)" = require ] && [ "$LIVE_STATUS" != ran ]; then exit 10; fi
exit 0

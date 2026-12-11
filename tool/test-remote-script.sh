#!/usr/bin/env bash
# shellcheck disable=SC2016  # stub bodies are single-quoted scripts: their $vars expand when the STUB runs.
# test-remote-script -- run the generated sway insert script against stubs.
#
# WHAT IS UNDER TEST
# The bash script RemoteInsertScript.build() generates (via the shipped
# `dictation --probe-remote-script`), executed LOCALLY with every sway-side tool
# replaced by a logging stub: swaymsg, tmux, wtype, wl-copy, wl-paste, ps. jq is
# the real one. So the script's decisions -- which tier, what it pastes where,
# when it restores a clipboard, when it refuses -- are proven without touching
# a real Linux machine or anyone's display.
#
# What the stubs cannot prove (that foot really pastes on Shift+Insert, that
# tmux really wraps paste-buffer -p): a live run against a real sway session.
#
# Run: bash tool/test-remote-script.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
FIX="$ROOT/tool/fixtures/snippets-synthetic.toml"
# The remote host runs bash 5; prefer a bash 5 here too, fall back to macOS's 3.2.
RUNBASH="${BASH_FOR_TEST:-/opt/homebrew/bin/bash}"
[ -x "$RUNBASH" ] || RUNBASH=/bin/bash

TMP="$(mktemp -d)"
# The stub wl-copy's residents (sleeps holding the fds they inherited) of the case in flight.
kill_residents() { [ -n "${STATE:-}" ] && [ -f "$STATE/residents" ] && xargs kill < "$STATE/residents" 2>/dev/null; return 0; }
trap 'kill_residents; rm -rf "$TMP"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
fail() { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }

# ── stubs ────────────────────────────────────────────────────────────────────
# Each stub body is a whole script, single-quoted ON PURPOSE: its $vars must
# expand when the stub RUNS, not when this file writes it.
STUBS="$TMP/bin"; mkdir -p "$STUBS"
stub() { printf '#!%s\n%s\n' "$RUNBASH" "$2" > "$STUBS/$1"; chmod +x "$STUBS/$1"; }

stub swaymsg '
if [ "${STUB_FPID:-0}" = 0 ]; then echo "{\"type\":\"root\",\"nodes\":[{\"type\":\"workspace\",\"focused\":true,\"nodes\":[]}]}"; exit 0; fi
printf "{\"type\":\"root\",\"nodes\":[{\"type\":\"workspace\",\"nodes\":[{\"type\":\"con\",\"focused\":true,\"pid\":%s,\"app_id\":\"%s\"}]}]}\n" "$STUB_FPID" "$STUB_APP"'

stub ps '
# ps -o ppid= -p PID   -> from STUB_PPIDS "pid:ppid ..."
# ps -o comm= -p PID   -> from STUB_COMMS "pid:comm ..." (default: zsh)
pid="${@: -1}"
case "$*" in
  *comm=*) for pair in ${STUB_COMMS:-}; do [ "${pair%%:*}" = "$pid" ] && { echo "${pair#*:}"; exit 0; }; done; echo zsh; exit 0 ;;
esac
for pair in ${STUB_PPIDS:-}; do [ "${pair%%:*}" = "$pid" ] && { echo " ${pair#*:}"; exit 0; }; done
exit 1'

stub tmux '
echo "tmux $*" >> "$STUB_STATE/calls.log"
[ "$1" = -L ] && shift 2
case "$1" in
  list-clients) for c in ${STUB_TMUX_CLIENTS:-}; do echo "$c /dev/pts/$c"; done ;;
  display-message) echo "%7" ;;
  load-buffer) cat > "$STUB_STATE/tmux-buffer" ;;
  paste-buffer) cat "$STUB_STATE/tmux-buffer" >> "$STUB_STATE/pane" ;;
esac
exit 0'

stub wtype '
if [ "$*" = "-" ]; then echo "wtype - <$(cat)>" >> "$STUB_STATE/calls.log"; else echo "wtype $*" >> "$STUB_STATE/calls.log"; fi
case " $* " in *" -k v "*) [ -n "${STUB_OPERATOR_COPIES:-}" ] && printf NEWER > "$STUB_STATE/sel-clipboard" ;; esac
case " $* " in *" -k Insert "*) [ -n "${STUB_WTYPE_FAIL_INSERT:-}" ] && exit 1 ;; esac
exit 0'

stub wl-copy '
sel=clipboard; clear=0
for a in "$@"; do case "$a" in --primary|-p) sel=primary ;; --clear|-c) clear=1 ;; esac; done
if [ "$clear" = 1 ]; then rm -f "$STUB_STATE/sel-$sel"; echo "wl-copy clear $sel" >> "$STUB_STATE/calls.log"; exit 0; fi
cat > "$STUB_STATE/sel-$sel"; rm -f "$STUB_STATE/types-$sel"
[ -f "$STUB_STATE/first-set-$sel.lock" ] || { cp "$STUB_STATE/sel-$sel" "$STUB_STATE/payload-$sel"; : > "$STUB_STATE/first-set-$sel.lock"; }
echo "wl-copy set $sel" >> "$STUB_STATE/calls.log"
# Like the real one, stay resident holding whatever fds we inherited: if the
# script does not detach wl-copy from its stdout/stderr, the caller waits for it.
# The runner reads whether it did from this resident, not from a clock (run()).
sleep "${STUB_RESIDENT_S:-20}" &
echo $! >> "$STUB_STATE/residents"'

stub wl-paste '
sel=clipboard; list=0
for a in "$@"; do case "$a" in --primary|-p) sel=primary ;; --list-types|-l) list=1 ;; esac; done
if [ "$list" = 1 ]; then
  if [ -f "$STUB_STATE/types-$sel" ]; then cat "$STUB_STATE/types-$sel"; elif [ -f "$STUB_STATE/sel-$sel" ]; then echo "text/plain;charset=utf-8"; fi
  exit 0
fi
[ -f "$STUB_STATE/sel-$sel" ] || exit 1
cat "$STUB_STATE/sel-$sel"'

# Same stubs minus wtype, for the missing-tool refusal.
NOWTYPE="$TMP/bin-nowtype"; mkdir -p "$NOWTYPE"; cp "$STUBS"/* "$NOWTYPE"/; rm "$NOWTYPE/wtype"

# ── runner ───────────────────────────────────────────────────────────────────
# run <name> <trigger> <payload-stdin-file> <probe flags...>   (env via exported STUB_*)
RC=0; OUT=""; ELAPSED=0; HELD=0
run() {
  local trig="$1" payload="$2" t0 t1; shift 2
  STATE="$TMP/state"; rm -rf "$STATE"; mkdir -p "$STATE"; : > "$STATE/calls.log"
  [ -n "${SEED_CLIP:-}" ] && printf '%s' "$SEED_CLIP" > "$STATE/sel-clipboard"
  [ -n "${SEED_TYPES:-}" ] && printf '%s\n' "$SEED_TYPES" > "$STATE/types-clipboard"
  "$BIN" --probe-remote-script --from "$FIX" --trigger "$trig" "$@" > "$TMP/script.sh" 2>/dev/null
  RC=0
  t0=$(perl -MTime::HiRes=time -e 'printf "%.0f", time*1000')
  # stdout AND stderr captured: a wl-copy left holding either would make this
  # wait for the stub daemon (4 s), exactly as ssh waited on the remote host.
  OUT="$(env -i HOME="$HOME" PATH="${STUBPATH:-$STUBS}:/usr/bin:/bin" STUB_STATE="$STATE" \
           STUB_FPID="${STUB_FPID:-0}" STUB_APP="${STUB_APP:-}" STUB_PPIDS="${STUB_PPIDS:-}" \
           STUB_COMMS="${STUB_COMMS:-}" STUB_TMUX_CLIENTS="${STUB_TMUX_CLIENTS:-}" \
           STUB_OPERATOR_COPIES="${STUB_OPERATOR_COPIES:-}" STUB_WTYPE_FAIL_INSERT="${STUB_WTYPE_FAIL_INSERT:-}" \
           "$RUNBASH" "$TMP/script.sh" < "$payload" 2>&1)" || RC=$?
  t1=$(perl -MTime::HiRes=time -e 'printf "%.0f", time*1000')
  ELAPSED=$((t1 - t0))
  # Held: the script returned only once a resident wl-copy had exited, i.e. it waited on that resident's fds (its
  # 20 s are far past any run, loaded or not). A resident still running at the return proves it was not waited for.
  # (Until 2026-11-30 this was a 3800 ms wall-clock bound, which a correct script missed under a loaded gate.)
  HELD=0
  if [ -f "$STATE/residents" ]; then
    local pid
    while read -r pid; do kill -0 "$pid" 2>/dev/null || HELD=1; done < "$STATE/residents"
  fi
  kill_residents
}
has_call() { case "$(cat "$STATE/calls.log")" in *"$1"*) return 0 ;; *) return 1 ;; esac; }
same_bytes() { cmp -s "$1" "$2"; }

printf 'SYNTH-ALPHA line one\nline two\0' > "$TMP/p-alpha"
printf 'SYNTH-CHARLIE\0' > "$TMP/p-charlie"
printf 'synth typed text\0' > "$TMP/p-typed"
printf 'SYNTH-ALPHA line one\nline two' > "$TMP/want-alpha"
printf 'SYNTH-CHARLIE' > "$TMP/want-charlie"
: > "$TMP/p-empty"

echo "=== generated sway insert script (stubbed tools, $("$RUNBASH" -c 'echo $BASH_VERSION')) ==="

# S1 foot, no tmux -> primary selection + Shift+Insert, selection cleared after. HELD catches a wl-copy left holding
# stdout or stderr (the script then waits for the stub's resident). Not a time bound: the 3800 ms one failed correct
# runs at 4998 and 8342 ms under a loaded gate (2026-11-29), and the 4 s resident it was set against overlaps them.
export STUB_FPID=3000 STUB_APP=foot STUB_PPIDS="" STUB_TMUX_CLIENTS=""
run tqa "$TMP/p-alpha" --no-screen-state-check
if [ "$RC" -eq 0 ] && [[ "$OUT" == *"tier:primary app:foot"* ]] && same_bytes "$STATE/payload-primary" "$TMP/want-alpha" \
   && has_call "wtype -M shift -k Insert -m shift" && [ ! -f "$STATE/sel-primary" ] && ! has_call "set clipboard" \
   && [ "$HELD" = 0 ]; then
  pass "foot -> primary selection, exact bytes, Shift+Insert, cleared, CLIPBOARD untouched, no wait on a resident wl-copy (${ELAPSED} ms)"
else fail "foot -> primary (rc=$RC elapsed=${ELAPSED} ms, waited for the resident wl-copy: $HELD; out=$OUT)"; sed 's/^/        /' "$STATE/calls.log"; fi

# S2 foot hosting a tmux client -> tmux tier, no selection touched
export STUB_FPID=3000 STUB_APP=foot STUB_PPIDS="4242:4100 4100:3000" STUB_TMUX_CLIENTS="4242"
run tqc "$TMP/p-charlie" --no-screen-state-check
printf 'SYNTH-CHARLIE\n' > "$TMP/want-pane"
if [ "$RC" -eq 0 ] && [[ "$OUT" == *"tier:tmux"* ]] && has_call "paste-buffer -p -d -b" \
   && has_call "send-keys -t %7 -N 1 Enter" && has_call "paste-buffer -p -r -d" \
   && has_call "send-keys -t %7 -N 3 Left" && same_bytes "$STATE/pane" "$TMP/want-pane" && ! has_call "wl-copy"; then
  pass "tmux client in focused foot -> paste-buffer -p; Shift+Return as bracketed LF; 3 Lefts coalesced"
else fail "tmux tier (rc=$RC out=$OUT)"; sed 's/^/        /' "$STATE/calls.log"; fi

# S3 two tmux clients both under the focused window -> ambiguous -> primary, not a guess
export STUB_FPID=3000 STUB_APP=foot STUB_PPIDS="4242:3000 4343:3000" STUB_TMUX_CLIENTS="4242 4343"
run tqa "$TMP/p-alpha" --no-screen-state-check
if [ "$RC" -eq 0 ] && [[ "$OUT" == *"tier:primary"*"tmuxclients:2"* ]]; then
  pass "ambiguous tmux (2 clients) -> primary tier instead of guessing a pane"
else fail "ambiguous tmux (rc=$RC out=$OUT)"; fi

# S4 non-terminal app -> CLIPBOARD + Ctrl+V, previous clipboard restored
export STUB_FPID=5000 STUB_APP=firefox STUB_PPIDS="" STUB_TMUX_CLIENTS=""
SEED_CLIP="OLD-CLIPBOARD" run tqc "$TMP/p-charlie" --no-screen-state-check
if [ "$RC" -eq 0 ] && [[ "$OUT" == *"tier:clip app:firefox"* ]] && same_bytes "$STATE/payload-clipboard" "$TMP/want-charlie" \
   && has_call "wtype -M ctrl -k v -m ctrl" && [ "$(cat "$STATE/sel-clipboard")" = "OLD-CLIPBOARD" ] \
   && [ "$HELD" = 0 ]; then
  pass "non-terminal -> clipboard + Ctrl+V, previous clipboard restored, no hang on a resident wl-copy (${ELAPSED} ms)"
else fail "clip tier restore (rc=$RC ${ELAPSED}ms, waited for the resident wl-copy: $HELD; out=$OUT)"; sed 's/^/        /' "$STATE/calls.log"; fi

# S5 the operator copies something during the paste window -> NOT overwritten
STUB_OPERATOR_COPIES=1 SEED_CLIP="OLD-CLIPBOARD" run tqc "$TMP/p-charlie" --no-screen-state-check
if [ "$RC" -eq 0 ] && [ "$(cat "$STATE/sel-clipboard")" = "NEWER" ]; then
  pass "compare-then-restore: a newer copy by the operator survives"
else fail "compare-then-restore (clipboard now: $(cat "$STATE/sel-clipboard" 2>/dev/null))"; fi

# S6 empty clipboard before -> cleared after, not left holding the snippet
run tqc "$TMP/p-charlie" --no-screen-state-check
if [ "$RC" -eq 0 ] && [ ! -f "$STATE/sel-clipboard" ]; then
  pass "empty clipboard before -> cleared after (snippet not left behind)"
else fail "clip tier clear (rc=$RC)"; fi

# S7 remote-erase fallback: N BackSpaces in ONE wtype call, before the paste
export STUB_FPID=3000 STUB_APP=foot
run tqa "$TMP/p-alpha" --no-screen-state-check --erase remote
first_wtype="$(awk '/^wtype/{print; exit}' "$STATE/calls.log")"
if [ "$RC" -eq 0 ] && [ "$first_wtype" = "wtype -k BackSpace -k BackSpace -k BackSpace" ]; then
  pass "--erase remote -> 3 BackSpaces in one wtype call, first"
else fail "--erase remote (first wtype: $first_wtype)"; fi

# S8 Type Custom Text -> typed with wtype, not pasted
run tqd "$TMP/p-typed" --no-screen-state-check
if [ "$RC" -eq 0 ] && has_call "wtype - <synth typed text>" && ! has_call "wl-copy"; then
  pass "Type Custom Text -> wtype keystrokes, no selection"
else fail "type step (rc=$RC)"; sed 's/^/        /' "$STATE/calls.log"; fi

# S9 a DIFFERENT foot window, spawned from the focused one, hosts the tmux
# client: the walk must stop at that foot -> primary, never paste into it
export STUB_FPID=3000 STUB_APP=foot STUB_PPIDS="4242:4100 4100:4050 4050:3000" STUB_COMMS="4050:foot" STUB_TMUX_CLIENTS="4242"
run tqc "$TMP/p-charlie" --no-screen-state-check
if [ "$RC" -eq 0 ] && [[ "$OUT" == *"tier:primary"*"tmuxclients:0"* ]] && ! has_call "paste-buffer"; then
  pass "tmux client in a child foot window is NOT the focused window -> primary"
else fail "nested foot (rc=$RC out=$OUT)"; sed 's/^/        /' "$STATE/calls.log"; fi
export STUB_COMMS=""

# S10 multi-window terminal (ghostty: one pid, many windows) never gets tmux
export STUB_FPID=3000 STUB_APP=com.mitchellh.ghostty STUB_PPIDS="4242:3000" STUB_TMUX_CLIENTS="4242"
run tqa "$TMP/p-alpha" --no-screen-state-check
if [ "$RC" -eq 0 ] && [[ "$OUT" == *"tier:primary"* ]] && ! has_call "paste-buffer"; then
  pass "multi-window terminal (ghostty) -> primary, never a guessed tmux pane"
else fail "ghostty tier (rc=$RC out=$OUT)"; fi

# S11 clip tier over a NON-TEXT clipboard (an image): refuse, do not destroy
export STUB_FPID=5000 STUB_APP=firefox STUB_PPIDS="" STUB_TMUX_CLIENTS=""
SEED_TYPES="image/png" run tqa "$TMP/p-alpha" --no-screen-state-check
if [ "$RC" -eq 21 ] && [[ "$OUT" == *"abort:clip-non-text"* ]] && [ -f "$STATE/types-clipboard" ] && ! has_call "wl-copy"; then
  pass "image on the clipboard -> refused (exit 21), image left intact"
else fail "clip non-text (rc=$RC out=$OUT)"; sed 's/^/        /' "$STATE/calls.log"; fi

# S12 the first failed step stops the macro: no Return after a failed paste
export STUB_FPID=3000 STUB_APP=foot
STUB_WTYPE_FAIL_INSERT=1 run tqc "$TMP/p-charlie" --no-screen-state-check
if [ "$RC" -eq 21 ] && [[ "$OUT" == *"abort:step:paste"* ]] && ! has_call "wtype -k Return" && [ ! -f "$STATE/sel-primary" ]; then
  pass "failed paste stops the macro (no Return sent) and still clears the selection"
else fail "failed step (rc=$RC out=$OUT)"; sed 's/^/        /' "$STATE/calls.log"; fi

# S13 Type Custom Text in the tmux tier: non-bracketed paste-buffer, never argv
export STUB_FPID=3000 STUB_APP=foot STUB_PPIDS="4242:3000" STUB_TMUX_CLIENTS="4242"
run tqd "$TMP/p-typed" --no-screen-state-check
if [ "$RC" -eq 0 ] && has_call "paste-buffer -d -b" && ! has_call "paste-buffer -p -d" && ! has_call "send-keys -t %7 -l"; then
  pass "tmux typing via non-bracketed paste-buffer (text never in tmux argv)"
else fail "tmux type step (rc=$RC out=$OUT)"; sed 's/^/        /' "$STATE/calls.log"; fi

# ── refusals: each must type NOTHING ─────────────────────────────────────────
export STUB_FPID=0 STUB_APP=""
run tqa "$TMP/p-alpha" --no-screen-state-check
if [ "$RC" -eq 11 ] && [[ "$OUT" == *"abort:no-focused-window"* ]] && ! has_call "wtype"; then
  pass "no focused window -> exit 11, nothing typed"
else fail "no focused window (rc=$RC out=$OUT)"; fi

export STUB_FPID=3000 STUB_APP=foot
run tqa "$TMP/p-empty" --no-screen-state-check
if [ "$RC" -eq 14 ] && [[ "$OUT" == *"abort:payload"* ]] && ! has_call "wtype"; then
  pass "missing payload on stdin -> exit 14, nothing typed"
else fail "missing payload (rc=$RC out=$OUT)"; fi

# The screen-state veto is ON unless a test turns it off. /run/user/1001 does
# not exist on this Mac, so this also proves "unreadable -> refuse".
run tqa "$TMP/p-alpha"
if [ "$RC" -eq 10 ] && [[ "$OUT" == *"abort:screen-state:unknown"* ]] && ! has_call "wtype"; then
  pass "screen-state unreadable -> exit 10, nothing typed (fail closed)"
else fail "screen-state veto (rc=$RC out=$OUT)"; fi

STUBPATH="$NOWTYPE" run tqa "$TMP/p-alpha" --no-screen-state-check
if [ "$RC" -eq 12 ] && [[ "$OUT" == *"abort:missing:wtype"* ]]; then
  pass "missing wtype -> exit 12"
else fail "missing tool (rc=$RC out=$OUT)"; fi

# ── the script itself ────────────────────────────────────────────────────────
leak=0
for u in tqa tqb tqc tqd tqo tqs; do
  s="$("$BIN" --probe-remote-script --from "$FIX" --trigger "$u" 2>/dev/null)"
  case "$s" in *SYNTH-*|*"synth typed"*|*PROJECT_NAME*) leak=1 ;; esac
  printf '%s' "$s" | "$RUNBASH" -n || leak=2
done
if [ "$leak" -eq 0 ]; then pass "scripts parse (bash -n) and never contain payload text"
else fail "script leak/parse check ($leak)"; fi

s="$("$BIN" --probe-remote-script --from "$FIX" --trigger tqa --tmux-socket-name 'x;touch /tmp/pwn' 2>/dev/null)"
s2="$("$BIN" --probe-remote-script --from "$FIX" --trigger tqa --tmux-socket-name inkwire-probe 2>/dev/null)"
if [[ "$s" == *"TM=(tmux )"* ]] && [[ "$s2" == *"TM=(tmux -L inkwire-probe)"* ]]; then
  pass "tmux socket name is validated (injection attempt dropped)"
else fail "tmux socket name validation"; fi

echo
echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

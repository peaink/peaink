#!/usr/bin/env bash
# test-cancel -- the pill's cancel control throws a dictation away at every stage before the paste (item 473).
#
# WHAT IS UNDER TEST (`--probe-cancel`, the shipped engine and pill, no microphone)
#   One dictation per run in a process of its own, against the local fake (never OpenAI, never the real sign-in),
#   delivered DRY into a file (nothing typed or pasted), its audio a sentence `say` writes to a file (never played)
#   fed through the recorder's test seam. The cancel is a click on the pill's control through the pill's own hit
#   test (the code a person's click runs), except while the microphone opens, when no control shows yet and the
#   `cancel` action is called as any trigger would. The owner's decisions (2026-12-11): while recording the audio is
#   dropped and nothing is uploaded; while transcribing or polishing the request in flight is aborted (the socket
#   closed, not just ignored) and nothing is pasted.
#
#   - starting:     no transcription request; no recording pill after the cancel; the recorder's thread has ended;
#                   no audio file left.
#   - recording:    the control was hit; no transcription request; the recording pill gone within GONE_MS; nothing
#                   delivered; the recorder's thread has ended; no audio file left; the memory held after the run
#                   within IDLE_KIB of the idle pill's and the live allocations within LIVE_KIB; the most it held over
#                   the idle pill at most what the uncancelled run did plus PEAK_SLACK_KIB. Run once more with a
#                   planted leak of PLANT_KIB, which all three must catch. Held memory, not the footprint
#                   (2026-12-29): the system's page scan adds up to 2 MB to a footprint and its lifetime peak with
#                   nothing allocated (test-gpt-memory.sh's header); runs left at rest for 50 s, so that it reaches them,
#                   read about +2600 KiB, against about +750.
#   - transcribing: the fake (scenario slow-transcribe, answering after 5 s) logs the client closing the connection;
#                   nothing delivered in the 10 s after the fake would have answered; no audio file left.
#   - polishing:    the same for the polish request (scenario slow-polish).
#   - the × through Accessibility (2026-12-12; skipped without Accessibility): while transcribing and while polishing,
#                   a probe not cancelled is read by validate-live's helper (cancel-point, read only): its view carries
#                   the Cancel action, the pill is the transcribing one (88 high or more) and topmost at the × (the
#                   pills of suites running beside it from the same build passed over, item 593); a silent recording's "nothing heard" pill carries none and is shorter.
#   - --real-click (opt-in, gated like every live-key test: tool/lib/live-keys-gate.sh): a left click posted at the
#                   control's place on screen, only when the pill's window is topmost there; the frontmost app's pid
#                   is the same before and after (the pill takes the click without taking focus). Recording,
#                   transcribing and polishing (the last two since 2026-12-12: the request in flight closed, nothing
#                   delivered).
# Run: bash tool/test-cancel.sh [--real-click]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

REAL=0; [ "${1:-}" = --real-click ] && REAL=1
# The bounds, each overridable (INVENTED-FALLBACK-OK: test thresholds, not display values): IDLE_KIB is
# test-dictation-settle.sh's; PEAK_SLACK_KIB the run-to-run noise allowed on a peak; GONE_MS the owner's 1 s.
IDLE_KIB="${IDLE_KIB:-2048}"   # measured +930..+1150 held (the frameworks' first use; 12 cancels in one process: flat)
LIVE_KIB="${LIVE_KIB:-1024}"   # measured +650..+680
PLANT_KIB=2048
PEAK_SLACK_KIB="${PEAK_SLACK_KIB:-256}"
GONE_MS="${GONE_MS:-1000}"
W="$(mktemp -d)"; SP=""
PROBE_PID=""
trap '[ -n "$SP" ] && kill "$SP" 2>/dev/null; [ -n "$PROBE_PID" ] && { kill "$PROBE_PID" 2>/dev/null || true; }; rm -rf "$W"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }
check() { if [ "$1" = true ]; then pass "$2"; else fail "$2 (${3:-})"; fi; }

SENTENCE="The quick brown fox jumps over the lazy dog while the bridge records a passage for the cancel test."
say -o "$W/speech.wav" --data-format=LEI16@16000 "$SENTENCE $SENTENCE $SENTENCE"
b64() { base64 | tr '+/' '-_' | tr -d '='; }
token="$(printf '{"alg":"none"}' | b64).$(printf '{"exp":%s}' $(( $(date +%s) + 864000 )) | b64).sig"

# start NAME SCENARIO PROBE-ARGS...: a fake of its own, scratch folders of its own, one probe started in the background
# (PROBE_PID); finish NAME waits for it. Its JSON in $W/NAME.json, the fake's requests in $W/NAME.req, its log in
# $W/NAME/log. run NAME SCENARIO PROBE-ARGS... is both.
start() {
  local name="$1" scenario="$2"; shift 2
  local d="$W/$name"
  mkdir -p "$d/codex-home" "$d/cfg" "$d/state" "$d/local"
  chmod 700 "$d" "$d/codex-home" "$d/cfg" "$d/state" "$d/local"
  printf '{"auth_mode":"chatgpt","tokens":{"access_token":"%s","account_id":"acct-probe","id_token":"x","refresh_token":"rt-1"}}' "$token" > "$d/codex-home/auth.json"
  chmod 600 "$d/codex-home/auth.json"
  : > "$W/$name.req"; : > "$d/log"
  bun "$ROOT/tool/lib/gpt-dictate-fake-server.ts" "$scenario" "$W/$name.req" > "$d/server.out" 2>&1 &
  SP=$!
  for _ in $(seq 1 50); do grep -q '^NEW_ACCESS ' "$d/server.out" 2>/dev/null && break; sleep 0.1; done
  local port; port="$(awk '/^PORT /{print $2}' "$d/server.out")"
  [ -n "$port" ] || { fail "$name: the fake server did not start: $(cat "$d/server.out")"; return 1; }
  DICTATION_GPT_CODEX_HOME="$d/codex-home" DICTATION_CONFIG_DIR="$d/cfg" DICTATION_STATE_DIR="$d/state" \
  DICTATION_LOCAL_STATE_DIR="$d/local" DICTATION_LOG_PATH="$d/log" \
  DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$port/backend-api/transcribe" \
  DICTATION_GPT_POLISH_URL="http://127.0.0.1:$port/backend-api/codex/responses" \
  DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$port/oauth/token" \
  DICTATION_POLISH_MODELS_URL="http://127.0.0.1:$port/backend-api/codex/models" \
  DICTATION_GPT_DICTATION_LOG="$d/corpus.jsonl" DICTATION_CUES=off \
    "$BIN" "$@" --from-wav "${FROM_WAV:-$W/speech.wav}" --deliver-file "$d/delivered.jsonl" > "$W/$name.json" 2>"$d/stderr" &
  PROBE_PID=$!
}
finish() {
  local name="$1" d="$W/$1" rc=0
  wait "$PROBE_PID" || rc=$?
  PROBE_PID=""
  kill "$SP" 2>/dev/null || true; wait "$SP" 2>/dev/null || true; SP=""
  if [ "$rc" -ne 0 ] || ! [ -s "$W/$name.json" ]; then
    fail "$name: the probe gave no result (exit $rc): $(tail -2 "$d/stderr")"
    return 1
  fi
}
run() { start "$@" && finish "$1"; }
# field NAME EXPR: a JS expression over the probe's JSON (d) and its phases (p, by name).
field() { bun -e 'const d = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")); const p = Object.fromEntries(d.phases.map((x) => [x.phase, x])); console.log(String(eval(process.argv[2])));' "$W/$1.json" "$2"; }
# memory NAME: KiB over the idle pill: held after the run, live allocations after it, the most held on the way.
memory() { field "$1" '[p.after.held_kib - p.idle.held_kib, p.after.live_kib - p.idle.live_kib, d.held_peak_kib - p.idle.held_kib].join(" ")'; }
requests() { grep -c "\"path\":\"$2\"" "$W/$1.req" || true; }
aborted() { grep -c "\"client_aborted\":\"$2\"" "$W/$1.req" || true; }

# ONLY_REAL=1 (with --real-click): the real click alone, for a rerun of just that check.
if [ "${ONLY_REAL:-0}" = 1 ]; then REAL=1; fi
echo "=== the baseline: one dictation, not cancelled ==="
if [ "${ONLY_REAL:-0}" != 1 ] && run none fresh --probe-cancel none --record 2; then
  check "$(field none 'd.delivered === 1')" "the uncancelled dictation was delivered (the harness works)" "delivered $(field none d.delivered)"
  read -r _ _ base_peak <<<"$(memory none)"
  echo "  uncancelled: at most +${base_peak} KiB held over the idle pill"
fi

echo "=== cancelled while the microphone opens ==="
if [ "${ONLY_REAL:-0}" != 1 ] && run starting fresh --probe-cancel starting; then
  check "$([ "$(requests starting /backend-api/transcribe)" = 0 ] && echo true)" "no transcription request" "$(requests starting /backend-api/transcribe) requests"
  check "$(field starting '!d.recording_pill_after_cancel && d.mode_at_end !== "recording"')" "no recording pill after the cancel (the Ready -> show_recording race)" "mode at end $(field starting d.mode_at_end)"
  check "$(field starting 'd.recorder_threads === 0')" "the recorder's thread has ended" "$(field starting d.recorder_threads) running"
  check "$(field starting 'd.audio_files_left.length === 0')" "no audio file left" "$(field starting 'd.audio_files_left.join(",")')"
  if grep -q 'cancelled while the microphone opened -- discarded' "$W/starting/stderr" "$W/starting/log"; then pass "the log says cancelled, not too short"
  else fail "the log says cancelled, not too short ($(grep -o 'id=gpt-[0-9a-f]* [a-z].*discarded.*' "$W/starting/stderr" "$W/starting/log" | head -1))"; fi
fi

echo "=== cancelled while recording (a click on the control) ==="
if [ "${ONLY_REAL:-0}" != 1 ] && run recording fresh --probe-cancel recording --record 2; then
  check "$(field recording 'd.hit === true')" "the click landed on the control"
  check "$([ "$(requests recording /backend-api/transcribe)" = 0 ] && echo true)" "no transcription request (nothing uploaded)" "$(requests recording /backend-api/transcribe) requests"
  check "$(field recording "d.gone_ms !== null && d.gone_ms <= $GONE_MS")" "the recording pill gone within $GONE_MS ms" "$(field recording d.gone_ms) ms"
  check "$(field recording 'd.delivered === 0')" "nothing delivered"
  check "$(field recording 'd.recorder_threads === 0')" "the recorder's thread has ended" "$(field recording d.recorder_threads) running"
  check "$(field recording 'd.audio_files_left.length === 0')" "no audio file left (WAV and Ogg)" "$(field recording 'd.audio_files_left.join(",")')"
  if grep -q 'cancelled after [0-9.]*s -- discarded, nothing uploaded' "$W/recording/stderr" "$W/recording/log"; then pass "the log says cancelled, not too short"
  else fail "the log says cancelled, not too short"; fi
  read -r held live peak <<<"$(memory recording)"
  if [ "$held" -le "$IDLE_KIB" ]; then pass "memory held after the cancel: +$held KiB over the idle pill <= $IDLE_KIB KiB"
  else fail "memory held after the cancel: +$held KiB over the idle pill > $IDLE_KIB KiB"; fi
  if [ "$live" -le "$LIVE_KIB" ]; then pass "live allocations after the cancel: +$live KiB over the idle pill <= $LIVE_KIB KiB"
  else fail "live allocations after the cancel: +$live KiB over the idle pill > $LIVE_KIB KiB"; fi
  if [ -n "${base_peak:-}" ] && [ "$peak" -le $((base_peak + PEAK_SLACK_KIB)) ]; then pass "the most it held: +$peak KiB over the idle pill <= the uncancelled run's +$base_peak + $PEAK_SLACK_KIB"
  else fail "the most it held: +$peak KiB over the idle pill > the uncancelled run's +${base_peak:-?} + $PEAK_SLACK_KIB"; fi
  echo "  INFO  the footprint after the cancel: +$(field recording 'p.after.footprint_kib - p.idle.footprint_kib') KiB, peak $(field recording 'p.after.peak_kib') KiB (they move with the system's page scan: the header)"
fi

echo "=== the control: the same cancel with $PLANT_KIB KiB leaked ==="
if [ "${ONLY_REAL:-0}" != 1 ] && run planted fresh --probe-cancel recording --record 2 --plant-leak "$PLANT_KIB"; then
  read -r held live peak <<<"$(memory planted)"
  check "$([ "$held" -gt "$IDLE_KIB" ] && [ "$live" -gt "$LIVE_KIB" ] && [ -n "${base_peak:-}" ] && [ "$peak" -gt $((base_peak + PEAK_SLACK_KIB)) ] && echo true)" "a planted leak of $PLANT_KIB KiB is caught by all three: held +$held, live +$live, most held +$peak KiB" "a budget let it through"
fi

echo "=== cancelled while transcribing (the request in flight is aborted) ==="
# The fake answers 5 s after the request; the cancel comes 1 s in; then 14 s more (10 s past the fake's answer).
if [ "${ONLY_REAL:-0}" != 1 ] && run transcribing slow-transcribe --probe-cancel transcribing --record 2 --after 14; then
  check "$(field transcribing 'd.hit === true')" "the click landed on the control"
  check "$([ "$(aborted transcribing /backend-api/transcribe)" = 1 ] && echo true)" "the fake saw the client close the transcription request" "$(cat "$W/transcribing.req")"
  check "$(field transcribing 'd.delivered === 0')" "nothing delivered, 10 s after the fake would have answered"
  check "$(field transcribing 'd.audio_files_left.length === 0')" "no audio file left (the kept-recordings folder is empty)" "$(field transcribing 'd.audio_files_left.join(",")')"
  check "$(field transcribing "d.gone_ms !== null && d.gone_ms <= $GONE_MS")" "the transcribing pill gone within $GONE_MS ms" "$(field transcribing d.gone_ms) ms"
  if grep -q 'cancelled: its request in flight is aborted' "$W/transcribing/stderr" "$W/transcribing/log"; then pass "the log says the request was aborted"
  else fail "the log says the request was aborted"; fi
fi

echo "=== cancelled while polishing ==="
if [ "${ONLY_REAL:-0}" != 1 ] && run polishing slow-polish --probe-cancel polishing --record 2 --after 14; then
  check "$(field polishing 'd.reached === true')" "the pill reached Polishing"
  check "$([ "$(aborted polishing /backend-api/codex/responses)" = 1 ] && echo true)" "the fake saw the client close the polish request" "$(cat "$W/polishing.req")"
  check "$(field polishing 'd.delivered === 0')" "nothing delivered (not even the raw fallback)"
  check "$(field polishing 'd.audio_files_left.length === 0')" "no audio file left" "$(field polishing 'd.audio_files_left.join(",")')"
  check "$(field polishing "d.gone_ms !== null && d.gone_ms <= $GONE_MS")" "the polishing pill gone within $GONE_MS ms" "$(field polishing d.gone_ms) ms"
fi

echo "=== the × and its Accessibility action while transcribing and while polishing (what validate-live reads) ==="
# validate-live's real click finds the × through Accessibility: the pill's view carries the "Cancel this dictation" action
# only while the × shows (pill.rs cancellable: recording or transcribing, a polish included). Read only, nothing posted:
# a probe not cancelled, against a fake that answers the transcription (or the polish) after 5 s, its pill read by the
# helper's cancel-point once the log says the stage began (2026-12-12: the first live cancel-transcribing found a
# "nothing heard" pill, which has no ×, and the question was whether a transcribing pill ever lacks it).
# ax_read NAME SCENARIO BEGAN ENDED: the helper's reading AX_DELAY (0.3) s after BEGAN shows in the probe's log, unless ENDED did
# first; FROM_WAV replaces the spoken sentence.
ax_read() {
  local name="$1" scenario="$2" began="$3" ended="$4" got="{}" seen=0
  start "$name" "$scenario" --probe-cancel none --record 2 --after 1 || return 1
  for _ in $(seq 1 300); do
    if grep -a -q -E "$began" "$W/$name/log" "$W/$name/stderr" 2>/dev/null; then
      sleep "${AX_DELAY:-0.3}"
      # --skip-siblings: the gate runs test-gpt-memory and test-gpt-dictate-long beside this suite, each with a pill of
      # the same build at the same place; the window server lists whichever showed last in front (item 593: every one
      # of the 16 failures of this check in the week to 2026-12-13 ran beside them, and 6 of 9 runs beside them failed
      # with a sibling's pill in front, 0 of 4 alone). Their windows are passed over and listed; anything else in
      # front still fails.
      got="$("$HELPER" cancel-point --owner "$PROBE_PID" --skip-siblings 2>/dev/null || true)"
      # Read before the stage ended, or the reading proves nothing about it.
      grep -a -q -E "$ended" "$W/$name/log" "$W/$name/stderr" 2>/dev/null || seen=1
      break
    fi
    sleep 0.1
  done
  finish "$name" || return 1
  [ -n "$got" ] || got="{}"
  jq -c --argjson s "$seen" '. + {in_stage: ($s == 1)}' <<< "$got" > "$W/$name.ax" 2>/dev/null || echo '{"in_stage":false}' > "$W/$name.ax"
}
. "$ROOT/tool/lib/live-keys-gate.sh"
if [ "${ONLY_REAL:-0}" = 1 ]; then :
elif ! lkg_helper_resolve "$ROOT" >/dev/null 2>&1; then echo "  SKIP  the helper (tool/validate-live/helper.swift) did not build"
elif [ "$("$HELPER" preflight | jq -r .ax_trusted)" != true ]; then echo "  SKIP  this process may not read windows (Accessibility), which is how validate-live finds the ×"
else
  for st in transcribing polishing; do
    if [ "$st" = transcribing ]; then ax_read "ax-$st" slow-transcribe 'stopped after' 'transcribed in|delivered via|FAILED'
    else ax_read "ax-$st" slow-polish 'transcribed in' '\[polish\] id=|delivered via|FAILED'; fi || continue
    a="$W/ax-$st.ax"
    check "$(jq -r '.in_stage' "$a")" "$st: the pill was read while $st" "$(cat "$a")"
    check "$(jq -r '.found == true and .cancellable == true' "$a")" "$st: the pill's view carries the Cancel action (the × shows)" "$(cat "$a")"
    # The transcribing pill (polishing included) is at least PILL_H (88) high; the failed pill that has no × is shorter.
    check "$(jq -r '(.frame[3] // 0) >= 88' "$a")" "$st: the transcribing pill's height ($(jq -c '.frame' "$a"))"
    check "$(jq -r '.topmost == true' "$a")" "$st: the pill's window is the topmost one at the × (other suites' pills of this build aside), so a real click lands on it" "$(jq -c "{frame, point, topmost_window, skipped_siblings}" "$a")"
    [ "$(jq -r '.skipped_siblings | length' "$a")" = 0 ] || echo "  note  $st: passed over another suite's pill of this build: $(jq -c '.skipped_siblings' "$a")"
  done
  # A recording the silence gate drops shows the failed pill ("nothing heard"): no ×, by design, and shorter than the
  # transcribing pill. This is the 420 x 69 pill the first live cancel-transcribing run found (2026-12-12).
  say -o "$W/silent.wav" --data-format=LEI16@16000 "[[slnc 4000]]"
  # Read 1 s after the line: the failed pill replaces the transcribing one after its 0.25 s drop animation.
  if AX_DELAY=1.0 FROM_WAV="$W/silent.wav" ax_read ax-nothing-heard fresh 'nothing heard' 'a-line-that-never-comes'; then
    a="$W/ax-nothing-heard.ax"
    check "$(jq -r '.found == true and .cancellable == false' "$a")" "nothing heard: the failed pill carries no Cancel action (nothing is in flight)" "$(cat "$a")"
    check "$(jq -r '(.frame[3] // 999) < 88' "$a")" "nothing heard: the failed pill is shorter than the transcribing one ($(jq -c '.frame' "$a"))"
  fi
fi

if [ "$REAL" = 1 ]; then
  echo "=== a real click on the control: the frontmost app keeps the focus ==="
  . "$ROOT/tool/lib/live-keys-gate.sh"
  mode="$(lkg_mode)"; locked=false; lkg_screen_locked && locked=true
  raw_ms="$(lkg_hid_idle_ms)"
  if [ "$raw_ms" -ge 0 ]; then lkg_effective_idle $(( raw_ms / 1000 )); else IDLE=-1; fi
  if why="$(lkg_decide "$mode" "$locked" "$IDLE" "$LKG_IDLE_MIN")" && lkg_lock test-cancel; then
    if run real fresh --probe-cancel recording --record 2 --real-click; then
      lkg_record_post
      grep '^probe-cancel:' "$W/real/stderr" | sed 's/^/  note: /' || true
      check "$(field real 'd.topmost_is_pill === true')" "the pill's window is the topmost one at the control" "$(field real d.topmost_is_pill)"
      check "$(field real 'd.front_pid_before !== null && d.front_pid_before === d.front_pid_after')" "the frontmost app's pid is unchanged after the click" "$(field real '`${d.front_pid_before} ${d.front_before} -> ${d.front_pid_after} ${d.front_after}; probe ${d.probe_pid}`')"
      check "$(field real "d.gone_ms !== null && d.gone_ms <= $GONE_MS")" "the click cancelled: the recording pill gone within $GONE_MS ms" "$(field real d.gone_ms) ms"
      check "$([ "$(requests real /backend-api/transcribe)" = 0 ] && echo true)" "no transcription request"
    fi
    # The same real click while transcribing and while polishing (#443 proved it on the recording pill only).
    for st in transcribing polishing; do
      sc=slow-transcribe path=/backend-api/transcribe
      [ "$st" = polishing ] && { sc=slow-polish; path=/backend-api/codex/responses; }
      if run "real-$st" "$sc" --probe-cancel "$st" --record 2 --after 14 --real-click; then
        lkg_record_post
        grep '^probe-cancel:' "$W/real-$st/stderr" | sed 's/^/  note: /' || true
        check "$(field "real-$st" 'd.reached === true && d.hit === true')" "$st: the real click landed on the ×" "$(field "real-$st" '`reached ${d.reached} hit ${d.hit} topmost ${d.topmost_is_pill}`')"
        check "$(field "real-$st" 'd.front_pid_before !== null && d.front_pid_before === d.front_pid_after')" "$st: the frontmost app's pid is unchanged after the click" "$(field "real-$st" '`${d.front_pid_before} -> ${d.front_pid_after}`')"
        check "$(field "real-$st" "d.gone_ms !== null && d.gone_ms <= $GONE_MS")" "$st: the pill gone within $GONE_MS ms" "$(field "real-$st" d.gone_ms) ms"
        check "$([ "$(aborted "real-$st" "$path")" = 1 ] && echo true)" "$st: the fake saw the client close the request in flight" "$(cat "$W/real-$st.req")"
        check "$(field "real-$st" 'd.delivered === 0')" "$st: nothing delivered"
      fi
    done
    lkg_unlock
  else
    echo "  SKIP  the real click: ${why:-$LKG_LOCK_WHY}"
  fi
fi

echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

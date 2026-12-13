#!/usr/bin/env bash
# gate.sh -- the Rust Mac shell's hermetic gate (moon run inkwire-mac:check). Needs nothing but this
# Mac: no grant, no tap armed for real, no key posted, no other machine, no network.
#
#   1. the bridge's own black-box suites (inkwire/tool/test-*.sh), UNMODIFIED: every suite named in
#      PORTED below. A suite joins the list in the PR that ports what it tests, and leaves it never (the
#      parity table). Since phase 3 the bridge IS this crate (tool/build.sh stages
#      target/fast/dictation-mac as .build/release/dictation), so in a moon run these suites are the
#      inkwire:test-* tasks, which crates/mac/moon.yml's check depends on: moon runs each once, beside
#      every other task, instead of once there and again here one after another (this gate's 307 s was
#      the whole gate's critical path, 2026-11-29; inkwire-mac's moon.yml says more). This script checks
#      that the moon deps still name every PORTED suite, and runs the suites itself only when
#      DICTATION_MAC_GATE_SUITES=1 (by hand, e.g. against another DICTATION_MAC_BIN);
#   2. (retired with PR 3: test-gpt-dictate.sh, which holds the ⌥⌥ and mic-button vectors, is ported whole);
#   3. custom spelling through inkwire-core: the conformance gate's golden vectors (inkwire:conformance in a moon
#      run, a dependency of check like the suites; here only with DICTATION_MAC_GATE_SUITES=1), and keyterms lint;
#   4. the dry Mac delivery tier (--probe-mac-deliver, a private pasteboard, keys built and never
#      posted): Return when the app stays, none when it changes, the clipboard restored;
#   5. the hand-written unsafe, counted (tool/count-unsafe.ts; the budget is reported, not a gate,
#      since phase 0's 200-line criterion was for the spike);
# Every probe call here runs under bounded() (DICTATION_MAC_GATE_PROBE_S, 60 s): one that does not return is reported
# HUNG with its process state and stacks and killed by its PID, and the gate goes on (2026-11-29: a 28-minute stall).
# Run: bash crates/mac/tool/gate.sh   (BIN: DICTATION_MAC_BIN, default the fast-profile build)
set -uo pipefail
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/../../../tool/lib/env.sh" # DICTATION_*, VANSPEAK_* or INKWIRE_*: any of the names (tool/lib/env.sh)

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WS="$(cd "$HERE/../../.." && pwd)"
. "$WS/tool/lib/test-scratch.sh" # every probe below writes only into this run's scratch folders, never the live bridge's
BIN="${DICTATION_MAC_BIN:-$WS/target/fast/dictation-mac}"
[ -x "$BIN" ] || { echo "no binary at $BIN (tool/cargo-fast build --profile fast -p dictation-mac)"; exit 1; }
# The suites the Rust shell passes, unmodified. Grows PR by PR; never shrinks, except for a feature retired with its
# suite (test-mic-tap, 2026-12-11: the mic-button notification nothing posts any more, item 474).
PORTED=(test-entry test-proc test-switch-files test-pointer-grammar test-pointer-watch
        test-tap-retain test-clipboard-keeper test-dictation-paste test-custom-spelling test-remote-script test-vnc-path
        test-chunk-join test-gpt-dictate test-voice-send test-memory-budget test-recorder-gate
        test-gpt-memory test-transcribe-file test-orca-speech test-recognizer test-hotkeys
        test-snippets-reconcile test-dictation-settle test-display-name test-device-profiles test-cancel test-keyterm-panel)
# Suites whose live part posts keys run here (DICTATION_MAC_GATE_SUITES=1) with it off: this by-hand run
# against another binary never posts. In a moon run, inkwire:test-hotkeys posts its chords only under
# tool/lib/live-keys-gate.sh's rule (unlocked, the person idle >= 600 s, Accessibility, its own throwaway
# TextEdit window, stopped by real input) and otherwise says why it skipped; `moon run
# inkwire:test-hotkeys-live` is the lane that exits 10 unless they ran.
NO_POST=(test-hotkeys)
PASS=0; FAIL=0
ok() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
bad() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }
# bounded <label> <stdout-file> <stderr-file> command...: the command with a deadline (DICTATION_MAC_GATE_PROBE_S, 60 s;
# each probe here takes well under a second). Its exit code, or 124 when it overran: then the gate says so, appends the
# process's state and a 2 s sample of its threads' stacks to the stderr file, and kills it by its PID. A watchdog
# sleeps beside the command (no polling, so nothing is added to a fast call) and is stopped with it.
# Why: on 2026-11-29 one full inkwire-mac:check sat 28 minutes in section 2 (--probe-style-keys) until the job was
# stopped, and nothing was left to say where the probe was; it never reproduced in 100 runs after.
PROBE_S="${DICTATION_MAC_GATE_PROBE_S:-60}"
bounded() {
  local label="$1" out="$2" err="$3" pid wd rc=0 fired; shift 3
  fired="$(mktemp)"; rm -f "$fired"
  "$@" >"$out" 2>"$err" </dev/null &
  pid=$!
  (
    trap 'kill "$s" 2>/dev/null; exit 0' TERM
    sleep "$PROBE_S" & s=$!
    wait "$s"
    : > "$fired"
    { echo "*** $label: still running after ${PROBE_S}s (pid $pid, state $(ps -o stat= -p "$pid" 2>/dev/null | tr -d ' ')); its stacks:"
      /usr/bin/sample "$pid" 2 -mayDie -file "$err.sample" >/dev/null 2>&1
      sed -n '/^Call graph:/,/^Total number in stack/p' "$err.sample" 2>/dev/null | head -40; rm -f "$err.sample"; } >> "$err"
    kill -KILL "$pid" 2>/dev/null
  ) &
  wd=$!
  wait "$pid" 2>/dev/null || rc=$?   # 2>/dev/null: bash's own "Killed: 9" job line, said better below
  kill -TERM "$wd" 2>/dev/null; wait "$wd" 2>/dev/null
  if [ -e "$fired" ]; then
    rm -f "$fired"
    echo "  HUNG  $label: killed after ${PROBE_S}s; state and stacks follow"
    sed 's/^/        /' "$err" | tail -42
    return 124
  fi
  return "$rc"
}
suite() {  # name command...
  local name="$1" out rc=0; shift
  out="$("$@" 2>&1)" || rc=$?
  if [ "$rc" -eq 0 ]; then ok "$name: $(printf '%s\n' "$out" | grep -E 'RESULT|passed|differ' | tail -1)"
  else bad "$name (exit $rc)"; printf '%s\n' "$out" | sed 's/^/        /' | tail -20; fi
}

echo "=== 1. the bridge's suites, unmodified ==="
# Every PORTED suite must be a dependency of inkwire-mac:check (crates/mac/moon.yml; directly or through its smoke
# tier), so moon runs it.
deps="$(sed -n '/^  smoke:/,$p' "$HERE/../moon.yml")"
missing=()
for t in "${PORTED[@]}"; do [[ "$deps" == *"'inkwire:$t'"* ]] || missing+=("$t"); done
if [ ${#missing[@]} -eq 0 ]; then ok "inkwire-mac:check depends on all ${#PORTED[@]} PORTED suites (moon runs them)"
else bad "PORTED suites missing from inkwire-mac:check's deps in crates/mac/moon.yml: ${missing[*]}"; fi
if [ "${DICTATION_MAC_GATE_SUITES:-0}" = 1 ]; then
  . "$WS/tool/lib/gate-time.sh"
  for t in "${PORTED[@]}"; do
    gt_start; f0=$FAIL
    if [[ " ${NO_POST[*]} " == *" $t "* ]]; then
      suite "$t.sh (no keys posted)" env DICTATION_BIN="$BIN" DICTATION_TEST_LIVE_KEYS=off bash "$WS/tool/$t.sh"
    else
      suite "$t.sh" env DICTATION_BIN="$BIN" bash "$WS/tool/$t.sh"
    fi
    gt_emit "inkwire-mac:$t" "$([ "$FAIL" -eq "$f0" ] && echo pass || echo fail)"
  done
fi

echo "=== 2. the polish styles' quick keys through the firewall callback ==="
G="$(mktemp -d)"
bounded "--probe-style-keys" "$G/out" "$G/err" "$BIN" --probe-style-keys; rc=$?
sk="$(cat "$G/out" "$G/err")"
if [ "$rc" -eq 0 ]; then ok "style keys: $(printf '%s\n' "$sk" | grep -c ' OK$') cases, consumed only while recording"
elif [ "$rc" -eq 124 ]; then bad "style keys: the probe hung (its state and stacks above)"
else bad "style keys (exit $rc)"; printf '%s\n' "$sk" | grep -v ' OK$' | sed 's/^/        /'; fi

echo "=== 3. custom spelling and keyterms through dictation-core ==="
# The conformance gate against this build is inkwire:conformance (the same binary since phase 3), a dependency of
# inkwire-mac:smoke; run here only with DICTATION_MAC_GATE_SUITES=1.
if [ "${DICTATION_MAC_GATE_SUITES:-0}" = 1 ]; then
  suite "custom-spelling conformance" bun "$WS/crates/core/conformance/custom-spelling.ts" check --bin "$BIN"
fi
kt="$(mktemp -d)"; printf 'schema = 1\n[[keyterm]]\nterm = "ClickHouse"\nkind = "term"\n' > "$kt/k.toml"
bounded "keyterms lint" "$G/out" "$G/err" "$BIN" keyterms lint --file "$kt/k.toml"; rc=$?
kout="$(cat "$G/out" "$G/err")"
if [ "$rc" -eq 124 ]; then bad "keyterms lint: hung (its state and stacks above)"
else case "$kout" in "ok: 1 names and terms"*) ok "keyterms lint through dictation-core" ;; *) bad "keyterms lint: $kout" ;; esac; fi
rm -rf "$kt"

echo "=== 4. the Mac delivery tier, dry ==="
for sc in "--return same-app" "--return app-changed" "none same-app"; do
  read -r how scenario <<<"$sc"
  ret=(); [ "$how" = --return ] && ret=(--return)
  bounded "--probe-mac-deliver $sc" "$G/out" "$G/err" "$BIN" --probe-mac-deliver --text "inkwire-mac 你好" ${ret[@]+"${ret[@]}"} --scenario "$scenario"
  rc=$?; out="$(cat "$G/out" "$G/err")"
  if [ "$rc" -eq 124 ]; then bad "deliver $sc: hung (its state and stacks above)"
  elif [[ "$out" == *$'\n'"verdict: OK"* ]]; then ok "deliver $sc: $(printf '%s\n' "$out" | grep -E '^Return|^clipboard' | tr '\n' ';')"
  else bad "deliver $sc"; printf '%s\n' "$out" | sed 's/^/        /'; fi
done

echo "=== 5. hand-written unsafe, counted ==="
u="$(bun "$HERE/count-unsafe.ts" --max 100000 2>&1)" || true
echo "  INFO  unsafe: $(printf '%s' "$u" | sed 's/.*"unsafe_lines":\([0-9]*\).*/\1/') lines (tool/count-unsafe.ts)"

rm -rf "$G"
echo
echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

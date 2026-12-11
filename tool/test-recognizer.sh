#!/usr/bin/env bash
# test-recognizer -- pin the snippet matcher's semantics.
#
# WHAT IS UNDER TEST
# SnippetMatcher -- the exact struct the HID tap callback drives -- fed by
# `dictation --probe-recognize` from the streams in tool/fixtures/matcher/
# (*.events), against the synthetic table tool/fixtures/matcher/snippets.toml.
# Each *.expected lists the arm / cancel / fire lines that stream must produce,
# nothing more; an empty *.expected is a NEGATIVE case (a gate must be seen to
# refuse, too). The rules are crates/mac/spec/snippet-matcher.md (the retired SnippetRecognizer.swift's header):
# immediate suffix match with an optional quiet period (longest wins), word
# triggers that fire on a space or punctuation only as a whole word, Return
# never firing a word, BackSpace correcting the ring, resets, expand = false.
#
# k-* vectors type REAL keycodes through matchInput() and the current keyboard
# layout (the tap's own translation). They assume a US/ABC layout and are
# skipped, not failed, on any other.
#
# Run: bash tool/test-recognizer.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
DIR="$ROOT/tool/fixtures/matcher"
FIX="$DIR/snippets.toml"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
PASS=0; FAIL=0; SKIP=0

layout="$("$BIN" --probe-layout)"
us=0
case "$layout" in *"a=a A=A shift4=\$ grave=\`"*) us=1 ;; esac

echo "=== snippet matcher vectors ($layout) ==="
for ev in "$DIR"/*.events; do
  name="$(basename "$ev" .events)"
  if [ "${name#k-}" != "$name" ] && [ "$us" -eq 0 ]; then
    SKIP=$((SKIP+1)); printf '  SKIP  %s (not a US/ABC layout)\n' "$name"; continue
  fi
  want="$DIR/$name.expected"
  rc=0
  "$BIN" --probe-recognize --from "$FIX" < "$ev" > "$TMP/got" 2>"$TMP/err" || rc=$?
  if [ "$rc" -eq 0 ] && diff -u "$want" "$TMP/got" > "$TMP/diff"; then
    PASS=$((PASS+1)); printf '  PASS  %s\n' "$name"
  else
    FAIL=$((FAIL+1)); printf '  FAIL  %s (exit %s)\n' "$name" "$rc"
    sed 's/^/        /' "$TMP/diff" "$TMP/err"
  fi
done

# The Mac expander's [mac] policy: where it may type, and whose snippets it skips.
echo "=== Mac delivery policy ([mac] in the fixture) ==="
policy_case() { # app origin want
  local got
  got="$("$BIN" --probe-mac-policy --from "$FIX" --app "$1" --origin "$2" 2>&1)"
  if [ "${got%% *}" = "$3" ]; then PASS=$((PASS+1)); printf '  PASS  %s / %s -> %s\n' "$1" "$2" "$got"
  else FAIL=$((FAIL+1)); printf '  FAIL  %s / %s -> %s (want %s)\n' "$1" "$2" "$got" "$3"; fi
}
policy_case com.mitchellh.ghostty apple deliver
policy_case com.mitchellh.ghostty toml deliver
policy_case com.mitchellh.ghostty btt stand-down
policy_case com.mitchellh.ghostty apple+btt stand-down
policy_case com.apple.Notes apple stand-down
policy_case com.apple.TextEdit toml stand-down
# elsewhere = "non-apple": outside [mac].apps the bridge takes only what Apple
# does not carry (apple = false), and skip_origins still applies.
FIX_ELSE="$TMP/elsewhere.toml"
printf 'schema = 1\n[mac]\napps = ["com.mitchellh.ghostty"]\nskip_origins = ["btt"]\nelsewhere = "non-apple"\n' > "$FIX_ELSE"
policy_else() { # app origin apple(0/1) want
  local got
  got="$("$BIN" --probe-mac-policy --from "$FIX_ELSE" --app "$1" --origin "$2" ${3:+$([ "$3" = 1 ] && echo --apple)} 2>&1)"
  if [ "${got%% *}" = "$4" ]; then PASS=$((PASS+1)); printf '  PASS  elsewhere %s / %s apple=%s -> %s\n' "$1" "$2" "$3" "$got"
  else FAIL=$((FAIL+1)); printf '  FAIL  elsewhere %s / %s apple=%s -> %s (want %s)\n' "$1" "$2" "$3" "$got" "$4"; fi
}
policy_else com.google.Chrome toml 0 deliver
policy_else com.google.Chrome was-btt 0 deliver
policy_else com.google.Chrome apple 1 stand-down
policy_else com.google.Chrome btt 0 stand-down
policy_else com.mitchellh.ghostty apple 1 deliver
printf 'schema = 1\n[mac]\nelsewhere = "everywhere"\n' > "$TMP/bad-elsewhere.toml"
if "$BIN" snippets lint --file "$TMP/bad-elsewhere.toml" >/dev/null 2>&1; then
  FAIL=$((FAIL+1)); echo "  FAIL  an unknown elsewhere value was accepted"
else PASS=$((PASS+1)); echo "  PASS  an unknown elsewhere value is refused"; fi

# Mac delivery's action list: adjacent text merged into ONE paste (a word
# trigger and its retyped space), a `type` step's lines split by a real Return.
echo "=== Mac delivery actions ==="
actions_case() { # label from trigger boundary want
  local got
  got="$("$BIN" --probe-mac-actions --from "$2" --trigger "$3" ${4:+--boundary "$4"} 2>&1 | tr '\n' '|')"
  if [ "$got" = "$5" ]; then PASS=$((PASS+1)); printf '  PASS  %s -> %s\n' "$1" "$got"
  else FAIL=$((FAIL+1)); printf '  FAIL  %s -> %s (want %s)\n' "$1" "$got" "$5"; fi
}
SMOKE="$ROOT/tool/fixtures/snippets-mac-smoke.toml"
actions_case "word trigger + its space = one paste" "$FIX" "\$sell" ' ' 'erase 6|paste 11c|'
actions_case "immediate trigger = erase + one paste" "$FIX" auq '' 'erase 3|paste 9c|'
actions_case "type step: paste, Return, paste" "$SMOKE" zqt1 '' 'erase 4|paste 9c|key 36|paste 9c|'

# A malformed stream is refused loudly, never half-processed.
rc=0; printf '1000 key notakey\n' | "$BIN" --probe-recognize --from "$FIX" >/dev/null 2>&1 || rc=$?
if [ "$rc" -eq 2 ]; then PASS=$((PASS+1)); echo "  PASS  malformed event line -> exit 2"
else FAIL=$((FAIL+1)); echo "  FAIL  malformed event line -> exit 2 (got $rc)"; fi

echo
echo "=== RESULT: $PASS passed, $FAIL failed, $SKIP skipped ==="
[ "$FAIL" -eq 0 ]

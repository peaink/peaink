#!/usr/bin/env bash
# test-dictation-paste -- a ChatGPT dictation's paste on the Mac puts the
# person's clipboard back (item 525, 2026-12-12).
#
# WHAT IS UNDER TEST (`--probe-dictation-paste`, the shipped takeover paste)
#   On a private named pasteboard (never the user's clipboard), Cmd+V built and
#   recorded, never posted, through the same deliver::paste_dictation and the
#   same clipboard keeper the bridge's voice-send takeover uses:
#   - text, empty, image: the person's clipboard (text, an empty clipboard, a
#     1 MB image) comes back byte for byte after the paste.
#   - user-copied: another app copies after the paste -> the newer copy stays.
#   - copied-while-saving, copied-between-pastes: another app copies after the
#     save and before the text is written, or between two pastes of one delivery
#     -> the newer copy comes back, not the older saved one (2026-12-27: it was
#     overwritten and lost).
#   - not-posted: the Cmd+V cannot be posted -> the dictation stays on the
#     clipboard for the person to paste (the log line says so).
#   - orca-unseen: the takeover keeps the paste on purpose (Orca never showed
#     the text; the notice tells the person it is on the clipboard).
#   - over-cap: the person's clipboard is over the keeper's cap -> the dictation
#     is pasted all the same and stays (a dictation is never dropped).
# Why: until 6.13.3 the Mac left every dictation on the clipboard, so
# validate-live's clipboard_restored failed on every delivered Mac run.
# Run: bash tool/test-dictation-paste.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

PASS=0; FAIL=0
pass() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }

for sc in text empty image user-copied copied-while-saving copied-between-pastes not-posted orca-unseen over-cap; do
  rc=0; out="$("$BIN" --probe-dictation-paste --scenario "$sc" 2>&1)" || rc=$?
  if [ "$rc" -eq 0 ] && grep -q "^scenario $sc: clipboard right" <<<"$out"; then
    pass "$sc: $(sed -n "s/^scenario $sc: clipboard right (\(.*\))/\1/p" <<<"$out"); $(sed -n 's/^after: //p' <<<"$out")"
  else fail "$sc (exit $rc): $(printf '%s' "$out" | tr '\n' ';')"; fi
done

echo "=== no keeper left behind ==="
canon="$(cd "$(dirname "$BIN")" && pwd -P)/$(basename "$BIN")"
left=""
for _ in 1 2 3 4 5 6 7 8 9 10; do
  left="$(pgrep -f -- "^$canon --clipboard-keeper --pasteboard com.vanjobber.dictation.probe-dictation-paste-" || true)"
  [ -z "$left" ] && break
  sleep 0.3
done
if [ -z "$left" ]; then pass "every keeper exited"
else fail "keepers still running: $(printf '%s' "$left" | tr '\n' ' ')"; fi

echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

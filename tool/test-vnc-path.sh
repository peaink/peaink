#!/usr/bin/env bash
# test-vnc-path -- the TigerVNC delivery branch fails FAST and picks the right
# fallback when the Windows typing daemon cannot be reached.
#
# WHAT IS UNDER TEST (`--probe-vnc-deliver`, the real sendToWindowsTypingDaemon)
#   - Against an unroutable address (TEST-NET-1, 192.0.2.1) the scp step fails
#     within its bound. Until 2026-09-25 it had no overall timeout, BatchMode or
#     keepalive, and typeAsciiString tried the daemon a second time.
#   - The fallback choice: typeable ASCII (incl. symbols, tab, newline, smart
#     punctuation folded to ASCII) -> osascript; anything else -> the clipboard.
#
# NOT covered: a half-open connection that connects and then stalls. The new
# overall 15 s step timeout is what bounds that; an unroutable address fails at
# ConnectTimeout (5 s) with or without it, so this test cannot tell them apart.
#
# Never contacts a real PC: the probe refuses to run without an explicit target.
# Run: bash tool/test-vnc-path.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
PASS=0; FAIL=0
TARGET="nobody@192.0.2.1"

probe() { # NAME TEXT
  printf '%s' "$2" | DICTATION_WINDOWS_SSH_TARGET="$TARGET" "$BIN" --probe-vnc-deliver > "$TMP/$1.out" 2>/dev/null
}
probe ascii $'hello world ~ [x] {y} a\tb\nline two' &
# The curly apostrophe, em dash and ellipsis are the payload under test.
# shellcheck disable=SC1112
probe smart 'it’s — fine…' &
probe cjk '你好 world' &
probe accent 'café' &
wait

expect() { # NAME DESCRIPTION WANT_FALLBACK
  local out elapsed
  out="$(cat "$TMP/$1.out")"
  elapsed="$(printf '%s' "$out" | sed -n 's/.*elapsed=\([0-9.]*\)s.*/\1/p')"
  case "$out" in
    "daemon=failed elapsed="*"s fallback=$3")
      if awk -v e="$elapsed" 'BEGIN{exit !(e < 10)}'; then
        PASS=$((PASS+1)); printf '  PASS  %s (%ss)\n' "$2" "$elapsed"
      else
        FAIL=$((FAIL+1)); printf '  FAIL  %s -- took %ss, bound is 10s\n' "$2" "$elapsed"
      fi ;;
    *) FAIL=$((FAIL+1)); printf '  FAIL  %s -- got: %s\n' "$2" "$out" ;;
  esac
}

echo "=== TigerVNC branch with the daemon unreachable ==="
expect ascii  "ASCII with symbols, tab, newline -> fails fast, falls back to osascript" osascript
expect smart  "smart punctuation folds to ASCII -> osascript" osascript
expect cjk    "CJK -> fails fast, falls back to the clipboard" pasteboard
expect accent "accented Latin -> the clipboard" pasteboard

# runProcess's drain bound: a grandchild holding the pipe must not hold the caller.
out="$("$BIN" --probe-run-process 2>&1)"
case "$out" in
  "elapsed="[0-3].*"s timedOut=true"*) PASS=$((PASS+1)); echo "  PASS  a grandchild holding the output pipe cannot hold the caller ($out)" ;;
  *) FAIL=$((FAIL+1)); echo "  FAIL  output drain not bounded: $out" ;;
esac

rc=0; out="$("$BIN" --probe-vnc-deliver < /dev/null 2>&1)" || rc=$?
if [ "$rc" -eq 2 ]; then PASS=$((PASS+1)); echo "  PASS  refuses to run without an explicit target (never a real PC by accident)"
else FAIL=$((FAIL+1)); echo "  FAIL  ran without a target (exit $rc: $out)"; fi

echo
echo "=== RESULT: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]

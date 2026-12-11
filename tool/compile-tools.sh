#!/usr/bin/env bash
# compile-tools — keep the diagnostic helpers compiling.
#
# WHY THIS IS IN THE QUALITY GATE
# These are not part of the product; they are the instruments that made the
# 2026-09-17 incidents diagnosable, and each replaced an hour of competing
# hypotheses with one measurement:
#
#   taplist.swift          CGGetEventTapList -- who holds a keyboard tap, at
#                          which point, enabled, filtering or listen-only. This
#                          is what revealed that two filtering taps were fighting
#                          over the front of the HID chain, and that our firewall
#                          was at the wrong tap point entirely.
#   synthetic-keys.swift   Type a keycode list at the HID point -- drives the BTT
#                          snippet mirror end to end (test-end-to-end-snippet.sh).
#   hid-listen.swift       Raw (page, usage, value) from one USB HID device,
#                          non-seizing. Measured that the DJI Mic Link button is
#                          one instant volume_increment per press (2026-10-07).
#   secure-input-hold.swift Hold Secure Event Input for N seconds: the condition
#                          that silenced Option+S on 2026-12-03, for
#                          test-hotkeys-secure-input.sh.
#
# dictation-probe.swift and synthetic-paste.swift (Typeless's recording state, its
# Cmd+V) went with the Typeless integration on 2026-11-27.
#
# Uncompiled tools rot silently and are missing at exactly the moment they are
# needed. Compiling them costs seconds; rediscovering them costs an afternoon.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT

FAIL=0
for src in taplist synthetic-keys hid-listen secure-input-hold; do
  if swiftc -O "$ROOT/tool/$src.swift" -o "$OUT/$src" 2>"$OUT/$src.err"; then
    printf '  PASS  %s\n' "$src.swift"
  else
    FAIL=$((FAIL + 1))
    printf '  FAIL  %s\n' "$src.swift"
    awk 'NR<=15 { print "        " $0 }' "$OUT/$src.err"
  fi
done

echo
if [ "$FAIL" -eq 0 ]; then
  echo "=== RESULT: all diagnostic tools compile ==="
  exit 0
fi
echo "=== RESULT: $FAIL tool(s) failed to compile ==="
exit 1

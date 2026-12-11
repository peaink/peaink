#!/usr/bin/env bash
# test-tap-retain -- every event-tap callback must hand the event back balanced.
#
# WHAT IS UNDER TEST
# The shipped binary's tap callbacks (firewall, snippet, local evidence), driven by `dictation --probe-tap-retain`, which feeds them key events
# the way the system does. A callback that returns Unmanaged.passRetained(event)
# adds a retain nothing ever balances: every keystroke that crosses the tap stays
# alive for the life of the process. That shipped for months in the firewall
# callback; on 2026-09-25 the live bridge held 1,456 CGEvents (~176 B each) after
# 41 minutes of ordinary typing.
#
# The probe reports two things per callback: the retain count one event gains
# (must be +0), and resident memory over 50,000 FRESH events (a leak of ~176 B an
# event shows as ~8.6 MB; the bound is 2 MB). The retain check is exact; the
# memory check is the one that matches what an operator would notice.
#
# Run: bash tool/test-tap-retain.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

echo "=== tap callbacks return events balanced ==="
rc=0
out="$("$BIN" --probe-tap-retain 50000 2>&1)" || rc=$?
printf '%s\n' "$out" | sed 's/^/  /'
lines="$(printf '%s\n' "$out" | grep -c ' OK$' || true)"
echo
if [ "$rc" -eq 0 ] && [ "$lines" -eq 3 ]; then
  echo "=== RESULT: 3 callbacks balanced ==="
  exit 0
fi
echo "=== RESULT: FAILED (exit $rc, $lines of 3 callbacks balanced) ==="
exit 1

# shellcheck shell=bash
# gate-time.sh -- sourced by any suite runner that holds several suites in one moon task (crates/mac/tool/gate.sh,
# a test machine's driver), so each suite's time reaches tool/gate-time.ts's log, not only the task's.
#
#   gt_start              remember now (sets GT_T0)
#   gt_emit NAME STATUS   print `::gate-time:: {"suite":NAME,"secs":S,"status":STATUS}` for the time since gt_start
#
# The line goes to stdout, where tool/gate-time.ts reads it; outside gate-time it is one harmless line per suite.
# Bash 5's EPOCHREALTIME (microseconds, no fork); with an older bash it falls back to whole seconds.
gt_now() { if [ -n "${EPOCHREALTIME:-}" ]; then printf '%s' "${EPOCHREALTIME/,/.}"; else date +%s; fi; }
gt_start() { GT_T0="$(gt_now)"; }
gt_emit() { # name status [platform]
  local t1 secs name="${1//\"/\'}"
  t1="$(gt_now)"
  secs="$(awk -v a="${GT_T0:-$t1}" -v b="$t1" 'BEGIN{printf "%.3f", b-a}')"
  printf '::gate-time:: {"suite":"%s","secs":%s,"status":"%s"%s}\n' "$name" "$secs" "$2" "${3:+,\"platform\":\"$3\"}"
}

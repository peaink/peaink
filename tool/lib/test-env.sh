#!/usr/bin/env bash
# test-env -- tool/lib/env.sh: any era's name reads (DICTATION_, VANSPEAK_, INKWIRE_), the newest one set wins, and a
# child sees only what was exported.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
fail=0
check() { if eval "$1"; then echo "ok   $2"; else echo "FAIL $2"; fail=1; fi; }
# Prints INKWIRE_X|VANSPEAK_X|DICTATION_X as the sourcing shell sees them, then what a child sees of INKWIRE_X.
probe() { env "$@" bash -c '. "$1"; printf "%s|%s|%s|%s" "${INKWIRE_X-unset}" "${VANSPEAK_X-unset}" "${DICTATION_X-unset}" "$(bash -c "echo \${INKWIRE_X-unset}")"' _ "$here/env.sh"; }
check '[ "$(probe INKWIRE_X=old)" = "old|old|old|old" ]' "the oldest name alone: every name reads it"
check '[ "$(probe VANSPEAK_X=mid)" = "mid|mid|mid|unset" ]' "the middle name alone: every name reads it, and a child is given nothing new"
check '[ "$(probe DICTATION_X=new)" = "new|new|new|unset" ]' "the newest name alone: every name reads it"
check '[ "$(probe INKWIRE_X=old VANSPEAK_X=mid)" = "mid|mid|mid|mid" ]' "two set: the newer wins"
check '[ "$(probe INKWIRE_X=old VANSPEAK_X=mid DICTATION_X=new)" = "new|new|new|new" ]' "all three set: the newest wins"
check '[ "$(probe INKWIRE_X= DICTATION_X=new)" = "new|new|new|new" ]' "an empty old name does not beat the newest"
check '[ "$(probe)" = "unset|unset|unset|unset" ]' "none: nothing is made up"
check '[ "$(env -i PATH="$PATH" INKWIRE_A_B=1 bash -c ". \"$here/env.sh\"; echo \${DICTATION_A_B-}")" = 1 ]' "names with underscores"
check '[ "$(env -i PATH="$PATH" bash -c "set -u; . \"$here/env.sh\"; echo ok")" = ok ]' "safe under set -u with nothing to alias"
check '[ "$(env -i PATH="$PATH" INKWIRE_X=1 /bin/bash -c ". \"$here/env.sh\"; echo \$DICTATION_X")" = 1 ]' "the system bash (3.2 on macOS)"
exit $fail

# shellcheck shell=bash
# inkwire-bin.sh -- the ONE place the test and check scripts find the binary.
#
# Sourced, not executed. Sets BIN. DICTATION_BIN overrides the default
# (.build/release/dictation, the build deploy.sh installs: the Rust Mac shell since phase 3, 2026-11-29). Refuses a
# binary older than any source it is compiled from (crates/mac, crates/core, the workspace manifest and lock, the
# Info.plist its version and microphone text come from) -- the build stamps the binary
# with the time the build STARTED, so a file saved mid-build counts as newer: on 2026-09-25 .build/release
# held a May build, and a stale binary makes every suite test old code while
# reporting green -- or, for a flag it lacks, used to start a full daemon.
#
# Usage (from a tool/*.sh):
#   ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
#   . "$ROOT/tool/lib/inkwire-bin.sh"
#   inkwire_bin_resolve "$ROOT" || exit 1
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/env.sh" # DICTATION_*, VANSPEAK_* or INKWIRE_*: any of the names, for every script that sources this

inkwire_bin_resolve() {
  local root="$1" newer
  BIN="${DICTATION_BIN:-$root/.build/release/dictation}"
  if [ ! -x "$BIN" ]; then
    echo "inkwire binary not found: $BIN -- build first: moon run inkwire:build (or set DICTATION_BIN)" >&2
    return 1
  fi
  # The Rust Mac shell's sources and dictation-core's.
  newer="$(find "$root/crates/mac/src" "$root/crates/mac/build.rs" "$root/crates/mac/Cargo.toml" "$root/crates/core/src" \
    "$root/crates/core/Cargo.toml" "$root/Cargo.toml" "$root/Cargo.lock" "$root/Info.plist" \
    \( -name '*.rs' -o -name '*.sh' -o -name 'Cargo.*' -o -name Info.plist \) -newer "$BIN" -print 2>/dev/null)"
  if [ -n "$newer" ]; then
    echo "inkwire binary $BIN is older than its sources (e.g. ${newer%%$'\n'*}) -- rebuild: moon run inkwire:build" >&2
    return 1
  fi
  return 0
}

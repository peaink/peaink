#!/usr/bin/env bash
# test-scratch-folders -- no Mac test or gate writes into the live bridge's folders (2026-12-01).
#
# The switch to the neutral names was refused on a developer's Mac on its first run because Mac test runs had written the new names'
# cache and state folders (tool/lib/test-scratch.sh says what and why). This suite fails when that can
# happen again:
#   1. every suite that runs the binary (it sources inkwire-bin.sh), and crates/mac/tool/gate.sh, sources
#      tool/lib/test-scratch.sh before its first run of the binary (`own-home` when every run has a HOME of its own);
#   2. no such suite names a live folder under the real HOME (an own-home suite's HOME is not the real one);
#   3. the live-key harness keeps its lock, idle clock and helper outside the live folders;
#   4. test-scratch.sh points every folder into one scratch folder of the run, and keeps a caller's own;
#   5. the shipped binary, under a test, stops (exit 78) at a live folder instead of writing it, for each
#      override left unset; outside a test the same call does write there (so 5 tests the real
#      path), and under a HOME that is not the account's own a test may write (the own-home suites);
#   6. every default the binary takes from HOME without the tripwire (config::home()) is one reviewed here.
# Step 5 runs under a throwaway HOME (DICTATION_TEST_ACCOUNT_HOME makes it the "account's" home for the
# tripwire), so even a broken tripwire writes nothing of the live bridge's.
# shellcheck disable=SC2016  # single quotes on purpose: a regex, and bash -c bodies that expand in the child
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
inkwire_bin_resolve "$ROOT" || exit 1
fail=0
pass() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
check() { if eval "$1"; then pass "$2"; else bad "$2"; fi; }
WORK="$(mktemp -d "${TMPDIR:-/tmp}/scratch-folders.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
LIVE_RE='(\$HOME|\$\{HOME\}|"\$HOME"|~)/(\.config/dictation|\.local/state/dictation|\.local/share/dictation|Library/Caches/com\.vanjobber\.dictation|Library/Logs/dictation|Library/Application Support/dictation)'

echo "=== 1-2. every suite that runs the binary is scratched, and names no live folder ==="
cd "$ROOT"
suites=0
for f in tool/test-*.sh tool/validate-live/test-*.sh crates/mac/tool/test-*.sh crates/mac/tool/gate.sh; do
  grep -q '^[^#]*inkwire-bin\.sh"' "$f" || [ "$f" = crates/mac/tool/gate.sh ] || continue
  suites=$((suites + 1))
  src="$(grep -n '^\. "[^"]*/tool/lib/test-scratch\.sh"' "$f" | awk -F: 'NR == 1 { print $1 }' || true)"
  first="$(grep -nE '^[^#]*"\$(BIN|DICTATION_MAC_BIN)"' "$f" | awk -F: 'NR == 1 { print $1 }' || true)"
  if [ -z "$src" ]; then bad "$f runs the binary without sourcing tool/lib/test-scratch.sh"; continue; fi
  if [ -n "$first" ] && [ "$first" -lt "$src" ]; then bad "$f runs the binary (line $first) before sourcing tool/lib/test-scratch.sh (line $src)"; fi
  grep -q '^\. "[^"]*/tool/lib/test-scratch\.sh" own-home' "$f" && continue
  # The installed binary's path (Application Support/dictation/dictation) is a program a suite may run, not a folder; a
  # line under another HOME (a fake remote's stub) says so with `# scratch-ok: <why>`.
  if grep -nE "^[^#]*$LIVE_RE" "$f" | grep -v 'Application Support/dictation/dictation"' | grep -v '# scratch-ok: ' >"$WORK/hits"; then bad "$f names a live folder under the real HOME: $(awk 'NR == 1' "$WORK/hits")"; fi
done
check '[ "$suites" -ge 30 ]' "the scan found the suites ($suites)"
[ "$fail" = 0 ] && pass "each one sources tool/lib/test-scratch.sh before it runs the binary, and names no live folder"

echo "=== 3. the live-key harness keeps its own folder ==="
lkg="$(env -u DICTATION_HARNESS_DIR -u DICTATION_IDLE_STATE -u DICTATION_LIVE_KEYS_LOCK HOME=/H bash -c '. "$1"; s="$(declare -f lkg_helper_resolve)"; printf "%s|%s|%s" "$LKG_IDLE_STATE" "$LKG_LOCK" "$([[ $s == *"\$LKG_DIR/helper"* ]] && echo helper-in-dir)"' _ "$ROOT/tool/lib/live-keys-gate.sh")"
check '[ "$lkg" = "/H/.cache/dictation-harness/validate-live.idle-state|/H/.cache/dictation-harness/live-keys.lock|helper-in-dir" ]' "lock, idle clock and helper are in ~/.cache/dictation-harness ($lkg)"

echo "=== 4. test-scratch.sh ==="
vars=(DICTATION_CONFIG_DIR DICTATION_STATE_DIR DICTATION_LOCAL_STATE_DIR DICTATION_GPT_RECORDINGS_DIR DICTATION_GPT_DICTATION_LOG DICTATION_LOG_PATH)
unset_all=(); for v in "${vars[@]}" DICTATION_TEST_NO_LIVE_DIRS; do unset_all+=(-u "$v" -u "VANSPEAK_${v#DICTATION_}" -u "INKWIRE_${v#DICTATION_}"); done
got="$(env "${unset_all[@]}" TMPDIR="$WORK" bash -c '. "$1"; for v in "${@:2}"; do printf "%s=%s\n" "$v" "${!v}"; done; echo "S=$DICTATION_TEST_SCRATCH"; echo "T=$DICTATION_TEST_NO_LIVE_DIRS"' _ "$ROOT/tool/lib/test-scratch.sh" "${vars[@]}")"
S="$(sed -n 's/^S=//p' <<<"$got")"
check '[ -d "$S" ] && [[ "$S" == "$WORK/dictation-test-scratch."* ]]' "one scratch folder per run, in TMPDIR"
inside=1; for v in "${vars[@]}"; do p="$(sed -n "s|^$v=||p" <<<"$got")"; [[ "$p" == "$S/"* ]] || inside=0; done
check '[ "$inside" = 1 ]' "every folder the binary takes from HOME points into it (${#vars[@]} of them)"
check 'grep -qx "T=1" <<<"$got"' "and the tripwire is set"
nested="$(TMPDIR="$WORK" bash -c ". \"$ROOT/tool/lib/test-scratch.sh\"; o=\$DICTATION_LOCAL_STATE_DIR; . \"$ROOT/tool/lib/test-scratch.sh\"; [ \"\$o\" != \"\$DICTATION_LOCAL_STATE_DIR\" ] && [[ \$DICTATION_LOCAL_STATE_DIR == \"\$DICTATION_TEST_SCRATCH/\"* ]] && echo own")"
check '[ "$nested" = own ]' "a suite run from inside another run (gate.sh's suites) gets its own folders, not the outer run's"
oh="$(env "${unset_all[@]}" bash -c ". \"$ROOT/tool/lib/test-scratch.sh\" own-home; echo \"\${DICTATION_TEST_NO_LIVE_DIRS-}|\${DICTATION_CONFIG_DIR-unset}\"")"
check '[ "$oh" = "1|unset" ]' "own-home sets the tripwire only ($oh)"
check '[ "$(DICTATION_CONFIG_DIR="$WORK/mine" TMPDIR="$WORK" bash -c ". \"$ROOT/tool/lib/test-scratch.sh\"; echo \$DICTATION_CONFIG_DIR")" = "$WORK/mine" ]' "a suite's own folder wins"

echo "=== 5. the binary stops at a live folder under a test ==="
. "$ROOT/tool/lib/test-scratch.sh"
F="$WORK/codex-home"; mkdir -p "$F"
: > "$WORK/empty.toml"
# `keyterms stats` writes a fresh keyterm-hits.json when there is none: the empty ledger found in the live
# ~/.local/state/dictation on 2026-12-01 was one of these.
stats() { env "$@" DICTATION_TEST_ACCOUNT_HOME="$F" HOME="$F" DICTATION_KEYTERMS_FILE="$WORK/empty.toml" DICTATION_KEYTERMS_COMMON_FILE="$WORK/empty.toml" \
  DICTATION_KEYTERMS_CONTACTS_FILE="$WORK/empty.toml" "$BIN" keyterms stats >"$WORK/out" 2>"$WORK/err"; }
live_left() { find "$F" -mindepth 1 | awk -v f="$F/" 'NR <= 3 { sub(f, ""); printf "%s ", $0 }'; }
rc=0; stats || rc=$?
check '[ "$rc" = 0 ] && [ -f "$DICTATION_LOCAL_STATE_DIR/keyterm-hits.json" ] && [ -z "$(live_left)" ]' "with every override set it writes the scratch ledger and nothing under HOME (rc $rc; $(live_left))"
for v in DICTATION_LOCAL_STATE_DIR DICTATION_CONFIG_DIR DICTATION_STATE_DIR; do
  rc=0; stats -u "$v" || rc=$?
  check '[ "$rc" = 78 ] && grep -q "refusing the live folder $F/" "$WORK/err" && [ -z "$(live_left)" ]' "$v unset: exit 78 naming the live folder, nothing written (rc $rc; $(cut -c1-160 "$WORK/err"))"
done
G="$WORK/throwaway"; mkdir -p "$G"
rc=0; env -u DICTATION_LOCAL_STATE_DIR HOME="$G" DICTATION_KEYTERMS_FILE="$WORK/empty.toml" DICTATION_KEYTERMS_COMMON_FILE="$WORK/empty.toml" \
  DICTATION_KEYTERMS_CONTACTS_FILE="$WORK/empty.toml" "$BIN" keyterms stats >/dev/null 2>"$WORK/err" || rc=$?
check '[ "$rc" = 0 ] && [ -f "$G/.local/state/dictation/keyterm-hits.json" ]' "under a HOME that is not the account's (an own-home suite) a test may write (rc $rc)"
rc=0; stats -u DICTATION_LOCAL_STATE_DIR -u DICTATION_TEST_NO_LIVE_DIRS || rc=$?
check '[ "$rc" = 0 ] && [ -f "$F/.local/state/dictation/keyterm-hits.json" ]' "outside a test the same call writes the live ledger: the path the tripwire guards is the real one (rc $rc)"

echo "=== 6. every default the binary takes from HOME without the tripwire is a reviewed one ==="
# Each is another program's file, a path compared, the migration (tripwired at its CLI),
# the hotkey children's HOME, or a file a suite always names with a flag (--db, --dir). Anything new: route it through
# config::live or config::live_home, or add it here with the reason.
REVIEWED='let home = crate::config::home\(\)|Library/Logs/Synergy/|refuse_live_in_tests\(&crate::config::home\(\)\)|join\("Library/Application Support/dictation/dictation"\)$|Library/KeyboardServices/TextReplacements\.db|Library/Mobile'
grep -rn 'config::home()' crates/mac/src --include='*.rs' | grep -v '^crates/mac/src/config.rs:' | grep -vE "$REVIEWED" >"$WORK/unreviewed" || true
check '[ ! -s "$WORK/unreviewed" ]' "no unreviewed config::home() default ($(awk 'NR == 1' "$WORK/unreviewed" | cut -c1-140))"
uses="$(grep -rn 'config::home()' crates/mac/src --include='*.rs' | grep -vc '^crates/mac/src/config.rs:' || true)"
check '[ "$uses" -ge 7 ]' "the scan found them ($uses; 7 since the start-up migration left the app, 2026-12-02)"

exit "$fail"

# shellcheck shell=bash
# test-scratch.sh -- every Mac test and gate writes into folders of its own, never the live bridge's.
#
# Sourced, not executed, by every tool/test-*.sh that runs the binary (right after inkwire-bin.sh) and by
# crates/mac/tool/gate.sh; tool/test-scratch-folders.sh fails when a suite does not. A suite that runs every
# binary under a throwaway HOME of its own (test-deploy-switch) sources it with `own-home`: the tripwire only.
#
# WHY (2026-12-01). The switch to the neutral names was refused on a developer's Mac on its first run: Mac test runs had already written
# ~/Library/Caches/com.vanjobber.dictation (meter traces, the validate-live helper), the Vanspeak era's
# cache and ~/.local/state/dictation (a hits ledger) under the new names, so the migration found the
# new folders taken. Since the switch those are the live bridge's folders. So:
#   1. each run gets one scratch folder, and every DICTATION_* folder the binary would otherwise take
#      from HOME points into it (a value the suite set itself is kept; one inherited from an outer run's
#      scratch, gate.sh's for the suites it runs, is replaced, so no two suites share state);
#   2. DICTATION_TEST_NO_LIVE_DIRS=1 makes the binary stop (exit 78, crates/mac/src/config.rs) when any
#      default still resolves to a folder under the account's own home (from the user database, not HOME),
#      so a missed override fails its suite instead of writing there.
# The live-key harness state that tests share with validate-live (the lock, the person's idle clock, the
# compiled helper) is in tool/lib/live-keys-gate.sh's own folder, ~/.cache/dictation-harness.
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/env.sh" # DICTATION_*, VANSPEAK_* or INKWIRE_*: any of the names

DICTATION_TEST_NO_LIVE_DIRS=1
export DICTATION_TEST_NO_LIVE_DIRS
if [ "${1:-}" != own-home ]; then
  # A run's folder stays until a later run prunes it (an hour on: longer than any suite); only this prefix.
  find "${TMPDIR:-/tmp}" -maxdepth 1 -name 'dictation-test-scratch.*' -type d -mmin +60 -exec rm -rf {} + 2>/dev/null || true
  _outer="${DICTATION_TEST_SCRATCH:-}"
  DICTATION_TEST_SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/dictation-test-scratch.XXXXXX")"
  export DICTATION_TEST_SCRATCH
  for _v in CONFIG_DIR:config STATE_DIR:support LOCAL_STATE_DIR:state GPT_RECORDINGS_DIR:caches/gpt-dictate \
            GPT_DICTATION_LOG:share/gpt-dictations.jsonl LOG_PATH:logs/dictation.log; do
    _n="DICTATION_${_v%%:*}" _cur="${!_n:-}"   # env.sh has already folded VANSPEAK_* and INKWIRE_* into DICTATION_*
    if [ -z "$_cur" ] || { [ -n "$_outer" ] && [[ $_cur == "$_outer/"* ]]; }; then printf -v "$_n" '%s' "$DICTATION_TEST_SCRATCH/${_v#*:}"; fi
    export "${_n?}"
  done
  unset _outer _v _n _cur
  mkdir -p "$DICTATION_CONFIG_DIR" "$DICTATION_STATE_DIR" "$DICTATION_LOCAL_STATE_DIR" "$DICTATION_GPT_RECORDINGS_DIR" \
    "$(dirname "$DICTATION_GPT_DICTATION_LOG")" "$(dirname "$DICTATION_LOG_PATH")"
  touch "$DICTATION_LOG_PATH" # a bridge's log exists from its first start; readers (validate-live's dry runs) expect one
fi

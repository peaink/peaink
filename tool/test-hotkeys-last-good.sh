#!/usr/bin/env bash
# test-hotkeys-last-good -- a reload of hotkeys.toml never leaves the person with nothing (2026-12-02).
#
# WHY: on 2026-12-02 13:28:53 the live bridge's hotkeys file sat in a release worktree; the worktree was removed, the
# reload read no file and logged "[hotkey] registered (file changed): none", and all 35 global hotkeys stayed dead
# until a restart two hours later. dictation-core's last_good rule (crates/core/src/last_good.rs) now keeps the live
# set; this drives the shipped binary to prove the Mac shell applies it.
#
# WHAT IS UNDER TEST (the shipped binary as a scratch resident with no tap; DICTATION_HOTKEYS_FILE names a scratch
# hotkeys file, so the scratch copy registers its chords: two Carbon hotkeys on F18/F19 with all four modifiers, which
# nothing on this Mac uses; scratch folders only, no key posted, nothing runs)
#   - at start both hotkeys register
#   - a file that does not parse keeps both (the existing rule, kept)
#   - a file with no hotkeys (schema only) keeps both: "yields no entries -- keeping the 2 live entries"
#   - every entry disabled keeps both
#   - the file deleted keeps both: "is gone ... keeping the 2 live entries"
#   - the file back with one hotkey registers that one (an ordinary change still applies)
#   - the registry the resident publishes lists what is registered, and a "failed" list
#   - a second resident started on a file naming a missing program registers every hotkey, logs the path and asks for a
#     banner; once that set is live, a change still naming the missing program is refused whole
# Run: bash tool/test-hotkeys-last-good.sh
# shellcheck disable=SC2016,SC2034  # check() evals each condition later (single-quoted on purpose; the variables it names are used there)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
W="$(mktemp -d)"; DP=""
trap '[ -n "$DP" ] && kill "$DP" 2>/dev/null; rm -rf "$W"' EXIT
PASS=0; FAIL=0
check() {  # condition description
  if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi
}
unset DICTATION_SNIPPETS_FILE DICTATION_CUSTOM_SPELLING_FILE DICTATION_POLISH_FILE \
  DICTATION_KEYTERMS_FILE DICTATION_KEYTERMS_COMMON_FILE DICTATION_KEYTERMS_CONTACTS_FILE
C="$W/cfg"; mkdir -p "$C" "$W/state" "$W/local" "$W/hk"
echo off >"$C/gpt-dictate"; echo off >"$C/snippets-sway"; echo off >"$C/snippets-mac"
HK="$W/hk/hotkeys.toml"
two() {
  printf 'schema = 1\n[[hotkey]]\nid = "lg-a"\nkeys = "ctrl+opt+shift+cmd+f18"\nrun = ["/usr/bin/true"]\n'
  printf '[[hotkey]]\nid = "lg-b"\nkeys = "ctrl+opt+shift+cmd+f19"\nrun = ["/usr/bin/true"]\n'
}
two >"$HK"
LOG="$W/log"; : >"$LOG"
# shellcheck disable=SC2094  # the resident appends to its own log; this shell only reads it later
DICTATION_NO_TAP=1 DICTATION_HOTKEYS_FILE="$HK" DICTATION_CONFIG_DIR="$C" DICTATION_STATE_DIR="$W/state" \
  DICTATION_LOCAL_STATE_DIR="$W/local" DICTATION_LOG_PATH="$LOG" DICTATION_GPT_PILL_STATE="$W/local/pill.json" \
  DICTATION_POLISH_SELECTION="$W/local/sel.json" "$BIN" 2>>"$LOG" </dev/null >/dev/null &
DP=$!
for _ in $(seq 1 100); do grep -q '\[hotkey\] registered (start)' "$LOG" 2>/dev/null && grep -q 'watching .*hotkeys.toml' "$LOG" && break; sleep 0.1; done
check 'grep -q "\[hotkey\] registered (start): lg-a=ctrl+opt+shift+cmd+f18, lg-b=ctrl+opt+shift+cmd+f19$" "$LOG"' "at start: both hotkeys registered"
REG="$W/local/hotkeys-registered.json"
check '[ -f "$REG" ] && /usr/bin/python3 -I -c "import json,sys; d=json.load(open(sys.argv[1])); sys.exit(0 if [h[\"id\"] for h in d[\"hotkeys\"]]==[\"lg-a\",\"lg-b\"] and d[\"failed\"]==[] else 1)" "$REG"' \
  "the registry lists both, and an empty failed list"

registers() { grep -c '\[hotkey\] registered' "$LOG" || true; }
since() { tail -n +"$(($1 + 1))" "$LOG"; } # the log after line $1 (captured, then matched: no early-exit reader in a pipe)
logged_since() { grep -q -- "$2" <<<"$(since "$1")"; }
write_broken() { printf 'schema = 1\n[[hotkey]\n' >"$HK"; }
write_empty() { printf 'schema = 1\n' >"$HK"; }
write_disabled() { two | sed 's/^run = \["\/usr\/bin\/true"\]$/&\nenabled = false/' >"$HK"; }
# step <label> <log pattern> <command...>: runs the edit, waits up to 3 s for the pattern (after the edit), and checks
# that no new "registered" line appeared.
step() {
  local label="$1" pat="$2" before lines _; shift 2
  before="$(registers)"; lines="$(wc -l <"$LOG")"
  "$@"
  for _ in $(seq 1 30); do logged_since "$lines" "$pat" && break; sleep 0.1; done
  sleep 0.6 # any second reload of the same save
  check 'logged_since "$lines" "$pat"' "$label: logged '$pat'"
  check '[ "$(registers)" = "$before" ]' "$label: the 2 live hotkeys kept (no new registration)"
}
step "a file that does not parse" "keeping the current registrations" write_broken
step "a file with no hotkeys" "yields no entries .* keeping the 2 live entries" write_empty
step "every entry disabled" "yields no entries .* keeping the 2 live entries" write_disabled
step "the file deleted" "is gone .* keeping the 2 live entries" rm -f "$HK"

lines="$(wc -l <"$LOG")"
printf 'schema = 1\n[[hotkey]]\nid = "lg-a"\nkeys = "ctrl+opt+shift+cmd+f18"\nrun = ["/usr/bin/true"]\n' >"$HK"
for _ in $(seq 1 30); do logged_since "$lines" '\[hotkey\] registered' && break; sleep 0.1; done
check 'logged_since "$lines" "\[hotkey\] registered (settings changed): lg-a=ctrl+opt+shift+cmd+f18$"' \
  "the file back with one hotkey: that one registered (an ordinary change applies)"
check '! grep -q "registered ([a-z ]*): none" "$LOG"' "never 'registered: none'"

# A program that is missing at the start (2026-12-04): orca-config-warden removed ~/.local/bin/bun, three time-stamp
# entries named it, and the restarted bridge refused the whole file with nothing to keep: no hotkey for 48 minutes.
kill "$DP" 2>/dev/null; wait "$DP" 2>/dev/null || true; DP=""
two >"$HK"
printf '[[hotkey]]\nid = "lg-c"\nkeys = "ctrl+opt+shift+cmd+f17"\nrun = ["%s/no-such-bun"]\n' "$W" >>"$HK"
LOG2="$W/log2"; : >"$LOG2"
# shellcheck disable=SC2094  # as above
DICTATION_NO_TAP=1 DICTATION_HOTKEYS_FILE="$HK" DICTATION_CONFIG_DIR="$C" DICTATION_STATE_DIR="$W/state" \
  DICTATION_LOCAL_STATE_DIR="$W/local" DICTATION_LOG_PATH="$LOG2" DICTATION_GPT_PILL_STATE="$W/local/pill.json" \
  DICTATION_POLISH_SELECTION="$W/local/sel.json" "$BIN" 2>>"$LOG2" </dev/null >/dev/null &
DP=$!
for _ in $(seq 1 100); do grep -q '\[hotkey\] registered (start)' "$LOG2" 2>/dev/null && grep -q 'watching .*hotkeys.toml' "$LOG2" && break; sleep 0.1; done
check 'grep -q "\[hotkey\] registered (start): lg-a=ctrl+opt+shift+cmd+f18, lg-b=ctrl+opt+shift+cmd+f19, lg-c=ctrl+opt+shift+cmd+f17$" "$LOG2"' \
  "a missing program at the start: every hotkey registered anyway (nothing was live to keep)"
check 'grep -q "names programs that are not there (start).*no-such-bun is not an executable file" "$LOG2"' "the missing program logged by path"
check 'grep -q "\[notify\] scratch copy: not posted: .*Some hotkeys point at a missing program" "$LOG2"' "and given a banner (not posted from a scratch copy)"
LOG="$LOG2"; lines="$(wc -l <"$LOG")"; before="$(registers)"
printf '[[hotkey]]\nid = "lg-d"\nkeys = "ctrl+opt+shift+cmd+f16"\nrun = ["/usr/bin/true"]\n' >>"$HK"
for _ in $(seq 1 30); do logged_since "$lines" "keeping the current registrations" && break; sleep 0.1; done
check 'logged_since "$lines" "is invalid (settings changed) -- keeping the current registrations: .*no-such-bun is not an executable file"' \
  "once a set is live, a change that still names a missing program is refused whole (the existing rule)"
check '[ "$(registers)" = "$before" ]' "and the live set kept"

echo
echo "test-hotkeys-last-good: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

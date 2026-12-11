#!/usr/bin/env bash
# test-settings-reload -- the settings folder's live reload on the Mac (2026-12-01): one watch on the settings folder
# (the switch files' own SwitchFiles), one per folder that config.toml's [files] points elsewhere, a quiet time, a
# rescan that skips an unchanged merged document by its hash, and an atomic swap of the snippet table.
#
# WHAT IS UNDER TEST (the shipped binary as a scratch resident with no tap and the Mac snippet mode live, so its
# snippet table is loaded and logged; scratch folders only, nothing of the live bridge, no key posted)
#   Each save is exactly one reload, whatever the editor does, and the reloads are prompt: the run's median latency
#   under 400 ms (LIMIT_MS) and every single one under 1500 ms (SPIKE_MS); see LIMITS below:
#   - vim's save (the original renamed to a backup, a new file written, the backup removed)
#   - sed -i (a temporary file renamed over it)
#   - mv of a prepared file over it
#   - git checkout of an older version
#   - a burst of 1000 writes in place (one reload after the burst)
#   - a file that does not parse keeps the last good table (logged with file:line:column); fixing it reloads
#   - config.toml's [builtin] snippets = false drops the built-in snippets; [files] pointing elsewhere moves the watch
#     there, and an edit in that folder reloads
#   - touching a file without changing it reloads nothing (the hash skip)
#   - the person's file vanishing (a cloud drive not mounted, a deleted file) keeps the live table
#   - a drop-in (snippets.d/), the local file and this computer's overlay (hosts/<computer>.toml) each reload once,
#     on the settings folder's one watch
# Run: bash tool/test-settings-reload.sh
# shellcheck disable=SC2016  # check() evals each condition later, so they are single-quoted on purpose
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
# LIMITS (item 175, 2026-12-03). The design's delay is SwitchFiles's 100 ms coalescing plus a 150 ms quiet time, then
# the rescan: about 250 ms plus the work. Until 2026-12-03 every single save had to land under 400 ms, and that failed
# 3 of 5 release gates in one day on one save each (406, 408, 443 ms) while the gate ran 80 tasks at load 9 to 40:
# a sample timed from this shell (a grep of the log every 5 ms) measures the scheduler as much as the reload.
# Measured over 45 gate runs' logs (503 saves): median 282 ms, p90 291 ms, p99 408 ms, worst single save 808 ms; the
# worst run's median was 338 ms and every other run's at most 292 ms. So the promptness the design promises is
# checked where load cannot move it, on the run's median (LIMIT_MS 400: 18 % over the worst median seen), and a single
# save only for what a regression looks like (SPIKE_MS 1500: no reload within the 1.5 s the poll waits, a reload
# that waited for some later tick, a second reload), not for a busy scheduler.
LIMIT_MS="${LIMIT_MS:-400}"
SPIKE_MS="${SPIKE_MS:-1500}"
W="$(mktemp -d)"; DP=""
trap '[ -n "$DP" ] && kill "$DP" 2>/dev/null; rm -rf "$W"' EXIT
PASS=0; FAIL=0
check() {  # condition description
  if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi
}
unset DICTATION_SNIPPETS_FILE DICTATION_HOTKEYS_FILE DICTATION_CUSTOM_SPELLING_FILE DICTATION_POLISH_FILE \
  DICTATION_KEYTERMS_FILE DICTATION_KEYTERMS_COMMON_FILE DICTATION_KEYTERMS_CONTACTS_FILE
C="$W/cfg"; mkdir -p "$C" "$W/state" "$W/local" "$W/elsewhere"
echo off >"$C/gpt-dictate"; echo off >"$C/snippets-sway"; echo live >"$C/snippets-mac"
snip() {  # n: a snippets.toml with n snippets of our own (the built-in three come on top unless turned off)
  local i; printf 'schema = 1\n'
  for ((i = 1; i <= $1; i++)); do printf "[[snippet]]\ntrigger = 'zq%03d'\ntext = 'T%d'\n" "$i" "$i"; done
}
snip 2 >"$C/snippets.toml"
LOG="$W/log"; : >"$LOG"
# shellcheck disable=SC2094  # the resident appends to its own log; this shell only reads it later
DICTATION_NO_TAP=1 DICTATION_HOST=test-host DICTATION_CONFIG_DIR="$C" DICTATION_STATE_DIR="$W/state" DICTATION_LOCAL_STATE_DIR="$W/local" \
  DICTATION_LOG_PATH="$LOG" DICTATION_GPT_PILL_STATE="$W/local/pill.json" DICTATION_POLISH_SELECTION="$W/local/sel.json" \
  "$BIN" 2>>"$LOG" </dev/null >/dev/null &
DP=$!
for _ in $(seq 1 100); do grep -q 'watching .*snippets.toml' "$LOG" 2>/dev/null && grep -q 'table loaded' "$LOG" && break; sleep 0.1; done
check 'grep -q "\[switch\] watching .*config.toml.*snippets.toml" "$LOG"'      "one watch on the settings folder: switch files, config.toml and the customizations"
check 'grep -q "table loaded.*snippets=5 " "$LOG"'                            "at start: our 2 snippets over the built-in 3"

loads() { grep -c 'table loaded' "$LOG" || true; }
now_ms() { local t="${EPOCHREALTIME/./}"; echo $((t / 1000)); }
LAT=(); MS=()
# save <label> <expected snippets=N> <command...>: runs the edit, times the reload from the save's end, then waits
# for any second reload of the same save.
save() {
  local label="$1" want="$2" before t0 ms=-1 _; shift 2
  before="$(loads)"
  "$@"
  t0="$(now_ms)" # from the end of the save (a burst's last write)
  for _ in $(seq 1 300); do
    if [ "$(loads)" -gt "$before" ]; then ms=$(($(now_ms) - t0)); break; fi
    sleep 0.005
  done
  sleep 0.8 # a second reload for the same save would land in here
  local n=$(($(loads) - before)) last; last="$(grep 'table loaded' "$LOG" | tail -1)"
  LAT+=("$label=${ms}ms"); MS+=("$ms")
  check "[ $ms -ge 0 ] && [ $ms -lt $SPIKE_MS ] && [ $n = 1 ] && grep -q 'snippets=$want ' <<<'$last'" "$label: one reload in ${ms} ms (< $SPIKE_MS), snippets=$want (reloads: $n)"
}
vim_save() { mv "$C/snippets.toml" "$C/snippets.toml~"; snip 3 >"$C/snippets.toml"; rm "$C/snippets.toml~"; }
sed_save() { sed -i '' "s/T1'/T1 edited'/" "$C/snippets.toml"; }
mv_save() { snip 4 >"$W/prepared.toml"; mv "$W/prepared.toml" "$C/snippets.toml"; }
burst() { local i; for ((i = 1; i <= 1000; i++)); do snip $((i % 7 + 1)) >"$C/snippets.toml"; done; snip 6 >"$C/snippets.toml"; }

echo "=== each save is one reload (each under ${SPIKE_MS} ms, the run's median under ${LIMIT_MS} ms) ==="
save "vim save (rename to backup, write, remove)" 6 vim_save
save "sed -i" 6 sed_save
save "mv over it" 7 mv_save
git -C "$C" init -q && git -C "$C" add snippets.toml && git -C "$C" -c user.email=t@example.com -c user.name=t commit -qm v4
snip 1 >"$C/snippets.toml"; sleep 0.8
save "git checkout of an older version" 7 git -C "$C" checkout -q -- snippets.toml
save "a burst of 1000 writes in place" 9 burst

echo "=== a broken file keeps the last good table ==="
before="$(loads)"
printf 'schema = 1\n[[snippet]]\ntrigger = = 1\n' >"$C/snippets.toml"
for _ in $(seq 1 100); do grep -q 'keeping the last table' "$LOG" && break; sleep 0.01; done
sleep 0.5
check 'grep -q "snippets.toml:3:11: .*keeping the last table (9 snippets)" "$LOG" && [ "$(loads)" = "$before" ]' "invalid TOML: logged with file:line:column, the 9-snippet table kept"
save "fixed again" 5 bash -c "$(declare -f snip); snip 2 >'$C/snippets.toml'"

echo "=== config.toml and a folder elsewhere ==="
save "config.toml [builtin] snippets = false" 2 bash -c "printf '[builtin]\nsnippets = false\n' >'$C/config.toml'"
snip 8 >"$W/elsewhere/mine.toml"
save "[files] points at another folder" 8 bash -c "printf '[builtin]\nsnippets = false\n[files]\nsnippets = \"$W/elsewhere/mine.toml\"\n' >'$C/config.toml'"
save "an edit in that folder" 1 bash -c "$(declare -f snip); snip 1 >'$W/elsewhere/mine.toml'"
before="$(loads)"; touch "$W/elsewhere/mine.toml"; sleep 0.8
check '[ "$(loads)" = "$before" ]'                                            "a touch without a change: no reload (the hash skip)"
check 'grep -q "\[switch\] watching mine.toml in $W/elsewhere" "$LOG"'          "the watch moved to the folder [files] names"

echo "=== a vanished file keeps the live table (a cloud drive not mounted, a deleted file) ==="
before="$(loads)"
mv "$W/elsewhere/mine.toml" "$W/mine.away"
for _ in $(seq 1 100); do grep -q 'mine.toml is gone' "$LOG" && break; sleep 0.01; done
sleep 0.5
check 'grep -q "mine.toml is gone .*keeping the 1 live entr" "$LOG" && [ "$(loads)" = "$before" ]' "the own file gone: the 1-snippet table kept"
save "the file back, edited" 2 bash -c "$(declare -f snip); snip 2 >'$W/elsewhere/mine.toml'"

echo "=== drop-in folders, the host overlay and the local file (one watch on the settings folder) ==="
printf '[builtin]\nsnippets = false\n' >"$C/config.toml"; sleep 0.8 # back to the settings folder's own 2 snippets (the same table: no reload)
mkdir -p "$C/snippets.d"; snip 1 | sed "s/zq001/zd001/" >"$W/one.toml"
save "a drop-in added (snippets.d/)" 3 mv "$W/one.toml" "$C/snippets.d/01-bot.toml"
save "a local file added (snippets.local.toml)" 4 bash -c "$(declare -f snip); snip 1 | sed s/zq001/zl001/ >'$C/snippets.local.toml'"
mkdir -p "$C/hosts"; printf '[snippets]\nschema = 1\n[[snippets.snippet]]\ntrigger = "zh001"\ntext = "H"\n' >"$W/host.toml"
save "this computer's overlay added (hosts/<computer>.toml)" 5 mv "$W/host.toml" "$C/hosts/test-host.toml"
check 'grep -q "\[switch\] watching .*snippets.d" "$LOG" && [ "$(grep -c "\[switch\] watching" "$LOG")" -le 3 ]' "the drop-in and host folders ride the settings folder's one watch"

echo "        latencies: ${LAT[*]}"
MEDIAN="$(printf '%s\n' "${MS[@]}" | sort -n | awk '{v[NR]=$1} END {print (NR % 2) ? v[(NR+1)/2] : int((v[NR/2]+v[NR/2+1])/2)}')"
check '[ "$MEDIAN" -lt "$LIMIT_MS" ]' "the reloads are prompt: median ${MEDIAN} ms over ${#MS[@]} saves (< $LIMIT_MS)"
kill "$DP" 2>/dev/null || true; wait "$DP" 2>/dev/null || true; DP=""
echo
echo "test-settings-reload: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

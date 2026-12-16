#!/usr/bin/env bash
# test-keyterm-panel-windows -- the key-term panel under the pill on Windows (item 571), through the real dictation.exe
# under Wine on a virtual X display (Xvfb), on a Linux host: `bash tool/test-keyterm-panel-windows.sh DICTATION.EXE`.
# tool/windows-under-wine.sh runs it as its `wine:keyterm-panel` phase.
#
# WHAT IS UNDER TEST (scratch settings folders only; never the person's, never a resident, never a device)
#   1. Click routing (`--probe-pill-click-routes`, the pill's one hit test, pill_draw::press_at): on the idle pill the name
#      renames, the style opens its menu, the free area is free; on the recording pill the cancel control cancels. A
#      free click on the idle pill opens the panel (a helper process) and a second closes it; a click just after a close
#      does not reopen it; a dictation start closes it; a free click on the recording pill opens it again (item 644) and
#      the recording's next second keeps it open; the end of the speech closes it and a delivery waits until its
#      window is gone; a failed
#      dictation's message opens it; hiding the pill closes it; the pill's process holds no more memory after the panel
#      closed than before it opened (CLOSE_SLACK_KIB); the helper's memory while open is under OPEN_MAX_KIB.
#   2. The panel itself (`dictation.exe --keyterms-panel` with DICTATION_KEYTERM_PANEL_PROBE=1: the ComCtl32 ListView
#      shown without the foreground, the Mac's test commands on stdin acting through the same functions a click or a key
#      does, its state as JSON lines): every keyterm of the common, own and contacts lists with its list; add, change in
#      place (the term through the ListView's own label edit: LVM_EDITLABEL, typed text, Return), kind, remove, each
#      written at once and committed with `Edited-By: keyterm-panel` and pushed to a bare upstream; contacts read-only;
#      a duplicate refused; sorting; a full list asks which term to drop, Cancel leaves the lists as they were, Drop and
#      add replaces in one save; Esc (cancel) closes.
#   3. Live search and paste (item 644): each keystroke (EN_CHANGE) narrows the ListView to the terms the typed text
#      starts or is inside, any case, Chinese as written, and names a duplicate or a sound-alike twin; Ctrl+V (its key
#      and its ^V character, through the panel's own loop, IsDialogMessage first) pastes into the add field; a ^V and
#      typed characters posted the moment the window exists land in order, the paste first (item 668, section 4b).
#   4. The kind menu filters: the combo box's pick (CBN_SELCHANGE) of Name, Term or Email shows only that kind
#      in the ListView, Auto all, with the typed text applying too; the header keeps the totals, the status says how many.
#
# Wine's numbers are Wine's: the memory checks here prove the shape (the pill's process the same after a close, the
# helper's memory only while open); the private working set on a real PC comes from the same probe there.
#
# git: the helper commits with `git`, which a Windows program finds as git.exe on its PATH. Here that is the host's own
# git: Wine starts a Unix program named in a Windows path natively, so a git.exe link to /usr/bin/git on WINEPATH is git
# for the helper, with the scratch repositories' Unix paths (Z: is /).
set -euo pipefail
EXE="${1:?usage: test-keyterm-panel-windows.sh DICTATION.EXE}"
EXE="$(cd "$(dirname "$EXE")" && pwd -P)/$(basename "$EXE")"
for t in wine xvfb-run git python3; do command -v "$t" >/dev/null || { echo "test-keyterm-panel-windows: needs $t" >&2; exit 69; }; done
# The whole run on one virtual display of its own (never anyone's screen): the script runs itself again under xvfb-run.
if [ "${KTP_INNER:-}" != 1 ]; then
  exec env KTP_INNER=1 xvfb-run -a -s "-screen 0 1920x1080x24 -nolisten tcp" bash "$0" "$EXE"
fi
export WINEDEBUG=-all WINEDLLOVERRIDES="mscoree,mshtml="
# A prefix made once (wineboot exits 2 on a first run that still made it, so it is judged by its drive_c).
if [ -n "${WINEPREFIX:-}" ] && [ ! -d "$WINEPREFIX/drive_c" ]; then
  mkdir -p "$(dirname "$WINEPREFIX")"; wineboot --init >/dev/null 2>&1 || true; wineserver -w || true
fi

# The bounds (INVENTED-FALLBACK-OK: test thresholds and empty defaults, not display values): the pill's process after a close within
# CLOSE_SLACK_KIB of before; the open panel's helper under OPEN_MAX_KIB.
CLOSE_SLACK_KIB="${CLOSE_SLACK_KIB:-512}"
OPEN_MAX_KIB="${OPEN_MAX_KIB:-65536}"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }
check() { if [ "$1" = true ]; then pass "$2"; else fail "$2 (${3:-})"; fi; }
G() { git -c user.name=fixture -c user.email=fixture@example.com -c core.hooksPath=/dev/null -c init.defaultBranch=main "$@"; }
mkdir -p "$W/bin" && ln -s "$(command -v git)" "$W/bin/git.exe"
export WINEPATH="Z:${W//\//\\}\\bin"
# The helper's commits: a fixed identity, no global or system git settings, no hooks.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_AUTHOR_NAME=fixture GIT_AUTHOR_EMAIL=fixture@example.com GIT_COMMITTER_NAME=fixture GIT_COMMITTER_EMAIL=fixture@example.com

# A settings folder of synthetic lists, a git clone of its own with a bare upstream.
setup() {
  local d="$1"
  mkdir -p "$d/cfg" "$d/state"
  printf '[builtin]\nkeyterms = false\n' > "$d/cfg/config.toml"
  printf 'schema = 1\n[[keyterm]]\nterm = "Inkwire"\nkind = "term"\n[[keyterm]]\nterm = "ClickHouse"\nkind = "term"\n' > "$d/cfg/keyterms-common.toml"
  printf '# mine, synthetic\nschema = 1\n[[keyterm]]\nterm = "Tailscale"\nkind = "term"\n' > "$d/cfg/keyterms.toml"
  printf 'schema = 1\n[[keyterm]]\nterm = "Odalys Fairweather"\nkind = "name"\n[[keyterm]]\nterm = "o.fairweather@example.com"\nkind = "email"\n' > "$d/cfg/keyterms-contacts.toml"
  printf 'keyterms-contacts.toml\n' > "$d/cfg/.gitignore"
  G init -q --bare "$d/upstream.git"
  G -C "$d/cfg" init -q -b main
  G -C "$d/cfg" add -A && G -C "$d/cfg" commit -qm init
  G -C "$d/cfg" remote add origin "$d/upstream.git" && G -C "$d/cfg" push -q -u origin main
}
# envs DIR: the scratch environment of one settings folder, into the array ENVS.
envs() { ENVS=("DICTATION_CONFIG_DIR=$1/cfg" "DICTATION_STATE_DIR=$1/state" "DICTATION_LOG_PATH=$1/log"); }

echo "== 1. click routing on the pill"
setup "$W/a"
# The probe pauses 3 s at its two `mark:` lines, and this process's Wine process is read from outside then (Linux's
# Private_Clean + Private_Dirty: Wine's own counters report no private figure).
private_kib() { awk '/^Private_(Clean|Dirty):/ { k += $2 } END { print k + 0 }' "/proc/$1/smaps_rollup" 2>/dev/null; }
envs "$W/a"; env "${ENVS[@]}" DICTATION_PROBE_MARK_S=3 timeout --foreground 120 wine "$EXE" --probe-pill-click-routes > "$W/routes.out" 2> "$W/routes.err" &
probe_job=$!
mark_mem() { # the marker's text: the probe's Wine process's private KiB once the line is there
  local t=0
  until grep -q "mark: $1" "$W/routes.out" 2>/dev/null || [ "$t" -ge 600 ]; do sleep 0.1; t=$((t + 1)); done
  sleep 1
  private_kib "$(pgrep -n -f -- 'dictation.exe --probe-pill-click-routes' || echo 0)"
}
lb="$(mark_mem 'before the panel')"; la="$(mark_mem 'after it closed')"; la2="$(mark_mem 'after five opens and closes')"
wait "$probe_job" || true
tr -d '\r' < "$W/routes.out" > "$W/routes.txt"
r() { awk -v k="$1" 'index($0, k) && !n { print; n = 1 }' "$W/routes.txt"; }
ends() { [[ $1 == *"$2" ]] && echo true || echo false; }
check "$(ends "$(r 'idle name')" ': Rename')" "idle: the name renames" "$(r 'idle name')"
check "$(ends "$(r 'idle style')" ': Style')" "idle: the style opens its menu" "$(r 'idle style')"
check "$(ends "$(r 'idle free')" ': Free')" "idle: the free area is free" "$(r 'idle free')"
check "$(ends "$(r 'recording cancel')" ': Cancel')" "recording: the × cancels" "$(r 'recording cancel')"
check "$(ends "$(r 'idle free click')" 'open true')" "a free click opens the panel" "$(r 'idle free click')"
check "$(ends "$(r 'second free click')" 'open false')" "a second click closes it" "$(r 'second free click')"
check "$(ends "$(r 'right after the close')" 'open false')" "a click just after a close does not reopen it" "$(r 'right after the close')"
check "$(ends "$(r '0.7 s after')" 'open true')" "a later click opens it again" "$(r '0.7 s after')"
check "$(ends "$(r 'a dictation starts')" 'open false')" "a dictation start closes it" "$(r 'a dictation starts')"
check "$(ends "$(r 'recording free click')" 'open true')" "a free click while recording opens the panel" "$(r 'recording free click')"
check "$(ends "$(r "the recording's next second")" 'open true')" "the recording goes on with the panel open" "$(r "the recording's next second")"
check "$([[ "$(r 'gone before the delivery')" == *'delivery true ('* ]] && echo true || echo false)" "the end of the speech: the panel's window is gone before the delivery" "$(r 'gone before the delivery')"
check "$(ends "$(r 'the speech is finished: panel open')" 'open false')" "the end of the speech closes the panel" "$(r 'the speech is finished: panel open')"
check "$(ends "$(r 'failed free click')" 'open true')" "a failed dictation's message opens it" "$(r 'failed free click')"
check "$(ends "$(r 'the pill hides')" 'open false')" "hiding the pill closes it" "$(r 'the pill hides')"
read -r fb fa <<<"$(r 'footprint of this process' | sed -E 's/.*before the panel ([0-9]+) KiB, after it closed ([0-9]+) KiB.*/\1 \2/')"
if [[ $(r 'footprint of this process') == *"(working set;"* ]]; then
  echo "  SKIP  the pill's process by Windows' counters: this Wine reports only the working set (shared pages included); the Linux reading below decides"
else
check "$([ -n "${fb:-}" ] && [ -n "${fa:-}" ] && [ "$fb" -gt 0 ] && [ "$fa" -le $((fb + CLOSE_SLACK_KIB)) ] && echo true || echo false)" "the pill's process after the panel closed: ${fa:-?} KiB, before ${fb:-?} KiB (slack $CLOSE_SLACK_KIB)" "$(r 'footprint of this process')"
fi
hp="$(r "helper while open" | sed -nE 's/.*while open: [a-z ]+ ([0-9]+) KiB.*/\1/p')"
check "$([ -n "$hp" ] && [ "$hp" -gt 0 ] && [ "$hp" -le "$OPEN_MAX_KIB" ] && echo true || echo false)" "the open panel's helper: ${hp:-?} KiB (at most $OPEN_MAX_KIB)" "$(r 'helper while open')"
check "$([ -n "$lb" ] && [ "$lb" -gt 0 ] && [ -n "$la" ] && [ "$la" -le $((lb + CLOSE_SLACK_KIB)) ] && echo true || echo false)" "the pill's Wine process (Linux private) after the panel closed: $la KiB, before $lb KiB (slack $CLOSE_SLACK_KIB)"
check "$([ -n "$la2" ] && [ "$la2" -gt 0 ] && [ "$la2" -le $((la + CLOSE_SLACK_KIB)) ] && echo true || echo false)" "four more opens and closes leave nothing more: $la2 KiB after the fifth close, $la KiB after the first"
echo "  (probe) $(r 'footprint of this process')"
echo "  (probe) $(r 'helper while open')"

echo "== 2. the panel"
setup "$W/b"
# Commands with a pause after each (the commit thread pushes in the background).
script() {
  echo 'pill 24 300 444 366'
  sleep 3
  for c in "$@"; do printf '%s\n' "$c"; sleep 1.2; done
  # The panel may have closed itself already (Esc with nothing pending): its stdin is gone then.
  { echo close; } 2>/dev/null || true
}
run_panel() { # name commands...
  local name="$1"; shift
  envs "$W/b"
  script "$@" | env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 timeout --foreground 180 wine "$EXE" --keyterms-panel > "$W/$name.raw" 2> "$W/$name.err" &
  local job=$!
  # The helper's Wine process as Linux counts it (Pss, Private_*), once it has drawn its rows.
  sleep 5
  local hp; hp="$(pgrep -n -f -- 'dictation.exe --keyterms-panel' || true)"
  if [ -n "$hp" ] && [ -r "/proc/$hp/smaps_rollup" ]; then
    awk '/^Pss:/ { pss = $2 } /^Private_(Clean|Dirty):/ { priv += $2 } END { print pss + 0, priv + 0 }' "/proc/$hp/smaps_rollup" > "$W/$name.mem" || true
  fi
  wait "$job" || true
  tr -d '\r' < "$W/$name.raw" | grep '^{' > "$W/$name.jsonl" || true
}
# j NAME EXPR: EXPR over the panel's JSON lines L (a bool prints true or false).
j() { python3 -I -c "import json,sys; L=[json.loads(l) for l in open(sys.argv[1])]
try: v = eval(sys.argv[2])
except Exception as e: v = f'error: {e!r}'
print(str(v).lower() if isinstance(v, bool) else v)" "$W/$1.jsonl" "$2"; }
run_panel edits 'sort term asc' $'add Brotli' $'change Tailscale\tTailnet' $'kind Tailnet\tname' 'remove ClickHouse' 'remove Odalys Fairweather' 'add inkwire' 'sort uses desc' 'sort source asc' 'add Lz4' 'dump'
check "$(j edits "len(L) == 11")" "one state line per command" "$(j edits "len(L)") lines; stderr: $(tail -c 300 "$W/edits.err" | tr '\n' ' ')"
check "$(j edits "[r[0] for r in L[0]['rows']] == ['ClickHouse','Inkwire','Odalys Fairweather','o.fairweather@example.com','Tailscale']")" "every list's terms, sorted by term (letters folded)" "$(j edits "L[0]['rows']")"
check "$(j edits "[r[2] for r in L[0]['rows']] == ['common','common','contacts','contacts','mine']")" "each with its list"
check "$(j edits "L[0]['header'] == '4 of ' + L[0]['header'].split(' of ')[1].split(' ')[0] + ' names and terms · 1 email address'")" "the count against the cap" "$(j edits "L[0]['header']")"
check "$(j edits "L[1]['status'].startswith('Saved: add Brotli') and 'Brotli' in [r[0] for r in L[1]['rows']] and L[1]['field'] == ''")" "add saves at once and empties the field" "$(j edits "L[1]['status']")"
check "$(j edits "'Tailnet' in [r[0] for r in L[2]['rows']] and 'Tailscale' not in [r[0] for r in L[2]['rows']] and L[2]['selected'] == 'Tailnet'")" "a term changed in place (the ListView's label edit)" "$(j edits "[L[2]['status'], L[2]['selected']]")"
check "$(j edits "[r[1] for r in L[3]['rows'] if r[0]=='Tailnet'] == ['name']")" "a kind changed in place"
check "$(j edits "'ClickHouse' not in [r[0] for r in L[4]['rows']]")" "remove (from the common list)"
check "$(j edits "'contacts' in L[5]['status'] and L[5]['error'] and 'Odalys Fairweather' in [r[0] for r in L[5]['rows']]")" "a contact is read-only" "$(j edits "L[5]['status']")"
check "$(j edits "'listed already' in L[6]['status'] and L[6]['error']")" "a duplicate is refused" "$(j edits "L[6]['status']")"
check "$(j edits "L[7]['sort'] == ['uses','desc'] and L[8]['sort'] == ['source','asc'] and L[8]['rows'][0][2] == 'common'")" "sorting by uses and by list"
check "$(j edits "all(x['table_rows'] == len(x['rows']) for x in L)")" "the ListView shows every row"
check "$(j edits "L[0]['frame'][2] >= 520 and L[0]['frame'][1] == 366 + 6")" "the panel opens under the pill, at least 520 px wide" "$(j edits "L[0]['frame']")"
own="$(cat "$W/b/cfg/keyterms.toml")"
check "$([[ $own == '# mine, synthetic'* && $own == *'term = "Tailnet"'*'kind = "name"'* && $own == *'"Brotli"'* ]] && echo true || echo false)" "keyterms.toml written, its header kept"
check "$([[ $(cat "$W/b/cfg/keyterms-common.toml") == *ClickHouse* ]] && echo false || echo true)" "keyterms-common.toml written"
# The commit's outcome reaches the status line (the dump after `add Lz4`, once its commit thread has answered).
check "$(j edits "L[10]['status'].startswith('Saved: add Lz4 · ') and 'committed' in L[10]['status']")" "the commit's outcome is shown in the status line" "$(j edits "L[10]['status']")"
pss=""; priv=""; read -r pss priv < "$W/edits.mem" 2>/dev/null || true
check "$([ -n "$pss" ] && [ "$pss" -gt 0 ] && [ "$pss" -le "$OPEN_MAX_KIB" ] && echo true || echo false)" "the open panel's Wine process: PSS $pss KiB, private $priv KiB (at most $OPEN_MAX_KIB)"
# Commits and the push, when this Wine lets the helper run the host's git (the outcome above says which).
if [ "$(G -C "$W/b/cfg" rev-list --count main)" -gt 1 ]; then
  subjects="$(G -C "$W/b/cfg" log -5 --format='%s|%(trailers:key=Edited-By,valueonly,separator=)' main)"
  check "$( [ "$(printf '%s\n' "$subjects" | grep -c '|keyterm-panel$')" = 5 ] && echo true || echo false)" "five commits, each with Edited-By: keyterm-panel" "$subjects"
  check "$([[ $'\n'$subjects == *$'\n'"chore(keyterms): remove ClickHouse|"* ]] && echo true || echo false)" "the commit subjects name the change"
  check "$([ "$(G -C "$W/b/cfg" rev-parse main)" = "$(G --git-dir "$W/b/upstream.git" rev-parse main)" ] && echo true || echo false)" "pushed to the upstream"
  check "$([ -z "$(G -C "$W/b/cfg" status --porcelain)" ] && echo true || echo false)" "nothing left uncommitted" "$(G -C "$W/b/cfg" status --porcelain | tr '\n' ' ')"
  GIT_RAN=1
else
  echo "  SKIP  the commits and the push: the helper could not run git under this Wine ($(j edits "L[10]['status'].split(' · ', 1)[-1]")); dictation-core's commit_edited_files tests and the Mac suite cover them"
  G -C "$W/b/cfg" add -A && G -C "$W/b/cfg" commit -qm "the panel's edits (git did not run under Wine)"
  GIT_RAN=0
fi

echo "== 3. a full list"
cap="$(j edits "L[0]['header'].split(' of ')[1].split(' ')[0]")"
have="$(j edits "sum(1 for r in L[-1]['rows'] if r[1] != 'email')")"
python3 -I - "$W/b/cfg/keyterms.toml" "$cap" "$have" <<'EOF'
import sys
p, cap, have = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
with open(p, "a") as f:
    for i in range(cap - have):
        f.write(f'\n[[keyterm]]\nterm = "Filler{i:03}"\nkind = "term"\n')
EOF
G -C "$W/b/cfg" commit -qam "fill to the cap"
run_panel full 'sort term asc' 'add Zstd' 'cancel' 'add Zstd' 'drop Filler007' 'cancel'
check "$(j full "L[0]['header'].startswith('$cap of $cap')")" "the list is full: $cap of $cap" "$(j full "L[0]['header']")"
check "$(j full "L[1]['pending'] == 'Zstd' and 'pick one to drop' in L[1]['status'] and L[1]['button'].startswith('Drop and add') and L[1]['cancel_shown'] and L[1]['sort'] == ['uses','asc']")" "a full list asks which term to drop" "$(j full "[L[1]['status'], L[1]['button']]")"
check "$(j full "L[2]['pending'] is None and 'Zstd' not in [r[0] for r in L[2]['rows']] and L[2]['button'] == 'Remove' and not L[2]['cancel_shown']")" "Cancel leaves the lists as they were"
check "$(j full "'Zstd' in [r[0] for r in L[4]['rows']] and 'Filler007' not in [r[0] for r in L[4]['rows']] and L[4]['header'].startswith('$cap of $cap')")" "Drop and add replaces in one save" "$(j full "L[4]['status']")"
if [ "$GIT_RAN" = 1 ]; then
  last="$(G -C "$W/b/cfg" log -1 --format=%s)"
  check "$([ "$last" = 'chore(keyterms): add Zstd; remove Filler007' ] && echo true || echo false)" "one commit for the replace" "$last"
fi
check "$(j full "len(L) == 5")" "Esc (cancel) with nothing pending closes the panel"

echo "== 4. live search and paste (item 644)"
setup "$W/c"
printf 'schema = 1\n[[keyterm]]\nterm = "Siobhan Nguyen"\nkind = "name"\n[[keyterm]]\nterm = "深圳市"\nkind = "term"\n' >> "$W/c/cfg/keyterms.toml"
run_search() { envs "$W/c"; script "$@" | env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 timeout --foreground 180 wine "$EXE" --keyterms-panel > "$W/search.raw" 2> "$W/search.err" || true; tr -d '\r' < "$W/search.raw" | grep '^{' > "$W/search.jsonl" || true; }
run_search 'sort term asc' 'type c' 'type CLICKH' 'type click house' 'type 圳' 'type Siobhan Nguen' 'type ' 'paste Tailsc' 'paste Siobhan Wynne'
check "$(j search "len(L) == 9")" "one state line per command" "$(j search "len(L)") lines; stderr: $(tail -c 300 "$W/search.err" | tr '\n' ' ')"
check "$(j search "[r[0] for r in L[1]['rows']] == ['ClickHouse','o.fairweather@example.com','Tailscale'] and L[1]['matches'] == ['Starts','Contains','Contains']")" "one letter: the terms it starts or is inside" "$(j search "[[r[0] for r in L[1]['rows']], L[1]['matches']]")"
check "$(j search "[r[0] for r in L[2]['rows']] == ['ClickHouse'] and L[2]['status'].startswith('1 listed term matches')")" "any case, narrowed on each keystroke" "$(j search "L[2]['status']")"
check "$(j search "L[3]['matches'] == ['Same'] and L[3]['status'].startswith('Already listed') and L[3]['error']")" "a duplicate is named before it is added" "$(j search "L[3]['status']")"
check "$(j search "[r[0] for r in L[4]['rows']] == ['深圳市']")" "Chinese, in the middle of a term" "$(j search "L[4]['rows']")"
check "$(j search "[r[0] for r in L[5]['rows']] == ['Siobhan Nguyen'] and L[5]['matches'] == ['SoundsLike'] and 'sounds like' in L[5]['status']")" "a sound-alike twin is named before it is added" "$(j search "L[5]['status']")"
check "$(j search "len(L[6]['rows']) == len(L[0]['rows']) and L[6]['status'] == ''")" "an empty field shows the whole list"
check "$(j search "L[7]['paste_taken'] and L[7]['field'] == 'Tailsc' and [r[0] for r in L[7]['rows']] == ['Tailscale']")" "Ctrl+V pastes into the add field, and the paste searches" "$(j search "[L[7]['field'], L[7]['paste_taken']]")"
check "$(j search "L[8]['field'] == 'Siobhan Wynne' and 'Siobhan Nguyen' in [r[0] for r in L[8]['rows']]")" "a pasted name shows its sound-alike" "$(j search "[L[8]['field'], L[8]['rows'], L[8]['status']]")"

echo "== 4b. a paste pressed at once: never lost (item 668)"
# A Mac panel ran a first-key ⌘V at once and lost it. Here the ^V character and the typed characters are posted to the
# add field the moment the window exists, the way a person's keys arrive in its queue: the panel's own loop takes them
# in order and the edit control pastes synchronously, so the paste and then the keys must all be in the field.
setup "$W/p"
printf '[[keyterm]]\nterm = "Brotli"\nkind = "term"\n' >> "$W/p/cfg/keyterms.toml"
G -C "$W/p/cfg" commit -qam "paste fixture"
envs "$W/p"
{ echo 'pill 24 300 444 366'; echo 'ctrlv Brot'; echo 'keys li'; sleep 3; echo 'sort term asc'; echo 'clip-restore'; sleep 1; { echo close; } 2>/dev/null || true; } |
  env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 timeout --foreground 180 wine "$EXE" --keyterms-panel > "$W/paste-at-once.raw" 2> "$W/paste-at-once.err" || true
tr -d '\r' < "$W/paste-at-once.raw" | grep '^{' > "$W/paste-at-once.jsonl" || true
check "$(j paste-at-once "L[-1]['field'] == 'Brotli' and [r[0] for r in L[-1]['rows']] == ['Brotli']")" "Ctrl+V the moment the panel opens, keys typed right after it: the paste then the keys, in order, and the search narrowed" "$(j paste-at-once "[x['field'] for x in L]"); stderr: $(tail -c 300 "$W/paste-at-once.err" | tr '\n' ' ')"

echo "== 5. the kind menu filters the list"
setup "$W/k" # a fixture of its own: the search fixture's second schema line makes keyterms.toml refuse a save
printf '[[keyterm]]\nterm = "Siobhan Nguyen"\nkind = "name"\n' >> "$W/k/cfg/keyterms.toml"
G -C "$W/k/cfg" commit -qam "kind fixture"
run_kinds() { envs "$W/k"; script "$@" | env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 timeout --foreground 180 wine "$EXE" --keyterms-panel > "$W/kinds.raw" 2> "$W/kinds.err" || true; tr -d '\r' < "$W/kinds.raw" | grep '^{' > "$W/kinds.jsonl" || true; }
run_kinds 'sort term asc' 'pick Name' 'pick Email' 'pick Term' 'type c' 'pick Auto' 'type ' 'pick Name' $'add Quinn Abara\tName'
check "$(j kinds "len(L) == 9")" "one state line per command" "$(j kinds "len(L)") lines; stderr: $(tail -c 300 "$W/kinds.err" | tr '\n' ' ')"
# kinds(i): the kinds of line i's rows; every(k): the terms of that kind in the whole list (line 0).
K="kinds=lambda i: {r[1] for r in L[i]['rows']}; every=lambda k: [r[0] for r in L[0]['rows'] if r[1]==k]"
check "$(j kinds "exec(\"$K\") or (kinds(1) == {'name'} and [r[0] for r in L[1]['rows']] == every('name') and L[1]['status'] == f\"{len(every('name'))} of {len(L[0]['rows'])} shown: names\" and L[1]['add_kind'] == 'Name' and L[1]['header'] == L[0]['header'] and L[1]['table_rows'] == len(L[1]['rows']))")" "Name (CBN_SELCHANGE) shows only the names in the ListView; the header keeps the totals, the status says how many" "$(j kinds "[L[1]['rows'], L[1]['status'], L[1]['header']]")"
check "$(j kinds "exec(\"$K\") or (kinds(2) == {'email'} and len(L[2]['rows']) == len(every('email')) and L[2]['status'].endswith('shown: email addresses'))")" "Email shows only the addresses" "$(j kinds "[L[2]['rows'], L[2]['status']]")"
check "$(j kinds "exec(\"$K\") or (kinds(3) == {'term'} and len(L[3]['rows']) == len(every('term')))")" "Term shows only the terms" "$(j kinds "L[3]['rows']")"
check "$(j kinds "[r[0] for r in L[4]['rows']] == ['ClickHouse','Tailscale'] and L[4]['status'] == f\"2 of {len(L[0]['rows'])} shown: terms matching “c”\"")" "the kind and the typed text both apply" "$(j kinds "[L[4]['rows'], L[4]['status']]")"
check "$(j kinds "[r[0] for r in L[5]['rows']] == [r[0] for r in L[0]['rows'] if 'c' in r[0].lower()] and len({r[1] for r in L[5]['rows']}) > 1 and L[5]['add_kind'] == 'Auto'")" "Auto shows every kind again, the search still on" "$(j kinds "L[5]['rows']")"
check "$(j kinds "len(L[6]['rows']) == len(L[0]['rows']) and L[6]['status'] == ''")" "Auto and an empty field: the whole list"
check "$(j kinds "['Quinn Abara','name'] in [r[:2] for r in L[8]['rows']] and {r[1] for r in L[8]['rows']} == {'name'} and L[8]['add_kind'] == 'Name'")" "a term added with Name chosen is a name, shown under the filter that stays on" "$(j kinds "[L[8]['rows'], L[8]['status']]")"

echo
echo "test-keyterm-panel-windows: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

#!/usr/bin/env bash
# test-keyterm-panel -- the key-term panel under the pill (item 567), through the shipped binary.
#
# WHAT IS UNDER TEST (scratch settings folders only; never the person's, never the live bridge)
#   1. Click routing (`--probe-pill-click-routes`, the pill's one hit test): on the idle pill the name renames, a chip
#      opens its menu, the free area is free; on the recording pill the cancel control cancels and the name renames.
#      A free click on the idle pill opens the panel (a helper process) and a second closes it; a click just after a
#      close does not reopen it; a dictation start closes it; a free click on the recording pill opens it again (item
#      644) while the recording goes on and the frontmost app stays frontmost; the end of the speech closes it and a
#      delivery waits until its window is gone; the pill's own process holds no more memory after the panel closed
#      than before it opened (CLOSE_SLACK_KIB), and no more live allocations (CLOSE_LIVE_KIB); a second run with a
#      planted leak (PLANT_KIB, half from malloc, half mapped) must fail both. Held memory, not the footprint
#      (2026-12-30): the system's page scan adds malloc's freed pages to a footprint with nothing allocated
#      (test-gpt-memory.sh's header). It failed two gates that day at +1648 and +1712 KiB; of 60 probes, 16 read
#      +800 to +1808 KiB of footprint, with at most +240 held.
#   2. The panel itself (`dictation --keyterms-panel` with DICTATION_KEYTERM_PANEL_PROBE=1: shown, never key, test
#      commands on stdin acting through the same functions a click or a key does, its state as JSON lines):
#      every keyterm of the common, own and contacts lists with its list; add, change in place (term, kind),
#      remove, each written at once and committed with `Edited-By: keyterm-panel` and pushed to a bare upstream;
#      contacts read-only; a duplicate refused; sorting; a full list asks which term to drop, Cancel leaves the
#      lists as they were, Drop and add replaces in one save; Esc (cancel) closes; the helper's lifetime peak
#      footprint, read after every command has redrawn the table, under OPEN_MAX_KIB (until 2026-12-29 this read
#      the footprint 1.5 s after the start, before the first redraw, which put 220 MB of graphics memory on the
#      helper every time; a late reading on a busy Mac found it once: 236816 KiB).
#   3. Live search and paste (item 644): each keystroke narrows the table to the terms the typed text starts or is
#      inside, any case, Chinese as written, and names a duplicate or a sound-alike twin; ⌘V pastes into the add
#      field through the panel's own key-equivalent handling (the helper has no Edit menu), the clipboard put back.
#   5. Read from outside (item 644): validate-live's helper reads a probe panel as its panel runs read the person's: the
#      rows, the field and the narrowed rows through Accessibility, Remove disabled then enabled, a row found by its
#      term; every click it is asked for refused by its guard. Skipped without Accessibility.
#   6. The kind menu filters: Name, Term or Email shows only that kind, Auto all, with the typed text
#      applying too; the header keeps the totals and the status line says how many are shown; a term added with
#      Name chosen is a name and the filter stays on.
#   7. Typing at once (item 644): key events sent to the panel's window right after the open all reach the add field,
#      in order; with the field dropping every key in its first 0.8 s (the seam, as the live text input did on a macOS 26 Mac)
#      they are held and replayed once it takes them; the control without the gate loses them.
#   7b. A paste pressed at once (item 668): a ⌘V key-down sent to the window right after the open (its key-equivalent
#      pass first, as the window server's arrives) lands, and keys typed right after it follow it in order; with the
#      field dropping every key and editing command in its first 0.8 s (the seam) a ⌘V at 0, 0.1, 0.3 and 0.6 s is held
#      and sent again until it lands, keys typed before it keep their place, and the control without the gate loses it;
#      the clipboard put back.
#   8. The bundled layout (item 644): the helper run from an app bundle laid out as the cask installs it
#      (tool/validate-live/scratch-app.sh, ad hoc signed): LSUIElement and the hardened runtime, typing at once as in
#      7, a paste at once as in 7b, and the Accessibility read of 5. validate-live --panel-app runs the live panel
#      from such a bundle.
# Run: bash tool/test-keyterm-panel.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
. "$ROOT/tool/lib/clipboard-lock.sh"

# The bounds (INVENTED-FALLBACK-OK: test thresholds, not display values): the pill's process after a close holds at most
# CLOSE_SLACK_KIB more than before (measured +128..+288) and CLOSE_LIVE_KIB more of live allocations (0..+9);
# the open panel's helper, at its peak, under OPEN_MAX_KIB (measured 25.4-25.9 MB, 2026-12-29, once 29.6: the system's
# page scan can add malloc's freed pages, up to about 5 MB here; see test-gpt-memory.sh).
CLOSE_SLACK_KIB="${CLOSE_SLACK_KIB:-512}"
CLOSE_LIVE_KIB="${CLOSE_LIVE_KIB:-256}"
PLANT_KIB=2048
OPEN_MAX_KIB="${OPEN_MAX_KIB:-40960}"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }
check() { if [ "$1" = true ]; then pass "$2"; else fail "$2 (${3:-})"; fi; }
# The clipboard for one section: no other suite uses it meanwhile (lib/clipboard-lock.sh). Not free = this suite fails.
clip_section() { clip_lock test-keyterm-panel || { fail "$CLIP_LOCK_WHY"; exit 1; }; }
G() { git -c user.name=fixture -c user.email=fixture@example.com -c core.hooksPath=/dev/null "$@"; }

# The main screen's height (points): this suite's pill and panel stay in its bottom-left corner, clear of the top-centre
# pill the other on-screen suites (test-cancel, test-display-name) show while moon runs them beside this one.
SCREEN_H="$(osascript -l JavaScript -e 'ObjC.import("AppKit"); $.NSScreen.mainScreen.frame.size.height' 2>/dev/null || echo 900)"
SCREEN_H="${SCREEN_H%%.*}"

# A settings folder of synthetic lists, a git clone of its own with a bare upstream.
setup() {
  local d="$1"
  mkdir -p "$d/cfg" "$d/state" "$d/local" "$d/pill"
  # The pill's remembered spot (dictation-core pill_spot: y down from the screen's top), near the bottom-left corner.
  printf '{"pill_spot": {"x": 24, "top": %s}}\n' "$((SCREEN_H - 160))" > "$d/pill/state.json"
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
envs() { ENVS=("DICTATION_CONFIG_DIR=$1/cfg" "DICTATION_STATE_DIR=$1/state" "DICTATION_LOCAL_STATE_DIR=$1/local" "DICTATION_LOG_PATH=$1/log" "DICTATION_GPT_PILL_STATE=$1/pill/state.json" "DICTATION_CUES=off" "GIT_CONFIG_GLOBAL=/dev/null"); }

echo "== 1. click routing on the pill"
setup "$W/a"
envs "$W/a"; env "${ENVS[@]}" "$BIN" --probe-pill-click-routes > "$W/routes.out" 2> "$W/routes.err" || true
r() { awk -v k="$1" 'index($0, k) && !n { print; n = 1 }' "$W/routes.out"; }
# ends LINE SUFFIX: true when the line ends with SUFFIX.
ends() { [[ $1 == *"$2" ]] && echo true || echo false; }
check "$(ends "$(r 'idle name')" ': Rename')" "idle: the name renames" "$(r 'idle name')"
check "$(ends "$(r 'idle chip')" ': Chip')" "idle: a chip opens its menu" "$(r 'idle chip')"
check "$(ends "$(r 'idle free')" ': Free')" "idle: the free area is free" "$(r 'idle free')"
check "$(ends "$(r 'recording cancel')" ': Cancel')" "recording: the × cancels" "$(r 'recording cancel')"
check "$(ends "$(r 'recording name')" ': Rename')" "recording: the name renames" "$(r 'recording name')"
check "$(ends "$(r 'idle free click')" 'open true')" "a free click opens the panel" "$(r 'idle free click')"
check "$(ends "$(r 'second free click')" 'open false')" "a second click closes it" "$(r 'second free click')"
check "$(ends "$(r 'right after the close')" 'open false')" "a click just after a close does not reopen it" "$(r 'right after the close')"
check "$(ends "$(r '0.7 s after')" 'open true')" "a later click opens it again" "$(r '0.7 s after')"
check "$(ends "$(r 'a dictation starts')" 'open false')" "a dictation start closes it" "$(r 'a dictation starts')"
check "$(ends "$(r 'recording free click')" 'open true')" "a free click while recording opens the panel" "$(r 'recording free click')"
check "$(ends "$(r 'while the panel is open: pill')" 'pill Recording')" "the recording goes on while the panel is open" "$(r 'while the panel is open: pill')"
check "$(ends "$(r 'frontmost app unchanged')" 'unchanged true')" "the frontmost app stays frontmost" "$(r 'frontmost app unchanged')"
check "$([[ "$(r 'gone before the delivery')" == *'delivery true ('* ]] && echo true || echo false)" "the end of the speech: the panel's window is gone before the delivery" "$(r 'gone before the delivery')"
check "$(ends "$(r 'the speech is finished: panel open')" 'open false')" "the end of the speech closes the panel" "$(r 'the speech is finished: panel open')"
# mem FILE WHAT: "BEFORE AFTER" (KiB) of one figure of the pill's own process, or nothing when the probe did not print it.
mem() { sed -nE "s/^memory of this process \(the pill's\), $2: before the panel ([0-9]+) KiB, after it closed ([0-9]+) KiB\$/\1 \2/p" "$W/$1"; }
# growth FILE WHAT: after minus before, KiB; nothing when not measured or zero before.
growth() { local b a; read -r b a <<<"$(mem "$1" "$2")"; if [ "${b:-0}" -gt 0 ] && [ -n "${a:-}" ]; then echo $((a - b)); fi; }
held="$(growth routes.out held)"; live="$(growth routes.out 'live allocations')"
check "$([ -n "$held" ] && [ "$held" -le "$CLOSE_SLACK_KIB" ] && echo true || echo false)" "the pill's process after the panel closed: ${held:-?} KiB more held than before (at most $CLOSE_SLACK_KIB)"
check "$([ -n "$live" ] && [ "$live" -le "$CLOSE_LIVE_KIB" ] && echo true || echo false)" "the pill's process after the panel closed: ${live:-?} KiB more of live allocations than before (at most $CLOSE_LIVE_KIB)"
echo "  INFO  its footprint, before and after: $(mem routes.out footprint) KiB; reusable $(mem routes.out reusable), compressed $(mem routes.out compressed) (it moves with the system's page scan: the header)"
# The control: the same probe with a leak planted while the panel is open must fail both.
setup "$W/planted"
envs "$W/planted"; env "${ENVS[@]}" "$BIN" --probe-pill-click-routes --plant-leak "$PLANT_KIB" > "$W/planted.out" 2> "$W/planted.err" || true
pheld="$(growth planted.out held)"; plive="$(growth planted.out 'live allocations')"
check "$([ -n "$pheld" ] && [ -n "$plive" ] && [ "$pheld" -gt "$CLOSE_SLACK_KIB" ] && [ "$plive" -gt "$CLOSE_LIVE_KIB" ] && echo true || echo false)" "a planted leak of $PLANT_KIB KiB is caught by both: held +${pheld:-?}, live +${plive:-?} KiB"

echo "== 2. the panel"
setup "$W/b"
# Commands with a pause after each (the commit thread pushes in the background); the peak is read from outside.
script() {
  echo '{"x": 24, "bottom": 430, "w": 420}'
  sleep 1
  for c in "$@"; do printf '%s\n' "$c"; sleep 0.6; done
  echo close
}
# NAME.peak: "PEAK_KIB ANSWERS", the helper's lifetime peak and how many commands it had answered when it was read.
run_panel() { # name commands...
  local name="$1"; shift
  envs "$W/b"
  # Made here, not only by the panel's own redirection: that runs in the background, and on a busy Mac the loop below
  # read the file before it was there, which ended the suite (2026-12-30).
  : > "$W/$name.jsonl"
  script "$@" | env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 "$BIN" --keyterms-panel > "$W/$name.jsonl" 2> "$W/$name.err" &
  local pid=$!
  # $pid is the helper itself (env and the binary's own re-execution keep it), never a match by name. Bounded by the
  # helper's own life: the script closes it.
  local kib n
  while kill -0 "$pid" 2>/dev/null; do
    n="$(wc -l < "$W/$name.jsonl")"
    kib="$("$BIN" --probe-footprint "$pid" 2>/dev/null | sed -nE 's/.*, peak ([1-9][0-9]*) KiB$/\1/p')" || kib=""
    if [ -n "$kib" ]; then echo "$kib $((n))" > "$W/$name.peak"; fi
    sleep 0.2
  done
  wait "$pid" || true
}
# j NAME EXPR: EXPR over the panel's JSON lines L (a bool prints true or false).
j() { python3 -I -c "import json,sys; L=[json.loads(l) for l in open(sys.argv[1])]
try: v = eval(sys.argv[2])
except Exception as e: v = f'error: {e!r}'
print(str(v).lower() if isinstance(v, bool) else v)" "$W/$1.jsonl" "$2"; }
run_panel edits 'sort term asc' $'add Brotli' $'change Tailscale\tTailnet' $'kind Tailnet\tname' 'remove ClickHouse' 'remove Odalys Fairweather' 'add inkwire' 'sort uses desc' 'sort source asc'
check "$(j edits "[r[0] for r in L[0]['rows']] == ['ClickHouse','Inkwire','Odalys Fairweather','o.fairweather@example.com','Tailscale']")" "every list's terms, sorted by term (letters folded)" "$(j edits "L[0]['rows']")"
check "$(j edits "[r[2] for r in L[0]['rows']] == ['common','common','contacts','contacts','mine']")" "each with its list"
check "$(j edits "L[0]['header'] == '4 of ' + L[0]['header'].split(' of ')[1].split(' ')[0] + ' names and terms · 1 email address'")" "the count against the cap" "$(j edits "L[0]['header']")"
check "$(j edits "L[1]['status'].startswith('Saved: add Brotli') and 'Brotli' in [r[0] for r in L[1]['rows']]")" "add saves at once" "$(j edits "L[1]['status']")"
check "$(j edits "'Tailnet' in [r[0] for r in L[2]['rows']] and 'Tailscale' not in [r[0] for r in L[2]['rows']]")" "a term changed in place"
check "$(j edits "[r[1] for r in L[3]['rows'] if r[0]=='Tailnet'] == ['name']")" "a kind changed in place"
check "$(j edits "'ClickHouse' not in [r[0] for r in L[4]['rows']]")" "remove (from the common list)"
check "$(j edits "'contacts' in L[5]['status'] and L[5]['error'] and 'Odalys Fairweather' in [r[0] for r in L[5]['rows']]")" "a contact is read-only" "$(j edits "L[5]['status']")"
check "$(j edits "'listed already' in L[6]['status'] and L[6]['error']")" "a duplicate is refused" "$(j edits "L[6]['status']")"
check "$(j edits "L[7]['sort'] == ['uses','desc'] and L[8]['sort'] == ['source','asc'] and L[8]['rows'][0][2] == 'common'")" "sorting by uses and by list"
check "$(j edits "all(x['table_rows'] == len(x['rows']) for x in L)")" "the table shows every row"
own="$(cat "$W/b/cfg/keyterms.toml")"
check "$([[ $own == '# mine, synthetic'* && $own == *'term = "Tailnet"'*'kind = "name"'* && $own == *'"Brotli"'* ]] && echo true || echo false)" "keyterms.toml written, its header kept"
check "$([[ $(cat "$W/b/cfg/keyterms-common.toml") == *ClickHouse* ]] && echo false || echo true)" "keyterms-common.toml written"
subjects="$(G -C "$W/b/cfg" log -4 --format='%s|%(trailers:key=Edited-By,valueonly,separator=)' main)"
check "$( [ "$(printf '%s\n' "$subjects" | grep -c '|keyterm-panel$')" = 4 ] && echo true || echo false)" "four commits, each with Edited-By: keyterm-panel" "$subjects"
check "$([[ $'\n'$subjects == *$'\n'"chore(keyterms): remove ClickHouse|"* ]] && echo true || echo false)" "the commit subjects name the change"
check "$([ "$(G -C "$W/b/cfg" rev-parse main)" = "$(G --git-dir "$W/b/upstream.git" rev-parse main)" ] && echo true || echo false)" "pushed to the upstream"
check "$([ -z "$(G -C "$W/b/cfg" status --porcelain)" ] && echo true || echo false)" "nothing left uncommitted"
read -r peak answered < <(cat "$W/edits.peak" 2>/dev/null || echo "0 0") || true
check "$([ "$answered" = 9 ] && [ "$answered" = "$(j edits 'len(L)')" ] && [ "$peak" -gt 0 ] && [ "$peak" -le "$OPEN_MAX_KIB" ] && echo true || echo false)" "the open panel's peak footprint, after $answered of 9 commands: $peak KiB (at most $OPEN_MAX_KIB)"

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
check "$(j full "L[2]['pending'] is None and 'Zstd' not in [r[0] for r in L[2]['rows']] and L[2]['button'] == 'Remove'")" "Cancel leaves the lists as they were"
check "$(j full "'Zstd' in [r[0] for r in L[4]['rows']] and 'Filler007' not in [r[0] for r in L[4]['rows']] and L[4]['header'].startswith('$cap of $cap')")" "Drop and add replaces in one save" "$(j full "L[4]['status']")"
last="$(G -C "$W/b/cfg" log -1 --format=%s)"
check "$([ "$last" = 'chore(keyterms): add Zstd; remove Filler007' ] && echo true || echo false)" "one commit for the replace" "$last"
check "$(j full "len(L) == 5")" "Esc (cancel) with nothing pending closes the panel"

echo "== 4. live search and paste (item 644)"
setup "$W/c"
printf 'schema = 1\n[[keyterm]]\nterm = "Siobhan Nguyen"\nkind = "name"\n[[keyterm]]\nterm = "深圳市"\nkind = "term"\n' >> "$W/c/cfg/keyterms.toml"
G -C "$W/c/cfg" commit -qam "search fixture"
clip_section
clip_before="$(pbpaste | shasum)"
run_search() { envs "$W/c"; script "$@" | env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 "$BIN" --keyterms-panel > "$W/search.jsonl" 2> "$W/search.err" || true; }
run_search 'sort term asc' 'type c' 'type CLICKH' 'type click house' 'type 圳' 'type Siobhan Nguen' 'type ' 'paste Tailsc' 'paste Siobhan Wynne'
clip_after="$(pbpaste | shasum)"
clip_unlock
check "$(j search "[r[0] for r in L[1]['rows']] == ['ClickHouse','o.fairweather@example.com','Tailscale'] and L[1]['matches'] == ['Starts','Contains','Contains']")" "one letter: the terms it starts or is inside" "$(j search "[[r[0] for r in L[1]['rows']], L[1]['matches']]")"
check "$(j search "[r[0] for r in L[2]['rows']] == ['ClickHouse'] and L[2]['status'].startswith('1 listed term matches')")" "any case, narrowed on each keystroke" "$(j search "L[2]['status']")"
check "$(j search "L[3]['matches'] == ['Same'] and L[3]['status'].startswith('Already listed') and L[3]['error']")" "a duplicate is named before it is added" "$(j search "L[3]['status']")"
check "$(j search "[r[0] for r in L[4]['rows']] == ['深圳市']")" "Chinese, in the middle of a term" "$(j search "L[4]['rows']")"
check "$(j search "[r[0] for r in L[5]['rows']] == ['Siobhan Nguyen'] and L[5]['matches'] == ['SoundsLike'] and 'sounds like' in L[5]['status']")" "a sound-alike twin is named before it is added" "$(j search "L[5]['status']")"
check "$(j search "len(L[6]['rows']) == len(L[0]['rows']) and L[6]['status'] == ''")" "an empty field shows the whole list"
check "$(j search "L[7]['paste_taken'] and L[7]['field'] == 'Tailsc' and [r[0] for r in L[7]['rows']] == ['Tailscale']")" "⌘V pastes into the add field, and the paste searches" "$(j search "[L[7]['field'], L[7]['paste_taken']]")"
check "$(j search "L[8]['field'] == 'Siobhan Wynne' and 'Siobhan Nguyen' in [r[0] for r in L[8]['rows']]")" "a pasted name shows its sound-alike" "$(j search "[L[8]['field'], L[8]['rows'], L[8]['status']]")"
check "$([ "$clip_after" = "$clip_before" ] && echo true || echo false)" "the clipboard is put back after the paste test"

echo "== 5. read from outside, as validate-live's panel runs read the person's panel (item 644)"
# validate-live's helper (read only here: every click it is asked for is refused by its guard, pid 1 is never in front)
# on a probe panel: its rows, its field after a keystroke, the narrowed rows, Remove disabled then enabled, a row by term.
. "$ROOT/tool/lib/live-keys-gate.sh"
if ! lkg_helper_resolve "$ROOT" >/dev/null 2>&1; then echo "  SKIP  the helper (tool/validate-live/helper.swift) did not build"
elif [ "$("$HELPER" preflight | jq -r .ax_trusted)" != true ]; then echo "  SKIP  this process may not read windows (Accessibility), which is how validate-live reads the panel"
else
  setup "$W/d"; envs "$W/d"; mkfifo "$W/d/in"
  env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 "$BIN" --keyterms-panel < "$W/d/in" > "$W/d/out.jsonl" 2> "$W/d/err" &
  KPID=$!
  trap '' PIPE   # a panel that died fails the checks below instead of killing this script on a write to its input
  exec 7> "$W/d/in"
  echo '{"x": 24, "bottom": 430, "w": 420}' >&7
  "$HELPER" panel-wait --panel "$KPID" --timeout 5 >/dev/null || true; sleep 0.5
  r0="$("$HELPER" panel-read --panel "$KPID" --out "$W/d/r0.json" || echo '{}')"
  all='["ClickHouse","Inkwire","Odalys Fairweather","Tailscale","o.fairweather@example.com"]'
  check "$([ "$(jq -c '.rows | sort' "$W/d/r0.json" 2>/dev/null)" = "$all" ] && ! grep -qE 'Click|Inkwire|Tail|Odalys' <<< "$r0" && echo true || echo false)" "panel-read: every row through Accessibility, into its 0600 file, counts only on stdout" "$r0 $(jq -c .rows "$W/d/r0.json" 2>/dev/null) $(head -c 200 "$W/d/err")"
  check "$(jq -r '.key_focus_in_field == false' <<< "$r0" 2>/dev/null || echo false)" "a panel that is not key is never read as having the keyboard (validate-live's key guard would refuse)" "$r0"
  printf 'type cl\n' >&7; sleep 0.8
  # Until the read shows the typed text (up to 5 s: the probe's command and the table's reload under a loaded gate).
  for _ in $(seq 1 10); do "$HELPER" panel-read --panel "$KPID" --out "$W/d/r1.json" >/dev/null || true; [ "$(jq -r .field "$W/d/r1.json" 2>/dev/null)" = cl ] && break; sleep 0.5; done
  check "$([ "$(jq -r .field "$W/d/r1.json" 2>/dev/null)" = cl ] && [ "$(jq -c '.rows | sort' "$W/d/r1.json" 2>/dev/null)" = '["ClickHouse"]' ] && echo true || echo false)" "after 'cl' the field and the narrowed rows read from outside" "$(jq -c '{field, rows}' "$W/d/r1.json" 2>/dev/null)"
  printf '{"prefix":"cl","middle":"ai","expect_prefix":["ClickHouse"],"expect_middle":["Tailscale"]}' > "$W/d/plan.json"
  check "$("$HELPER" search-check --plan "$W/d/plan.json" --rows "$W/d/r1.json" --which prefix | jq -r '.match and .field_is_fragment')" "search-check on the panel's own narrowed rows"
  rc=0; out="$("$HELPER" panel-click --panel "$KPID" --pid 1 --title nothing --button Remove)" || rc=$?
  check "$([ "$rc" = 4 ] && [[ "$(jq -r .refused <<< "$out")" == *disabled* ]] && echo true || echo false)" "panel-click finds Remove, disabled with nothing selected (nothing clicked)" "rc $rc $out"
  printf 'type \n' >&7; printf 'add Brotli\n' >&7; sleep 1.2
  printf 'Brotli\n' > "$W/d/term.txt"
  rc=0; out="$("$HELPER" panel-click --panel "$KPID" --pid 1 --title nothing --row-file "$W/d/term.txt")" || rc=$?
  check "$([ "$rc" = 3 ] && [ "$(jq -r .target <<< "$out")" = row ] && echo true || echo false)" "panel-click finds the added term's row by its text, then its guard refuses (nothing clicked)" "rc $rc $out"
  rc=0; out="$("$HELPER" panel-click --panel "$KPID" --pid 1 --title nothing --button Remove)" || rc=$?
  check "$([ "$rc" = 3 ] && [ "$(jq -r .target <<< "$out")" = Remove ] && echo true || echo false)" "with the added term selected, Remove is enabled: found, then refused by the guard" "rc $rc $out"
  echo close >&7; exec 7>&-
  wait "$KPID" 2>/dev/null || true
  trap - PIPE
fi
echo "== 6. the kind menu filters the list"
setup "$W/k" # a fixture of its own: the search fixture's second schema line makes keyterms.toml refuse a save
printf '[[keyterm]]\nterm = "Siobhan Nguyen"\nkind = "name"\n' >> "$W/k/cfg/keyterms.toml"
G -C "$W/k/cfg" commit -qam "kind fixture"
run_kinds() { envs "$W/k"; script "$@" | env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 "$BIN" --keyterms-panel > "$W/kinds.jsonl" 2> "$W/kinds.err" || true; }
run_kinds 'sort term asc' 'pick Name' 'pick Email' 'pick Term' 'type c' 'pick Auto' 'type ' 'pick Name' $'add Quinn Abara\tName'
# kinds(i): the kinds of line i's rows; all(k): the terms of that kind in the whole list (line 0).
K="kinds=lambda i: {r[1] for r in L[i]['rows']}; every=lambda k: [r[0] for r in L[0]['rows'] if r[1]==k]"
check "$(j kinds "exec(\"$K\") or (kinds(1) == {'name'} and [r[0] for r in L[1]['rows']] == every('name') and L[1]['status'] == f\"{len(every('name'))} of {len(L[0]['rows'])} shown: names\" and L[1]['add_kind'] == 'Name' and L[1]['header'] == L[0]['header'])")" "Name shows only the names; the header keeps the totals, the status says how many" "$(j kinds "[L[1]['rows'], L[1]['status'], L[1]['header']]")"
check "$(j kinds "exec(\"$K\") or (kinds(2) == {'email'} and len(L[2]['rows']) == len(every('email')) and L[2]['status'].endswith('shown: email addresses'))")" "Email shows only the addresses" "$(j kinds "[L[2]['rows'], L[2]['status']]")"
check "$(j kinds "exec(\"$K\") or (kinds(3) == {'term'} and len(L[3]['rows']) == len(every('term')))")" "Term shows only the terms" "$(j kinds "L[3]['rows']")"
check "$(j kinds "[r[0] for r in L[4]['rows']] == ['ClickHouse','Tailscale'] and L[4]['status'] == f\"2 of {len(L[0]['rows'])} shown: terms matching “c”\"")" "the kind and the typed text both apply" "$(j kinds "[L[4]['rows'], L[4]['status']]")"
check "$(j kinds "[r[0] for r in L[5]['rows']] == [r[0] for r in L[0]['rows'] if 'c' in r[0].lower()] and len({r[1] for r in L[5]['rows']}) > 1 and L[5]['add_kind'] == 'Auto'")" "Auto shows every kind again, the search still on" "$(j kinds "L[5]['rows']")"
check "$(j kinds "len(L[6]['rows']) == len(L[0]['rows']) and L[6]['status'] == ''")" "Auto and an empty field: the whole list"
check "$(j kinds "['Quinn Abara','name'] in [r[:2] for r in L[8]['rows']] and {r[1] for r in L[8]['rows']} == {'name'} and L[8]['add_kind'] == 'Name'")" "a term added with Name chosen is a name, shown under the filter that stays on" "$(j kinds "[L[8]['rows'], L[8]['status']]")"

echo "== 7. typing at once: nothing typed right after the open is lost (item 644)"
# The live text input came up late on a macOS 26 Mac: a key reaching the field 0.6 s after the open was dropped. The seam drops
# every key reaching the field within 0.8 s; `keys` sends key events to the panel's window at once, as typing arrives.
setup "$W/t"
printf '[[keyterm]]\nterm = "Brotli"\nkind = "term"\n' >> "$W/t/cfg/keyterms.toml"
G -C "$W/t/cfg" commit -qam "typing fixture"
run_keys() { # name extra-env...
  local name="$1"; shift
  envs "$W/t"
  { echo '{"x": 24, "bottom": 430, "w": 420}'; echo 'keys Brot'; sleep 0.3; echo 'keys li'; sleep 1.6; echo 'sort term asc'; sleep 0.3; echo close; } |
    env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 "$@" "${KP_BIN:-$BIN}" --keyterms-panel > "$W/$name.jsonl" 2> "$W/$name.err" || true
}
run_keys at-once
check "$(j at-once "L[-1]['field'] == 'Brotli' and [r[0] for r in L[-1]['rows']] == ['Brotli']")" "typed at once: every key in the field, in order, and the search narrowed" "$(j at-once "[x['field'] for x in L]")"
run_keys dropped DICTATION_KEYTERM_PANEL_TEST_DROP_S=0.8
check "$(j dropped "L[0]['field'] == '' and L[-1]['field'] == 'Brotli' and [r[0] for r in L[-1]['rows']] == ['Brotli']")" "keys the field drops in its first 0.8 s are held and replayed in order once it takes them" "$(j dropped "[x['field'] for x in L]")"
run_keys control DICTATION_KEYTERM_PANEL_TEST_DROP_S=0.8 DICTATION_KEYTERM_PANEL_NO_GATE=1
check "$(j control "L[-1]['field'] == ''")" "the control (no gate): those keys are lost, so the drop above is real" "$(j control "[x['field'] for x in L]")"

echo "== 7b. a paste pressed at once: never lost (item 668)"
# One live panel-paste run of four on 6.20.2 left the field empty after a ⌘V pressed as the panel opened: the panel ran
# a first-key ⌘V at once instead of holding it like a typed key. `cmdv` sends a ⌘V key-down to the window as the window
# server's arrives (its key-equivalent pass first), the field untouched; the seam drops every key and editing command
# reaching the field within 0.8 s. The clipboard is the person's: kept by the first `cmdv`, put back by `clip-restore`.
run_paste() { # name delay first second extra-env...: `first` then `second` sent at once, `delay` s after the open
  local name="$1" d="$2" a="$3" b="$4"; shift 4
  envs "$W/t"
  clip_section
  { echo '{"x": 24, "bottom": 430, "w": 420}'; sleep "$d"; echo "$a"; echo "$b"; sleep 1.6; echo 'sort term asc'; echo clip-restore; sleep 0.2; echo close; } |
    env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 "$@" "${KP_BIN:-$BIN}" --keyterms-panel > "$W/$name.jsonl" 2> "$W/$name.err" || true
  clip_unlock
}
clip_section
clip_before="$(pbpaste | shasum)"
clip_unlock
run_paste paste-at-once 0 'cmdv Brot' 'keys li'
check "$(j paste-at-once "L[-1]['field'] == 'Brotli' and [r[0] for r in L[-1]['rows']] == ['Brotli']")" "⌘V pressed at once, keys typed right after it: the paste then the keys, in order, and the search narrowed" "$(j paste-at-once "[x['field'] for x in L]")"
for d in 0 0.1 0.3 0.6; do
  run_paste "paste-dropped-$d" "$d" 'cmdv Brot' 'keys li' DICTATION_KEYTERM_PANEL_TEST_DROP_S=0.8
  check "$(j "paste-dropped-$d" "L[0]['field'] == '' and L[-1]['field'] == 'Brotli'")" "⌘V $d s after the open, while the field drops what it gets: held, sent again until it lands, the keys behind it" "$(j "paste-dropped-$d" "[x['field'] for x in L]")"
done
run_paste typed-then-paste 0 'keys Br' 'cmdv otli' DICTATION_KEYTERM_PANEL_TEST_DROP_S=0.8
check "$(j typed-then-paste "L[-1]['field'] == 'Brotli'")" "keys then ⌘V at once, while the field drops what it gets: the paste waits its turn behind the keys" "$(j typed-then-paste "[x['field'] for x in L]")"
run_paste paste-control 0 'cmdv Brot' 'keys li' DICTATION_KEYTERM_PANEL_TEST_DROP_S=0.8 DICTATION_KEYTERM_PANEL_NO_GATE=1
check "$(j paste-control "L[-1]['field'] == ''")" "the control (no gate): the early ⌘V is lost, so the drop above is real" "$(j paste-control "[x['field'] for x in L]")"
clip_section
clip_after="$(pbpaste | shasum)"
clip_unlock
check "$([ "$clip_after" = "$clip_before" ] && echo true || echo false)" "the clipboard is put back after the at-once pastes"

echo "== 8. the bundled layout: the panel's helper run from the app bundle as the cask installs it (item 644)"
# validate-live's --panel-app runs the live panel from such a bundle (tool/validate-live/scratch-app.sh); here, ad hoc
# signed, the same checks as 7 and the Accessibility read of 5 against the bundle's executable.
APPOUT="$W/app"
if KP_BIN="$(bash "$ROOT/tool/validate-live/scratch-app.sh" --binary "$BIN" --out "$APPOUT" --sign - 2>"$W/app.err")"; then
  APP="${KP_BIN%/Contents/MacOS/*}"
  check "$( [ "$(/usr/libexec/PlistBuddy -c 'Print :LSUIElement' "$APP/Contents/Info.plist")" = true ] && [[ "$(codesign -dv "$APP" 2>&1)" == *flags=*runtime* ]] && echo true || echo false)" "the scratch bundle: LSUIElement and the hardened runtime, as the release ships it"
  export KP_BIN
  run_keys app-dropped DICTATION_KEYTERM_PANEL_TEST_DROP_S=0.8
  check "$(j app-dropped "L[-1]['field'] == 'Brotli'")" "from the bundle: keys typed at once, held while dropped, all in the field in order" "$(j app-dropped "[x['field'] for x in L]")"
  run_paste app-paste 0 'cmdv Brot' 'keys li' DICTATION_KEYTERM_PANEL_TEST_DROP_S=0.8
  check "$(j app-paste "L[0]['field'] == '' and L[-1]['field'] == 'Brotli'")" "from the bundle: ⌘V pressed at once, held while dropped, then the keys typed after it" "$(j app-paste "[x['field'] for x in L]")"
  if [ -n "${HELPER:-}" ] && [ "$("$HELPER" preflight | jq -r .ax_trusted)" = true ]; then
    envs "$W/t"; mkfifo "$W/t/in"
    env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 "$KP_BIN" --keyterms-panel < "$W/t/in" > /dev/null 2> "$W/t/app-ax.err" &
    APID=$!
    exec 8> "$W/t/in"; echo '{"x": 24, "bottom": 430, "w": 420}' >&8
    "$HELPER" panel-wait --panel "$APID" --timeout 5 >/dev/null || true; sleep 0.5
    ra="$("$HELPER" panel-read --panel "$APID" --out "$W/t/ra.json" || echo '{}')"
    check "$(jq -r '.found == true and .rows > 0 and .key_focus_in_field == false' <<< "$ra" 2>/dev/null || echo false)" "from the bundle: the panel read through Accessibility, a panel that is not key never read as having the keyboard" "$ra"
    echo close >&8; exec 8>&-; wait "$APID" 2>/dev/null || true
  else
    echo "  SKIP  the bundle's Accessibility read (no helper, or no Accessibility)"
  fi
  unset KP_BIN
else
  fail "scratch-app.sh built no bundle ($(head -c 300 "$W/app.err"))"
fi

echo "== 9. no window before AppKit has finished launching the helper (item 673)"
# AppKit's launch asks for the app's activation when a window is already open as it finishes restoring windows; on the
# installed app that request made the helper the front process in 3 of 10 live opens. The panel is shown only after
# the launch: no window on screen at either moment, never active. The control (TEST_SHOW_EARLY) shows it at once, as
# before the fix, and must see the window there, so the reading is real. From the binary and, when § 8 built one, the
# bundle (the layout that went wrong live).
launch_of() { # name exe [env...]: the probe's `launch` state 1 s after the open
  local name="$1" exe="$2"; shift 2
  envs "$W/l"
  { echo '{"x": 24, "bottom": 430, "w": 420}'; sleep 1; echo dump; sleep 0.3; echo close; } \
    | env "${ENVS[@]}" DICTATION_KEYTERM_PANEL_PROBE=1 "$@" "$exe" --keyterms-panel 2> "$W/$name.err" | jq -c '.launch' > "$W/$name.launch" 2>/dev/null || true
  cat "$W/$name.launch"
}
setup "$W/l"
LAUNCH_EXES=("binary:$BIN")
[ -n "${APP:-}" ] && [ -x "$APP/Contents/MacOS/dictation" ] && LAUNCH_EXES+=("bundle:$APP/Contents/MacOS/dictation")
for le in "${LAUNCH_EXES[@]}"; do
  where="${le%%:*}" exe="${le#*:}"
  l="$(launch_of "launch-$where" "$exe")"
  check "$(jq -r '.finished == true and .windows_at_restore == 0 and .windows_at_finish == 0 and .shown_after_launch == true and .active == false' <<< "$l" 2>/dev/null || echo false)" "from the $where: the panel shown only after the launch finished (no window as AppKit restored windows or finished launching), never active" "$l"
  c="$(launch_of "launch-$where-control" "$exe" DICTATION_KEYTERM_PANEL_TEST_SHOW_EARLY=1)"
  check "$(jq -r '.windows_at_restore == 1 and .shown_after_launch == false' <<< "$c" 2>/dev/null || echo false)" "from the $where, the control (shown at once, as before the fix): the window is there as AppKit restores windows, so the check above can fail" "$c"
done

echo
echo "test-keyterm-panel: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

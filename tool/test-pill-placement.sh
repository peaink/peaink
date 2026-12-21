#!/usr/bin/env bash
# test-pill-placement.sh -- `[pill] placement` on the Mac (item 184): the real pill under each placement, its window
# state read from outside the app through CGWindowList, plus a screenshot of each.
#
# The shipped binary's `--probe-gpt-pill-placement` writes config.toml's `[pill] placement` into a scratch settings
# folder, rests the idle pill as the bridge does between dictations, puts a throwaway window of its own at the normal
# level over the pill (larger on every side) and holds. Meanwhile this script asks the window server
# (CGWindowListCopyWindowInfo, on-screen windows front to back, through JXA) for the probe's two windows:
#   front   the pill's layer is kCGStatusWindowLevel (25) and it is listed before the throwaway (in front of it)
#   behind  the pill's layer is below 0 (one above the desktop icons) and it is listed after the throwaway (under it)
#   tray    the probe has a menu-bar item (Accessibility: an item of its process's menu bar 1), no pill on screen at idle,
#           the small pill on screen while a (fake) recording runs, none again after it; the item says Ready or
#           Recording (its status and tooltip, as the bridge keeps them); a click on it (the button's own action,
#           no event posted) opens the pill's menu in the menu helper, a child process, never in the bridge
# and takes a screenshot of the pill's rectangle (`screencapture -R`): the pill in front, the throwaway's colour
# behind. Shots go to DICTATION_TEST_SHOTS when set (kept), else the run's scratch folder.
#
# Hermetic: yes (scratch folders; the pill, the throwaway and the menu-bar item show on screen for about 20 s; no key or
# click posted). The tray checks read Accessibility through System Events, which needs the terminal's Automation grant.
# shellcheck disable=SC2016  # check() evaluates its condition later: the single quotes are on purpose.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
. "$ROOT/tool/lib/live-keys-gate.sh" # lkg_screen_locked only: nothing here posts a key
inkwire_bin_resolve "$ROOT" || exit 1
W="$(mktemp -d)"; PP=""; WATCH=""
trap '[ -n "$PP" ] && kill "$PP" 2>/dev/null; [ -n "$WATCH" ] && kill "$WATCH" 2>/dev/null; rm -rf "$W"' EXIT
SHOTS="${DICTATION_TEST_SHOTS:-$W/shots}"; mkdir -p "$SHOTS" "$W/cfg"
PASS=0; FAIL=0
check() {  # condition description
  if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi
}
# The probe's two windows as the window server lists them: "<pill layer> <cover layer> <pill index> <cover index>"
# (index in the on-screen list, front to back; -1 when not listed).
stack() {  # pill cover
  /usr/bin/osascript -l JavaScript - "$1" "$2" <<'JXA'
ObjC.import("CoreGraphics");
function run(argv) {
  const want = [parseInt(argv[0]), parseInt(argv[1])];
  const a = ObjC.castRefToObject($.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, 0));
  const out = ["none", "none", -1, -1];
  for (let i = 0; i < a.count; i++) {
    const d = a.objectAtIndex(i);
    const n = ObjC.unwrap(d.objectForKey("kCGWindowNumber"));
    const k = want.indexOf(n);
    if (k >= 0) { out[k] = ObjC.unwrap(d.objectForKey("kCGWindowLayer")); out[k + 2] = i; }
  }
  return out.join(" ");
}
JXA
}

# The process's menu-bar items as Accessibility sees them (System Events: a status item is an item of the process's
# menu bar 1): "<count>|<x,y,w,h of the first>|<its description>" (CGWindowList does not list status items on macOS 26).
# The pid is written into the one statement: a process reference held in a variable is turned into one by name, and the
# installed bridge has the same process name.
menubar() {  # pid
  local pid="$1" of n pos size desc
  [[ "$pid" =~ ^[0-9]+$ ]] || { echo "0||"; return; }
  of="menu bar 1 of (first process whose unix id is $pid)"
  se() { /usr/bin/osascript -e "tell application \"System Events\" to get $1" 2>>"$W/ax-errors"; }
  n=$(se "count of menu bar items of $of") || n=0
  [ "${n:-0}" -ge 1 ] 2>/dev/null || { echo "0||"; return; }
  pos=$(se "position of menu bar item 1 of $of"); size=$(se "size of menu bar item 1 of $of")
  desc=$(se "description of menu bar item 1 of $of")
  echo "$n|$(tr -d ' ' <<<"$pos,$size")|$desc"
}
# The item as Accessibility reads it once the menu bar has caught up with the bridge: read until the answer is whole
# (an item, its x,y,w,h, its description) and says WANT, for up to AX_SETTLE_S (3) s. The item belongs to this process,
# but the menu bar lays it out in its own process after the status changes, so a read right after a change can find
# the item missing or its position empty (item 593: "0||" at rested, "1|,34,24" while recording, each with every other
# check of the run passing). Prints the last read; AX_SETTLED_MS says when it settled (-1: never).
menubar_settled() {  # pid want
  local t0 a end
  t0=$(perl -MTime::HiRes=time -e 'printf "%d", time*1000'); end=$((SECONDS + ${AX_SETTLE_S:-3}))
  while :; do
    a=$(menubar "$1")
    if [[ "${a%%|*}" -ge 1 && "$a" =~ ^[0-9]+\|-?[0-9]+,-?[0-9]+,[0-9]+,[0-9]+\| && "$a" == *": $2" ]]; then
      AX_SETTLED_MS=$(( $(perl -MTime::HiRes=time -e 'printf "%d", time*1000') - t0 )); echo "$a"; return 0
    fi
    [ "$SECONDS" -lt "$end" ] || { AX_SETTLED_MS=-1; echo "$a"; return 1; }
    sleep 0.1
  done
}

# A process's on-screen windows, as "x,y,w,h" each (the menu helper's menu).
menu_windows() {  # pid
  /usr/bin/osascript -l JavaScript - "$1" <<'JXA' 2>/dev/null || true
ObjC.import("CoreGraphics");
function run(argv) {
  const a = ObjC.castRefToObject($.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, 0));
  const out = [];
  for (let i = 0; i < a.count; i++) {
    const d = a.objectAtIndex(i);
    if (ObjC.unwrap(d.objectForKey("kCGWindowOwnerPID")) !== parseInt(argv[0])) continue;
    const b = ObjC.deepUnwrap(d.objectForKey("kCGWindowBounds"));
    out.push([b.X, b.Y, b.Width, b.Height].map(Math.round).join(","));
  }
  return out.join(" ");
}
JXA
}

now_ms() { perl -MTime::HiRes=time -e 'printf "%d", time*1000'; }
secs() { awk -v m="$1" 'BEGIN { if (m < 0) print "never"; else printf "+%.1f s", m / 1000 }'; }

# What happens in the probe, watched by a process of its own from the probe's start to its end (item 596), so nothing
# depends on how far the checks below have got: each stdout line with when it was printed ($W/out.t: "<ms> <line>",
# ms from the probe's start), and, once the tray has rested, the menu helper (a child of the probe) and its menu window,
# the first time each shows, and when the helper is gone ($W/menu: "<helper pid>|<its windows>|<ms>|<ms>|<ms>", written
# when the probe has exited).
# The checks used to look for the helper only from the probe's "tray menu" line on (1 s after the click), but a person's
# key or click anywhere ends a pop-up menu's tracking: on a Mac in use the menu closed 0.1 to 2.6 s after it showed
# (6 of 40 runs on 2026-12-13; in the 4 measured, the last key or click was under 0.4 s before), twice before that
# line, and the check found no helper ("helper pid none after -1 ms", item 596).
watch_probe() {
  local n=0 m t helper="" mw="" h=-1 w=-1 e=-1 rested=0 alive=1
  while [ "$alive" = 1 ]; do
    kill -0 "$PP" 2>/dev/null || alive=0  # one more pass after the exit: the last lines
    m=$(wc -l <"$W/out"); m=${m//[!0-9]/}
    if [ "${m:-0}" -gt "$n" ]; then
      t=$(( $(now_ms) - T0 ))
      sed -n "$((n + 1)),${m}p" "$W/out" | sed "s/^/$t /" >>"$W/out.t"; n=$m
      grep -q '^tray rested' "$W/out" && rested=1
    fi
    # and when the helper is gone (how long it showed the menu: --hold s, or less when it failed to)
    if [ -n "$helper" ] && [ "$e" = -1 ] && ! kill -0 "$helper" 2>/dev/null; then e=$(( $(now_ms) - T0 )); fi
    if [ "$rested" = 1 ] && [ -z "$mw" ] && [ "$alive" = 1 ]; then
      if [ -z "$helper" ]; then
        helper=$(pgrep -P "$PP" -f -- '--menu-helper' | head -1 || true)
        [ -n "$helper" ] && h=$(( $(now_ms) - T0 ))
      fi
      if [ -n "$helper" ]; then
        mw=$(menu_windows "$helper")
        # the screenshot while the menu is up (it may close before the checks get to its line)
        [ -n "$mw" ] && { w=$(( $(now_ms) - T0 )); /usr/sbin/screencapture -x -R "${mw%% *}" "$SHOTS/tray-menu.png" 2>/dev/null || true; }
      fi
    fi
    [ "$alive" = 1 ] && sleep 0.05
  done
  echo "$helper|$mw|$h|$w|$e" >"$W/menu"
}
# When a line was printed (as the watcher saw it) and now, both from the probe's start: "printed +X s, read +Y s".
when() {  # line
  local t
  t=$(awk -v l="$1" '{ t = $1; sub(/^[0-9]+ /, ""); if ($0 == l) { print t; exit } }' "$W/out.t" 2>/dev/null)
  echo "printed $(secs "${t:--1}"), read $(secs $(( $(now_ms) - T0 )))"
}

# Behind the lock screen screencapture captures nothing: the screenshots are skipped (said once), the window checks run.
LOCKED=0
lkg_screen_locked && { LOCKED=1; echo "  SKIP  the screenshots: the screen is locked"; }
shotcheck() {  # condition description: a check of a screenshot
  if [ "$LOCKED" = 0 ]; then check "$1" "$2"; fi
}

# System Events answers only with the terminal's Automation grant; without it the Accessibility reads are skipped (said
# once), and the tray is checked from the bridge's own record and the window server alone.
AX=1
/usr/bin/osascript -e 'tell application "System Events" to get name of first process' >/dev/null 2>&1 || {
  AX=0; echo "  SKIP  the menu-bar item through Accessibility: no Automation grant for System Events here"
}
axcheck() {  # condition description: a check that needs Accessibility
  if [ "$AX" = 1 ]; then check "$1" "$2"; fi
}

echo "=== [pill] placement: front and behind read from CGWindowList, the tray from Accessibility ==="
DICTATION_CONFIG_DIR="$W/cfg" DICTATION_GPT_PILL_STATE="$W/pill.json" DICTATION_POLISH_SELECTION="$W/sel.json" \
  "$BIN" --probe-gpt-pill-placement --hold 4 >"$W/out" 2>"$W/err" &
PP=$!; T0=$(now_ms)
watch_probe & WATCH=$!
seen=""
# Every line is read, until the probe has exited and its last lines are read (a pass after its exit), however long the
# checks of a step take.
while :; do
  alive=1; kill -0 "$PP" 2>/dev/null || alive=0
  while read -r line; do
    case "$line" in
      state\ *)
        want=$(awk '{print $2}' <<<"$line")
        case " $seen " in *" $want "*) continue ;; esac
        seen="$seen $want"
        eff=$(sed -n 's/.* effective=\([a-z]*\).*/\1/p' <<<"$line")
        pill=$(sed -n 's/.* pill=\([0-9]*\).*/\1/p' <<<"$line"); cover=$(sed -n 's/.* cover=\([0-9]*\).*/\1/p' <<<"$line")
        rect=$(sed -n 's/.* rect=\([-0-9,]*\).*/\1/p' <<<"$line")
        read -r pl cl pi ci <<<"$(stack "$pill" "$cover")"
        echo "  $want: effective $eff, pill layer $pl at $pi, throwaway layer $cl at $ci, rect $rect ($(when "$line"))"
        check '[ "$eff" = "$want" ]' "$want: the placement in effect is the one asked for"
        if [ "$want" = front ]; then
          check '[ "$pl" = 25 ] && [ "$pi" -ge 0 ] && [ "$ci" -ge 0 ] && [ "$pi" -lt "$ci" ]' "front: the pill is at the status level (25), in front of a normal window over it"
        else
          check '[ "$pl" -lt 0 ] && [ "$pi" -ge 0 ] && [ "$ci" -ge 0 ] && [ "$pi" -gt "$ci" ]' "behind: the pill is below the normal level (above the desktop icons), under a normal window over it"
        fi
        /usr/sbin/screencapture -x -R "$rect" "$SHOTS/pill-$want.png" 2>/dev/null || true
        shotcheck '[ -s "$SHOTS/pill-$want.png" ]' "$want: a screenshot of the pill's rectangle ($SHOTS/pill-$want.png)"
        ;;
      tray\ menu\ *)
        case " $seen " in *" tray:menu "*) continue ;; esac
        seen="$seen tray:menu"
        pid=$(sed -n 's/.* pid=\([0-9]*\).*/\1/p' <<<"$line")
        # The helper and its window as the watcher saw them, whether the probe still runs or has finished: the
        # watcher ends with the probe (which holds the menu --hold s and exits --hold + 0.5 s after this line).
        at=$(when "$line"); wait "$WATCH" 2>/dev/null || true; WATCH=""
        check '[ "$pid" = "$PP" ]' "tray menu: the probe printing these lines ($pid) is the process the watcher watched ($PP)"
        IFS='|' read -r helper mw h_ms w_ms e_ms <"$W/menu" || true
        echo "  tray menu: $line ($at); probe pid $PP, helper pid ${helper:-none} at $(secs "${h_ms:--1}"), its windows: ${mw:-none} at $(secs "${w_ms:--1}"), helper gone at $(secs "${e_ms:--1}") (from the probe's start)"
        check '[[ "$line" == *clicked=true* ]]' "tray menu: the item's button was clicked"
        check '[ -n "$helper" ]' "tray menu: a click opens the menu in the menu helper, a process of its own (child $helper)"
        check '[ -n "$mw" ]' "tray menu: the helper shows a menu window ($mw)"
        check '[[ "$line" == *visible=false* ]]' "tray menu: no pill is shown for the menu"
        ;;
      tray\ *)
        step=$(awk '{print $2}' <<<"$line")
        case " $seen " in *" tray:$step "*) continue ;; esac
        seen="$seen tray:$step"
        eff=$(sed -n 's/.* effective=\([a-z]*\).*/\1/p' <<<"$line")
        pid=$(sed -n 's/.* pid=\([0-9]*\).*/\1/p' <<<"$line"); pill=$(sed -n 's/.* pill=\([0-9]*\).*/\1/p' <<<"$line")
        vis=$(sed -n 's/.* visible=\([a-z]*\).*/\1/p' <<<"$line"); item=$(sed -n 's/.* item=\(.*\)$/\1/p' <<<"$line")
        read -r pl _ pi _ <<<"$(stack "$pill" 0)"
        case "$step" in recording) say_now=Recording ;; *) say_now=Ready ;; esac
        ax="1||"; AX_SETTLED_MS=n/a; [ "$AX" = 1 ] && { menubar_settled "$pid" "$say_now" >"$W/ax" || true; ax=$(cat "$W/ax"); }
        axd=$(cut -d'|' -f3- <<<"$ax")
        echo "  tray $step: effective $eff, pill on screen: bridge $vis / window server index $pi, item $item, Accessibility: $ax (settled after $AX_SETTLED_MS ms; $(when "$line"))"
        check '[ "$eff" = tray ]' "tray $step: the placement in effect is the tray"
        axcheck '[ "${ax%%|*}" -ge 1 ]' "tray $step: the app has a menu-bar item (Accessibility: $ax)"
        case "$step" in
          idle | rested)
            check '[ "$vis" = false ] && [ "$pi" = -1 ]' "tray $step: no pill on screen (the menu-bar item is the app between dictations)"
            check '[[ "$item" == *": Ready|Ready" ]]' "tray $step: the item says Ready (the bridge: $item)"
            axcheck '[[ "$axd" == *": Ready" ]]' "tray $step: Accessibility reads Ready ($axd)" ;;
          recording)
            check '[ "$vis" = true ] && [ "$pi" -ge 0 ]' "tray recording: the small pill shows while recording"
            rect=$(sed -n 's/.* rect=\([-0-9,]*\).*/\1/p' <<<"$line")
            /usr/sbin/screencapture -x -R "$rect" "$SHOTS/tray-pill-recording.png" 2>/dev/null || true
            check '[[ "$item" == *": Recording|Recording" ]]' "tray recording: the item says Recording (the bridge: $item)"
            axcheck '[[ "$axd" == *": Recording" ]]' "tray recording: Accessibility reads Recording ($axd)"
            r=$(cut -d'|' -f2 <<<"$ax")
            if [ -n "$r" ]; then
              shot_err=$(/usr/sbin/screencapture -x -R "$r" "$SHOTS/tray-item-recording.png" 2>&1 >/dev/null || true)
              # A full menu bar (the notch, many items) puts the item outside every display, where screencapture refuses
              # the rectangle: the item is there (the Accessibility checks above read it), it cannot be photographed.
              if [[ "$shot_err" == *"does not intersect any displays"* ]]; then
                echo "  SKIP  tray: a screenshot of the menu-bar item: macOS placed it outside every display ($r; a full menu bar)"
              else
                shotcheck '[ -s "$SHOTS/tray-item-recording.png" ]' "tray: a screenshot of the menu-bar item ($SHOTS/tray-item-recording.png)"
              fi
            fi ;;
        esac
        if [ "$step" = idle ]; then
          r=$(cut -d'|' -f2 <<<"$ax")
          [ -n "$r" ] && /usr/sbin/screencapture -x -R "$r" "$SHOTS/tray-item-idle.png" 2>/dev/null || true
        fi
        ;;
    esac
  done <"$W/out"
  [ "$seen" = " front behind tray:idle tray:recording tray:rested tray:menu" ] && break
  [ "$alive" = 1 ] || break
  sleep 0.1
done
wait "$PP" 2>/dev/null && rc=0 || rc=$?
PP=""
check '[ "$rc" = 0 ]' "the probe exits 0 ($rc; $(tr '\n' ' ' <"$W/err" | cut -c1-200))"
check '[ "$seen" = " front behind tray:idle tray:recording tray:rested tray:menu" ]' "every placement and tray step was shown ($seen)"
[ "$FAIL" = 0 ] || [ ! -s "$W/ax-errors" ] || { echo "  System Events errors this run:"; sort "$W/ax-errors" | uniq -c | sed 's/^/    /'; }
echo "pill-placement: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

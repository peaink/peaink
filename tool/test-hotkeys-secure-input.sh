#!/usr/bin/env bash
# test-hotkeys-secure-input -- the bridge says when Secure Event Input silences a hotkey, and a hotkey still runs
# without its chord (item 173, 2026-12-03).
#
# WHY: on 2026-12-03 Google Chrome held Secure Event Input after a password fill; while it does, macOS types an
# Option-only chord's character instead of firing its registered hotkey, so Option+S typed "ß" and nothing reached
# the bridge, with nothing in any log. A synthetic press still fires the hotkey, which is why the 2026-11-12
# measurement (and test-hotkeys.sh's live part) could not see it. The bridge now (1) logs when Secure Input starts,
# who holds it and which registered chords it silences, and when it ends; (2) registers one Darwin notification per
# entry (com.vanjobber.dictation.hotkey.<id>), which a Karabiner-Elements rule (below Secure Input) posts for a
# chord macOS would drop.
#
# Item 175 (the same morning): every keyboard event tap is blind for the same hold, so no snippet expanded ($auq);
# nothing but the holder leaving its password field ends it, so a hold that lasts gets a banner naming the holder.
#
# WHAT IS UNDER TEST (the shipped binary as a scratch resident with no tap; scratch folders only; no key posted):
#   - at start, with Secure Input on (held by this run's helper, or by whoever already holds it), the log names the
#     holder's pid and lists the Option-only entry (opt+f19) and not the Hyper one
#   - with this run's helper the holder: its release is logged ("off again") at the next poll
#   - the start line says no snippet expands; after the banner wait (1 s here, 120 s live) one banner names the holder
#   - the trigger notification runs the Option-only entry's command in the resident (the daemon's path, not a probe)
# Run: bash tool/test-hotkeys-secure-input.sh
# shellcheck disable=SC2016  # check() evals each condition later (single-quoted on purpose)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
W="$(mktemp -d)"; DP=""; HP=""
trap '[ -n "$DP" ] && kill "$DP" 2>/dev/null; [ -n "$HP" ] && kill "$HP" 2>/dev/null; rm -rf "$W"' EXIT
PASS=0; FAIL=0; SKIP=0
check() {  # condition description
  if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi
}
# LC_ALL=C: the whole registry carries non-UTF-8 bytes (a device's property, seen 2026-12-05), and a UTF-8 awk
# stopped on them ("towc: multibyte conversion failure", exit 2) before it reached the PID.
holder() { /usr/sbin/ioreg -l -w 0 | LC_ALL=C awk 'match($0, /"kCGSSessionSecureInputPID"=[0-9]+/) && !n++ { s = substr($0, RSTART, RLENGTH); sub(/.*=/, "", s); print s }'; }

swiftc -O "$ROOT/tool/secure-input-hold.swift" -o "$W/secure-input-hold" 2>"$W/swiftc.err" || { echo "  FAIL  build secure-input-hold: $(head -3 "$W/swiftc.err")"; exit 1; }

unset DICTATION_SNIPPETS_FILE DICTATION_CUSTOM_SPELLING_FILE DICTATION_POLISH_FILE \
  DICTATION_KEYTERMS_FILE DICTATION_KEYTERMS_COMMON_FILE DICTATION_KEYTERMS_CONTACTS_FILE
C="$W/cfg"; mkdir -p "$C" "$W/state" "$W/local" "$W/hk"
echo off >"$C/gpt-dictate"; echo off >"$C/snippets-sway"; echo shadow >"$C/snippets-mac"
# The key feed (item 175): a snippet the fed keys must match; shadow mode logs "would-fire" and delivers nothing.
cat >"$C/snippets.toml" <<'EOF2'
schema = 1
[[snippet]]
trigger = '$zq1'
match = "word"
text = 'KEY FEED'
EOF2
# The forwarder's switch: records each call, so the test sees what the app asked for.
mkdir -p "$C/hooks"
printf '#!/bin/sh\necho "$1" >> "%s"\n' "$W/hook.calls" >"$C/hooks/secure-input"; chmod +x "$C/hooks/secure-input"
# Ids carry this run's pid: the notification namespace is the login session's (the live bridge, a parallel run).
ID="si-$$"
HK="$W/hk/hotkeys.toml"
cat >"$HK" <<EOF
schema = 1
[[hotkey]]
id = "$ID-opt"
keys = "opt+f19"
run = ["/bin/sh", "-c", "echo opt >> $W/marker"]

[[hotkey]]
id = "$ID-hyper"
keys = "ctrl+opt+shift+cmd+f18"
run = ["/usr/bin/true"]
EOF

before="$(holder)"
if [ -z "$before" ]; then
  "$W/secure-input-hold" 60 >"$W/hold.out" &
  HP=$!
  for _ in $(seq 1 50); do grep -q '^held' "$W/hold.out" 2>/dev/null && break; sleep 0.1; done
fi
expect="$(holder)"

LOG="$W/log"; : >"$LOG"
# shellcheck disable=SC2094  # the resident appends to its own log; this shell only reads it later
DICTATION_NO_TAP=1 DICTATION_HOTKEYS_FILE="$HK" DICTATION_SECURE_INPUT_POLL_S=0.5 DICTATION_SECURE_INPUT_BANNER_S=1 DICTATION_CONFIG_DIR="$C" \
  DICTATION_STATE_DIR="$W/state" DICTATION_LOCAL_STATE_DIR="$W/local" DICTATION_LOG_PATH="$LOG" \
  DICTATION_GPT_PILL_STATE="$W/local/pill.json" DICTATION_POLISH_SELECTION="$W/local/sel.json" \
  "$BIN" 2>>"$LOG" </dev/null >/dev/null &
DP=$!
for _ in $(seq 1 100); do grep -q 'Secure Event Input is on' "$LOG" 2>/dev/null && break; sleep 0.1; done

if [ -n "$before" ]; then by="already held before the run"; else by="held by this run's helper"; fi
check '[ -n "$expect" ]' "Secure Input is on for the test (holder pid ${expect:-none}, $by)"
check 'grep -q "\[hotkey\] \*\*\* Secure Event Input is on, held by .*(pid $expect)" "$LOG"' "at start: the log names the holder (pid $expect)"
check 'grep "Secure Event Input is on" "$LOG" | grep -q "$ID-opt=opt+f19"' "the Option-only entry is listed as silenced"
check '! grep "Secure Event Input is on" "$LOG" | grep -q "$ID-hyper"' "the Hyper entry is not"
check 'grep "Secure Event Input is on" "$LOG" | grep -q "no snippet expands"' "the start line says no snippet expands (every keyboard tap is blind)"
# Item 175: a hold that lasts gets a banner naming the holder (a scratch copy logs it instead of posting it).
# A locked screen's hold (loginwindow) gets no banner by design (secure_input.rs: nobody is typing); a night gate runs
# behind one, so there the check is that none is shown (found 2026-12-08: these three failed every locked-screen run).
if ps -p "$expect" -o comm= 2>/dev/null | grep -q '/loginwindow$'; then
  sleep 2
  check '! grep -q "Secure Input banner shown" "$LOG"' "a locked screen's hold (loginwindow, pid $expect) gets no banner"
else
for _ in $(seq 1 40); do grep -q 'Secure Input banner shown' "$LOG" && break; sleep 0.1; done
check 'grep -q "\[hotkey\] Secure Input banner shown: held by .*(pid $expect)" "$LOG"' "a hold past the wait gets a banner naming the holder (pid $expect)"
check 'grep -q "\[notify\] scratch copy: not posted: .*Snippets and Option shortcuts are paused" "$LOG"' "the banner's title says snippets and Option shortcuts are paused (not posted from a scratch copy)"
check '[ "$(grep -c "Secure Input banner shown" "$LOG")" = 1 ]' "one banner per hold, not one per poll"
fi

/usr/bin/notifyutil -p "com.vanjobber.dictation.hotkey.$ID-opt"
for _ in $(seq 1 30); do [ -s "$W/marker" ] && break; sleep 0.1; done
check '[ "$(cat "$W/marker" 2>/dev/null)" = opt ]' "the trigger notification runs the entry's command in the resident"
check 'grep -q "\[hotkey\] $ID-opt triggered by notification" "$LOG"' "and the press is logged as triggered"

# Item 175: the key feed. "$zq1 " as a forwarder sends it (keycodes, Shift on "$"); while Secure Input is on, the
# matcher sees them and the snippet would fire (shadow mode: logged, nothing delivered). No key is posted anywhere.
SOCK="$W/local/key-feed.sock"
feed() { /usr/bin/python3 -I - "$SOCK" <<'PY'
import socket, sys, json, time
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
for kc, sh in [(21, True), (6, False), (12, False), (18, False), (49, False)]:
    s.sendto(json.dumps({"kc": kc, "shift": sh}).encode(), sys.argv[1]); time.sleep(0.03)
PY
}
for _ in $(seq 1 30); do [ -S "$SOCK" ] && break; sleep 0.1; done
check '[ -S "$SOCK" ] && [ "$(stat -f %Lp "$SOCK")" = 600 ]' "the key feed's socket exists, owner-only"
feed
for _ in $(seq 1 30); do grep -q 'mac shadow would-fire' "$LOG" && break; sleep 0.1; done
# With an input method selected (Pinyin, say) the Mac expander pauses by design, so nothing can fire: say so, don't fail.
if grep -q "\[snippet\] input source at start .*(input method: Mac expander paused)" "$LOG"; then
  SKIP=$((SKIP + 1)); echo "  SKIP  keys fed reach the matcher: an input method is selected, so the expander is paused (select ABC or another keyboard layout to run it)"
else
  check 'grep -q "\[snippet\] mac shadow would-fire .* match=word" "$LOG"' "keys fed while Secure Input is on reach the matcher: the snippet would fire"
fi
check '! grep -q "zq1\|KEY FEED" "$LOG"' "no fed character or snippet text is logged"
# The burst's line comes 2 s after its last key: the feed's read timeout is set only while a burst is open (an idle
# feed blocks with none and never wakes; night 7, 2026-12-07), so this proves the timeout is armed by the first key.
for _ in $(seq 1 40); do grep -q 'key feed: a burst of' "$LOG" && break; sleep 0.1; done
check 'grep -q "\[snippet\] key feed: a burst of 5 keys fed, 0 refused" "$LOG"' "the fed keys are logged as one burst, by count, once the feed falls quiet"
armed_lines=$(grep -c "\[snippet\] key feed armed" "$LOG" || true)
check '[ "$armed_lines" = "$(grep -c "^armed$" "$W/hook.calls" 2>/dev/null || echo 0)" ]' "the forwarder's switch was called once per arming ($armed_lines; armed only when the named holder is not in front)"

if [ -n "$HP" ]; then
  kill "$HP"; wait "$HP" 2>/dev/null || true; HP=""
  for _ in $(seq 1 40); do grep -q 'Secure Event Input is off again' "$LOG" && break; sleep 0.1; done
  check 'grep "\[hotkey\] Secure Event Input is off again (pid" "$LOG" | grep -q "$expect"' "the helper's release is logged at the next poll"
  for _ in $(seq 1 20); do grep -q 'not posted: clear dictation-secure-input' "$LOG" && break; sleep 0.1; done
  check 'grep -q "\[notify\] scratch copy: not posted: clear dictation-secure-input" "$LOG"' "and the banner is cleared with it"
  fires=$(grep -c 'mac shadow would-fire' "$LOG" || true)
  feed; sleep 0.5
  check '[ "$(grep -c "mac shadow would-fire" "$LOG" || true)" = "$fires" ]' "with Secure Input off, fed keys are refused (the tap sees keys then)"
  for _ in $(seq 1 40); do grep -q 'key feed: a burst of 0 keys fed, 5 refused' "$LOG" && break; sleep 0.1; done
  check 'grep -q "\[snippet\] key feed: a burst of 0 keys fed, 5 refused" "$LOG"' "a later burst is logged too: the timeout is armed again after the feed blocked with none"
else
  SKIP=$((SKIP + 1)); echo "  SKIP  the release line: Secure Input was already held (pid $before), so this run cannot end it"
fi

echo
echo "secure-input: $PASS passed, $FAIL failed, $SKIP skipped"
[ "$FAIL" -eq 0 ]

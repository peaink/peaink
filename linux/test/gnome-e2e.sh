#!/usr/bin/env bash
# gnome-e2e.sh -- the GNOME install guide end to end, in a GNOME test machine (
# never on a person's computer): from no install to a working dictation using only the guide's commands
# (the bundle's install.sh and verify.sh), through a log out and in, then the uninstall, with a fake ChatGPT
# (testkit serve) so no account is needed. Every guide step's verify command must pass, and fail where it
# must (before the install, before the log in, before the sign-in, with no key press). A screenshot of the
# screen at each step and every command's output go to EVIDENCE.
#
#   BUNDLE=<dir with dictation-gnome-*.tar.gz and .sha256> KIT=<testkit> EVIDENCE=<dir> bash gnome-e2e.sh
#   IDLE_S (120): the footprint step's idle window. SHELL_ROUNDS (2): fresh logins with and without the
#   extension for gnome-shell's memory. PLACEMENT (unset): `[pill] placement` set right after the install (item 184;
#   "tray": the daemon answers Placement "tray" and the extension keeps its microphone in the top bar between
#   dictations, seen in the screenshots from 02-after-login on).
#
# What stands in for what (the rest is the real thing: GNOME Shell 50.1, mutter's keybindings and input path,
# the extension, systemd, D-Bus activation, PipeWire, GNOME Keyring's Secret Service):
#   a log in / log out      starting / stopping test-gnome-session.target (headless GNOME Shell; no GDM, so
#                           no PAM: the keyring is unlocked by the test, once)
#   the Copilot key         mutter's RemoteDesktop API pressing evdev codes 125, 42, 193 (gnome/keys.js)
#   her microphone          a PipeWire loopback source, the default source, fed a 3 s tone
#   her ChatGPT account     testkit serve (DICTATION_AUTH_ISSUER and friends in the user manager)
#   the browser sign-in     an xdg-open that follows the redirect with curl
#   her apps                gnome/paste-target.js (GTK 4), as a text app and as a terminal (app id Ptyxis's)
# Exit 0 when every check passed.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../../tool/lib/brand.sh
. "$here/../../tool/lib/brand.sh"
name=$IDENTITY_NAME uuid=$IDENTITY_GNOME_UUID bus=$IDENTITY_RDNS
BUNDLE=${BUNDLE:?BUNDLE=<folder holding the bundle tarball>}
KIT=${KIT:?KIT=<testkit binary>}
EVIDENCE=${EVIDENCE:?EVIDENCE=<folder for screenshots and outputs>}
IDLE_S=${IDLE_S:-120}
SHELL_ROUNDS=${SHELL_ROUNDS:-2}
PORT=${PORT:-47998}
G=$here/gnome
mkdir -p "$EVIDENCE"
W=$(mktemp -d)
pass=0 fail=0
check() { # check NAME COMMAND... : one line per check; a failure shows the command's last lines
  local name=$1 out; shift
  if out=$("$@" 2>&1); then pass=$((pass + 1)); echo "ok   $name"; else fail=$((fail + 1)); echo "FAIL $name"; printf '%s\n' "$out" | tail -8 | sed 's/^/     | /'; fi
}
refuses() { ! "$@"; } # a check that passes when the command fails (the negative cases)
wait_for() { local end=$((SECONDS + $1)); shift; until "$@" >/dev/null 2>&1; do ((SECONDS < end)) || return 1; sleep 0.25; done; }
# What the person would see in her terminal: the command line and its output, kept as evidence.
shown() { # shown FILE COMMAND...
  local f=$EVIDENCE/$1 rc=0; shift
  { printf '$ %s\n' "$*"; "$@" 2>&1 || rc=$?; printf '(exit %s)\n' "$rc"; } >"$f"
  return "$rc"
}
shot() { gjs -m "$G/shot.js" "$EVIDENCE/$1.png" >/dev/null 2>&1 || echo "  (no screenshot $1)"; }
kit=$HOME/.local/share/$name

# ── Test fixtures (not part of the guide) ──────────────────────────────────────────────────────
sudo install -m 644 "$G/test-gnome-session.target" "$G/test-gnome-shell.service" /etc/systemd/user/
systemctl --user unset-environment LD_PRELOAD # OrbStack's Rosetta shim breaks GIO in the Shell (test-gnome-shell.service)
systemctl --user daemon-reload
# OrbStack (seen with 2.3.2, 2026-12-27) puts the variables of its own display server and GPU driver in every shell and user
# manager of a machine: the test's windows opened there and never got a key pressed in the Shell under test. They go,
# and every window here names the Shell's own socket (gnome/test-gnome-shell.service).
display_vars=(WAYLAND_DISPLAY DISPLAY XAUTHORITY GSK_RENDERER MESA_LOADER_DRIVER_OVERRIDE ZINK_DEBUG VN_PERF VK_LOADER_DRIVERS_DISABLE VK_LOADER_DISABLE_DYNAMIC_LIBRARY_UNLOADING ANGLE_DEFAULT_PLATFORM QT_QPA_PLATFORM SDL_VIDEODRIVER MOZ_ENABLE_WAYLAND)
unset "${display_vars[@]}"
export WAYLAND_DISPLAY=test-gnome
# The desktop portal ends before the session does. OrbStack starts it itself, outside the unit that a log out stops, so
# it lived on and asked D-Bus for its GTK helper just as the display went: the helper could not start, D-Bus kept that
# start pending for 120 s, and every GTK app of the next login waited for it, 25 s a call. The helper is masked while
# the session stops, so another app that asks for it then is refused at once.
logout() {
  systemctl --user mask --runtime xdg-desktop-portal-gtk.service >/dev/null 2>&1
  pkill -u "$(id -u)" -f '^/usr/libexec/xdg-desktop-portal$' || true
  systemctl --user stop test-gnome-session.target
  wait_for 20 bash -c "! pgrep -u $(id -u) -x gnome-shell"
  pkill -u "$(id -u)" -f '^/usr/libexec/xdg-desktop-portal$' || true
  systemctl --user unmask --runtime xdg-desktop-portal-gtk.service >/dev/null 2>&1
  systemctl --user unset-environment "${display_vars[@]}"
}
login() {
  systemctl --user start test-gnome-session.target
  wait_for 60 busctl --user status org.gnome.Shell
  sleep 3
}
keys() { printf '%s\nquit\n' "$@" | gjs -m "$G/keys.js" >/dev/null 2>&1; }
overview() { busctl --user get-property org.gnome.Shell /org/gnome/Shell org.gnome.Shell OverviewActive; }
# A fresh login opens the Activities overview (its animation starts a moment after the Shell answers); the
# person closes it with Esc. Done until it stays closed.
to_desktop() {
  local i
  for i in 1 2 3 4 5 6 7 8 9 10; do
    sleep 1
    [[ $(overview) == "b true" ]] && keys 'tap 1'
    [[ $i -ge 3 && $(overview) == "b false" ]] && return 0
  done
  return 1
}
copilot() { keys 'chord 125 42 193'; }
logout
if [[ -x $kit/install.sh ]]; then
  echo "== an earlier install was found: removing it first (--uninstall --purge)"
  "$kit/install.sh" --uninstall --purge >/dev/null
fi
# GNOME Keyring as GDM's PAM leaves it at login: a "login" keyring, unlocked, the default collection. A daemon
# D-Bus started on its own (`--start`, no login keyring: "the Secret Service has no default collection", the
# sign-in then goes to the 0600 file) is replaced.
pkill -u "$(id -u)" -x gnome-keyring-d 2>/dev/null || true
wait_for 5 bash -c "! busctl --user status org.freedesktop.secrets"
echo -n test-password | gnome-keyring-daemon --unlock --components=secrets --daemonize >/dev/null
wait_for 10 bash -c "[[ \$(busctl --user call org.freedesktop.secrets /org/freedesktop/secrets org.freedesktop.Secret.Service ReadAlias s default) != 'o \"/\"' ]]"
systemctl --user stop test-mic test-chatgpt 2>/dev/null || true
systemctl --user reset-failed test-mic test-chatgpt 2>/dev/null || true
# The microphone: a loopback whose sink (mic-in) takes the test speech and whose source is the default source.
systemd-run --user -q --unit=test-mic pw-loopback --capture-props='media.class=Audio/Sink node.name=mic-in audio.position=[MONO]' --playback-props='media.class=Audio/Source node.name=test-mic node.description="Test microphone" audio.position=[MONO]'
wait_for 10 sh -c 'pw-cli ls Node | grep -q test-mic'
pw-metadata 0 default.configured.audio.source '{ "name": "test-mic" }' >/dev/null
pw-metadata 0 default.audio.source '{ "name": "test-mic" }' >/dev/null
mkdir -p "$W/srv" "$W/bin"
systemd-run --user -q --unit=test-chatgpt "$KIT" serve --port "$PORT" --log "$W/srv/requests.jsonl"
wait_for 5 bash -c "exec 3<>/dev/tcp/127.0.0.1/$PORT"
"$KIT" tone --out "$W/speech.wav" --seconds 3 --db -20
fake=(DICTATION_AUTH_ISSUER="http://127.0.0.1:$PORT" DICTATION_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" DICTATION_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe")
systemctl --user set-environment "${fake[@]}"
export "${fake[@]?}"
# shellcheck disable=SC2016 # the script's own $1
printf '#!/bin/sh\ncurl -s -L -o /dev/null "$1"\n' >"$W/bin/xdg-open"
chmod +x "$W/bin/xdg-open"
export PATH="$W/bin:$PATH"
cleanup() {
  [[ -n ${PT:-} ]] && kill "$PT" 2>/dev/null || true
  systemctl --user stop test-mic test-chatgpt 2>/dev/null || true
  systemctl --user unset-environment DICTATION_AUTH_ISSUER DICTATION_REFRESH_URL DICTATION_TRANSCRIBE_URL
  rm -rf "$W"
}
trap cleanup EXIT

# Everything of ours a leftover could be: the snapshot compared after the uninstall.
snapshot() {
  {
    echo "## files"; find "$HOME" -xdev \( -path "$HOME/.cache/mesa_shader_cache*" -o -path "$HOME/src" \) -prune -o -print 2>/dev/null | grep -iE "$name|vanjobber" | LC_ALL=C sort || true
    echo "## dconf"; dconf dump / | grep -iE "$name|vanjobber|^\[|enabled-extensions|disabled-extensions" || true
    echo "## units"; systemctl --user list-unit-files --no-legend 2>/dev/null | grep -iE "$name" || true
    echo "## activatable"; busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ListActivatableNames | tr ' ' '\n' | grep -iE "vanjobber" || true
    echo "## keyring"; for app in "$bus"; do secret-tool search --all application "$app" 2>/dev/null | grep -E '^attribute' || true; done
  }
}
# The two lists the installer edits start as a new account has them: not set.
dconf reset /org/gnome/shell/enabled-extensions
dconf reset /org/gnome/shell/disabled-extensions
snapshot >"$EVIDENCE/snapshot-before.txt"

echo "== 0. the person is logged in, nothing installed"
login
shot 00-desktop-before
check "verify install fails before the install" refuses "$G/../../gnome/verify.sh" install

echo "== 1. download, check and unpack the bundle; install"
tarball=$(ls "$BUNDLE"/"$name"-gnome-*.tar.gz)
cd "$W"
check "the bundle's SHA-256 matches its .sha256" bash -c "cd '$BUNDLE' && sha256sum -c '$(basename "$tarball").sha256'"
# The guide's `tar -xzf`. GNU tar 1.35+dfsg-4ubuntu0.4 cannot create a single file in the OrbStack machines
# ("Cannot open: Function not implemented", even for a one-file archive; x86-64 under Rosetta, measured
# 2026-11-30); bsdtar (libarchive, what Files' "Extract Here" uses) extracts the same archive there.
tar -xzf "$tarball" 2>/dev/null || { rm -rf "$(basename "$tarball" .tar.gz)"; bsdtar -xzf "$tarball"; }
cd "$W/$(basename "$tarball" .tar.gz)"
B=$PWD
check "install.sh installs" shown 10-install.txt ./install.sh
check "it says the log out and in is needed" grep -q 'log out and log back in' "$EVIDENCE/10-install.txt"
if [[ -n ${PLACEMENT:-} ]]; then
  check "config set pill.placement=$PLACEMENT" shown 10b-placement.txt "$HOME/.local/bin/$name" config set "pill.placement=$PLACEMENT"
fi
check "verify install passes" shown 11-verify-install.txt "$kit/verify.sh" install
check "install.sh again changes nothing" shown 12-install-again.txt ./install.sh
check "  ... and says so" grep -q 'nothing to do: already installed' "$EVIDENCE/12-install-again.txt"
# The Shell does not load a new extension while it runs (Wayland: no Shell restart); measured, not assumed.
check "before the log out, the running Shell does not run it yet" refuses "$kit/verify.sh" extension
shown 13-verify-extension-before-relogin.txt "$kit/verify.sh" extension || true
shot 01-installed-before-relogin

echo "== 2. log out and in"
logout
check "log out stops the daemon (PartOf=graphical-session.target)" refuses systemctl --user is-active --quiet "$name.service"
login
check "verify extension passes (ACTIVE, no error, the daemon on D-Bus)" wait_for 30 "$kit/verify.sh" extension
shown 20-verify-extension.txt "$kit/verify.sh" extension || true
check "the overview a login opens is closed (Esc)" to_desktop
if [[ -n ${PLACEMENT:-} ]]; then
  # What the extension asks the daemon at enable and whenever the daemon (re)starts.
  check "the daemon answers Placement \"$PLACEMENT\"" bash -c "[[ \$(busctl --user call $bus /${bus//.//} $bus""1 Placement) == 's \"$PLACEMENT\"' ]]"
  check "  ... and its log says the placement in effect" grep -q "\[pill\] placement $PLACEMENT\$" "$HOME/.cache/$name/$name.log"
  check "the extension learned it (its journal line)" wait_for 10 bash -c "journalctl --user --since '-3 min' -o cat | grep -q 'placement $PLACEMENT'"
  if [[ $PLACEMENT == tray ]]; then
    # The screenshots cannot show it here: this headless Shell loads no icon at all ("Could not load a pixbuf from
    # icon theme"), GNOME's own included. The extension says when its microphone is shown.
    check "  ... and shows its microphone in the top bar at idle" wait_for 10 bash -c "journalctl --user --since '-3 min' -o cat | grep -q 'the microphone is in the top bar'"
  fi
  sleep 1
fi
# Device profiles (item 474): every one is off by default, so the daemon names no device key and the extension binds
# none; the one-line enable in the settings folder binds prog1 (the DJI receiver's remapped Volume Up), and deleting
# the line unbinds it, both without a log out.
devfile="$HOME/.config/$name/devices.toml"
check "off by default: the daemon answers DeviceKeys with none" bash -c "[[ \$(busctl --user call $bus /${bus//.//} $bus""1 DeviceKeys) == 'as 0' ]]"
check "  ... and the extension binds no device key (its journal line)" wait_for 10 bash -c "journalctl --user --since '-3 min' -o cat | grep 'device keys bound:' | tail -1 | grep -q 'bound: none'"
mkdir -p "$(dirname "$devfile")"
printf 'device = [{ id = "dji-mic-mini-2s", enabled = true }]\n' >"$devfile"
check "the one-line enable: DeviceKeys names prog1" wait_for 10 bash -c "[[ \$(busctl --user call $bus /${bus//.//} $bus""1 DeviceKeys) == 'as 1 \"prog1\"' ]]"
check "  ... and the extension binds it" wait_for 10 bash -c "journalctl --user --since '-3 min' -o cat | grep 'device keys bound:' | tail -1 | grep -q 'bound: prog1'"
rm -f "$devfile"
check "the line deleted: the extension unbinds it again" wait_for 10 bash -c "journalctl --user --since '-3 min' -o cat | grep 'device keys bound:' | tail -1 | grep -q 'bound: none'"
journalctl --user --since '-3 min' -o cat | grep 'device keys' >"$EVIDENCE/21-device-keys-journal.txt" || true
shot 02-after-login

echo "== 3. sign in to ChatGPT"
check "verify signin fails before the sign-in" refuses "$kit/verify.sh" signin
check "gpt-dictate login (browser, PKCE) signs in" shown 30-login.txt "$HOME/.local/bin/$name" gpt-dictate login --wait-seconds 20
check "verify signin passes (in GNOME Keyring)" shown 31-verify-signin.txt "$kit/verify.sh" signin
check "the status names no full address" bash -c "! '$HOME/.local/bin/$name' gpt-dictate status | grep -q 'sam@'"

# A focused window of an app (the one the person is typing in).
open_target() { # open_target APP_ID [CLIP]
  [[ -n ${PT:-} ]] && kill "$PT" 2>/dev/null || true
  : >"$W/pasted.txt"
  gjs -m "$G/paste-target.js" "$1" "$W/pasted.txt" "${2:-}" >/dev/null 2>&1 &
  PT=$!
  wait_for 15 grep -q '^ready' "$W/pasted.txt"
  sleep 0.5
  # The new window takes the focus by itself (measured: "active true" first); nothing clicks, because the
  # virtual pointer's first event in the headless Shell opened the overview and took the focus away.
  wait_for 5 bash -c "grep '^active' '$W/pasted.txt' | tail -1 | grep -q true" || echo "  (the window did not get the focus)"
  sleep 0.3
}
pasted() { grep -qF -- "$1" "$W/pasted.txt"; }

echo "== 4. the Copilot key"
to_desktop || true
open_target org.example.Notes
check "verify key fails when nothing is pressed" refuses "$kit/verify.sh" key 3
( sleep 2; copilot ) &
bg=$!
check "verify key passes (the tap reached the daemon, it recorded, no overview)" shown 40-verify-key.txt "$kit/verify.sh" key 20
wait "$bg"
# A key the Shell leaves alone does arrive, so the next line is about the hotkey, not a window that gets no keys.
keys 'tap 30'
check "a plain key reaches the window (it is in the Shell under test)" wait_for 5 pasted $'key\ta\t'
check "the window did not receive the key (the Shell took it)" bash -c "! grep -q '0x10081247\|TouchpadOff' '$W/pasted.txt'"

echo "== 5. the first dictation"
dictate() { # one dictation with the Copilot key: start, 3 s of speech, stop
  copilot
  wait_for 5 bash -c "[[ \$('$HOME/.local/bin/$name' --status | jq -r .state) == recording ]]"
  pw-play --target mic-in "$W/speech.wav" >/dev/null 2>&1 &
  sleep 1.5
  shot "${1:-}"
  sleep 1.7
  copilot
}
open_target org.example.Notes 'OLD CLIP'
keys 'tap 63' # F5: the window copies OLD CLIP, the person's clipboard before the dictation (paste-target.js)
check "the clipboard holds the person's own text as the dictation starts" wait_for 5 pasted $'copied\tOLD CLIP'
( sleep 2; dictate 50-recording ) &
bg=$!
check "verify dictation passes (the extension pasted it)" shown 51-verify-dictation.txt "$kit/verify.sh" dictation 60
wait "$bg"
check "the text app got the transcript with Ctrl+V" wait_for 5 pasted $'ctrl+v\thello from the fake ChatGPT'
check "the person's clipboard came back" wait_for 5 pasted $'clipboard\tOLD CLIP'
shot 52-pasted
if [[ -n ${PLACEMENT:-} ]]; then
  # Back at idle after the dictation: in the tray the extension's microphone stays in the top bar.
  wait_for 10 bash -c "[[ \$('$HOME/.local/bin/$name' --status | jq -r .state) == idle ]]" || true
  sleep 1
  shot 53-idle-after-dictation
fi
check "the upload went to the (fake) ChatGPT with the account's token" grep -q '/backend-api/transcribe' "$W/srv/requests.jsonl"
check "the log holds timings, never the text" bash -c "! grep -q 'hello from the fake' '$HOME/.cache/$name/$name.log'"
echo "== 5b. the cancel control (item 473): a click on the top bar's button cancels, the app keeps the focus"
open_target org.example.Notes
gsettings set org.gnome.desktop.interface enable-hot-corners false # the pointer's first move must not open the overview
uploads0=$(grep -c '/backend-api/transcribe' "$W/srv/requests.jsonl" || true)
copilot
check "a dictation records" wait_for 5 bash -c "[[ \$('$HOME/.local/bin/$name' --status | jq -r .state) == recording ]]"
pw-play --target mic-in "$W/speech.wav" >/dev/null 2>&1 &
check "the extension shows the cancel control (its journal line)" wait_for 10 bash -c "journalctl --user --since '-5 min' -o cat | grep -q 'the cancel control is at'"
shot 55-cancel-control # before the pointer's session (a screenshot is a screen cast, with its own indicator)
# The pointer's own session first: while mutter's RemoteDesktop session is open the Shell shows its sharing indicator,
# which moves the top bar's items; the place to click is the one the extension says after that (measured 2026-12-11:
# 1119,16 before, under the sharing indicator once it showed).
coproc KEYS { gjs -m "$G/keys.js" 2>&1; }
read -r -t 10 _ <&"${KEYS[0]}" || echo "  (keys.js did not start)"
echo home >&"${KEYS[1]}"; read -r -t 5 _ <&"${KEYS[0]}" || true
sleep 1.5
at=$(journalctl --user --since '-5 min' -o cat | grep -o 'the cancel control is at [0-9]*,[0-9]*' | tail -1 | grep -o '[0-9]*,[0-9]*')
echo "  (the control at $at)"
mark=$(wc -l <"$W/pasted.txt")
printf 'move %s %s\nclick\nquit\n' "${at%,*}" "${at#*,}" >&"${KEYS[1]}"
wait "$KEYS_PID" 2>/dev/null || true
check "a click on it cancels: the daemon is idle within 1 s" wait_for 1 bash -c "[[ \$('$HOME/.local/bin/$name' --status | jq -r .state) == idle ]]"
check "the extension's click line: the same window has the focus before and after" wait_for 5 bash -c "journalctl --user --since '-5 min' -o cat | grep 'cancel clicked; focus before' | tail -1 | grep -E 'before (.+), after \1\$' | grep -q org.example.Notes"
check "the window never lost the focus (no 'active false' since the click)" bash -c "! tail -n +$((mark + 1)) '$W/pasted.txt' | grep -q '^active false'"
sleep 4
check "nothing was pasted" bash -c "! tail -n +$((mark + 1)) '$W/pasted.txt' | grep -q 'ctrl+v'"
check "nothing was uploaded" bash -c "[[ \$(grep -c '/backend-api/transcribe' '$W/srv/requests.jsonl' || true) == $uploads0 ]]"
journalctl --user --since '-5 min' -o cat | grep -E 'cancel control is at|cancel clicked' >"$EVIDENCE/56-cancel-journal.txt" || true
gsettings reset org.gnome.desktop.interface enable-hot-corners
to_desktop || true
open_target org.gnome.Ptyxis
( sleep 2; dictate ) &
bg=$!
check "a terminal (Ptyxis's app id) gets Ctrl+Shift+V" bash -c "$(declare -f wait_for pasted); W=$W; wait_for 30 pasted \$'ctrl+shift+v\thello from the fake ChatGPT'"
wait "$bg"

echo "== 6. log out and in again"
logout
login
to_desktop || true
check "after the second login: verify extension passes" wait_for 30 "$kit/verify.sh" extension
check "  ... verify signin passes (the sign-in survived)" "$kit/verify.sh" signin
open_target org.example.Notes
( sleep 2; dictate 60-after-relogin-recording ) &
bg=$!
check "  ... a dictation works" "$kit/verify.sh" dictation 60
wait "$bg"
check "  ... and was pasted" wait_for 5 pasted $'ctrl+v\thello from the fake ChatGPT'
kill "$PT" 2>/dev/null || true
PT=""

echo "== 7. no keyboard read by the daemon, footprint and idle wakeups"
# A keyboard appearing (a uinput one, as a hot-plugged USB keyboard would): on GNOME the daemon must open no
# keyboard (resident.rs rescan), or a double Alt tap, the XFCE seat's key, would start a dictation behind the
# extension. Before that fix it did here: OrbStack machines share one kernel, so another machine's uinput test
# keyboard appeared as event0 and its Alt double taps started recordings. No key is pressed on this one: the
# build machine sees it too, and its XFCE tests read every keyboard.
sudo chmod 666 /dev/uinput
coproc KBD { "$KIT" keyboard; }
read -r _ <&"${KBD[0]}"
sudo chmod 666 /dev/input/event* 2>/dev/null || true
sleep 2 # the hot-plug watch rescans 300 ms after a node appears
check "a new keyboard is not opened by the daemon" bash -c "! ls -l /proc/\$(systemctl --user show -p MainPID --value $name.service)/fd | grep -q /dev/input"
# The last dictation's ✓ shows 2.5 s (done_shown, resident.rs), so idle is waited for; a recording or a
# failure here would mean the keyboard started something. The state is printed when it is not idle.
daemon_idle() { local st; st=$("$HOME/.local/bin/$name" --status | jq -r '.state + " " + .message'); [[ $st == "idle "* ]] || { echo "state: $st"; return 1; }; }
check "  ... and the daemon is idle (no dictation started)" bash -c "$(declare -f wait_for daemon_idle); name=$name; wait_for 15 daemon_idle || daemon_idle"
{ echo quit >&"${KBD[1]}"; } 2>/dev/null || true
wait "$KBD_PID" 2>/dev/null || true
check "verify footprint passes (idle ${IDLE_S}s)" shown 70-verify-footprint.txt "$kit/verify.sh" footprint "$IDLE_S"
grep '^{' "$EVIDENCE/70-verify-footprint.txt" >"$EVIDENCE/footprint.json" || true
# gnome-shell's memory after a fresh login with and without the extension (the plan's "under 3 MB").
shell_rss() { sleep 45; awk '/VmRSS/ {print $2}' "/proc/$(pgrep -u "$(id -u)" -x gnome-shell | head -1)/status"; }
: >"$EVIDENCE/shell-rss.jsonl"
for ((r = 1; r <= SHELL_ROUNDS; r++)); do
  for with in false true; do
    logout
    if [[ $with == true ]]; then gnome-extensions enable "$uuid" 2>/dev/null || gsettings set org.gnome.shell enabled-extensions "['$uuid']"; else gsettings set org.gnome.shell enabled-extensions "[]"; fi
    login
    printf '{"round":%s,"extension":%s,"gnome_shell_rss_kb":%s}\n' "$r" "$with" "$(shell_rss)" >>"$EVIDENCE/shell-rss.jsonl"
  done
done
cat "$EVIDENCE/shell-rss.jsonl"
check "the extension is enabled again after the measurement" "$kit/verify.sh" install

echo "== 8. uninstall"
check "install.sh --uninstall --purge" shown 80-uninstall.txt "$kit/install.sh" --uninstall --purge
logout
snapshot >"$EVIDENCE/snapshot-after.txt"
check "nothing of ours is left (files, dconf, units, D-Bus, keyring)" diff "$EVIDENCE/snapshot-before.txt" "$EVIDENCE/snapshot-after.txt"
check "verify install fails after the uninstall" refuses "$G/../../gnome/verify.sh" install

echo "== 9. the uninstall leaves the person's own extension list as it was"
# Uninstalled with the Shell running, which then edits the list itself.
kept_list() { # kept_list LIST: set before the install, the same after the uninstall
  dconf write /org/gnome/shell/enabled-extensions "$1"
  "$B/install.sh" >/dev/null || return 1
  login
  wait_for 30 "$kit/verify.sh" extension || { echo "the extension did not run"; return 1; }
  "$kit/install.sh" --uninstall --purge || return 1
  logout
  echo "before: $1; after: $(dconf read /org/gnome/shell/enabled-extensions)"
  [[ $(dconf read /org/gnome/shell/enabled-extensions) == "$1" ]]
}
check "another extension in the list stays" kept_list "['another-extension@example.com']"
check "an empty list the person had set stays set" kept_list "@as []"
check "  ... and a list never set is not set again" bash -c "[[ -z \$(dconf read /org/gnome/shell/disabled-extensions) ]]"
dconf reset /org/gnome/shell/enabled-extensions

echo
echo "passed $pass, failed $fail"
((fail == 0))

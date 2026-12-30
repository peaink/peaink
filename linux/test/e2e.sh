#!/usr/bin/env bash
# e2e.sh -- the Linux build end to end, in a throwaway session (session.sh) inside a scratch
# Linux machine: double taps from a uinput keyboard through the evdev reader, audio from a
# PipeWire null sink, the fake speech endpoint, the paste into X11 windows (a GTK-free test
# window that records what Ctrl+V or Ctrl+Shift+V pasted), the clipboard put back, every failure
# path the Python client had, the menu-free commands, and the ChatGPT sign-in into GNOME
# Keyring or the 0600 file. Prints one line per check and exits 1 if any failed.
#
#   BIN=<inkwire binary> KIT=<testkit> bash e2e.sh
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../../tool/lib/brand.sh
. "$here/../../tool/lib/brand.sh" # BRAND_DISPLAY_NAME: the default display name (brand.toml)
# shellcheck source=session.sh
source "$here/session.sh"
BIN=${BIN:-$here/../../target/${DICTATION_PROFILE:-fast}/dictation}
pass=0 fail=0
check() { # check NAME COMMAND... : one line per check; a failure shows the command's last lines
  local name=$1 out; shift
  if out=$("$@" 2>&1); then pass=$((pass + 1)); echo "ok   $name"; else fail=$((fail + 1)); echo "FAIL $name"; printf '%s\n' "$out" | tail -5 | sed 's/^/     | /'; fi
}
state() { "$BIN" --status 2>/dev/null | jq -r .state; }
state_is() { [[ $(state) == "$1" ]]; }
pasted_has() { grep -qF -- "$1" "$W/pasted.txt" 2>/dev/null; }
pasted_lines() { [[ $(wc -l <"$W/pasted.txt" 2>/dev/null || echo 0) -ge $1 ]]; }
log_has() { grep -qF -- "$1" "$HOME/.cache/sample-seat/sample-seat.log"; }
target() { # target CLASS : a fresh paste window with that WM_CLASS, focused
  [[ -n ${TARGET_PID:-} ]] && kill "$TARGET_PID" 2>/dev/null || true
  rm -f "$W/pasted.ready"
  "$KIT" paste-target --class "$1" --out "$W/pasted.txt" &
  TARGET_PID=$!
  wait_for 5 test -e "$W/pasted.ready" || echo "  (no paste target)"
  # Activate it through the window manager, as a click would (xfwm4 sets _NET_ACTIVE_WINDOW).
  wait_for 5 xdotool search --class "^$1\$" windowactivate --sync || echo "  (the window manager did not activate it)"
  sleep 0.3
}
dictate() { # dictate START_KEY END_KEY : double tap, speak 2 s, double tap
  key double "$1"
  wait_for 3 state_is recording || echo "  (the pill is not recording: $(state))"
  speak
  sleep 2
  key double "$2"
}
start_pill() {
  DICTATION_TARGET=test-sink DICTATION_CAPTURE_SINK=1 DICTATION_QUIET=1 "$BIN" --pill &
  PILL_PID=$!
  wait_for 8 "$BIN" --status
}

keep() { # what a failed run leaves for diagnosis
  rm -rf /tmp/inkwire-e2e-last && mkdir -p /tmp/inkwire-e2e-last
  cp -r "$W/pasted.txt" "$W/srv" "$HOME/.cache/sample-seat" /tmp/inkwire-e2e-last/ 2>/dev/null || true
}
start_session --keyring
# The seat's names are config.toml settings with neutral defaults: this suite runs under a seat name of its own,
# so every folder, the socket, the process and the window class are proven to follow [seat] name.
"$BIN" config set seat.name=sample-seat >/dev/null
trap 'keep; stop_session' EXIT
start_keyboard

echo "== the XFCE seat (endpoint engine)"
start_pill
check "the pill answers on its socket" "$BIN" --status
check "the uinput keyboard is read" bash -c "$BIN --status | jq -e '.keyboards | index(\"inkwire test keyboard\")'"
check "the template list came from /info" bash -c "$BIN --status | jq -e '.templates == [\"structured\",\"clean\",\"bullets\"] and .api == 2'"
target mousepad
printf 'OLD CLIP' | xclip -selection clipboard -i
dictate 56 56
check "Left Alt end: polished with the chosen template, Ctrl+V" wait_for 15 pasted_has $'ctrl+v\t[structured] 嗯，明天上午帮我看一下项目的进度。'
check "the done view shows, then idle" bash -c "$(declare -f wait_for state state_is); BIN=$BIN; wait_for 5 state_is idle"
# shellcheck disable=SC2016 # expanded by the inner bash
check "the clipboard holds the old text again" bash -c '[[ $(xclip -o -selection clipboard) == "OLD CLIP" ]]'
# shellcheck disable=SC2016 # expanded by the inner bash
check "PRIMARY holds the dictation" bash -c '[[ $(xclip -o -selection primary) == "[structured] "* ]]'
check "the upload was not chunked, with its length" bash -c "grep '/audio/transcriptions' $W/srv/requests.jsonl | tail -1 | jq -e '.chunked == null and (.content_length|tonumber) > 30000'"
check "the log has timings, never the text" bash -c "! grep -q '项目' $HOME/.cache/sample-seat/sample-seat.log && grep -q 'pasted 30 chars into class=mousepad with ctrl+v' $HOME/.cache/sample-seat/sample-seat.log"
check "last.json keeps the transcript for reprocess" bash -c "jq -e '.raw == \"嗯，明天上午帮我看一下项目的进度。\" and .template == \"structured\"' $HOME/.cache/sample-seat/last.json"

target xfce4-terminal
dictate 56 100
check "Right Alt end: raw, Ctrl+Shift+V in a terminal" wait_for 15 pasted_has $'ctrl+shift+v\t嗯，明天上午帮我看一下项目的进度。'
wait_for 5 state_is idle || true

target mousepad
"$BIN"
check "Win+V (no arguments) starts" wait_for 3 state_is recording
speak; sleep 2
"$BIN"
check "Win+V again ends polished" wait_for 15 pasted_lines 3

# The second double tap while the microphone may still be opening: it stops it once live.
key double 56; sleep 0.2; key double 56
check "a too-short recording is said" wait_for 5 bash -c "$BIN --status | jq -e '.state == \"failed\" and (.message | startswith(\"录音太短\"))'"
"$BIN" --status >/dev/null; key tap 30  # a key between taps
check "a click-free dismiss: the pill goes back to idle after 10 s" wait_for 12 state_is idle

echo 503 >"$W/srv/fail-transcribe"
dictate 56 56
check "a failed upload keeps the clip and says why" wait_for 15 bash -c "$BIN --status | jq -e '.state == \"failed\" and .has_failed_clip and (.message | contains(\"503\")) and (.message | contains(\"重新发送录音\"))'"
rm "$W/srv/fail-transcribe"
wait_for 12 state_is idle || true
n=$(wc -l <"$W/pasted.txt")
check "--retry resends it" "$BIN" --retry
check "the resent clip is pasted and deleted" wait_for 15 bash -c "[[ \$(wc -l <$W/pasted.txt) -gt $n ]] && ! test -e $HOME/.cache/sample-seat/last-failed.wav"
wait_for 5 state_is idle || true

echo "== a recording under the silence gate: the pill's two messages, nothing sent (item 1177)"
sent() { grep -c '/audio/transcriptions' "$W/srv/requests.jsonl" || true; }
n_sent=$(sent)
SPEAK=quiet dictate 56 56
check "some sound, too quiet: the pill says the microphone is very quiet and what helps" wait_for 5 bash -c "$BIN --status | jq -e '.state == \"failed\" and .message == \"麦克风声音很小。请靠近麦克风，或者调高麦克风的输入音量。\"'"
check "  ... nothing was sent" bash -c "[[ $(sent) == $n_sent ]]"
check "  ... the log has the check's numbers" bash -c "grep -Eq 'levels: [0-9]+ ms of audio, 0 ms above -45 dBFS, .*; rejected, very quiet' $HOME/.cache/sample-seat/sample-seat.log"
wait_for 12 state_is idle || true
SPEAK=none dictate 56 56
check "digital zero: the pill says nothing was heard, as before" wait_for 5 bash -c "$BIN --status | jq -e '.state == \"failed\" and .message == \"没听到说话。请靠近麦克风再说一遍。\"'"
check "  ... nothing was sent" bash -c "[[ $(sent) == $n_sent ]]"
check "  ... and an accepted dictation's numbers are in the log" bash -c "grep -Eq 'levels: .* dBFS; accepted' $HOME/.cache/sample-seat/sample-seat.log"
wait_for 12 state_is idle || true

echo 502 >"$W/srv/fail-polish"
dictate 56 56
check "a failed polish types nothing and keeps the transcript" wait_for 15 bash -c "$BIN --status | jq -e '.state == \"failed\" and (.message | contains(\"原话已保留\"))'"
rm "$W/srv/fail-polish"
wait_for 12 state_is idle || true
check "--reprocess raw types the transcript at the cursor" bash -c "$BIN --reprocess raw && sleep 1.5 && tail -1 $W/pasted.txt | grep -qF \$'ctrl+v\t嗯'"
check "--reprocess clean polishes it again" bash -c "$BIN --reprocess clean && sleep 2 && tail -1 $W/pasted.txt | grep -qF '[clean] 嗯'"
wait_for 5 state_is idle || true
check "an unknown template is refused" bash -c "[[ \$($BIN --reprocess nope) == 'unknown template' ]]"
check "the template is chosen and remembered" bash -c "$BIN ctl template bullets && jq -e '.template == \"bullets\"' $HOME/.local/state/sample-seat/state.json && $BIN --status | jq -e '.template == \"bullets\"'"
check "--file runs a WAV through the pipeline" bash -c "$BIN --file $W/speech.wav --raw && sleep 3 && tail -1 $W/pasted.txt | grep -qF \$'ctrl+v\t嗯'"
wait_for 5 state_is idle || true

echo "== the person's clipboard put back as it was: empty stays empty, an image comes back (2026-11-30)"
clip_dictation() { # one raw dictation into a fresh mousepad; waits for its paste and the idle pill
  local n; n=$(wc -l <"$W/pasted.txt")
  target mousepad
  dictate 56 100
  wait_for 15 bash -c "[[ \$(wc -l <$W/pasted.txt) -gt $n ]]" || echo "  (nothing pasted)"
  wait_for 5 state_is idle || true
}
"$KIT" clear-selection --name CLIPBOARD
check "the clipboard starts with no owner" bash -c '! xclip -o -selection clipboard -t TARGETS >/dev/null 2>&1'
clip_dictation
check "an empty clipboard is left empty (no owner)" bash -c '! xclip -o -selection clipboard -t TARGETS >/dev/null 2>&1'
check "the log says so" log_has "clipboard restored=was-empty (left empty)"
head -c 4096 /dev/urandom >"$W/picture.png"
xclip -selection clipboard -t image/png -i "$W/picture.png"
clip_dictation
check "an image on the clipboard comes back byte for byte" bash -c "xclip -o -selection clipboard -t image/png | cmp -s - $W/picture.png"
check "and the dictation is not left beside it" bash -c '! xclip -o -selection clipboard -t UTF8_STRING >/dev/null 2>&1'
check "the log says yes" bash -c "grep 'clipboard restored=' $HOME/.cache/sample-seat/sample-seat.log | tail -1 | grep -q 'clipboard restored=yes\$'"
printf 'OLD CLIP' | xclip -selection clipboard -i
clip_dictation
check "text still comes back" bash -c '[[ $(xclip -o -selection clipboard) == "OLD CLIP" ]]'
# Another program copies while the pill is saving its clipboard (2026-12-27: the pill then put the older text back).
for sel in CLIPBOARD PRIMARY; do
  "$KIT" copy-while-read --selection $sel --old 'OLD CLIP' --new 'NEWER COPY' >"$W/copier.txt" & copier=$!
  wait_for 5 grep -q ready "$W/copier.txt"
  clip_dictation
  check "$sel: a copy made while it was being saved comes back, not the older one" bash -c "[[ \$(xclip -o -selection ${sel,,}) == 'NEWER COPY' ]]"
  kill "$copier" 2>/dev/null; wait "$copier" 2>/dev/null || true
done

echo "== the display name (2026-11-29)"
renaming() { "$BIN" --status | jq -e .renaming >/dev/null; }
name_is() { [[ $("$BIN" --status | jq -r .name) == "$1" ]]; }
check "the default name is brand.toml's display name" name_is "$BRAND_DISPLAY_NAME"
check "the pill's window is titled with it" bash -c "xdotool search --classname '^sample-seat\$' getwindowname | grep -qxF '$BRAND_DISPLAY_NAME'"
check "display-name set: the running pill shows it at once (inotify)" bash -c "$BIN display-name set '张三' >/dev/null; $(declare -f wait_for name_is); BIN=$BIN; wait_for 3 name_is 张三"
check "a refused name is refused and changes nothing" bash -c "! $BIN display-name set \$'a\\x07b' && [[ \$($BIN display-name get) == 张三 ]]"
# A fresh home: the settings folder is ~/.config/dictation; the session made only the
# speech endpoint's folder.
check "a fresh install keeps its settings in ~/.config/dictation, not ~/.config/inkwire" bash -c "[[ -f $HOME/.config/dictation/display-name && ! -e $HOME/.config/inkwire ]]"
printf '%040d\n' 0 >"$HOME/.config/dictation/display-name"
sleep 0.5
check "a refused file written by hand keeps the name in force" bash -c "$(declare -f name_is); BIN=$BIN; name_is 张三 && grep -q 'keeping the name in force' $HOME/.cache/sample-seat/sample-seat.log"
"$BIN" display-name set '张三' >/dev/null
"$BIN" ctl rename >/dev/null
check "rename opens the field" wait_for 3 renaming
xdotool type --delay 40 'Sam Sample'
xdotool key Return
check "typing replaces the selected name; Enter saves" wait_for 3 bash -c "$(declare -f name_is); BIN=$BIN; name_is 'Sam Sample' && [[ \$(cat $HOME/.config/dictation/display-name) == 'Sam Sample' ]]"
"$BIN" ctl rename >/dev/null; wait_for 3 renaming || true
xdotool type --delay 40 'nope'
xdotool key Escape
check "Esc cancels" bash -c "$(declare -f name_is); BIN=$BIN; ! $BIN --status | jq -e .renaming && name_is 'Sam Sample'"
"$BIN" ctl rename >/dev/null; wait_for 3 renaming || true
xdotool type --delay 40 'nope'
key double 56
check "a double tap during the edit cancels it and records" wait_for 3 state_is recording
check "  ... the name is unchanged and the keyboard is free" bash -c "$(declare -f name_is); BIN=$BIN; name_is 'Sam Sample' && ! $BIN --status | jq -e .renaming"
"$BIN" ctl cancel >/dev/null
wait_for 5 state_is idle || true
"$BIN" ctl rename >/dev/null; wait_for 3 renaming || true
xdotool key ctrl+a BackSpace Return
check "an empty name resets to the default and removes the file" wait_for 3 bash -c "$(declare -f name_is); BIN=$BIN; name_is '$BRAND_DISPLAY_NAME' && ! test -e $HOME/.config/dictation/display-name"
check "the log never holds the name" bash -c "! grep -q 'Sam Sample\|张三' $HOME/.cache/sample-seat/sample-seat.log"

echo "== cancel (item 473): the pill's control and the socket's verb, at every stage before the paste"
transcriptions() { grep -c '"path":"/audio/transcriptions"' "$W/srv/requests.jsonl" || true; }
recordings_left() { [[ -n $(find "$XDG_RUNTIME_DIR" -name 'rec-*.wav' -print -quit) ]]; }
target mousepad
n=$(wc -l <"$W/pasted.txt" 2>/dev/null || echo 0)
tx=$(transcriptions)
key double 56
wait_for 3 state_is recording || echo "  (the pill is not recording: $(state))"
speak; sleep 1.5
active=$(xdotool getactivewindow)
at=$("$BIN" --status | jq -r '.cancel_at // empty | "\(.[0]) \(.[1])"')
check "the recording pill shows the cancel control" test -n "$at"
# shellcheck disable=SC2086 # "x y"
xdotool mousemove $at click 1
check "a click on it cancels within 1 s" wait_for 1 state_is idle
check "  ... the focus stayed with the app" bash -c "[[ \$(xdotool getactivewindow) == $active ]]"
sleep 2
check "  ... nothing was uploaded" bash -c "[[ \$(grep -c '\"path\":\"/audio/transcriptions\"' $W/srv/requests.jsonl || true) == $tx ]]"
check "  ... nothing was pasted" bash -c "[[ \$(wc -l <$W/pasted.txt 2>/dev/null || echo 0) == $n ]]"
check "  ... no recording left behind" bash -c "$(declare -f recordings_left); XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR; ! recordings_left"
echo 4000 >"$W/srv/delay-transcribe"
dictate 56 56
check "transcribing (the fake holds its answer 4 s)" wait_for 5 state_is transcribing
"$BIN" ctl cancel >/dev/null
check "ctl cancel while transcribing: idle within 1 s" wait_for 1 state_is idle
check "  ... the fake saw the client close the request (the socket, not just the answer)" wait_for 3 grep -q '"client_aborted":"/audio/transcriptions"' "$W/srv/requests.jsonl"
sleep 5
check "  ... nothing was pasted after the fake would have answered" bash -c "[[ \$(wc -l <$W/pasted.txt 2>/dev/null || echo 0) == $n ]]"
check "  ... no recording left behind" bash -c "$(declare -f recordings_left); XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR; ! recordings_left"
rm -f "$W/srv/delay-transcribe"
echo 4000 >"$W/srv/delay-polish"
dictate 56 56
check "polishing (the fake holds the polish 4 s)" wait_for 15 state_is polishing
at=$("$BIN" --status | jq -r '.cancel_at // empty | "\(.[0]) \(.[1])"')
# shellcheck disable=SC2086 # "x y"
xdotool mousemove $at click 1
check "a click on the polishing pill's control: idle within 1 s" wait_for 1 state_is idle
check "  ... the fake saw the client close the polish request" wait_for 3 grep -q '"client_aborted":"/polish"' "$W/srv/requests.jsonl"
sleep 5
check "  ... nothing was pasted, not even the transcript" bash -c "[[ \$(wc -l <$W/pasted.txt 2>/dev/null || echo 0) == $n ]]"
rm -f "$W/srv/delay-polish"
check "the cancel is logged with its stage, the transcript never" bash -c "grep -q 'cancelled while transcribing' $HOME/.cache/sample-seat/sample-seat.log && ! grep -q '项目' $HOME/.cache/sample-seat/sample-seat.log"

echo "== keys"
check "--selftest" "$BIN" --selftest
"$BIN" --watch-keys --timeout 3 >"$W/watch.txt" &
watch=$!
sleep 1; key double 100
wait "$watch" || true
check "--watch-keys sees a double tap" grep -q 'DOUBLE TAP 右 Alt -> raw' "$W/watch.txt"

echo "== device profiles (item 474): the DJI receiver's button after the packages' hwdb remap"
# The receiver after /usr/lib/udev/hwdb.d/70-*-devices.hwdb: a USB device 2ca3:4011 whose Volume Up arrives as
# KEY_PROG1 (148; linux/test/hwdb-remap-vm.sh proves the remap itself). Every catalog profile is off by default: the
# receiver is not read and its prog1 does nothing until the one-line enable below; deleting the line turns it off again.
# This OrbStack machine opens one input node only: it makes /dev/input/event0 itself and refuses a node made by hand
# (measured 2026-12-11: mknod of event1, then open: EPERM). So the test keyboard goes for this section, the stand-in
# becomes event0, and the keyboard comes back after it.
echo quit >&"${KBD[1]}"
wait "$KBD_PID" 2>/dev/null || true
sleep 0.5
mkfifo "$W/mic.in"
"$KIT" keyboard --bus 3 --vendor 0x2ca3 --product 0x4011 --name "Wireless Mic Rx test" --keys 148 <"$W/mic.in" >"$W/mic.out" &
MIC_PID=$!
exec 7>"$W/mic.in"
wait_for 3 grep -q ready "$W/mic.out" || true
sleep 0.3
sudo chmod 666 /dev/input/event* 2>/dev/null || true
mic() { local n; n=$(grep -c '^done' "$W/mic.out" || true); echo "$*" >&7; wait_for 3 bash -c "[ \$(grep -c '^done' $W/mic.out) -gt $n ]" || true; }
"$BIN" ctl cancel >/dev/null 2>&1 || true
wait_for 12 state_is idle || true
check "off by default: the receiver is not read" bash -c "! $BIN --status | jq -e '.keyboards | index(\"Wireless Mic Rx test\")'"
mic tap 148
sleep 1
check "  ... and its button (prog1 after the remap) does nothing" state_is idle
printf 'device = [{ id = "dji-mic-mini-2s", enabled = true }]\n' >"$HOME/.config/dictation/devices.toml"
check "the one-line enable: the receiver is read (not as a keyboard)" wait_for 5 bash -c "$BIN --status | jq -e '.keyboards | index(\"Wireless Mic Rx test\")'"
target mousepad
before=$(wc -l <"$W/pasted.txt" 2>/dev/null || echo 0)
mic tap 148
check "one press of its button starts a dictation" wait_for 3 state_is recording
speak; sleep 2
mic tap 148
check "the next press stops it and the text is pasted" wait_for 15 pasted_lines $((before + 1))
check "the log names the device and the action" log_has "device 0x2CA3:0x4011: press -> toggle"
wait_for 12 state_is idle || true
rm -f "$HOME/.config/dictation/devices.toml"
check "the line deleted, off again: the device is closed" wait_for 5 bash -c "! $BIN --status | jq -e '.keyboards | index(\"Wireless Mic Rx test\")'"
mic tap 148
sleep 1
check "  ... and its button does nothing" state_is idle
# "quit" ends the stand-in (a closed fifo is no EOF while a background child, the paste target, still holds fd 7).
echo quit >&7
exec 7>&-
wait_for 3 bash -c "! kill -0 $MIC_PID" || kill "$MIC_PID" 2>/dev/null || true
wait "$MIC_PID" 2>/dev/null || true
sleep 0.5
start_keyboard

echo "== the names it prints (brand.toml), never a typed old one"
check "--version names the seat's command and the product, not inkwire" bash -c "$BIN --version | sed -n 1p | grep -E '^sample-seat [0-9]+\.[0-9]+\.[0-9]+ \(' && ! $BIN --version 2>&1 | grep -qi inkwire"
check "its spec is named by the command name" bash -c "$BIN spec | jq -e '.name == \"dictation (Linux)\"'"

echo "== a server too old"
"$BIN" --quit; wait "$PILL_PID" || true
echo 1 >"$W/srv/api"
check "--version refuses api 1" bash -c "! $BIN --version"
start_pill
check "the pill refuses api 1 and ignores double taps" wait_for 5 bash -c "$BIN --status | jq -e '.state == \"refused\"'"
key double 56
check "still refused after a double tap" bash -c "$BIN --status | jq -e '.state == \"refused\"'"
check "the pill exits by itself 20 s later" wait_for 25 bash -c "! kill -0 $PILL_PID"
rm "$W/srv/api"

echo "== ChatGPT engine: sign-in into GNOME Keyring"
export DICTATION_AUTH_ISSUER="http://127.0.0.1:$PORT" DICTATION_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" DICTATION_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe"
printf 'engine = "chatgpt"\n' >>"$HOME/.config/dictation-stt/client.toml"
check "gpt-dictate login (browser, PKCE) signs in" bash -c "$BIN gpt-dictate login --expect-email sam@example.com --wait-seconds 20 | jq -e '.ok and .email == \"sam@example.com\"'"
check "the sign-in is in the Secret Service, not a file" bash -c "secret-tool lookup application com.vanjobber.dictation item auth | jq -e .tokens.refresh_token && ! test -e $HOME/.local/share/dictation/chatgpt/auth.json"
check "transcribe uses the account" bash -c "$BIN transcribe $W/speech.wav | jq -e '.text == \"hello from the fake ChatGPT\"'"
echo "== ChatGPT engine in proxy mode: the proxy's key, no sign-in, never a fall back"
printf '  proxy-key-0123456789abcdef\n' >"$W/proxy-key"; chmod 600 "$W/proxy-key"
PX="DICTATION_GPT_PROXY_URL=http://127.0.0.1:$PORT/proxy/transcribe DICTATION_GPT_PROXY_KEY_FILE=$W/proxy-key"
proxied() { grep -c '"path":"/proxy/transcribe"' "$W/srv/requests.jsonl" || true; }
n_px=$(proxied); n_tok=$(grep -c '"path":"/oauth/token"' "$W/srv/requests.jsonl" || true)
check "transcribe goes to the proxy with its key" bash -c "env $PX $BIN transcribe $W/speech.wav | jq -e '.text == \"hello from the proxy\"'"
check "  one request to the proxy, no refresh" bash -c "[[ \$(grep -c '\"path\":\"/proxy/transcribe\"' $W/srv/requests.jsonl) == $((n_px + 1)) && \$(grep -c '\"path\":\"/oauth/token\"' $W/srv/requests.jsonl || true) == $n_tok ]]"
check "  gpt-dictate status: proxy on, no sign-in read" bash -c "env $PX $BIN gpt-dictate status | jq -e '.proxy.mode == \"on\" and .proxy.key_ok and .signed_in == false'"
check "  the version line names the proxy" bash -c "env $PX $BIN --version | grep -q 'engine: transcription proxy http://127.0.0.1:$PORT/proxy/transcribe'"
printf 'wrong\n' >"$W/wrong-key"; chmod 600 "$W/wrong-key"
check "  a refused key is a plain error naming the proxy" bash -c "! env DICTATION_GPT_PROXY_URL=http://127.0.0.1:$PORT/proxy/transcribe DICTATION_GPT_PROXY_KEY_FILE=$W/wrong-key $BIN transcribe $W/speech.wav 2>&1 | grep -q 'hello' && env DICTATION_GPT_PROXY_URL=http://127.0.0.1:$PORT/proxy/transcribe DICTATION_GPT_PROXY_KEY_FILE=$W/wrong-key $BIN transcribe $W/speech.wav 2>&1 | grep -q 'proxy/transcribe answered HTTP 401'"
n_px=$(proxied)
check "  only the URL set: a configuration error, nothing sent, not the account" bash -c "! env DICTATION_GPT_PROXY_URL=http://127.0.0.1:$PORT/proxy/transcribe $BIN transcribe $W/speech.wav >$W/half.out 2>&1; ! grep -q 'hello from the fake ChatGPT' $W/half.out && grep -q DICTATION_GPT_PROXY_KEY_FILE $W/half.out && [[ \$(grep -c '\"path\":\"/proxy/transcribe\"' $W/srv/requests.jsonl) == $n_px ]]"
check "  gpt-dictate status exits 78 when half set" bash -c "env DICTATION_GPT_PROXY_URL=http://127.0.0.1:$PORT/proxy/transcribe $BIN gpt-dictate status >/dev/null; [[ \$? == 78 ]]"
chmod 644 "$W/proxy-key"
check "  a key file others may read is refused" bash -c "env $PX $BIN transcribe $W/speech.wav 2>&1 | grep -q 'mode 0644'"
chmod 600 "$W/proxy-key"
start_pill
target mousepad
dictate 56 56
check "the chosen template survived the restart" bash -c "$BIN --status | jq -e '.template == \"bullets\"'"
check "a dictation on the ChatGPT engine is typed raw" wait_for 15 pasted_has $'ctrl+v\thello from the fake ChatGPT'
echo "== a key-term panel opened while recording (item 644)"
panel_up() { [[ -n $(xdotool search --classname '^keyterm-panel$' 2>/dev/null) ]]; }
n_pasted=$(grep -c . "$W/pasted.txt" 2>/dev/null || echo 0)
key double 56
wait_for 3 state_is recording || echo "  (the pill is not recording: $(state))"
focus_before=$(xdotool getwindowfocus 2>/dev/null || echo none)
check "the menu's key terms open the panel while recording" bash -c "[[ \$($BIN ctl keyterms) == ok ]]"
check "  a window of its own" wait_for 5 panel_up
check "  the recording goes on" state_is recording
check "  the window being dictated into keeps the focus" bash -c "[[ \$(xdotool getwindowfocus 2>/dev/null || echo none) == $focus_before ]]"
speak
sleep 2
key double 56
check "the end of the speech: the text is still typed into that window" wait_for 15 bash -c "[[ \$(grep -c . $W/pasted.txt) -gt $n_pasted ]]"
# Gone before the delivery: its exit reaped before the paste ("closed", when the end of the speech closed it and it
# was gone before the transcript came back) or waited for by the delivery ("gone before the delivery"). Until item 669
# only the second was accepted, and a run where the helper exited first (6.20.3, once) failed with the paste
# right. Read from the panel's last open line, across a rotation of the log: one of the two lines, and no "pasted" line
# before it. The paste's own line may not be written yet (it follows the paste the check above saw), so it is not waited for.
panel_gone_first() {
  awk '/\[keyterm-panel\] open \(pid/ { gone = 0; early = 0 }
       !gone && /pasted [0-9]+ chars/ { early = 1 }
       !gone && !early && /\[keyterm-panel\] (gone before the delivery|closed)/ { gone = 1 }
       END { exit !(gone && !early) }' $(ls "$HOME/.cache/sample-seat/sample-seat.log.1" 2>/dev/null) "$HOME/.cache/sample-seat/sample-seat.log"
}
check "  the panel was gone before the delivery" panel_gone_first
check "  and is closed" bash -c "! [[ -n \$(xdotool search --classname '^keyterm-panel\$' 2>/dev/null) ]]"
"$BIN" --quit; wait "$PILL_PID" || true

echo "== ChatGPT engine without a keyring: the 0600 file"
pkill -u "$(id -u)" -f "gnome-keyring-daemon" || true
sleep 1
secret_dir=$HOME/.local/share/dictation/chatgpt
check "login without a keyring saves the file" bash -c "$BIN gpt-dictate login --wait-seconds 20 | jq -e .ok"
check "the file is mode 0600" bash -c "[[ \$(stat -c %a $secret_dir/auth.json) == 600 ]]"
check "the fallback is logged" log_has "the ChatGPT sign-in is kept in the 0600 file"

echo
echo "passed $pass, failed $fail"
((fail == 0))

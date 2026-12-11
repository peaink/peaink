#!/usr/bin/env bash
# session.sh -- a throwaway desktop session for the Linux build's tests, inside a scratch Linux
# machine (never a person's seat): a private HOME and XDG_RUNTIME_DIR, a D-Bus session bus,
# Xvfb with xfwm4 (the window manager of the first Linux seat), PipeWire + WirePlumber with a null sink whose
# monitor stands in for the microphone, and the fake speech endpoint / ChatGPT (testkit serve).
#
# Source it: `source session.sh; start_session [--keyring]; ...; stop_session`.
# SESSION_XAUTH=gdm: the display wants a cookie, kept where GDM keeps it (start_session says how).
# Needs: Xvfb xfwm4 pipewire wireplumber pw-cli pw-play xclip dbus-daemon, testkit at $KIT,
# writable /dev/uinput (the caller makes it so in the scratch machine).
# SHELL-SAFETY-OK: helpers sourced by the test scripts; each step checks its own result.
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/../../tool/lib/env.sh" # DICTATION_*, VANSPEAK_* or INKWIRE_*: any of the names (tool/lib/env.sh)

KIT=${KIT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/target/${DICTATION_PROFILE:-fast}/examples/testkit}
PORT=${PORT:-47999}

wait_for() { # wait_for SECONDS COMMAND... : poll until the command succeeds
  local end=$((SECONDS + $1)); shift
  until "$@" >/dev/null 2>&1; do
    ((SECONDS < end)) || return 1
    sleep 0.1
  done
}

start_session() {
  W=$(mktemp -d /tmp/inkwire-e2e.XXXXXX)
  export REAL_HOME=$HOME HOME=$W/home XDG_RUNTIME_DIR=$W/run DISPLAY=:${DISPLAY_NUM:-97}
  mkdir -p "$HOME/.config/dictation-stt" "$W/srv" "$W/bin" "$XDG_RUNTIME_DIR"
  chmod 700 "$XDG_RUNTIME_DIR"
  PIDS=()
  dbus-daemon --session --address="unix:path=$XDG_RUNTIME_DIR/bus" --nofork --nopidfile >/dev/null 2>&1 &
  PIDS+=($!)
  export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
  wait_for 5 test -S "$XDG_RUNTIME_DIR/bus"
  if [[ ${1:-} == --keyring ]]; then
    # GNOME Keyring's Secret Service, its login keyring unlocked with a throwaway password.
    echo -n test-password | gnome-keyring-daemon --unlock --components=secrets --daemonize >/dev/null
    wait_for 5 busctl --user status org.freedesktop.secrets
  fi
  local xauth_args=()
  if [[ ${SESSION_XAUTH:-} == gdm ]]; then
    # A display that wants a cookie, as GDM sets one up: the server's cookie in the session's
    # runtime folder (GDM: /run/user/<uid>/gdm/Xauthority), XAUTHORITY naming it for every
    # session program, and the account itself granted (si:localuser), as gdm-x-session does.
    # -noreset as GDM's Xorg: a server that resets when its last client leaves (here, xhost
    # itself) forgets the grant.
    mkdir -p "$XDG_RUNTIME_DIR/gdm"
    export XAUTHORITY=$XDG_RUNTIME_DIR/gdm/Xauthority
    : >"$XAUTHORITY"
    xauth -q -f "$XAUTHORITY" add "$DISPLAY" MIT-MAGIC-COOKIE-1 "$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')"
    chmod 600 "$XAUTHORITY"
    xauth_args=(-auth "$XAUTHORITY" -noreset)
  fi
  Xvfb "$DISPLAY" -screen 0 1280x800x24 -nolisten tcp "${xauth_args[@]}" >/dev/null 2>&1 &
  PIDS+=($!)
  wait_for 10 xdpyinfo
  [[ ${SESSION_XAUTH:-} == gdm ]] && xhost "+si:localuser:$(id -un)" >/dev/null
  xfwm4 --sm-client-disable --compositor=off >/dev/null 2>&1 &
  PIDS+=($!)
  # xfwm4 is up once it names itself on the root window (it takes seconds under emulation).
  wait_for 60 sh -c 'xprop -root _NET_SUPPORTING_WM_CHECK | grep -q "window id"' || echo "warning: xfwm4 did not start" >&2
  pipewire >/dev/null 2>&1 &
  PIDS+=($!)
  wait_for 10 test -S "$XDG_RUNTIME_DIR/pipewire-0"
  wireplumber >/dev/null 2>&1 &
  PIDS+=($!)
  sleep 1
  pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=test-sink node.description="Test sink" media.class=Audio/Sink object.linger=true audio.position=[MONO] }' >/dev/null
  wait_for 10 sh -c 'pw-cli ls Node | grep -q test-sink'
  echo test-key >"$W/srv/key"
  "$KIT" serve --port "$PORT" --log "$W/srv/requests.jsonl" 2>/dev/null &
  PIDS+=($!)
  wait_for 5 bash -c "exec 3<>/dev/tcp/127.0.0.1/$PORT"
  echo "http://127.0.0.1:$PORT" >"$HOME/.config/dictation-stt/base-url"
  echo test-key >"$HOME/.config/dictation-stt/key"
  "$KIT" tone --out "$W/speech.wav" --seconds 3 --db -20
  # shellcheck disable=SC2016 # the script's own $1
  # A "browser" that follows the sign-in page's redirect back to the loopback listener.
  printf '#!/bin/sh\ncurl -s -L -o /dev/null "$1"\n' >"$W/bin/xdg-open"
  chmod +x "$W/bin/xdg-open"
  export PATH="$W/bin:$PATH"
}

stop_session() {
  [[ -n ${KBD_PID:-} ]] && { { echo quit >&"${KBD[1]}"; } 2>/dev/null || true; wait "$KBD_PID" 2>/dev/null || true; }
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  pkill -u "$(id -u)" -f "gnome-keyring-daemon --unlock" 2>/dev/null || true
  wait 2>/dev/null || true
  HOME=$REAL_HOME
  rm -rf "$W"
}

# A uinput keyboard as a coprocess: `key double 56` sends a double tap of Left Alt.
start_keyboard() {
  coproc KBD { "$KIT" keyboard; }
  read -r _ <&"${KBD[0]}"
  # No udev in the scratch machine: give the new node the access udev would.
  sleep 0.3
  sudo chmod 666 /dev/input/event* 2>/dev/null || true
}

key() { echo "$*" >&"${KBD[1]}"; read -r _ <&"${KBD[0]}"; }

# Play the test speech into the null sink while a recording runs (its monitor is the "mic").
speak() { pw-play --target test-sink "$W/speech.wav" >/dev/null 2>&1 & }

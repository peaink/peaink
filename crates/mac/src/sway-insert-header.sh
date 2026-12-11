# inkwire snippet insert v@VERSION@ -- generated; no payload in argv
set -uo pipefail
exec 3<&0 </dev/null
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}" WAYLAND_DISPLAY="${WAYLAND_DISPLAY:-wayland-1}"
# The LIVE sway's socket: a crashed sway leaves a stale sway-ipc.* behind,
# and readdir order would happily pick it.
swaypid=$(pgrep -x -u "$(id -u)" -o sway 2>/dev/null)
SWAYSOCK="$XDG_RUNTIME_DIR/sway-ipc.$(id -u).$swaypid.sock"; export SWAYSOCK
NTEXT=@NTEXT@
ERASE=@ERASE@
TIER_OVERRIDE='@TIER@'
CHECK_SCREEN=@CHECK@
TM=(tmux @TMUXARGS@)
MIME='text/plain;charset=utf-8'
buf="tl-$$"
say() { printf '%s\n' "$*"; }
cleanup() { "${TM[@]}" delete-buffer -b "$buf" >/dev/null 2>&1; return 0; }
trap cleanup EXIT
fail() { say "abort:step:$2"; exit "$1"; }
for c in swaymsg jq tmux wtype wl-copy wl-paste ps pgrep; do
  command -v "$c" >/dev/null 2>&1 || { say "abort:missing:$c"; exit 12; }
done
# (No socket pre-check: an unreachable sway makes get_tree fail below,
# which refuses with abort:no-focused-window before anything is typed.)
if [ "$CHECK_SCREEN" = 1 ]; then
  state=unknown
  read -r state _ 2>/dev/null < "$XDG_RUNTIME_DIR/waynergy-screen-state" || true
  [ "$state" = remote ] || { say "abort:screen-state:$state"; exit 10; }
fi
T=()
i=0
while [ "$i" -lt "$NTEXT" ]; do
  IFS= read -r -d '' x <&3 || { say "abort:payload"; exit 14; }
  T+=("$x"); i=$((i+1))
done
exec 3<&-
focus=$(swaymsg -t get_tree 2>/dev/null | jq -r '[..|objects|select(.focused==true and (.type=="con" or .type=="floating_con"))][0] | "\(.pid // 0) \(.app_id // .window_properties.class // "-")"' 2>/dev/null) || focus=""
fpid=${focus%% *}; fapp=${focus#* }
case "$fpid" in ''|*[!0-9]*|0) say "abort:no-focused-window"; exit 11;; esac
is_term() { case "$fapp" in foot|footclient|Alacritty|com.mitchellh.ghostty|kitty) return 0;; *) return 1;; esac; }
# Terminals whose ONE process owns many windows/tabs: the focused pid cannot
# say which window a tmux client lives in, so they never get the tmux tier.
multi_window() { case "$fapp" in footclient|com.mitchellh.ghostty|kitty) return 0;; *) return 1;; esac; }
pane=""; hits=0
if ! multi_window; then
  while read -r cpid ctty; do
    p=$cpid; n=0
    while [ -n "$p" ] && [ "$p" -gt 1 ] 2>/dev/null && [ "$n" -lt 8 ]; do
      if [ "$p" = "$fpid" ]; then
        hits=$((hits+1)); pane=$("${TM[@]}" display-message -c "$ctty" -p '#{pane_id}' 2>/dev/null); break
      fi
      # A DIFFERENT terminal emulator on the way up means this client lives
      # in another window (e.g. a foot spawned from the focused one).
      case "$(ps -o comm= -p "$p" 2>/dev/null)" in foot|footclient|alacritty|ghostty|kitty) break ;; esac
      p=$(ps -o ppid= -p "$p" 2>/dev/null | tr -d ' '); n=$((n+1))
    done
  done < <("${TM[@]}" list-clients -F '#{client_pid} #{client_tty}' 2>/dev/null)
fi
if [ "$hits" -eq 1 ] && [ -n "$pane" ]; then tier=tmux
elif is_term; then tier=primary
else tier=clip; fi
[ -n "$TIER_OVERRIDE" ] && tier=$TIER_OVERRIDE
if [ "$tier" = tmux ] && [ -z "$pane" ]; then say "abort:tmux-tier-without-pane"; exit 13; fi
say "tier:$tier app:$fapp tmuxclients:$hits"
# Current selection as exact bytes (callers append a sentinel so command
# substitution cannot strip trailing newlines). Exit status is wl-paste's:
# non-zero when nothing textual is offered.
textsel() { wl-paste -n -t text "$@" 2>/dev/null; }
# wl-copy forks a resident daemon: detach it from the ssh session's fds,
# or ssh never sees EOF and the delivery hangs to the timeout.
setsel() { wl-copy --type "$MIME" "$@" >/dev/null 2>&1; }
do_paste() {
  local rc=0 old had
  case "$tier" in
    tmux)
      printf '%s' "$1" | "${TM[@]}" load-buffer -b "$buf" - && "${TM[@]}" paste-buffer -p -d -b "$buf" -t "$pane" ;;
    primary)
      printf '%s' "$1" | setsel --primary || return 1
      sleep 0.08
      wtype -M shift -k Insert -m shift || rc=1
      sleep 0.5
      # Clear only if the selection is still ours: never clobber one the
      # operator made in the meantime. Runs even when the chord failed.
      if [ "$(textsel --primary; printf x)" = "$1x" ]; then wl-copy --primary --clear >/dev/null 2>&1; fi
      return "$rc" ;;
    clip)
      old=$(textsel; r=$?; printf x; exit "$r"); had=$?; old=${old%x}
      # Something is offered but none of it is text (an image, a file
      # list): restoring would be impossible, so refuse instead of
      # destroying it.
      if [ "$had" -ne 0 ] && [ -n "$(wl-paste --list-types 2>/dev/null)" ]; then
        say "abort:clip-non-text"; return 1
      fi
      printf '%s' "$1" | setsel || return 1
      sleep 0.08
      if is_term; then wtype -M ctrl -M shift -k v -m shift -m ctrl || rc=1
      else wtype -M ctrl -k v -m ctrl || rc=1; fi
      sleep 1.0
      # Compare-then-restore: restore only while the clipboard still holds
      # OUR payload, so a newer copy by the operator is never overwritten.
      if [ "$(textsel; printf x)" = "$1x" ]; then
        if [ "$had" -eq 0 ]; then printf '%s' "$old" | setsel; else wl-copy --clear >/dev/null 2>&1; fi
      fi
      return "$rc" ;;
    *) return 1 ;;
  esac
}
do_type() {
  # tmux: a NON-bracketed paste-buffer is keystroke-equivalent and keeps
  # the text out of argv (send-keys -l would expose it in ps).
  if [ "$tier" = tmux ]; then
    printf '%s' "$1" | "${TM[@]}" load-buffer -b "$buf" - && "${TM[@]}" paste-buffer -d -b "$buf" -t "$pane"
  else printf '%s' "$1" | wtype -; fi
}
do_key() {  # $1 keysym  $2 tmux name  $3 shift(0/1)  $4 count
  local a=() k=0
  if [ "$tier" = tmux ]; then
    if [ "$3" = 1 ] && [ "$1" = Return ]; then
      # A newline inside a bracketed paste inserts without submitting,
      # which Shift+Return cannot do through tmux with extended-keys off.
      while [ "$k" -lt "$4" ]; do
        printf '\n' | "${TM[@]}" load-buffer -b "$buf" - && "${TM[@]}" paste-buffer -p -r -d -b "$buf" -t "$pane" || return 1
        k=$((k+1))
      done
    else "${TM[@]}" send-keys -t "$pane" -N "$4" "$2"; fi
  else
    [ "$3" = 1 ] && a+=(-M shift)
    while [ "$k" -lt "$4" ]; do a+=(-k "$1"); k=$((k+1)); done
    [ "$3" = 1 ] && a+=(-m shift)
    wtype "${a[@]}"
  fi
}
if [ "$ERASE" -gt 0 ]; then do_key BackSpace BSpace 0 "$ERASE" || fail 20 erase; fi

#!/usr/bin/env bash
# verify.sh -- one check per step of the GNOME install guide; each prints `ok …` or `FAIL …: why` lines and
# exits 0 only when every line of that step is ok. Read only, except `key` and `dictation`, which wait for the
# person and cancel the test recording `key` starts. Installed as ~/.local/share/<name>/verify.sh.
#
#   verify.sh install            the program, the user service, the D-Bus activation file, the extension
#                                files and its place in org.gnome.shell enabled-extensions (works before
#                                the log out)
#   verify.sh extension          after the log out and in: GNOME Shell runs the extension (State ACTIVE),
#                                the journal has no error from it this boot, the daemon answers on D-Bus
#   verify.sh key [SECONDS]      press the Copilot key within SECONDS (30): the daemon logs the tap,
#                                starts recording, and the Activities overview did not open; the test
#                                recording is cancelled (nothing is sent)
#   verify.sh signin             a ChatGPT sign-in is held, in GNOME Keyring (`<name> gpt-dictate status`)
#   verify.sh dictation [SECONDS] dictate once within SECONDS (120): the extension pasted it (the daemon
#                                logs `pasted job N: ok`), and how long the transcription took
#   verify.sh footprint [IDLE_S] the daemon idle for IDLE_S seconds (120) after SETTLE_S (10): memory, CPU and wakeups
#                                (context switches over every thread); gnome-shell's memory beside it.
#                                One JSON line too. Passes when the idle daemon woke no more than
#                                MAX_IDLE_CTXSW times (default 10) and used no CPU tick.
#   verify.sh all                install, extension and signin: the unattended proof (an unattended deploy)
#
# Exit: 0 every line ok, 1 a FAIL, 64 usage. Names from brand.sh (brand.toml [identity]).
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -f $here/brand.sh ]]; then
  # shellcheck source=../../tool/lib/brand.sh
  . "$here/brand.sh"
else
  # shellcheck source=../../tool/lib/brand.sh
  . "$here/../../tool/lib/brand.sh"
fi
name=$IDENTITY_NAME bus=$IDENTITY_RDNS uuid=$IDENTITY_GNOME_UUID
data=${XDG_DATA_HOME:-$HOME/.local/share}
bin=$HOME/.local/bin/$name
ext=$data/gnome-shell/extensions/$uuid
# The daemon's log (crates/inkwire/src/linux/paths.rs, under the default seat name): timings and sizes, never the text.
log=$HOME/.cache/$name/$name.log
fails=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; fails=$((fails + 1)); }
check() { local what=$1; shift; if "$@" >/dev/null 2>&1; then ok "$what"; else bad "$what"; fi; }
has_owner() { [[ $(busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus NameHasOwner s "$1" 2>/dev/null) == "b true" ]]; }
log_size() { stat -c %s "$log" 2>/dev/null || echo 0; }
log_since() { tail -c +"$(($1 + 1))" "$log" 2>/dev/null || true; }
# wait_log OFFSET SECONDS PATTERN: the first log line after OFFSET matching PATTERN (grep -E), within SECONDS.
wait_log() {
  local end=$((SECONDS + $2)) line
  while ((SECONDS < end)); do
    line=$(log_since "$1")
    line=$(grep -E "$3" <<<"$line" | awk 'NR == 1' || true)
    [[ -n $line ]] && { printf '%s\n' "$line"; return 0; }
    sleep 0.25
  done
  return 1
}

step_install() {
  if [[ -x $bin ]] && v=$("$bin" version 2>/dev/null); then ok "program $bin ($v)"; else bad "program $bin: missing or does not run"; fi
  check "user service $name.service is loaded" bash -c "[[ \$(systemctl --user show -p LoadState --value $name.service) == loaded ]]"
  if busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ListActivatableNames 2>/dev/null | grep -qF "\"$bus\""; then ok "D-Bus can start $bus"; else bad "D-Bus cannot start $bus (no $data/dbus-1/services/$bus.service, or the bus did not reload)"; fi
  if [[ -f $ext/metadata.json ]] && grep -qF "\"uuid\": \"$uuid\"" "$ext/metadata.json"; then ok "extension files in $ext"; else bad "extension files: $ext/metadata.json missing or another uuid"; fi
  check "the extension's settings schema is compiled" test -f "$ext/schemas/gschemas.compiled"
  if gsettings get org.gnome.shell enabled-extensions | grep -qF "'$uuid'"; then ok "enabled for the next login (org.gnome.shell enabled-extensions)"; else bad "$uuid is not in org.gnome.shell enabled-extensions"; fi
  check "user extensions are allowed (disable-user-extensions false)" bash -c "[[ \$(gsettings get org.gnome.shell disable-user-extensions) == false ]]"
  local major wanted
  major=$(gnome-shell --version 2>/dev/null | sed -n 's/^GNOME Shell \([0-9]*\).*/\1/p')
  wanted=$(grep -o '"shell-version": *\[[^]]*\]' "$ext/metadata.json" 2>/dev/null || true)
  if [[ -n $major && $wanted == *"\"$major\""* ]]; then ok "written for this GNOME Shell ($major)"; else bad "GNOME Shell '$major' is not in the extension's $wanted"; fi
}

step_extension() {
  local info state
  info=$(gnome-extensions info "$uuid" 2>&1 || true)
  state=$(sed -n 's/^ *State: *//p' <<<"$info")
  if [[ $state == ACTIVE ]]; then ok "GNOME Shell runs the extension (State: ACTIVE)"; else bad "extension not active: ${info//$'\n'/ | } (after installing, log out and in once)"; fi
  # Errors the Shell logged about the extension since this boot (a GJS exception names the extension's file).
  local errs
  errs=$(journalctl --user -b -o cat --no-pager 2>/dev/null | grep -F "$uuid" | grep -iE 'error|exception|failed' | tail -3 || true)
  if [[ -z $errs ]]; then ok "no error from the extension in this boot's journal"; else bad "the journal has errors from the extension: ${errs//$'\n'/ | }"; fi
  # The extension's proxy starts the daemon by D-Bus activation when it is enabled.
  if has_owner "$bus"; then ok "the daemon answers on D-Bus ($bus)"; else bad "nobody owns $bus (systemctl --user status $name.service)"; fi
  check "the daemon's user service is active" systemctl --user is-active --quiet "$name.service"
}

step_key() {
  local wait=${1:-30} off line
  has_owner "$bus" || { bad "the daemon is not running (verify.sh extension first)"; return; }
  [[ $("$bin" --status 2>/dev/null | jq -r .state) == idle ]] || "$bin" ctl cancel >/dev/null 2>&1 || true
  local before overview
  before=$(busctl --user get-property org.gnome.Shell /org/gnome/Shell org.gnome.Shell OverviewActive 2>&1 || true)
  off=$(log_size)
  printf 'press the Copilot key now (waiting %s s)\n' "$wait"
  if line=$(wait_log "$off" "$wait" 'tap (polished|raw) from GNOME'); then ok "the key reached the daemon: ${line#* * }"; else bad "no key press reached the daemon in $wait s"; return; fi
  if [[ $("$bin" --status | jq -r .state) == recording ]]; then ok "it started a recording"; else bad "the daemon is $("$bin" --status | jq -r .state), not recording"; fi
  # The Super key alone opens the Activities overview; the Copilot key holds Super too, so the press must leave
  # it as it was. Compared with before the press: the overview may have been open already.
  overview=$(busctl --user get-property org.gnome.Shell /org/gnome/Shell org.gnome.Shell OverviewActive 2>&1 || true)
  if [[ $before == "b false" && $overview == "b false" ]]; then ok "the Activities overview stayed closed"
  elif [[ $before == "b true" ]]; then bad "the Activities overview was open before the press: close it (Esc) and run this step again"
  else bad "the key press opened the Activities overview ($overview): the Super key acted too"; fi
  if "$bin" ctl cancel >/dev/null 2>&1; then ok "the test recording was cancelled (nothing sent)"; else bad "could not cancel the test recording"; fi
}

step_signin() {
  local out rc=0
  out=$("$bin" gpt-dictate status 2>/dev/null) || rc=$?
  if ((rc == 0)); then ok "signed in to ChatGPT as $(jq -r .account <<<"$out"), until $(jq -r .expires <<<"$out")"; else bad "not signed in ($bin gpt-dictate login)"; return; fi
  if [[ $(jq -r .store <<<"$out") == *"Secret Service"* ]]; then ok "kept in GNOME Keyring"; else bad "kept in $(jq -r .store <<<"$out"), not the keyring"; fi
  if [[ $(jq -r .engine <<<"$out") == chatgpt ]]; then ok "the engine is the person's ChatGPT account"; else bad "the engine is $(jq -r .engine <<<"$out")"; fi
}

step_dictation() {
  local wait=${1:-120} off line t
  off=$(log_size)
  printf 'dictate once now: press the Copilot key, speak, press it again (waiting %s s)\n' "$wait"
  if line=$(wait_log "$off" "$wait" 'the Shell extension pasted job [0-9]+: '); then
    if [[ $line == *": ok" ]]; then ok "the extension pasted the dictation"; else bad "the paste failed: ${line#*: }"; fi
  else
    bad "no dictation finished in $wait s: $(log_since "$off" | tail -2 | tr '\n' ' ')"
    return
  fi
  t=$(log_since "$off" | grep -oE 'transcri[a-z]* [^:]*: [0-9.]+s' | tail -1 || true)
  [[ -n $t ]] && ok "timing: $t"
  return 0
}

# One line per thread: its id and its voluntary + involuntary context switches. A total over threads is not
# enough: a thread that exits takes its count with it, and the total went negative (-1 on 2026-12-01).
per_thread() { local t; for t in /proc/"$1"/task/*; do printf '%s %s %s\n' "${t##*/}" "$(awk '/ctxt_switches/ {s += $2} END {print s + 0}' "$t/status" 2>/dev/null)" "$(tr -c '[:alnum:]:._-' _ <"$t/comm")"; done; }
# wakeups BEFORE AFTER -> "<switches of the threads alive at the end, new ones counted from 0> <threads that exited>
# <their names, or ->";
# an exited thread woke at least once to exit, so the caller counts each as one.
wakeups() { awk 'NR == FNR {b[$1] = $2; n[$1] = $3; next} {s += $2 - ($1 in b ? b[$1] : 0); seen[$1] = 1} END {x = 0; names = ""; for (t in b) if (!(t in seen)) {x++; names = names (names == "" ? "" : ",") n[t]} print s + 0, x, (names == "" ? "-" : names)}' "$1" "$2"; }
ticks() { awk '{print $14 + $15}' /proc/"$1"/stat; }
kb() { awk -v k="$2:" '$1 == k {print $2}' /proc/"$1"/status; }

step_footprint() {
  local idle=${1:-120} pid shell c0 s0 c1 s1 max=${MAX_IDLE_CTXSW:-10}
  pid=$(systemctl --user show -p MainPID --value "$name.service")
  [[ -n $pid && $pid != 0 ]] || { bad "the daemon is not running"; return; }
  shell=$(pgrep -u "$(id -u)" -x gnome-shell | head -1 || true)
  printf 'measuring the idle daemon (pid %s) for %s s after %s s to settle; do not dictate\n' "$pid" "$idle" "${SETTLE_S:-10}"
  # Settle first: a worker started just before would otherwise exit inside the
  # window and count (1 wakeup, 1 tick, 2026-12-01: zbus 5's blocking-pool thread, 500 ms; gone since 2026-12-02).
  sleep "${SETTLE_S:-10}"
  local before after sw gone gone_names
  before=$(mktemp) after=$(mktemp)
  c0=$(ticks "$pid"); per_thread "$pid" >"$before"
  sleep "$idle"
  c1=$(ticks "$pid"); per_thread "$pid" >"$after"
  read -r sw gone gone_names < <(wakeups "$before" "$after")
  rm -f "$before" "$after"
  s0=0 s1=$((sw + gone))
  local rss hwm srss
  rss=$(kb "$pid" VmRSS) hwm=$(kb "$pid" VmHWM) srss=0
  if [[ -n $shell ]]; then srss=$(kb "$shell" VmRSS); fi
  printf '{"daemon_pid":%s,"idle_s":%s,"idle_cpu_ticks":%s,"idle_ctxsw":%s,"threads_exited":%s,"exited_names":"%s","rss_kb":%s,"hwm_kb":%s,"threads":%s,"gnome_shell_rss_kb":%s}\n' \
    "$pid" "$idle" "$((c1 - c0))" "$((s1 - s0))" "$gone" "$gone_names" "$rss" "$hwm" "$(kb "$pid" Threads)" "$srss"
  if ((s1 - s0 <= max)); then ok "idle wakeups: $((s1 - s0)) in $idle s (at most $max)"; else bad "idle wakeups: $((s1 - s0)) in $idle s (more than $max)"; fi
  if ((c1 - c0 == 0)); then ok "idle CPU: 0 ticks"; else bad "idle CPU: $((c1 - c0)) ticks in $idle s"; fi
  ok "memory: $((rss / 1024)) MB now, $((hwm / 1024)) MB at its peak; gnome-shell $((srss / 1024)) MB"
}

case "${1:-}" in
  install) step_install ;;
  extension) step_extension ;;
  key) step_key "${2:-30}" ;;
  signin) step_signin ;;
  dictation) step_dictation "${2:-120}" ;;
  footprint) step_footprint "${2:-120}" ;;
  all) step_install; step_extension; step_signin ;;
  *) echo "usage: verify.sh install|extension|key [S]|signin|dictation [S]|footprint [IDLE_S]|all" >&2; exit 64 ;;
esac
((fails == 0))

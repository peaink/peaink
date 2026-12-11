# shellcheck shell=bash
# shellcheck disable=SC2034  # LKG_IDLE_MIN, IDLE and the rest are read by the scripts that source this
# live-keys-gate.sh -- when a test may post real key chords at HID on this Mac, and when it must stop.
#
# Sourced, not executed. Used by tool/test-hotkeys.sh (its 10 HID-press checks) and the live-validation harness
# (the person's idle clock). Unit-tested by tool/test-live-keys-gate.sh.
#
# THE RULE (owner, 2026-11-29, the same one validate-live has kept since it was written): a posted chord lands
# wherever the person is typing if anything goes wrong, so a test posts keys only when
#   1. the screen is unlocked (a locked Mac also delivers no posted chord to a registered hotkey);
#   2. the person has been idle at least LKG_IDLE_MIN seconds (600, DICTATION_TEST_IDLE_MIN overrides; HIDIdleTime);
#   3. the posting process may post events and read windows (Accessibility, inherited from the terminal);
#   4. a throwaway window the test owns is the frontmost app's focused window, checked before every press;
#   5. no other live-key test is running on this Mac (lkg_lock, below), held for the test's whole life;
# and it stops at the first sign of the person: HIDIdleTime shorter than the time since the test's own last post
# (lkg_real_input), which means a key or the mouse moved since.
#
# THE PERSON'S IDLE CLOCK ACROSS HARNESSES. A post at HID resets HIDIdleTime like a finger does, so right after one
# harness has posted, HIDIdleTime alone would call the person active for the next 10 minutes. The state file
# (validate-live.idle-state in LKG_DIR, below, "<when the person last touched the Mac> <the last harness post>",
# epoch seconds) keeps the person's clock: while HIDIdleTime is at least the time since the last harness post, the
# person is still counted idle from the recorded moment; any real input in between starts the clock again.
# validate-live and test-hotkeys share the file, so each one's posts do not make the other think the person is back.
#
# Modes (DICTATION_TEST_LIVE_KEYS):
#   auto     (default) post only when the rule holds; otherwise one counted SKIP that says why
#   off      never post (gate.sh's own run of the suites; DICTATION_TEST_SCREEN_LOCKED=1 means the same)
#   force    skip only the idle rule, for the owner at the Mac (as validate-live --force); real input still stops it
#   require  as auto, but the suite exits 10 when the live checks did not all run (the opt-in lane)
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/env.sh" # DICTATION_*, VANSPEAK_* or INKWIRE_*: any of the names, for every script that sources this

LKG_IDLE_MIN="${DICTATION_TEST_IDLE_MIN:-600}"
LKG_SLACK_MS=300          # clock and process-exit jitter between our last event and the moment we record it
# The harness's own folder (2026-12-01), shared by every live-key harness on this Mac (validate-live, test-hotkeys) and
# never the live bridge's: the person's idle clock, the one-at-a-time lock, the compiled helper. Until the switch to the
# neutral names (2026-12-01) they were in ~/.local/state/dictation and ~/Library/Caches/com.vanjobber.dictation, which the bridge owns since
# (tool/lib/test-scratch.sh says what that cost).
LKG_DIR="${DICTATION_HARNESS_DIR:-$HOME/.cache/dictation-harness}"
LKG_IDLE_STATE="${DICTATION_IDLE_STATE:-$LKG_DIR/validate-live.idle-state}"
IDLE=0 IDLE_BASIS=0 LAST_POST=0 LAST_POST_MS=0

lkg_now_s() { date +%s; }
lkg_now_ms() { /usr/bin/perl -MTime::HiRes=time -e 'printf "%d\n", time() * 1000'; }

# HIDIdleTime in milliseconds (IOHIDSystem; nanoseconds in the registry). -1 when it cannot be read.
lkg_hid_idle_ms() {
  local v
  v="$(/usr/sbin/ioreg -c IOHIDSystem -r -d 1 -k HIDIdleTime 2>/dev/null | /usr/bin/awk '/HIDIdleTime/ { printf "%d\n", $NF / 1000000; exit }')"
  [[ "$v" =~ ^[0-9]+$ ]] && echo "$v" || echo -1
}

# Locked: the console session says so, or the login window is frontmost. DICTATION_TEST_SCREEN_LOCKED=1|0 forces it.
lkg_screen_locked() {
  case "${DICTATION_TEST_SCREEN_LOCKED:-}" in 1) return 0 ;; 0) return 1 ;; esac
  # Read whole, then matched: `ioreg | grep -q` under pipefail fails when grep stops at the match while
  # ioreg still writes (its 93 KB answer is more than a pipe holds), so a locked screen read as unlocked.
  local said
  said="$(/usr/sbin/ioreg -n Root -d1 2>/dev/null || true)"
  [[ $said == *'"CGSSessionScreenIsLocked"=Yes'* ]] && return 0
  said="$(lsappinfo info -only bundleid "$(lsappinfo front 2>/dev/null)" 2>/dev/null || true)"
  [[ $said == *'"com.apple.loginwindow"'* ]]
}

# $1 = HIDIdleTime now, in seconds. Sets IDLE (the person's idle seconds) and IDLE_BASIS (when they last touched it).
lkg_effective_idle() {
  local raw="$1" t basis last
  t="$(lkg_now_s)"; IDLE_BASIS=$(( t - raw ))
  if [ -f "$LKG_IDLE_STATE" ] && read -r basis last < "$LKG_IDLE_STATE" && [[ "$basis" =~ ^[0-9]+$ && "$last" =~ ^[0-9]+$ ]] \
     && [ "$raw" -ge $(( t - last - 2 )) ] && [ "$basis" -le "$IDLE_BASIS" ]; then
    IDLE_BASIS="$basis"
  fi
  IDLE=$(( t - IDLE_BASIS ))
}

# After each post (ours, or one we caused): the moment, and the person's clock kept in the shared file.
lkg_record_post() {
  LAST_POST_MS="$(lkg_now_ms)"; LAST_POST=$(( LAST_POST_MS / 1000 ))
  mkdir -p "$(dirname "$LKG_IDLE_STATE")"
  echo "$IDLE_BASIS $LAST_POST" > "$LKG_IDLE_STATE"
}

# lkg_decide <mode> <locked true|false> <idle_s> <idle_min>: exit 0 = may post; else prints why not, exit 1.
# Access (post events, read windows) is checked after this, by the caller's helper, only when this says go.
lkg_decide() {
  local mode="$1" locked="$2" idle="$3" min="$4"
  case "$mode" in
    off) echo "live keys off (DICTATION_TEST_LIVE_KEYS=off or DICTATION_TEST_SCREEN_LOCKED=1)"; return 1 ;;
    auto|force|require) ;;
    *) echo "unknown DICTATION_TEST_LIVE_KEYS=$mode (auto, off, force, require)"; return 1 ;;
  esac
  [ "$locked" = false ] || { echo "the screen is locked: posted chords never reach a registered hotkey"; return 1; }
  [[ "$idle" =~ ^-?[0-9]+$ ]] && [ "$idle" -ge 0 ] || { echo "HIDIdleTime unreadable"; return 1; }
  if [ "$mode" != force ] && [ "$idle" -lt "$min" ]; then
    echo "user active (idle ${idle}s < ${min}s; runs by itself once the Mac is idle and unlocked)"; return 1
  fi
  return 0
}

# lkg_real_input <HIDIdleTime ms> <ms since our last post>: exit 0 = the person touched the Mac since.
lkg_real_input() { [ "$1" -ge 0 ] && [ $(( $1 + LKG_SLACK_MS )) -lt "$2" ]; }

# The mode, with DICTATION_TEST_SCREEN_LOCKED=1 (the old switch) meaning off.
lkg_mode() {
  if [ "${DICTATION_TEST_SCREEN_LOCKED:-}" = 1 ]; then echo off; else echo "${DICTATION_TEST_LIVE_KEYS:-auto}"; fi
}

# ONE LIVE-KEY TEST AT A TIME ON THIS MAC (2026-12-01). Two harnesses posting keys at once take the front from each
# other: both open their throwaway in the one TextEdit, and test-hotkeys' cleanup brings back the app it found in front
# (and quits TextEdit when it started it). Measured on a developer's Mac, 2026-12-01 07:20Z: a worktree's gate ran test-hotkeys
# while the scheduled validate-live sweep was in its first run; WindowServer's Focus log shows TextEdit made front by
# validate-live at 07:20:23.689Z, then Chrome made front at 07:20:25.755Z, 4 ms before test-hotkeys' `helper activate`
# exited, and validate-live's start was refused ("frontmost app is com.google.Chrome"). So a test takes this lock (a
# directory: mkdir is atomic) before it opens anything, keeps it until it exits, and a test that finds it held by a
# live process skips, naming the holder. A holder that died without releasing (SIGKILL) leaves a stale lock, taken over.
LKG_LOCK="${DICTATION_LIVE_KEYS_LOCK:-$LKG_DIR/live-keys.lock}"
# Until every checkout on this Mac has this file's 2026-12-01 version, a harness there still locks the lock's old place in
# the live bridge's state folder: a live holder there is honoured too (read, never written). Remove after 2027-01-01.
LKG_LOCK_OLD=""; [ -n "${DICTATION_LIVE_KEYS_LOCK:-}" ] || LKG_LOCK_OLD="$HOME/.local/state/dictation/live-keys.lock"
LKG_LOCK_HELD=0 LKG_LOCK_WHY=""

# lkg_lock_alive <pid> <name>: exit 0 = that process still runs and is that test (a reused pid is not).
lkg_lock_alive() {
  local cmd
  kill -0 "$1" 2>/dev/null || return 1
  cmd="$(ps -o command= -p "$1" 2>/dev/null)" || return 1
  [[ "$cmd" == *"$2"* ]]
}

# lkg_lock <name>: 0 = taken by this process (lkg_unlock releases it); 1 = another live-key test holds it, LKG_LOCK_WHY
# says which. <name> must appear in the test's own command line (validate-live, test-hotkeys): the staleness check
# reads it there. Call it in the test's own shell, never in $(...): it sets LKG_LOCK_HELD for lkg_unlock.
lkg_lock() {
  local name="$1" pid="" who="" since="" line="" age _
  if [ -n "$LKG_LOCK_OLD" ] && [ -f "$LKG_LOCK_OLD/owner" ]; then
    read -r pid who since < "$LKG_LOCK_OLD/owner" || true
    if [ -n "$pid" ] && [ "$pid" != "$$" ] && lkg_lock_alive "$pid" "$who"; then
      LKG_LOCK_WHY="another live-key test is running on this Mac (an older checkout's lock): $who, pid $pid"; return 1
    fi
  fi
  mkdir -p "$(dirname "$LKG_LOCK")"
  for _ in 1 2; do
    if mkdir "$LKG_LOCK" 2>/dev/null; then
      printf '%s %s %s\n' "$$" "$name" "$(lkg_now_s)" > "$LKG_LOCK/owner"
      LKG_LOCK_HELD=1; LKG_LOCK_WHY=""; return 0
    fi
    pid="" who="" since="" line=""
    [ -f "$LKG_LOCK/owner" ] && line="$(cat "$LKG_LOCK/owner" 2>/dev/null || true)"
    read -r pid who since <<< "$line"
    if [ "$pid" = "$$" ]; then LKG_LOCK_HELD=1; return 0; fi
    if [ -z "$pid" ]; then
      # Created, owner not written yet (a test starting this instant), or its holder killed between the two steps.
      age=$(( $(lkg_now_s) - $(stat -f %m "$LKG_LOCK" 2>/dev/null || lkg_now_s) ))
      if [ "$age" -lt 10 ]; then LKG_LOCK_WHY="another live-key test is starting on this Mac (its lock is ${age}s old)"; return 1; fi
    elif lkg_lock_alive "$pid" "$who"; then
      LKG_LOCK_WHY="another live-key test is running on this Mac: $who, pid $pid, since $(date -u -r "${since:-0}" +%H:%M:%SZ 2>/dev/null || echo "?")"
      return 1
    fi
    # Stale: its holder is gone. Removed only if the owner line is still the one judged stale (another test that
    # took it over meanwhile keeps it), and only the two names this library writes, never a glob.
    [ "$(cat "$LKG_LOCK/owner" 2>/dev/null || true)" = "$line" ] || continue
    rm -f "$LKG_LOCK/owner"; rmdir "$LKG_LOCK" 2>/dev/null || true
  done
  LKG_LOCK_WHY="the live-key lock $LKG_LOCK could not be taken"; return 1
}

# lkg_unlock: release the lock this process took; never another test's.
lkg_unlock() {
  [ "$LKG_LOCK_HELD" = 1 ] || return 0
  LKG_LOCK_HELD=0
  local pid="" rest=""
  [ -f "$LKG_LOCK/owner" ] && read -r pid rest < "$LKG_LOCK/owner"
  [ "$pid" = "$$" ] || return 0
  rm -f "$LKG_LOCK/owner"; rmdir "$LKG_LOCK" 2>/dev/null || true
}

# A Swift build, memory-capped: through run-capped, unless this process already runs under it (run-capped has one
# slot, so a nested call waits for its own parent for ever; the outer cap already covers the build). $@ = swiftc args.
# The watcher itself ("bash …/run-capped __watch <cap> …"): only argv[0..1] count, never a shell's script text.
lkg_is_watcher() { [[ "$1" =~ ^[^[:space:]]*(bash|sh)[[:space:]]+[^[:space:]]*/run-capped[[:space:]]+__watch[[:space:]] ]]; }
lkg_in_run_capped() {
  local pid=$$ cmd
  while [ "$pid" -gt 1 ] 2>/dev/null; do
    cmd="$(ps -o command= -p "$pid" 2>/dev/null)" || return 1
    lkg_is_watcher "$cmd" && return 0
    pid="$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ')" || return 1
  done
  return 1
}
lkg_swiftc() {
  local capped="$HOME/.claude/tools/run-capped/run-capped"
  if [ -x "$capped" ] && ! lkg_in_run_capped; then "$capped" --mem 3G -- swiftc "$@"; else swiftc "$@"; fi
}

# The validate-live helper (preflight, the throwaway window and its guard), compiled
# once per source version into the cache, under run-capped. $1 = the inkwire folder. Sets HELPER; exit 1 on a failed build.
lkg_helper_resolve() {
  local src="$1/tool/validate-live/helper.swift" cache="$LKG_DIR/helper" sha log rc=0
  mkdir -p "$cache"
  sha="$(shasum -a 256 "$src" | cut -c1-16)"
  HELPER="$cache/helper-$sha"
  [ -x "$HELPER" ] && return 0
  log="$(mktemp "${TMPDIR:-/tmp}/inkwire-helper-build.XXXXXX")"
  lkg_swiftc -O "$src" -o "$HELPER.tmp" >"$log" 2>&1 || rc=$?
  if [ "$rc" -ne 0 ]; then cat "$log" >&2; rm -f "$log" "$HELPER.tmp"; return 1; fi
  rm -f "$log"
  mv "$HELPER.tmp" "$HELPER"
}

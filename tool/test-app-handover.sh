#!/usr/bin/env bash
# test-app-handover -- the app's handover from the bare install to its own SMAppService agent
# (crates/mac/src/mac/app_bundle.rs, hand_over), run for real on this Mac under SCRATCH identities: real launchd,
# real Background Task Management, a real self-signed bundle, never the product's bundle id, labels or folders.
#
#   bash inkwire/tool/test-app-handover.sh --sign IDENTITY [--binary PATH] [--keep]
#
# MANUAL, not in the gate: it registers login items (macOS may show "can run in the background" notices for the
# scratch app) and needs a logged-in GUI session and a code-signing identity in the keychain (self-signed is what the
# release uses; ad hoc is refused, the launch constraint would not mirror a release).
#
# What it builds: the bundle from bundle.sh, copied as HandoverTest.app under ~/Library/Caches/<scratch id>/ with
# CFBundleIdentifier <scratch id>, the two LaunchAgent plists renamed to the scratch labels (<id>.agent and <id>), and
# the agent's environment pointing every folder into the scratch directory, with DICTATION_NO_TAP=1 (no keyboard tap:
# the live bridge keeps every key), DICTATION_ORCA_SPEECH_PORT=0 and DICTATION_TEST_NO_LIVE_DIRS=1 (exit 78 if it ever
# reached a live folder). The "bare install" is the same binary copied outside any bundle, as a LaunchAgent with the
# scratch label <id> in ~/Library/LaunchAgents and the same scratch environment.
#
# Scenarios (a sampler polls launchd every 100 ms through each, to show whether any instant had neither job running):
#   1. handover: the bare job runs; `app register` -> the agent runs (in standby) beside it, the bare job is booted
#      out, the agent serves (same pid), the bare plist is parked. Never neither.
#   2. rollback: `app rollback` -> the agent unregistered, the bare plist back and running (the gap is reported).
#   3. failed registration: the bundle rebuilt as new code (CFBundleVersion), so the agent label's BTM record from
#      scenario 1 is stale and launchd refuses the first spawn ("Launch Constraint Violation", exit 78);
#      `app register --budget-seconds 1` allows that one attempt only -> it fails, the bare job ran throughout, the
#      agent is left unregistered. (With the default budget the second attempt, 20 s later, succeeded: 2026-12-12.)
#   4. failed takeover (a second scratch id): the agent's plist sets DICTATION_TEST_EXIT_AFTER_STANDBY, so it exits 78
#      right after its standby -> the handover starts the bare job again and unregisters the agent. (Until item 839 the
#      agent's plist left out DICTATION_STATE_DIR instead; since the agent reads its state folder before its standby,
#      that agent never ran, and since item 805 the carry refused the bare plist's extra variable before any switch.)
#   5. from a 6.13.x agent (a third scratch id): an app agent registered on the bare label, as 6.13.x's was, then the
#      bundle upgraded -> `app register` hands over to <id>.agent: the old one unregistered through the retired plist
#      and booted out only once the new one runs. Never neither.
#   6. in-place upgrades of the app's own agent (a fourth scratch id; item 132): the agent runs on slot A, then the
#      bundle is replaced the way `brew upgrade` replaces it (the old bundle deleted, the new one moved in) while the
#      agent runs, and nothing else is done: the running agent's bundle watch must see it and ask the new app, which
#      hands over to slot B (no BTM record: starts at once) and only then stops slot A. A second upgrade goes back to
#      slot A, whose record still names the first version's code, so launchd refuses its first spawn
#      (OS_REASON_CODESIGNING) and the handover retries while slot B keeps serving. Never neither, both times.
#   7. settings carried onto an agent already running this binary (a fifth scratch id, whose agent environment names
#      no speech port, so config.toml's [orca_speech] port decides; item 839): a carried port opens the listener;
#      `app restart` with nothing changed leaves the agent; `app carry --apply` of port 0 starts the same slot again in
#      place (kickstart -k, no handover) and the listener closes with no manual step; a person's edit of config.toml
#      then `app restart` opens it again.
# Scenarios 1 and 4 run the carry of item 805 first: every variable the scratch bundle's agent plist also sets is
# left to it (the environment wins over config.toml), so the scratch bare plists carry nothing.
# Exit 0 when every check passed. Touches nothing of the live bridge, its app, agent, plist, folders or grants.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
root="$(cd "$here/.." && pwd -P)"
. "$root/tool/lib/brand.sh"

SIGN="" BIN="$root/.build/release/dictation" KEEP=0
usage() { echo "usage: test-app-handover.sh --sign IDENTITY [--binary PATH] [--keep]" >&2; exit 64; }
while [ $# -gt 0 ]; do
  case "$1" in
    --sign) [ $# -ge 2 ] || usage; SIGN="$2"; shift ;;
    --binary) [ $# -ge 2 ] || usage; BIN="$2"; shift ;;
    --keep) KEEP=1 ;;
    *) usage ;;
  esac
  shift
done
[ -n "$SIGN" ] && [ "$SIGN" != "-" ] || usage
[ -x "$BIN" ] || { echo "test-app-handover: no binary at $BIN (bash inkwire/tool/build.sh)" >&2; exit 1; }

U="$(id -u)"
# Fresh identifiers every run: BTM keeps a record per label after an unregister, with a launch constraint naming the
# code first registered, and a later run's new code would meet it (a first handover meets none). The
# scratch bundles are deleted at the end, so BTM's garbage collection drops their records.
RUN="$(date +%s)"
PREFIX="com.vanjobber.handover-test"
ID1="$PREFIX.r$RUN" ID2="${PREFIX}2.r$RUN" ID3="${PREFIX}3.r$RUN" ID4="${PREFIX}4.r$RUN" ID5="${PREFIX}5.r$RUN"
for id in "$ID1" "$ID2" "$ID3" "$ID4" "$ID5"; do
  [ "$id" != "$IDENTITY_RDNS" ] && [[ "$id" != "$IDENTITY_RDNS".* ]] || { echo "refusing: $id is the product's identity" >&2; exit 1; }
done
fail=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }

dir_of() { echo "$HOME/Library/Caches/$1"; }
app_of() { echo "$(dir_of "$1")/HandoverTest.app"; }
bare_plist_of() { echo "$HOME/Library/LaunchAgents/$1.plist"; }
print_of() { launchctl print "gui/$U/$1" 2>/dev/null || true; }
state() { local p; p="$(print_of "$1")"; awk '/^\tstate = /{s=$3} /^\tpid = /{p=$3} END{printf "%s%s", (s?s:"absent"), (p?" pid="p:"")}' <<<"$p"; }
pid_of() { local p; p="$(print_of "$1")"; awk '/^\tpid = /{if (!x) print $3; x=1}' <<<"$p"; }
running() { local p; p="$(print_of "$1")"; case "$p" in *$'\tstate = running'*) return 0 ;; esac; return 1; }

# The scratch environment, as plist <key>/<string> pairs and as `open --env` arguments. $2=speech drops
# DICTATION_ORCA_SPEECH_PORT, so the speech listener follows config.toml's [orca_speech] port.
scratch_env() {
  local d; d="$(dir_of "$1")"
  [ "${2:-}" = speech ] || echo "DICTATION_ORCA_SPEECH_PORT=0"
  printf '%s\n' "DICTATION_NO_TAP=1" "DICTATION_CONFIG_DIR=$d/config" \
    "DICTATION_LOCAL_STATE_DIR=$d/state" "DICTATION_GPT_RECORDINGS_DIR=$d/caches/gpt-dictate" \
    "DICTATION_GPT_DICTATION_LOG=$d/share/gpt-dictations.jsonl" "DICTATION_LOG_PATH=$d/dictation.log"
  echo "DICTATION_STATE_DIR=$d/support"
}
env_plist() { # id [speech|dies] [agent]
  local kv
  echo "<key>EnvironmentVariables</key><dict>"
  echo "<key>PATH</key><string>/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>"
  echo "<key>DICTATION_TEST_NO_LIVE_DIRS</key><string>1</string>"
  [ "${3:-}" = agent ] && echo "<key>DICTATION_APP_AGENT</key><string>1</string>"
  # Scenario 4's agent dies right after its standby (app_bundle::standby); the bare job never reads the variable.
  [ "${2:-}" = dies ] && [ "${3:-}" = agent ] && echo "<key>DICTATION_TEST_EXIT_AFTER_STANDBY</key><string>1</string>"
  while IFS= read -r kv; do echo "<key>${kv%%=*}</key><string>${kv#*=}</string>"; done < <(scratch_env "$1" "${2:-}")
  echo "</dict>"
}
agent_plist() { # id label [speech|dies]
  cat <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>$2</string>
<key>BundleProgram</key><string>Contents/MacOS/$IDENTITY_NAME</string>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/><key>ThrottleInterval</key><integer>10</integer>
<key>ProcessType</key><string>Interactive</string><key>LimitLoadToSessionType</key><string>Aqua</string>
$(env_plist "$1" "${3:-}" agent)
</dict></plist>
P
}

build_app() { # id [speech|dies|""] [version] -- bundle.sh's bundle, re-identified as the scratch app
  local id="$1" d app st version
  d="$(dir_of "$id")"; app="$(app_of "$id")"; st="$d/stage"
  mkdir -p "$d/config" "$d/support" "$d/state" "$d/caches/gpt-dictate" "$d/share" "$d/bare"
  version="$("$BIN" --version | awk '{print $2}')"
  rm -rf "$st"; bash "$root/packaging/mac/bundle.sh" --version "$version" --out "$st" --binary "$BIN" >/dev/null
  local a="$st/$BRAND_DISPLAY_NAME.app"
  # CFBundleVersion is sealed into the signature: a new value is new code to launchd's launch constraint, as an
  # upgrade is (re-signing identical files gives identical code, which a BTM record still matches).
  /usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier $id" -c "Set :CFBundleName HandoverTest" \
    -c "Set :CFBundleVersion ${3:-1}" "$a/Contents/Info.plist"
  rm -f "$a/Contents/Library/LaunchAgents/"*.plist
  agent_plist "$id" "$id" "${2:-}" > "$a/Contents/Library/LaunchAgents/$id.plist"
  if [ "${OLD_AGENT:-0}" = 1 ]; then
    # A 6.13.x app: one plist, <id>.plist, registered under the bare label. This binary would register <id>.agent.plist,
    # so the bundle's main executable is a small SMAppService helper that registers <id>.plist as 6.13.x did; the agent
    # it starts is still this binary (BundleProgram), which serves at once (its standby never waits for itself).
    old_helper "$d"
    cp "$d/helper/register" "$a/Contents/MacOS/register"
    /usr/libexec/PlistBuddy -c "Set :CFBundleExecutable register" "$a/Contents/Info.plist"
    codesign --force --timestamp=none --options runtime --entitlements "$root/packaging/mac/entitlements.plist" \
      --identifier "$id" --sign "$SIGN" "$a/Contents/MacOS/$IDENTITY_NAME" >/dev/null 2>&1
  else
    agent_plist "$id" "$id.agent" "${2:-}" > "$a/Contents/Library/LaunchAgents/$id.agent.plist"
    agent_plist "$id" "$id.agent.b" "${2:-}" > "$a/Contents/Library/LaunchAgents/$id.agent.b.plist"
  fi
  codesign --force --timestamp=none --options runtime --entitlements "$root/packaging/mac/entitlements.plist" \
    --identifier "$id" --sign "$SIGN" "$a" >/dev/null 2>&1
  codesign --verify --strict "$a"
  # As `brew upgrade` does it (cask/artifact/moved.rb): the old bundle deleted, then the new one moved in.
  rm -rf "$app"; mv "$a" "$app"; rm -rf "$st"
}

old_helper() { # dir -- `register <plist name>`: SMAppService's register, as a 6.13.x app called it
  [ -x "$1/helper/register" ] && return 0
  mkdir -p "$1/helper"
  cat > "$1/helper/register.swift" <<'SWIFT'
import Foundation
import ServiceManagement
let a = CommandLine.arguments
guard a.count == 3, a[1] == "register" else { print("usage: register <plist name>"); exit(64) }
do { try SMAppService.agent(plistName: a[2]).register(); print("registered \(a[2])") } catch { print("error \(error)"); exit(1) }
SWIFT
  swiftc -O -o "$1/helper/register" "$1/helper/register.swift"
}

bare_on() { # id
  local id="$1" d p; d="$(dir_of "$id")"; p="$(bare_plist_of "$id")"
  cp "$BIN" "$d/bare/$IDENTITY_NAME"
  cat > "$p" <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>$id</string>
<key>ProgramArguments</key><array><string>$d/bare/$IDENTITY_NAME</string></array>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/><key>ThrottleInterval</key><integer>10</integer>
<key>StandardErrorPath</key><string>$d/dictation.log</string>
$(env_plist "$id")
</dict></plist>
P
  launchctl bootstrap "gui/$U" "$p"
  for _ in $(seq 1 50); do running "$id" && return 0; sleep 0.1; done
  return 1
}

variant_of() { [ "$1" = "$ID5" ] && echo speech || true; } # the scratch_env variant each id's agent was built with
app_cmd() { # id verb... -- the app run as itself (open -n), the scratch environment along, its output returned.
  # `open -W` does not pass the app's exit code on, so the status is the app's own words: an error line starts
  # with "dictation app:" (app_bundle::cli prints failures so), success prints none.
  local id="$1"; shift
  local o rc=0 args=() kv text
  o="$(mktemp "$(dir_of "$id")/out.XXXXXX")"
  while IFS= read -r kv; do args+=(--env "$kv"); done < <(scratch_env "$id" "$(variant_of "$id")")
  open -n -g -W "${args[@]}" --stdout "$o" --stderr "$o" -a "$(app_of "$id")" --args app "$@" 2>/dev/null || rc=$?
  text="$(cat "$o")"; rm -f "$o"
  printf '%s\n' "$text"
  case "$text" in *"$IDENTITY_NAME app:"*) [ "$rc" != 0 ] || rc=1 ;; esac
  return "$rc"
}

sampler_start() { # id file -- every 100 ms: <ms> <bare state> | <slot A state> | <slot B state>
  local id="$1" f="$2"
  ( while :; do printf '%s %s | %s | %s\n' "$(perl -MTime::HiRes=time -e 'printf "%d", time*1000')" "$(state "$id")" "$(state "$id.agent")" "$(state "$id.agent.b")"; sleep 0.1; done ) > "$f" 2>/dev/null &
  SAMPLER=$!
}
sampler_stop() { kill "$SAMPLER" 2>/dev/null || true; wait "$SAMPLER" 2>/dev/null || true; }
# Samples where neither label had a running process, and the longest run of them in ms.
neither() { awk '{split($0,h,"|"); b=(h[1] ~ /running/); a=(h[2] ~ /running/) || (h[3] ~ /running/); if (!a && !b) { n++; if (!s) s=$1; e=$1 } else if (s) { if (e-s>m) m=e-s; s=0 } } END { if (s && e-s>m) m=e-s; printf "%d %d\n", n, m }' "$1"; }

# Samples where two of the three labels ran at once (two bridges), beyond the handover's own standby.
both_slots() { awk '{split($0,h,"|"); if ((h[2] ~ /running/) && (h[3] ~ /running/)) n++} END {print n+0}' "$1"; }

cleanup() {
  local id l
  for id in "$ID1" "$ID2" "$ID3" "$ID4" "$ID5"; do
    if [ -d "$(app_of "$id")" ]; then
      app_cmd "$id" unregister >/dev/null 2>&1 || true
      app_cmd "$id" unregister-retired >/dev/null 2>&1 || true
    fi
    for l in "$id.agent" "$id.agent.b" "$id"; do launchctl bootout "gui/$U/$l" 2>/dev/null || true; done
    rm -f "$(bare_plist_of "$id")" "$(bare_plist_of "$id").retired-by-app"
    [ "$KEEP" = 1 ] || rm -rf "$(dir_of "$id")"
  done
}
trap 'sampler_stop 2>/dev/null; cleanup' EXIT
cleanup

echo "== 1. handover: bare job running -> app register"
build_app "$ID1"
if bare_on "$ID1"; then ok "scratch bare job running ($(state "$ID1"))"; else bad "scratch bare job did not start"; fi
bare_pid="$(pid_of "$ID1")"
sampler_start "$ID1" "$(dir_of "$ID1")/s1.samples"
t0="$(perl -MTime::HiRes=time -e 'printf "%d", time*1000')"
out="$(app_cmd "$ID1" register --budget-seconds 60)" && rc=0 || rc=$?
t1="$(perl -MTime::HiRes=time -e 'printf "%d", time*1000')"
sampler_stop
echo "     $out"
if [ "$rc" = 0 ]; then ok "app register exit 0 ($((t1 - t0)) ms, open included)"; else bad "app register exit $rc"; fi
if running "$ID1.agent"; then ok "agent running ($(state "$ID1.agent"))"; else bad "agent not running ($(state "$ID1.agent"))"; fi
if [ "$(state "$ID1")" = absent ]; then ok "bare job gone"; else bad "bare job still there ($(state "$ID1"))"; fi
if kill -0 "$bare_pid" 2>/dev/null; then bad "bare process $bare_pid still alive"; else ok "bare process $bare_pid exited"; fi
if [ -e "$(bare_plist_of "$ID1").retired-by-app" ] && [ ! -e "$(bare_plist_of "$ID1")" ]; then ok "bare plist parked"; else bad "bare plist not parked"; fi
log1="$(dir_of "$ID1")/dictation.log"
if grep -q "\[app\] standby: " "$log1"; then ok "the agent waited in standby beside the bare job"; else bad "no standby line in the log"; fi
if grep -q "standby over" "$log1"; then ok "the agent left standby when the bare job exited"; else bad "no 'standby over' line"; fi
read -r n m < <(neither "$(dir_of "$ID1")/s1.samples")
if [ "$n" = 0 ]; then ok "never neither: $(wc -l < "$(dir_of "$ID1")/s1.samples" | tr -d ' ') samples, each with a running job"; else bad "neither running in $n samples (longest $m ms)"; fi
grep "\[app\]" "$log1" | sed 's/^/     log: /'

echo "== 2. rollback"
sampler_start "$ID1" "$(dir_of "$ID1")/s2.samples"
out="$(app_cmd "$ID1" rollback)" && rc=0 || rc=$?
sleep 1; sampler_stop
echo "     $out"
if [ "$rc" = 0 ]; then ok "app rollback exit 0"; else bad "app rollback exit $rc"; fi
if running "$ID1"; then ok "bare job running again ($(state "$ID1"))"; else bad "bare job not running ($(state "$ID1"))"; fi
if [ "$(state "$ID1.agent")" = absent ]; then ok "agent gone"; else bad "agent still there ($(state "$ID1.agent"))"; fi
if [ -e "$(bare_plist_of "$ID1")" ]; then ok "bare plist restored"; else bad "bare plist not restored"; fi
read -r n m < <(neither "$(dir_of "$ID1")/s2.samples")
echo "     rollback (break before make, by design): $n samples with neither, longest $m ms"

echo "== 3. failed registration: new code, stale BTM record for the agent's label"
build_app "$ID1" "" 2   # a new CFBundleVersion: new code, so the record made in scenario 1 names other code
bare_pid="$(pid_of "$ID1")"
sampler_start "$ID1" "$(dir_of "$ID1")/s3.samples"
out="$(app_cmd "$ID1" register --budget-seconds 1)" && rc=0 || rc=$?
sampler_stop
echo "     $out"
if [ "$rc" != 0 ]; then ok "app register failed (exit $rc)"; else bad "app register succeeded: the stale record was not stale (cannot test the failure path)"; fi
if running "$ID1" && [ "$(pid_of "$ID1")" = "$bare_pid" ]; then ok "the bare job ran throughout (pid $bare_pid)"; else bad "bare job changed ($(state "$ID1"), was pid $bare_pid)"; fi
if [ "$(state "$ID1.agent")" = absent ]; then ok "agent left unregistered"; else bad "agent left behind ($(state "$ID1.agent"))"; fi
if [ -e "$(bare_plist_of "$ID1")" ]; then ok "bare plist not parked"; else bad "bare plist moved"; fi
read -r n m < <(neither "$(dir_of "$ID1")/s3.samples")
if [ "$n" = 0 ]; then ok "never neither"; else bad "neither running in $n samples (longest $m ms)"; fi

echo "== 4. failed takeover: the agent exits right after its standby"
build_app "$ID2" dies
if bare_on "$ID2"; then ok "second scratch bare job running"; else bad "second scratch bare job did not start"; fi
sampler_start "$ID2" "$(dir_of "$ID2")/s4.samples"
out="$(app_cmd "$ID2" register --budget-seconds 30)" && rc=0 || rc=$?
sampler_stop
echo "     $out"
if [ "$rc" != 0 ]; then ok "app register reported the failure (exit $rc)"; else bad "app register exit 0"; fi
if grep -q "the agent did not keep running after" <<<"$out"; then ok "it failed at the takeover (not before the switch)"; else bad "it failed before the takeover: $out"; fi
for _ in $(seq 1 30); do running "$ID2" && break; sleep 0.1; done
if running "$ID2"; then ok "bare job started again ($(state "$ID2"))"; else bad "bare job not running ($(state "$ID2"))"; fi
if [ "$(state "$ID2.agent")" = absent ]; then ok "agent unregistered"; else bad "agent left behind ($(state "$ID2.agent"))"; fi
if [ -e "$(bare_plist_of "$ID2")" ]; then ok "bare plist in place"; else bad "bare plist missing"; fi
read -r n m < <(neither "$(dir_of "$ID2")/s4.samples")
echo "     failed takeover: $n samples with neither, longest $m ms (the agent died after the bare job stopped)"

echo "== 5. from a 6.13.x agent (an app agent on the bare label) to this version's agent"
OLD_AGENT=1 build_app "$ID3" "" 1
o="$(mktemp "$(dir_of "$ID3")/out.XXXXXX")"
open -n -g -W --stdout "$o" --stderr "$o" -a "$(app_of "$ID3")" --args register "$ID3.plist" 2>/dev/null || true
out="$(cat "$o")"; rm -f "$o"
for _ in $(seq 1 50); do running "$ID3" && break; sleep 0.1; done
case "$(print_of "$ID3")" in *"parent bundle identifier = $ID3"*) ok "old-style app agent running on the bare label ($(state "$ID3"))" ;; *) bad "old-style agent not running: $out $(state "$ID3")" ;; esac
old_pid="$(pid_of "$ID3")"
# Let the old agent finish starting (its grants line) before its bundle is replaced, as a running 6.13.x agent has.
for _ in $(seq 1 100); do grep -q "\[app\] bundle " "$(dir_of "$ID3")/dictation.log" 2>/dev/null && break; sleep 0.1; done
build_app "$ID3" "" 2   # the upgrade: this version's bundle (its agent on <id>.agent, the retired plist on <id>)
sampler_start "$ID3" "$(dir_of "$ID3")/s5.samples"
out="$(app_cmd "$ID3" register --budget-seconds 60)" && rc=0 || rc=$?
sampler_stop
echo "     $out"
if [ "$rc" = 0 ]; then ok "app register exit 0"; else bad "app register exit $rc"; fi
if running "$ID3.agent"; then ok "this version's agent running ($(state "$ID3.agent"))"; else bad "agent not running ($(state "$ID3.agent"))"; fi
if [ "$(state "$ID3")" = absent ]; then ok "the old agent's label is gone"; else bad "old agent still there ($(state "$ID3"))"; fi
if [ -n "$old_pid" ] && ! kill -0 "$old_pid" 2>/dev/null; then ok "old agent process $old_pid exited"; else bad "old agent process $old_pid"; fi
read -r n m < <(neither "$(dir_of "$ID3")/s5.samples")
if [ "$n" = 0 ]; then ok "never neither"; else bad "neither running in $n samples (longest $m ms)"; fi
grep "\[app\]" "$(dir_of "$ID3")/dictation.log" | sed 's/^/     log: /'

echo "== 6. in-place upgrades of the app's agent: the running agent sees its bundle replaced and hands over"
build_app "$ID4" "" 1
out="$(app_cmd "$ID4" register --budget-seconds 60)" && rc=0 || rc=$?
echo "     $out"
if running "$ID4.agent"; then ok "version 1's agent running on slot A ($(state "$ID4.agent"))"; else bad "slot A not running ($(state "$ID4.agent"))"; fi
log4="$(dir_of "$ID4")/dictation.log"
for _ in $(seq 1 100); do grep -q "\[app\] bundle " "$log4" 2>/dev/null && break; sleep 0.1; done
upgrade() { # version from to label-word -- replace the bundle under the running agent, then wait for the other slot
  local v="$1" from="$2" to="$3" f t0 t1 old_pid asks
  f="$(dir_of "$ID4")/s6-$v.samples"
  old_pid="$(pid_of "$from")"
  asks="$(grep -c "was replaced (an upgrade, seen by the bundle watch)" "$log4" || true)"
  sampler_start "$ID4" "$f"
  build_app "$ID4" "" "$v"   # nothing else: no app_cmd, no restart-agent.sh, as after `brew upgrade`
  t0="$(perl -MTime::HiRes=time -e 'printf "%d", time*1000')"
  for _ in $(seq 1 1800); do
    running "$to" && [ "$(state "$from")" = absent ] && break
    sleep 0.1
  done
  t1="$(perl -MTime::HiRes=time -e 'printf "%d", time*1000')"
  sleep 1; sampler_stop
  if running "$to" && [ "$(state "$from")" = absent ]; then ok "version $v: $to running, $from gone, $((t1 - t0)) ms after the bundle was replaced"; else bad "version $v: $to $(state "$to"), $from $(state "$from") after $((t1 - t0)) ms"; fi
  if [ -n "$old_pid" ] && ! kill -0 "$old_pid" 2>/dev/null; then ok "the old agent (pid $old_pid) exited"; else bad "the old agent (pid $old_pid) still runs"; fi
  read -r n m < <(neither "$f")
  if [ "$n" = 0 ]; then ok "never neither: $(wc -l < "$f" | tr -d ' ') samples, each with a running agent"; else bad "neither running in $n samples (longest $m ms)"; fi
  if [ "$(grep -c "was replaced (an upgrade, seen by the bundle watch)" "$log4" || true)" -gt "$asks" ]; then ok "the old agent's bundle watch asked the new app"; else bad "no bundle-watch line (the minute tick, or nothing, asked)"; fi
  echo "     slots A and B both running (the new agent in standby): $(both_slots "$f") samples"
}
upgrade 2 "$ID4.agent" "$ID4.agent.b"
upgrade 3 "$ID4.agent.b" "$ID4.agent"
if grep -q "for its code signature" "$log4"; then ok "version 3 met slot A's stale record (refused for its code signature) and retried while slot B served"; else echo "     note: slot A's record did not refuse version 3 (no retry needed)"; fi
grep "\[app\]" "$log4" | sed 's/^/     log: /'

echo "== 7. settings carried onto an agent already running this binary (item 839): it restarts, the listener follows"
# After an upgrade (6.22.0) the agent already ran the new binary when `app carry --apply` wrote
# [orca_speech] port = 0, and `app restart` answered "nothing to restart"; the listener stayed open until a manual
# `launchctl kickstart -k`. Here the agent's environment names no port (variant speech), so config.toml decides.
build_app "$ID5" speech 1
log5="$(dir_of "$ID5")/dictation.log"
port="$(perl -MIO::Socket::INET -e 'my $s = IO::Socket::INET->new(Listen => 1, LocalAddr => "127.0.0.1", LocalPort => 0) or die; print $s->sockport')"
parked="$(dir_of "$ID5")/bare.plist.retired-by-app"
parked_plist() { # port -- a parked bare plist whose only setting is the speech port
  printf '<?xml version="1.0" encoding="UTF-8"?>\n<plist version="1.0"><dict><key>Label</key><string>%s</string>\n<key>EnvironmentVariables</key><dict><key>DICTATION_ORCA_SPEECH_PORT</key><string>%s</string></dict></dict></plist>\n' "$ID5" "$1" >"$parked"
}
listening() { nc -z -G 1 127.0.0.1 "$port" 2>/dev/null; }
wait_listen() { # want(0 listening, 1 not) seconds
  local _; for _ in $(seq 1 $(($2 * 10))); do if listening; then [ "$1" = 0 ] && return 0; else [ "$1" = 1 ] && return 0; fi; sleep 0.1; done; return 1
}
parked_plist "$port"
out="$(app_cmd "$ID5" carry --plist "$parked" --apply)" && rc=0 || rc=$?
echo "     $out"
if [ "$rc" = 0 ] && grep -q "port = \"$port\"" "$(dir_of "$ID5")/config/config.toml"; then ok "carried [orca_speech] port = $port before the agent existed"; else bad "first carry (exit $rc)"; fi
out="$(app_cmd "$ID5" register --budget-seconds 60)" && rc=0 || rc=$?
echo "     $out"
if running "$ID5.agent"; then ok "agent running on slot A ($(state "$ID5.agent"))"; else bad "slot A not running ($(state "$ID5.agent"))"; fi
if wait_listen 0 15; then ok "its speech listener is open on 127.0.0.1:$port"; else bad "no listener on $port: $(grep "orca-speech" "$log5" | tail -2)"; fi
out="$(app_cmd "$ID5" restart)" && rc=0 || rc=$?
echo "     $out"
if [ "$rc" = 0 ] && grep -q "nothing to restart" <<<"$out"; then ok "app restart with nothing changed: nothing to restart"; else bad "app restart with nothing changed (exit $rc)"; fi
pid_a="$(pid_of "$ID5.agent")"
parked_plist 0
out="$(app_cmd "$ID5" carry --plist "$parked" --apply)" && rc=0 || rc=$?
echo "     $out"
if [ "$rc" = 0 ] && grep -q "started again in place" <<<"$out"; then ok "app carry --apply restarted the agent in place (no manual kickstart)"; else bad "app carry --apply did not restart the agent (exit $rc)"; fi
if running "$ID5.agent" && [ "$(pid_of "$ID5.agent")" != "$pid_a" ]; then ok "slot A runs a new process ($pid_a -> $(pid_of "$ID5.agent"))"; else bad "slot A: $(state "$ID5.agent"), was pid $pid_a"; fi
if [ "$(state "$ID5.agent.b")" = absent ]; then ok "no handover to slot B for a settings-only change"; else bad "slot B touched ($(state "$ID5.agent.b"))"; fi
for _ in $(seq 1 150); do grep -q "\[orca-speech\] off (" "$log5" && break; sleep 0.1; done   # the new process's start
if grep -q "\[orca-speech\] off (" "$log5"; then ok "the new agent read port = 0: its listener is off"; else bad "no '[orca-speech] off' line"; fi
if wait_listen 1 5; then ok "nothing listens on $port"; else bad "the listener on $port is still open"; fi
pid_a="$(pid_of "$ID5.agent")"
sed -i '' "s/^port = \"0\"/port = \"$port\"/" "$(dir_of "$ID5")/config/config.toml"   # a person's edit, then app restart
out="$(app_cmd "$ID5" restart)" && rc=0 || rc=$?
echo "     $out"
if [ "$rc" = 0 ] && grep -q "started again in place" <<<"$out" && [ "$(pid_of "$ID5.agent")" != "$pid_a" ]; then ok "app restart after a settings edit restarted the agent in place"; else bad "app restart after a settings edit (exit $rc)"; fi
if wait_listen 0 15; then ok "the listener is open again on $port"; else bad "the listener did not come back on $port"; fi
grep "\[app\]\|\[orca-speech\]" "$log5" | sed 's/^/     log: /'

echo "== no scratch process named a live label"
live_hits=0
for id in "$ID1" "$ID2" "$ID3" "$ID4" "$ID5"; do
  n="$(grep -c "gui/$U/${IDENTITY_RDNS}[ ,).]" "$(dir_of "$id")/dictation.log" 2>/dev/null || true)"
  live_hits=$((live_hits + ${n:-0}))
done
if [ "$live_hits" = 0 ]; then ok "the scratch logs never name gui/$U/$IDENTITY_RDNS or its agent"; else bad "$live_hits log line(s) name the product's labels"; fi

if [ "$fail" -eq 0 ]; then echo "test-app-handover: all checks passed"; else echo "test-app-handover: FAILED"; fi
exit "$fail"

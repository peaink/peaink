#!/usr/bin/env bash
# test-app-bundle -- packaging/mac/bundle.sh builds the app bundle the Homebrew cask installs, and its pieces say what
# the VM rehearsal of 2026-12-01 proved they must:
#   - Info.plist carries the identity that never changes (brand.toml [identity]), LSUIElement, both usage texts and
#     the version the binary itself reports; the agent plist is SMAppService's (BundleProgram, the agent variable,
#     KeepAlive) without AssociatedBundleIdentifiers (ignored without a Team ID);
#   - signed ad hoc the way signing.toml says (hardened runtime, exactly the two entitlements, the bundle id);
#   - --version must match the binary (65), a malformed one is usage (64), a foreign path is never replaced;
#   - SOURCE_DATE_EPOCH sets every mtime;
#   - the agent has two slots of its own (<rdns>.agent and <rdns>.agent.b; an upgrade registers the one the running
#     agent does not hold), and the 6.13.x agent's plist (<rdns>) is kept beside them only so the new app can
#     unregister that agent; every plist is named for its label, and the binary's `app status --json` agent_slots are
#     exactly the slot plists (a tool may read either to find the agent's labels);
#   - restart-agent.sh (the manual restart; no longer the cask's postflight) touches nothing on a fresh install, and on
#     an upgrade (of either slot, or from a 6.13.x agent) starts the new app only when Homebrew carried the person's
#     approval (quarantine flag 0x40).
# Hermetic: the staged binary (no build here), a scratch folder, launchctl and open as logging stubs on PATH for
# restart-agent.sh. The bundle's executable is run only with --version and `app status --json` (a read of launchd and
# the grants; with no argument it would open the setup).
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
root="$(cd "$here/.." && pwd -P)"
. "$root/tool/lib/brand.sh"
# shellcheck source=lib/inkwire-bin.sh
. "$root/tool/lib/inkwire-bin.sh"
. "$root/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$root" || exit 1
T="$(mktemp -d "${TMPDIR:-/tmp}/test-app-bundle.XXXXXX")"; trap 'rm -rf "$T"' EXIT
fail=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
check() { if [ "$2" = "$3" ]; then ok "$1 = $3"; else bad "$1 = $2 (want $3)"; fi; }
pb() { /usr/libexec/PlistBuddy -c "Print :$2" "$1" 2>/dev/null || echo "<missing>"; }

version="$("$BIN" --version | awk '{print $2}')"
out="$(bash "$root/packaging/mac/bundle.sh" --version "$version" --out "$T/out" --binary "$BIN" --sign - 2>&1)" || { echo "$out"; bad "bundle.sh exits 0"; exit 1; }
app="$T/out/$BRAND_DISPLAY_NAME.app"
if [ -d "$app" ]; then ok "bundle at <out>/<display name>.app"; else bad "no bundle at $app"; fi
if [ ! -e "$T/out/.$BRAND_DISPLAY_NAME.app.partial" ]; then ok "no partial bundle left"; else bad "partial bundle left"; fi

info="$app/Contents/Info.plist"
check "CFBundleIdentifier" "$(pb "$info" CFBundleIdentifier)" "$IDENTITY_RDNS"
check "CFBundleExecutable" "$(pb "$info" CFBundleExecutable)" "$IDENTITY_NAME"
check "CFBundleName" "$(pb "$info" CFBundleName)" "$BRAND_DISPLAY_NAME"
check "CFBundleShortVersionString" "$(pb "$info" CFBundleShortVersionString)" "$version"
check "CFBundleVersion" "$(pb "$info" CFBundleVersion)" "$version"
check "LSUIElement" "$(pb "$info" LSUIElement)" "true"
check "LSMinimumSystemVersion" "$(pb "$info" LSMinimumSystemVersion)" "14.0"
check "NSMicrophoneUsageDescription" "$(pb "$info" NSMicrophoneUsageDescription)" "$BRAND_TEXT_MIC_USAGE"
check "NSAppleEventsUsageDescription" "$(pb "$info" NSAppleEventsUsageDescription)" "$BRAND_TEXT_AUTOMATION_USAGE"
check "PkgInfo" "$(cat "$app/Contents/PkgInfo")" "APPL????"

agent="$app/Contents/Library/LaunchAgents/$IDENTITY_RDNS.agent.plist"
retired="$app/Contents/Library/LaunchAgents/$IDENTITY_RDNS.plist"
check "agent Label (its own, never the bare install's)" "$(pb "$agent" Label)" "$IDENTITY_RDNS.agent"
check "retired 6.13.x agent plist Label" "$(pb "$retired" Label)" "$IDENTITY_RDNS"
check "retired plist BundleProgram" "$(pb "$retired" BundleProgram)" "Contents/MacOS/$IDENTITY_NAME"
agent_b="$app/Contents/Library/LaunchAgents/$IDENTITY_RDNS.agent.b.plist"
check "slot B Label" "$(pb "$agent_b" Label)" "$IDENTITY_RDNS.agent.b"
check "slot B is slot A but for its label" "$(sed "s/$IDENTITY_RDNS.agent.b</$IDENTITY_RDNS.agent</" "$agent_b" | cmp -s - "$agent" && echo same)" "same"
check "LaunchAgents holds exactly the three plists" "$(ls "$app/Contents/Library/LaunchAgents" | tr '\n' ' ')" "$IDENTITY_RDNS.agent.b.plist $IDENTITY_RDNS.agent.plist $IDENTITY_RDNS.plist "
# Each plist is named for its label, and the slots the binary reports (`app status --json` agent_slots) are exactly the
# bundle's slot plists, so a tool reading either finds the same labels.
for p in "$app"/Contents/Library/LaunchAgents/*.plist; do check "$(basename "$p") is named for its Label" "$(pb "$p" Label).plist" "$(basename "$p")"; done
slots="$("$app/Contents/MacOS/$IDENTITY_NAME" app status --json | jq -r '.agent_slots | sort | join(" ")')"
check "app status --json agent_slots = the bundle's slot plists" "$slots" "$(ls "$app/Contents/Library/LaunchAgents" | sed -n "s/^\($IDENTITY_RDNS\.agent.*\)\.plist$/\1/p" | sort | paste -sd ' ' -)"
check "agent BundleProgram" "$(pb "$agent" BundleProgram)" "Contents/MacOS/$IDENTITY_NAME"
check "agent DICTATION_APP_AGENT" "$(pb "$agent" EnvironmentVariables:DICTATION_APP_AGENT)" "1"
check "agent KeepAlive" "$(pb "$agent" KeepAlive)" "true"
check "agent RunAtLoad" "$(pb "$agent" RunAtLoad)" "true"
check "agent has no AssociatedBundleIdentifiers" "$(pb "$agent" AssociatedBundleIdentifiers)" "<missing>"
check "agent has no ProgramArguments (BundleProgram only)" "$(pb "$agent" ProgramArguments)" "<missing>"
if [ -x "$app/$(pb "$agent" BundleProgram)" ]; then ok "BundleProgram is the executable"; else bad "BundleProgram is not executable"; fi
check "bundled --version" "$("$app/Contents/MacOS/$IDENTITY_NAME" --version)" "$IDENTITY_NAME $version"
if sh -n "$app/Contents/Resources/restart-agent.sh"; then ok "restart-agent.sh parses"; else bad "restart-agent.sh does not parse"; fi
if plutil -lint -s "$info" "$agent" "$agent_b" "$retired"; then ok "the four plists lint"; else bad "plist lint"; fi

sig="$(codesign -dvv "$app" 2>&1)"
case "$sig" in *"Identifier=$IDENTITY_RDNS"*) ok "signature identifier" ;; *) bad "signature identifier: $sig" ;; esac
case "$sig" in *"runtime"*) ok "hardened runtime flag" ;; *) bad "no hardened runtime flag" ;; esac
ents="$(codesign -d --entitlements - --xml "$app" 2>/dev/null | plutil -convert json -o - - 2>/dev/null | jq -r 'keys | join(",")')"
check "entitlements" "$ents" "com.apple.security.automation.apple-events,com.apple.security.device.audio-input"
if codesign --verify --strict --deep "$app"; then ok "codesign --verify --strict --deep"; else bad "codesign verify"; fi

rc=0; bash "$root/packaging/mac/bundle.sh" --version 0.0.1 --out "$T/out2" --binary "$BIN" >/dev/null 2>&1 || rc=$?
check "version mismatch exit" "$rc" "65"
rc=0; bash "$root/packaging/mac/bundle.sh" --version 6.8 --out "$T/out2" --binary "$BIN" >/dev/null 2>&1 || rc=$?
check "malformed version exit" "$rc" "64"
mkdir -p "$T/foreign/$BRAND_DISPLAY_NAME.app/Contents"; printf 'keep' > "$T/foreign/$BRAND_DISPLAY_NAME.app/Contents/mine"
rc=0; bash "$root/packaging/mac/bundle.sh" --version "$version" --out "$T/foreign" --binary "$BIN" >/dev/null 2>&1 || rc=$?
if [ "$rc" -ne 0 ] && [ "$(cat "$T/foreign/$BRAND_DISPLAY_NAME.app/Contents/mine")" = keep ]; then ok "a foreign bundle at the path is refused and left"; else bad "foreign bundle replaced (rc $rc)"; fi

SOURCE_DATE_EPOCH=1700000000 bash "$root/packaging/mac/bundle.sh" --version "$version" --out "$T/sde" --binary "$BIN" >/dev/null 2>&1
others="$(find "$T/sde/$BRAND_DISPLAY_NAME.app" -exec stat -f %m {} + | grep -cx 1700000000 || true)"
total="$(find "$T/sde/$BRAND_DISPLAY_NAME.app" | wc -l | tr -d ' ')"
check "SOURCE_DATE_EPOCH: files at the epoch" "$others" "$total"

# restart-agent.sh with stubs: launchctl prints what $PRINT names; open logs its arguments.
mkdir -p "$T/stub"
cat > "$T/stub/launchctl" <<'EOF'
#!/bin/sh
# print: $PRINT for the label $PRINT_LABEL (any label when unset), else "not found"
[ "$1" = print ] && [ -n "${PRINT:-}" ] && { [ -z "${PRINT_LABEL:-}" ] || [ "${2##*/}" = "$PRINT_LABEL" ]; } && { printf '%s\n' "$PRINT"; exit 0; }
exit 113
EOF
cat > "$T/stub/open" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >> "$OPEN_LOG"
EOF
chmod +x "$T/stub/launchctl" "$T/stub/open"
run_restart() { PATH="$T/stub:$PATH" OPEN_LOG="$T/open.log" PRINT="$1" PRINT_LABEL="${2:-}" sh "$app/Contents/Resources/restart-agent.sh"; }
app_print="$(printf '\tparent bundle identifier = %s' "$IDENTITY_RDNS")"
: > "$T/open.log"
o="$(run_restart "")"
case "$o" in *"no app agent is loaded"*) ok "fresh install: nothing restarted" ;; *) bad "fresh install: $o" ;; esac
o="$(run_restart "$(printf '\tprogram = /Users/example/Library/Application Support/dictation/dictation')" "$IDENTITY_RDNS")"
case "$o" in *"no app agent is loaded"*) ok "bare install holds its label: left alone" ;; *) bad "bare install: $o" ;; esac
check "open not called so far" "$(wc -l < "$T/open.log" | tr -d ' ')" "0"
xattr -w com.apple.quarantine '0181;6b0f7c03;Homebrew Cask;' "$app"
o="$(run_restart "$app_print" "$IDENTITY_RDNS.agent")"
case "$o" in *"not approved yet"*) ok "upgrade without the carried approval: not started" ;; *) bad "unapproved upgrade: $o" ;; esac
check "open still not called" "$(wc -l < "$T/open.log" | tr -d ' ')" "0"
xattr -w com.apple.quarantine '01c1;6b0f7c03;Homebrew Cask;' "$app"
o="$(run_restart "$app_print" "$IDENTITY_RDNS.agent")"
check "approved upgrade of the agent: open called once" "$(wc -l < "$T/open.log" | tr -d ' ')" "1"
app_real="$(cd "$app" && pwd -P)"
case "$(cat "$T/open.log")" in *"-n -g -a $app_real --args app restart --wait-seconds 900"*) ok "open starts the new app's restart" ;; *) bad "open args: $(cat "$T/open.log")" ;; esac
: > "$T/open.log"
o="$(run_restart "$app_print" "$IDENTITY_RDNS.agent.b")"
check "approved upgrade of the agent in slot B: open called once" "$(wc -l < "$T/open.log" | tr -d ' ')" "1"
: > "$T/open.log"
o="$(run_restart "$app_print" "$IDENTITY_RDNS")"
check "approved upgrade from a 6.13.x agent (on the bare label): open called once" "$(wc -l < "$T/open.log" | tr -d ' ')" "1"

# The cask has no install steps: Homebrew 7 runs them in its sandbox, where `open` cannot reach LaunchServices, and
# carries the approval only after them (item 132); the running agent's bundle watch starts the new app instead.
cask="$root/packaging/templates/homebrew/Casks/cask.rb"
if grep -Eq '^[[:space:]]*(postflight|preflight|postflight_steps|preflight_steps)\b' "$cask"; then bad "the cask template has install steps again"; else ok "the cask template has no install steps"; fi

if [ "$fail" -eq 0 ]; then echo "test-app-bundle: all checks passed"; else echo "test-app-bundle: FAILED"; fi
exit "$fail"

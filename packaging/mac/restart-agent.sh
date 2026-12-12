#!/bin/sh
# restart-agent.sh -- installed as <app>/Contents/Resources/restart-agent.sh: hand the dictation to the app now in the
# bundle after an upgrade, run by hand with /bin/sh (a person, or a fleet tool). Always exits 0.
#
# It is not the cask's postflight any more (item 132, 2026-12-12). Homebrew 7 runs a cask's install steps inside its
# sandbox, where `open` cannot reach LaunchServices (`kLSUnknownErr` -10810, the lookup of launchservicesd denied),
# and on an upgrade it writes the carried approval (quarantine flag 0x40) only after those steps, so this script
# stopped at its approval check on every upgrade and the agent was never asked. The running agent watches its own
# bundle instead and asks the new app itself, at once (app_bundle.rs, watch_bundle and check_replaced).
#
# What it does: when one of the app's agents is loaded (any label whose plist the bundle carries: slot <rdns>.agent or
# <rdns>.agent.b, or a 6.13.x agent on <rdns>, the bare install's label), it starts the new app's
# `dictation app restart` through `open` (SMAppService refuses to unregister for a process run from a shell, and the
# app launched as itself may). That waits for a
# dictation being recorded to end (at most 900 s) and hands over, make before break, to the slot the running agent
# does not hold; the grants and the Open Anyway approval carry over because the signature's requirement is
# unchanged. `open` returns at once.
#
# It executes the app only when the person's approval applies to the new bundle (no quarantine, or Homebrew's
# carried user-approved flag 0x40). Otherwise, as on a fresh install, executing it would show Gatekeeper's dialog:
# nothing runs, and the person opens the app once.
label="com.vanjobber.dictation"
app="$(cd "$(dirname "$0")/../.." && pwd -P)"
app_agent=""
# The labels are the ones this bundle declares (Contents/Library/LaunchAgents, one plist per label: both slots and the
# 6.13.x agent's), not a list kept here, so a slot added to the bundle needs no change here. Not the app's own
# `app status`: the binary may not run before the approval check below.
for p in "$app"/Contents/Library/LaunchAgents/*.plist; do
  [ -e "$p" ] || continue
  l="$(basename "$p" .plist)"
  case "$(launchctl print "gui/$(id -u)/$l" 2>/dev/null)" in
    *"parent bundle identifier = $label"*) app_agent="$l"; break ;;
  esac
done
if [ -z "$app_agent" ]; then
  echo "restart-agent: no app agent is loaded (a fresh install, or the bare install runs); open the app to set it up"
  exit 0
fi
flags="$(xattr -p com.apple.quarantine "$app" 2>/dev/null | cut -d';' -f1)"
if [ -n "$flags" ] && [ $(( 0x$flags & 0x40 )) -eq 0 ]; then
  echo "restart-agent: $app is not approved yet (quarantine $flags): open it once; the agent restarts then"
  exit 0
fi
if open -n -g -a "$app" --args app restart --wait-seconds 900; then
  echo "restart-agent: $app restarts its agent (after any dictation being recorded)"
else
  echo "restart-agent: could not start $app; the new version starts when the app is opened"
fi
exit 0

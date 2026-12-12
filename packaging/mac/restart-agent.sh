#!/bin/sh
# restart-agent.sh -- installed as <app>/Contents/Resources/restart-agent.sh; the Homebrew cask's postflight runs it
# with /bin/sh after every install and upgrade. Always exits 0: an install or upgrade never fails on this step.
#
# On an upgrade (the label is already the app's own SMAppService agent) the agent must be registered again: launchd
# resolves the agent's program through Background Task Management's record of the bundle, and once Homebrew has
# replaced the bundle a plain restart fails ("copy_bundle_path ... Invalid or missing Program", exit 78; seen in the
# 2026-12-01 rehearsal). So it starts the new app's `dictation app restart` through `open` (SMAppService refuses to
# unregister for a process run from a shell, and the app launched as itself may), which waits for a dictation being
# recorded to end (at most 900 s), unregisters the old agent and registers it again; the
# grants and the Open Anyway approval carry over because the signature's requirement is unchanged. `open` returns at
# once, so brew does not wait for that.
#
# It executes the app only when Homebrew carried the person's approval to the new bundle (the quarantine's
# user-approved flag, 0x40; cask/quarantine.rb inherit_user_approval!, done only when the designated requirement
# matches). Otherwise, as on a fresh install, executing it would show Gatekeeper's dialog mid-install: nothing runs,
# and the person opens the app once.
#
# The app's agent is the label com.vanjobber.dictation.agent; a 6.13.x app's agent held com.vanjobber.dictation (the bare
# install's label), and the new app's `app restart` hands that one over to its own agent, make before break.
label="com.vanjobber.dictation"
app="$(cd "$(dirname "$0")/../.." && pwd -P)"
app_agent=""
for l in "$label.agent" "$label"; do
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

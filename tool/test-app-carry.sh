#!/usr/bin/env bash
# shellcheck disable=SC2016,SC2034  # check() conditions are single-quoted on purpose: they expand when check() evals them (so their variables look unused)
# test-app-carry -- a family Mac's move from the bare install to the app keeps its settings, or does not happen
# (item 805, 2026-12-22).
#
# WHAT HAPPENED. A bare install can name its customizations through its LaunchAgent plist (DICTATION_SNIPPETS_FILE and
# the rest, pointing into a data folder, and DICTATION_ORCA_SPEECH_PORT=0). The app's agent starts from the bundle's
# own plist and sees none of them, so on the first such move (2026-12-22) the agent would have read the built-in lists
# and opened the speech listener; `dictation config adopt` was run by hand first.
#
# WHAT IT CHECKS, through the shipped binary's `dictation app carry` (the step the handover runs before it switches,
# app_bundle.rs carry_bare_settings): the plist is written with the variables such an install sets (VARS below; a
# private deploy's test checks that its own plist uses no other); `--dry-run` writes nothing; `--apply`
# makes `config effective --values-only` with no environment byte-identical to what the bare install read through
# its variables, seeds hotkeys.toml, and records `[orca_speech] port = "0"`, which `config check` accepts; a second
# run changes nothing; a config.toml the person wrote, a variable the carry cannot place, settings named only under
# another prefix and a named file that is gone each stop it (exit 2, the reason named, nothing written). The sign-in is not moved: both installs read it from
# the same state folder.
# HERMETIC: yes (scratch folders only; no launchd, no app bundle).
#
# Run: bash tool/test-app-carry.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source-path=SCRIPTDIR source=lib/inkwire-bin.sh
. "$ROOT/tool/lib/inkwire-bin.sh"
# shellcheck source-path=SCRIPTDIR source=lib/test-scratch.sh
. "$ROOT/tool/lib/test-scratch.sh"
# shellcheck source-path=SCRIPTDIR source=lib/brand.sh
. "$ROOT/tool/lib/brand.sh"
inkwire_bin_resolve "$ROOT" || exit 1

W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
PASS=0; FAIL=0
check() { if eval "$2"; then PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; else FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; fi; }
unset DICTATION_SNIPPETS_FILE DICTATION_CUSTOM_SPELLING_FILE DICTATION_KEYTERMS_FILE DICTATION_KEYTERMS_COMMON_FILE \
  DICTATION_KEYTERMS_CONTACTS_FILE DICTATION_POLISH_FILE DICTATION_HOTKEYS_FILE DICTATION_ORCA_SPEECH_PORT

# A family Mac's data folder: the shipped examples plus a fixture snippet and key term (they differ from the built-in
# defaults, so an empty carry could not pass), and its contact names in the settings folder, as the deploy puts them.
D="$W/data"; mkdir -p "$D"
cp "$ROOT/examples/snippets.toml" "$ROOT/examples/custom-spelling.toml" "$ROOT/examples/polish.toml" "$ROOT/examples/keyterms.toml" "$D/"
printf '\n[[snippet]]\ntrigger = ";;fixture"\ntext = "a fixture snippet"\n' >>"$D/snippets.toml"
printf 'schema = 1\n[[keyterm]]\nterm = "Quixotron"\nkind = "term"\n' >"$D/keyterms-common.toml"
printf '# hotkeys.toml\nschema = 1\n' >"$D/hotkeys.toml"
contacts() { mkdir -p "$1"; printf 'schema = 1\n[[keyterm]]\nterm = "Wrenna Halvorsen"\nkind = "name"\n' >"$1/keyterms-contacts.toml"; }

# The variables such a bare plist sets, with this run's files (VARS: another set, for a deploy's own test).
vars="${VARS:-DICTATION_SNIPPETS_FILE DICTATION_CUSTOM_SPELLING_FILE DICTATION_POLISH_FILE DICTATION_HOTKEYS_FILE DICTATION_KEYTERMS_COMMON_FILE DICTATION_KEYTERMS_FILE DICTATION_ORCA_SPEECH_PORT}"
value_of() {
  case "$1" in
    DICTATION_SNIPPETS_FILE) echo "$D/snippets.toml" ;;
    DICTATION_CUSTOM_SPELLING_FILE) echo "$D/custom-spelling.toml" ;;
    DICTATION_POLISH_FILE) echo "$D/polish.toml" ;;
    DICTATION_HOTKEYS_FILE) echo "$D/hotkeys.toml" ;;
    DICTATION_KEYTERMS_COMMON_FILE) echo "$D/keyterms-common.toml" ;;
    DICTATION_KEYTERMS_FILE) echo "$D/keyterms.toml" ;;
    DICTATION_ORCA_SPEECH_PORT) echo 0 ;;
    *) echo "UNHANDLED" ;;
  esac
}
P="$W/$IDENTITY_RDNS.plist"
plist() { # plist FILE [EXTRA_NAME EXTRA_VALUE]
  { printf '<?xml version="1.0" encoding="UTF-8"?>\n<plist version="1.0"><dict><key>Label</key><string>%s</string>\n<key>EnvironmentVariables</key><dict>\n' "$IDENTITY_RDNS"
    printf '<key>PATH</key><string>/opt/homebrew/bin:/usr/bin:/bin</string>\n'
    for v in $vars; do printf '<key>%s</key><string>%s</string>\n' "$v" "$(value_of "$v")"; done
    [ $# -ge 3 ] && printf '<key>%s</key><string>%s</string>\n' "$2" "$3"
    printf '</dict></dict></plist>\n'; } >"$1"
  plutil -lint "$1" >/dev/null
}
plist "$P"
check "the plist variables are the ones this test knows ($(echo "$vars" | wc -w | tr -d ' '))" '! grep -q UNHANDLED "$P" && [ -n "$vars" ]'

echo "=== what the bare install read, through its variables ==="
contacts "$W/bare-cfg"
env_args=(); for v in $vars; do env_args+=("$v=$(value_of "$v")"); done
env DICTATION_CONFIG_DIR="$W/bare-cfg" DICTATION_STATE_DIR="$W/state" "${env_args[@]}" "$BIN" config effective --values-only >"$W/bare.txt"
check "the bare install reads the fixture snippet and key term" 'grep -q ";;fixture" "$W/bare.txt" && grep -q Quixotron "$W/bare.txt"'

echo "=== app carry ==="
contacts "$W/cfg"
app() { DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" "$BIN" app "$@"; }
cfg() { DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" "$BIN" config "$@"; }
rc=0; out="$(app carry --plist "$P" --dry-run 2>&1)" || rc=$?
check "--dry-run says what it would do and writes nothing" '[ "$rc" = 0 ] && grep -q "^would carry" <<<"$out" && [ ! -e "$W/cfg/config.toml" ] && [ ! -e "$W/cfg/hotkeys.toml" ]'
rc=0; out="$(app carry --plist "$P" --apply 2>&1)" || rc=$?
check "--apply carries (exit $rc)" '[ "$rc" = 0 ] && grep -q "^carried the bare install" <<<"$out"'
cfg effective --values-only >"$W/app.txt"
check "the app reads byte for byte what the bare install read" 'cmp -s "$W/bare.txt" "$W/app.txt"'
check "hotkeys.toml seeded from the bare install's file" 'cmp -s "$D/hotkeys.toml" "$W/cfg/hotkeys.toml"'
check "the speech listener's off switch kept: [orca_speech] port = \"0\"" 'grep -A1 "^\[orca_speech\]" "$W/cfg/config.toml" | grep -qx "port = \"0\""'
rc=0; cfg check >"$W/check.json" 2>&1 || rc=$?
check "config check accepts it, no unknown key" '[ "$rc" = 0 ] && ! grep -q "unknown" "$W/check.json"'
before="$(shasum "$W/cfg/config.toml")"
rc=0; out="$(app carry --plist "$P" --apply 2>&1)" || rc=$?
check "a second run changes nothing" '[ "$rc" = 0 ] && grep -q "already says this" <<<"$out" && [ "$(shasum "$W/cfg/config.toml")" = "$before" ]'

echo "=== what stops the move ==="
contacts "$W/theirs"; printf 'version = 1\n[pill]\nplacement = "tray"\n' >"$W/theirs/config.toml"
rc=0; out="$(DICTATION_CONFIG_DIR="$W/theirs" DICTATION_STATE_DIR="$W/theirs-state" "$BIN" app carry --plist "$P" --apply 2>&1)" || rc=$?
check "a config.toml the person wrote: exit 2, untouched" '[ "$rc" = 2 ] && grep -q "nothing changed" <<<"$out" && [ "$(sed -n 3p "$W/theirs/config.toml")" = "placement = \"tray\"" ]'
plist "$W/extra.plist" DICTATION_SWAY_HOST somewhere
rc=0; out="$(DICTATION_CONFIG_DIR="$W/x1" DICTATION_STATE_DIR="$W/x1s" "$BIN" app carry --plist "$W/extra.plist" --apply 2>&1)" || rc=$?
check "a variable it cannot carry: exit 2, named, nothing written" '[ "$rc" = 2 ] && grep -q DICTATION_SWAY_HOST <<<"$out" && [ ! -e "$W/x1/config.toml" ]'
all="$vars"; vars=""; plist "$W/other.plist" EARLIERNAME_SNIPPETS_FILE "$D/snippets.toml"; plist "$W/none-ours.plist" SOMETHING_ELSE 1; vars="$all"
rc=0; out="$(DICTATION_CONFIG_DIR="$W/x3" DICTATION_STATE_DIR="$W/x3s" "$BIN" app carry --plist "$W/other.plist" --apply 2>&1)" || rc=$?
check "settings under another prefix only: exit 2, named, not called empty, nothing written" '[ "$rc" = 2 ] && grep -q "EARLIERNAME_SNIPPETS_FILE.*does not read" <<<"$out" && ! grep -q "nothing to carry" <<<"$out" && [ ! -e "$W/x3/config.toml" ]'
rc=0; out="$(DICTATION_CONFIG_DIR="$W/x3" DICTATION_STATE_DIR="$W/x3s" "$BIN" app carry --plist "$W/none-ours.plist" --apply 2>&1)" || rc=$?
check "a plist with nothing of the app's: exit 0, and what it left alone is named" '[ "$rc" = 0 ] && grep -q "nothing to carry (left alone, not the app.s: SOMETHING_ELSE)" <<<"$out"'
mv "$D/polish.toml" "$D/polish.gone"
rc=0; out="$(DICTATION_CONFIG_DIR="$W/x2" DICTATION_STATE_DIR="$W/x2s" "$BIN" app carry --plist "$P" --apply 2>&1)" || rc=$?
check "a named file that is gone: exit 2, named" '[ "$rc" = 2 ] && grep -q "polish.toml.*not a file" <<<"$out" && [ ! -e "$W/x2/config.toml" ]'
mv "$D/polish.gone" "$D/polish.toml"
rc=0; out="$(app carry --plist "$W/none.plist" --apply 2>&1)" || rc=$?
check "no bare plist: nothing to carry, exit 0" '[ "$rc" = 0 ] && grep -q "nothing to carry" <<<"$out"'

echo "PASS=$PASS FAIL=$FAIL"
[ "$FAIL" = 0 ]

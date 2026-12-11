#!/usr/bin/env bash
# test-starter-settings -- the public "starter settings" template (examples/starter-settings/, 2026-12-02): what a
# person gets from "Use this template", cloned as the settings folder.
#
# WHAT IS UNDER TEST (the shipped binary, scratch folders only; nothing of the live bridge)
#   - Examples only: every TOML line that is not a comment or blank is `schema = 1` (no value is set by default).
#   - The template, cloned as a settings folder, is clean: `config check` exits 0 and reads its files.
#   - schemas/*.schema.json are exactly what `dictation add <kind> --schema` prints (no drift).
#   - Its .gitignore keeps the per-computer and app-written files out of git (*.local.toml, the switch files, the
#     sign-in folder, sync-conflict copies) and nothing of the person's.
#   - `dictation add` in a clone with an upstream writes one file per entry, commits and pushes it.
#   - Its polish models (the built-in ones under it) end with gpt-6-luna, the only one ChatGPT's free plan allows, so the
#     fallback past terra and sol ends on a usable model (test-orca-speech.sh's polish-free scenario proves the fallback).
# Run: bash tool/test-starter-settings.sh
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
T="$ROOT/examples/starter-settings"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
PASS=0; FAIL=0
check() { if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi; }
unset DICTATION_SNIPPETS_FILE DICTATION_CUSTOM_SPELLING_FILE DICTATION_KEYTERMS_FILE DICTATION_KEYTERMS_COMMON_FILE \
  DICTATION_KEYTERMS_CONTACTS_FILE DICTATION_POLISH_FILE DICTATION_HOTKEYS_FILE
git() { command git -c user.name=t -c user.email=t@example.com -c init.defaultBranch=main "$@"; }

echo "=== examples only ==="
set_lines="$(find "$T" -name '*.toml' -exec grep -vhE '^[[:space:]]*(#|$)' {} + | grep -vxE 'schema = 1' || true)"
check '[ -z "$set_lines" ]' "no TOML file sets a value but schema = 1${set_lines:+ (found: $(head -1 <<<"$set_lines"))}"

echo "=== Use this template, cloned as the settings folder ==="
mkdir -p "$W/seed"; cp -R "$T/." "$W/seed/"; mv "$W/seed/gitignore" "$W/seed/.gitignore"
git -C "$W/seed" init -q && git -C "$W/seed" add -A && git -C "$W/seed" commit -qm "from the template"
git clone -q --bare "$W/seed" "$W/origin.git"; git clone -q "$W/origin.git" "$W/settings"
S="$W/settings"
run() { DICTATION_HOST=test-box DICTATION_CONFIG_DIR="$S" DICTATION_STATE_DIR="$W/state" "$BIN" "$@"; }
rc=0; run config check >"$W/check.json" || rc=$?
check '[ "$rc" = 0 ] && [ "$(jq -r .ok "$W/check.json")" = true ]'                              "config check: clean"
check 'jq -r ".customizations.snippets.sources[]" "$W/check.json" | grep -q "$S/snippets.toml"'   "its files are read"
run polish list >"$W/polish.json"
check 'jq -e "[.models[].model] | index(\"gpt-6-luna\") != null and (.[-1] == \"gpt-6-luna\")" "$W/polish.json" >/dev/null' "its polish models end with gpt-6-luna, the free plan's model (where the fallback ends)"

echo "=== schemas match the binary ==="
for k in snippet spelling keyterm polish-style hotkey; do
  check 'cmp -s <(run add "$k" --schema | jq -S .) <(jq -S . "$T/schemas/$k.schema.json")' "schemas/$k.schema.json is \`add $k --schema\`"
done

echo "=== .gitignore ==="
ign() { mkdir -p "$S/$(dirname "$1")"; : >"$S/$1"; git -C "$S" check-ignore -q -- "$1"; }
check 'ign config.local.toml && ign snippets.local.toml && ign keyterms-contacts.toml'          "this computer's files are ignored"
check 'ign gpt-dictate && ign snippets-sway && ign chatgpt/auth.json && ign orca-speech-key'    "switch files and app-written files are ignored"
check 'ign "snippets (conflicted copy 2026-12-02).toml" && ign polish.sync-conflict-20261202-101010-ABCDEFG.toml' "sync-conflict copies are ignored"
check '! ign snippets.d/01J0000000000000000000000A-me.toml && ! ign hosts/test-box.toml && ! ign display-name' "the person's files are not"
rm -rf "$S/chatgpt" "$S"/*.local.toml "$S/keyterms-contacts.toml" "$S/gpt-dictate" "$S/snippets-sway" "$S/orca-speech-key" "$S"/*conflict* "$S/snippets.d" "$S/hosts/test-box.toml" "$S/display-name"

echo "=== dictation add in the clone ==="
rc=0; run add snippet --trigger ";;tpl" --text "From the template" --source test-bot >"$W/add.json" || rc=$?
check '[ "$rc" = 0 ] && [ "$(jq -r .git.pushed "$W/add.json")" = true ]'                         "added, committed and pushed"
check '[ "$(git -C "$W/origin.git" log -1 --format=%s)" = "add(snippet): ;;tpl" ]'               "the commit is in the repository"
check 'run config show --origin --kind snippets | grep -q "snippet \";;tpl\" .*snippets.d/"'      "and the app reads it"

echo
echo "test-starter-settings: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

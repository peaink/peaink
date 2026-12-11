#!/usr/bin/env bash
# test-settings-folder -- the settings folder on the Mac (dictation-core layers, 2026-12-01): built-in defaults
# compiled in from inkwire/examples/, the person's files layered over them, config.toml, adopt.
#
# WHAT IS UNDER TEST (the shipped binary, scratch folders only; nothing of the live bridge)
#   - A fresh settings folder runs on the built-in defaults: `config check` is clean, every customization
#     comes from "built-in", and `config effective` is what the examples say (polish styles present,
#     hotkeys all disabled, keyterms empty).
#   - Our current customizations load identically: the effective value of every customization (snippets,
#     custom spelling, keyterms, polish, hotkeys; `config effective --values-only`, each parser's own
#     rendering) is byte-identical across three ways of naming the same files: the environment overrides
#     (the exact files, no built-in entries: what every binary did before), `config adopt` pointing
#     config.toml at them, and `config adopt --copy` copying them into the settings folder. The files are
#     copies of DATA (default: the shipped examples plus a fixture snippet; this Mac's settings folder when passed,
#     and the checkout's hotkeys.toml, read only; the output shows only digests and counts, never content).
#   - adopt never overwrites and --revert removes exactly what adopt wrote.
#   - Merge rules end to end: a person's snippet replaces a built-in one, `enabled = false` hides one, a
#     spelling's `remove` drops one, an unknown key warns and is ignored.
#   - Problems: a broken file is reported as file:line:column and `config check` exits 2; a newer version
#     is refused with a message.
#   - Where the settings folder is: the default, `config folder set` (the app's setting, in the state folder),
#     DICTATION_CONFIG_DIR over it, `folder reset`; in a cloud drive, sync-conflict copies are reported and
#     never read, an iCloud placeholder is a problem (never an empty list); `init --example` copies once.
#   - Layering: a drop-in (snippets.d/) over the file, this computer's overlay (hosts/<computer>.toml) and
#     config.local.toml last; `config show --origin` names each value's file; another computer reads none of it.
#   - The app's own files (the sign-in, the speech endpoint's key, adopt's record) leave the settings folder for the
#     state folder (`config state --apply`, which the bridge runs at its start), and `--revert` puts them back.
#   - trigger_prefix_exempt: the same paths take a trigger containing a listed string ("@c", "it@") without the prefix
#   - trigger_prefix: config check, snippets lint, dictation add and the editor's snippets check|write refuse a
#     trigger without it (the built-in snippets aside), and a write that leaves the key out keeps it.
# Run: bash tool/test-settings-folder.sh [DATA_DIR HOTKEYS_FILE]
# shellcheck disable=SC2016,SC2034  # check() evals each condition later (single-quoted on purpose), so rc is read there
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
HK="${2:-$ROOT/examples/hotkeys.toml}"
W="$(mktemp -d)"
# DATA: a folder of customization files, read only (pass this Mac's settings folder to test the owner's own; chezmoi
# applies them there from the private dotfiles, and this repository holds none since 2026-12-02). Default, so a suite
# never reads a live folder: the shipped examples plus one fixture snippet, so the control below (they differ from
# the built-in defaults) still means something.
DATA="${1:-}"
if [ -z "$DATA" ] || [ ! -f "$DATA/snippets.toml" ]; then
  DATA="$W/own"; mkdir -p "$DATA"
  cp "$ROOT/examples/snippets.toml" "$ROOT/examples/custom-spelling.toml" "$ROOT/examples/polish.toml" "$ROOT/examples/keyterms.toml" "$DATA/"
  printf '\n[[snippet]]\ntrigger = ";;fixture"\ntext = "a fixture snippet"\n' >>"$DATA/snippets.toml"
fi
trap 'rm -rf "$W"' EXIT
PASS=0; FAIL=0
check() {  # condition description
  if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi
}
# No environment override of a customization leaks in from the caller.
unset DICTATION_SNIPPETS_FILE DICTATION_CUSTOM_SPELLING_FILE DICTATION_KEYTERMS_FILE DICTATION_KEYTERMS_COMMON_FILE \
  DICTATION_KEYTERMS_CONTACTS_FILE DICTATION_POLISH_FILE DICTATION_HOTKEYS_FILE
cfg() { DICTATION_CONFIG_DIR="$1" DICTATION_STATE_DIR="$1.state" "$BIN" config "${@:2}"; }  # each folder its own state folder (adopt's record)

echo "=== a fresh settings folder runs on the built-in defaults ==="
mkdir -p "$W/fresh"
rc=0; cfg "$W/fresh" check >"$W/check.json" 2>"$W/err" || rc=$?
check '[ "$rc" = 0 ] && [ "$(jq -r .ok "$W/check.json")" = true ]'                          "config check: clean"
check '[ "$(jq -r "[.customizations[].sources] | flatten | unique | join(\",\")" "$W/check.json")" = built-in ]' "every customization from built-in only"
cfg "$W/fresh" effective --values-only >"$W/fresh.txt"
check 'grep -q "id: \"structured\"" "$W/fresh.txt"'                                         "the built-in polish styles (never raw text)"
sed -n '/^# hotkeys$/,/^# [a-z_]*$/p' "$W/fresh.txt" >"$W/fresh-hotkeys.txt" # the hotkeys section only (devices has its own enabled)
check 'grep -q "enabled: false" "$W/fresh-hotkeys.txt" && ! grep -q "enabled: true" "$W/fresh-hotkeys.txt"' "the built-in hotkey is disabled: nothing registers"
check 'sed -n "/^# devices$/,\$p" "$W/fresh.txt" | grep -q "vendor: 11427"'                  "the built-in device catalog is read (the DJI receiver's profile)"
check '[ -z "$(ls -A "$W/fresh")" ]'                                                        "reading writes nothing into the folder"

echo "=== our customizations load identically three ways ($(basename "$DATA")) ==="
mkdir -p "$W/data"
for f in snippets.toml custom-spelling.toml keyterms-common.toml keyterms.toml keyterms-contacts.toml polish.toml; do
  [ -f "$DATA/$f" ] && cp "$DATA/$f" "$W/data/$f"
done
cp "$HK" "$W/data/hotkeys.toml"
[ -f "$W/data/keyterms-contacts.toml" ] || printf 'schema = 1\n' >"$W/data/keyterms-contacts.toml"
D="$W/data"
DICTATION_CONFIG_DIR="$W/env" DICTATION_SNIPPETS_FILE="$D/snippets.toml" DICTATION_CUSTOM_SPELLING_FILE="$D/custom-spelling.toml" \
  DICTATION_KEYTERMS_COMMON_FILE="$D/keyterms-common.toml" DICTATION_KEYTERMS_FILE="$D/keyterms.toml" \
  DICTATION_KEYTERMS_CONTACTS_FILE="$D/keyterms-contacts.toml" DICTATION_POLISH_FILE="$D/polish.toml" DICTATION_HOTKEYS_FILE="$D/hotkeys.toml" \
  "$BIN" config effective --values-only >"$W/env.txt"
mkdir -p "$W/point"; cp "$D/keyterms-contacts.toml" "$W/point/"
rc=0; cfg "$W/point" adopt --from "$D" --hotkeys "$D/hotkeys.toml" --dry-run >"$W/dry.json" || rc=$?
check '[ "$rc" = 0 ] && [ ! -e "$W/point/config.toml" ]'                                    "adopt --dry-run writes nothing"
rc=0; cfg "$W/point" adopt --from "$D" --hotkeys "$D/hotkeys.toml" --apply >"$W/apply.json" || rc=$?
check '[ "$rc" = 0 ] && grep -q "^snippets = false" "$W/point/config.toml" && grep -q "^\[files\]" "$W/point/config.toml"' "adopt points config.toml at the files, built-in entries off"
cfg "$W/point" effective --values-only >"$W/point.txt"
mkdir -p "$W/copy"; cp "$D/keyterms-contacts.toml" "$W/copy/"
cfg "$W/copy" adopt --from "$D" --hotkeys "$D/hotkeys.toml" --copy --apply >/dev/null
cfg "$W/copy" effective --values-only >"$W/copy.txt"
sha() { shasum -a 256 "$1" | cut -c1-16; }
echo "        effective: env $(sha "$W/env.txt"), point $(sha "$W/point.txt"), copy $(sha "$W/copy.txt"); $(grep -c '^# ' "$W/env.txt") customizations, $(wc -c <"$W/env.txt" | tr -d ' ') bytes"
check '! grep -q "^ERROR" "$W/env.txt"'                                                     "every customization parses"
check 'cmp -s "$W/env.txt" "$W/point.txt"'                                                  "adopt (point): byte-identical to the exact files"
check 'cmp -s "$W/env.txt" "$W/copy.txt"'                                                   "adopt --copy: byte-identical too"
check 'cmp -s "$D/snippets.toml" "$W/copy/snippets.toml" && [ -f "$D/snippets.toml" ]'       "copied, never moved"
check '! cmp -s "$W/env.txt" "$W/fresh.txt"'                                                "control: the built-in defaults differ from them"

echo "=== adopt never overwrites; --revert removes exactly its own ==="
rc=0; cfg "$W/point" adopt --from "$D" --hotkeys "$D/hotkeys.toml" --apply >/dev/null || rc=$?
check '[ "$rc" = 0 ]'                                                                       "a second adopt is a no-op"
mkdir -p "$W/theirs"; printf 'version = 1\n' >"$W/theirs/config.toml"
rc=0; cfg "$W/theirs" adopt --from "$D" --apply >/dev/null || rc=$?
check '[ "$rc" = 2 ] && [ "$(cat "$W/theirs/config.toml")" = "version = 1" ]'               "a config.toml adopt did not write is refused, untouched"
printf '\n# edited\n' >>"$W/copy/polish.toml"
rc=0; cfg "$W/copy" adopt --revert >"$W/revert.json" || rc=$?
check '[ "$rc" = 0 ] && [ -f "$W/copy/polish.toml" ] && [ ! -e "$W/copy/snippets.toml" ] && [ ! -e "$W/copy/config.toml" ]' "revert: an edited copy kept, the rest and config.toml removed"
check '[ "$(jq -r ".refused | length" "$W/revert.json")" = 1 ]'                            "revert names the file it kept"
cfg "$W/point" adopt --revert >/dev/null
check '[ ! -e "$W/point/config.toml" ] && [ ! -e "$W/point/adopted.json" ]'                  "revert of a point adopt leaves the folder as it was"

echo "=== merge rules end to end ==="
mkdir -p "$W/merge"
cat >"$W/merge/snippets.toml" <<'EOF'
schema = 1
[[snippet]]
trigger = ';;shrug'
text = 'MINE'
colour = 'red'
[[snippet]]
trigger = ';;mail'
enabled = false
EOF
cat >"$W/merge/custom-spelling.toml" <<'EOF'
schema = 1
remove = ["macOS"]
[[term]]
replace = "Zed Example"
heard = ["zed example"]
EOF
cfg "$W/merge" effective --kind snippets --values-only >"$W/m-snip.txt"
cfg "$W/merge" effective --kind custom_spelling --values-only >"$W/m-cs.txt"
check 'grep -q "\"MINE\"" "$W/m-snip.txt" && ! grep -q "alex@example.com" "$W/m-snip.txt" && grep -q ";;sig" "$W/m-snip.txt"' "a snippet replaced, one hidden, the rest kept"
check 'grep -q "Zed Example" "$W/m-cs.txt" && grep -q "GitHub" "$W/m-cs.txt" && ! grep -q "macOS" "$W/m-cs.txt"' "spellings: added, kept, one removed"
cfg "$W/merge" check >"$W/m-check.json" || true
check 'jq -r ".customizations.snippets.warnings[]" "$W/m-check.json" | grep -q "unknown key \`colour\` in snippet 1"' "an unknown key warns (ignored)"

echo "=== problems carry file:line:column ==="
printf 'schema = 1\n[[snippet]]\ntrigger = = 1\n' >"$W/merge/snippets.toml"
rc=0; cfg "$W/merge" check >"$W/bad.json" || rc=$?
check '[ "$rc" = 2 ] && jq -r .customizations.snippets.problem "$W/bad.json" | grep -q "snippets.toml:3:11: "' "a broken file: exit 2 and snippets.toml:3:11"
printf 'schema = 2\n' >"$W/merge/snippets.toml"
cfg "$W/merge" check >"$W/new.json" || true
check 'jq -r .customizations.snippets.problem "$W/new.json" | grep -q "snippets.toml:1:1: version 2 was written by a newer build"' "a newer version is refused, with where"
printf '[builtin]\nsnippets = "no"\n' >"$W/merge/config.toml"
rc=0; cfg "$W/merge" check >"$W/cfgbad.json" || rc=$?
check '[ "$rc" = 2 ] && jq -r .config.problem "$W/cfgbad.json" | grep -q "config.toml:1:1: builtin.snippets must be true or false"' "a wrong config.toml value: exit 2, with where"

echo "=== where the settings folder is: DICTATION_CONFIG_DIR, the app's setting, the default (dictation-core folders) ==="
H="$W/home"; mkdir -p "$H/state" "$W/clone"
at() { env -u DICTATION_CONFIG_DIR HOME="$H" DICTATION_STATE_DIR="$H/state" "$BIN" config "$@"; }
at path >"$W/p0.json"
check '[ "$(jq -r .dir_source "$W/p0.json")" = default ] && [ "$(jq -r .dir "$W/p0.json")" = "$H/.config/dictation" ]' "no setting: the default folder"
rc=0; at folder set "$W/clone" >"$W/fs.json" || rc=$?
check '[ "$rc" = 0 ] && [ "$(cat "$H/state/settings-folder")" = "$W/clone" ]'           "config folder set: stored in the state folder"
at path >"$W/p1.json"
check '[ "$(jq -r .dir_source "$W/p1.json")" = setting ] && [ "$(jq -r .dir "$W/p1.json")" = "$W/clone" ]' "the setting moves the settings folder"
check '[ "$(env HOME="$H" DICTATION_STATE_DIR="$H/state" DICTATION_CONFIG_DIR="$W/env" "$BIN" config path | jq -r .dir_source)" = env ]' "DICTATION_CONFIG_DIR wins over the setting"
rc=0; at folder set "$W/no-such-folder" >/dev/null || rc=$?
check '[ "$rc" = 2 ] && [ "$(cat "$H/state/settings-folder")" = "$W/clone" ]'            "a missing folder is refused; the setting stays"
at init --example snippets >/dev/null
printf 'schema = 1\n[[snippet]]\ntrigger = ";;x"\ntext = "LOSER"\n' >"$W/clone/snippets 2.toml"
printf 'schema = 1\n' >"$W/clone/polish.sync-conflict-20261202-101010-ABCDEFG.toml"
at check >"$W/sync.json" || true
check '[ "$(jq ".sync | length" "$W/sync.json")" = 2 ] && jq -r ".sync[]" "$W/sync.json" | grep -q "copy of snippets.toml"' "sync-conflict copies are reported (iCloud, Syncthing)"
check '! at effective --kind snippets --values-only | grep -q LOSER'                      "a conflict copy is never read"
: >"$W/clone/.custom-spelling.toml.icloud"
rc=0; at check >"$W/stub.json" || rc=$?
check '[ "$rc" = 2 ] && jq -r .customizations.custom_spelling.problem "$W/stub.json" | grep -q "not downloaded"' "an iCloud placeholder is a problem, never an empty list"
rm "$W/clone/.custom-spelling.toml.icloud"
rc=0; at init --example snippets >"$W/init2.json" || rc=$?
check '[ "$rc" = 0 ] && [ "$(jq ".kept_existing | length" "$W/init2.json")" = 1 ]'         "config init --example copies once, never over a file"
echo "=== the app's own files leave the settings folder (config state) ==="
mkdir -p "$W/clone/chatgpt"; echo token >"$W/clone/chatgpt/auth.json"; echo k >"$W/clone/orca-speech-key"
rc=0; at state --apply >"$W/st.json" || rc=$?
check '[ "$rc" = 0 ] && [ -f "$H/state/chatgpt/auth.json" ] && [ -f "$H/state/orca-speech-key" ] && [ ! -e "$W/clone/chatgpt" ] && [ -f "$W/clone/snippets.toml" ]' "config state: the sign-in and the key move to the state folder, the person's files stay"
check '[ "$(jq -r ".report.moved | join(\",\")" "$W/st.json")" = "chatgpt,orca-speech-key" ]' "it names what it moved"
rc=0; at state --revert >/dev/null || rc=$?
check '[ "$rc" = 0 ] && [ -f "$W/clone/chatgpt/auth.json" ] && [ ! -e "$H/state/chatgpt" ]'   "config state --revert puts them back (a rollback to an older build)"
rm -rf "$W/clone/chatgpt" "$W/clone/orca-speech-key"
at folder reset >/dev/null
check '[ "$(at path | jq -r .dir_source)" = default ] && [ ! -e "$H/state/settings-folder" ]' "config folder reset: the default again"

echo "=== layering: drop-ins, this computer's overlay, the local file; config show --origin ==="
L="$W/layers"; mkdir -p "$L/snippets.d" "$L/hosts" "$L.state"
printf 'schema = 1\n[[snippet]]\ntrigger = ";;a"\ntext = "file"\n' >"$L/snippets.toml"
printf 'schema = 1\n[[snippet]]\ntrigger = ";;a"\ntext = "dropin"\n' >"$L/snippets.d/01J0000000000000000000000A-term-keeper.toml"
printf '[delivery]\nsway_host = "host.example.com"\n[snippets]\nschema = 1\n[[snippets.snippet]]\ntrigger = ";;h"\ntext = "host"\n' >"$L/hosts/test-box.toml"
printf '[delivery]\nsway_host = "local.example.com"\n' >"$L/config.local.toml"
show() { DICTATION_HOST="${HOSTNAME_FOR_TEST:-test-box}" DICTATION_CONFIG_DIR="$L" DICTATION_STATE_DIR="$L.state" "$BIN" config show "$@"; }
show --origin >"$W/show.txt"
check 'grep -q "^snippet \";;a\" .*<- .*snippets.d/01J0000000000000000000000A-term-keeper.toml" "$W/show.txt"' "a drop-in's entry wins over the file's, and says so"
check 'grep -q "^snippet \";;h\" .*<- .*hosts/test-box.toml \[snippets\]" "$W/show.txt"'   "this computer's overlay adds its entry"
check 'grep -q "^delivery.sway_host = \"local.example.com\" .*<- .*config.local.toml" "$W/show.txt"' "config.local.toml is the last layer"
check '! HOSTNAME_FOR_TEST=other-box show | grep -q ";;h"'                                    "another computer reads none of it"
check '[ "$(show --json | jq ".precedence | length")" = 7 ]'                                   "show --json carries the one precedence chain"

echo "=== trigger_prefix: every trigger the person writes starts with it ==="
P="$W/prefix"; mkdir -p "$P/snippets.d" "$P.state"
printf 'schema = 1\ntrigger_prefix = "$"\n[[snippet]]\ntrigger = "$ok"\ntext = "fine"\n[[snippet]]\ntrigger = "nope"\ntext = "old"\n' >"$P/snippets.toml"
printf 'schema = 1\n[[snippet]]\ntrigger = ";;bad"\ntext = "dropin"\n' >"$P/snippets.d/01-bot.toml"
pc() { DICTATION_HOST=test-box DICTATION_CONFIG_DIR="$P" DICTATION_STATE_DIR="$P.state" DICTATION_APPLE_TR_DB="$P.state/none.db" "$BIN" "$@"; }
rc=0; pc config check >"$W/pc.json" || rc=$?
check '[ "$rc" = 2 ] && jq -r .customizations.snippets.problem "$W/pc.json" | grep -q "snippets.d/01-bot.toml: snippet trigger \";;bad\" does not start with trigger_prefix \"\$\""' "config check names each trigger without the prefix and its file"
check 'jq -r .customizations.snippets.problem "$W/pc.json" | grep -q "\"nope\"" && ! jq -r .customizations.snippets.problem "$W/pc.json" | grep -q ";;shrug"' "the person's own file too; the built-in snippets are not checked"
rc=0; pc snippets lint --file "$P/snippets.toml" 2>"$W/lint.err" >/dev/null || rc=$?
check '[ "$rc" = 2 ] && grep -q "\"nope\" does not start with trigger_prefix" "$W/lint.err"'     "snippets lint refuses it"
rc=0; pc add snippet --trigger ";;x" --text X --source t >"$W/add.json" || rc=$?
check '[ "$rc" = 2 ] && grep -q "trigger_prefix" "$W/add.json" && [ "$(ls "$P/snippets.d" | wc -l | tr -d " ")" = 1 ]' "dictation add refuses a new trigger without it and writes nothing"
rc=0; pc add snippet --trigger '$x' --text X --source t >/dev/null || rc=$?
check '[ "$rc" = 0 ]'                                                                        "and takes one with it (old entries do not block it)"
pc snippets export --file "$P/snippets.toml" >"$W/exp.json"
check '[ "$(jq -r .trigger_prefix "$W/exp.json")" = "\$" ]'                                  "snippets export carries the file's trigger_prefix"
# A client that leaves the key out (an older editor page) keeps it; an entry without the prefix is refused.
jq -c 'del(.trigger_prefix) | .expect_digest = .digest | .entries |= map(select(.trigger != "nope"))' "$W/exp.json" | pc snippets write --file "$P/snippets.toml" >"$W/w.json"
check '[ "$(jq -r .ok "$W/w.json")" = true ] && grep -q "^trigger_prefix = \"\\\$\"" "$P/snippets.toml" && ! grep -q nope "$P/snippets.toml"' "snippets write keeps the key when the editor leaves it out"
pc snippets export --file "$P/snippets.toml" | jq -c '.expect_digest = .digest | .entries += [{"trigger": ";;y", "text": "y", "apple": false, "expand": true, "match": "immediate", "quiet": 0}]' >"$W/bad.json"
rc=0; pc snippets write --file "$P/snippets.toml" <"$W/bad.json" >"$W/w2.json" || rc=$?
check '[ "$rc" = 2 ] && jq -r ".errors[]" "$W/w2.json" | grep -q "\";;y\".*trigger_prefix" && ! grep -q ";;y" "$P/snippets.toml"' "snippets write refuses an entry without it (the Snippets editor's save)"
rc=0; pc snippets check <"$W/bad.json" >"$W/c.json" || rc=$?
check '[ "$rc" = 1 ] && jq -r ".entries[-1].errors[]" "$W/c.json" | grep -q trigger_prefix'   "snippets check marks the entry live (the editor's check)"
printf 'schema = 1\n[[snippet]]\ntrigger = "nope"\ntext = "x"\n' >"$W/elsewhere.toml"
check 'pc snippets lint --file "$W/elsewhere.toml" >/dev/null 2>&1'                          "a file outside the settings folder answers to its own key only"

echo "=== trigger_prefix_exempt: a trigger containing a listed string needs no prefix ==="
X="$W/exempt"; mkdir -p "$X" "$X.state"
printf 'schema = 1\ntrigger_prefix = "$"\ntrigger_prefix_exempt = ["@"]\n[[snippet]]\ntrigger = "@c"\ntext = "c"\n[[snippet]]\ntrigger = "it@"\ntext = "i"\n[[snippet]]\ntrigger = "$ok"\ntext = "fine"\n' >"$X/snippets.toml"
px() { DICTATION_HOST=test-box DICTATION_CONFIG_DIR="$X" DICTATION_STATE_DIR="$X.state" DICTATION_APPLE_TR_DB="$X.state/none.db" "$BIN" "$@"; }
rc=0; px config check >"$W/xc.json" || rc=$?
check '[ "$(jq -r .customizations.snippets.ok "$W/xc.json")" = true ]'                         "config check takes @c and it@ (exempt) beside \$ok"
check 'px snippets lint --file "$X/snippets.toml" >/dev/null 2>"$W/xlint.err"'                 "snippets lint takes them"
rc=0; px add snippet --trigger "hello@" --text H --source t >/dev/null || rc=$?
check '[ "$rc" = 0 ]'                                                                        "dictation add takes a new exempt trigger"
rc=0; px add snippet --trigger "plain" --text P --source t >"$W/xadd.json" 2>/dev/null || rc=$?
check '[ "$rc" = 2 ] && grep -q "or contain one of trigger_prefix_exempt" "$W/xadd.json"'    "and still refuses one that is neither prefixed nor exempt, naming the exemption"
px snippets export --file "$X/snippets.toml" >"$W/xexp.json"
check '[ "$(jq -c .trigger_prefix_exempt "$W/xexp.json")" = "[\"@\"]" ]'                      "snippets export carries the file's trigger_prefix_exempt"
jq -c 'del(.trigger_prefix_exempt) | .expect_digest = .digest' "$W/xexp.json" | px snippets write --file "$X/snippets.toml" >"$W/xw.json"
check '[ "$(jq -r .ok "$W/xw.json")" = true ] && grep -q "^trigger_prefix_exempt = \[\"@\"\]" "$X/snippets.toml"' "snippets write keeps the exemption when the editor leaves it out"
px snippets export --file "$X/snippets.toml" | jq -c '.expect_digest = .digest | .entries += [{"trigger": "pt@", "text": "p", "apple": false, "expand": true, "match": "word", "quiet": 0}]' >"$W/xok.json"
rc=0; px snippets check <"$W/xok.json" >"$W/xcheck.json" || rc=$?
check '[ "$rc" = 0 ]'                                                                        "snippets check (the editor's) takes a new exempt entry"
rc=0; px snippets write --file "$X/snippets.toml" <"$W/xok.json" >/dev/null || rc=$?
check '[ "$rc" = 0 ] && grep -q "pt@" "$X/snippets.toml"'                                     "and snippets write (the editor's save) writes it"

echo
echo "test-settings-folder: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

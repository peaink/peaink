#!/usr/bin/env bash
# test-custom-spelling -- the custom spelling table (CustomSpelling.swift) through
# the shipped binary: `dictation custom-spelling lint|apply|import-macwhisper|export|check|write`.
#
# WHAT IS UNDER TEST (2026-11-20)
#   - lint: a valid file; a phrase heard by two terms, an empty replace, no heard
#     phrase and a wrong schema are refused with the reason.
#   - apply: case-insensitive; whole words only ("clot" never inside "clothes");
#     any whitespace between words; longest phrase first; ONE pass (a replacement
#     is never matched again); trailing punctuation of a heard phrase ignored;
#     Chinese without word boundaries; a parked (enabled = false) term skipped.
#   - import-macwhisper (from a fixture list): grouped by target, padding trimmed,
#     case variants of a target merged under the majority spelling and reported,
#     an entry identical to its target skipped, existing terms kept and never
#     robbed of a phrase; dry run writes nothing.
#   - the Custom spelling view's channel: export carries a digest; write refuses a stale
#     digest (conflict) and a duplicate phrase, writes a valid change atomically
#     and exports it back unchanged; check reports problems per term.
# Run: bash tool/test-custom-spelling.sh
# shellcheck disable=SC2016,SC2034  # check() evals its condition later: it stays unexpanded, and the variables it reads look unused
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

PASS=0; FAIL=0
ok()   { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
bad()  { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }
check() { if eval "$1"; then ok "$2"; else bad "$2 [$1]"; fi; }

W="$(mktemp -d "${TMPDIR:-/tmp}/test-custom-spelling.XXXXXX")"
trap 'rm -rf "$W"' EXIT
D="$W/custom-spelling.toml"
dict() { "$BIN" custom-spelling "$@" --file "$D"; }

cat > "$D" <<'TOML'
# fixture
schema = 1

[[term]]
replace = "ClickHouse"
heard = ["click house", "Clickhowse", "Clikhous."]

[[term]]
replace = "ClickHouse Server"
heard = ["click house server"]

[[term]]
replace = "CLICKHOUSE"
heard = ["clickhouse"]

[[term]]
replace = "Claude"
heard = ["clot"]

[[term]]
replace = "「"
heard = ["开括号"]

[[term]]
replace = "Parked"
heard = ["park me"]
enabled = false
TOML

echo "=== lint ==="
rc=0; out="$(dict lint 2>&1)" || rc=$?
check '[ "$rc" = 0 ] && grep -q "ok: 5 terms" <<<"$out"' "a valid file lints (parked term not counted)"
lint_bad() { printf '%s\n' "$1" > "$W/bad.toml"; rc=0; out="$("$BIN" custom-spelling lint --file "$W/bad.toml" 2>&1)" || rc=$?; }
lint_bad $'schema = 1\n[[term]]\nreplace = "A"\nheard = ["x y"]\n[[term]]\nreplace = "B"\nheard = ["X  Y"]'
check '[ "$rc" = 2 ] && grep -q "already heard by term 1" <<<"$out"' "a phrase heard by two terms is refused"
lint_bad $'schema = 1\n[[term]]\nreplace = " "\nheard = ["x"]'
check '[ "$rc" = 2 ] && grep -q "replace is empty" <<<"$out"' "an empty replace is refused"
lint_bad $'schema = 1\n[[term]]\nreplace = "A"\nheard = []'
check '[ "$rc" = 2 ] && grep -q "no heard phrase" <<<"$out"' "a term with no heard phrase is refused"
lint_bad $'schema = 2'
check '[ "$rc" = 2 ] && grep -q "schema 2" <<<"$out"' "another schema is refused"

echo "=== apply ==="
ap() { printf '%s' "$1" | dict apply 2>/dev/null; }
check '[ "$(ap "Put it in CLICK HOUSE.")" = "Put it in ClickHouse." ]'                  "case-insensitive"
check '[ "$(ap "my clothes, the clot")" = "my clothes, the Claude" ]'                   "whole words only"
check '[ "$(ap "the click   house")" = "the ClickHouse" ]'                               "any whitespace between words"
check '[ "$(ap $'"'"'click\nhouse'"'"')" = "ClickHouse" ]'                               "a line break between words"
check '[ "$(ap "the click house server")" = "the ClickHouse Server" ]'                   "longest phrase first"
check '[ "$(ap "click house")" = "ClickHouse" ]'                                         "one pass: the replacement is not matched again"
check '[ "$(ap "I like Clikhous.")" = "I like ClickHouse." ]'                           "a heard phrase's trailing full stop is ignored"
check '[ "$(ap "开括号你好")" = "「你好" ]'                                                "Chinese with no word boundary"
check '[ "$(ap "please park me")" = "please park me" ]'                                   "a parked term is skipped"
hits="$(printf 'click house and clot' | dict apply 2>&1 >/dev/null)"
check '[ "$(wc -l <<<"$hits" | tr -d " ")" = 2 ] && grep -q "\"replace\":\"Claude\"" <<<"$hits"' "hits are reported as JSON lines"

echo "=== import-macwhisper ==="
cat > "$W/mw.json" <<'JSON'
[{"original":"click host","replacement":"ClickHouse"},
 {"original":"Quick House ","replacement":" Clickhouse "},
 {"original":"klick house","replacement":"ClickHouse"},
 {"original":"Pydentic","replacement":"Pydantic"},
 {"original":"Pydantic","replacement":"Pydantic"},
 {"original":"clot","replacement":"Clot Override"},
 {"original":"jdx","replacement":" `jdx / mise` "}]
JSON
cp "$D" "$W/before.toml"
rc=0; rep="$(dict import-macwhisper --from "$W/mw.json" 2>/dev/null)" || rc=$?
check '[ "$rc" = 0 ] && cmp -s "$D" "$W/before.toml"' "a dry run writes nothing"
check '/usr/bin/jq -e ".entries == 7 and .skipped_same_as_target == 1" >/dev/null <<<"$rep"' "an entry identical to its target is skipped"
check '/usr/bin/jq -e "[.conflicts[] | select(test(\"kept .ClickHouse.\"))] | length == 1" >/dev/null <<<"$rep"' "case variants of a target merge under the majority spelling, reported"
check '/usr/bin/jq -e "[.conflicts[] | select(test(\"clot\"))] | length == 1" >/dev/null <<<"$rep"' "a phrase an existing term hears is not taken, reported"
dict import-macwhisper --from "$W/mw.json" --write >/dev/null 2>&1
check '[ "$(ap "click host and Quick House")" = "ClickHouse and ClickHouse" ]' "imported phrases join the existing ClickHouse term"
want_jdx='use `jdx / mise`'
check '[ "$(ap "use jdx")" = "$want_jdx" ]'                                     "padding around a target is trimmed"
check '[ "$(ap "the clot")" = "the Claude" ]'                                   "the existing term keeps its phrase"
check 'grep -q "^origin = \"macwhisper\"" "$D" && dict lint >/dev/null 2>&1'   "new terms carry origin = macwhisper and the file lints"

echo "=== the Custom spelling view's channel ==="
doc="$(dict export)"
check '/usr/bin/jq -e ".digest | length == 64" >/dev/null <<<"$doc"' "export carries the file digest"
stale="$(/usr/bin/jq -c '.expect_digest = "0000" | .terms[0].note = "x"' <<<"$doc")"
rc=0; r="$(dict write <<<"$stale")" || rc=$?
check '[ "$rc" = 2 ] && /usr/bin/jq -e ".conflict == true" >/dev/null <<<"$r"' "a stale digest is a conflict, nothing written"
dup="$(/usr/bin/jq -c '.expect_digest = .digest | .terms[1].heard += ["click house"]' <<<"$doc")"
rc=0; r="$(dict write <<<"$dup")" || rc=$?
check '[ "$rc" = 2 ] && /usr/bin/jq -e ".errors | length > 0" >/dev/null <<<"$r"' "a duplicate phrase is refused"
chk="$(dict check <<<"$dup" || true)"
check '/usr/bin/jq -e ".ok == false and (.errors | has(\"1\"))" >/dev/null <<<"$chk"' "check reports the problem against its term"
good="$(/usr/bin/jq -c '.expect_digest = .digest | .terms[0].note = "the database" | .terms += [{"replace":"Pydantic","heard":["pie dentic"]}]' <<<"$doc")"
rc=0; r="$(dict write <<<"$good")" || rc=$?
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".changed == true" >/dev/null <<<"$r"' "a valid change is written"
back="$(dict export)"
check '[ "$(/usr/bin/jq -S -c ".terms" <<<"$back")" = "$(/usr/bin/jq -S -c ".terms" <<<"$good")" ]' "the written file exports back to exactly what was sent"
check 'head -1 "$D" | grep -q "^# fixture"' "the file header is kept"
again="$(/usr/bin/jq -c '.expect_digest = .digest' <<<"$back")"
r="$(dict write <<<"$again")"
check '/usr/bin/jq -e ".changed == false" >/dev/null <<<"$r"' "writing an unchanged document changes nothing"

echo
echo "custom-spelling: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

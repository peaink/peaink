#!/usr/bin/env bash
# test-snippets-reconcile -- prove the snippet SSoT and its Apple reconcile.
#
# WHAT IS UNDER TEST (through the SHIPPED binary, `dictation snippets ...`)
#   lint      the schema rules reject what they must;
#   import    Apple rows -> TOML is byte-exact for the strings that are easiest to
#             get wrong (''' inside, trailing quote, CR, ESC, backslash, CJK,
#             leading/trailing newlines): proven by `plan` reporting every entry
#             inSync, i.e. sha256(TOML text) == sha256(Apple phrase);
#   plan      every three-way class: push add/modify/remove, appleOnly,
#             appleEdited (phone edit), appleDeleted, conflict, appleDuplicate;
#   apply     pushes exactly the pushes, leaves drift untouched, honours
#             --max-remove, and a second plan reports nothing to do (idempotence);
#   guard     an apply against a database other than the real one refuses unless
#             the fixture backend is chosen explicitly.
#
# HERMETIC. Apple's store is a disposable SQLite file with the real table's
# columns; writes go through the fixture backend (SQL on that copy). The real
# Text Replacements library and keyboardservicesd are never touched.
#
# Run: bash tool/test-snippets-reconcile.sh
# shellcheck disable=SC2016  # '$a', '$ok', '$t': literal snippet triggers and jq variables, not shell ones
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
PASS=0; FAIL=0
pass() { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
fail() { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }

DB="$TMP/TextReplacements.db"
TOML="$TMP/snippets.toml"
STATE="$TMP/state"
# Every call is hermetic: scratch TOML, scratch DB, scratch state, fixture writes.
sn() { "$BIN" snippets "$@" --file "$TOML" --apple-db "$DB" --state-dir "$STATE" --backend fixture; }

new_db() {
  rm -f "$DB"
  sqlite3 "$DB" "CREATE TABLE ZTEXTREPLACEMENTENTRY (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER,
    ZNEEDSSAVETOCLOUD INTEGER, ZWASDELETED INTEGER, ZTIMESTAMP TIMESTAMP, ZPHRASE VARCHAR, ZSHORTCUT VARCHAR,
    ZUNIQUENAME VARCHAR, ZREMOTERECORDINFO BLOB);"
}
# add_row SHORTCUT PHRASE -- phrase passed through a file so any byte survives.
add_row() {
  printf '%s' "$2" > "$TMP/phrase"
  sqlite3 "$DB" "INSERT INTO ZTEXTREPLACEMENTENTRY (ZSHORTCUT,ZPHRASE,ZWASDELETED,ZNEEDSSAVETOCLOUD,ZREMOTERECORDINFO)
    VALUES ('$1', CAST(readfile('$TMP/phrase') AS TEXT), 0, 0, x'00');"
}
phrase_of() { sqlite3 "$DB" "SELECT ZPHRASE FROM ZTEXTREPLACEMENTENTRY WHERE ZSHORTCUT='$1' AND ZWASDELETED=0;"; }
count_of() { sqlite3 "$DB" "SELECT count(*) FROM ZTEXTREPLACEMENTENTRY WHERE ZSHORTCUT='$1' AND ZWASDELETED=0;"; }

expect_rc() { # expect_rc WANT LABEL -- uses $rc
  if [ "$rc" = "$1" ]; then pass "$2 (exit $rc)"; else fail "$2: exit $rc, want $1"; fi
}

echo "=== snippets: lint ==="
lint_case() { # lint_case LABEL WANT_RC <<< toml
  cat > "$TOML"; rc=0; sn lint >/dev/null 2>&1 || rc=$?; expect_rc "$2" "$1"
}
lint_case "valid file" 0 <<'EOF'
schema = 1
[[snippet]]
trigger = "$a"
apple = true
text = "alpha"
[[snippet]]
trigger = "rich"
[[snippet.step]]
paste = "x"
[[snippet.step]]
delay = 0.3
[[snippet.step]]
key = "Shift+Tab"
EOF
lint_case "duplicate trigger rejected" 2 <<'EOF'
schema = 1
[[snippet]]
trigger = "$a"
text = "a"
[[snippet]]
trigger = "$a"
text = "b"
EOF
lint_case "apple = true with steps rejected" 2 <<'EOF'
schema = 1
[[snippet]]
trigger = "$a"
apple = true
[[snippet.step]]
paste = "x"
EOF
lint_case "text and steps together rejected" 2 <<'EOF'
schema = 1
[[snippet]]
trigger = "$a"
text = "a"
[[snippet.step]]
paste = "x"
EOF
lint_case "unknown key name rejected" 2 <<'EOF'
schema = 1
[[snippet]]
trigger = "$a"
[[snippet.step]]
paste = "x"
[[snippet.step]]
key = "Cmd+V"
EOF
lint_case "apple shortcut with a space rejected" 2 <<'EOF'
schema = 1
[[snippet]]
trigger = "a b"
apple = true
text = "x"
EOF
lint_case "quiet on a word trigger rejected" 2 <<'EOF'
schema = 1
[[snippet]]
trigger = "$a"
apple = true
quiet = 0.3
text = "x"
EOF
lint_case "unknown schema version rejected" 2 <<'EOF'
schema = 2
EOF

echo "=== snippets: Apple's native rules (what System Settings refuses) ==="
# apple_case LABEL WANT_RC TRIGGER TEXT -- one apple = true entry, through lint.
apple_case() {
  printf 'schema = 1\n[[snippet]]\ntrigger = %s\napple = true\ntext = %s\n' "$(jq -Rn --arg v "$3" '$v')" "$(jq -Rn --arg v "$4" '$v')" > "$TOML"
  rc=0; sn lint >/dev/null 2>&1 || rc=$?; expect_rc "$2" "$1"
}
x2000="$(printf 'x%.0s' $(seq 2000))"
apple_case "text of exactly 2000 characters accepted" 0 '$ok' "$x2000"
apple_case "text of 2001 characters refused (Apple's cap)" 2 '$ok' "${x2000}x"
apple_case "2000 UTF-16 units: an emoji counts 2" 2 '$ok' "${x2000:1}🙂"
apple_case "whitespace-only text refused" 2 '$ok' '   '
apple_case "trigger equal to its text refused" 2 'same' 'same'
apple_case "one-character trigger refused" 2 'q' 'quick'
apple_case "Chinese character in the trigger refused" 2 '$中' 'zhong'
apple_case "CJK punctuation in the trigger refused" 2 '$a。' 'stop'
apple_case "full-width punctuation in the trigger refused" 2 '$a！' 'bang'
apple_case "emoji in the trigger refused" 2 '$🙂' 'smile'
apple_case "emoji, CJK and newlines in the TEXT are fine" 0 '$ok' $'中文 🙂\nline two'
apple_case "a non-Apple entry is not held to Apple's rules" 0 'placeholder' 'x'
printf 'schema = 1\n[[snippet]]\ntrigger = "q"\ntext = "%s"\n' "${x2000}x" > "$TOML"
rc=0; sn lint >/dev/null 2>&1 || rc=$?; expect_rc 0 "apple = false: one-character trigger and 2001 characters are fine (terminals, sway)"
out="$(printf 'schema = 1\n[[snippet]]\ntrigger = "`AskUserQuestion`"\napple = true\ntext = "auq"\n[[snippet]]\ntrigger = "tao"\napple = true\ntext = "涛"\n' > "$TOML"; sn lint 2>&1)"; rc=$?
if [ "$rc" = 0 ] && [ "$(grep -c 'swapped?' <<<"$out")" = 1 ] && grep -q 'AskUserQuestion' <<<"$out"; then
  pass "a swapped-looking entry warns (exit 0); a pinyin shortcut for one character does not"; else fail "swap warning: rc=$rc $out"; fi
new_db
add_row '$good' 'fine'
add_row 'x' 'one-character shortcut made by another tool'
rm -f "$TOML" "$STATE/apple-base.json"
out="$(sn import --apple 2>&1)"; rc=$?
if grep -q "x  SKIP apple = true: Apple shortcuts need at least 2 characters" <<<"$out" && grep -q 'summary proposals=1 ' <<<"$out"; then
  pass "import skips an Apple row that breaks a native rule, with the reason"; else fail "import guard: $out"; fi

echo "=== snippets: import is byte-exact ==="
new_db
add_row 'q1' "has ''' triple quotes"
add_row 'q2' "ends with a quote'"
add_row 'q3' $'crlf line\r\nnext'
add_row 'q4' $'escape \x1b[1m bold'
add_row 'q5' 'back\slash and "double"'
add_row 'q6' '中文 文本 and emoji 🙂'
add_row 'q7' $'\nleading newline'
add_row 'q8' $'trailing newline\n'
add_row 'q9' $'multi\nline\n\twith tab'
add_row 'dup' 'one'
add_row 'dup' 'two'
rm -f "$TOML" "$STATE/apple-base.json"
out="$(sn import --apple 2>&1)"; rc=$?
expect_rc 1 "dry run proposes and writes nothing"
if [ ! -f "$TOML" ]; then pass "dry run left no file"; else fail "dry run wrote $TOML"; fi
if grep -q "dup  SKIP duplicate shortcut in Apple" <<<"$out"; then pass "Apple duplicate shortcut skipped, reported"; else fail "duplicate not reported"; fi
rc=0; sn import --apple --write >/dev/null 2>&1 || rc=$?
expect_rc 0 "import --write"
rc=0; sn lint >/dev/null 2>&1 || rc=$?; expect_rc 0 "imported file lints"
out="$(sn plan 2>&1)"; rc=$?
if grep -q "summary appleDuplicate=1 inSync=9 " <<<"$out"; then pass "all 9 tricky phrases round-trip byte-exact (inSync by sha256)"; else fail "round-trip: $(tail -1 <<<"$out")"; fi
rc=0; sn import --apple >/dev/null 2>&1 || rc=$?
expect_rc 0 "second import proposes nothing"

echo "=== snippets: plan classes, apply, idempotence ==="
new_db
add_row 'keep' 'same'
add_row 'edit' 'old text'
add_row 'gone' 'to be removed'
add_row 'phone' 'base text'
add_row 'deleted' 'base text'
add_row 'both' 'base text'
cat > "$TOML" <<'EOF'
schema = 1
[[snippet]]
trigger = "keep"
apple = true
text = "same"
[[snippet]]
trigger = "edit"
apple = true
text = "old text"
[[snippet]]
trigger = "gone"
apple = true
text = "to be removed"
[[snippet]]
trigger = "phone"
apple = true
text = "base text"
[[snippet]]
trigger = "deleted"
apple = true
text = "base text"
[[snippet]]
trigger = "both"
apple = true
text = "base text"
EOF
rm -rf "$STATE"
rc=0; sn apply >/dev/null 2>&1 || rc=$?
expect_rc 0 "first apply on an in-sync library records the base, writes nothing"
# Now: TOML edits (edit, add, remove), phone edits (phone, deleted, extra), both (both).
cat > "$TOML" <<'EOF'
schema = 1
[[snippet]]
trigger = "keep"
apple = true
text = "same"
[[snippet]]
trigger = "edit"
apple = true
text = "new text"
[[snippet]]
trigger = "added"
apple = true
text = "fresh"
[[snippet]]
trigger = "phone"
apple = true
text = "base text"
[[snippet]]
trigger = "deleted"
apple = true
text = "base text"
[[snippet]]
trigger = "both"
apple = true
text = "toml side"
[[snippet]]
trigger = "maconly"
text = "never sent to Apple"
EOF
sqlite3 "$DB" "UPDATE ZTEXTREPLACEMENTENTRY SET ZPHRASE='edited on the phone' WHERE ZSHORTCUT='phone';"
sqlite3 "$DB" "DELETE FROM ZTEXTREPLACEMENTENTRY WHERE ZSHORTCUT='deleted';"
sqlite3 "$DB" "UPDATE ZTEXTREPLACEMENTENTRY SET ZPHRASE='phone side' WHERE ZSHORTCUT='both';"
add_row 'extra' 'made on the phone'
out="$(sn plan 2>&1)"; rc=$?
expect_rc 1 "plan with work and drift"
want="summary appleDeleted=1 appleEdited=1 appleOnly=1 conflict=1 inSync=1 pushAdd=1 pushModify=1 pushRemove=1"
if grep -qF "$want" <<<"$out"; then pass "every three-way class detected"; else fail "classes: $(tail -1 <<<"$out")"; fi
rc=0; out="$(sn apply 2>&1)" || rc=$?
expect_rc 1 "apply pushes, then reports the drift it left"
if grep -q "summary done=3 failed=0 drift=4 refused=0" <<<"$out"; then pass "3 pushes done, 4 drift untouched"; else fail "apply: $(tail -1 <<<"$out")"; fi
if [ "$(phrase_of edit)" = "new text" ]; then pass "TOML edit reached Apple"; else fail "edit: $(phrase_of edit)"; fi
if [ "$(phrase_of added)" = "fresh" ]; then pass "TOML add reached Apple"; else fail "added missing"; fi
if [ "$(count_of gone)" = 0 ]; then pass "TOML removal reached Apple"; else fail "gone still present"; fi
if [ "$(phrase_of phone)" = "edited on the phone" ]; then pass "phone edit NOT overwritten"; else fail "phone edit overwritten"; fi
if [ "$(phrase_of both)" = "phone side" ]; then pass "conflict NOT overwritten"; else fail "conflict overwritten"; fi
if [ "$(count_of extra)" = 1 ]; then pass "phone-only entry NOT removed"; else fail "extra removed"; fi
if [ "$(count_of maconly)" = 0 ]; then pass "apple = false entry never sent"; else fail "maconly sent"; fi
out="$(sn plan 2>&1)"
if grep -qF "summary appleDeleted=1 appleEdited=1 appleOnly=1 conflict=1 inSync=3" <<<"$out"; then pass "idempotent: second plan has no pushes, only the unresolved drift"; else fail "second plan: $(tail -1 <<<"$out")"; fi
# Resolve the drift the documented way: accept the phone edit into the TOML.
sed -i '' 's/^text = "base text"$/text = "PLACEHOLDER"/' "$TOML"
python3 - "$TOML" <<'PY'
import sys,re
p=sys.argv[1]; s=open(p).read()
blocks=s.split("[[snippet]]")
out=[]
for b in blocks:
    if 'trigger = "phone"' in b: b=b.replace('"PLACEHOLDER"','"edited on the phone"')
    if 'trigger = "deleted"' in b: b=""   # accept the phone deletion
    if 'trigger = "both"' in b: b=b.replace('"toml side"','"phone side"')
    out.append(b)
s="[[snippet]]".join(x for x in out)
s=re.sub(r"\[\[snippet\]\]\s*(?=\[\[snippet\]\]|\Z)","",s)
s+='\n[[snippet]]\ntrigger = "extra"\napple = true\ntext = "made on the phone"\n'
open(p,"w").write(s)
PY
rc=0; out="$(sn apply 2>&1)" || rc=$?
expect_rc 0 "after accepting the drift into the TOML, apply is clean"
rc=0; sn plan >/dev/null 2>&1 || rc=$?
expect_rc 0 "plan reports in sync"
sqlite3 "$DB" "UPDATE ZTEXTREPLACEMENTENTRY SET ZREMOTERECORDINFO=NULL, ZNEEDSSAVETOCLOUD=1 WHERE ZSHORTCUT='keep';"
rc=0; out="$(sn verify 2>&1)" || rc=$?
expect_rc 1 "verify fails while a row has no iCloud record"
if grep -q "icloud-pending .* keep" <<<"$out"; then pass "verify names the pending row"; else fail "verify: $out"; fi
echo "=== snippets: removal cap and guards ==="
cat > "$TOML" <<'EOF'
schema = 1
[[snippet]]
trigger = "keep"
apple = true
text = "same"
EOF
rc=0; out="$(sn apply --max-remove 1 2>&1)" || rc=$?
expect_rc 1 "removals over the cap refused"
if grep -q "summary done=1 failed=0 drift=0 refused=4" <<<"$out"; then pass "1 removed, 4 refused by --max-remove 1"; else fail "cap: $(tail -1 <<<"$out")"; fi
rc=0; "$BIN" snippets apply --file "$TOML" --apple-db "$DB" --state-dir "$STATE" >/dev/null 2>&1 || rc=$?
expect_rc 2 "apply against a non-default DB without --backend fixture refuses (real library untouched)"
rc=0; sn apply --max-remove abc >/dev/null 2>&1 || rc=$?
expect_rc 2 "a non-numeric --max-remove is refused, not read as the default"
# Modifications have a cap too: a mass edit must not rewrite every phrase.
cat > "$TOML" <<'EOF'
schema = 1
[[snippet]]
trigger = "m1"
apple = true
text = "one"
[[snippet]]
trigger = "m2"
apple = true
text = "two"
EOF
new_db; add_row m1 one; add_row m2 two; rm -rf "$STATE"
sn apply >/dev/null 2>&1
sed -i '' 's/^text = "one"$/text = "ONE"/; s/^text = "two"$/text = "TWO"/' "$TOML"
rc=0; out="$(sn apply --max-modify 1 2>&1)" || rc=$?
expect_rc 1 "modifications over the cap refused"
if grep -q "summary done=1 failed=0 drift=0 refused=1" <<<"$out"; then pass "1 modified, 1 refused by --max-modify 1"; else fail "modify cap: $(tail -1 <<<"$out")"; fi
# The base belongs to its own file.
cp "$TOML" "$TMP/other.toml"
rc=0; "$BIN" snippets plan --file "$TMP/other.toml" --apple-db "$DB" --state-dir "$STATE" --backend fixture >/dev/null 2>&1 || rc=$?
expect_rc 2 "a base recorded for another snippets.toml is refused (no phantom removals)"
rc=0; "$BIN" snippets plan --file "$TMP/other.toml" --apple-db "$DB" --state-dir "$STATE" --backend fixture --adopt-base >/dev/null 2>&1 || rc=$?
expect_rc 2 "--adopt-base never takes the base of a file that still exists"
# The file moved (2026-12-02, the settings folder's clone): the recorded file is gone, so --adopt-base takes the base over.
mv "$TOML" "$TMP/moved.toml"
rc=0; out="$("$BIN" snippets plan --file "$TMP/moved.toml" --apple-db "$DB" --state-dir "$STATE" --backend fixture 2>&1)" || rc=$?
expect_rc 2 "a base whose file is gone is still refused without --adopt-base"
if grep -q "add --adopt-base" <<<"$out"; then pass "and the refusal names --adopt-base"; else fail "no --adopt-base hint: $out"; fi
rc=0; "$BIN" snippets apply --file "$TMP/moved.toml" --apple-db "$DB" --state-dir "$STATE" --backend fixture --adopt-base >/dev/null 2>&1 || rc=$?
expect_rc 0 "--adopt-base: the moved file's apply runs on the old base"
rc=0; "$BIN" snippets plan --file "$TMP/moved.toml" --apple-db "$DB" --state-dir "$STATE" --backend fixture >/dev/null 2>&1 || rc=$?
expect_rc 0 "after that apply the base names the moved file: plain plan in sync"
mv "$TMP/moved.toml" "$TOML"; rm -rf "$STATE"

echo "=== snippets: editor export/write ==="
# The editor's data channel: JSON out, JSON in, the CLI renders the TOML.
# jq edits the JSON the way the browser does; only these two verbs carry text.
rm -rf "$STATE"; new_db
cat > "$TOML" <<'EOF'
schema = 1
[mac]
apps = ["com.mitchellh.ghostty", "com.stablyai.orca"]
skip_origins = ["btt"]
[[snippet]]
trigger = "$a"
apple = true
origin = "apple"
text = "alpha"
[[snippet]]
trigger = "rich"
quiet = 2
[[snippet.step]]
paste = "x"
[[snippet.step]]
delay = 0.3
[[snippet.step]]
key = "Shift+Tab"
EOF
add_row '$a' 'alpha'
add_row 'fromphone' 'typed on the iPhone'
sha() { shasum -a 256 "$TOML" | cut -c1-64; }
# with_expect FILTER -- export, apply a jq edit, carry the loaded digest.
with_expect() { sn export | jq -c "(.expect_digest = .digest) | $1"; }
rc=0; out="$(sn export)" || rc=$?
expect_rc 0 "export"
if [ "$(jq -r '[(.entries|length), .mac.apps[1], .mac.skip_origins[0], (.entries[1].steps|length), .entries[1].quiet] | @tsv' <<<"$out")" = $'2\tcom.stablyai.orca\tbtt\t3\t2' ]; then
  pass "export carries entries, steps and [mac] in file order"; else fail "export shape: $(jq -c '.mac' <<<"$out")"; fi
if [ "$(jq -r '.drift[] | select(.trigger == "fromphone") | .kind + ":" + .apple_text' <<<"$out")" = "appleOnly:typed on the iPhone" ]; then
  pass "export reports an iPhone-only entry with Apple's text (to accept)"; else fail "drift: $(jq -c '.drift' <<<"$out")"; fi
rc=0; out="$(sn export | sn check)" || rc=$?
if [ "$rc" = 0 ] && [ "$(jq -c '[.entries[].errors|length]|add' <<<"$out")" = 0 ]; then pass "check: a valid document has no errors (exit 0)"; else fail "check valid: rc=$rc $out"; fi
rc=0; out="$(sn export | jq -c '.entries[0].text = ("y" * 2001)' | sn check)" || rc=$?
if [ "$rc" = 1 ] && jq -e '.entries[0].errors[0] | contains("at most 2000")' <<<"$out" >/dev/null && [ "$(jq -c '.entries[1].errors' <<<"$out")" = '[]' ]; then
  pass "check: per-entry errors, the same rules as write (exit 1)"; else fail "check invalid: rc=$rc $out"; fi
rc=0; out="$(with_expect '.' | sn write)" || rc=$?
expect_rc 0 "no-change write"
rc=0; out="$(with_expect '.' | sn write --dry-run)" || rc=$?
if [ "$(jq -r .changed <<<"$out")" = false ]; then pass "a written file is canonical: rendering it again changes nothing"; else fail "not idempotent: $out"; fi
# Record the base (what Apple and the TOML agreed on), as any earlier apply has;
# without it an edit is indistinguishable from both sides changing (conflict).
rc=0; sn apply >/dev/null 2>&1 || rc=$?
expect_rc 1 "apply records the base (exit 1: the iPhone-only entry is drift, left alone)"
# Edit: the strings that are easiest to break, plus a new rich entry.
tricky=$'has \'\'\' triple, crlf\r\nline, esc \x1b[1m, back\\slash "q", 中文 🙂, ends with a quote\''
rc=0; out="$(sn export | jq -c --arg t "$tricky" '(.expect_digest = .digest) | .entries[0].text = $t | .entries += [{"trigger":"new","steps":[{"type":"ab"},{"key":"Return"}],"apple":false,"expand":true,"match":"immediate","quiet":0.25}]' | sn write)" || rc=$?
expect_rc 0 "edit + add written"
if [ "$(sn export | jq -r '.entries[0].text')" = "$tricky" ] && [ "$(sn export | jq -c '.entries[2].steps')" = '[{"type":"ab"},{"key":"Return"}]' ]; then
  pass "edited text (''' CRLF ESC backslash CJK emoji trailing quote) and new steps read back exactly"; else fail "edit did not read back"; fi
rc=0; sn lint >/dev/null 2>&1 || rc=$?; expect_rc 0 "written file lints"
if [ "$(sn plan --json | jq -r '.items[] | select(.shortcut == "$a") | .kind')" = pushModify ]; then
  pass "the edit is an Apple push for plan/apply (save -> iPhone)"; else fail "plan after edit: $(sn plan --json | jq -c .)"; fi
before="$(sha)"
refuse_case() { # refuse_case LABEL JQ_FILTER
  rc=0; out="$(with_expect "$2" | sn write)" || rc=$?
  if [ "$rc" = 2 ] && [ "$(jq -r .ok <<<"$out")" = false ] && [ "$(sha)" = "$before" ]; then pass "$1 refused, file untouched"; else fail "$1: rc=$rc sha changed=$([ "$(sha)" = "$before" ] && echo no || echo yes) $out"; fi
}
refuse_case "apple = true with steps" '.entries[2].apple = true'
refuse_case "unknown key name" '.entries[2].steps[1].key = "Hyper"'
refuse_case "both text and steps" '.entries[2].text = "x"'
refuse_case "duplicate trigger" '.entries[1].trigger = "$a"'
refuse_case "a [mac] app that is not a bundle id" '.mac.apps += ["a\"] # x"]'
refuse_case "quiet on a word trigger" '.entries[0].quiet = 1'
rc=0; out="$(sn export | jq -c '(.expect_digest = ("0" * 64)) | .entries[0].text = "lost"' | sn write)" || rc=$?
if [ "$rc" = 2 ] && [ "$(jq -r .conflict <<<"$out")" = true ] && [ "$(sha)" = "$before" ]; then pass "stale digest (file changed since load) refused as a conflict"; else fail "stale digest: rc=$rc $out"; fi
rc=0; out="$(sn export | jq -c '.entries[0].text = "lost"' | sn write)" || rc=$?
if [ "$rc" = 2 ] && [ "$(sha)" = "$before" ]; then pass "missing expect_digest refused"; else fail "missing digest: rc=$rc"; fi

echo "=== snippets: usage stats from the bridge's log ==="
cat > "$TOML" <<'EOF'
schema = 1
[[snippet]]
trigger = "$a"
apple = true
text = "alpha"
[[snippet]]
trigger = "old"
origin = "btt:0000AAAA"
text = "imported from BetterTouchTool"
[[snippet]]
trigger = "$never"
apple = true
text = "unused"
EOF
ida="$(printf '%s' '$a' | shasum -a 256 | cut -c1-8)"
at() { date -v-"$1" '+%Y-%m-%d %H:%M:%S'; }   # local time, as the bridge logs
{
  echo "$(at 60d)  [inkwire] started"
  echo "$(at 1H)  [snippet] mac fire $ida match=word origin=apple erase=3 steps=2 front=com.stablyai.orca pastes=1 erase=3 570 ms"
  echo "$(at 2d)  [snippet] mac stand-down $ida match=word origin=apple erase=3 steps=2 front=com.apple.Notes -> stand-down (app not in [mac].apps)"
  echo "$(at 10d)  [snippet] mac shadow would-fire $ida match=word origin=apple erase=3 steps=2 front=com.mitchellh.ghostty -> would deliver"
  echo "$(at 40d)  [snippet] fire $ida erase=3 steps=2"
  echo "$(at 3H)  [snippet] mac NOT delivered $ida match=word origin=apple erase=3 steps=2 front=com.stablyai.orca frontmost changed 12 ms"
  echo "$(at 5d)  [snippet] fire 0000AAAA erase=3 steps=2"
  echo "$(at 50d)  [snippet] shadow would-fire 0000AAAA erase=3 steps=2"
  echo "$(at 1d)  [snippet] fire 00000000 erase=3 steps=2"
  echo "$(at 1d)  [snippet] table loaded (start): summary snippets=3"
} > "$TMP/inkwire.log"
out="$(DICTATION_SNIPPET_USAGE_LOG="$TMP/inkwire.log" sn export | jq -c '{a: .usage["$a"] | {d7, d30, all}, old: .usage.old | {d7, d30, all}, never: .usage["$never"], since: (.usage_since != null)}')"
want='{"a":{"d7":2,"d30":3,"all":4},"old":{"d7":1,"d30":1,"all":2},"never":null,"since":true}'
if [ "$out" = "$want" ]; then pass "usage: 7d/30d/all per trigger; failures, unknown ids and other lines ignored; BTT-era ids map through origin"; else fail "usage: $out (want $want)"; fi
last="$(DICTATION_SNIPPET_USAGE_LOG="$TMP/inkwire.log" sn export | jq -r '.usage["$a"].last')"
if [ "$(( $(date +%s) - ${last%.*} ))" -lt 3700 ]; then pass "usage: last use is the newest counted line (the failure an hour later is not a use)"; else fail "usage last: $last"; fi

echo "=== snippets: one file, every spelling of its path ==="
# The base is tied to its file. A relative --file, a symlinked directory, a
# ".." and the /private prefix of /var and /tmp are all the same file
# (2026-10-30: a base recorded as "snippets.toml" refused that file later).
mkdir -p "$TMP/canon/real"; ln -s "$TMP/canon/real" "$TMP/canon/link"
printf 'schema = 1\n[[snippet]]\ntrigger = "$a"\napple = true\ntext = "alpha"\n' > "$TMP/canon/real/s.toml"
new_db
(cd "$TMP/canon/real" && "$BIN" snippets apply --file s.toml --apple-db "$DB" --state-dir "$TMP/canon/state" --backend fixture >/dev/null 2>&1)
spellings=("$TMP/canon/real/s.toml" "$TMP/canon/link/s.toml" "$TMP/canon/real/../real/s.toml")
case "$TMP" in /var/*|/tmp/*) spellings+=("/private$TMP/canon/real/s.toml") ;; esac
bad=""
for f in "${spellings[@]}"; do
  rc=0; "$BIN" snippets plan --file "$f" --apple-db "$DB" --state-dir "$TMP/canon/state" --backend fixture >/dev/null 2>&1 || rc=$?
  [ "$rc" = 0 ] || bad="$bad $f(rc=$rc)"
done
if [ -z "$bad" ]; then pass "a base recorded through a relative --file matches the file under ${#spellings[@]} other spellings"; else fail "path spellings refused:$bad"; fi
printf 'schema = 1\n[[snippet]]\ntrigger = "$b"\napple = true\ntext = "beta"\n' > "$TMP/canon/other.toml"
rc=0; "$BIN" snippets plan --file "$TMP/canon/other.toml" --apple-db "$DB" --state-dir "$TMP/canon/state" --backend fixture >/dev/null 2>&1 || rc=$?
expect_rc 2 "a genuinely different file is still refused"

echo "=== snippets: renaming a BetterTouchTool snippet hands it to the bridge ==="
cat > "$TOML" <<'EOF'
schema = 1
[[snippet]]
trigger = "\\\\"
origin = "btt:0000BBBB"
text = "renamed in the editor"
[[snippet]]
trigger = "keep"
origin = "btt:00000001"
text = "text edited, trigger kept"
[[snippet]]
trigger = "$both"
apple = true
origin = "apple+btt:00000002"
text = "renamed, apple too"
EOF
rc=0; out="$(sn export | jq -c '(.expect_digest = .digest) | .entries[0].trigger = "$btw" | .entries[1].text = "new text" | .entries[2].trigger = "$both2"' | sn write)" || rc=$?
got="$(sn export | jq -c '[.entries[].origin]')"
if [ "$rc" = 0 ] && [ "$got" = '["was-btt:0000BBBB","btt:00000001","apple+was-btt:00000002"]' ]; then
  pass "a renamed BTT snippet becomes was-btt (the bridge expands it); a text-only edit stays btt (no double expansion)"; else fail "release on rename: rc=$rc $got $out"; fi
printf 'schema = 1\n[mac]\napps = ["com.stablyai.orca"]\nskip_origins = ["btt"]\n' > "$TMP/policy.toml"
p1="$("$BIN" --probe-mac-policy --from "$TMP/policy.toml" --app com.stablyai.orca --origin was-btt 2>&1)"
p2="$("$BIN" --probe-mac-policy --from "$TMP/policy.toml" --app com.stablyai.orca --origin apple+was-btt 2>&1)"
p3="$("$BIN" --probe-mac-policy --from "$TMP/policy.toml" --app com.stablyai.orca --origin btt 2>&1)"
if [ "$p1" = deliver ] && [ "$p2" = deliver ] && [ "${p3%% *}" = stand-down ]; then pass "in a terminal: was-btt delivered, btt left to BTT"; else fail "policy: was-btt=$p1 apple+was-btt=$p2 btt=$p3"; fi

echo "=== snippets: the sway fixture is a valid table ==="
out="$("$BIN" snippets lint --file "$ROOT/tool/fixtures/snippets-synthetic.toml" 2>&1)"
if grep -q "^ok: 11 snippets" <<<"$out"; then pass "snippets-synthetic.toml lints ($out)"; else fail "fixture lint: $out"; fi

echo
echo "snippets reconcile: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

#!/usr/bin/env bash
# test-chunk-join -- ChunkJoin.swift through `dictation --probe-chunk-join`, on
# hand-made chunk transcripts ({start, end, text}, the prototype's format).
#
# WHAT IS UNDER TEST (2026-11-20)
#   - an overlap that both chunks transcribed (with different punctuation and a
#     disagreeing word) is spliced once: nothing doubled, nothing dropped, each
#     side keeps its own punctuation, the seam is high confidence;
#   - Chinese chunks (one token per character) join with no space added;
#   - a seam whose overlap the two chunks barely agree on keeps BOTH halves and
#     says "fallback" (never the midpoint cut, which drops words);
#   - chunks with no overlap are concatenated ("cut");
#   - the Swift joiner gives the same text as the Bun prototype
#     (tool/chunk-join/join.ts) on the same chunks.
# Run: bash tool/test-chunk-join.sh   (bun only for the parity case)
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

W="$(mktemp -d "${TMPDIR:-/tmp}/test-chunk-join.XXXXXX")"
trap 'rm -rf "$W"' EXIT
chunk() { /usr/bin/jq -n --argjson s "$2" --argjson e "$3" --arg t "$4" '{start: $s, end: $e, text: $t}' > "$W/$1.json"; }
join_text() { "$BIN" --probe-chunk-join "$@" | /usr/bin/jq -r .text; }
join_json() { "$BIN" --probe-chunk-join "$@"; }

# A long shared stretch at a realistic speaking rate (about 2.5 words a second):
# chunk A holds 44 words (0-18 s), B 42 words (7-25 s), overlap 11 s = the 28 shared words.
pre="We started the migration on Monday and moved every table to the new cluster before lunch."
shared_a="Then we checked the replication lag, which stayed under two seconds the whole afternoon, and the dashboards looked calm, so we kept going with the rest of the plan."
shared_b="then we checked the replication lag which stayed under 2 seconds the whole afternoon and the dashboards looked calm so we kept going with the rest of the plan"
post="On Tuesday we switched the readers over and retired the old machines for good."
chunk a 0 18 "$pre $shared_a"
chunk b 7 25 "$shared_b. $post"

echo "=== an overlap both chunks transcribed ==="
j="$(join_json "$W/a.json" "$W/b.json")"
txt="$(/usr/bin/jq -r .text <<<"$j")"
check '[ "$(grep -o "replication lag" <<<"$txt" | wc -l | tr -d " ")" = 1 ]' "the shared stretch appears once"
check 'grep -q "^We started the migration" <<<"$txt" && grep -q "retired the old machines for good\.$" <<<"$txt"' "nothing lost at either end"
check '/usr/bin/jq -e ".seams[0].label == \"high\"" >/dev/null <<<"$j"' "the seam is high confidence"
words_in=$(( $(wc -w <<<"$pre") + $(wc -w <<<"$shared_a") + $(wc -w <<<"$post") ))
check '[ "$(wc -w <<<"$txt" | tr -d " ")" = "$words_in" ]' "word count = the text spoken once ($words_in)"

echo "=== Chinese ==="
chunk c1 0 18 "我们周一开始迁移，把所有的表都搬到新集群。然后检查了复制延迟，整个下午都在两秒以内，仪表板也很平稳"
chunk c2 7 25 "然后检查了复制延迟整个下午都在两秒以内仪表板也很平稳，所以我们继续执行剩下的计划。"
ctxt="$(join_text "$W/c1.json" "$W/c2.json")"
check '[ "$(grep -o "复制延迟" <<<"$ctxt" | wc -l | tr -d " ")" = 1 ]' "the shared stretch appears once"
check '! grep -q " " <<<"$ctxt"' "no space is added between Chinese characters"
check 'grep -q "^我们周一开始迁移" <<<"$ctxt" && grep -q "剩下的计划。$" <<<"$ctxt"' "nothing lost at either end"

echo "=== a seam the chunks barely agree on ==="
chunk l1 0 60 "Alpha bravo charlie delta echo foxtrot golf hotel."
chunk l2 40 100 "Completely different words appear here, nothing in common at all."
lj="$(join_json "$W/l1.json" "$W/l2.json")"
check '/usr/bin/jq -e ".seams[0].label == \"fallback\"" >/dev/null <<<"$lj"' "labelled fallback"
check '[ "$(/usr/bin/jq -r .text <<<"$lj")" = "Alpha bravo charlie delta echo foxtrot golf hotel. Completely different words appear here, nothing in common at all." ]' "both halves kept whole"

echo "=== no overlap ==="
chunk n1 0 50 "First part ends here."
chunk n2 50 100 "Second part starts here."
nj="$(join_json "$W/n1.json" "$W/n2.json")"
check '[ "$(/usr/bin/jq -r .text <<<"$nj")" = "First part ends here. Second part starts here." ] && /usr/bin/jq -e ".seams[0].label == \"cut\"" >/dev/null <<<"$nj"' "concatenated, labelled cut"

echo "=== argument order ==="
chunk p1 0 1185 "$pre $shared_a"
chunk p2 1155 2340 "$shared_b. $post"
pj="$(join_json "$W/p2.json" "$W/p1.json")"
check '/usr/bin/jq -e ".seams | length == 1" >/dev/null <<<"$pj" && grep -q "^We started" <<<"$(/usr/bin/jq -r .text <<<"$pj")"' "chunks are ordered by start time whatever the argument order"

echo "=== parity with the Bun prototype ==="
if command -v bun >/dev/null && [ -f "$ROOT/tool/chunk-join/join.ts" ]; then
  ( cd "$ROOT/tool/chunk-join" && bun run join.ts --algo sw --fallback keep --out "$W/bun.json" "$W/a.json" "$W/b.json" >/dev/null 2>&1 )
  check '[ "$(/usr/bin/jq -r .text "$W/bun.json" | tr -s " ")" = "$(tr -s " " <<<"$txt")" ]' "same joined text as tool/chunk-join/join.ts"
else
  echo "  SKIP  bun or the prototype is missing"
fi

echo
echo "chunk-join: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

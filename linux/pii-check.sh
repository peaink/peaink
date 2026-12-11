#!/usr/bin/env bash
# pii-check.sh -- fail when a file (a Linux binary or anything else bound for someone outside the
# family) names a home folder or the user who built it. The build-time gate of linux/build-static.sh,
# which runs where bun may not be installed; the release workflow's Linux build runs it
# through build-static.sh.
#
#   bash linux/pii-check.sh FILE... [--user NAME]...
#
# Matches (byte-level, case-sensitive substrings): "/home/", "/Users/", and each user name: the
# current user ($USER, `id -un`; not root, nor GitHub's hosted-runner account "runner"), $SUDO_USER when set, and every --user. A name shorter than four
# characters is refused as too broad to mean anything. Prints "pii-check: 0 matches in FILE" per clean
# file and exits 0; otherwise every distinct match (masked to its first character and length) and
# exit 1. Exit 2: usage or an unreadable file.
set -euo pipefail
files=() users=()
while [ $# -gt 0 ]; do
  case "$1" in
    --user) users+=("${2:?--user wants a name}"); shift 2 ;;
    -h|--help) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) files+=("$1"); shift ;;
  esac
done
[ "${#files[@]}" -gt 0 ] || { echo "pii-check: no file given" >&2; exit 2; }
users+=("${USER:-}" "$(id -un 2>/dev/null || true)" "${SUDO_USER:-}")
literals=("/home/" "/Users/")
for u in "${users[@]}"; do
  [ -n "$u" ] && [ "$u" != root ] || continue   # root: a build as root names no person, and "root" is in ordinary strings
  # GitHub's hosted runners build as the account "runner", which names no person and is a substring of ordinary
  # strings in the binary (the release workflow's first dry run, 2026-12-01: one match, with a binary byte-identical
  # to a local build as root, so nothing of the runner's was in it).
  [ "$u" = runner ] && [ "${GITHUB_ACTIONS:-}" = true ] && [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] && continue
  [ "${#u}" -ge 4 ] || { echo "pii-check: user name '$u' is shorter than 4 characters: too broad to screen for" >&2; exit 2; }
  literals+=("$u")
done
patterns=()
for l in "${literals[@]}"; do patterns+=(-e "$l"); done
rc=0
for f in "${files[@]}"; do
  [ -r "$f" ] || { echo "pii-check: cannot read $f" >&2; exit 2; }
  n="$( { LC_ALL=C grep -a -F -o "${patterns[@]}" "$f" || true; } | wc -l | tr -d ' ')"   # grep exits 1 on no match
  if [ "$n" = 0 ]; then
    echo "pii-check: 0 matches in $f"
  else
    rc=1
    echo "pii-check: $n match(es) in $f:" >&2
    LC_ALL=C grep -a -F -o "${patterns[@]}" "$f" | sort | uniq -c | while read -r count m; do
      echo "  $count x ${m:0:1}…(${#m})" >&2
    done
  fi
done
exit "$rc"

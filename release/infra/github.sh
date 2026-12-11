#!/usr/bin/env bash
# github.sh: the GitHub side of the release, once, through the REST API (gh, signed in as an organisation owner): the
# repository's merge settings, immutable releases, the environments the workflow names, and two rulesets, one
# for main and one for v* tags, with the release App as the only actor allowed past them. release/infra/README.md.
#
#   github.sh plan     print every call (the default; changes nothing)
#   github.sh apply    make them (environments and settings are idempotent PUTs; a ruleset with the same name is updated)
#
# Environment: GITHUB_REPOSITORY [brand.toml's org/repo], RELEASE_APP_ID (the release App's numeric App ID; the App is
# made from release/infra/apps/release-app.json). The secrets and variables release.yml reads are listed by
# release/infra/README.md (step "secrets"), not set here: their values come from the other one-time steps.
set -euo pipefail
die() { echo "github.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# shellcheck source=../../tool/lib/brand.sh
. "$here/../../tool/lib/brand.sh"
repo=${GITHUB_REPOSITORY:-$BRAND_GITHUB_ORG/$BRAND_GITHUB_REPO}
app=${RELEASE_APP_ID:-}
mode=${1:-plan}
case "$mode" in plan | apply) ;; *) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 64 ;; esac
[ "$mode" = plan ] || [[ $app =~ ^[0-9]+$ ]] || die "set RELEASE_APP_ID to the release App's numeric id"
app=${app:-<release App id>}

api() { # api METHOD PATH [JSON]: print, and in apply mode call
  printf '+ gh api -X %s %s%s\n' "$1" "$2" "${3:+ (json below)}"
  [ -z "${3:-}" ] || printf '%s\n' "$3" | sed 's/^/    /'
  [ "$mode" = apply ] || return 0
  if [ -n "${3:-}" ]; then printf '%s' "$3" | gh api -X "$1" "$2" --input - >/dev/null; else gh api -X "$1" "$2" >/dev/null; fi
}

policy() { # policy ENV NAME TYPE: one deployment branch or tag policy, added unless the environment has it already
  local have=""
  [ "$mode" = plan ] || have=$(gh api "repos/$repo/environments/$1/deployment-branch-policies" --jq '.branch_policies[] | "\(.name) \(.type // "branch")"')
  case $'\n'"$have"$'\n' in *$'\n'"$2 $3"$'\n'*) echo "  ($1 already admits $3 $2)" ;; *) api POST "repos/$repo/environments/$1/deployment-branch-policies" "{\"name\":\"$2\",\"type\":\"$3\"}" ;; esac
}

# Merges: squash only (one commit per pull request, its title the subject), the branch deleted after.
api PATCH "repos/$repo" '{"allow_squash_merge":true,"allow_merge_commit":false,"allow_rebase_merge":false,"delete_branch_on_merge":true,"squash_merge_commit_title":"PR_TITLE","squash_merge_commit_message":"PR_BODY"}'
# A published release can no longer change: its files and tag are fixed (the workflow publishes only complete releases).
api PUT "repos/$repo/immutable-releases"

# Environments. tag: release-plz's job, on main only. release: the only environment the signer Worker accepts, and
# every publishing credential, on v* tags only; no required reviewers (owner, 2026-12-01: releases are automatic once
# the gates pass). dry-run: holds nothing; the dry run's sign job names it so its OIDC token carries an environment,
# which only the dry run's own local signer accepts (release/signer-local.sh).
api PUT "repos/$repo/environments/tag" '{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}'
policy tag main branch
api PUT "repos/$repo/environments/release" '{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}'
policy release 'v*' tag
api PUT "repos/$repo/environments/dry-run" '{"deployment_branch_policy":null}'

# Rulesets. main: changes only through pull requests, history kept; the App may merge its own pull requests.
# v* tags: nobody creates, moves or deletes one but the App (release-plz pushes the tag with its token).
main_rules=$(cat <<EOF
{"name":"main","target":"branch","enforcement":"active",
 "conditions":{"ref_name":{"include":["~DEFAULT_BRANCH"],"exclude":[]}},
 "bypass_actors":[{"actor_id":$app,"actor_type":"Integration","bypass_mode":"pull_request"}],
 "rules":[{"type":"deletion"},{"type":"non_fast_forward"},
  {"type":"pull_request","parameters":{"required_approving_review_count":0,"dismiss_stale_reviews_on_push":false,"require_code_owner_review":false,"require_last_push_approval":false,"required_review_thread_resolution":false,"allowed_merge_methods":["squash"]}}]}
EOF
)
tag_rules=$(cat <<EOF
{"name":"release tags","target":"tag","enforcement":"active",
 "conditions":{"ref_name":{"include":["refs/tags/v*"],"exclude":[]}},
 "bypass_actors":[{"actor_id":$app,"actor_type":"Integration","bypass_mode":"always"}],
 "rules":[{"type":"creation"},{"type":"update"},{"type":"deletion"},{"type":"non_fast_forward"}]}
EOF
)
for body in "$main_rules" "$tag_rules"; do
  name=$(printf '%s' "$body" | sed -n 's/^{"name":"\([^"]*\)".*/\1/p')
  id=""
  [ "$mode" = plan ] || id=$(gh api "repos/$repo/rulesets" --jq ".[] | select(.name == \"$name\") | .id")
  if [ -n "$id" ]; then api PUT "repos/$repo/rulesets/$id" "$body"; else api POST "repos/$repo/rulesets" "$body"; fi
done
[ "$mode" = apply ] || echo "(plan only: RELEASE_APP_ID=<id> github.sh apply)"

#!/usr/bin/env bash
# r2.sh: the Cloudflare R2 bucket that serves the signed apt and rpm repositories, once: the bucket, its public custom
# domain (packaging/channels.toml repo_base_url), and an API token that can write to this bucket alone, whose S3
# credentials the release environment holds. release/infra/README.md.
#
#   r2.sh plan     print every command (the default)
#   r2.sh apply    make the bucket and attach the domain (wrangler); then print how to mint the bucket-scoped token
#
# Environment: CLOUDFLARE_ACCOUNT_ID (required), R2_BUCKET [packages], and wrangler signed in (or CLOUDFLARE_API_TOKEN
# with R2 and DNS edit on the account). The domain is repo_base_url's host; its zone must be on this Cloudflare account.
set -euo pipefail
die() { echo "r2.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
account=${CLOUDFLARE_ACCOUNT_ID:-}
bucket=${R2_BUCKET:-packages}
mode=${1:-plan}
case "$mode" in plan | apply) ;; *) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 64 ;; esac
[ -n "$account" ] || die "set CLOUDFLARE_ACCOUNT_ID"
base=$(sed -n 's/^repo_base_url = "\(.*\)"$/\1/p' "$here/../../packaging/channels.toml")
host=${base#https://}
host=${host%%/*}
zone=${host#*.}
[ -n "$host" ] || die "packaging/channels.toml has no repo_base_url"

run() { printf '+ %s\n' "$*"; [ "$mode" = apply ] && "$@"; return 0; }
run npx --yes wrangler@4 r2 bucket create "$bucket"
zone_id=$(curl -fsS -H "Authorization: Bearer ${CLOUDFLARE_API_TOKEN:-}" "https://api.cloudflare.com/client/v4/zones?name=$zone" 2>/dev/null | sed -n 's/.*"result":\[{"id":"\([0-9a-f]*\)".*/\1/p' || true)
run npx --yes wrangler@4 r2 bucket domain add "$bucket" --domain "$host" --zone-id "${zone_id:-<zone id of $zone>}" --min-tls 1.2
cat <<EOF

Then the token (Cloudflare dashboard, R2, Manage API tokens, or the API): permission "Object Read & Write", applied to
bucket "$bucket" only, no expiry. Its Access Key ID and Secret Access Key go to the release environment:
  gh secret set R2_ACCESS_KEY_ID     -R <org/repo> -e release
  gh secret set R2_SECRET_ACCESS_KEY -R <org/repo> -e release
  gh variable set R2_BUCKET   -R <org/repo> -e release -b $bucket
  gh variable set R2_ENDPOINT -R <org/repo> -e release -b https://$account.r2.cloudflarestorage.com
Check: curl -fsSI $base/ (after the first release: $base/apt/dists/stable/InRelease).
EOF

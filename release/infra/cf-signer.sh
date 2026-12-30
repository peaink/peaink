#!/usr/bin/env bash
# cf-signer.sh: the Cloudflare side of release signing, once: the signer Worker (release/signer) in the company's
# Cloudflare account, its two private keys in that account's Secrets Store, and the one value release.yml reads. The
# Worker signs only for this repository's release workflow on a v* tag in the `release` environment (its policy is
# rendered from wrangler.jsonc and checked before deploying). release/infra/README.md walks through it.
#
#   cf-signer.sh plan              print every step and the values it would use (the default; changes nothing)
#   cf-signer.sh apply             the account's Secrets Store (made if the account has none), then the Worker deployed
#                                  once both keys are in the store (the first apply makes the store; import; apply again)
#   cf-signer.sh import KEY        KEY's private key (mac-codesign or repository-signing), PEM on standard input, into the
#                                  Secrets Store; it must match the committed certificate (release/keys/<KEY>.pem). The
#                                  key is held in memory only: never written to disk, never printed, never an argument
#   cf-signer.sh check             the deployed Worker's policy and keys against the repository (signer/check.ts), then
#                                  the trust boundary: the account's members and account API tokens that can deploy
#                                  Worker code, and so read the keys
#   cf-signer.sh outputs           the `gh variable set` command for release.yml
#
# Environment: CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN (required; the token's scopes are listed in
# release/infra/README.md), GITHUB_REPOSITORY [brand.toml's org/repo], WORKER_NAME [<slug>-release-signer].
# Needs bun, curl, jq, openssl, and gh (signed in, to read the repository's numeric id).
set -euo pipefail
die() { echo "cf-signer.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
release="$(cd "$here/.." && pwd -P)"
signer="$release/signer"
# shellcheck source=../../tool/lib/brand.sh
. "$release/../tool/lib/brand.sh"
repo=${GITHUB_REPOSITORY:-$BRAND_GITHUB_ORG/$BRAND_GITHUB_REPO}
name=${WORKER_NAME:-$BRAND_SLUG-release-signer}
account=${CLOUDFLARE_ACCOUNT_ID:-}
keys=(mac-codesign repository-signing)
cmd=${1:-plan}
case "$cmd" in plan | apply | import | check | outputs) ;; *) sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'; exit 64 ;; esac
[ -n "$account" ] || die "set CLOUDFLARE_ACCOUNT_ID (the company account that holds $BRAND_DOMAIN)"
[ -n "${CLOUDFLARE_API_TOKEN:-}" ] || die "set CLOUDFLARE_API_TOKEN (scopes: release/infra/README.md)"
for t in bun curl jq openssl; do command -v "$t" >/dev/null || die "$t is needed"; done

# cf METHOD PATH [curl args...]: one Cloudflare API call; prints .result, fails on success == false.
cf() {
  local method=$1 path=$2 out
  shift 2
  out=$(curl -sS -X "$method" -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" -H "Content-Type: application/json" \
    "https://api.cloudflare.com/client/v4/accounts/$account$path" "$@") || die "$method $path: the request failed"
  [ "$(printf '%s' "$out" | jq -r .success)" = true ] || die "$method $path: $(printf '%s' "$out" | jq -c '.errors')"
  printf '%s' "$out" | jq -c .result
}

store_id() { cf GET /secrets_store/stores | jq -r '.[0].id // empty'; }
worker_url() {
  local sub
  sub=$(cf GET /workers/subdomain | jq -r .subdomain) || return 1
  [ -n "$sub" ] && [ "$sub" != null ] || die "the account has no workers.dev subdomain yet (Workers & Pages, once)"
  printf 'https://%s.%s.workers.dev' "$name" "$sub"
}
repo_id() {
  local id
  id=$(gh api "repos/$repo" --jq .id 2>/dev/null) && [[ $id =~ ^[0-9]+$ ]] || die "cannot read $repo's numeric id (gh api repos/$repo)"
  printf '%s' "$id"
}
cert_of() { # the committed certificate of a key
  local f="$release/keys/$1.pem"
  [ -f "$f" ] || die "$f is not committed yet (the key ceremony makes it: release/infra/README.md step 1)"
  printf '%s' "$f"
}
spki_sha256() { openssl pkey -pubin -outform DER 2>/dev/null | openssl dgst -sha256 -r | cut -d' ' -f1; }
secret_id() { # secret_id STORE NAME: the secret's id, empty when it does not exist
  cf GET "/secrets_store/stores/$1/secrets?search=$2&per_page=100" | jq -r --arg n "$2" 'first(.[] | select(.name == $n) | .id) // empty'
}

# config.ts and check.ts import the Worker's own modules (jose), so the lock is installed before any of them runs.
(cd "$signer" && bun install --frozen-lockfile </dev/null >/dev/null) || die "bun install in $signer failed"

case "$cmd" in
  plan | apply)
    url=$(worker_url)
    id=$(repo_id)
    store=$(store_id)
    echo "Worker     $name at $url"
    echo "policy     iss GitHub, aud $url, repository_id $id ($repo), environment release, ref refs/tags/v*, release.yml"
    if [ -z "$store" ]; then
      echo "+ create the account's Secrets Store (one per account, open beta: 100 secrets of up to 64 KiB)"
      [ "$cmd" = apply ] || { echo "(plan only: cf-signer.sh apply)"; exit 0; }
      store=$(cf POST /secrets_store/stores --data '{"name":"default"}' | jq -r '.id // .[0].id')
    fi
    echo "store      $store"
    missing=()
    for k in "${keys[@]}"; do
      s=$(bun "$signer/config.ts" secret-name "$k")
      if [ -n "$(secret_id "$store" "$s")" ]; then echo "secret     $s (present)"; else echo "secret     $s (missing: cf-signer.sh import $k)"; missing+=("$k"); fi
    done
    [ "$cmd" = apply ] || { echo "(plan only: cf-signer.sh apply)"; exit 0; }
    if [ ${#missing[@]} -gt 0 ]; then
      echo "cf-signer.sh: the store is ready; the Worker is deployed by the next apply, once ${missing[*]} is imported (it binds both secrets)"
      exit 0
    fi
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    bun "$signer/config.ts" render --out "$work/wrangler.json" --name "$name" --audience "$url" --repository-id "$id" --store-id "$store"
    WRANGLER_SEND_METRICS=false "$signer/node_modules/.bin/wrangler" deploy -c "$work/wrangler.json"
    echo "cf-signer.sh: deployed; next: cf-signer.sh check, then cf-signer.sh outputs"
    ;;
  import)
    k=${2:-}
    case " ${keys[*]} " in *" $k "*) ;; *) die "usage: import KEY < key.pem (KEY: ${keys[*]})" ;; esac
    [ ! -t 0 ] || die "pipe the private key in (PEM on standard input)"
    store=$(store_id)
    [ -n "$store" ] || die "the account has no Secrets Store yet: run cf-signer.sh apply first"
    cert=$(cert_of "$k")
    # In memory only: a shell variable, written to pipes by printf (a builtin: no process argument ever holds it).
    pem=$(cat)
    pem+=$'\n'
    printf '%s' "$pem" | openssl pkey -noout 2>/dev/null || die "standard input is not a private key (PEM)"
    [ "$(printf '%s' "$pem" | openssl pkey -pubout 2>/dev/null | spki_sha256)" = "$(openssl x509 -in "$cert" -noout -pubkey | spki_sha256)" ] ||
      die "that key is not the one in $cert"
    s=$(bun "$signer/config.ts" secret-name "$k")
    sid=$(secret_id "$store" "$s")
    if [ -n "$sid" ]; then
      printf '%s' "$pem" | jq -Rsc '{value: ., scopes: ["workers"]}' | cf PATCH "/secrets_store/stores/$store/secrets/$sid" --data-binary @- >/dev/null
      echo "cf-signer.sh: $s replaced (the Worker reads it on its next signature)"
    else
      printf '%s' "$pem" | jq -Rsc --arg n "$s" --arg c "release signing: $k (master in the owner's vault)" \
        '[{name: $n, value: ., scopes: ["workers"], comment: $c}]' | cf POST "/secrets_store/stores/$store/secrets" --data-binary @- >/dev/null
      echo "cf-signer.sh: $s stored"
    fi
    unset pem
    ;;
  check)
    url=$(worker_url)
    certs=()
    for k in "${keys[@]}"; do certs+=(--cert "$k=$(cert_of "$k")"); done
    bun "$signer/check.ts" "$url" "${certs[@]}" --repository-id "$(repo_id)" --environment release --ref-prefix refs/tags/v
    # The trust boundary (decisions 2026-12-02): whoever can deploy code to this Worker can read its keys.
    echo
    echo "Members who can deploy Worker code (and so read the keys):"
    cf GET "/members?per_page=50" | jq -r '.[] | select([.roles[]?.name] | any(test("Super Administrator|^Administrator|Workers"))) |
      "  \(.user.email)  \([.roles[]?.name] | join(", "))  2FA: \(.user.two_factor_authentication_enabled)"'
    # Cloudflare's names for that right: "Workers Scripts Write" (Edit in the dashboard), and since the roles per Worker
    # "Workers Admin", "Workers Editor", "Individual Workers Admin" and "Individual Workers Editor". A role for one other
    # Worker counts too: deploying any Worker is enough to bind this account's Secrets Store to it.
    echo "Account API tokens that can deploy Worker code:"
    cf GET "/tokens?per_page=50" | jq -r '.[] | . as $t | [.policies[]?.permission_groups[]?.name | select(test("Workers Scripts (Write|Edit)|Workers (Admin|Editor)"))] |
      select(length > 0) | "  \($t.name)  \(unique | join(", "))  status \($t.status)  expires \($t.expires_on // "never")"'
    ;;
  outputs)
    echo "gh variable set RELEASE_SIGNER_URL -R $repo -e release -b $(worker_url)"
    ;;
esac

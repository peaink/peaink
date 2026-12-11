#!/usr/bin/env bash
# signer-local.sh: an ephemeral signer for the workflow's dry run and the local rehearsal. It runs the same Worker
# (release/signer/src) under `wrangler dev` on the loopback interface, with throwaway keys (throwaway-keys.sh) in a local
# Secrets Store, so the dry run signs through the Worker's code, the PKCS#11 module, rcodesign and gpg exactly as a
# release does, with no Cloudflare account. release/README.md § Signing.
#
#   signer-local.sh start STATE_DIR --module LIB --repository-id N --environment E --ref-prefix P [--issuer URL] [--port N]
#       Make the keys, import them into the local store (then delete the files), start the Worker, wait until it
#       answers, check it holds the keys (signer/check.ts), and print the path of STATE_DIR/env, which sets the token's
#       environment (pkcs11.sh signer-env) plus MAC_CERT and REPO_PUBKEY (the throwaway public halves).
#       The policy flags are the Worker's own: a dry run passes its job's repository id, the `dry-run` environment and
#       its own ref; --issuer (default GitHub's) takes a loopback issuer for the rehearsal (signer/test/mock-oidc.ts).
#   signer-local.sh stop STATE_DIR
#
# Needs bun (the signer's packages are installed from its lock on first use), openssl, and what throwaway-keys.sh needs.
set -euo pipefail
die() { echo "signer-local.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
signer="$here/signer"
cmd=${1:-}
state=${2:-}
[ -n "$state" ] || die "usage: signer-local.sh start|stop STATE_DIR [...]"
shift 2

case "$cmd" in
  start)
    module="" repo_id="" environment="" ref_prefix="" issuer=() port=8787
    while [ $# -gt 0 ]; do
      case "$1" in
        --module) module=$2; shift 2 ;;
        --repository-id) repo_id=$2; shift 2 ;;
        --environment) environment=$2; shift 2 ;;
        --ref-prefix) ref_prefix=$2; shift 2 ;;
        --issuer) issuer=(--issuer "$2"); shift 2 ;;
        --port) port=$2; shift 2 ;;
        *) die "unknown option $1" ;;
      esac
    done
    [ -f "$module" ] || die "--module must name the built PKCS#11 module (pkcs11.sh build-module)"
    [ -n "$repo_id" ] && [ -n "$environment" ] && [ -n "$ref_prefix" ] || die "--repository-id, --environment and --ref-prefix are required"
    mkdir -p "$state"
    chmod 700 "$state"
    state=$(cd "$state" && pwd -P)
    [ -d "$signer/node_modules" ] || (cd "$signer" && bun install --frozen-lockfile >&2)
    wrangler="$signer/node_modules/.bin/wrangler"
    export WRANGLER_SEND_METRICS=false
    url="http://127.0.0.1:$port"

    bash "$here/throwaway-keys.sh" "$state/keys"
    bun "$signer/config.ts" render --out "$state/wrangler.json" --name release-signer-local --audience "$url" \
      --repository-id "$repo_id" --store-id local --environment "$environment" --ref-prefix "$ref_prefix" ${issuer[@]+"${issuer[@]}"}
    # Each key into the local store from standard input (wrangler reads a piped value), then the file is deleted.
    for pair in mac-codesign:mac.key repository-signing:repo.key; do
      name=$(bun "$signer/config.ts" secret-name "${pair%%:*}")
      "$wrangler" secrets-store secret create local --name "$name" --scopes workers --persist-to "$state/wrangler-state" \
        -c "$state/wrangler.json" < "$state/keys/${pair#*:}" > "$state/import.log" 2>&1 || { cat "$state/import.log" >&2; die "could not import ${pair%%:*}"; }
      rm -f "$state/keys/${pair#*:}"
    done

    "$wrangler" dev -c "$state/wrangler.json" --persist-to "$state/wrangler-state" --ip 127.0.0.1 --port "$port" \
      --log-level log > "$state/wrangler.log" 2>&1 &
    echo $! > "$state/wrangler.pid"
    for _ in $(seq 1 90); do
      curl --noproxy '*' -fsS "$url/v1/policy" >/dev/null 2>&1 && break
      kill -0 "$(cat "$state/wrangler.pid")" 2>/dev/null || { tail -20 "$state/wrangler.log" >&2; die "wrangler dev exited"; }
      sleep 1
    done
    curl --noproxy '*' -fsS "$url/v1/policy" >/dev/null || { tail -20 "$state/wrangler.log" >&2; die "the local signer did not answer in 90 s"; }
    NO_PROXY='*' bun "$signer/check.ts" "$url" --cert "mac-codesign=$state/keys/mac-codesign.pem" \
      --cert "repository-signing=$state/keys/openpgp/repository-signing.pem" \
      --repository-id "$repo_id" --environment "$environment" --ref-prefix "$ref_prefix" ${issuer[@]+"${issuer[@]}"} >&2

    env=$(bash "$here/pkcs11.sh" signer-env "$state/token" "$url" "$module" "$state/keys/mac-codesign.pem" "$state/keys/openpgp/repository-signing.pem")
    {
      cat "$env"
      echo "export MAC_CERT='$state/keys/mac-codesign.pem'"
      echo "export REPO_PUBKEY='$state/keys/openpgp/repository.asc'"
      # The loopback signer is never reached through a proxy.
      echo "export NO_PROXY='127.0.0.1,localhost'"
    } > "$state/env"
    echo "$state/env"
    ;;
  stop)
    [ -f "$state/wrangler.pid" ] || exit 0
    pid=$(cat "$state/wrangler.pid")
    pkill -TERM -P "$pid" 2>/dev/null || true
    kill -TERM "$pid" 2>/dev/null || true
    rm -f "$state/wrangler.pid"
    ;;
  *) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 64 ;;
esac

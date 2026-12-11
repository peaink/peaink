#!/usr/bin/env bash
# pkcs11.sh: the PKCS#11 tokens the release uses. Signing goes through one token, the signer's (release/signer/pkcs11,
# labelled "release"): its two keys live in the signer Worker, the real one for a release and a local one for a dry run
# (release/signer-local.sh), and rcodesign (the Mac bundle) and gpg's gnupg-pkcs11-scd (the apt and rpm repository)
# drive it through the same PKCS#11 calls either way, so a dry run proves the code path the release takes. A throwaway
# SoftHSM token serves only keys.sh, which binds the repository subkey once, offline. release/README.md § Signing.
#
#   pkcs11.sh build-module OUT_DIR                the signer's PKCS#11 module, built from its lock (cargo --locked) and
#                                                 copied to OUT_DIR; prints its path
#   pkcs11.sh signer-env STATE_DIR URL MODULE MAC_CERT REPO_CERT
#                                                 the environment for the signer's token (written to STATE_DIR/env,
#                                                 whose path is printed): PKCS11_MODULE, RELEASE_PKCS11_TOKEN,
#                                                 RELEASE_PKCS11_PIN, RELEASE_SIGNER_URL, RELEASE_SIGNER_AUDIENCE (the
#                                                 URL), RELEASE_SIGNER_CERTS (each key's certificate)
#   pkcs11.sh softhsm-init STATE_DIR              a fresh SoftHSM token labelled "release" under STATE_DIR; prints
#                                                 the environment to source (PKCS11_MODULE, SOFTHSM2_CONF, RELEASE_PKCS11_PIN)
#   pkcs11.sh softhsm-import LABEL KEY.pem CERT.pem   put a private key and its certificate into that token under
#                                                 LABEL (the same CKA_ID for both, as gnupg-pkcs11-scd needs)
#   pkcs11.sh list                                the token's objects (pkcs11-tool), never any key material
#
# The signer's token ignores the PIN (RELEASE_PKCS11_PIN is "unused"): its credential is the job's GitHub OIDC token,
# which the module requests for each signature. Key material only ever passes through files the caller made in a
# private folder; nothing here prints it.
set -euo pipefail
die() { echo "pkcs11.sh: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null || die "$1 is not installed (${2:-apt-get install $1})"; }

softhsm_lib() {
  local l
  for l in /usr/lib/softhsm/libsofthsm2.so /usr/lib/x86_64-linux-gnu/softhsm/libsofthsm2.so /usr/lib/aarch64-linux-gnu/softhsm/libsofthsm2.so /opt/homebrew/lib/softhsm/libsofthsm2.so; do
    [ -f "$l" ] && { echo "$l"; return; }
  done
  die "libsofthsm2.so not found (apt-get install softhsm2)"
}

cmd="${1:-}"
shift || true
case "$cmd" in
  softhsm-init)
    [ $# -eq 1 ] || die "usage: softhsm-init STATE_DIR"
    need softhsm2-util softhsm2
    state=$1
    mkdir -p "$state/tokens"
    chmod 700 "$state"
    printf 'directories.tokendir = %s/tokens\nobjectstore.backend = file\nlog.level = ERROR\n' "$state" > "$state/softhsm2.conf"
    export SOFTHSM2_CONF="$state/softhsm2.conf"
    # A throwaway token: its PIN guards nothing beyond this run's folder.
    pin=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')
    softhsm2-util --init-token --free --label release --so-pin "$pin" --pin "$pin" >/dev/null
    {
      echo "export SOFTHSM2_CONF='$state/softhsm2.conf'"
      echo "export PKCS11_MODULE='$(softhsm_lib)'"
      echo "export RELEASE_PKCS11_TOKEN='release'"
      echo "export RELEASE_PKCS11_PIN='$pin'"
    } > "$state/env"
    echo "$state/env"
    ;;
  softhsm-import)
    [ $# -eq 3 ] || die "usage: softhsm-import LABEL KEY.pem CERT.pem"
    need pkcs11-tool opensc
    need openssl
    label=$1 key=$2 cert=$3
    : "${PKCS11_MODULE:?source the env softhsm-init printed}" "${RELEASE_PKCS11_PIN:?}"
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    chmod 700 "$work"
    # One CKA_ID per label, derived from it, so the key and its certificate pair up.
    id=$(printf '%s' "$label" | openssl dgst -sha256 -r | cut -c1-16)
    openssl pkcs8 -topk8 -nocrypt -in "$key" -outform DER -out "$work/key.der"
    openssl x509 -in "$cert" -outform DER -out "$work/cert.der"
    p11=(pkcs11-tool --module "$PKCS11_MODULE" --token-label "$RELEASE_PKCS11_TOKEN" --login --pin "$RELEASE_PKCS11_PIN")
    "${p11[@]}" --write-object "$work/key.der" --type privkey --id "$id" --label "$label" --usage-sign >/dev/null
    "${p11[@]}" --write-object "$work/cert.der" --type cert --id "$id" --label "$label" >/dev/null
    echo "pkcs11.sh: $label imported (CKA_ID $id)"
    ;;
  build-module)
    [ $# -eq 1 ] || die "usage: build-module OUT_DIR"
    need cargo "rustup: https://rustup.rs"
    out=$1
    src="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/signer/pkcs11"
    target=${CARGO_TARGET_DIR:-$src/target}
    cargo build --quiet --locked --release --manifest-path "$src/Cargo.toml" --target-dir "$target" >&2
    case "$(uname -s)" in Darwin) lib=librelease_signer_pkcs11.dylib ;; *) lib=librelease_signer_pkcs11.so ;; esac
    mkdir -p "$out"
    cp "$target/release/$lib" "$out/$lib"
    echo "$out/$lib"
    ;;
  signer-env)
    [ $# -eq 5 ] || die "usage: signer-env STATE_DIR URL MODULE MAC_CERT REPO_CERT"
    state=$1 url=${2%/} module=$3 mac=$4 repo=$5
    [[ $url =~ ^https://[^/]+$|^http://(127\.0\.0\.1|localhost):[0-9]+$ ]] || die "URL must be https://HOST (or http on the loopback interface), not $url"
    for f in "$module" "$mac" "$repo"; do [ -f "$f" ] || die "$f does not exist"; done
    mkdir -p "$state"
    chmod 700 "$state"
    abs() { (cd "$(dirname "$1")" && printf '%s/%s' "$(pwd -P)" "$(basename "$1")"); }
    module=$(abs "$module")
    mac=$(abs "$mac")
    repo=$(abs "$repo")
    {
      echo "export PKCS11_MODULE='$module'"
      echo "export RELEASE_PKCS11_TOKEN='release'"
      echo "export RELEASE_PKCS11_PIN='unused'"
      echo "export RELEASE_SIGNER_URL='$url'"
      echo "export RELEASE_SIGNER_AUDIENCE='$url'"
      echo "export RELEASE_SIGNER_CERTS='mac-codesign=$mac,repository-signing=$repo'"
    } > "$state/env"
    echo "$state/env"
    ;;
  list)
    need pkcs11-tool opensc
    : "${PKCS11_MODULE:?source the env an init printed}"
    pkcs11-tool --module "$PKCS11_MODULE" --token-label "${RELEASE_PKCS11_TOKEN:-release}" --login --pin "${RELEASE_PKCS11_PIN:-unused}" --list-objects 2>/dev/null \
      | grep -E '^(Private Key|Certificate|Public Key) Object|label:|ID:|Usage:' || true
    ;;
  *)
    sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'
    exit 64
    ;;
esac

#!/usr/bin/env bash
# keys.sh: the public halves of the release's two signing keys, made from their private keys. Run once by the owner for
# the real keys (release/infra/README.md, step "keys": the private keys come from and go to the vault, and from there to
# the signer Worker's Secrets Store), and by every dry run and rehearsal for throwaway keys, so both take this path.
#
#   keys.sh mac-cert KEY.pem OUT_CERT.pem
#       The Mac's self-signed code-signing certificate: subject CN=<identifier>, O=<company> (brand.toml), RSA, ten years,
#       code-signing extended key usage. Its SHA-1 is the bundle's designated requirement (release/requirement.ts), so it
#       is made once and never replaced (a new certificate costs every person their permission grants once).
#   keys.sh openpgp KEY.pem OUT_DIR
#       The apt and rpm repository key: a certify-only RSA 4096 primary made here, with KEY.pem bound to it as the signing
#       subkey through a temporary PKCS#11 token (the keygrip depends only on the public key, so the same subkey then
#       signs through the signer's token). Writes OUT_DIR/repository.asc (public: primary and subkey),
#       OUT_DIR/repository-signing.pem (a self-signed certificate of the subkey's RSA key: gnupg-pkcs11-scd finds keys
#       through certificates, so the signer's token shows the key with it) and OUT_DIR/primary-secret.asc (the primary's
#       secret key, for the vault only; nothing else ever needs it), and prints both fingerprints.
#
# Needs openssl; openpgp also needs gpg, softhsm2, opensc and gnupg-pkcs11-scd (Linux; the rehearsal image has them).
# Nothing here prints key material; OUT_DIR is created 0700.
set -euo pipefail
die() { echo "keys.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# shellcheck source=../tool/lib/brand.sh
. "$here/../tool/lib/brand.sh"

case "${1:-}" in
  mac-cert)
    [ $# -eq 3 ] || die "usage: mac-cert KEY.pem OUT_CERT.pem"
    key=$2 out=$3
    cnf=$(mktemp)
    trap 'rm -f "$cnf"' EXIT
    cat > "$cnf" <<EOF
[req]
distinguished_name = dn
prompt = no
x509_extensions = ext
[dn]
CN = $IDENTITY_RDNS
O = $BRAND_COMPANY
[ext]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
subjectKeyIdentifier = hash
EOF
    openssl req -new -x509 -key "$key" -config "$cnf" -days 3650 -sha256 -out "$out"
    openssl x509 -in "$out" -noout -subject -enddate -fingerprint -sha1
    ;;
  openpgp)
    [ $# -eq 3 ] || die "usage: openpgp KEY.pem OUT_DIR"
    key=$2 out=$3
    mkdir -p "$out"
    chmod 700 "$out"
    work=$(mktemp -d)
    trap 'GNUPGHOME="$work/gnupg" gpgconf --kill all 2>/dev/null || true; rm -rf "$work"' EXIT
    chmod 700 "$work"
    # gnupg-pkcs11-scd finds keys through certificates: one for KEY.pem, committed beside repository.asc (only its public
    # key matters to gpg; the signer's token shows it under the label repository-signing).
    openssl req -new -x509 -key "$key" -subj "/CN=$IDENTITY_RDNS repository signing/O=$BRAND_COMPANY" -days 3650 -sha256 \
      -out "$out/repository-signing.pem" 2>/dev/null
    # shellcheck disable=SC1090
    . "$(bash "$here/pkcs11.sh" softhsm-init "$work/hsm")"
    bash "$here/pkcs11.sh" softhsm-import repository-signing "$key" "$out/repository-signing.pem" >/dev/null
    bash "$here/gpg-pkcs11.sh" setup "$work/gnupg" >/dev/null
    export GNUPGHOME="$work/gnupg"
    grip=$(bash "$here/gpg-pkcs11.sh" keygrips "$work/gnupg")
    [ "$(printf '%s\n' "$grip" | wc -l | tr -d ' ')" = 1 ] || die "expected one key in the temporary token"
    uid="$BRAND_COMPANY ($BRAND_DISPLAY_NAME packages)"
    gpg --batch --quiet --pinentry-mode loopback --passphrase '' --quick-gen-key "$uid" rsa4096 cert never
    fpr=$(gpg --with-colons --list-keys "$uid" | awk -F: '$1 == "fpr" && !f { print $10; f = 1 }')
    # addkey, (13) existing key by keygrip, usage exactly Sign (=S; toggling E would set the restricted-encryption
    # flag on GnuPG 2.4), no expiry. The binding's back-signature is made by the token key through the agent.
    printf '%s\n' addkey 13 "$grip" =S 0 save | gpg --batch --expert --command-fd 0 --status-fd 2 --edit-key "$fpr" 2>/dev/null
    sub=$(gpg --with-colons --list-keys "$fpr" | awk -F: '$1 == "sub" && $12 == "s" { s = 1; next } s == 1 && $1 == "fpr" { print $10; s = 2 }')
    [ -n "$sub" ] || die "the signing subkey was not bound"
    gpg --batch --armor --export "$fpr" > "$out/repository.asc"
    gpg --batch --armor --pinentry-mode loopback --passphrase '' --export-secret-keys "$fpr" > "$out/primary-secret.asc"
    chmod 600 "$out/primary-secret.asc"
    echo "primary $fpr"
    echo "signing-subkey $sub"
    ;;
  *)
    sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'
    exit 64
    ;;
esac

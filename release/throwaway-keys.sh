#!/usr/bin/env bash
# throwaway-keys.sh: stand-ins for the release's two keys, for the workflow's dry run and the local rehearsal. They are
# made by the same script the owner's one-time ceremony uses (release/keys.sh) and then handed to a local signer
# (release/signer-local.sh), so a dry run signs through the same Worker code, PKCS#11 module, rcodesign and gpg path a
# release takes. They live only in STATE_DIR and die with it.
#
#   throwaway-keys.sh STATE_DIR      writes, in STATE_DIR (0700):
#                                      mac.key, repo.key               the private keys (PEM; signer-local.sh imports
#                                                                      them into its local store and deletes them)
#                                      mac-codesign.pem                stand-in for release/keys/mac-codesign.pem
#                                      openpgp/repository.asc          stand-in for release/keys/repository.asc
#                                      openpgp/repository-signing.pem  stand-in for release/keys/repository-signing.pem
#
# Needs openssl, and what keys.sh openpgp needs (gpg, softhsm2, opensc, gnupg-pkcs11-scd).
set -euo pipefail
die() { echo "throwaway-keys.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
[ $# -eq 1 ] || die "usage: throwaway-keys.sh STATE_DIR"
state=$1
mkdir -p "$state"
chmod 700 "$state"
umask 077
openssl genrsa -out "$state/mac.key" 3072 2>/dev/null
openssl genrsa -out "$state/repo.key" 3072 2>/dev/null
bash "$here/keys.sh" mac-cert "$state/mac.key" "$state/mac-codesign.pem" >/dev/null
bash "$here/keys.sh" openpgp "$state/repo.key" "$state/openpgp" >/dev/null
rm -f "$state/openpgp/primary-secret.asc"
echo "throwaway-keys.sh: two throwaway keys in $state" >&2

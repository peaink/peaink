#!/usr/bin/env bash
# gpg-pkcs11.sh: a GnuPG home whose private keys live in the release's PKCS#11 token (release/pkcs11.sh), through
# gnupg-pkcs11-scd, GnuPG's smartcard daemon for PKCS#11. gpg, gpgv-checked apt metadata and rpmsign then sign with
# the token's key without ever holding it. release/README.md § Signing.
#
#   gpg-pkcs11.sh setup GNUPGHOME [PUBKEY.asc]   write the agent and daemon configuration, import the public key (the
#                                                repository key: release/keys/), and let the agent learn the token's keys
#   gpg-pkcs11.sh keygrips GNUPGHOME             the keygrips the token holds, one per line
#
# Needs the environment release/pkcs11.sh printed (PKCS11_MODULE, RELEASE_PKCS11_PIN, and the signer's RELEASE_SIGNER_*
# or SoftHSM's SOFTHSM2_CONF), and for the signer's token the job's ACTIONS_ID_TOKEN_REQUEST_URL/TOKEN: the agent is
# started from this script, so it and gnupg-pkcs11-scd inherit all of them. The PIN reaches the agent through a pinentry
# script in GNUPGHOME that reads it from a 0600 file there; the signer's token ignores it.
set -euo pipefail
die() { echo "gpg-pkcs11.sh: $*" >&2; exit 1; }
command -v gnupg-pkcs11-scd >/dev/null || die "gnupg-pkcs11-scd is not installed (apt-get install gnupg-pkcs11-scd)"
cmd="${1:-}"
home="${2:-}"
[ -n "$home" ] || die "usage: gpg-pkcs11.sh setup|keygrips GNUPGHOME [PUBKEY.asc]"
export GNUPGHOME="$home"

case "$cmd" in
  setup)
    : "${PKCS11_MODULE:?source the env release/pkcs11.sh printed}" "${RELEASE_PKCS11_PIN:?}"
    mkdir -p "$home"
    chmod 700 "$home"
    umask 077
    printf '%s' "$RELEASE_PKCS11_PIN" > "$home/pin"
    # A pinentry that answers every GETPIN with the token's PIN and nothing else (Assuan protocol).
    cat > "$home/pinentry.sh" <<EOF
#!/bin/sh
echo "OK ready"
while IFS= read -r line; do
  case "\$line" in
    GETPIN*) printf 'D %s\nOK\n' "\$(cat '$home/pin')" ;;
    BYE*) echo OK; exit 0 ;;
    *) echo OK ;;
  esac
done
EOF
    chmod 700 "$home/pinentry.sh"
    {
      echo "scdaemon-program $(command -v gnupg-pkcs11-scd)"
      echo "pinentry-program $home/pinentry.sh"
      echo "allow-loopback-pinentry"
    } > "$home/gpg-agent.conf"
    # The daemon reads its environment from the agent, which inherits ours: RELEASE_SIGNER_* or SOFTHSM2_CONF.
    {
      echo "providers p1"
      echo "provider-p1-library $PKCS11_MODULE"
      echo "provider-p1-allow-protected-auth"
    } > "$home/gnupg-pkcs11-scd.conf"
    # SHA-256 for every signature: the repository metadata, rpm headers and the subkey binding.
    printf '%s\n' "personal-digest-preferences SHA256" "cert-digest-algo SHA256" "digest-algo SHA256" > "$home/gpg.conf"
    gpgconf --kill all 2>/dev/null || true
    [ -z "${3:-}" ] || gpg --batch --quiet --import "$3"
    gpg-connect-agent "LEARN --force" /bye >/dev/null
    n=$(gpg-connect-agent "KEYINFO --list" /bye | awk '$1 == "S" && $2 == "KEYINFO" && $4 == "T"' | wc -l | tr -d ' ')
    [ "$n" -gt 0 ] || die "the agent learnt no key from the token (no certificate objects? see release/pkcs11.sh)"
    echo "gpg-pkcs11.sh: $n token key(s) known to the agent in $home"
    ;;
  keygrips)
    gpg-connect-agent "KEYINFO --list" /bye | awk '$1 == "S" && $2 == "KEYINFO" && $4 == "T" { print $3 }'
    ;;
  *) die "unknown command $cmd" ;;
esac

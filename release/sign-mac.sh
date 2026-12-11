#!/usr/bin/env bash
# sign-mac.sh: sign the Mac bundle on Linux with rcodesign through the release's PKCS#11 token (release/pkcs11.sh): the
# key "mac-codesign" in the signer Worker for a release, a throwaway key in a local copy of it for a dry run.
# release/README.md § Signing.
#
#   sign-mac.sh APP CERT.pem [--entitlements FILE] [--runtime]
#
# APP is <display name>.app as packaging/mac/bundle.sh wrote it (unsigned). CERT.pem is the certificate whose key the token
# holds (release/keys/mac-codesign.pem for a release). The designated requirement is compiled here from the bundle's
# identifier and that certificate (release/requirement.ts), because rcodesign makes none for a self-signed certificate,
# and without one macOS would key every permission grant on the build's hash. --runtime turns on the hardened runtime
# (packaging/mac/signing.toml says whether). No timestamp server: Apple's accepts only Apple-issued certificates, and a
# self-signed signature needs none to stay valid.
#
# Needs: rcodesign (bun release/tool.ts install rcodesign), bun, and the environment release/pkcs11.sh printed.
set -euo pipefail
die() { echo "sign-mac.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
[ $# -ge 2 ] || die "usage: sign-mac.sh APP CERT.pem [--entitlements FILE] [--runtime]"
app=$1 cert=$2
shift 2
ent="" runtime=0
while [ $# -gt 0 ]; do
  case "$1" in
    --entitlements) ent=${2:?--entitlements needs a file}; shift 2 ;;
    --runtime) runtime=1; shift ;;
    *) die "unknown option $1" ;;
  esac
done
[ -f "$app/Contents/Info.plist" ] || die "$app is not a bundle (no Contents/Info.plist)"
: "${PKCS11_MODULE:?source the env release/pkcs11.sh printed}" "${RELEASE_PKCS11_TOKEN:?}" "${RELEASE_PKCS11_PIN:?}"
command -v rcodesign >/dev/null || die "rcodesign is not on PATH (bun release/tool.ts install rcodesign --dir ...)"

# The bundle identifier, read with grep: plutil is macOS-only and the plist is XML (bundle.sh writes it so).
id=$(tr -d '\n\t ' < "$app/Contents/Info.plist" | sed -n 's:.*<key>CFBundleIdentifier</key><string>\([^<]*\)</string>.*:\1:p')
[ -n "$id" ] || die "no CFBundleIdentifier in $app/Contents/Info.plist"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
bun "$here/requirement.ts" compile "$id" "$cert" "$work/requirement.bin"

# --pkcs11-pin, not --pkcs11-pin-env: at the pinned commit the -env form never logs in, so the key stays invisible
# ("private key with CKA_LABEL ... not found"; measured 2026-12-01). The signer's token ignores the PIN: its credential
# is the job's OIDC token.
args=(sign
  --pkcs11-library "$PKCS11_MODULE"
  --pkcs11-token-label "$RELEASE_PKCS11_TOKEN"
  --pkcs11-pin "$RELEASE_PKCS11_PIN"
  --pkcs11-certificate-file "$cert"
  --pkcs11-key-label mac-codesign
  --code-requirements-file "$work/requirement.bin"
  --timestamp-url none)
[ -z "$ent" ] || args+=(--entitlements-xml-file "$ent")
[ "$runtime" = 0 ] || args+=(--code-signature-flags runtime)
rcodesign "${args[@]}" "$app"
rcodesign verify "$app/Contents/MacOS/$(tr -d '\n\t ' < "$app/Contents/Info.plist" | sed -n 's:.*<key>CFBundleExecutable</key><string>\([^<]*\)</string>.*:\1:p')"
echo "sign-mac.sh: signed $app as $id"

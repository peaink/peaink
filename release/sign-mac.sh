#!/usr/bin/env bash
# sign-mac.sh: sign the Mac bundle on Linux with rcodesign through the release's PKCS#11 token (release/pkcs11.sh): the
# key "mac-codesign" in the signer Worker for a release, a throwaway key in a local copy of it for a dry run.
# release/README.md § Signing.
#
#   sign-mac.sh APP CERT.pem [--entitlements FILE] [--runtime]
#   sign-mac.sh PROGRAM CERT.pem --identifier ID [--runtime]
#
# The second form signs one bare Mach-O program under identifier ID: the local speech engine's helper
# (crates/local-asr), which the app downloads from the release only once someone chooses that engine, signed by the
# same key as the app, under <rdns>.local-asr, before its pin is written into the bundle. Only while
# packaging/channels.toml's [local_asr] offer is true.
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
[ $# -ge 2 ] || die "usage: sign-mac.sh APP CERT.pem [--entitlements FILE] [--runtime] | PROGRAM CERT.pem --identifier ID [--runtime]"
app=$1 cert=$2
shift 2
ent="" runtime=0 id=""
while [ $# -gt 0 ]; do
  case "$1" in
    --entitlements) ent=${2:?--entitlements needs a file}; shift 2 ;;
    --runtime) runtime=1; shift ;;
    --identifier) id=${2:?--identifier needs an identifier}; shift 2 ;;
    *) die "unknown option $1" ;;
  esac
done
if [ -n "$id" ]; then
  [ -f "$app" ] && [ ! -d "$app" ] || die "--identifier signs one program file; $app is not one"
  [ -z "$ent" ] || die "--identifier signs a bare program, with no entitlements"
  [[ $id =~ ^[A-Za-z0-9.-]+$ ]] || die "--identifier $id is not a reverse-DNS identifier"
else
  [ -f "$app/Contents/Info.plist" ] || die "$app is not a bundle (no Contents/Info.plist)"
fi
: "${PKCS11_MODULE:?source the env release/pkcs11.sh printed}" "${RELEASE_PKCS11_TOKEN:?}" "${RELEASE_PKCS11_PIN:?}"
command -v rcodesign >/dev/null || die "rcodesign is not on PATH (bun release/tool.ts install rcodesign --dir ...)"

# The bundle identifier, read with grep: plutil is macOS-only and the plist is XML (bundle.sh writes it so).
[ -n "$id" ] || id=$(tr -d '\n\t ' < "$app/Contents/Info.plist" | sed -n 's:.*<key>CFBundleIdentifier</key><string>\([^<]*\)</string>.*:\1:p')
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
if [ -f "$app" ]; then
  # A bare program carries no Info.plist, so its identifier is given (rcodesign would take the file name).
  rcodesign "${args[@]}" --binary-identifier "$id" "$app"
  rcodesign verify "$app"
  echo "sign-mac.sh: signed $app as $id"
  exit 0
fi
rcodesign "${args[@]}" "$app"
rcodesign verify "$app/Contents/MacOS/$(tr -d '\n\t ' < "$app/Contents/Info.plist" | sed -n 's:.*<key>CFBundleExecutable</key><string>\([^<]*\)</string>.*:\1:p')"
echo "sign-mac.sh: signed $app as $id"

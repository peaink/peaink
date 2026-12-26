#!/usr/bin/env bash
# rehearse-signing.sh: the release's whole signing path, end to end, on a Mac with OrbStack and no account anywhere.
# Inside one fresh ubuntu:24.04 container (the signing job's system) it builds the PKCS#11 module and rcodesign from
# their locks, starts a stand-in for GitHub's OIDC token service (signer/test/mock-oidc.ts) and the signer Worker under
# wrangler dev with throwaway keys (signer-local.sh), then signs exactly as the workflow's sign job does: a test
# <display name>.app with rcodesign (sign-mac.sh) after a test local speech engine helper (sign-mac.sh --identifier) whose pin
# it then carries, and a test .rpm, the apt and the rpm indexes with gpg through
# gnupg-pkcs11-scd (gpg-pkcs11.sh, linux-repo.sh). Back on the Mac, Apple's codesign checks the bundle and its
# designated requirement, and verify-linux.sh installs from the signed repository with apt and dnf in fresh containers.
# Also shows that a token for another ref is refused. release/README.md § Proving it locally.
#
#   rehearse-signing.sh OUT_DIR        everything lands in OUT_DIR (the signed bundle, the repository, the logs)
#
# The test app is a one-line C program in a bundle under a rehearsal identifier (<rdns>.rehearsal), never the real app;
# the test packages hold a shell script that prints the version. Needs docker (OrbStack), cc, codesign, bun.
set -euo pipefail
die() { echo "rehearse-signing.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
root="$(cd "$here/.." && pwd -P)"
# shellcheck source=../tool/lib/brand.sh
. "$root/tool/lib/brand.sh"
version=0.0.0

if [ "${1:-}" = --inside ]; then
  # ── inside the container: /src is the checkout (read-only), /out the results ─────────────────────────────────────
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends ca-certificates curl git unzip build-essential pkg-config openssl jq \
    softhsm2 opensc gnupg gpg-agent gnupg-pkcs11-scd rpm createrepo-c apt-utils zip >/dev/null
  [ -x /root/.cargo/bin/cargo ] || curl -fsSL https://sh.rustup.rs | sh -s -- -y -q --profile minimal >/dev/null
  export PATH="/root/.cargo/bin:/root/.bun/bin:/work/bin:$PATH"
  : "${BUN_VERSION:?the host passes BUN_VERSION from the workflow}"
  [ -x /root/.bun/bin/bun ] || curl -fsSL https://bun.sh/install | bash -s "bun-v$BUN_VERSION" >/dev/null
  mkdir -p /work
  # The checkout's release tooling, without the host's build products.
  tar -C /src --exclude node_modules --exclude target -cf - release tool/lib packaging/channels.toml packaging/templates | tar -C /work -xf -
  cd /work
  export CARGO_TARGET_DIR=/root/target
  bun release/tool.ts install node nfpm rcodesign --dir /work/bin > /out/tools.log 2>&1 || { tail -30 /out/tools.log; exit 1; }
  module=$(bash release/pkcs11.sh build-module /work/lib)

  bun release/signer/test/mock-oidc.ts --env-file /work/oidc.env > /out/mock-oidc.log 2>&1 &
  for _ in $(seq 1 30); do [ -s /work/oidc.env ] && break; sleep 1; done
  # shellcheck disable=SC1091
  . /work/oidc.env
  env=$(bash release/signer-local.sh start /work/signer --module "$module" --repository-id 1 --environment release \
    --ref-prefix refs/tags/v --issuer "$MOCK_OIDC_ISSUER")
  trap 'cp /work/signer/wrangler.log /out/wrangler.log 2>/dev/null || true; bash release/signer-local.sh stop /work/signer' EXIT
  # shellcheck disable=SC1090
  . "$env"

  # The Mac bundle, as the sign job does it: the local speech engine's helper first (a bare program, as the sign job
  # signs it while packaging/channels.toml's [local_asr] offer is true), its pin into the bundle, then the bundle.
  mkdir -p work && tar -C work -xf /out/unsigned-app.tar
  app="work/$BRAND_DISPLAY_NAME.app"
  cp /out/unsigned-helper /out/helper
  bash release/sign-mac.sh /out/helper "$MAC_CERT" --identifier "$IDENTITY_RDNS.rehearsal.local-asr" --runtime
  mkdir -p "$app/Contents/Resources"
  bun release/channels.ts local-asr-pin --system mac --version "$version" --file /out/helper > "$app/Contents/Resources/local-asr-helper.pin"
  bash release/sign-mac.sh "$app" "$MAC_CERT"
  tar -C work -cf /out/signed-app.tar "$BRAND_DISPLAY_NAME.app"
  cp "$MAC_CERT" /out/mac-codesign.pem

  # Test packages with the release's names, then the .rpm and both repositories, as the sign job does it.
  mkdir -p pkg dist/linux
  printf '#!/bin/sh\necho "%s %s (signing rehearsal)"\n' "$IDENTITY_NAME" "$version" > "pkg/$IDENTITY_NAME"
  chmod 755 "pkg/$IDENTITY_NAME"
  cat > pkg/nfpm.yaml <<EOF
name: $BRAND_SLUG
arch: amd64
platform: linux
version: "$version"
release: 1
maintainer: "$BRAND_COMPANY"
description: "signing rehearsal"
contents:
  - src: ./$IDENTITY_NAME
    dst: /usr/bin/$IDENTITY_NAME
    file_info:
      mode: 0755
EOF
  (cd pkg && nfpm package -p deb -t ../dist/linux >/dev/null && nfpm package -p rpm -t ../dist/linux >/dev/null)
  bash release/gpg-pkcs11.sh setup /work/gnupg "$REPO_PUBKEY"
  GNUPGHOME=/work/gnupg bash release/linux-repo.sh dist/linux /out/repo "$REPO_PUBKEY" http://repo.local:8080
  rpm --import "$REPO_PUBKEY" && rpm -K dist/linux/*.rpm

  # A token for another ref must be refused, through the same module.
  pkill -f mock-oidc.ts || true
  bun release/signer/test/mock-oidc.ts --env-file /work/oidc-bad.env \
    --claims '{"ref":"refs/heads/main","job_workflow_ref":"example/example/.github/workflows/release.yml@refs/heads/main"}' >/dev/null 2>&1 &
  for _ in $(seq 1 30); do [ -s /work/oidc-bad.env ] && break; sleep 1; done
  bash release/signer-local.sh stop /work/signer
  # shellcheck disable=SC1091
  . /work/oidc-bad.env
  env=$(bash release/signer-local.sh start /work/signer2 --module "$module" --repository-id 1 --environment release \
    --ref-prefix refs/tags/v --issuer "$MOCK_OIDC_ISSUER" --port 8788)
  trap 'cp /work/signer/wrangler.log /out/wrangler.log 2>/dev/null || true; cp /work/signer2/wrangler.log /out/wrangler-refused.log 2>/dev/null || true; bash release/signer-local.sh stop /work/signer2' EXIT
  # shellcheck disable=SC1090
  . "$env"
  mkdir -p work2 && tar -C work2 -xf /out/unsigned-app.tar
  if bash release/sign-mac.sh "work2/$BRAND_DISPLAY_NAME.app" "$MAC_CERT" > /out/refused.log 2>&1; then
    echo "rehearse: a branch token was NOT refused" >&2
    exit 1
  fi
  grep -q 'HTTP 401' /out/refused.log || { echo "rehearse: the refusal was not a 401" >&2; exit 1; }
  echo "rehearse: a token for refs/heads/main was refused (401)"
  exit 0
fi

# ── on the Mac ─────────────────────────────────────────────────────────────────────────────────────────────────────────
[ $# -eq 1 ] || die "usage: rehearse-signing.sh OUT_DIR"
for t in docker cc codesign bun; do command -v "$t" >/dev/null || die "$t is needed"; done
out=$1
rm -rf "$out"
mkdir -p "$out"
out=$(cd "$out" && pwd -P)
bun_version=$(sed -n 's/^  BUN_VERSION: "\(.*\)"$/\1/p' "$root/.github/workflows/release.yml")

# The test bundle: a real arm64 Mach-O, in the bundle layout packaging/mac/bundle.sh makes, unsigned.
b="$out/unsigned/$BRAND_DISPLAY_NAME.app"
mkdir -p "$b/Contents/MacOS"
printf 'int main(void) { return 0; }\n' > "$out/main.c"
cc -o "$b/Contents/MacOS/$IDENTITY_NAME" "$out/main.c"
codesign --remove-signature "$b/Contents/MacOS/$IDENTITY_NAME" 2>/dev/null || true
cat > "$b/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>$IDENTITY_RDNS.rehearsal</string>
	<key>CFBundleExecutable</key>
	<string>$IDENTITY_NAME</string>
	<key>CFBundleName</key>
	<string>$BRAND_DISPLAY_NAME</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$version</string>
	<key>CFBundleVersion</key>
	<string>$version</string>
</dict>
</plist>
EOF
tar -C "$out/unsigned" -cf "$out/unsigned-app.tar" "$BRAND_DISPLAY_NAME.app"
# The local speech engine's helper stand-in: another bare arm64 Mach-O, unsigned.
cc -o "$out/unsigned-helper" "$out/main.c"
codesign --remove-signature "$out/unsigned-helper" 2>/dev/null || true

echo "rehearse: signing in a fresh ubuntu:24.04 container (module, rcodesign, wrangler dev, gpg)"
docker run --rm --cpus 6 --memory 8g -e BUN_VERSION="$bun_version" \
  -v "$root:/src:ro" -v "$out:/out" \
  -v release-rehearsal-cargo:/root/.cargo -v release-rehearsal-rustup:/root/.rustup -v release-rehearsal-target:/root/target \
  ubuntu:24.04 bash /src/release/rehearse-signing.sh --inside 2>&1 | tee "$out/container.log"
[ "${PIPESTATUS[0]}" = 0 ] || die "the container run failed (log: $out/container.log)"

echo "rehearse: Apple's codesign on the bundle the container signed"
mkdir -p "$out/signed"
tar -C "$out/signed" -xf "$out/signed-app.tar"
a="$out/signed/$BRAND_DISPLAY_NAME.app"
codesign --verify --strict --deep --verbose=2 "$a"
want="designated => $(bun "$here/requirement.ts" text "$IDENTITY_RDNS.rehearsal" "$out/mac-codesign.pem")"
got=$(codesign -d -r- "$a" 2>&1 | grep '^designated')
[ "$got" = "$want" ] || die "designated requirement: got '$got', want '$want'"
echo "ok      $got"
echo "rehearse: the helper the container signed, and the bundle's pin naming it"
codesign --verify --strict --verbose=2 "$out/helper"
want="designated => $(bun "$here/requirement.ts" text "$IDENTITY_RDNS.rehearsal.local-asr" "$out/mac-codesign.pem")"
got=$(codesign -d -r- "$out/helper" 2>&1 | grep '^designated')
[ "$got" = "$want" ] || die "the helper's designated requirement: got '$got', want '$want'"
info=$(codesign -dv "$out/helper" 2>&1)
[[ $info == *'flags=0x10000(runtime)'* ]] || die "the helper has no hardened runtime"
pin=$(bun "$here/channels.ts" local-asr-pin --system mac --version "$version" --file "$out/helper")
[ "$(cat "$a/Contents/Resources/local-asr-helper.pin")" = "$pin" ] || die "the bundle's pin does not name the signed helper"
echo "ok      $got; pin $pin"

echo "rehearse: apt and dnf install from the signed repository in fresh containers"
bash "$here/verify-linux.sh" --serve "$out/repo" "$version"
echo "rehearse: all passed ($out)"

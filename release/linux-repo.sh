#!/usr/bin/env bash
# linux-repo.sh: sign the .rpm and build the signed apt and rpm repositories that are synced to Cloudflare R2
# (release/publish.sh repo). The signing key is the repository key's subkey in the release's PKCS#11 token, reached by
# gpg through gnupg-pkcs11-scd (release/gpg-pkcs11.sh); nothing here holds key material. release/README.md § Linux.
#
#   linux-repo.sh ASSETS_DIR REPO_DIR PUBKEY.asc BASE_URL
#
# ASSETS_DIR holds the release's .deb and .rpm (nfpm's names, packaging/channels.toml); the .rpm is signed in place
# (header signature), so sign before SHA256SUMS is written. REPO_DIR receives, ready to sync as it is:
#   apt/pool/main/<s>/<slug>/<the .deb>          apt/dists/stable/{Release,InRelease,Release.gpg}
#   apt/dists/stable/main/binary-amd64/Packages{,.gz}
#   rpm/<the .rpm>   rpm/repodata/ (repomd.xml signed: repomd.xml.asc)   rpm/<slug>.repo
#   <slug>-archive-keyring.gpg (binary, apt's signed-by)   <slug>-archive-keyring.asc (armored, rpm's gpgkey)
# Each release's metadata lists that release's packages; older package files stay in R2 (the sync never deletes), so a
# client holding yesterday's index still downloads. Dates come from SOURCE_DATE_EPOCH when it is set.
#
# Needs: gpg with the token key learnt (GNUPGHOME from release/gpg-pkcs11.sh setup ... PUBKEY.asc), rpmsign (rpm),
# apt-ftparchive (apt-utils), createrepo_c, gzip.
set -euo pipefail
die() { echo "linux-repo.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# shellcheck source=../tool/lib/brand.sh
. "$here/../tool/lib/brand.sh"
[ $# -eq 4 ] || die "usage: linux-repo.sh ASSETS_DIR REPO_DIR PUBKEY.asc BASE_URL"
assets=$1 repo=$2 pub=$3 base=${4%/}
: "${GNUPGHOME:?run release/gpg-pkcs11.sh setup first and export GNUPGHOME}"
for t in gpg rpmsign apt-ftparchive createrepo_c gzip; do command -v "$t" >/dev/null || die "$t is not installed"; done
slug=$BRAND_SLUG
shopt -s nullglob
debs=("$assets"/*.deb) rpms=("$assets"/*.rpm)
[ ${#debs[@]} -eq 1 ] && [ ${#rpms[@]} -eq 1 ] || die "expected one .deb and one .rpm in $assets (found ${#debs[@]} and ${#rpms[@]})"

# The signing subkey: the only subkey with the sign capability in the repository key. The trailing ! makes gpg use
# exactly it, never the primary (which is certify-only and lives in the vault).
sub=$(gpg --with-colons --import-options show-only --import "$pub" | awk -F: '$1 == "sub" && $12 ~ /s/ { s = 1; next } s == 1 && $1 == "fpr" { print $10; s = 2 }')
[ -n "$sub" ] || die "$pub has no signing subkey"
gpg --batch --quiet --import "$pub"
date_rfc=$(LC_ALL=C date -u -d "@${SOURCE_DATE_EPOCH:-$(date +%s)}" '+%a, %d %b %Y %H:%M:%S UTC')

# 1. The .rpm's header signature (rpm -K checks it against the imported key).
rpmsign --define "__gpg $(command -v gpg)" --define "_gpg_name ${sub}!" --define "_gpg_path $GNUPGHOME" --define "_gpg_digest_algo sha256" --addsign "${rpms[0]}" >/dev/null
info=$(rpm -qpi "${rpms[0]}" 2>/dev/null)
[[ $info == *$'\nSignature   : RSA/SHA256'* ]] || die "${rpms[0]} carries no RSA/SHA256 signature after rpmsign"

rm -rf "$repo"
mkdir -p "$repo"
# 2. The keyring files clients install.
gpg --batch --dearmor < "$pub" > "$repo/$slug-archive-keyring.gpg"
cp "$pub" "$repo/$slug-archive-keyring.asc"

# 3. apt: pool, Packages, Release, signed twice (InRelease inline, Release.gpg detached) as apt prefers InRelease.
pool="apt/pool/main/${slug:0:1}/$slug"
mkdir -p "$repo/$pool" "$repo/apt/dists/stable/main/binary-amd64"
cp "${debs[0]}" "$repo/$pool/"
(cd "$repo/apt" && apt-ftparchive packages pool > dists/stable/main/binary-amd64/Packages)
gzip -9n -k "$repo/apt/dists/stable/main/binary-amd64/Packages"
(cd "$repo/apt/dists/stable" && apt-ftparchive \
  -o "APT::FTPArchive::Release::Origin=$BRAND_DISPLAY_NAME" -o "APT::FTPArchive::Release::Label=$BRAND_DISPLAY_NAME" \
  -o APT::FTPArchive::Release::Suite=stable -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Architectures=amd64 -o APT::FTPArchive::Release::Components=main \
  -o "APT::FTPArchive::Release::Date=$date_rfc" release . > Release.tmp && mv Release.tmp Release)
gpg --batch --yes --local-user "${sub}!" --clearsign -o "$repo/apt/dists/stable/InRelease" "$repo/apt/dists/stable/Release"
gpg --batch --yes --local-user "${sub}!" --armor --detach-sign -o "$repo/apt/dists/stable/Release.gpg" "$repo/apt/dists/stable/Release"

# 4. rpm: the package, repodata, the signed repomd.xml, and the .repo file dnf and zypper read.
mkdir -p "$repo/rpm"
cp "${rpms[0]}" "$repo/rpm/"
createrepo_c --quiet --revision "${SOURCE_DATE_EPOCH:-$(date +%s)}" ${SOURCE_DATE_EPOCH:+--set-timestamp-to-revision} "$repo/rpm" >/dev/null
gpg --batch --yes --local-user "${sub}!" --armor --detach-sign -o "$repo/rpm/repodata/repomd.xml.asc" "$repo/rpm/repodata/repomd.xml"
cat > "$repo/rpm/$slug.repo" <<EOF
[$slug]
name=$BRAND_DISPLAY_NAME
baseurl=$base/rpm
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=$base/$slug-archive-keyring.asc
EOF

# 5. Every signature checks against the public key alone, in a fresh keyring (what a client does).
v=$(mktemp -d)
trap 'rm -rf "$v"' EXIT
gpg --homedir "$v" --batch --quiet --import "$pub"
gpg --homedir "$v" --batch --verify "$repo/apt/dists/stable/InRelease" 2>/dev/null || die "InRelease does not verify"
gpg --homedir "$v" --batch --verify "$repo/apt/dists/stable/Release.gpg" "$repo/apt/dists/stable/Release" 2>/dev/null || die "Release.gpg does not verify"
gpg --homedir "$v" --batch --verify "$repo/rpm/repodata/repomd.xml.asc" "$repo/rpm/repodata/repomd.xml" 2>/dev/null || die "repomd.xml.asc does not verify"
echo "linux-repo.sh: signed $(basename "${rpms[0]}"), built apt and rpm repositories in $repo (subkey $sub)"

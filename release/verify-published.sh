#!/usr/bin/env bash
# verify-published.sh: check a published release from the outside, as a downloader would, after every publish job ran
# (release.yml verify-published). Each check is reported; the script fails if any failed, after running them all.
#
#   verify-published.sh X.Y.Z
#
#   1. Every release file downloads, matches SHA256SUMS, and its build attestation verifies (gh attestation verify,
#      signer: this repository's release workflow).
#   2. The tap's cask names this version and the Mac zip's SHA-256.
#   3. apt-get and dnf install this version from the published repository in fresh containers (release/verify-linux.sh).
# Needs: gh (GH_TOKEN), bun, docker, curl. The Store's certification takes days, so the MSIX is checked by step 1 only;
# winget's volunteer bots submit each version on their own schedule, so the Windows zip is too (whether winget lists a
# version: `bun release/winget-first-listing.ts check --version X.Y.Z`).
set -euo pipefail
# shellcheck disable=SC2329 # cask_has and sum_of run through check()
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# shellcheck source=../tool/lib/brand.sh
. "$here/../tool/lib/brand.sh"
v=${1:?usage: verify-published.sh X.Y.Z}
tag="$BRAND_TAG_PREFIX$v"
repo="$BRAND_GITHUB_ORG/$BRAND_GITHUB_REPO"
fail=0
check() { # check NAME COMMAND...: run, report, remember a failure
  local name=$1
  shift
  if out=$("$@" 2>&1); then echo "ok      $name"; else echo "FAILED  $name"; printf '%s\n' "$out" | tail -8 | sed 's/^/        /'; fail=1; fi
}
dl=$(mktemp -d)
trap 'rm -rf "$dl"' EXIT

check "download every file of $tag" gh release download "$tag" -R "$repo" -D "$dl"
check "SHA256SUMS" bash -c "cd '$dl' && sha256sum -c SHA256SUMS"
for f in "$dl"/*; do
  [ "$(basename "$f")" = SHA256SUMS ] && continue
  check "attestation $(basename "$f")" gh attestation verify "$f" --repo "$repo" --signer-workflow "$repo/.github/workflows/release.yml"
done

sum_of() { awk -v n="$1" '$2 == n { print $1 }' "$dl/SHA256SUMS"; }
mac_zip="$BRAND_SLUG-$v-macos-arm64.zip"
cask_has() {
  local cask
  cask=$(gh api "repos/$BRAND_GITHUB_ORG/homebrew-tap/contents/Casks/$BRAND_SLUG.rb" -H "Accept: application/vnd.github.raw") || return 1
  [[ $cask == *"version \"$v\""* && $cask == *"sha256 \"$(sum_of "$mac_zip")\""* ]] || { echo "the cask does not name $v and $(sum_of "$mac_zip")"; return 1; }
}
check "cask in $BRAND_GITHUB_ORG/homebrew-tap" cask_has

base=$(sed -n 's/^repo_base_url = "\(.*\)"$/\1/p' "$here/../packaging/channels.toml")
check "apt and dnf from $base" bash "$here/verify-linux.sh" "$base" "$v"
exit "$fail"

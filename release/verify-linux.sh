#!/usr/bin/env bash
# verify-linux.sh: install the product from its apt or rpm repository in fresh containers, as a person would, with the
# repository's signature checks on. The release workflow's verify job runs it against the published repository (R2);
# a dry run and the local rehearsal run it against the freshly built one served on a private network.
#
#   verify-linux.sh BASE_URL VERSION [IMAGE...]      default images: debian:stable ubuntu:24.04 fedora:latest rockylinux:9
#   verify-linux.sh --serve REPO_DIR VERSION [IMAGE...]   serve REPO_DIR as http://repo.local:8080 on a throwaway
#                                                    docker network for the run (the URL the repository was built for)
#
# Each image: apt (keyring from BASE_URL, signed-by, apt-get update refuses an unsigned or wrongly signed index) or dnf
# (the repository's .repo file: gpgcheck and repo_gpgcheck on), install <slug>, require the installed version to be
# VERSION, and run `<binary> version`. Containers run as linux/amd64 (the packages' architecture). Needs docker.
set -euo pipefail
die() { echo "verify-linux.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# shellcheck source=../tool/lib/brand.sh
. "$here/../tool/lib/brand.sh"
command -v docker >/dev/null || die "docker is needed"
net=() serve_dir=""
if [ "${1:-}" = --serve ]; then
  serve_dir=$(cd "${2:?--serve needs REPO_DIR}" && pwd -P)
  base=http://repo.local:8080
  shift 2
else
  base=${1:?usage: verify-linux.sh BASE_URL VERSION [IMAGE...]}
  shift
fi
base=${base%/}
version=${1:?VERSION is required}
shift
[ $# -gt 0 ] || set -- debian:stable ubuntu:24.04 fedora:latest rockylinux:9
slug=$BRAND_SLUG bin=$IDENTITY_NAME

# shellcheck disable=SC2329 # cleanup runs from the EXIT trap
cleanup() { :; }
if [ -n "$serve_dir" ]; then
  name="verify-linux-$$"
  docker network create "$name" >/dev/null
  docker run -d --rm --name "$name-repo" --network "$name" --network-alias repo.local -v "$serve_dir:/srv:ro" -w /srv python:3-alpine python -m http.server 8080 >/dev/null
  # shellcheck disable=SC2329 # cleanup runs from the EXIT trap
  cleanup() { docker rm -f "$name-repo" >/dev/null 2>&1 || true; docker network rm "$name" >/dev/null 2>&1 || true; }
  net=(--network "$name")
fi
trap cleanup EXIT

# shellcheck disable=SC2016 # the scripts run inside the container, which expands them
apt_script='set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq && apt-get install -y -qq ca-certificates curl >/dev/null
curl -fsSL "$BASE/$SLUG-archive-keyring.gpg" -o "/usr/share/keyrings/$SLUG-archive-keyring.gpg"
echo "deb [signed-by=/usr/share/keyrings/$SLUG-archive-keyring.gpg] $BASE/apt stable main" > "/etc/apt/sources.list.d/$SLUG.list"
apt-get update -qq -o Dir::Etc::sourcelist="sources.list.d/$SLUG.list" -o Dir::Etc::sourceparts=- -o APT::Get::List-Cleanup=0
apt-get install -y -qq "$SLUG" >/dev/null
got=$(dpkg-query -W -f "\${Version}" "$SLUG")
[ "$got" = "$VERSION-1" ] || { echo "installed $got, expected $VERSION-1"; exit 1; }
"$BIN" version'
dnf_script='set -eu
curl -fsSL "$BASE/rpm/$SLUG.repo" -o "/etc/yum.repos.d/$SLUG.repo"
dnf -y -q install "$SLUG"
got=$(rpm -q --qf "%{VERSION}-%{RELEASE}" "$SLUG")
[ "$got" = "$VERSION-1" ] || { echo "installed $got, expected $VERSION-1"; exit 1; }
"$BIN" version'

fail=0
for img in "$@"; do
  case "$img" in
    debian:* | ubuntu:*) script=$apt_script ;;
    fedora:* | rockylinux:* | almalinux:* | registry.access.redhat.com/*) script=$dnf_script ;;
    *) die "no install recipe for $img" ;;
  esac
  if out=$(docker run --rm --platform linux/amd64 "${net[@]}" -e BASE="$base" -e SLUG="$slug" -e BIN="$bin" -e VERSION="$version" "$img" sh -c "$script" 2>&1); then
    echo "ok      $img: $(printf '%s' "$out" | tail -1)"
  else
    echo "FAILED  $img:"
    printf '%s\n' "$out" | tail -15 | sed 's/^/        /'
    fail=1
  fi
done
exit "$fail"

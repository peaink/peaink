#!/usr/bin/env bash
# build-windows.sh: the Windows release files, cross-built on Linux (or the Mac) from one clean checkout, as the
# release workflow's build-windows job runs it. release/README.md § Building.
#
#   build-windows.sh --version X.Y.Z --out DIR [--exe PATH] [--store-publish true|false] [--local-asr HELPER]
#
# Writes into DIR:
#   <slug>-X.Y.Z-windows-x64.zip   dictation.exe (its own per-user installer; unsigned, owner 2026-12-01) and LICENSE
#   msix-layout/                   the MSIX's contents for release/msix.ps1 on Windows: dictation.exe, AppxManifest.xml
#                                  (packaging/templates/msix/), Assets/*.png drawn from packaging/linux/icon.svg; only
#                                  when `release/channels.ts msix-plan` says build (below)
#   <slug>-X.Y.Z-local-asr-windows-x64.exe   with --local-asr only: the local speech engine's helper under its release
#                                  name, its pin compiled into an exe built with the local-asr feature (only while
#                                  packaging/channels.toml's [local_asr] offer is true)
# The exe is packaging/windows/build.sh's reproducible build (pinned rustc, cargo-xwin, CRT and SDK) unless --exe names
# one. The MSIX layout follows msixPlan (release/channels.ts; owner, 2026-12-09): built when channels.toml holds the Store
# identity Partner Center assigned; skipped when it is empty and the Store job is off (--store-publish false, the default,
# or MSSTORE_PUBLISH unset); refused when it is empty and the Store job is on. Dry runs decide the same way, with the real
# channels.toml: there are no example values. Times are SOURCE_DATE_EPOCH.
#
# Needs: bun, zip, and for the build what packaging/windows/build.sh lists; rsvg-convert (librsvg2-bin) for the layout.
set -euo pipefail
die() { echo "build-windows.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ws="$(cd "$here/.." && pwd -P)"
version="" out="" exe="" helper="" store=${MSSTORE_PUBLISH:-false}
while [ $# -gt 0 ]; do
  case "$1" in
    --version) version=${2:?}; shift 2 ;;
    --out) out=${2:?}; shift 2 ;;
    --exe) exe=${2:?}; shift 2 ;;
    --store-publish) store=${2:?}; shift 2 ;;
    --local-asr) helper=${2:?}; shift 2 ;;
    *) die "unknown option $1" ;;
  esac
done
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "--version X.Y.Z is required"
[ -n "$out" ] || die "--out DIR is required"
[ "$(cd "$ws" && bun release/check.ts version)" = "$version" ] || die "--version $version is not Cargo.toml's version"
[ "$store" = true ] || store=false
plan=$(cd "$ws" && bun release/channels.ts msix-plan --store-publish "$store") || die "the MSIX cannot be built (above)"
tools=(zip)
[ "$plan" = build ] && tools+=(rsvg-convert)
for t in "${tools[@]}"; do command -v "$t" >/dev/null || die "$t is not installed"; done
# shellcheck source=../tool/lib/brand.sh
. "$ws/tool/lib/brand.sh"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$ws" log -1 --format=%ct)}"
mkdir -p "$out"
out=$(cd "$out" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The local speech engine's helper (only while packaging/channels.toml's [local_asr] offer is true): copied out under
# its release name, and its pin compiled into an exe built with the feature (crates/core/src/local_asr/helper.rs).
features=()
if [ -n "$helper" ]; then
  [ -z "$exe" ] || die "--local-asr builds the exe itself (its pin is compiled in); drop --exe"
  pin=$(cd "$ws" && bun release/channels.ts local-asr-pin --system windows --version "$version" --file "$helper" --out "$out") || die "no pin for $helper"
  export DICTATION_LOCAL_ASR_HELPER_PIN="$pin"
  features=(--features local-asr)
  echo "build-windows.sh: the local speech engine's helper pinned: $pin"
fi
if [ -z "$exe" ]; then
  bash "$ws/packaging/windows/build.sh" --out "$work/dist" ${features[@]+"${features[@]}"}
  exe="$work/dist/$IDENTITY_NAME.exe"
fi
[ -f "$exe" ] || die "$exe does not exist"

stamp() { touch -h -d "@$SOURCE_DATE_EPOCH" "$@" 2>/dev/null || TZ=UTC touch -h -t "$(date -u -r "$SOURCE_DATE_EPOCH" +%Y%m%d%H%M.%S)" "$@"; }

# The zip: sorted names, fixed times, no extra attributes (-X), no directory entries (-D).
mkdir -p "$work/zip"
cp "$exe" "$work/zip/$IDENTITY_NAME.exe"
cp "$ws/LICENSE" "$work/zip/LICENSE"
stamp "$work/zip/$IDENTITY_NAME.exe" "$work/zip/LICENSE"
asset="$BRAND_SLUG-$version-windows-x64.zip"
rm -f "$out/$asset"
(cd "$work/zip" && TZ=UTC zip -q -X -D -9 "$out/$asset" LICENSE "$IDENTITY_NAME.exe")

# The MSIX layout, when the plan builds it.
layout="$out/msix-layout"
rm -rf "$layout"
if [ "$plan" = skip ]; then
  echo "build-windows.sh: no MSIX layout this release (release/channels.ts msix-plan)"
  ls -l "$out"
  exit 0
fi
mkdir -p "$layout/Assets"
cp "$exe" "$layout/$IDENTITY_NAME.exe"
date=$(date -u -d "@$SOURCE_DATE_EPOCH" +%F 2>/dev/null || date -u -r "$SOURCE_DATE_EPOCH" +%F)
channels=(bun "$ws/release/channels.ts")
("${channels[@]}" render --version "$version" --date "$date" --channel msstore --out "$work/r" >/dev/null)
cp "$work/r/msstore/msix/AppxManifest.xml" "$layout/AppxManifest.xml"
for spec in StoreLogo:50 Square44x44Logo:44 Square150x150Logo:150; do
  rsvg-convert -w "${spec#*:}" -h "${spec#*:}" "$ws/packaging/linux/icon.svg" -o "$layout/Assets/${spec%%:*}.png"
done
ls -l "$out" "$layout" "$layout/Assets"

#!/usr/bin/env bash
# build-gnome.sh: the GNOME release files from the static Linux binary, in a system with GNOME Shell's tools (the
# release workflow runs it in an ubuntu:26.04 container with gnome-shell installed). release/README.md § Building.
#
#   build-gnome.sh --version X.Y.Z --binary PATH --out DIR
#
# Writes <slug>-X.Y.Z-linux-gnome.tar.gz (linux/gnome/pack.sh's bundle: binary, compiled Shell extension, installer,
# verifier, SHA256SUMS) and <slug>-X.Y.Z-gnome-extension.zip (the extension alone, as `gnome-extensions pack` writes it).
# The bundle is re-archived sorted, with numeric owner 0 and SOURCE_DATE_EPOCH times, so the same commit gives the same file.
set -euo pipefail
die() { echo "build-gnome.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ws="$(cd "$here/.." && pwd -P)"
version="" binary="" out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --version) version=${2:?}; shift 2 ;;
    --binary) binary=${2:?}; shift 2 ;;
    --out) out=${2:?}; shift 2 ;;
    *) die "unknown option $1" ;;
  esac
done
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "--version X.Y.Z is required"
[ -x "$binary" ] && [ -n "$out" ] || die "--binary PATH (executable) and --out DIR are required"
command -v gnome-extensions >/dev/null || die "gnome-extensions is not installed (apt-get install gnome-shell)"
# shellcheck source=../tool/lib/brand.sh
. "$ws/tool/lib/brand.sh"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$ws" log -1 --format=%ct)}"
mkdir -p "$out"
out=$(cd "$out" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

bash "$ws/linux/gnome/pack.sh" "$binary" "$work/pack" >/dev/null
dir=$(find "$work/pack" -mindepth 1 -maxdepth 1 -type d -name "$IDENTITY_NAME-gnome-*" -print)
[ -n "$dir" ] || die "pack.sh wrote no bundle folder"
find "$dir" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner --format=gnu -C "$work/pack" -cf - "$(basename "$dir")" \
  | gzip -9n > "$out/$BRAND_SLUG-$version-linux-gnome.tar.gz"
# The zip records each file's time: pack a copy whose times are SOURCE_DATE_EPOCH, in UTC.
mkdir -p "$work/src"
cp -R "$ws/linux/gnome-extension/$IDENTITY_GNOME_UUID" "$work/src/$IDENTITY_GNOME_UUID"
find "$work/src" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
# The output folder must exist: GNOME 50.1's gnome-extensions pack segfaults when it does not (measured 2026-12-01).
mkdir -p "$work/ext"
TZ=UTC gnome-extensions pack --force --out-dir "$work/ext" "$work/src/$IDENTITY_GNOME_UUID" >/dev/null
cp "$work/ext/$IDENTITY_GNOME_UUID.shell-extension.zip" "$out/$BRAND_SLUG-$version-gnome-extension.zip"
ls -l "$out"

#!/usr/bin/env bash
# build-linux.sh: the Linux release files, from one clean checkout, as the release workflow's build-linux job runs it
# (and the local rehearsal). release/README.md § Building.
#
#   build-linux.sh --version X.Y.Z --out DIR [--binary PATH]
#
# Writes into DIR (names from packaging/channels.toml [assets.linux]):
#   <slug>-X.Y.Z-linux-x86_64-musl.tar.gz   the static binary, its .desktop file, AppStream metadata, icon, LICENSE and
#                                           the device profiles' hwdb file (release/device-hwdb.ts)
#   <slug>_X.Y.Z-1_amd64.deb, <slug>-X.Y.Z-1.x86_64.rpm   nfpm, from the tar's contents (the .rpm is signed later, by
#                                           release/linux-repo.sh, before SHA256SUMS)
#   install.sh                              the one-line installer
# The binary is linux/build-static.sh's release build (musl, every build path remapped, the PII check) unless --binary
# names one already built. Reproducible: every file's time is SOURCE_DATE_EPOCH (the tag's commit time; default: HEAD's),
# the tar is sorted with numeric owner 0, and gzip writes no name or time.
#
# Needs: bun, GNU tar, nfpm on PATH (bun release/tool.ts install nfpm), and for the build rustup's pinned toolchain
# with the x86_64-unknown-linux-musl target and musl-tools (linux/build-static.sh says which).
set -euo pipefail
die() { echo "build-linux.sh: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ws="$(cd "$here/.." && pwd -P)"
version="" out="" binary=""
while [ $# -gt 0 ]; do
  case "$1" in
    --version) version=${2:?}; shift 2 ;;
    --out) out=${2:?}; shift 2 ;;
    --binary) binary=${2:?}; shift 2 ;;
    *) die "unknown option $1" ;;
  esac
done
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "--version X.Y.Z is required"
[ -n "$out" ] || die "--out DIR is required"
[ "$(cd "$ws" && bun release/check.ts version)" = "$version" ] || die "--version $version is not Cargo.toml's version"
# shellcheck source=../tool/lib/brand.sh
. "$ws/tool/lib/brand.sh"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$ws" log -1 --format=%ct)}"
tar=tar
command -v gtar >/dev/null && tar=gtar
[[ $("$tar" --version 2>/dev/null) == *"GNU tar"* ]] || die "GNU tar is needed (reproducible archives)"
command -v nfpm >/dev/null || die "nfpm is not on PATH (bun release/tool.ts install nfpm --dir ...)"
mkdir -p "$out"
out=$(cd "$out" && pwd -P)

if [ -z "$binary" ]; then
  (cd "$ws" && DICTATION_PROFILE=release bash linux/build-static.sh)
  binary="$ws/target/x86_64-unknown-linux-musl/release/$IDENTITY_NAME"
fi
[ -x "$binary" ] || die "$binary is not an executable"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
date=$(date -u -d "@$SOURCE_DATE_EPOCH" +%F 2>/dev/null || date -u -r "$SOURCE_DATE_EPOCH" +%F)
channels=(bun "$ws/release/channels.ts")
("${channels[@]}" render --version "$version" --date "$date" --channel deb-rpm --out "$work/r" >/dev/null)

stage="$work/stage"
mkdir -p "$stage"
install -m 0755 "$binary" "$stage/$IDENTITY_NAME"
install -m 0644 "$work/r/deb-rpm/linux/dictation.desktop" "$stage/$IDENTITY_NAME.desktop"
install -m 0644 "$work/r/deb-rpm/linux/metainfo.xml" "$stage/metainfo.xml"
install -m 0644 "$ws/packaging/linux/icon.svg" "$stage/icon.svg"
install -m 0644 "$ws/LICENSE" "$stage/LICENSE"
# The device profiles' udev remap, generated from the public catalog (release/device-hwdb.ts; the .deb and .rpm
# install it, install.sh does not, because it needs root).
bun "$ws/release/device-hwdb.ts" --catalog "$ws/examples/devices.toml" --out "$stage/devices.hwdb"
chmod 0644 "$stage/devices.hwdb"
asset="$BRAND_SLUG-$version-linux-x86_64-musl.tar.gz"
# Bare member names (dictation, not ./dictation): install.sh extracts the binary by its name.
members=("$IDENTITY_NAME" "$IDENTITY_NAME.desktop" metainfo.xml icon.svg LICENSE devices.hwdb)
"$tar" --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner --format=gnu -C "$stage" -cf - "${members[@]}" | gzip -9n > "$out/$asset"
[ "$(find "$stage" -type f | wc -l | tr -d ' ')" = "${#members[@]}" ] || die "the stage holds a file the tar does not list"

("${channels[@]}" package --version "$version" --assets "$out")
ls -l "$out"

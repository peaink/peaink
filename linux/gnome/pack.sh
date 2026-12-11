#!/usr/bin/env bash
# pack.sh -- the GNOME bundle a person installs from: one folder (and its .tar.gz) holding the program, the
# Shell extension as GNOME's own tool installs it (`gnome-extensions pack`, then `gnome-extensions install`
# into a scratch folder: GNOME 50's pack only zips the schema's XML, and install is what compiles it to
# schemas/gschemas.compiled, which Extension.getSettings() needs; measured 2026-11-30), install.sh,
# verify.sh, brand.sh and SHA256SUMS over all of them. Runs on Linux with GNOME Shell's tools
# (the GNOME test machine runs it too).
#
#   pack.sh BINARY OUT_DIR     -> OUT_DIR/<name>-gnome-<version>/ and OUT_DIR/<name>-gnome-<version>.tar.gz
#
# BINARY is the static x86-64 build (linux/build-static.sh: target/x86_64-unknown-linux-musl/<profile>/<name>).
set -euo pipefail
[[ $# -eq 2 ]] || { echo "usage: pack.sh BINARY OUT_DIR" >&2; exit 64; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_lib="$here/../../tool/lib"
# shellcheck source=../../tool/lib/brand.sh
. "$repo_lib/brand.sh"
name=$IDENTITY_NAME uuid=$IDENTITY_GNOME_UUID
binary=$1 out=$2
[[ -x $binary ]] || { echo "pack.sh: $binary is not an executable" >&2; exit 64; }
ver=$("$binary" version)
dir="$out/$name-gnome-$ver"
rm -rf "$dir"
mkdir -p "$dir"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
gnome-extensions pack --force --out-dir "$work" "$here/../gnome-extension/$uuid"
# The cache beside the data folder: install unpacks into the cache and then moves the folder into the data folder with
# g_file_move, which cannot move a directory across filesystems ("Can't recursively copy directory": HOME and /tmp are
# different mounts in GitHub's job containers; found by the release workflow's dry run, 2026-12-01).
XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache" gnome-extensions install "$work/$uuid.shell-extension.zip"
cp -R "$work/data/gnome-shell/extensions/$uuid" "$dir/$uuid"
[[ -f $dir/$uuid/schemas/gschemas.compiled ]] || { echo "pack.sh: gnome-extensions install compiled no schema" >&2; exit 1; }
install -m 755 "$binary" "$dir/$name"
install -m 755 "$here/install.sh" "$here/verify.sh" "$dir/"
install -m 644 "$repo_lib/brand.sh" "$dir/brand.sh"
# No build-machine path or user name in anything that ships (the release gate's literals; linux/pii-check.sh).
find "$dir" -type f -print0 | xargs -0 bash "$here/../pii-check.sh" >/dev/null || { find "$dir" -type f -print0 | xargs -0 bash "$here/../pii-check.sh" | grep -v ' 0 matches' >&2; exit 1; }
(cd "$dir" && find . -type f -printf '%P\n' | LC_ALL=C sort | xargs sha256sum >"$work/SHA256SUMS")
mv "$work/SHA256SUMS" "$dir/SHA256SUMS"
tar -C "$out" -czf "$dir.tar.gz" "$(basename "$dir")"
sha256sum "$dir.tar.gz" | sed "s:  $out/:  :" >"$dir.tar.gz.sha256"
echo "$dir.tar.gz"
cat "$dir.tar.gz.sha256"

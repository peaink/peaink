#!/usr/bin/env bash
# pins.sh: the Rust toolchain pins the release builds use, read from the files that own them (one place each), as
# shell assignments for `eval "$(bash release/pins.sh)"` in the workflow.
#   RUST           rust-toolchain.toml's channel (the Mac bundle, and every build that names no toolchain of its own)
#   RUST_LINUX     linux/build-static.sh's RUST (the musl build)
#   RUST_WINDOWS   packaging/windows/build.sh's RUST, and XWIN, its cargo-xwin version
# The three Rust versions are one compiler (2026-12-03): pins.sh refuses when they differ, so a bump that misses one
# fails here and in release/pins.test.ts, not as a release built by two compilers.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
mac=$(sed -n 's/^channel = "\([0-9][0-9.]*\)"$/\1/p' "$here/../rust-toolchain.toml")
linux=$(sed -n 's/^RUST=\([0-9][0-9.]*\)$/\1/p' "$here/../linux/build-static.sh")
win_line=$(grep -E '^RUST=[0-9.]+ XWIN=[0-9.]+ ' "$here/../packaging/windows/build.sh")
windows=$(printf '%s\n' "$win_line" | sed -n 's/^RUST=\([0-9.]*\) .*/\1/p')
xwin=$(printf '%s\n' "$win_line" | sed -n 's/.* XWIN=\([0-9.]*\) .*/\1/p')
for v in "$mac" "$linux" "$windows" "$xwin"; do [[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "pins.sh: a pin did not parse ('$v')" >&2; exit 1; }; done
if [ "$mac" != "$linux" ] || [ "$mac" != "$windows" ]; then
  echo "pins.sh: the Rust pins differ: rust-toolchain.toml $mac, linux/build-static.sh $linux, packaging/windows/build.sh $windows" >&2
  exit 1
fi
printf 'RUST=%s\nRUST_LINUX=%s\nRUST_WINDOWS=%s\nXWIN=%s\n' "$mac" "$linux" "$windows" "$xwin"

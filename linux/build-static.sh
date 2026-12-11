#!/usr/bin/env bash
# build-static.sh -- the Linux release build: a fully static (musl) binary that carries no path or
# name from the machine that built it, then the PII gate on it. Run inside a Linux machine from the
# workspace root:
#
#   bash linux/build-static.sh [PACKAGE [BINARY]]      default: inkwire inkwire
#   bash linux/build-static.sh inkwire-validate-live-linux validate-live-linux
#
# DICTATION_PROFILE: fast (the default; tests) or release (what ships, attached to inkwire-linux/v*).
# Output: target/x86_64-unknown-linux-musl/<profile>/<BINARY>, and one line "pii-check: 0 matches".
#
# WHY (2026-11-29: a shipped binary carries nothing about the machine or person that built it): rustc bakes the source path of every panic location into the binary. Built in
# the scratch machine, the 6.1.0 and 6.2.0 assets named its build user's home folder 251 times
# (/home/<user>/.cargo/registry/...). The Mac (tool/build.sh) and Windows (packaging/windows/build.sh)
# builds already remapped $HOME; this one did not. linux/build-env.sh now rewrites $HOME, $CARGO_HOME
# (the registry crates), $RUSTUP_HOME (the standard library) and the workspace root (our own crates),
# for rustc and for the C compiler cc-rs runs (ring's C and assembly).
# Reproducible (2026-11-29, as packaging/windows/build.sh): the same commit gives the same binary from any folder and
# any user. Pinned here: rustc (RUSTUP_TOOLCHAIN, the version that built inkwire-linux/v6.3.0), and, for the release
# profile, the target's default linker (tool/cargo-fast would take mold where it is installed, and mold and GNU ld
# write different files). build-env.sh maps std's rust-src folder back to /rustc/<commit>. ELF carries no link time,
# and Ubuntu's gcc passes --build-id=sha1, a hash of the contents. Check: two builds in folders of different names
# and depths give the same SHA-256.
# Then linux/pii-check.sh fails the build when the binary still names /home/, /Users/ or the build
# user.
set -euo pipefail
# Any era's name across the renames (DICTATION_, VANSPEAK_, INKWIRE_), the newest set first (inline, not tool/lib/env.sh: a release build runs from
# copies that hold the Cargo workspace alone).
for _n in LINKER PROFILE; do
  _v=""; for _p in DICTATION_ VANSPEAK_ INKWIRE_; do [ -n "$_v" ] || { _o="$_p$_n"; [ -z "${!_o+x}" ] || _v=$_o; }; done
  if [ -n "$_v" ]; then for _p in DICTATION_ VANSPEAK_ INKWIRE_; do [ "$_p$_n" = "$_v" ] || printf -v "$_p$_n" '%s' "${!_v}"; done; fi
done
unset _n _v _o _p
WS="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
PKG="${1:-dictation}"
BIN="${2:-$PKG}"
P="${DICTATION_PROFILE:-fast}"
case "$P" in fast | release) ;; *) echo "build-static.sh: DICTATION_PROFILE must be fast or release, not $P" >&2; exit 64 ;; esac
TARGET=x86_64-unknown-linux-musl
RUST=1.100.1
export RUSTUP_TOOLCHAIN=$RUST
die() { echo "build-static.sh: $*" >&2; exit 65; }
rustv=$(rustc -V 2>/dev/null) || die "rustc $RUST is not installed: rustup toolchain install $RUST --profile minimal --target $TARGET"
case "$rustv" in "rustc $RUST "*) ;; *) die "RUSTUP_TOOLCHAIN=$RUST gave '$rustv'" ;; esac
[ -d "$(rustc --print sysroot)/lib/rustlib/$TARGET" ] || die "rustc $RUST lacks $TARGET: rustup target add --toolchain $RUST $TARGET"
[ "$P" = fast ] || export DICTATION_LINKER=default
cd "$WS"
. "$WS/linux/build-env.sh"
tool/cargo-fast build -q --locked --profile "$P" -p "$PKG" --target "$TARGET"
out="target/$TARGET/$P/$BIN"
ls -l "$out"
echo "build-static: $rustv, linker ${DICTATION_LINKER:-mold where installed}, sha256 $(sha256sum "$out" | cut -d' ' -f1)"
bash "$WS/linux/pii-check.sh" "$out"

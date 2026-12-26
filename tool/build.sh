#!/usr/bin/env bash
# The Mac bridge's one build (moon run inkwire:build runs this): the Rust
# Mac shell, inkwire-mac (crates/mac; phase 3 of the one-Rust-codebase plan, 2026-11-29: it
# replaced the Swift bridge), staged as .build/release/dictation, the path deploy.sh installs from
# and tool/lib/inkwire-bin.sh resolves for every suite.
#
# DICTATION_PROFILE (fast by default; release for what ships) picks the Cargo profile: every
# gate and test build uses `fast`, only a deploy builds `mac-release` (the release profile with
# its link-time optimisation over 16 code generation units: .cargo/config.toml). cargo runs
# through tool/cargo-fast, like every Rust build here (the shell's RUSTFLAGS dropped, bounded jobs,
# sccache).
#
# The staged binary is stamped with the time the build STARTED: cargo does not relink unchanged
# content (a touched source would leave it 'older'), and a build-END stamp would hide a source
# saved while the build ran. tool/lib/inkwire-bin.sh compares against this stamp.
#
# --remap-path-prefix: Rust bakes the source path of every panic location into the binary, and for the
# registry crates and the standard library that path is under $HOME (525 strings naming this Mac's
# user in the first Rust build, 0 in the Swift bridge's). The app ships to other people's Macs,
# and a binary must not name its builder's home folder, so the prefix is rewritten
# to "~", in both profiles.
# MACOSX_DEPLOYMENT_TARGET=14.0: the retired Swift bridge's minimum, so every Mac the bridge ran on
# still runs it. The Swift sources were retired on 2026-11-30 (tag inkwire-mac/v6.1.0 has them).
# Arguments are passed to cargo (the release's bundle.sh passes `--features local-asr` only while
# packaging/channels.toml's [local_asr] offer is true).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
case "${DICTATION_PROFILE:-fast}" in
  fast) profile=fast ;;
  release) profile=mac-release ;;
  *) echo "build.sh: DICTATION_PROFILE is fast or release, not ${DICTATION_PROFILE}" >&2; exit 64 ;;
esac
mkdir -p "$ROOT/.build/release" && touch "$ROOT/.build/build-started"
cd "$ROOT"
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=~" MACOSX_DEPLOYMENT_TARGET=14.0 \
  bash "$ROOT/tool/cargo-fast" build --profile "$profile" -p dictation-mac --locked "$@"
bin="$ROOT/.build/release/dictation"
cp -f "$ROOT/target/$profile/dictation-mac" "$bin.tmp"
# The staged copy carries no debug map (strip -S): in the fast profile the linker's object-file
# entries name this Mac's home folder, which the outside-audience screen refuses; mac-release strips
# its symbols already. target/<profile>/dictation-mac keeps them for debugging.
strip -S "$bin.tmp"
mv -f "$bin.tmp" "$bin"
rm -f "$bin.core-sha256"   # the Swift link's library stamp (the static library is no longer linked)
touch -r "$ROOT/.build/build-started" "$bin"

#!/usr/bin/env bash
# Cross-compile dictation.exe for Windows x86_64 (cargo-xwin, MSVC target) on the Mac or on Linux: the release workflow
# runs it on ubuntu.
#
#   build.sh [--out DIR] [cargo args]     DIR defaults to ./dist; writes DIR/dictation.exe and DIR/build.json
#
# The environment's RUSTFLAGS carries -C target-cpu=native (an Apple CPU), which breaks
# an x86_64 build, so it is cleared for this build only (tool/cargo-fast does it). cargo-xwin >= 0.24 is needed:
# 0.21 could not read Microsoft's 2026 SDK manifest.
# Built from the Cargo workspace (../..: the binary crates/inkwire, the adapters
# crates/windows, the core crates/core). Output: dist/dictation.exe and dist/build.json (version, SHA-256, commit, time), which
# deploy/fleet.ts reads so a bundle always names the exact binary it carries.
#
# Reproducible (2026-11-29): the same commit gives the same dictation.exe, byte for byte, whoever builds it and from
# whichever folder. inkwire-windows/v6.3.0 built twice (the release asset cb16b6ac, a deploy's 985bfafe) differed in
# at most 16 bytes: the linker's wall-clock TimeDateStamp in the COFF header and debug directory, and the PDB GUID, a hash of
# the PDB, which holds the build's absolute paths and that timestamp. Fixed here by: no PDB and no debug directory
# (/DEBUG:NONE; the PDB never shipped), the timestamp a hash of the file (/Brepro), the inputs pinned below (rustc,
# cargo-xwin, Microsoft's CRT and SDK), and every build path remapped (the standard library's too, which rustc
# rewrote to the local rust-src folder, naming the toolchain and host). Checked by building one commit twice and comparing the SHA-256s.
set -euo pipefail
# Any era's name across the renames (DICTATION_, VANSPEAK_, INKWIRE_), the newest set first (inline, not tool/lib/env.sh: a release build runs from
# copies that hold the Cargo workspace alone).
for _n in PROFILE; do
  _v=""; for _p in DICTATION_ VANSPEAK_ INKWIRE_; do [ -n "$_v" ] || { _o="$_p$_n"; [ -z "${!_o+x}" ] || _v=$_o; }; done
  if [ -n "$_v" ]; then for _p in DICTATION_ VANSPEAK_ INKWIRE_; do [ "$_p$_n" = "$_v" ] || printf -v "$_p$_n" '%s' "${!_v}"; done; fi
done
unset _n _v _o _p
out=dist
if [ "${1:-}" = --out ]; then
  [ -n "${2:-}" ] || { echo "build.sh: --out needs a folder" >&2; exit 64; }
  mkdir -p "$2" && out=$(cd "$2" && pwd -P)
  shift 2
fi
cd "$(dirname "$0")"
case "$(uname -s)" in Darwin) cache_root="$HOME/Library/Caches" ;; *) cache_root="${XDG_CACHE_HOME:-$HOME/.cache}" ;; esac
export XWIN_CACHE_DIR="${XWIN_CACHE_DIR:-$cache_root/cargo-xwin-inkwire}"
export XWIN_ARCH=x86_64
W=../..
# The pinned inputs: a change to any of them changes dictation.exe, so it is a commit of its own (and a Windows release).
# The CRT's static start-up code links into the exe, so a newer CRT alone gives another binary.
RUST=1.100.1 XWIN=0.24.2 CRT=14.44.17.14 SDK=10.0.26100
export RUSTUP_TOOLCHAIN=$RUST XWIN_VERSION=17 XWIN_CRT_VERSION=$CRT XWIN_SDK_VERSION=$SDK
die() { echo "build.sh: $*" >&2; exit 65; }
rustv=$(rustc -V 2>/dev/null) || die "rustc $RUST is not installed: rustup toolchain install $RUST --profile minimal --target x86_64-pc-windows-msvc"
case "$rustv" in "rustc $RUST "*) ;; *) die "RUSTUP_TOOLCHAIN=$RUST gave '$rustv'" ;; esac
sysroot=$(rustc --print sysroot)
[ -d "$sysroot/lib/rustlib/x86_64-pc-windows-msvc" ] || die "rustc $RUST lacks the Windows target: rustup target add --toolchain $RUST x86_64-pc-windows-msvc"
xwinv=$(cargo xwin --version 2>/dev/null | awk '{print $NF}')
[ "$xwinv" = "$XWIN" ] || die "cargo-xwin is ${xwinv:-missing}, the build pins $XWIN: cargo install cargo-xwin --version $XWIN --locked"
# cargo-xwin downloads the CRT and SDK once into the cache and never checks them again, so a cache filled by another
# version would win over the pins above: refuse it (DONE lists the packages it holds).
xwin_cache_ok() {
  grep -qx "Microsoft.VC.$CRT.CRT.x64.Desktop.base.vsix" "$XWIN_CACHE_DIR/xwin/DONE" && grep -qx "Win11SDK_${SDK}_libs_x86_64.msi" "$XWIN_CACHE_DIR/xwin/DONE"
}
if [ -e "$XWIN_CACHE_DIR/xwin/DONE" ] && ! xwin_cache_ok; then
  die "$XWIN_CACHE_DIR holds another CRT or SDK than $CRT / $SDK: move it aside and build again (it is downloaded anew)"
fi
# The linker: cargo-xwin links with the first lld-link on its PATH, and where there is none it symlinks one into its
# cache ONCE, to whichever toolchain was active then, and never updates it (the link made on 2026-11-26 still named
# "stable", so the linker moved with every rustup update while rustc was pinned). So the pinned toolchain's own
# rust-lld goes first on PATH. On Apple silicon cargo-xwin also puts Homebrew's LLVM in front of PATH unless PATH
# already holds it; it is listed after ours here, so an lld-link Homebrew may ship there cannot win either.
lld_dir="$XWIN_CACHE_DIR/linker-$RUST"
mkdir -p "$lld_dir"
ln -sfn "$sysroot/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/rust-lld" "$lld_dir/lld-link"
[ -x "$lld_dir/lld-link" ] || die "rustc $RUST has no rust-lld at $(readlink "$lld_dir/lld-link")"
PATH="$lld_dir:/opt/homebrew/opt/llvm/bin:/usr/local/opt/llvm/bin:$PATH"
# Paths: rustc applies the LAST --remap-path-prefix that matches, so the most specific comes last. $HOME and
# $CARGO_HOME (the registry crates' panic locations) as linux/build-env.sh maps them; the standard library's local
# source folder back to rustc's own /rustc/<commit> (it is in the binary through std's generic code, and named the
# toolchain, "stable-aarch64-apple-darwin", and the host); the workspace to ".".
home=$(cd "$HOME" && pwd -P)
commit_hash=$(rustc -vV | sed -n 's/^commit-hash: //p')
maps=("$HOME=~" "$home=~" "${CARGO_HOME:-$home/.cargo}=~/.cargo" "$sysroot/lib/rustlib/src/rust=/rustc/$commit_hash" "$(cd "$W" && pwd -P)=.")
flags=""
for m in "${maps[@]}"; do flags="${flags:+$flags$'\x1f'}--remap-path-prefix=$m"; done
# Linker (lld-link): no PDB, so no debug directory and no PDB GUID; the COFF TimeDateStamp a hash of the output.
flags="$flags"$'\x1f''-Clink-arg=/DEBUG:NONE'$'\x1f''-Clink-arg=/Brepro'
# The C runtime linked in (+crt-static: libcmt, libvcruntime and libucrt instead of their DLLs). Until 6.7.0 the exe
# imported VCRUNTIME140.dll, which Windows does not ship: on a PC without the Visual C++ Redistributable it failed to
# start with 0xC0000135 (STATUS_DLL_NOT_FOUND), found in a clean VM by the rename rehearsal (2026-12-01). Since then it
# imports only DLLs every Windows 10 and 11 carries (pe-imports.ts checks it below).
flags="$flags"$'\x1f''-Ctarget-feature=+crt-static'
# Run cargo from inside the workspace: cargo finds .cargo/config.toml from the directory it
# runs in, not from --manifest-path, and from here it would take ~/.cargo/config.toml's release
# profile (panic = "abort", which would let one failed transcription end the resident).
# --remap-path-prefix: the exe goes to other people's PCs, and Rust bakes the source path of
# every panic location into it, under $HOME for the registry crates (60 such strings in the
# 1.1.0 build); rewritten to "~", as the Mac's tool/build.sh does.
# DICTATION_PROFILE: release (the default, what ships: the deploy tools read dist/) or fast (a check
# that it cross-builds, for tests: `moon run inkwire-windows:cross-build`; nothing is written to dist/, so a fast
# binary can never be deployed). Through tool/cargo-fast: the shell's RUSTFLAGS dropped, the job cap, sccache.
profile="${DICTATION_PROFILE:-release}"
case "$profile" in fast | release) ;; *) echo "build.sh: DICTATION_PROFILE must be fast or release, not $profile" >&2; exit 64 ;; esac
(cd "$W" && CARGO_ENCODED_RUSTFLAGS="$flags" tool/cargo-fast xwin build -p dictation --profile "$profile" --locked --target x86_64-pc-windows-msvc "$@")
xwin_cache_ok || die "$XWIN_CACHE_DIR/xwin/DONE does not list CRT $CRT and SDK $SDK after the build"
# Every DLL it imports must ship with Windows itself (no VCRUNTIME140.dll, no api-ms-win-crt-*: +crt-static above), in
# both profiles, so the fast check refuses what the release build would.
bun pe-imports.ts check "$W/target/x86_64-pc-windows-msvc/$profile/dictation.exe"
# The segment heap manifest (crates/inkwire/build.rs) is in the exe: a build that lost it would still run, with more
# private memory, and nothing else would notice.
LC_ALL=C grep -q -a 'SegmentHeap</heapType>' "$W/target/x86_64-pc-windows-msvc/$profile/dictation.exe" || die "dictation.exe has no segment heap manifest (crates/inkwire/build.rs)"
if [ "$profile" = fast ]; then
  ls -l "$W/target/x86_64-pc-windows-msvc/fast/dictation.exe"
  exit 0
fi
# The PII screen on every build, not only on the release asset (a deploy may copy this file to PCs directly);
# before the copy, so a refused binary never reaches dist/.
bash "$W/linux/pii-check.sh" "$W/target/x86_64-pc-windows-msvc/release/dictation.exe"
mkdir -p "$out"
cp "$W/target/x86_64-pc-windows-msvc/release/dictation.exe" "$out/dictation.exe"
version=$(awk '/^\[workspace\.package\]/{p=1;next} /^\[/{p=0} p&&/^version = "/{gsub(/^version = "|"$/,"");print;exit}' "$W/Cargo.toml") # the product's one version (Cargo.toml [workspace.package])
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "no X.Y.Z [workspace.package] version in $W/Cargo.toml (got '$version')"
sha=$( (sha256sum "$out/dictation.exe" 2>/dev/null || shasum -a 256 "$out/dictation.exe") | cut -d' ' -f1)
commit=$(git rev-parse --short HEAD)
dirty=false
# What is compiled into dictation.exe, and this script (its flags): the binary's crates, the
# workspace's manifest, lock and profile. Not this folder's harness (install.ps1, fleet.ts, ...),
# which never enters the binary, and not crates/linux. Before 2026-11-29 this folder counted
# whole, so the untracked target/ left by builds before the workspace move (#206) marked every
# build dirty; that folder is now ignored as well.
src=(build.sh pe-imports.ts "$W/crates/inkwire" "$W/crates/windows" "$W/crates/core" "$W/Cargo.toml" "$W/Cargo.lock" "$W/.cargo")
git diff --quiet HEAD -- "${src[@]}" 2>/dev/null && [ -z "$(git ls-files --others --exclude-standard -- "${src[@]}")" ] || dirty=true
built=$(date -u +%Y-%m-%dT%H:%M:%SZ)
size=$(wc -c < "$out/dictation.exe" | tr -d ' ')
printf '{"version":"%s","sha256":"%s","bytes":%s,"commit":"%s","dirty":%s,"built_utc":"%s","rustc":"%s","cargo_xwin":"%s","crt":"%s","sdk":"%s"}\n' \
  "$version" "$sha" "$size" "$commit" "$dirty" "$built" "${rustv#rustc }" "$XWIN" "$CRT" "$SDK" > "$out/build.json"
cat "$out/build.json"

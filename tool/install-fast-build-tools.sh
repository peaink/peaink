#!/usr/bin/env bash
# install-fast-build-tools.sh -- the two tools tool/cargo-fast uses when they are there, installed for this user only:
# sccache (every host) and mold (Linux, for the static musl link). Idempotent; prints the versions at the end.
#
#   Linux: the pinned GitHub release tarballs, each checked against the SHA-256 GitHub publishes for the asset, under
#          ~/.local/opt/<tool>-<version>/ with links in ~/.local/bin (sccache, mold, ld.mold: gcc's -fuse-ld=mold looks
#          for ld.mold). No sudo, no system packages, nothing outside $HOME (the host may be shared).
#   macOS: Homebrew's sccache when none is installed. No mold: it links ELF only, and Apple's linker is as fast as
#          LLVM's here (measured).
# Without these tools every build still works: tool/rustc-wrapper runs rustc itself, cargo-fast keeps the target's
# linker.
#
#   --only sccache   sccache alone: the scratch OrbStack machine (2026-11-29, P9 of the test machine; `vm.sh tools` runs
#                    it there), whose build-static makes the Linux binary that ships, so its link stays GNU ld's (mold
#                    there would change the release binary).
set -euo pipefail
ONLY=""
case "${1:-}" in
  "") ;;
  --only) ONLY="${2:?--only sccache}"; [ "$ONLY" = sccache ] || { echo "install-fast-build-tools.sh: --only takes sccache" >&2; exit 64; } ;;
  *) echo "usage: install-fast-build-tools.sh [--only sccache]" >&2; exit 64 ;;
esac
# 0.21.0 (2026-12-04): each compile's own SCCACHE_BASEDIRS overrides the server's ("so each checkout can set its own
# root", #3065), which tool/rustc-wrapper relies on wherever one server outlives a tree, and a long-lived server no
# longer leaks jobserver tokens until no compile can start (#3047). 0.22.0 (2026-12-19): proc-macro crates can be cached
# (SCCACHE_CACHE_PROC_MACROS=1, #3135), which tool/rustc-wrapper sets: the scratch Linux machine's e2e build of a new
# tree 8 s (7.7 %) faster, measured 2026-12-20. The SHA-256 is GitHub's digest for the asset.
SCCACHE_VERSION=0.22.0
SCCACHE_SHA256_X86_64_LINUX_MUSL=4b3f16ecc0fb2062961848ec79443fe1a925be80b9d1f9a6985a4fbd839e357c
MOLD_VERSION=3.0.0
MOLD_SHA256_X86_64_LINUX=6c90d4a474c7c0409dfb575be03a5345878ac14fdba18de8b40fa58c60121189

case "$(uname -s)" in
  Darwin)
    command -v sccache >/dev/null 2>&1 || brew install sccache
    sccache --version
    ;;
  Linux)
    [ "$(uname -m)" = x86_64 ] || { echo "install-fast-build-tools.sh: only x86_64 Linux is pinned here" >&2; exit 69; }
    opt=$HOME/.local/opt bin=$HOME/.local/bin
    mkdir -p "$opt" "$bin"
    dl=$(mktemp -d)
    trap 'rm -rf "$dl"' EXIT
    fetch() { # URL SHA256 -> path of the verified download
      local f
      f="$dl/$(basename "$1")"
      curl -fsSL --max-time 300 -o "$f" "$1"
      echo "$2  $f" | sha256sum -c --quiet
      echo "$f"
    }
    if [ -e /proc/sys/fs/binfmt_misc/rosetta ]; then
      # Under Rosetta (the scratch OrbStack machine, amd64 on Apple silicon) the static musl release binary never
      # returns, not even from `sccache --version`, and GNU tar 1.35 cannot create files ("Cannot open: Function not
      # implemented"), both measured 2026-11-29. So there sccache is built from crates.io with the machine's own cargo
      # (glibc, like every build there): the same pinned version, its lockfile, the local disk cache only (no
      # cloud-storage features), in a few minutes.
      s=sccache-$SCCACHE_VERSION-src
      if [ ! -x "$opt/$s/bin/sccache" ]; then
        env -u RUSTC_WRAPPER -u RUSTFLAGS cargo install sccache --version "$SCCACHE_VERSION" --locked --no-default-features --root "$opt/$s"
      fi
      ln -sfn "$opt/$s/bin/sccache" "$bin/sccache"
    else
      s=sccache-v$SCCACHE_VERSION-x86_64-unknown-linux-musl
      if [ ! -x "$opt/$s/sccache" ]; then
        f=$(fetch "https://github.com/mozilla/sccache/releases/download/v$SCCACHE_VERSION/$s.tar.gz" "$SCCACHE_SHA256_X86_64_LINUX_MUSL")
        tar -xzf "$f" -C "$opt"
      fi
      ln -sfn "$opt/$s/sccache" "$bin/sccache"
    fi
    if [ "$ONLY" = sccache ]; then "$bin/sccache" --version; exit 0; fi
    m=mold-$MOLD_VERSION-x86_64-linux
    if [ ! -x "$opt/$m/bin/mold" ]; then
      f=$(fetch "https://github.com/rui314/mold/releases/download/v$MOLD_VERSION/$m.tar.gz" "$MOLD_SHA256_X86_64_LINUX")
      tar -xzf "$f" -C "$opt"
    fi
    ln -sfn "$opt/$m/bin/mold" "$bin/mold"
    ln -sfn "$opt/$m/bin/ld.mold" "$bin/ld.mold"
    "$bin/sccache" --version
    "$bin/mold" --version
    ;;
  *) echo "install-fast-build-tools.sh: $(uname -s) is not handled" >&2; exit 69 ;;
esac

# shellcheck shell=bash
# build-env.sh -- sourced by every Linux build (linux/build-static.sh for what ships; a test machine's
# test builds too) so no binary built here names its build user or machine:
#
#   . linux/build-env.sh && tool/cargo-fast build ...
#
# Sets, from this file's workspace and the build user's home:
#   CARGO_ENCODED_RUSTFLAGS  --remap-path-prefix for $HOME -> ~, $CARGO_HOME -> ~/.cargo (the registry
#                            crates), $RUSTUP_HOME -> ~/.rustup (the standard library) and the workspace
#                            root -> "." (our crates). rustc applies the LAST prefix that matches, so the
#                            most specific comes last. Separated by 0x1f, the variable's separator;
#                            tool/cargo-fast passes it through unchanged.
#   CFLAGS, ASMFLAGS         -ffile-prefix-map with the same mapping, appended to what is set: crates
#                            built with cc-rs (ring's C and assembly, under ~/.cargo/registry) get their
#                            paths from the C compiler, which never sees RUSTFLAGS (found 2026-11-29:
#                            57 such paths were left in a fast build after the Rust remap alone).
#   (std's sources)          the toolchain's rust-src folder back to rustc's own /rustc/<commit>: with the rust-src
#                            component installed, rustc rewrites std's /rustc/<commit> paths to that local folder,
#                            and std's generic code puts them into panic locations, so the binary named the
#                            toolchain and host (~/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/...) and
#                            differed with rust-src installed or not (found in the Windows build, 2026-11-29). Mapped
#                            after ~/.rustup, so it wins; the sysroot is the toolchain RUSTUP_TOOLCHAIN names, so a
#                            caller that pins one sets it before sourcing this file (linux/build-static.sh does).
# Why: linux/build-static.sh's header (the 6.1.0 and 6.2.0 assets named /home/<user> 251 times).
__iw_ws="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
__iw_home="$(cd "$HOME" && pwd -P)"
__iw_maps=("$__iw_home=~" "${CARGO_HOME:-$__iw_home/.cargo}=~/.cargo" "${RUSTUP_HOME:-$__iw_home/.rustup}=~/.rustup")
__iw_sys="$(rustc --print sysroot)" __iw_rev="$(rustc -vV | sed -n 's/^commit-hash: //p')"
[ -n "$__iw_sys" ] && [ -n "$__iw_rev" ] && __iw_maps+=("$__iw_sys/lib/rustlib/src/rust=/rustc/$__iw_rev")
__iw_maps+=("$__iw_ws=.")
CARGO_ENCODED_RUSTFLAGS=""
__iw_c=""
for __iw_m in "${__iw_maps[@]}"; do
  CARGO_ENCODED_RUSTFLAGS="${CARGO_ENCODED_RUSTFLAGS:+$CARGO_ENCODED_RUSTFLAGS$'\x1f'}--remap-path-prefix=$__iw_m"
  __iw_c="$__iw_c -ffile-prefix-map=$__iw_m"
done
export CARGO_ENCODED_RUSTFLAGS
export CFLAGS="${CFLAGS:+$CFLAGS }${__iw_c# }" ASMFLAGS="${ASMFLAGS:+$ASMFLAGS }${__iw_c# }"
unset __iw_ws __iw_home __iw_maps __iw_m __iw_c __iw_sys __iw_rev

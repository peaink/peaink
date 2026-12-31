#!/usr/bin/env bash
# build.sh -- the local speech engine's helper (crates/local-asr: transcribe.cpp in a process of its own) for one
# system, the recipe step 1 of stage 1 proved (crates/local-asr/README.md § Building it). Stage 1
# ships it nowhere: no release runs this yet, and no public package carries the helper.
# SSoT-OK: the versions below are outside tools' versions (CMake, Bootlin's toolchain, rustc), pinned on purpose.
#
#   bash release/local-asr/build.sh mac|windows|linux [--cpu v3|v2] [--out DIR]
#
#   mac      aarch64-apple-darwin on a Mac, the Metal backend; CMake from Homebrew.
#   windows  x86_64-pc-windows-msvc, cross-built on a Mac (or Linux) with cargo-xwin and packaging/windows/build.sh's
#            pins (rustc, cargo-xwin, CRT, SDK), +crt-static so the .exe needs no VC++ runtime; CMake on PATH.
#   linux    x86_64-unknown-linux-musl, fully static, on an x86-64 Linux host: CMake and Bootlin's musl toolchain are
#            downloaded into the cache below, their SHA-256 checked (Ubuntu has no C++ library for musl).
#   --cpu    x86-64 only: v3 (the default and what ships: AVX, AVX2, FMA, F16C, BMI2) or v2 (SSE4.2 only: for a
#            machine without AVX such as the Mac's Rosetta VM; for function, never for speed).
#   --out    where the helper and THIRD-PARTY-LICENSES.md (transcribe.cpp's, naming ggml, miniz and Silero VAD) go;
#            default target/local-asr/<system> (ignored by git).
#
# Why each odd step (the probes of 2026-12-25): ggml builds for the build machine (Linux) or for SSE2 only (a
# cross-compile) unless told, so the CPU features are named; CMake keeps the caller's CFLAGS in its cache, so the
# shell's are cleared (a maintainer's shell set -mtune=native, which broke the Windows cross-compile); the C/C++ file paths are
# mapped like Rust's, so no home folder is left in the binary (linux/pii-check.sh runs on every output); and on Linux
# the -sys crate asks for libstdc++ as a shared library, so a folder holding only the static archives is searched
# first and libc is named again after it (rustc names it before libstdc++).
# Exit: 0 built, 64 usage, 65 a tool missing or a download that did not match its pin, 1 a build failure.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
WS="$(cd "$HERE/../.." && pwd -P)"
SYS="${1:-}"; shift || true
CPU=v3 OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --cpu) CPU="${2:-}"; shift 2 ;;
    --out) OUT="${2:-}"; shift 2 ;;
    *) echo "build.sh: unknown argument $1" >&2; exit 64 ;;
  esac
done
case "$SYS" in mac | windows | linux) ;; *) echo "usage: build.sh mac|windows|linux [--cpu v3|v2] [--out DIR]" >&2; exit 64 ;; esac
case "$CPU" in v3 | v2) ;; *) echo "build.sh: --cpu is v3 or v2" >&2; exit 64 ;; esac
OUT="${OUT:-$WS/target/local-asr/$SYS}"
[ "$CPU" = v3 ] || OUT="$OUT-$CPU"
die() { echo "build.sh: $*" >&2; exit 65; }
RUST=1.101.0
export RUSTUP_TOOLCHAIN=$RUST
unset CFLAGS CXXFLAGS RUSTFLAGS CPPFLAGS LDFLAGS
case "$(uname -s)" in Darwin) CACHE="$HOME/Library/Caches/dictation-local-asr-build" ;; *) CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/dictation-local-asr-build" ;; esac
mkdir -p "$CACHE" "$OUT"

# The x86-64 instruction set ggml is built for.
if [ "$CPU" = v3 ]; then
  X86="-DGGML_NATIVE=OFF -DGGML_AVX=ON -DGGML_AVX2=ON -DGGML_FMA=ON -DGGML_F16C=ON -DGGML_BMI2=ON"
else
  X86="-DGGML_NATIVE=OFF -DGGML_SSE42=ON -DGGML_AVX=OFF -DGGML_AVX2=OFF -DGGML_FMA=OFF -DGGML_F16C=OFF -DGGML_BMI2=OFF"
fi

# The helper checks the processor for the level it was built for before loading anything (crates/local-asr).
export DICTATION_LOCAL_ASR_CPU=$CPU

# Paths mapped in Rust (panic locations) and C/C++ (ggml's asserts name their source files).
home="$(cd "$HOME" && pwd -P)"
maps=("$home=~" "${CARGO_HOME:-$home/.cargo}=~/.cargo" "$WS=." "$CACHE=~/.cache/dictation-local-asr-build")
rflags="" cmaps=""
for m in "${maps[@]}"; do
  rflags="${rflags:+$rflags$'\x1f'}--remap-path-prefix=$m"
  cmaps="$cmaps -ffile-prefix-map=$m"
done

# Downloads the pinned file $1 from $2 into the cache unless there, checks $3, unpacks it into $4 (Python's tarfile:
# GNU tar fails to make folders under Rosetta in the scratch VM).
fetch() {
  local name=$1 url=$2 sha=$3 into=$4
  [ -d "$into" ] && return 0
  local f="$CACHE/$name"
  if [ ! -f "$f" ]; then
    curl -fsSL --retry 3 -o "$f.part" "$url" || die "$name could not be downloaded from $url"
    mv "$f.part" "$f"
  fi
  local got
  got="$(sha256sum "$f")"
  got="${got%% *}"
  [ "$got" = "$sha" ] || { rm -f "$f"; die "$name has SHA-256 $got, the pin is $sha; refused"; }
  mkdir -p "$into.tmp"
  python3 -I -c 'import sys, tarfile; tarfile.open(sys.argv[1]).extractall(sys.argv[2], filter="tar")' "$f" "$into.tmp"
  mv "$into.tmp" "$into"
}

cd "$WS"
case "$SYS" in
  mac)
    [ "$(uname -s)" = Darwin ] || die "the Mac helper is built on a Mac"
    command -v cmake >/dev/null || die "CMake is missing: brew install cmake"
    # The app's own floor (tool/build.sh); ggml's Metal code then checks the system at run time (@available), which
    # needs compiler-rt, and rustc links with -nodefaultlibs, so it is named.
    export MACOSX_DEPLOYMENT_TARGET=14.0 CFLAGS="${cmaps# }" CXXFLAGS="${cmaps# }"
    rt="$(xcrun clang -print-resource-dir)/lib/darwin/libclang_rt.osx.a"
    [ -f "$rt" ] || die "no compiler-rt at $rt"
    CARGO_ENCODED_RUSTFLAGS="$rflags"$'\x1f'"-Clink-arg=$rt" bash tool/cargo-fast build --locked --profile release -p dictation-local-asr
    bin="target/release/dictation-local-asr"
    ;;
  windows)
    command -v cmake >/dev/null || die "CMake is missing"
    # packaging/windows/build.sh's pins and environment, so the helper and dictation.exe share a toolchain.
    W=packaging/windows/build.sh
    for v in RUST XWIN CRT SDK; do eval "$(grep -o "\\b$v=[^ ]*" "$W" | head -1)"; done
    export XWIN_ARCH=x86_64 XWIN_VERSION=17 XWIN_CRT_VERSION=$CRT XWIN_SDK_VERSION=$SDK
    case "$(uname -s)" in Darwin) export XWIN_CACHE_DIR="${XWIN_CACHE_DIR:-$HOME/Library/Caches/cargo-xwin-dictation}" ;; *) export XWIN_CACHE_DIR="${XWIN_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/cargo-xwin-dictation}" ;; esac
    [ "$(cargo xwin --version 2>/dev/null | awk '{print $NF}')" = "$XWIN" ] || die "cargo-xwin $XWIN is needed: cargo install cargo-xwin --version $XWIN --locked"
    sysroot=$(rustc --print sysroot)
    lld_dir="$XWIN_CACHE_DIR/linker-$RUST"
    mkdir -p "$lld_dir"
    ln -sfn "$sysroot/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/rust-lld" "$lld_dir/lld-link"
    export PATH="$lld_dir:/opt/homebrew/opt/llvm/bin:/usr/local/opt/llvm/bin:$PATH"
    # clang-cl takes the GNU flag through /clang:.
    cl_maps=""
    for m in "${maps[@]}"; do cl_maps="$cl_maps /clang:-ffile-prefix-map=$m"; done
    export TRANSCRIBE_CMAKE_ARGS="$X86" CFLAGS="${cl_maps# }" CXXFLAGS="${cl_maps# }"
    CARGO_ENCODED_RUSTFLAGS="$rflags"$'\x1f''-Ctarget-feature=+crt-static'$'\x1f''-Clink-arg=/DEBUG:NONE'$'\x1f''-Clink-arg=/Brepro' \
      bash tool/cargo-fast xwin build --locked --profile release -p dictation-local-asr --target x86_64-pc-windows-msvc
    bin="target/x86_64-pc-windows-msvc/release/dictation-local-asr.exe"
    (cd packaging/windows && bun pe-imports.ts check "$WS/$bin")
    ;;
  linux)
    [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || die "the Linux helper is built on x86-64 Linux"
    fetch cmake-4.5.2-linux-x86_64.tar.gz https://github.com/Kitware/CMake/releases/download/v4.5.2/cmake-4.5.2-linux-x86_64.tar.gz \
      0a00a79ae6bf9f829d9b88a9b1a770db7a5d6fc188cc18cdec698916ec9c257a "$CACHE/cmake-4.5.2"
    fetch x86-64--musl--stable-2026.08-1.tar.xz https://toolchains.bootlin.com/downloads/releases/toolchains/x86-64/tarballs/x86-64--musl--stable-2026.08-1.tar.xz \
      78d3a4683d6ac47b5ee73bd5bce210b55eb93dff1b137c61298af97eb0d2b5a6 "$CACHE/musl-2026.08-1"
    CM="$CACHE/cmake-4.5.2/cmake-4.5.2-linux-x86_64/bin"
    T="$CACHE/musl-2026.08-1/x86-64--musl--stable-2026.08-1"
    rustc --print target-list >/dev/null
    [ -d "$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-musl" ] || die "rustc $RUST lacks the musl target: rustup target add --toolchain $RUST x86_64-unknown-linux-musl"
    export PATH="$CM:$T/bin:$PATH"
    export CC_x86_64_unknown_linux_musl=x86_64-buildroot-linux-musl-gcc CXX_x86_64_unknown_linux_musl=x86_64-buildroot-linux-musl-g++ AR_x86_64_unknown_linux_musl=x86_64-buildroot-linux-musl-ar
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=x86_64-buildroot-linux-musl-gcc
    export TRANSCRIBE_CMAKE_ARGS="$X86" CFLAGS="${cmaps# }" CXXFLAGS="${cmaps# }"
    S="$CACHE/static-libs"
    mkdir -p "$S"
    cp "$T/x86_64-buildroot-linux-musl/sysroot/usr/lib/libstdc++.a" "$S/"
    cp "$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-musl/lib/self-contained/libunwind.a" "$S/"
    flags="$rflags"
    # musl gives a new thread 128 KiB of stack unless the binary's PT_GNU_STACK asks for more, and ggml's worker threads
    # need more (the first static build crashed with SIGSEGV on an x86-64 test machine): 8 MiB, glibc's default.
    for f in -Clink-self-contained=no -Ctarget-feature=+crt-static -L "native=$S" -Clink-arg=-Wl,-Bstatic -Clink-arg=-lc -Clink-arg=-lgcc -Clink-arg=-Wl,-z,stack-size=8388608; do flags="$flags"$'\x1f'"$f"; done
    target_dir="target"
    [ "$CPU" = v3 ] || target_dir="target/local-asr-$CPU"
    CARGO_TARGET_DIR="$target_dir" CARGO_ENCODED_RUSTFLAGS="$flags" bash tool/cargo-fast build --locked --profile release -p dictation-local-asr --target x86_64-unknown-linux-musl
    bin="$target_dir/x86_64-unknown-linux-musl/release/dictation-local-asr"
    elf="$(readelf -lW "$bin"; readelf -dW "$bin")"
    case "$elf" in *INTERP* | *interpreter* | *NEEDED*) die "$bin is not fully static" ;; esac
    ;;
esac

cp -f "$bin" "$OUT/"
licences="$(cargo metadata --locked --format-version 1 | python3 -I -c 'import json,sys; print(next(p["manifest_path"] for p in json.load(sys.stdin)["packages"] if p["name"]=="transcribe-cpp-sys").rsplit("/",1)[0])')/THIRD-PARTY-LICENSES.md"
cp -f "$licences" "$OUT/THIRD-PARTY-LICENSES.md"
bash "$WS/linux/pii-check.sh" "$OUT/$(basename "$bin")"
f="$OUT/$(basename "$bin")"
sum="$(sha256sum "$f" 2>/dev/null || shasum -a 256 "$f")"
echo "build: $SYS ($CPU) $(wc -c < "$f" | tr -d ' ') bytes, sha256 ${sum%% *}"

#!/usr/bin/env bash
# windows-under-wine.sh -- the Windows build's own tests on a Linux host, without Windows: the unit tests cross-built
# for x86_64-pc-windows-msvc (cargo-xwin, as packaging/windows/build.sh builds dictation.exe) and run as .exe files under
# Wine, then the custom spelling conformance gate against the real dictation.exe under Wine. Needs Wine (11 or
# later), cargo-xwin and the msvc target on the Linux host:
#   bash tool/windows-under-wine.sh
#
# WHY (owner, 2026-11-29: "mimic Linux and Windows environments for self-validation and self-testing as lightly as
# possible"): the Windows crates' tests built for the Mac
# do not run the code that ships in dictation.exe -- compiled for Windows, with Windows' ABI and the standard
# library's Windows paths -- until it reaches a Windows PC. Wine runs that exe in about a second with no Windows
# licence, image or VM. It cannot prove what needs a desktop (the pill on screen, typing into another app).
#
# The Windows-only tests (cfg(windows), 2026-11-29) run only here and on Windows: DPAPI seal and open (a damaged blob
# refused, every blob salted), the exclusive loopback listener and BCryptGenRandom of the browser sign-in, WinHTTP's
# POST against a one-request server on 127.0.0.1 (headers, bytes, a streamed body over 64 KB with its Content-Length,
# no server), and the clipboard half of a delivery (CJK, emoji, CRLF back exactly).
#
# The prefix lives in ~/.cache/inkwire-wine/prefix (made once, 13 s, 1.4 GB; WINEPREFIX overrides), with no display,
# no Mono and no Gecko, and its own wineserver, so it never meets anyone else's Wine programs on the host. Every
# phase prints its seconds as a `::gate-time::` line for tool/gate-time.ts.
set -euo pipefail
WS="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
. "$WS/tool/lib/gate-time.sh"
TARGET=x86_64-pc-windows-msvc
export WINEPREFIX="${WINEPREFIX:-$HOME/.cache/inkwire-wine/prefix}" WINEDEBUG=-all WINEDLLOVERRIDES="mscoree,mshtml=" DISPLAY=""
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER=wine
# The C runtime linked in, as packaging/windows/build.sh links what ships (+crt-static, 2026-12-01), so the tests and the
# conformance gate run the exe as it reaches a PC; tool/cargo-fast keeps CARGO_ENCODED_RUSTFLAGS.
_sep=$'\x1f'
export CARGO_ENCODED_RUSTFLAGS="${CARGO_ENCODED_RUSTFLAGS:+$CARGO_ENCODED_RUSTFLAGS$_sep}-Ctarget-feature=+crt-static"
unset _sep
if ! command -v wine >/dev/null || ! cargo xwin --version >/dev/null 2>&1; then echo "needs wine and cargo-xwin" >&2; exit 69; fi
cd "$WS"

gt_start
# wineboot exits 2 on a first run that still made the prefix (seen with Wine 11.0), so the prefix is judged
# by its drive_c, not by that exit code.
if [ ! -d "$WINEPREFIX/drive_c" ]; then
  mkdir -p "$(dirname "$WINEPREFIX")"; wineboot --init >/dev/null 2>&1 || true; wineserver -w || true
fi
[ -d "$WINEPREFIX/drive_c" ] || { echo "windows-under-wine: wineboot made no prefix at $WINEPREFIX" >&2; exit 70; }
wineserver -p 30   # keep this prefix's server up for the run, so every test exe does not start one
gt_emit "wine:prefix" pass windows

gt_start
rc=0; tool/cargo-fast xwin test --locked --target "$TARGET" -p dictation -p dictation-win --no-run || rc=$?
gt_emit "wine:build-tests" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
[ "$rc" = 0 ] || exit "$rc"

gt_start
rc=0; tool/cargo-fast xwin test --locked --target "$TARGET" -p dictation -p dictation-win || rc=$?
gt_emit "wine:unit-tests" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
[ "$rc" = 0 ] || exit "$rc"

# The local speech engine's app side on Windows (dictation-core feature local-asr, off in public builds): its download,
# protocol and engine tests, the engine's against a fake helper that is the test executable run again under Wine; and
# the silence gate's table of cases with the rules every backend shares (item 1177).
gt_start
rc=0; tool/cargo-fast xwin test --locked --target "$TARGET" -p dictation-core --features opus,local-asr -- local_asr audio:: transcriber:: || rc=$?
gt_emit "wine:local-asr-tests" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
[ "$rc" = 0 ] || exit "$rc"

gt_start
rc=0; tool/cargo-fast xwin build --locked --target "$TARGET" --profile fast -p dictation || rc=$?
gt_emit "wine:build-exe" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
[ "$rc" = 0 ] || exit "$rc"

# bun from PATH, else proto's shim (a systemd unit's login shell may have ~/.cargo/bin but not ~/.proto/shims).
BUN="$(command -v bun || echo "$HOME/.proto/shims/bun")"
# The DLLs the exe imports, all Windows' own (packaging/windows/build.sh's step, here too: Wine carries DLLs a
# Windows edition may not, so a start under Wine cannot catch an import that build.sh refuses).
gt_start
rc=0; "$BUN" packaging/windows/pe-imports.ts check "$WS/target/$TARGET/fast/dictation.exe" || rc=$?
gt_emit "wine:pe-imports" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
[ "$rc" = 0 ] || exit "$rc"

# The conformance gate runs the binary with Unix paths as arguments; under Wine the drive Z: is /, and a Windows
# program resolves a rooted path like /tmp/x on the current drive, which is Z: while the working folder is here.
EXE="$WS/target/$TARGET/fast/dictation.exe"
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
printf '#!/bin/sh\nexec wine "%s" "$@"\n' "$EXE" >"$W/inkwire"; chmod +x "$W/inkwire"
gt_start
rc=0; "$W/inkwire" --version || rc=$?
gt_emit "wine:exe-version" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
# A PC without the Visual C++ Redistributable: Wine's own vcruntime140 (and the C++ runtime) disabled for this one run,
# the Universal CRT kept (Windows 10 and 11 carry it, and Wine's own DLLs need it). An exe importing VCRUNTIME140.dll
# fails here as on such a PC, before main, with status c0000135 and Wine's exit 53 (6.7.0 did, 2026-12-01).
gt_start
rc=0; out="$(WINEDEBUG=-all,err+module WINEDLLOVERRIDES="$WINEDLLOVERRIDES;vcruntime140,vcruntime140_1,msvcp140=d" wine "$EXE" --version 2>&1)" || rc=$?
echo "clean start (no vcruntime140): exit $rc: $out"
gt_emit "wine:clean-start" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
[ "$rc" = 0 ] || exit "$rc"
gt_start
rc=0; "$BUN" crates/core/conformance/custom-spelling.ts check --bin "$W/inkwire" || rc=$?
gt_emit "wine:conformance" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
wineserver -k 2>/dev/null || true
[ "$rc" = 0 ] || exit "$rc"

# Proxy mode (the chatgpt module's proxy.rs): transcribe through a transcription proxy with its key, no sign-in;
# tool/test-gpt-proxy-windows.sh says what it checks. In the headless prefix, against the bun fake.
gt_start
rc=0; bash tool/test-gpt-proxy-windows.sh "$EXE" || rc=$?
wineserver -k 2>/dev/null || true
gt_emit "wine:gpt-proxy" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
[ "$rc" = 0 ] || exit "$rc"

# The key-term panel (item 571): the pill's click routing and the ComCtl32 panel itself, on a virtual X display of the
# run's own (Xvfb through xvfb-run), in a prefix of its own (a display driver, unlike the headless prefix above);
# tool/test-keyterm-panel-windows.sh says what it checks. Skipped, and said so, on a host without xvfb-run.
gt_start
if command -v xvfb-run >/dev/null; then
  rc=0; WINEPREFIX="${KTP_WINEPREFIX:-$HOME/.cache/inkwire-wine/prefix-panel}" bash tool/test-keyterm-panel-windows.sh "$EXE" || rc=$?
  WINEPREFIX="${KTP_WINEPREFIX:-$HOME/.cache/inkwire-wine/prefix-panel}" wineserver -k 2>/dev/null || true
  gt_emit "wine:keyterm-panel" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
else
  echo "wine:keyterm-panel: skipped (no xvfb-run on this host)"
  gt_emit "wine:keyterm-panel" skip windows
fi
[ "$rc" = 0 ] || exit "$rc"

# The local speech engine's window (stage 2; feature local-asr, so a build of its own in a target folder of its own,
# never the exe the rest of this run tested): every demo screen's names, roles and keys through MSAA, and a picture of
# each in light and dark; tool/test-engine-window-windows.sh says what it checks. DICTATION_ENGINE_SHOTS keeps them.
gt_start
if command -v xvfb-run >/dev/null; then
  rc=0; CARGO_TARGET_DIR="$WS/target/local-asr-control" tool/cargo-fast xwin build --locked --target "$TARGET" --profile fast -p dictation --features local-asr || rc=$?
  if [ "$rc" = 0 ]; then
    WINEPREFIX="${KTP_WINEPREFIX:-$HOME/.cache/inkwire-wine/prefix-panel}" bash tool/test-engine-window-windows.sh "$WS/target/local-asr-control/$TARGET/fast/dictation.exe" || rc=$?
    WINEPREFIX="${KTP_WINEPREFIX:-$HOME/.cache/inkwire-wine/prefix-panel}" wineserver -k 2>/dev/null || true
  fi
  gt_emit "wine:engine-window" "$([ "$rc" = 0 ] && echo pass || echo fail)" windows
else
  echo "wine:engine-window: skipped (no xvfb-run on this host)"
  gt_emit "wine:engine-window" skip windows
fi
exit "$rc"

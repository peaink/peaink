#!/usr/bin/env bash
# test-engine-window-windows.sh -- the local speech engine's window on Windows (stage 2; feature local-asr, so it runs
# against a dictation.exe built with it, never the public one), under Wine on a virtual X display of its own: every
# screen of dictation-core's screen::demo drawn by the real Win32 window (`dictation.exe engine-window --demo NAME`), in
# scratch folders, shown without taking the foreground:
#
#   1. the names, roles and states as Windows' accessibility interface gives them to a screen reader (`--dump`: MSAA
#      through oleacc for every control, which is what Narrator and NVDA read for standard controls): two sizes, each a
#      radio button whose name carries its lines, every button named, the progress bar after the label that names it;
#   2. the keyboard: every enabled control a tab stop in reading order, the sizes one group, one default push button;
#   3. Windows' Smart App Control on (the code-integrity policy's VerifiedAndReputablePolicyState = 1 in this run's Wine
#      prefix, removed after): every size refused with that reason before any download; evaluation mode not refused;
#   4. every text block and size on the window's own background, in light, dark and high contrast (item 909);
#   5. a picture of every screen in the light and the dark appearance (`--shot`, converted to PNG), kept in
#      DICTATION_ENGINE_SHOTS=DIR when given.
# Wine draws Windows' controls with its own theme, so the pictures show the layout and the colours, not Windows 11's
# exact look.
#
#   [DICTATION_ENGINE_SHOTS=DIR] bash tool/test-engine-window-windows.sh DICTATION.EXE
# Hermetic: no (Wine and xvfb-run on a Linux host; demo screens read and write nothing).
# shellcheck disable=SC2016 # check() evaluates its condition later, so the single quotes are meant
set -euo pipefail
EXE="${1:?usage: test-engine-window-windows.sh DICTATION.EXE (built with --features local-asr)}"
EXE="$(cd "$(dirname "$EXE")" && pwd -P)/$(basename "$EXE")"
for t in wine xvfb-run jq python3; do command -v "$t" >/dev/null || { echo "test-engine-window-windows: needs $t" >&2; exit 69; }; done
if [ "${EWW_INNER:-}" != 1 ]; then
  exec env EWW_INNER=1 xvfb-run -a -s "-screen 0 1920x1080x24 -nolisten tcp" bash "$0" "$EXE"
fi
export WINEDEBUG=-all WINEDLLOVERRIDES="mscoree,mshtml="
if [ -n "${WINEPREFIX:-}" ] && [ ! -d "$WINEPREFIX/drive_c" ]; then
  mkdir -p "$(dirname "$WINEPREFIX")"; wineboot --init >/dev/null 2>&1 || true; wineserver -w || true
fi
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
SHOTS="${DICTATION_ENGINE_SHOTS:-$W/shots}"
mkdir -p "$SHOTS" "$W/cfg" "$W/state"
PASS=0; FAIL=0
check() { if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi; }
win() { DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" wine "$EXE" engine-window "$@" 2>/dev/null | tr -d '\r'; }
cnt() { jq -s "[.[] | select($1)] | length" <<<"$out"; }
expect() {  # jq-filter test-operator number description
  local got; got="$(cnt "$1")"
  if test "$got" "$2" "$3"; then PASS=$((PASS + 1)); echo "  PASS  $4"; else FAIL=$((FAIL + 1)); echo "  FAIL  $4 (counted $got)"; fi
}
DEMOS=(choose choose-8gb-larger downloading paused network-failed disk-full downloaded in-use removed helper-update cannot-run-processor cannot-run-memory)

echo "=== names, roles and the keyboard through MSAA (every screen) ==="
for d in "${DEMOS[@]}"; do
  out="$(win --demo "$d" --dump)" || { check false "$d: --dump ran"; continue; }
  expect '.kind == "radio"' = 2 "$d: two sizes, each a radio button"
  # MSAA's names are what a screen reader reads. Its roles come from oleacc's proxies for the standard controls,
  # which derive them from the class and style (a BS_AUTORADIOBUTTON Button is "radio button"); Wine's oleacc has no
  # such proxies and gives every control the client role, so under Wine the roles are checked from the class and
  # style (`kind`), and on Windows from MSAA itself.
  expect '.msaa_role != null and ((.name // "") | test("Download .* memory"))' = 2 "$d: each size's screen-reader name carries its download and memory"
  if [ "$(cnt '.msaa_role != null and .msaa_role != "client"')" -gt 0 ]; then
    expect '.msaa_role == "radio button"' = 2 "$d: both sizes are radio buttons to a screen reader"
    expect '.msaa_role == "push button"' -ge 1 "$d: the buttons are push buttons to a screen reader"
  fi
  expect '(.kind == "button" or .kind == "default-button") and ((.text // "") == "")' = 0 "$d: every button is named"
  buttons="$(jq -s '[.[] | select(.kind == "button" or .kind == "default-button") | .text]' <<<"$out")"
  expect ".msaa_role != null and ((.name // \"\") as \$n | $buttons | index(\$n))" -ge 1 "$d: the buttons reach the screen reader by name"
  expect '.kind == "default-button"' -le 1 "$d: one default push button at most"
  expect '(.kind == "button" or .kind == "default-button") and .enabled == true and .tabstop == false' = 0 "$d: every enabled button is a tab stop"
  expect '.kind == "radio" and .group == true' = 1 "$d: the sizes are one group (the arrows move between them)"
done
out="$(win --demo downloading --dump)"
expect '.class == "msctls_progress32"' = 1 "downloading: a progress bar"
before_bar="$(jq -rs 'map(select(.class != null)) | (map(.class) | index("msctls_progress32")) as $i | if $i then .[$i - 1].text else "" end' <<<"$out")"
check '[[ $before_bar == *"Downloading Qwen3-ASR 0.6B"* ]]' "downloading: the label just before the bar names it with its words ($before_bar)"
out="$(win --demo cannot-run-processor --dump)"
expect '.kind == "static" or .class == "Static"' -ge 1 "cannot-run-processor: text is shown"
check 'grep -q "processor cannot run it" <<<"$out"' "cannot-run-processor: the reason is shown"
expect '((.text // "") | startswith("Download")) and .enabled == true' = 0 "cannot-run-processor: nothing can be downloaded"
rc=0; DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" wine "$EXE" engine-window --demo nope >/dev/null 2>&1 || rc=$?
check '[ "$rc" = 64 ]' "an unknown demo is refused (rc $rc)"

echo "=== Smart App Control on: a plain refusal before any download (the helper is unsigned, so it could not start) ==="
KEY='HKLM\SYSTEM\CurrentControlSet\Control\CI\Policy'
le() { DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" wine "$EXE" local-engine "$@" 2>&1 | tr -d '\r'; }
out="$(le list || true)"
check '! grep -q "Smart App Control" <<<"$out"' "off (no value, as on Windows 10): not mentioned"
wine reg add "$KEY" /v VerifiedAndReputablePolicyState /t REG_DWORD /d 1 /f >/dev/null 2>&1
out="$(le list || true)"
check 'grep -q "cannot run it: Windows.* Smart App Control is on" <<<"$out"' "on: each size says it cannot run, naming Smart App Control"
wine reg add "$KEY" /v VerifiedAndReputablePolicyState /t REG_DWORD /d 2 /f >/dev/null 2>&1
out="$(le list || true)"
check '! grep -q "Smart App Control" <<<"$out"' "evaluation mode (2, which blocks nothing): not refused"
wine reg delete "$KEY" /v VerifiedAndReputablePolicyState /f >/dev/null 2>&1 || true

echo "=== the text sits on the window's own background: light, dark and high contrast ==="
# Each text block (STATIC) and each size (radio button) must be drawn on the colour of the window around it, not on a
# band of its own: until item 909 the light window's text sat on the dialog grey (COLOR_BTNFACE) that DefWindowProc
# hands a static control, on the white window (COLOR_WINDOW). One run per screen draws it (`--shot`) and says where
# every control is (`--dump`'s rect, in the picture's coordinates); the most common colour inside each control's
# rectangle is its background. High contrast: Windows turns visual styles off and the person's scheme sets the system
# colours, so this run's prefix gets a black-and-white scheme with ThemeActive 0 (removed after), and the window is
# told to behave as under high contrast (`--appearance high-contrast`).
to_png() {  # BMP PNG: the record keeps small files (zlib)
  python3 -I - "$1" "$2" <<'PY' 2>/dev/null || true
import struct, sys, zlib
b = open(sys.argv[1], "rb").read()
off, w, h, bpp = struct.unpack_from("<I", b, 10)[0], *struct.unpack_from("<iiHH", b, 18)[:2], struct.unpack_from("<H", b, 28)[0]
stride = (w * 3 + 3) & ~3
rows = []
for y in range(abs(h)):
    src = h - 1 - y if h > 0 else y
    r = b[off + src * stride: off + src * stride + w * 3]
    rows.append(b"\0" + bytes(x for i in range(w) for x in (r[i * 3 + 2], r[i * 3 + 1], r[i * 3])))
def chunk(t, d): return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xffffffff)
png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, abs(h), 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b"")
open(sys.argv[2], "wb").write(png)
PY
}
bg_check() {  # BMP DUMP -> prints "ok" or what differs
  python3 -I - "$1" "$2" <<'PY'
import json, struct, sys
from collections import Counter
b = open(sys.argv[1], "rb").read()
off = struct.unpack_from("<I", b, 10)[0]; w, h = struct.unpack_from("<ii", b, 18); stride = (w * 3 + 3) & ~3
def px(x, y):
    o = off + (h - 1 - y) * stride + x * 3
    return b[o:o + 3][::-1].hex()
def mode(x, y, cw, ch):
    return Counter(px(i, j) for j in range(max(y, 0), min(y + ch, h)) for i in range(max(x, 0), min(x + cw, w))).most_common(1)[0][0]
kids = [json.loads(l) for l in open(sys.argv[2]) if l.startswith("{") and '"rect"' in l]
x0 = min(k["rect"][0] for k in kids); y0 = min(k["rect"][1] for k in kids)
x1 = max(k["rect"][0] + k["rect"][2] for k in kids); y1 = max(k["rect"][1] + k["rect"][3] for k in kids)
window = mode(x0 - 14, y0, 10, y1 - y0)  # the margin left of every control: the window's own background
bad = [f'{k["class"]} "{k["text"][:30]}" on {mode(*k["rect"])}' for k in kids
       if (k["class"] == "Static" or k.get("kind") == "radio") and k["rect"][2] > 0 and mode(*k["rect"]) != window]
print("ok" if not bad else f"window {window}; " + "; ".join(bad))
PY
}
HC_KEY='HKCU\Control Panel\Colors'
TM_KEY='HKCU\Software\Microsoft\Windows\CurrentVersion\ThemeManager'
WW="Z:${W//\//\\}"  # this run's scratch folder as Wine names it
for a in light dark high-contrast; do
  if [ "$a" = high-contrast ]; then
    wineserver -k 2>/dev/null || true
    # Kept as they were, and put back after: the prefix is shared with the other Wine tests.
    wine reg export "$HC_KEY" "$WW\colors.reg" /y >/dev/null 2>&1 || true
    wine reg export "$TM_KEY" "$WW\theme.reg" /y >/dev/null 2>&1 || true
    for kv in "Window=0 0 0" "WindowText=255 255 255" "ButtonFace=0 0 0" "ButtonText=255 255 255" "GrayText=0 255 0" "Hilight=26 235 255" "HilightText=0 0 0" "WindowFrame=255 255 255" "ButtonShadow=255 255 255" "ButtonHilight=255 255 255"; do
      wine reg add "$HC_KEY" /v "${kv%%=*}" /t REG_SZ /d "${kv#*=}" /f >/dev/null 2>&1
    done
    wine reg add "$TM_KEY" /v ThemeActive /t REG_SZ /d 0 /f >/dev/null 2>&1
    wineserver -k 2>/dev/null || true
  fi
  for d in choose downloading network-failed in-use cannot-run-processor; do
    bmp="$W/bg-$d-$a.bmp"
    DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" wine "$EXE" engine-window --demo "$d" --appearance "$a" --dump --shot "Z:${bmp//\//\\}" 2>/dev/null | tr -d '\r' >"$W/bg-$d-$a.json" || true
    verdict="$(bg_check "$bmp" "$W/bg-$d-$a.json" 2>&1 || true)"
    check '[ "$verdict" = ok ]' "$d ($a): every text block and size on the window's own background ($verdict)"
    [ "$a" = high-contrast ] && case $d in choose|downloading|network-failed) to_png "$bmp" "$SHOTS/windows-$d-high-contrast.png" ;; esac
    if [ "$a" = high-contrast ] && [ "$d" = choose ]; then
      n="$(jq -rs '[.[] | select(.rect)] | length' "$W/bg-$d-$a.json")"
      corner="$(python3 -I -c 'import struct,sys;b=open(sys.argv[1],"rb").read();o=struct.unpack_from("<I",b,10)[0];w,h=struct.unpack_from("<ii",b,18);s=(w*3+3)&~3;y=h-1-40;print(b[o+y*s+12:o+y*s+15][::-1].hex())' "$bmp")"
      check '[ "$corner" = 000000 ]' "choose (high-contrast): the window takes the person's scheme (black, got $corner; $n controls)"
    fi
  done
done
for k in "$HC_KEY:colors" "$TM_KEY:theme"; do
  wine reg delete "${k%:*}" /f >/dev/null 2>&1 || true
  [ -s "$W/${k##*:}.reg" ] && wine reg import "$WW\\${k##*:}.reg" >/dev/null 2>&1 || true
done
wineserver -k 2>/dev/null || true

echo "=== a picture of every screen, light and dark (in $SHOTS) ==="
for d in "${DEMOS[@]}"; do
  for a in light dark; do
    bmp="$W/$d-$a.bmp"; png="$SHOTS/windows-$d-$a.png"
    rc=0; DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" wine "$EXE" engine-window --demo "$d" --appearance "$a" --shot "Z:${bmp//\//\\}" >/dev/null 2>&1 || rc=$?
    to_png "$bmp" "$png"
    sz=$(wc -c < "$png" 2>/dev/null | tr -d ' ' || echo 0)
    check '[ "$rc" = 0 ] && [ "${sz:-0}" -gt 5000 ]' "$d ($a): drawn ($sz bytes)"
  done
done

echo "test-engine-window-windows: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]

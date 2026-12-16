#!/usr/bin/env bash
# scratch-app.sh -- the app bundle as the cask installs it, from a built binary, under a SCRATCH identity, so a test can
# run the key-term panel's helper from the bundled layout (item 644), not only from a bare binary.
#
#   bash tool/validate-live/scratch-app.sh [--binary PATH] [--out DIR] [--sign IDENTITY]
#
# packaging/mac/bundle.sh lays the bundle out (Info.plist with LSUIElement, the executable at Contents/MacOS/<name>,
# the agent plists), from --binary (default .build/release/dictation); this script then gives it the scratch bundle
# identifier <rdns>.validate-scratch and the name "<display name> Scratch", drops the agent plists (it is never
# registered with launchd), and signs it as the release does: hardened runtime, packaging/mac/entitlements.plist, the
# bundle identifier as the code identifier, with --sign IDENTITY (default "-", ad hoc; a keychain identity gives a
# signature that stays the same from run to run).
#
# The installed app is never touched: the bundle is written under --out (default ~/Library/Caches/dictation-harness/
# scratch-app), never /Applications, and its identifier is never the installed one. Nothing registers or opens it;
# tests start only its `--keyterms-panel` helper (test-keyterm-panel.sh section 8, and validate-live's --panel-app
# through DICTATION_KEYTERM_PANEL_EXE, which only a scratch resident honours).
# Prints the bundle's executable path on stdout. Exit codes: 0 written, 1 failure, 64 usage.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT="$(cd "$HERE/../.." && pwd -P)"   # the workspace root (tool/ and packaging/ under it)
# shellcheck source=../lib/brand.sh
. "$ROOT/tool/lib/brand.sh"
BINARY="$ROOT/.build/release/dictation" OUT="$HOME/Library/Caches/dictation-harness/scratch-app" SIGN="-"
usage() { echo "usage: scratch-app.sh [--binary PATH] [--out DIR] [--sign IDENTITY]" >&2; exit 64; }
while [ $# -gt 0 ]; do
  case "$1" in
    --binary) [ $# -ge 2 ] || usage; BINARY="$2"; shift ;;
    --out) [ $# -ge 2 ] || usage; OUT="$2"; shift ;;
    --sign) [ $# -ge 2 ] || usage; SIGN="$2"; shift ;;
    *) usage ;;
  esac
  shift
done
case "$OUT" in /Applications|/Applications/*) echo "scratch-app: --out may not be under /Applications" >&2; exit 64 ;; esac
[ -x "$BINARY" ] || { echo "scratch-app: no binary at $BINARY" >&2; exit 1; }
ID="$IDENTITY_RDNS.validate-scratch"
version="$("$BINARY" --version | awk '{print $2}')"
mkdir -p "$OUT"
stage="$(mktemp -d "$OUT/.stage.XXXXXX")"
trap 'rm -rf -- "$stage"' EXIT
bash "$ROOT/packaging/mac/bundle.sh" --version "$version" --out "$stage" --binary "$BINARY" >/dev/null
app="$stage/$BRAND_DISPLAY_NAME.app"
/usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier $ID" -c "Set :CFBundleName $BRAND_DISPLAY_NAME Scratch" \
  -c "Set :CFBundleDisplayName $BRAND_DISPLAY_NAME Scratch" "$app/Contents/Info.plist"
rm -rf -- "$app/Contents/Library/LaunchAgents"
codesign --force --timestamp=none --options runtime --entitlements "$ROOT/packaging/mac/entitlements.plist" \
  --identifier "$ID" --sign "$SIGN" "$app" >/dev/null 2>&1 || { echo "scratch-app: codesign with $SIGN failed" >&2; exit 1; }
codesign --verify --strict "$app" || { echo "scratch-app: the signature does not verify" >&2; exit 1; }
dest="$OUT/$BRAND_DISPLAY_NAME Scratch.app"
# Only ever replace a bundle this script wrote (its identifier).
if [ -e "$dest" ]; then
  have="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$dest/Contents/Info.plist" 2>/dev/null || true)"
  [ "$have" = "$ID" ] || { echo "scratch-app: $dest exists and is not a $ID bundle; not replacing it" >&2; exit 1; }
  rm -rf -- "$dest"
fi
mv "$app" "$dest"
echo "$dest/Contents/MacOS/$IDENTITY_NAME"

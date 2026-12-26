#!/usr/bin/env bash
# bundle.sh -- the Mac app bundle, <display name>.app, from this checkout (the release's macOS job and the rehearsal run it).
#
#   bash inkwire/packaging/mac/bundle.sh --version X.Y.Z --out DIR [--sign IDENTITY] [--binary PATH] [--profile fast|release] [--features LIST]
#
# Writes DIR/<display name>.app:
#   Contents/Info.plist                                  Info.plist.in, brand.toml's values and --version filled in
#   Contents/PkgInfo                                     APPL????
#   Contents/MacOS/<identity name>                       the Mac shell (tool/build.sh), the bundle's only Mach-O
#   Contents/Library/LaunchAgents/<rdns>.agent.plist     LaunchAgent.plist.in: the agent SMAppService registers, slot A
#   Contents/Library/LaunchAgents/<rdns>.agent.b.plist   the same, label <rdns>.agent.b: slot B (an upgrade registers
#                                                        the slot the running agent does not hold: make before break)
#   Contents/Library/LaunchAgents/<rdns>.plist           the same, label <rdns>: the 6.13.x agent's, only so this app
#                                                        can unregister it (never registered; remove once no Mac runs 6.13)
#   Contents/Resources/restart-agent.sh                  the manual restart (run by /bin/sh, never executed); no longer
#                                                        the cask's postflight (Homebrew 7 sandboxes install steps)
#
# UNSIGNED by default: the release signs it elsewhere (rcodesign, the key in Cloud HSM) with signing.toml's inputs
# (hardened runtime, entitlements.plist, identifier = the bundle id); the linker's ad hoc signature on the Mach-O
# is left for that signer to replace. --sign IDENTITY signs here with codesign the same way (a keychain identity,
# or "-" for ad hoc), for the rehearsal and the tests; the release never passes it.
#
# --version must equal what the built binary's own `dictation --version` prints (the Cargo workspace version, or
# Info.plist's while the package says 0.0.0: crates/mac/build.rs), so the bundle never claims a version its code is
# not. --binary uses an already built binary instead of building (the gate's staged copy). --features passes Cargo
# features to that build: the release passes local-asr only while packaging/channels.toml's [local_asr] offer is true,
# and its sign job then writes Contents/Resources/local-asr-helper.pin (the helper's pin) before it signs the bundle. SOURCE_DATE_EPOCH, when
# set, becomes every file's modification time. Exit codes: 0 written, 64 usage, 65 version mismatch, 1 failure.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT="$(cd "$HERE/../.." && pwd -P)"   # inkwire/
# shellcheck source=../../tool/lib/brand.sh
. "$ROOT/tool/lib/brand.sh"

VERSION="" OUT="" SIGN="" BINARY="" PROFILE="release" FEATURES=""
usage() { echo "usage: bundle.sh --version X.Y.Z --out DIR [--sign IDENTITY] [--binary PATH] [--profile fast|release] [--features LIST]" >&2; exit 64; }
while [ $# -gt 0 ]; do
  case "$1" in
    --version) [ $# -ge 2 ] || usage; VERSION="$2"; shift ;;
    --out) [ $# -ge 2 ] || usage; OUT="$2"; shift ;;
    --sign) [ $# -ge 2 ] || usage; SIGN="$2"; shift ;;
    --binary) [ $# -ge 2 ] || usage; BINARY="$2"; shift ;;
    --profile) [ $# -ge 2 ] || usage; PROFILE="$2"; shift ;;
    --features) [ $# -ge 2 ] || usage; FEATURES="$2"; shift ;;
    *) usage ;;
  esac
  shift
done
[ -n "$VERSION" ] && [ -n "$OUT" ] || usage
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "bundle.sh: --version is X.Y.Z, not $VERSION" >&2; exit 64; }
case "$PROFILE" in fast|release) ;; *) usage ;; esac

APP_NAME="$BRAND_DISPLAY_NAME.app"
EXE_NAME="$IDENTITY_NAME"

if [ -z "$BINARY" ]; then
  features=()
  [ -z "$FEATURES" ] || features=(--features "$FEATURES")
  DICTATION_PROFILE="$PROFILE" bash "$ROOT/tool/build.sh" ${features[@]+"${features[@]}"}
  BINARY="$ROOT/.build/release/dictation"
fi
[ -x "$BINARY" ] || { echo "bundle.sh: no binary at $BINARY" >&2; exit 1; }
built_version="$("$BINARY" --version | awk '{print $2}')"
if [ "$built_version" != "$VERSION" ]; then
  echo "bundle.sh: --version $VERSION, but the binary says $built_version (crates/mac/build.rs: the Cargo version, else Info.plist's)" >&2
  exit 65
fi

xml_escape() { local s="$1"; s="${s//&/&amp;}"; s="${s//</&lt;}"; s="${s//>/&gt;}"; printf '%s' "$s"; }
render() { # template -> stdout, every {{key}} filled in
  local text key val
  text="$(cat "$1")"
  for key in display_name name rdns label company mic_usage automation_usage version; do
    case "$key" in
      display_name) val="$BRAND_DISPLAY_NAME" ;;
      name) val="$IDENTITY_NAME" ;;
      rdns) val="$IDENTITY_RDNS" ;;
      label) val="${LABEL:-}" ;;
      company) val="$BRAND_COMPANY" ;;
      mic_usage) val="$BRAND_TEXT_MIC_USAGE" ;;
      automation_usage) val="$BRAND_TEXT_AUTOMATION_USAGE" ;;
      version) val="$VERSION" ;;
    esac
    val="$(xml_escape "$val")"
    text="${text//\{\{$key\}\}/$val}"
  done
  case "$text" in *"{{"*) echo "bundle.sh: $1 has a placeholder bundle.sh does not fill" >&2; return 1 ;; esac
  printf '%s\n' "$text"
}

mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd -P)"
APP="$OUT/$APP_NAME"
STAGE="$OUT/.$APP_NAME.partial"   # assembled here, moved into place only when complete
rm -rf -- "$STAGE"
if [ -e "$APP" ]; then
  # Only ever replace a bundle this script wrote (its identifier), never anything else at that path.
  existing="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$APP/Contents/Info.plist" 2>/dev/null || true)"
  [ "$existing" = "$IDENTITY_RDNS" ] || { echo "bundle.sh: $APP exists and is not a $IDENTITY_RDNS bundle; not replacing it" >&2; exit 1; }
fi
mkdir -p "$STAGE/Contents/MacOS" "$STAGE/Contents/Library/LaunchAgents" "$STAGE/Contents/Resources"
render "$HERE/Info.plist.in" > "$STAGE/Contents/Info.plist"
AGENTS="$STAGE/Contents/Library/LaunchAgents"
LABEL="$IDENTITY_RDNS.agent" render "$HERE/LaunchAgent.plist.in" > "$AGENTS/$IDENTITY_RDNS.agent.plist"
LABEL="$IDENTITY_RDNS.agent.b" render "$HERE/LaunchAgent.plist.in" > "$AGENTS/$IDENTITY_RDNS.agent.b.plist"
LABEL="$IDENTITY_RDNS" render "$HERE/LaunchAgent.plist.in" > "$AGENTS/$IDENTITY_RDNS.plist"
printf 'APPL????' > "$STAGE/Contents/PkgInfo"
install -m 644 "$HERE/restart-agent.sh" "$STAGE/Contents/Resources/restart-agent.sh"
cp "$BINARY" "$STAGE/Contents/MacOS/$EXE_NAME"
chmod 755 "$STAGE/Contents/MacOS/$EXE_NAME"
plutil -lint -s "$STAGE/Contents/Info.plist" "$AGENTS/$IDENTITY_RDNS.agent.plist" "$AGENTS/$IDENTITY_RDNS.agent.b.plist" "$AGENTS/$IDENTITY_RDNS.plist"
rm -rf -- "$APP"
mv "$STAGE" "$APP"

if [ -n "${SOURCE_DATE_EPOCH:-}" ]; then
  # touch -t reads its stamp in the local zone, so both sides are UTC (a local/UTC mix shifted every mtime by the
  # zone's offset; test-app-bundle.sh caught it).
  stamp="$(TZ=UTC date -r "$SOURCE_DATE_EPOCH" +%Y%m%d%H%M.%S)"
  find "$APP" -exec env TZ=UTC touch -h -t "$stamp" {} +
fi

if [ -n "$SIGN" ]; then
  # signing.toml's inputs, as codesign spells them: hardened runtime, the entitlements, the bundle id.
  codesign --force --timestamp=none --options runtime --entitlements "$HERE/entitlements.plist" \
    --identifier "$IDENTITY_RDNS" --sign "$SIGN" "$APP"
  codesign --verify --strict --deep "$APP"
  echo "signed: $(codesign -d -r- "$APP" 2>&1 | awk '/^designated =>/')"
fi
echo "bundle: $APP ($VERSION)"

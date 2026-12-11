#!/bin/sh
# {{name}} for Linux, one line (rendered by release/channels.ts, attached to every Linux release):
#   curl -fsSL https://github.com/{{owner}}/{{repo}}/releases/download/{{TAG:linux}}/install.sh | sh
# Installs the static binary for this user only (~/.local/bin), checks it against SHA256SUMS, and, when the
# GitHub CLI is installed and signed in, checks the file's build attestation (made by the release workflow; anyone can
# also run `gh attestation verify <file> --repo {{owner}}/{{repo}}`). Adds the autostart entry. No root, no package manager.
# Prefer the signed apt or rpm repository where one fits: {{repo_base_url}}
set -eu
VERSION="{{VERSION}}"
BASE="https://github.com/{{owner}}/{{repo}}/releases/download/{{TAG:linux}}"
ASSET="{{ASSET:linux.tar}}"

[ "$(uname -s)" = Linux ] || { echo "{{name}}: this script is for Linux; on a Mac use Homebrew, on Windows winget" >&2; exit 1; }
[ "$(uname -m)" = x86_64 ] || { echo "{{name}}: only x86_64 builds exist so far" >&2; exit 1; }
command -v curl >/dev/null || { echo "{{name}}: needs curl" >&2; exit 1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL -o "$tmp/$ASSET" "$BASE/$ASSET"
curl -fsSL -o "$tmp/SHA256SUMS" "$BASE/SHA256SUMS"
if command -v gh >/dev/null && gh auth status >/dev/null 2>&1; then
  gh attestation verify "$tmp/$ASSET" --repo "{{owner}}/{{repo}}" >/dev/null \
    || { echo "{{name}}: the build attestation does not check, nothing installed" >&2; exit 1; }
fi
( cd "$tmp" && grep "  $ASSET\$" SHA256SUMS | sha256sum -c - ) || { echo "{{name}}: checksum mismatch, nothing installed" >&2; exit 1; }
tar -xzf "$tmp/$ASSET" -C "$tmp" {{id_name}}

mkdir -p "$HOME/.local/bin" "$HOME/.config/autostart"
install -m 0755 "$tmp/{{id_name}}" "$HOME/.local/bin/{{id_name}}"
cat > "$HOME/.config/autostart/{{app_id}}.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name={{name}}
Exec=$HOME/.local/bin/{{id_name}} --pill
Icon=audio-input-microphone
Terminal=false
X-GNOME-Autostart-enabled=true
DESKTOP
echo "{{name}} $VERSION installed in ~/.local/bin. Start it now: {{id_name}} --pill"

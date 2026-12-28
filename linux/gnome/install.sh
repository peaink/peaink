#!/usr/bin/env bash
# install.sh -- the dictation app on GNOME (Wayland) for the person signed in: no root, no package, no group.
#
#   ./install.sh                      install or upgrade from this folder (the bundle pack.sh makes);
#                                     run again, it changes nothing and says so
#   ./install.sh --uninstall          remove everything it installed (the program, the user service, the
#                                     D-Bus activation file, the Shell extension and its settings, the
#                                     log, state and runtime folders); keeps the settings folders and
#                                     the ChatGPT sign-in, and lists them
#   ./install.sh --uninstall --purge  the same, and the settings folders and the sign-in too: nothing left
#
# What goes where (names from brand.sh, generated from brand.toml [identity]; nothing here types them):
#   ~/.local/bin/<name>                                     the program (one static binary)
#   ~/.local/share/<name>/                                  install.sh, verify.sh, brand.sh: for later
#                                                           uninstalls and checks without the bundle
#   ~/.config/systemd/user/<name>.service                   the daemon, `<name> --pill --gnome`; no
#                                                           [Install]: D-Bus starts it, log out stops it
#   ~/.local/share/dbus-1/services/<rdns>.service           D-Bus activation: the extension's first call
#                                                           starts the user service
#   ~/.local/share/gnome-shell/extensions/<uuid>/           the extension, as `gnome-extensions install`
#                                                           left it in pack.sh (its schema compiled), copied
#   org.gnome.shell enabled-extensions                      <uuid> added (and taken out of disabled-extensions);
#                                                           <kit>/shell-lists-not-set-before-install says which of
#                                                           the two the person had never set, for the uninstall
# Why the extension needs
# one log out and in: GNOME Shell on Wayland loads a new extension's code only when it starts
# ("Wayland sessions can not restart GNOME Shell while the user is logged in", gjs.guide); the installer
# enables it in the settings, so the next login runs it, and says when that log out is needed.
#
# Every step compares before it writes, so a second run touches no file (no new mtime) and restarts nothing.
# Exit: 0 done (or nothing to do), 1 a step failed (the line says which), 64 usage, 69 not GNOME-ready
# (no systemd user manager, or a GNOME Shell this extension was not written for).
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# brand.sh travels in the bundle; from a checkout it is tool/lib/brand.sh.
if [[ -f $here/brand.sh ]]; then
  # shellcheck source=../../tool/lib/brand.sh
  . "$here/brand.sh"
else
  # shellcheck source=../../tool/lib/brand.sh
  . "$here/../../tool/lib/brand.sh"
fi
name=$IDENTITY_NAME bus=$IDENTITY_RDNS uuid=$IDENTITY_GNOME_UUID
data=${XDG_DATA_HOME:-$HOME/.local/share}
conf=${XDG_CONFIG_HOME:-$HOME/.config}
bin=$HOME/.local/bin/$name
kit=$data/$name
unset_before=$kit/shell-lists-not-set-before-install
unit=$conf/systemd/user/$name.service
activation=$data/dbus-1/services/$bus.service
ext=$data/gnome-shell/extensions/$uuid
# The daemon's own folders (crates/inkwire/src/linux/paths.rs, the SSoT: config.toml [seat] name, default the identity's).
runtime=(".cache/$name" ".local/state/$name")
# The person's settings and sign-in (paths.rs): kept by --uninstall, removed by --purge.
personal=(".config/$name" ".config/$name-stt" ".local/share/$name")

say() { printf '%s\n' "$*"; }
die() { printf 'install.sh: %s\n' "$*" >&2; exit "${2:-1}"; }
changed=0 relogin=0

# put SRC DEST MODE: copy only when the bytes differ, atomically (a running program keeps its old file).
put() {
  if cmp -s "$1" "$2"; then return 1; fi
  mkdir -p "$(dirname "$2")"
  install -m "$3" "$1" "$2.new.$$"
  mv -f "$2.new.$$" "$2"
  changed=1
}
# write DEST MODE <<< CONTENT
write() {
  local tmp
  tmp=$(mktemp)
  cat >"$tmp"
  if put "$tmp" "$1" "$2"; then rm -f "$tmp"; return 0; fi
  rm -f "$tmp"
  return 1
}

# GVariant string list <-> lines (gsettings prints ['a', 'b'] or @as []).
strv_lines() { sed -e 's/^@as //' -e 's/^\[//' -e 's/\]$//' | tr ',' '\n' | sed -e "s/^ *'//" -e "s/' *$//" | grep -v '^$' || true; }
lines_strv() { local out="" l; while IFS= read -r l; do [[ -n $l ]] && out+="${out:+, }'$l'"; done; printf '[%s]' "$out"; }
list_has() { gsettings get org.gnome.shell "$1" | strv_lines | grep -qxF "$uuid"; }
list_add() {
  list_has "$1" && return 0
  gsettings set org.gnome.shell "$1" "$({ gsettings get org.gnome.shell "$1" | strv_lines; echo "$uuid"; } | lines_strv)"
  changed=1
}
# Whether the person has never set the list (gsettings cannot tell that from a list set to its default). Without an
# answer it counts as set, so it is left alone.
list_unset() {
  [[ $(gjs -c "const Gio = imports.gi.Gio; print(new Gio.Settings({schema_id: 'org.gnome.shell'}).get_user_value('$1') === null)" 2>/dev/null) == true ]]
}
# At the first install, before the lists are touched: which of them were not set.
record_unset() {
  local key
  [[ ! -e $unset_before ]] && ! list_has enabled-extensions && ! list_has disabled-extensions || return 0
  for key in enabled-extensions disabled-extensions; do if list_unset "$key"; then echo "$key"; fi; done >"$unset_before.new.$$"
  mv -f "$unset_before.new.$$" "$unset_before"
}
# Take the uuid out. A list that is empty then, and was not set before the install, is reset, so no key we made stays;
# also when the uuid is out already: a running Shell takes it out itself as it disables the extension, and leaves an
# empty list. Any other list keeps what the person put in it, an empty one they set included.
list_remove() {
  local now had=1
  list_has "$1" || had=0
  now=$(gsettings get org.gnome.shell "$1" | strv_lines | { grep -vxF "$uuid" || true; } | lines_strv)
  if [[ $now == '[]' ]] && grep -qxF "$1" "$unset_before" 2>/dev/null; then
    gsettings reset org.gnome.shell "$1"
  elif ((had)); then
    gsettings set org.gnome.shell "$1" "$now"
  fi
  ((had == 0)) || say "removed $uuid from org.gnome.shell $1"
}

bus_reload() { busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig >/dev/null 2>&1 || true; }
shell_major() { gnome-shell --version 2>/dev/null | sed -n 's/^GNOME Shell \([0-9]*\).*/\1/p'; }
# The running Shell's state for the extension (ACTIVE, INACTIVE, ERROR, ...); empty when no Shell answers.
ext_state() { local info; info=$(gnome-extensions info "$uuid" 2>/dev/null) || return 0; sed -n 's/^ *State: *//p' <<<"$info"; }

uninstall() {
  local purge=${1:-}
  # The sign-in first, while the program that knows every place it is kept is still here.
  if [[ $purge == --purge && -x $bin ]]; then
    if "$bin" gpt-dictate logout >/dev/null; then
      say "removed the ChatGPT sign-in"
    else
      say "warning: the sign-in could not be removed (keyring locked?); see: $bin gpt-dictate status" >&2
    fi
  fi
  if [[ -n $(ext_state) ]] && gnome-extensions disable "$uuid" 2>/dev/null; then say "disabled the extension in the running Shell"; fi
  list_remove enabled-extensions
  list_remove disabled-extensions
  if [[ -d $ext/schemas ]]; then
    gsettings --schemadir "$ext/schemas" reset-recursively "org.gnome.shell.extensions.$name" 2>/dev/null || true
  fi
  [[ -e $ext ]] && rm -rf "$ext" && say "removed $ext"
  if systemctl --user cat "$name.service" >/dev/null 2>&1; then
    systemctl --user stop "$name.service" 2>/dev/null || true
  fi
  [[ -e $unit ]] && rm -f "$unit" && say "removed $unit"
  systemctl --user daemon-reload
  systemctl --user reset-failed "$name.service" 2>/dev/null || true
  [[ -e $activation ]] && rm -f "$activation" && bus_reload && say "removed $activation"
  [[ -e $bin ]] && rm -f "$bin" && say "removed $bin"
  [[ -e $kit ]] && rm -rf "$kit" && say "removed $kit"
  local d
  for d in "${runtime[@]}"; do [[ -e $HOME/$d ]] && rm -rf "${HOME:?}/$d" && say "removed ~/$d"; done
  [[ -n ${XDG_RUNTIME_DIR:-} && -e $XDG_RUNTIME_DIR/$name ]] && rm -rf "${XDG_RUNTIME_DIR:?}/$name"
  for d in "${personal[@]}"; do
    [[ -e $HOME/$d ]] || continue
    if [[ $purge == --purge ]]; then rm -rf "${HOME:?}/$d" && say "removed ~/$d"; else say "kept ~/$d (your settings or sign-in; --purge removes it)"; fi
  done
  # Parents we created, when nothing else is in them.
  rmdir "$data/dbus-1/services" "$data/dbus-1" "$conf/systemd/user" "$conf/systemd" 2>/dev/null || true
  [[ $purge == --purge ]] || say "kept the ChatGPT sign-in (--purge removes it)"
  say "uninstalled"
}

case "${1:-}" in
  --uninstall)
    case "${2:-}" in "" | --purge) uninstall "${2:-}"; exit 0 ;; *) die "usage: install.sh [--uninstall [--purge]]" 64 ;; esac
    ;;
  "") ;;
  *) die "usage: install.sh [--uninstall [--purge]]" 64 ;;
esac

# ── Install ───────────────────────────────────────────────────────────────────────────────────
[[ $(id -u) -ne 0 ]] || die "run it as yourself, not root: everything goes in your home" 64
systemctl --user show-environment >/dev/null 2>&1 || die "no systemd user manager answers (log in to the desktop first)" 69
[[ -x $here/$name && -d $here/$uuid ]] || die "this folder is not a bundle: $here/$name and $here/$uuid are needed (made by linux/gnome/pack.sh)" 64
if [[ -f $here/SHA256SUMS ]]; then
  (cd "$here" && sha256sum --quiet -c SHA256SUMS) || die "the bundle does not match its SHA256SUMS: nothing changed"
fi
major=$(shell_major)
wanted=$(grep -o '"shell-version": *\[[^]]*\]' "$here/$uuid/metadata.json" | grep -o '"[0-9]*"' | tr -d '"' | tr '\n' ' ')
[[ " $wanted" == *" $major "* ]] || die "GNOME Shell '$major' here (gnome-shell --version); this extension is written for ${wanted% }" 69
"$here/$name" --selftest >/dev/null || die "the program's self-test failed on this computer: nothing changed"
ver=$("$here/$name" version)

if put "$here/$name" "$bin" 755; then say "installed $bin ($ver)"; else say "unchanged $bin ($ver)"; fi
for f in install.sh verify.sh brand.sh; do
  src=$here/$f
  [[ $f == brand.sh && ! -f $src ]] && src=$here/../../tool/lib/brand.sh
  put "$src" "$kit/$f" 755 || true
done

if write "$unit" 644 <<EOF
# Written by $kit/install.sh: the daemon of $BRAND_DISPLAY_NAME's GNOME Shell extension ($uuid).
# Started by D-Bus activation ($activation) on the extension's first call; stopped at log out.
[Unit]
Description=$BRAND_DISPLAY_NAME dictation daemon for GNOME Shell
Documentation=$BRAND_HOMEPAGE
PartOf=graphical-session.target
After=graphical-session.target pipewire.service wireplumber.service

[Service]
Type=dbus
BusName=$bus
ExecStart=%h/.local/bin/$name --pill --gnome
Restart=on-failure
RestartSec=2s
EOF
then
  systemctl --user daemon-reload
  say "installed $unit"
else
  say "unchanged $unit"
fi

if write "$activation" 644 <<EOF
[D-BUS Service]
Name=$bus
Exec=$bin --pill --gnome
SystemdService=$name.service
EOF
then
  bus_reload
  say "installed $activation"
else
  say "unchanged $activation"
fi

# The extension: replaced as a whole only when any file differs (a half-copied folder never loads).
if diff -rq "$here/$uuid" "$ext" >/dev/null 2>&1; then
  say "unchanged $ext"
else
  mkdir -p "$(dirname "$ext")"
  rm -rf "$ext.new.$$"
  cp -R "$here/$uuid" "$ext.new.$$"
  rm -rf "$ext"
  mv "$ext.new.$$" "$ext"
  changed=1 relogin=1
  say "installed $ext"
fi
record_unset
list_add enabled-extensions
list_remove disabled-extensions
[[ $(gsettings get org.gnome.shell disable-user-extensions) == false ]] || say "warning: org.gnome.shell disable-user-extensions is true: no user extension runs until it is false" >&2

# A program or unit that changed while the daemon runs: restart it (a dictation in flight is lost, as at log out).
if ((changed)) && systemctl --user is-active --quiet "$name.service"; then
  systemctl --user restart "$name.service" && say "restarted the running daemon"
fi
state=$(ext_state)
if ((relogin)) || [[ $state != ACTIVE ]]; then
  say "next: log out and log back in once, so GNOME Shell loads the extension (gnome-extensions info: '$state')"
else
  say "the extension is running (ACTIVE)"
fi
((changed)) || say "nothing to do: already installed"
say "check it: $kit/verify.sh install"

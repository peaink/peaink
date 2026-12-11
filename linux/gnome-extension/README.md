# The GNOME Shell extension

The thin part of the dictation app for GNOME on Wayland: the hotkey, the top-bar pill and the paste, talking to the Rust daemon (`dictation --pill --gnome`, `crates/inkwire/src/linux/`) over `com.vanjobber.dictation1`.

Its identifiers are brand.toml's `[identity]`, never installed under any other name, so nothing migrates: the extension `dictation@vanjobber.com`, the schema `org.gnome.shell.extensions.dictation`, the daemon's bus name `com.vanjobber.dictation` at `/com/vanjobber/dictation`, interface `com.vanjobber.dictation1`.

**First run, 2026-11-30, in a GNOME test machine** (GNOME Shell 50.1 with a laptop's packages): ACTIVE with no error, started by D-Bus activation at login, the paste with Ctrl+V and Ctrl+Shift+V, the clipboard put back. One fix came out of it: mutter 50.1 matches an accelerator's keysym at the key's first level only, so the Copilot key (Shift+Super+F23, XF86TouchpadOff at level 1 and XF86Assistant at level 2 in xkb-data 2.46) is caught by `<Shift><Super>XF86TouchpadOff`, which is now first in `dictate`; the schema's comment has the measurement.

**Install** with the bundle, never by copying this folder: `../gnome/pack.sh` makes it (the program, this extension as `gnome-extensions install` leaves it, with its schema compiled, `install.sh`, `verify.sh`), and the guide is `install.sh`, one log out and in, `dictation gpt-dictate login`, and `verify.sh` after each step ([`../gnome/`](../gnome/)).

<!-- PII-SCAN-OK: dictation@vanjobber.com is the GNOME extension uuid (brand.toml [identity] gnome_uuid), not a mailbox. -->

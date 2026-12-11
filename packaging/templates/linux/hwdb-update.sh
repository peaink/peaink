#!/bin/sh
# {{name}}: the .deb's and .rpm's install and remove script (rendered by release/channels.ts; nfpm runs it as both).
# Rebuilds the udev hwdb so the device profiles' remap (/usr/lib/udev/hwdb.d/70-{{slug}}-devices.hwdb, generated
# from the public catalog by release/device-hwdb.ts) takes effect on install and is gone after removal, then has udev
# reload it and apply it again to the input devices already plugged in. Only input devices are touched. A machine with no udev
# (a container, a chroot build) has nothing to rebuild: the package still installs, and the remap applies at the next
# boot where udev runs. The hwdb file itself is the package's, so the package manager adds and removes it.
set -eu
if command -v systemd-hwdb >/dev/null 2>&1; then
  # A failed rebuild must not fail the package's install or removal (the app works without the remap; the
  # button then does what it did before): reported, never fatal.
  systemd-hwdb update || echo "{{id_name}}: systemd-hwdb update failed; the device remap applies after the next boot" >&2
elif command -v udevadm >/dev/null 2>&1; then
  udevadm hwdb --update || echo "{{id_name}}: udevadm hwdb --update failed; the device remap applies after the next boot" >&2
fi
if command -v udevadm >/dev/null 2>&1 && [ -d /run/udev ]; then
  # The running udevd keeps the hwdb it loaded at its start: without the reload, a new or replugged device still gets
  # the old map (measured 2026-12-11, systemd 259, linux/test/hwdb-remap-vm.sh).
  udevadm control --reload || echo "{{id_name}}: udevadm control --reload failed; the device remap applies after the next boot" >&2
  udevadm trigger --subsystem-match=input --action=change || echo "{{id_name}}: udevadm trigger failed; replug the device" >&2
fi
exit 0

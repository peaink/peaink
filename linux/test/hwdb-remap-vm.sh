#!/usr/bin/env bash
# hwdb-remap-vm.sh -- proves the Linux packages' device-profile remap (item 474) in a throwaway VM: the hwdb file
# release/device-hwdb.ts generates from examples/devices.toml, installed and removed by the packages' rendered
# hwdb-update.sh, turns a 2CA3:4011 device's Consumer Volume Increment into KEY_PROG1 and leaves every other device's
# Volume Up alone (linux/test/hwdb-remap/guest.ts says how, and why uhid rather than uinput).
#
#   bash linux/test/hwdb-remap-vm.sh [--keep]
#
# The VM: Ubuntu 26.04 arm64's cloud image (pinned by date and SHA-256, cached in ~/.cache/dictation-hwdb-vm/), booted
# by QEMU with Apple's hypervisor on a copy-on-write overlay that is deleted afterwards (--keep keeps the run folder),
# 1 GB of memory, no display; cloud-init writes the three files, installs the pinned bun, runs the test and powers the
# machine off. Not the shared OrbStack machine: its kernel has no uhid, and the remap needs a real HID driver. Nothing
# on this Mac is touched but the cache and a temporary folder. Needs qemu (brew install qemu), curl, hdiutil, bun.
#
# Exit 0 every check passed; 1 a check failed (the HWDB-TEST lines say which); 2 the VM did not finish (its console
# log is printed); 64 a bad argument.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ws="$(cd "$here/../.." && pwd -P)"
keep=0
for a in "$@"; do
  case "$a" in
    --keep) keep=1 ;;
    *) echo "hwdb-remap-vm.sh: unknown argument $a" >&2; exit 64 ;;
  esac
done
IMAGE_DATE=20261129
IMAGE_URL="https://cloud-images.ubuntu.com/resolute/$IMAGE_DATE/resolute-server-cloudimg-arm64.img"
IMAGE_SHA256=acb311a9343b123eab094ffd2bc21ba29dea96a39d40f24f0aff3feef1492a89
BUN_VERSION=1.4.5
BUN_SHA256=18656a3bf0ea5641f5796ae4213b75255579a70a0fded2f337933785568cdf84 # bun-linux-aarch64.zip, from bun's SHASUMS256.txt
FIRMWARE="$(brew --prefix qemu 2>/dev/null || echo /opt/homebrew)/share/qemu/edk2-aarch64-code.fd"
LIMIT_S=900
for t in qemu-system-aarch64 qemu-img curl hdiutil bun; do command -v "$t" >/dev/null || { echo "hwdb-remap-vm.sh: needs $t" >&2; exit 64; }; done
[ -f "$FIRMWARE" ] || { echo "hwdb-remap-vm.sh: no UEFI firmware at $FIRMWARE" >&2; exit 64; }

cache="$HOME/.cache/dictation-hwdb-vm/$IMAGE_DATE"
mkdir -p "$cache"
base="$cache/base.img"
if [ ! -f "$base" ] || [ "$(shasum -a 256 "$base" | cut -d' ' -f1)" != "$IMAGE_SHA256" ]; then
  echo "hwdb-remap-vm.sh: downloading the cloud image ($IMAGE_DATE) into $cache" >&2
  curl -fL --retry 3 -o "$base.part" "$IMAGE_URL"
  [ "$(shasum -a 256 "$base.part" | cut -d' ' -f1)" = "$IMAGE_SHA256" ] || { rm -f "$base.part"; echo "hwdb-remap-vm.sh: the image's SHA-256 is wrong" >&2; exit 2; }
  mv "$base.part" "$base"
fi

run=$(mktemp -d "${TMPDIR:-/tmp}/hwdb-remap-vm.XXXXXX")
qemu_pid=""
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
  if [ -n "$qemu_pid" ] && kill -0 "$qemu_pid" 2>/dev/null; then kill -KILL "$qemu_pid" 2>/dev/null || true; fi
  if [ "$keep" = 1 ]; then echo "hwdb-remap-vm.sh: kept $run" >&2; else rm -rf "$run"; fi
}
trap cleanup EXIT

# The files under test: the hwdb file from the catalog, the packages' script as the release renders it.
bun "$ws/release/device-hwdb.ts" --out "$run/devices.hwdb"
bun "$ws/release/channels.ts" render --version 0.0.0 --date 2026-01-01 --channel deb-rpm --out "$run/r" >/dev/null
cp "$run/r/deb-rpm/linux/hwdb-update.sh" "$run/hwdb-update.sh"

b64() { base64 < "$1" | tr -d '\n'; }
mkdir -p "$run/seed"
printf 'instance-id: hwdb-remap-%s\nlocal-hostname: hwdb-remap\n' "$$" > "$run/seed/meta-data"
cat > "$run/seed/user-data" <<EOF
#cloud-config
write_files:
  - path: /opt/hwdb-remap/guest.ts
    encoding: b64
    content: $(b64 "$here/hwdb-remap/guest.ts")
  - path: /opt/hwdb-remap/devices.hwdb
    encoding: b64
    content: $(b64 "$run/devices.hwdb")
  - path: /opt/hwdb-remap/hwdb-update.sh
    encoding: b64
    content: $(b64 "$run/hwdb-update.sh")
runcmd:
  - [bash, -c, "set -o pipefail; { cd /opt/hwdb-remap && curl -fsSL -o bun.zip https://github.com/oven-sh/bun/releases/download/bun-v$BUN_VERSION/bun-linux-aarch64.zip && echo '$BUN_SHA256  bun.zip' | sha256sum -c --quiet && python3 -I -m zipfile -e bun.zip . && chmod 0755 bun-linux-aarch64/bun && (modprobe uhid || (apt-get update -qq && apt-get install -y -qq linux-modules-extra-\$(uname -r) && modprobe uhid)) && HWDB_DIAG=${HWDB_DIAG:-} ./bun-linux-aarch64/bun guest.ts devices.hwdb hwdb-update.sh; echo HWDB-TEST EXIT \$?; } 2>&1 | tee /dev/ttyAMA0; poweroff"]
EOF
hdiutil makehybrid -quiet -iso -joliet -default-volume-name cidata -o "$run/seed.iso" "$run/seed"
qemu-img create -q -f qcow2 -b "$base" -F qcow2 "$run/disk.qcow2" 8G

echo "hwdb-remap-vm.sh: booting (console log $run/console.log)" >&2
qemu-system-aarch64 -machine virt,accel=hvf -cpu host -m 1024 -smp 2 -bios "$FIRMWARE" \
  -drive if=virtio,file="$run/disk.qcow2",format=qcow2 \
  -drive if=virtio,file="$run/seed.iso",format=raw,readonly=on \
  -netdev user,id=n0 -device virtio-net-pci,netdev=n0 \
  -display none -serial file:"$run/console.log" -monitor none -no-reboot &
qemu_pid=$!
waited=0
while kill -0 "$qemu_pid" 2>/dev/null && [ "$waited" -lt "$LIMIT_S" ]; do
  sleep 5
  waited=$((waited + 5))
done
if kill -0 "$qemu_pid" 2>/dev/null; then
  kill -KILL "$qemu_pid" 2>/dev/null || true
  echo "hwdb-remap-vm.sh: the VM did not power off within ${LIMIT_S}s" >&2
fi
wait "$qemu_pid" 2>/dev/null || true
qemu_pid=""

console=$(tr -d '\r' < "$run/console.log")
results=$(grep -a '^HWDB-TEST\|^HWDB-DIAG' <<<"$console" || true)
printf '%s\n' "$results"
if [[ $results != *"HWDB-TEST DONE"* ]]; then
  echo "hwdb-remap-vm.sh: the test never finished; the console's last lines:" >&2
  tail -40 <<<"$console" >&2
  exit 2
fi
if [[ $'\n'$results$'\n' == *$'\nHWDB-TEST DONE failed=0\n'* ]]; then
  echo "hwdb-remap-vm.sh: PASS" >&2
  exit 0
fi
echo "hwdb-remap-vm.sh: FAIL" >&2
exit 1

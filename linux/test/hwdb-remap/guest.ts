#!/usr/bin/env bun
/**
 * guest.ts: inside a throwaway Linux VM, as root, proves the Linux packages' device-profile remap (item 474) on the
 * kernel's real HID path. Run by hwdb-remap-vm.sh's cloud-init; never on a person's machine (it installs and removes a
 * file under /usr/lib/udev/hwdb.d and creates virtual HID devices).
 *
 * Why uhid and not uinput: the hwdb remap rewrites one HID device's scan-code table (EVIOCSKEYCODE, applied by udev's
 * keyboard builtin), and only a HID driver has such a table. A uinput device sends key codes directly, so no hwdb line
 * can change what it sends. A uhid device is a real HID device to the kernel: hid-generic binds it, hid-input reports
 * the usage page<<16|usage as the scan code (MSC_SCAN) and maps it to a key, exactly as for the USB receiver.
 *
 *   bun guest.ts HWDB_FILE UPDATE_SCRIPT
 *
 * HWDB_FILE is release/device-hwdb.ts's output, UPDATE_SCRIPT the packages' rendered hwdb-update.sh. Checks:
 *   1. with the hwdb installed (and the package script run), a device 2CA3:4011 sending Consumer Volume Increment
 *      arrives as KEY_PROG1;
 *   2. another device (1234:5678) with the same descriptor and report still arrives as KEY_VOLUMEUP;
 *   3. after the file is removed (and the script run again), 2CA3:4011 arrives as KEY_VOLUMEUP again.
 * Prints one `HWDB-TEST PASS|FAIL <check> ...` line per check and exits 0 only when all pass.
 */
import { closeSync, constants, copyFileSync, existsSync, openSync, readdirSync, readFileSync, readSync, rmSync, writeSync } from "node:fs";

const KEY_VOLUMEUP = 115;
const KEY_PROG1 = 148;
const HWDB_DST = "/usr/lib/udev/hwdb.d/70-hwdb-remap-test-devices.hwdb";

// struct uhid_event (include/uapi/linux/uhid.h): u32 type, then the largest request, uhid_create2_req (4,372 bytes).
const EVENT_SIZE = 4 + 128 + 64 + 64 + 2 + 2 + 4 + 4 + 4 + 4 + 4096;
const UHID_DESTROY = 1;
const UHID_CREATE2 = 11;
const UHID_INPUT2 = 12;
const BUS_USB = 0x03;

// One Consumer Control collection, report 6 (as the receiver's), Volume Increment and Decrement as two bits.
const DESCRIPTOR = Uint8Array.from([
  0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x06, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x02, 0x09, 0xe9, 0x09, 0xea,
  0x81, 0x02, 0x95, 0x06, 0x81, 0x03, 0xc0,
]);

function sh(cmd: string[]): string {
  const r = Bun.spawnSync(cmd, { stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(`${cmd.join(" ")} exited ${r.exitCode}: ${r.stderr.toString()}`);
  return r.stdout.toString();
}

class Uhid {
  fd: number;
  constructor(readonly vendor: number, readonly product: number) {
    this.fd = openSync("/dev/uhid", constants.O_RDWR);
    const ev = Buffer.alloc(EVENT_SIZE);
    ev.writeUInt32LE(UHID_CREATE2, 0);
    ev.write(`hwdb-remap-test ${vendor.toString(16)}:${product.toString(16)}`, 4);
    let o = 4 + 128 + 64 + 64;
    ev.writeUInt16LE(DESCRIPTOR.length, o);
    ev.writeUInt16LE(BUS_USB, o + 2);
    ev.writeUInt32LE(vendor, o + 4);
    ev.writeUInt32LE(product, o + 8);
    o += 20;
    Buffer.from(DESCRIPTOR).copy(ev, o);
    writeSync(this.fd, ev);
  }
  report(bits: number) {
    const ev = Buffer.alloc(EVENT_SIZE);
    ev.writeUInt32LE(UHID_INPUT2, 0);
    ev.writeUInt16LE(2, 4);
    ev[6] = 0x06;
    ev[7] = bits;
    writeSync(this.fd, ev);
  }
  close() {
    const ev = Buffer.alloc(EVENT_SIZE);
    ev.writeUInt32LE(UHID_DESTROY, 0);
    writeSync(this.fd, ev);
    closeSync(this.fd);
  }
}

/** The event node of the input device with these ids (sysfs), waiting up to 5 s for it to appear. */
function eventNode(vendor: number, product: number): string {
  const want = [vendor, product].map((n) => n.toString(16).padStart(4, "0"));
  for (let i = 0; i < 100; i++) {
    for (const e of readdirSync("/sys/class/input").filter((n) => n.startsWith("event"))) {
      const id = (f: string) => readFileSync(`/sys/class/input/${e}/device/id/${f}`, "utf8").trim();
      if (id("vendor") === want[0] && id("product") === want[1]) return `/dev/input/${e}`;
    }
    Bun.sleepSync(50);
  }
  throw new Error(`no event node for ${want.join(":")}`);
}

/** The key codes the node reports within `ms` (struct input_event on 64-bit: 16 bytes of time, u16 type, u16 code, s32 value). */
function keysFrom(fd: number, ms: number): number[] {
  const codes: number[] = [];
  const buf = Buffer.alloc(24 * 64);
  const end = Date.now() + ms;
  while (Date.now() < end) {
    let n = 0;
    try {
      n = readSync(fd, buf, 0, buf.length, null);
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== "EAGAIN") throw e;
    }
    for (let o = 0; o + 24 <= n; o += 24) if (buf.readUInt16LE(o + 16) === 1 && buf.readInt32LE(o + 20) === 1) codes.push(buf.readUInt16LE(o + 18));
    if (n === 0) Bun.sleepSync(10);
  }
  return codes;
}

/** What udev saw for the node (HWDB_DIAG=1): the parent's modalias, the hwdb's answer for it, the hwdb files. */
function diag(node: string) {
  const ev = node.replace("/dev/input/", "");
  const run = (cmd: string[]) => {
    const r = Bun.spawnSync(cmd, { stdout: "pipe", stderr: "pipe" });
    return `${r.stdout}${r.stderr}`.trim().replaceAll("\n", " | ");
  };
  const modalias = readFileSync(`/sys/class/input/${ev}/device/modalias`, "utf8").trim();
  console.log(`HWDB-DIAG ${node} modalias=${modalias}`);
  console.log(`HWDB-DIAG query: ${run(["systemd-hwdb", "query", `evdev:${modalias}`])}`);
  console.log(`HWDB-DIAG files: ${run(["sh", "-c", "ls -l /etc/udev/hwdb.bin /usr/lib/udev/hwdb.bin /etc/systemd/hwdb/hwdb.bin /usr/lib/systemd/hwdb/hwdb.bin /usr/lib/udev/hwdb.d/70-* 2>&1"])}`);
  console.log(`HWDB-DIAG props: ${run(["udevadm", "info", "--query=property", `--name=${node}`])}`);
  console.log(`HWDB-DIAG builtin: ${run(["udevadm", "test-builtin", "keyboard", `/sys/class/input/${ev}`])}`);
  console.log(`HWDB-DIAG rules: ${run(["sh", "-c", "grep -n 'evdev\\|keyboard' /usr/lib/udev/rules.d/60-evdev.rules"])}`);
}

/** One press of the virtual device's Volume Increment; the key codes its event node reported. */
function press(vendor: number, product: number): { codes: number[]; props: string } {
  const dev = new Uhid(vendor, product);
  try {
    const node = eventNode(vendor, product);
    sh(["udevadm", "settle", "--timeout=10"]); // the keyboard builtin has applied the hwdb to the new node
    const props = sh(["udevadm", "info", "--query=property", `--name=${node}`]);
    if (process.env.HWDB_DIAG) diag(node);
    const fd = openSync(node, constants.O_RDONLY | constants.O_NONBLOCK);
    try {
      dev.report(0x01);
      dev.report(0x00);
      return { codes: keysFrom(fd, 500), props };
    } finally {
      closeSync(fd);
    }
  } finally {
    dev.close();
  }
}

const [hwdbFile, updateScript] = process.argv.slice(2);
if (!hwdbFile || !updateScript) {
  console.error("usage: bun guest.ts HWDB_FILE UPDATE_SCRIPT");
  process.exit(64);
}
if (!existsSync("/dev/uhid")) sh(["modprobe", "uhid"]);
let failed = 0;
const check = (name: string, ok: boolean, detail: string) => {
  console.log(`HWDB-TEST ${ok ? "PASS" : "FAIL"} ${name} ${detail}`);
  if (!ok) failed++;
};

copyFileSync(hwdbFile, HWDB_DST);
sh(["sh", updateScript]);
const dji = press(0x2ca3, 0x4011);
check("receiver-remapped", dji.codes.length === 1 && dji.codes[0] === KEY_PROG1, `codes=${JSON.stringify(dji.codes)} (want [${KEY_PROG1}] KEY_PROG1); udev ${dji.props.match(/KEYBOARD_KEY_\S+/)?.[0] ?? "no KEYBOARD_KEY property"}`);
const other = press(0x1234, 0x5678);
check("other-device-untouched", other.codes.length === 1 && other.codes[0] === KEY_VOLUMEUP, `codes=${JSON.stringify(other.codes)} (want [${KEY_VOLUMEUP}] KEY_VOLUMEUP); udev ${other.props.match(/KEYBOARD_KEY_\S+/)?.[0] ?? "no KEYBOARD_KEY property"}`);
rmSync(HWDB_DST);
sh(["sh", updateScript]);
const after = press(0x2ca3, 0x4011);
check("removed-restores-volume-up", after.codes.length === 1 && after.codes[0] === KEY_VOLUMEUP, `codes=${JSON.stringify(after.codes)} (want [${KEY_VOLUMEUP}])`);
console.log(`HWDB-TEST DONE failed=${failed}`);
process.exit(failed ? 1 : 0);

// The Linux packages' hwdb file from the device catalog (release/device-hwdb.ts).
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { DEFAULT_CATALOG, hwdb, profiles } from "./device-hwdb.ts";

test("the catalog's DJI row, off by default, still remaps only that receiver's Volume Up to prog1", () => {
  expect(readFileSync(DEFAULT_CATALOG, "utf8")).toMatch(/\nenabled = false\b/);
  const r = profiles(readFileSync(DEFAULT_CATALOG, "utf8"));
  if (!r.ok) throw new Error(r.errors.join("; "));
  const text = hwdb(r.profiles);
  expect(text).toContain("\nevdev:input:b0003v2CA3p4011*\n KEYBOARD_KEY_c00e9=prog1\n");
  // One match per device and nothing that matches every device.
  expect(text.split("\n").filter((l) => l.startsWith("evdev:"))).toEqual(["evdev:input:b0003v2CA3p4011*"]);
});

test("a profile with no linux_key gets no line, an off one still does; two buttons of one device share its match", () => {
  const cat = `schema = 1
[[device]]
id = "a"
vendor = 1
product = 2
page = 0x0C
usage = 0xE9
gesture = "press"
action = "toggle"
linux_key = "prog1"
[[device]]
id = "b"
vendor = 1
product = 2
page = 0x0C
usage = 0xEA
gesture = "press"
action = "cancel"
linux_key = "prog2"
[[device]]
id = "off"
vendor = 3
product = 4
page = 12
usage = 205
gesture = "press"
action = "toggle"
linux_key = "prog3"
enabled = false
[[device]]
id = "mac-only"
vendor = 5
product = 6
page = 12
usage = 205
gesture = "press"
action = "toggle"
`;
  const r = profiles(cat);
  if (!r.ok) throw new Error(r.errors.join("; "));
  expect(hwdb(r.profiles)).toEndWith("\n# a, b\nevdev:input:b0003v0001p0002*\n KEYBOARD_KEY_c00e9=prog1\n KEYBOARD_KEY_c00ea=prog2\n\n# off\nevdev:input:b0003v0003p0004*\n KEYBOARD_KEY_c00cd=prog3\n");
});

test("a catalog with a shared or unknown spare key, or an id out of range, is refused", () => {
  const row = (id: string, key: string, vendor = 1) => `[[device]]\nid = "${id}"\nvendor = ${vendor}\nproduct = 2\npage = 12\nusage = 233\ngesture = "press"\naction = "toggle"\nlinux_key = "${key}"\n`;
  const r = profiles(`schema = 1\n${row("a", "prog1")}${row("b", "prog1")}${row("c", "volumeup")}${row("d", "prog2", 70000)}`);
  expect(r.ok).toBe(false);
  if (r.ok) return;
  expect(r.errors.join("\n")).toContain("b: linux_key prog1 is already another profile's");
  expect(r.errors.join("\n")).toContain("c: linux_key volumeup is not one of");
  expect(r.errors.join("\n")).toContain("d: vendor must be whole numbers from 0 to 65535");
});

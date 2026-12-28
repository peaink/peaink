// The GNOME extension's paste (linux/gnome-extension/…/extension.js `_deliver`) puts the person's clipboard back, and a
// copy another program makes while it saves is kept (2026-12-27: it was overwritten, and the older text put back).
// The shipped file itself runs here: its imports are replaced by stand-ins, its clipboard by one whose reads answer
// later, as St.Clipboard's do. In the real Shell: linux/test/gnome-e2e.sh.
import { expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";

// The extension's folder is its id (brand.toml's), the one name there with an "@".
const kit = new URL("../gnome-extension/", import.meta.url);
const [id] = readdirSync(kit).filter((n) => n.includes("@"));
const src = readFileSync(new URL(`${id}/extension.js`, kit), "utf8")
  .replace(/^import .*;$/gm, "")
  .replace("export default class", "return class");

type Copy = { during: number | "paste"; text: string; type?: number };
/** One delivery of "the dictation" over `start`; `copies` are other programs' copies, made while read number `during` waits, or right after the paste. */
async function deliver(start: string | null, copies: Copy[] = []) {
  const held: (string | null)[] = [start, "old selection"]; // CLIPBOARD, PRIMARY
  const listeners: ((s: unknown, type: number) => void)[] = [];
  const own = (type: number, text: string) => {
    held[type] = text;
    for (const l of listeners) l(null, type);
  };
  let reads = 0;
  const clipboard = {
    get_text(type: number, cb: (c: unknown, t: string | null) => void) {
      const n = ++reads;
      const was = held[type] ?? null; // what the owner hands over: the text as it was when asked
      for (const c of copies.filter((c) => c.during === n)) own(c.type ?? 0, c.text);
      queueMicrotask(() => cb(null, was));
    },
    set_text: own,
  };
  const pasted: (string | null)[] = [];
  const selection = { connect: (_s: string, f: (s: unknown, type: number) => void) => listeners.push(f), disconnect() {} };
  const g = { display: { focus_window: null, get_selection: () => selection } };
  const Ext = new Function("GLib", "Gio", "St", "Clutter", "Meta", "Shell", "Main", "PanelMenu", "Extension", "global", src)(
    {}, { DBusProxy: { makeProxyWrapper: () => class {} } }, { Clipboard: { get_default: () => clipboard }, ClipboardType: { CLIPBOARD: 0, PRIMARY: 1 } },
    {}, { SelectionType: { SELECTION_PRIMARY: 1, SELECTION_CLIPBOARD: 0 } }, {}, {}, {}, class {}, g,
  );
  const e = new Ext();
  e._settings = { get_strv: () => [] };
  e._later = (_ms: number, fn: () => void) => queueMicrotask(fn);
  e._press = () => {
    pasted.push(held[0] ?? null);
    for (const c of copies.filter((c) => c.during === "paste")) own(c.type ?? 0, c.text);
  };
  e._watchClipboard?.();
  const ok = await new Promise((done) => {
    e._proxy = { DeliveredRemote: (_job: number, ok: boolean) => done(ok) };
    e._deliver(1, "the dictation");
  });
  return { ok, pasted, clipboard: held[0] };
}

test("the person's text comes back", async () => {
  expect(await deliver("before")).toEqual({ ok: true, pasted: ["the dictation"], clipboard: "before" });
});
test("a copy made while the clipboard is saved comes back, not the older text", async () => {
  expect(await deliver("before", [{ during: 1, text: "newer" }])).toEqual({ ok: true, pasted: ["the dictation"], clipboard: "newer" });
});
test("a copy made after the paste stays", async () => {
  expect(await deliver("before", [{ during: "paste", text: "newer" }])).toEqual({ ok: true, pasted: ["the dictation"], clipboard: "newer" });
});
test("a program that copies at every save cannot hold the paste up", async () => {
  const copies = Array.from({ length: 40 }, (_, i) => ({ during: i + 1, text: `copy ${i + 1}` }));
  expect((await deliver("before", copies)).pasted).toEqual(["the dictation"]);
});

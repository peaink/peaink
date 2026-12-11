// release/requirement.ts against Apple's own compiler: the same bytes as `csreq -b` (macOS only), and a fixed golden.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { compile, text } from "./requirement";

const ID = "com.vanjobber.dictation";
const H = "0123456789abcdef0123456789abcdef01234567";
// csreq -r '=identifier "com.vanjobber.dictation" and certificate leaf = H"0123…4567"' -b (macOS 26, 2026-12-01)
const GOLDEN = [
  "fade0c00", "00000050", "00000001", // a Requirement blob, 80 bytes, expression form
  "00000006", "00000002", "00000017", "636f6d2e76616e6a6f626265722e646963746174696f6e00", // and, identifier, 23 bytes + pad
  "00000004", "00000000", "00000014", "0123456789abcdef0123456789abcdef01234567", // anchor hash, leaf, 20 bytes
].join("");

describe("the designated requirement", () => {
  test("matches the bytes csreq wrote", () => expect(compile(ID, H).toString("hex")).toBe(GOLDEN));
  test.skipIf(process.platform !== "darwin")("matches csreq on this Mac, for identifiers of every padding", () => {
    for (const id of [ID, "a.b", "com.example.x1", "com.example.abcd"]) {
      const out = join(mkdtempSync(join(tmpdir(), "req-")), "r.bin");
      const r = Bun.spawnSync(["csreq", "-r", `=${text(id, H)}`, "-b", out]);
      expect(r.exitCode).toBe(0);
      expect(compile(id, H).equals(readFileSync(out))).toBe(true);
    }
  });
  test("refuses a malformed hash or identifier", () => {
    expect(() => compile(ID, "abc")).toThrow();
    expect(() => compile('x" or true', H)).toThrow();
  });
});

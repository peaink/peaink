// Tests of release/pins.sh: the real files print one Rust version three times; a pin that moves alone is refused.
import { afterAll, describe, expect, test } from "bun:test";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const ROOT = join(import.meta.dir, "..");
const FILES = ["release/pins.sh", "rust-toolchain.toml", "linux/build-static.sh", "packaging/windows/build.sh"];
const dirs: string[] = [];
afterAll(() => {
  for (const d of dirs) rmSync(d, { recursive: true, force: true });
});

function pins(root: string) {
  const p = Bun.spawnSync(["bash", join(root, "release/pins.sh")], { stdout: "pipe", stderr: "pipe" });
  return { code: p.exitCode, out: p.stdout.toString(), err: p.stderr.toString() };
}

/** A copy of the four files pins.sh reads, in their places. */
function copy(): string {
  const d = mkdtempSync(join(tmpdir(), "release-pins-"));
  dirs.push(d);
  for (const f of FILES) {
    mkdirSync(dirname(join(d, f)), { recursive: true });
    cpSync(join(ROOT, f), join(d, f));
  }
  return d;
}

function edit(d: string, f: string, from: RegExp, to: string) {
  const before = readFileSync(join(d, f), "utf8");
  const after = before.replace(from, to);
  expect(after).not.toBe(before);
  writeFileSync(join(d, f), after);
}

describe("release/pins.sh", () => {
  test("the workspace's three Rust pins are one version", () => {
    const r = pins(ROOT);
    expect(r.err).toBe("");
    expect(r.code).toBe(0);
    const v = Object.fromEntries(
      r.out
        .trim()
        .split("\n")
        .map((l) => l.split("=")),
    );
    expect(v.RUST).toMatch(/^\d+\.\d+\.\d+$/);
    expect(v.RUST_LINUX).toBe(v.RUST);
    expect(v.RUST_WINDOWS).toBe(v.RUST);
    expect(v.XWIN).toMatch(/^\d+\.\d+\.\d+$/);
  });

  for (const [file, from, to] of [
    ["rust-toolchain.toml", /^channel = "[0-9.]+"$/m, 'channel = "1.1.1"'],
    ["linux/build-static.sh", /^RUST=[0-9.]+$/m, "RUST=1.1.1"],
    ["packaging/windows/build.sh", /^RUST=[0-9.]+ /m, "RUST=1.1.1 "],
  ] as const) {
    test(`a ${file} pin that moves alone is refused`, () => {
      const d = copy();
      edit(d, file, from, to);
      const r = pins(d);
      expect(r.code).toBe(1);
      expect(r.out).toBe("");
      expect(r.err).toContain("the Rust pins differ");
    });
  }

  test("a pin that does not parse is refused", () => {
    const d = copy();
    edit(d, "rust-toolchain.toml", /^channel = "[0-9.]+"$/m, 'channel = "stable"');
    const r = pins(d);
    expect(r.code).toBe(1);
    expect(r.err).toContain("did not parse");
  });
});

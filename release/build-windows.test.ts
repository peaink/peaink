// build-windows.test.ts -- the MSIX plan (owner, 2026-12-09, item 132): release/channels.ts msixPlan decides, and
// release/build-windows.sh follows it, the same way in a dry run and a release (no example values anywhere).
//   build   the Store identity is filled                               -> the MSIX layout is written
//   skip    the identity is empty and the Store job is off (default)   -> the zip and every other file, no layout
//   refuse  the identity is empty and the Store job is on              -> the script fails before building anything
// The script paths run the real script on the real channels.toml (whose identity is empty until Partner Center assigns
// one) with a stand-in exe, so nothing is compiled; the build path is the pure function on a filled product.
import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";
import { loadRegistry, msixPlan } from "./channels.ts";

const ROOT = join(import.meta.dir, "..");
const filled = { msstore_identity_name: "Publisher.Dictation", msstore_publisher: "CN=11111111-2222-3333-4444-555555555555" };

describe("msixPlan", () => {
  test("build when the Store identity is filled, whatever the Store job", () => {
    expect(msixPlan(filled, false).build).toBe(true);
    expect(msixPlan(filled, true).build).toBe(true);
  });
  test("skip when either part of the identity is empty (or blank) and the Store job is off", () => {
    expect(msixPlan({ ...filled, msstore_publisher: "" }, false).build).toBe(false);
    expect(msixPlan({ ...filled, msstore_identity_name: "  " }, false).build).toBe(false);
    expect(msixPlan({}, false).reason).toContain("product.msstore_identity_name, product.msstore_publisher");
  });
  test("refuse when the identity is empty and the Store job is on", () => {
    expect(() => msixPlan({ ...filled, msstore_identity_name: "" }, true)).toThrow(/MSSTORE_PUBLISH is 'true'/);
  });
});

// The script paths assume the committed channels.toml has no identity yet; once it has one, the skip and refuse paths
// cannot be reached from the real file, and the build path is the one that matters.
const identityEmpty = !msixPlan(loadRegistry(ROOT).product, false).build;
const version = spawnSync("bun", ["release/check.ts", "version"], { cwd: ROOT, encoding: "utf8" }).stdout.trim();
const hasZip = spawnSync("sh", ["-c", "command -v zip"]).status === 0;

describe.skipIf(!identityEmpty || !hasZip)("build-windows.sh on the real channels.toml (identity empty)", () => {
  const runScript = (store: string, out: string, exe: string) =>
    spawnSync("bash", [join(ROOT, "release/build-windows.sh"), "--version", version, "--out", out, "--exe", exe, "--store-publish", store], {
      cwd: ROOT, encoding: "utf8", env: { ...process.env, SOURCE_DATE_EPOCH: "1796860800", MSSTORE_PUBLISH: "" },
    });
  const scratch = () => {
    const d = mkdtempSync(join(tmpdir(), "build-windows-test-"));
    const exe = join(d, "dictation.exe");
    writeFileSync(exe, "MZ stand-in, never run");
    return { d, exe, out: join(d, "out") };
  };

  test("Store job off: the zip is written and the MSIX layout is skipped", () => {
    const { d, exe, out } = scratch();
    try {
      const r = runScript("false", out, exe);
      expect({ code: r.status, err: r.stderr }).toEqual({ code: 0, err: expect.stringContaining("no MSIX this release") });
      expect(existsSync(join(out, `vanspeak-${version}-windows-x64.zip`))).toBe(true);
      expect(existsSync(join(out, "msix-layout"))).toBe(false);
    } finally { rmSync(d, { recursive: true, force: true }); }
  });

  test("Store job on: the script refuses before writing anything", () => {
    const { d, exe, out } = scratch();
    try {
      const r = runScript("true", out, exe);
      expect(r.status).not.toBe(0);
      expect(r.stderr).toContain("MSSTORE_PUBLISH is 'true'");
      expect(existsSync(out)).toBe(false);
    } finally { rmSync(d, { recursive: true, force: true }); }
  });
});

describe("the release workflow uses the plan, never example values", () => {
  const wf = readFileSync(join(ROOT, ".github/workflows/release.yml"), "utf8");
  test("no step renders or builds with --example (the dry run decides as a release does)", () => {
    expect(wf).not.toMatch(/--example|example=\(/);
  });
  test("build-windows exports the plan; build-msix packs and uploads only when it says build; the release copies the MSIX only then", () => {
    expect(wf).toContain("msix: ${{ steps.msix.outputs.plan }}");
    expect(wf).toContain("bun release/channels.ts msix-plan --store-publish \"$STORE\"");
    expect(wf.match(/if: needs\.build-windows\.outputs\.msix == 'build'/g)?.length).toBe(2);
    expect(wf).toContain("if: needs.build-windows.outputs.msix != 'build'");
    expect(wf).toContain('if [ "$MSIX" = build ]; then cp in/msix/');
  });
});

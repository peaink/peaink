/**
 * Gate for release/winget-first-listing.ts (in `moon run inkwire:release-check`). Through a fake `Run` and a stand-in
 * release (a real zip holding a stub exe), it proves: prepare renders the three manifests at winget-pkgs' path with the
 * release's own URL and checksum, as a portable zip; a checksum, attestation or exe that does not match refuses; push
 * writes only to the fork, as the fork's owner, and refuses when the package is listed or a pull request is open; the
 * browser steps refuse another GitHub login; the bot request and the Anthelion shard name the release's asset pattern.
 */

import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { loadRegistry, WORKSPACE, type Run } from "./channels.ts";
import { anthelionShard, claSteps, issueBody, manifestDir, prBody, prepare, prSteps, push, type Ctx, type Listing } from "./winget-first-listing.ts";

const V = "7.0.0";
const reg = loadRegistry(WORKSPACE);
const ZIP = `vanspeak-${V}-windows-x64.zip`;
const URL = `https://github.com/peaink/peaink/releases/download/v${V}/${ZIP}`;

/** A stand-in release: a real zip holding dictation.exe and LICENSE, and its SHA256SUMS. */
function release(exe = "dictation.exe"): { dir: string; sha: string } {
  const dir = mkdtempSync(join(tmpdir(), "wfl-release-"));
  const stage = join(dir, "stage");
  mkdirSync(stage);
  writeFileSync(join(stage, exe), "MZ stub");
  writeFileSync(join(stage, "LICENSE"), "MIT");
  const z = Bun.spawnSync(["zip", "-q", "-X", join(dir, ZIP), exe, "LICENSE"], { cwd: stage });
  if (z.exitCode !== 0) throw new Error("zip failed");
  const sha = createHash("sha256").update(readFileSync(join(dir, ZIP))).digest("hex");
  writeFileSync(join(dir, "SHA256SUMS"), `${sha}  ${ZIP}\n`);
  return { dir, sha };
}

type Rule = [RegExp, (argv: string[]) => { code?: number; out?: string; err?: string }];
function fake(rules: Rule[]): { run: Run; calls: string[] } {
  const calls: string[] = [];
  const run: Run = (argv) => {
    const line = argv.join(" ");
    calls.push(line);
    const hit = rules.find(([re]) => re.test(line));
    const r = hit ? hit[1](argv) : {};
    return { code: r.code ?? 0, out: r.out ?? "", err: r.err ?? "" };
  };
  return { run, calls };
}
const notListed: Rule[] = [
  [/^gh api repos\/microsoft\/winget-pkgs\/contents\/manifests\/v\/Vanjobber\/Dictation /, () => ({ code: 1, err: "gh: Not Found (HTTP 404)" })],
  [/^gh pr list -R microsoft\/winget-pkgs/, () => ({ out: "" })],
];
/** The world of a published release, served from `rel.dir`. */
function world(rel: { dir: string }, over: Rule[] = []): Rule[] {
  return [
    ...over,
    ...notListed,
    [/^gh release view v7\.0\.0 -R peaink\/peaink/, () => ({ out: JSON.stringify({ isDraft: false, isPrerelease: false, publishedAt: "2026-12-10T18:00:00Z" }) })],
    [/^gh release download/, (a) => {
      const d = a[a.indexOf("-D") + 1];
      for (const f of [ZIP, "SHA256SUMS"]) copyFileSync(join(rel.dir, f), join(d, f));
      return {};
    }],
    [/^gh attestation verify/, () => ({})],
    [/^unzip -Z1/, (a) => {
      const r = Bun.spawnSync(a, { stdout: "pipe" });
      return { code: r.exitCode ?? 1, out: r.stdout.toString() };
    }],
    [/^curl /, (a) => {
      copyFileSync(join(rel.dir, ZIP), a[a.indexOf("-o") + 1]);
      return {};
    }],
  ];
}
const ctxOf = (run: Run): Ctx => ({ reg, run, log: () => {}, dry: false });

describe("prepare", () => {
  test("the three manifests at winget-pkgs' path, the release's own URL and checksum, a portable zip", () => {
    const rel = release();
    const out = mkdtempSync(join(tmpdir(), "wfl-out-"));
    try {
      const f = fake(world(rel));
      const l = prepare(ctxOf(f.run), V, out, null);
      expect(l.dir).toBe("manifests/v/Vanjobber/Dictation/7.0.0");
      expect(l.files).toEqual([`${l.dir}/Vanjobber.Dictation.yaml`, `${l.dir}/Vanjobber.Dictation.installer.yaml`, `${l.dir}/Vanjobber.Dictation.locale.en-US.yaml`]);
      expect(l.installerUrl).toBe(URL);
      expect(l.sha256).toBe(rel.sha.toUpperCase());
      expect(l.branch).toBe("Vanjobber.Dictation-7.0.0");
      expect(l.fork).toBe("vanjobbers/winget-pkgs");
      const inst = Bun.YAML.parse(readFileSync(join(out, l.files[1]), "utf8"));
      expect(inst).toMatchObject({ InstallerType: "zip", NestedInstallerType: "portable", NestedInstallerFiles: [{ RelativeFilePath: "dictation.exe", PortableCommandAlias: "dictation" }], ReleaseDate: "2026-12-10" });
      expect(inst.InstallerSwitches).toBeUndefined();
      expect(inst.Installers).toEqual([{ Architecture: "x64", InstallerUrl: URL, InstallerSha256: rel.sha.toUpperCase() }]);
      expect(JSON.parse(readFileSync(join(out, "listing.json"), "utf8"))).toEqual(l);
      expect(f.calls.some((c) => c.startsWith("gh attestation verify") && c.includes("--signer-workflow peaink/peaink/.github/workflows/release.yml"))).toBe(true);
      expect(f.calls.some((c) => /^gh (pr create|api -X)/.test(c))).toBe(false); // prepare writes nothing anywhere
    } finally {
      rmSync(rel.dir, { recursive: true, force: true });
      rmSync(out, { recursive: true, force: true });
    }
  });

  test("a checksum that differs from SHA256SUMS, a failed attestation, a missing exe, a URL serving other bytes: each refuses", () => {
    const cases: [string, () => { dir: string }, Rule[], RegExp][] = [
      ["sums", () => {
        const r = release();
        writeFileSync(join(r.dir, "SHA256SUMS"), `${"0".repeat(64)}  ${ZIP}\n`);
        return r;
      }, [], /SHA256SUMS says/],
      ["attestation", () => release(), [[/^gh attestation verify/, () => ({ code: 1, err: "no attestation" })]], /build attestation/],
      ["exe", () => release("other.exe"), [], /holds no dictation\.exe/],
      ["url", () => release(), [[/^curl /, (a) => {
        writeFileSync(a[a.indexOf("-o") + 1], "something else");
        return {};
      }]], /serves bytes with another SHA-256/],
    ];
    for (const [name, mk, over, err] of cases) {
      const rel = mk();
      const out = mkdtempSync(join(tmpdir(), `wfl-${name}-`));
      try {
        expect(() => prepare(ctxOf(fake(world(rel, over)).run), V, out, null)).toThrow(err);
      } finally {
        rmSync(rel.dir, { recursive: true, force: true });
        rmSync(out, { recursive: true, force: true });
      }
    }
  });

  test("a draft or pre-release refuses", () => {
    const rel = release();
    const out = mkdtempSync(join(tmpdir(), "wfl-pre-"));
    try {
      const f = fake(world(rel, [[/^gh release view/, () => ({ out: JSON.stringify({ isDraft: false, isPrerelease: true }) })]]));
      expect(() => prepare(ctxOf(f.run), V, out, null)).toThrow(/pre-release/);
    } finally {
      rmSync(rel.dir, { recursive: true, force: true });
      rmSync(out, { recursive: true, force: true });
    }
  });
});

const listing: Listing = { id: "Vanjobber.Dictation", version: V, tag: `v${V}`, branch: `Vanjobber.Dictation-${V}`, dir: manifestDir("Vanjobber.Dictation", V), files: ["a.yaml", "b.yaml"], installerUrl: URL, sha256: "AB".repeat(32), upstream: "microsoft/winget-pkgs", fork: "vanjobbers/winget-pkgs", validatedOn: "win" };
const files = { "a.yaml": "a: 1\n", "b.yaml": "b: 2\n" };
const healthyPush: Rule[] = [
  [/^gh api user/, () => ({ out: "vanjobbers\n" })],
  ...notListed,
  [/^gh api repos\/vanjobbers\/winget-pkgs --jq/, () => ({ out: JSON.stringify({ fork: true, parent: "microsoft/winget-pkgs" }) })],
  [/^gh api repos\/microsoft\/winget-pkgs\/git\/ref\/heads\/master/, () => ({ out: "abc123\n" })],
  [/contents\/.*\?ref=/, () => ({ code: 1, err: "Not Found" })],
];

describe("push", () => {
  test("writes the files to the fork's branch as the fork's owner, nothing to upstream", () => {
    const f = fake(healthyPush);
    const url = push(ctxOf(f.run), listing, files);
    expect(url).toBe("https://github.com/microsoft/winget-pkgs/compare/master...vanjobbers:winget-pkgs:Vanjobber.Dictation-7.0.0");
    const writes = f.calls.filter((c) => c.startsWith("gh api -X"));
    expect(writes[0]).toBe("gh api -X POST repos/vanjobbers/winget-pkgs/git/refs -f ref=refs/heads/Vanjobber.Dictation-7.0.0 -f sha=abc123");
    expect(writes.slice(1).map((c) => c.split(" ").slice(0, 5).join(" "))).toEqual(["gh api -X PUT repos/vanjobbers/winget-pkgs/contents/a.yaml", "gh api -X PUT repos/vanjobbers/winget-pkgs/contents/b.yaml"]);
    expect(writes.every((c) => c.includes("repos/vanjobbers/"))).toBe(true);
    expect(f.calls.some((c) => c.startsWith("gh pr create"))).toBe(false);
  });

  test("a fork that lacks upstream's commit is synced first, then the branch starts at its master", () => {
    const f = fake([
      [/git\/refs -f ref=.* -f sha=abc123/, () => ({ code: 1, err: "gh: Object does not exist (HTTP 422)" })],
      [/^gh api repos\/vanjobbers\/winget-pkgs\/git\/ref\/heads\/master/, () => ({ out: "fff999\n" })],
      ...healthyPush,
    ]);
    push(ctxOf(f.run), listing, files);
    const i = f.calls.findIndex((c) => c.includes("merge-upstream"));
    expect(i).toBeGreaterThan(-1);
    expect(f.calls.slice(i).some((c) => c.endsWith("-f sha=fff999"))).toBe(true);
  });

  test("another account's token, a listed package, an open pull request: each refuses before any write", () => {
    const cases: [Rule[], RegExp][] = [
      [[[/^gh api user/, () => ({ out: "octocat\n" })]], /belongs to octocat, not vanjobbers/],
      [[[/contents\/manifests\/v\/Vanjobber\/Dictation /, () => ({ out: "6.9.0\n" })]], /already lists Vanjobber\.Dictation \(6\.9\.0\)/],
      [[[/^gh pr list/, () => ({ out: "https://github.com/microsoft/winget-pkgs/pull/5\n" })]], /already open: .*pull\/5/],
    ];
    for (const [over, err] of cases) {
      const f = fake([...over, ...healthyPush]);
      expect(() => push(ctxOf(f.run), listing, files)).toThrow(err);
      expect(f.calls.some((c) => c.startsWith("gh api -X"))).toBe(false);
    }
  });
});

const code = (steps: object[]) => (steps[0] as { args: { code: string } }).args.code;
describe("browser steps and bot request", () => {
  test("every step refuses a GitHub login other than the fork's owner", () => {
    for (const s of [prSteps(listing, reg.product.name), claSteps("microsoft/winget-pkgs", 5, "vanjobbers", "1489258 B.C. LTD.")]) {
      expect(code(s)).toContain(`if (login !== "vanjobbers")`);
    }
  });
  test("the pull request opens from the fork's branch with winget-pkgs' title and an honest checklist", () => {
    expect(code(prSteps(listing, reg.product.name))).toContain("compare/master...vanjobbers:winget-pkgs:Vanjobber.Dictation-7.0.0?quick_pull=1&title=New+package%3A+Vanjobber.Dictation+version+7.0.0");
    expect(code(prSteps(listing, reg.product.name))).toContain("waitForURL(/\\/pull\\/\\d+/"); // a real regex in the page, not an escaped string
    const body = prBody(listing, reg.product.name);
    expect(body).toContain("- [x] Validated manifest locally");
    expect(body).toContain("- [ ] Tested manifest locally");
    expect(prBody({ ...listing, validatedOn: null }, reg.product.name)).toContain("- [ ] Validated manifest locally");
  });
  test("the CLA comment names the company and is posted only when the bot asked", () => {
    const c = code(claSteps("microsoft/winget-pkgs", 5, "vanjobbers", "1489258 B.C. LTD."));
    expect(c).toContain('agree company=\\"1489258 B.C. LTD.\\"');
    expect(c).toContain("has not asked");
    expect(c).toContain("policy-service agree \\[company=/i"); // the bot's template, not the PR body's mention of the agreement
    expect(c).toContain("already agreed");
  });
  test("the Dumplings issue and the Anthelion shard name the release's tag and asset pattern", () => {
    const body = issueBody(reg, V);
    expect(body).toContain("[Vanjobber.Dictation](https://github.com/microsoft/winget-pkgs/tree/master/manifests/v/Vanjobber/Dictation/7.0.0)");
    expect(body).toContain("`vanspeak-<version>-windows-x64.zip`");
    expect(JSON.parse(anthelionShard(reg))).toEqual({
      $schema: "https://anthelion.unownplain.dev/schema.json",
      strategy: "github-release",
      github: { owner: "peaink", repo: "peaink" },
      urls: ["https://github.com/peaink/peaink/releases/download/v{version}/vanspeak-{version}-windows-x64.zip"],
    });
  });
});

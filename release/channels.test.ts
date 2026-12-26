/**
 * Gate for the install channels (release/channels.ts, packaging/). Run by `moon run
 * inkwire:release-check`. It proves: every template renders and parses; an empty product field or a missing
 * checksum refuses to render (a manifest never carries a guessed value); checksums come from the release's
 * own files; unknown placeholders, assets and steps are refused; nothing outside --out is written; and,
 * through a fake `Run`, that publish pushes the tap, submits the MSIX to the Store, opens no winget pull request
 * (volunteer bots do, from the release; owner 2026-12-02), syncs the signed repository to R2 with the indexes last, skips what is already done,
 * refuses an unauthorised channel, and keeps going when one channel fails (exit 1, the others ran).
 */

import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { check, checksumsFrom, loadRegistry, localAsrPin, localAsrPlan, packageChannels, publish, render, renderText, report, sumsText, REGISTRY, type Ctx, type Run } from "./channels.ts";

const ROOT = join(import.meta.dir, ".."); // the workspace (inkwire/ here, the public repository's root)
const input = (over: Partial<Parameters<typeof renderText>[2]> = {}) => ({ version: "6.4.0", date: "2026-11-29", sha256: {}, example: false, ...over });

describe("templates", () => {
  test("every channel's templates render with --example and parse", () => {
    expect(check(ROOT)).toEqual([]);
  });

  test("exactly the decided channels, each authorised (I1, I7; owner 2026-12-01: Store MSIX, signed apt/rpm repository)", () => {
    const reg = loadRegistry(ROOT);
    expect(reg.channels.map((c) => c.id).toSorted()).toEqual(["deb-rpm", "direct-download", "homebrew-tap", "install-script", "linux-repo", "msstore", "winget"]);
    for (const c of reg.channels) expect(c.authorised).not.toBe("");
  });
});

describe("renderText refuses guesses", () => {
  const reg = loadRegistry(ROOT);
  test("an empty product field", () => {
    expect(() => renderText({ ...reg, product: { ...reg.product, homepage: "" } }, "home {{homepage}}", input())).toThrow(/product\.homepage/);
  });
  test("a missing checksum", () => {
    expect(() => renderText(reg, "{{SHA256:mac.zip}}", input({ example: false }))).toThrow(/sha256 of mac\.zip/);
  });
  test("a malformed checksum", () => {
    expect(() => renderText(reg, "{{SHA256:mac.zip}}", input({ sha256: { "mac.zip": "abc" } }))).toThrow(/64 hex/);
  });
  test("an unknown placeholder, asset or system", () => {
    expect(() => renderText(reg, "{{NOPE}}", input())).toThrow(/unknown placeholder/);
    expect(() => renderText(reg, "{{SHA256:mac.pkg}}", input({ example: true }))).toThrow(/unknown asset/);
    expect(() => renderText(reg, "{{TAG:beos}}", input())).toThrow(/unknown system/);
  });
  test("values when given", () => {
    const h = "a".repeat(64);
    const out = renderText({ ...reg, product: { ...reg.product, owner: "o", repo: "r" } }, "{{VERSION}} {{TAG:linux}} {{URL:linux.deb}} {{SHA256_UPPER:linux.deb}}", input({ sha256: { "linux.deb": h } }));
    expect(out).toBe(`6.4.0 v6.4.0 https://github.com/o/r/releases/download/v6.4.0/vanspeak_6.4.0-1_amd64.deb ${h.toUpperCase()}`);
  });
});

describe("render", () => {
  test("checksums from the release's own files, written under --out only", () => {
    const work = mkdtempSync(join(tmpdir(), "channels-test-"));
    try {
      const assets = join(work, "assets");
      mkdirSync(assets);
      const bytes = Buffer.from("not a real zip");
      writeFileSync(join(assets, "vanspeak-6.4.0-macos-arm64.zip"), bytes);
      const reg = loadRegistry(ROOT);
      const sums = checksumsFrom(reg, assets, "6.4.0");
      expect(sums).toEqual({ "mac.zip": createHash("sha256").update(bytes).digest("hex") });
      const out = join(work, "out");
      const files = render(ROOT, { ...reg, product: { ...reg.product, owner: "o", repo: "r", homepage: "https://h", app_id: "com.example.dictation" } }, input({ sha256: sums }), out, ["homebrew-tap"]);
      expect(files).toEqual([join(out, "homebrew-tap", "homebrew/Casks/cask.rb")]);
      expect(readFileSync(files[0], "utf8")).toContain(`sha256 "${sums["mac.zip"]}"`);
      // The url interpolates the version stanza (brew audit refuses a cask url with the number typed in).
      expect(readFileSync(files[0], "utf8")).toContain('url "https://github.com/o/r/releases/download/v#{version}/vanspeak-#{version}-macos-arm64.zip"');
      // No install steps (item 132): Homebrew 7 sandboxes them (no LaunchServices) and carries the approval only after
      // them, so the running agent's bundle watch starts the new app instead.
      expect(readFileSync(files[0], "utf8")).not.toMatch(/^\s*(pre|post)flight(_steps)?\b/m);
      expect(readdirSync(work).toSorted()).toEqual(["assets", "out"]);
    } finally {
      rmSync(work, { recursive: true, force: true });
    }
  });

  test("bad version, date and channel", () => {
    const reg = loadRegistry(ROOT);
    expect(() => render(ROOT, reg, input({ version: "6.4" }), "/nonexistent")).toThrow(/X\.Y\.Z/);
    expect(() => render(ROOT, reg, input({ date: "29 Nov" }), "/nonexistent")).toThrow(/YYYY-MM-DD/);
    expect(() => render(ROOT, reg, input(), "/nonexistent", ["nope"])).toThrow(/unknown channel/);
  });
});

describe("registry", () => {
  test("a channel with an unknown step or a missing template is refused", () => {
    const work = mkdtempSync(join(tmpdir(), "channels-reg-"));
    try {
      cpSync(join(ROOT, "packaging"), join(work, "packaging"), { recursive: true });
      const f = join(work, REGISTRY);
      const text = readFileSync(f, "utf8");
      writeFileSync(f, text.replace('[channels.winget]\nsystem = "windows"\nstep = "publish"', '[channels.winget]\nsystem = "windows"\nstep = "later"'));
      expect(() => loadRegistry(work)).toThrow(/step must be one of/);
      writeFileSync(f, text.replace('templates = ["scripts/install.sh"]', 'templates = ["scripts/missing.sh"]'));
      expect(() => loadRegistry(work)).toThrow(/does not exist/);
    } finally {
      rmSync(work, { recursive: true, force: true });
    }
  });
});

// ── publish and package through a fake Run ─────────────────────────────────────────────────────────
interface Fake {
  run: Run;
  calls: string[];
}
/** Answers by the first rule whose pattern the joined command matches; everything else succeeds silently. */
function fake(rules: [RegExp, (argv: string[], cwd?: string) => { code?: number; out?: string; err?: string }][] = []): Fake {
  const calls: string[] = [];
  const run: Run = (argv, opts) => {
    const line = argv.join(" ");
    calls.push(line);
    for (const [re, answer] of rules) if (re.test(line)) {
      const a = answer(argv, opts?.cwd);
      return { code: a.code ?? 0, out: a.out ?? "", err: a.err ?? "" };
    }
    return { code: 0, out: "", err: "" };
  };
  return { run, calls };
}
const V = "7.0.0";
const releaseAssets = ["vanspeak-7.0.0-macos-arm64.zip", "vanspeak-7.0.0-windows-x64.zip", "vanspeak-7.0.0-windows-x64.msix", "vanspeak_7.0.0-1_amd64.deb", "vanspeak-7.0.0-1.x86_64.rpm", "install.sh", "SHA256SUMS"].join("\n");
/** The release's files, and beside them (../repo) the signed repository tree release/linux-repo.sh writes. */
function assetsDir(): string {
  const top = mkdtempSync(join(tmpdir(), "channels-assets-"));
  const d = join(top, "assets");
  mkdirSync(join(top, "repo", "apt", "dists", "stable"), { recursive: true });
  writeFileSync(join(top, "repo", "apt", "dists", "stable", "InRelease"), "signed");
  mkdirSync(d);
  for (const n of ["vanspeak-7.0.0-macos-arm64.zip", "vanspeak-7.0.0-windows-x64.zip", "vanspeak-7.0.0-windows-x64.msix"]) writeFileSync(join(d, n), `bytes of ${n}`);
  writeFileSync(join(d, "SHA256SUMS"), sumsText(loadRegistry(ROOT), d, V));
  return d;
}
process.env.R2_BUCKET = "test-bucket";
process.env.R2_ENDPOINT = "https://example.r2.cloudflarestorage.com";
function withStore() {
  const reg = loadRegistry(ROOT);
  return { ...reg, product: { ...reg.product, msstore_product_id: "9NTESTPRODUCT" } };
}
const ctxWith = (f: Fake, assets: string, over: Partial<Ctx> = {}): Ctx => ({ root: ROOT, reg: withStore(), version: V, assets, run: f.run, dry: false, log: () => {}, pollSeconds: 0, ...over });
/** A healthy world: the release has every asset and the tap changes. */
const healthy = (assets: string): [RegExp, (argv: string[], cwd?: string) => { code?: number; out?: string; err?: string }][] => [
  [/^gh release view v7\.0\.0 -R peaink\/peaink --json assets/, () => ({ out: releaseAssets })],
  [/^git diff --cached --quiet/, () => ({ code: 1 })],
  [/^msstore submission status/, () => ({ out: "No submission in progress\n" })],
];

describe("publish", () => {
  test("every channel runs and the commands are the right ones", () => {
    const assets = assetsDir();
    const f = fake(healthy(assets));
    const results = publish(ctxWith(f, assets));
    expect(results.map((r) => [r.channel, r.status])).toEqual([
      ["homebrew-tap", "ok"], ["direct-download", "ok"], ["winget", "ok"], ["deb-rpm", "ok"], ["install-script", "ok"], ["msstore", "ok"], ["linux-repo", "ok"],
    ]);
    const all = f.calls.join("\n");
    expect(all).toContain("git clone --depth 1 https://github.com/peaink/homebrew-tap.git");
    expect(all).toContain("git push origin HEAD");
    // The cask's commit is dated in UTC (owner, 2026-12-11: no offset in any public commit), and comes before the push.
    const tapCommit = f.calls.findIndex((c) => c.startsWith("env TZ=UTC git commit -q -m vanspeak 7.0.0"));
    expect(tapCommit).toBeGreaterThan(-1);
    expect(f.calls.some((c) => c.startsWith("git commit"))).toBe(false);
    expect(f.calls.findIndex((c) => c === "git push origin HEAD")).toBeGreaterThan(tapCommit);
    // winget: the zip on the release is all a release does; nothing reaches microsoft/winget-pkgs from here.
    expect(results.find((r) => r.channel === "winget")?.detail).toBe("on the release: vanspeak-7.0.0-windows-x64.zip");
    expect(f.calls.some((c) => c.includes("winget-pkgs") || c.startsWith("gh pr"))).toBe(false);
    expect(all).toContain("msstore publish " + join(assets, "vanspeak-7.0.0-windows-x64.msix") + " --appId 9NTESTPRODUCT");
    // The repository: package files before the signed indexes, never a delete.
    const pool = f.calls.findIndex((c) => c.includes("s3://test-bucket/apt/pool"));
    const dists = f.calls.findIndex((c) => c.includes("s3://test-bucket/apt/dists"));
    const repomd = f.calls.findIndex((c) => c.includes("--include repodata/repomd.xml*"));
    expect(pool).toBeGreaterThan(-1);
    expect(dists).toBeGreaterThan(pool);
    expect(repomd).toBeGreaterThan(f.calls.findIndex((c) => c.includes("--exclude repodata/repomd.xml*")));
    expect(f.calls.some((c) => c.startsWith("aws") && c.includes("--delete"))).toBe(false);
    expect(report(results, () => {}, () => {})).toBe(0);
    rmSync(assets, { recursive: true, force: true });
  });

  test("one failing channel is reported, the others still run, exit 1", () => {
    const assets = assetsDir();
    const f = fake([[/^git push/, () => ({ code: 128, err: "remote: Permission denied" })], ...healthy(assets)]);
    const results = publish(ctxWith(f, assets));
    const tap = results.find((r) => r.channel === "homebrew-tap")!;
    expect(tap.status).toBe("failed");
    expect(tap.detail).toContain("Permission denied");
    expect(results.filter((r) => r.status === "ok").length).toBe(6);
    const errs: string[] = [];
    expect(report(results, () => {}, (s) => errs.push(s))).toBe(1);
    expect(errs.join("\n")).toMatch(/FAILED.*homebrew-tap[\s\S]*1 of 7 channel\(s\) FAILED/);
    rmSync(assets, { recursive: true, force: true });
  });

  test("already done is unchanged, not repeated", () => {
    const assets = assetsDir();
    const f = fake([[/^git diff --cached --quiet/, () => ({ code: 0 })], ...healthy(assets)]);
    const results = publish(ctxWith(f, assets), ["homebrew-tap"]);
    expect(results.map((r) => r.status)).toEqual(["unchanged"]);
    expect(f.calls.some((c) => c.startsWith("git push"))).toBe(false);
    rmSync(assets, { recursive: true, force: true });
  });

  test("an unauthorised channel fails loudly and runs nothing", () => {
    const assets = assetsDir();
    const reg = loadRegistry(ROOT);
    reg.channels = reg.channels.map((c) => (c.id === "winget" ? { ...c, authorised: "" } : c));
    const f = fake(healthy(assets));
    const results = publish(ctxWith(f, assets, { reg }), ["winget", "homebrew-tap"]);
    expect(results.find((r) => r.channel === "winget")).toMatchObject({ status: "failed", detail: expect.stringContaining("not authorised") });
    expect(results.find((r) => r.channel === "homebrew-tap")?.status).toBe("ok");
    expect(f.calls.filter((c) => c.startsWith("gh release view")).length).toBe(1); // the tap's look only, none for winget
    rmSync(assets, { recursive: true, force: true });
  });

  test("a missing release asset fails that channel only", () => {
    const assets = assetsDir();
    const f = fake([[/^gh release view/, () => ({ out: "vanspeak-7.0.0-macos-arm64.zip\nSHA256SUMS" })], ...healthy(assets)]);
    const results = publish(ctxWith(f, assets), ["deb-rpm", "direct-download"]);
    expect(results.find((r) => r.channel === "deb-rpm")).toMatchObject({ status: "failed", detail: expect.stringContaining("vanspeak_7.0.0-1_amd64.deb") });
    expect(results.find((r) => r.channel === "direct-download")?.status).toBe("ok");
    rmSync(assets, { recursive: true, force: true });
  });

  test("the Store channel refuses to guess a product id, and leaves a submission in progress alone", () => {
    const assets = assetsDir();
    const f = fake(healthy(assets));
    const [r] = publish(ctxWith(f, assets, { reg: loadRegistry(ROOT) }), ["msstore"]);
    expect(r).toMatchObject({ status: "failed", detail: expect.stringContaining("msstore_product_id is empty") });
    const g = fake([[/^msstore submission status/, () => ({ out: "Status: InProgress\nPackage version 7.0.0.0\n" })], ...healthy(assets)]);
    const [s2] = publish(ctxWith(g, assets), ["msstore"]);
    expect(s2.status).toBe("unchanged");
    expect(g.calls.some((c) => c.startsWith("msstore publish"))).toBe(false);
  });

  test("the repository channel needs the bucket and a signed tree", () => {
    const assets = assetsDir();
    rmSync(join(assets, "..", "repo"), { recursive: true, force: true });
    const [r] = publish(ctxWith(fake(healthy(assets)), assets), ["linux-repo"]);
    expect(r).toMatchObject({ status: "failed", detail: expect.stringContaining("holds no signed repository") });
  });
});

describe("package and sums", () => {
  test("nfpm runs on the tar.gz's contents into the assets folder; install.sh is rendered there", () => {
    const assets = assetsDir();
    writeFileSync(join(assets, "vanspeak-7.0.0-linux-x86_64-musl.tar.gz"), "tar");
    const f = fake([[/^nfpm package/, (argv) => {
      const t = argv[argv.indexOf("-t") + 1];
      writeFileSync(join(t, argv[argv.indexOf("-p") + 1] === "deb" ? "vanspeak_7.0.0-1_amd64.deb" : "vanspeak-7.0.0-1.x86_64.rpm"), "pkg");
      return {};
    }]]);
    const results = packageChannels(ctxWith(f, assets));
    expect(results.map((r) => [r.channel, r.status])).toEqual([["deb-rpm", "ok"], ["install-script", "ok"]]);
    expect(f.calls.filter((c) => c.startsWith("nfpm package -f nfpm.yaml -p")).length).toBe(2);
    expect(readFileSync(join(assets, "install.sh"), "utf8")).toContain('ASSET="vanspeak-7.0.0-linux-x86_64-musl.tar.gz"');
    const sums = sumsText(loadRegistry(ROOT), assets, V);
    expect(sums.split("\n").filter(Boolean).map((l) => l.slice(66))).toEqual(["install.sh", "vanspeak-7.0.0-1.x86_64.rpm", "vanspeak-7.0.0-linux-x86_64-musl.tar.gz", "vanspeak-7.0.0-macos-arm64.zip", "vanspeak-7.0.0-windows-x64.msix", "vanspeak-7.0.0-windows-x64.zip", "vanspeak_7.0.0-1_amd64.deb"]);
    rmSync(assets, { recursive: true, force: true });
  });

  test("a missing tar.gz fails the deb-rpm channel only", () => {
    const assets = assetsDir();
    const results = packageChannels(ctxWith(fake(), assets));
    expect(results.find((r) => r.channel === "deb-rpm")).toMatchObject({ status: "failed", detail: expect.stringContaining("tar.gz is not in") });
    expect(results.find((r) => r.channel === "install-script")?.status).toBe("ok");
    rmSync(assets, { recursive: true, force: true });
  });
});

// The local speech engine (stage 2): the owner's one switch, [local_asr] offer, and the pin each app carries.
describe("the local speech engine's helper", () => {
  test("the switch is off in the registry, so a release builds no helper and no app with the feature", () => {
    const reg = loadRegistry(ROOT);
    expect(reg.localAsrOffer).toBe(false);
    expect(localAsrPlan(reg).build).toBe(false);
    expect(localAsrPlan(reg, true).build).toBe(true); // a rehearsal's override
    const cli = Bun.spawnSync(["bun", "release/channels.ts", "local-asr-plan"], { cwd: ROOT });
    expect(cli.stdout.toString()).toBe("off\n");
  });

  test("the pin is the line helper.rs parses: the release name, the size and the SHA-256 of the helper's own bytes", () => {
    const reg = loadRegistry(ROOT);
    const d = mkdtempSync(join(tmpdir(), "local-asr-pin-"));
    try {
      const f = join(d, "dictation-local-asr");
      writeFileSync(f, "not really a program\n");
      const sha = createHash("sha256").update(readFileSync(f)).digest("hex");
      const pin = localAsrPin(reg, "linux", "6.30.0", f);
      expect(pin.line).toBe(`${reg.product.slug}-6.30.0-local-asr-linux-x86_64-musl 21 ${sha}`);
      expect(localAsrPin(reg, "windows", "6.30.0", f).asset.endsWith("-windows-x64.exe")).toBe(true);
      expect(localAsrPin(reg, "mac", "6.30.0", f).asset.endsWith("-macos-arm64")).toBe(true);
      expect(() => localAsrPin(reg, "beos", "6.30.0", f)).toThrow(/--system/);
      expect(() => localAsrPin(reg, "linux", "6.30", f)).toThrow(/X\.Y\.Z/);
      writeFileSync(join(d, "empty"), "");
      expect(() => localAsrPin(reg, "linux", "6.30.0", join(d, "empty"))).toThrow(/empty/);
      // --out copies the helper under its release name, executable, and SHA256SUMS then covers it.
      const out = join(d, "out");
      const cli = Bun.spawnSync(["bun", "release/channels.ts", "local-asr-pin", "--system", "linux", "--version", "6.30.0", "--file", f, "--out", out], { cwd: ROOT });
      expect(cli.exitCode).toBe(0);
      expect(cli.stdout.toString()).toBe(`${pin.line}\n`);
      expect(readdirSync(out)).toEqual([pin.asset]);
      expect(sumsText(reg, out, "6.30.0")).toBe(`${sha}  ${pin.asset}\n`);
    } finally {
      rmSync(d, { recursive: true, force: true });
    }
  });

  test("a registry without every system's helper asset, or with a switch that is not a boolean, is refused", () => {
    const d = mkdtempSync(join(tmpdir(), "local-asr-reg-"));
    try {
      cpSync(join(ROOT, "packaging"), join(d, "packaging"), { recursive: true });
      const toml = join(d, REGISTRY);
      const text = readFileSync(toml, "utf8");
      writeFileSync(toml, text.replace("offer = false", 'offer = "no"'));
      expect(() => loadRegistry(d)).toThrow(/offer must be true or false/);
      writeFileSync(toml, text.replace(/^windows = "\{slug\}-\{version\}-local-asr.*$/m, ""));
      expect(() => loadRegistry(d)).toThrow(/\[assets\.local_asr\] windows missing/);
    } finally {
      rmSync(d, { recursive: true, force: true });
    }
  });
});

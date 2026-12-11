#!/usr/bin/env bun
/**
 * release/winget-first-listing.ts — the product's one first listing in microsoft/winget-pkgs, run once by an agent after
 * the first public release (owner, 2026-12-02). Later versions need nothing of ours: volunteer bots (SpecterShell's
 * Dumplings, UnownPlain's Anthelion) read our GitHub Releases and submit each one; Anthelion's guide says a package
 * "already exists in the WinGet Community Repository" before a bot takes it, which is why this listing is made by hand.
 * The Microsoft Store (winget's msstore source) is the main Windows route and needs none of this (release.yml
 * publish-msstore). No classic token anywhere: the push uses a fine-grained token of the fork's owner, scoped to the fork
 * alone, and the pull request and the bot request are made in the GitHub web UI as that account.
 *
 *   prepare --version X.Y.Z --out DIR [--validate-on SSH_HOST]
 *       download the release's Windows zip and SHA256SUMS, check the checksum, the build attestation and the exe inside,
 *       render the three manifests (release/channels.ts), check every field against the release, download the
 *       InstallerUrl itself and hash it, and with --validate-on run `winget validate` on that Windows host; writes
 *       DIR/manifests/<path in winget-pkgs>/ and DIR/listing.json. Reads only.
 *   push --dir DIR [--dry-run]
 *       with GH_TOKEN = the fork owner's fine-grained token (`vault run <scope> -- bun release/winget-first-listing.ts
 *       push ...`): refuses if the package is already listed or a pull request for it is open, then writes the
 *       manifests to branch <id>-<version> of the fork (product.winget_fork) through the contents API; prints the
 *       compare URL
 *   pr --dir DIR --chrome-profile EMAIL [--apply]
 *       the pull request on microsoft/winget-pkgs, opened in the web UI of the Chrome profile signed in as the fork's
 *       owner (chrome-profiles' mcp-drive.ts; the run refuses another GitHub login); without --apply writes the steps
 *       file and prints the command
 *   cla --pr N --chrome-profile EMAIL [--apply]
 *       the Microsoft CLA agreement comment, only if the policy bot asks on that pull request
 *   bots --dir DIR --chrome-profile EMAIL [--apply]
 *       after the listing merged: the Dumplings [Add Package] issue (the Anthelion shard is written to
 *       DIR/anthelion/ as the fallback)
 *   check --version X.Y.Z [--on SSH_HOST]
 *       is the version in microsoft/winget-pkgs; with --on, `winget show` on that Windows host (both sources)
 *   spec
 * Exit codes: 0 ok · 1 failed · 3 nothing to do (already listed, or a pull request is open) · 64 usage.
 */

import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { assetName, dryRun, loadRegistry, parseProblem, realRun, render, type Registry, type Run, WORKSPACE } from "./channels.ts";


export const NOTHING_TO_DO = 3;
/** The templates (packaging/templates/winget/) and the file each becomes in winget-pkgs. */
export const FILES: [string, (id: string) => string][] = [
  ["package.yaml", (id) => `${id}.yaml`],
  ["package.installer.yaml", (id) => `${id}.installer.yaml`],
  ["package.locale.en-US.yaml", (id) => `${id}.locale.en-US.yaml`],
];
export const DUMPLINGS = "SpecterShell/Dumplings";

export interface Ctx {
  reg: Registry;
  run: Run;
  log: (s: string) => void;
  dry: boolean;
}
export interface Listing {
  id: string;
  version: string;
  tag: string;
  branch: string;
  dir: string; // the manifests' folder in winget-pkgs, e.g. manifests/v/Vanjobber/Dictation/7.0.0
  files: string[];
  installerUrl: string;
  sha256: string; // upper case, as the manifest writes it
  upstream: string;
  fork: string;
  validatedOn: string | null;
}

const VERSION = /^\d+\.\d+\.\d+$/;
const must = (ctx: Ctx, argv: string[], what: string): string => {
  const r = ctx.run(argv);
  if (r.code !== 0) throw new Error(`${what} failed (exit ${r.code}): ${(r.err || r.out).trim().split("\n").slice(-3).join(" | ")}`);
  return r.out.trim();
};
const repoOf = (reg: Registry) => `${reg.product.owner}/${reg.product.repo}`;
const tagOf = (reg: Registry, version: string) => reg.tags.windows.replaceAll("{version}", version);

/** manifests/<first letter>/<each part of the id>/<version>, winget-pkgs' layout. */
export function manifestDir(id: string, version: string): string {
  return ["manifests", id[0].toLowerCase(), ...id.split("."), version].join("/");
}

/** Whether winget-pkgs lists the package (any version), and the URL of an open pull request for it. */
export function upstreamState(ctx: Ctx): { listed: string[]; openPr: string } {
  const id = ctx.reg.product.winget_id;
  const up = ctx.reg.product.winget_upstream;
  const dir = manifestDir(id, "x").replace(/\/x$/, "");
  const r = ctx.run(["gh", "api", `repos/${up}/contents/${dir}`, "--jq", ".[] | select(.type == \"dir\") | .name"]);
  const listed = r.code === 0 ? r.out.split("\n").map((s) => s.trim()).filter(Boolean) : [];
  if (r.code !== 0 && !/Not Found|404/.test(r.err + r.out)) throw new Error(`reading ${up}/${dir} failed: ${(r.err || r.out).trim()}`);
  const openPr = must(ctx, ["gh", "pr", "list", "-R", up, "--state", "open", "--search", `${id} in:title`, "--json", "url", "--jq", ".[0].url // empty"], `looking for an open ${up} pull request`);
  return { listed, openPr };
}

/** Every check of the rendered manifests against the release; returns the problems. */
export function manifestProblems(texts: Record<string, string>, want: { id: string; version: string; url: string; sha256: string; exe: string }): string[] {
  const problems: string[] = [];
  for (const [name, text] of Object.entries(texts)) {
    const p = parseProblem(name, text);
    if (p) problems.push(p);
  }
  if (problems.length) return problems;
  const docs = Object.fromEntries(Object.entries(texts).map(([n, t]) => [n, Bun.YAML.parse(t) as Record<string, any>]));
  for (const [n, d] of Object.entries(docs)) {
    if (d.PackageIdentifier !== want.id) problems.push(`${n}: PackageIdentifier ${d.PackageIdentifier}, want ${want.id}`);
    if (String(d.PackageVersion) !== want.version) problems.push(`${n}: PackageVersion ${d.PackageVersion}, want ${want.version}`);
  }
  const inst = docs["package.installer.yaml"];
  const one = inst?.Installers?.length === 1 ? inst.Installers[0] : null;
  if (!one) problems.push("package.installer.yaml: want exactly one installer");
  else {
    if (one.InstallerUrl !== want.url) problems.push(`InstallerUrl ${one.InstallerUrl} is not the release's own ${want.url}`);
    if (one.InstallerSha256 !== want.sha256) problems.push(`InstallerSha256 ${one.InstallerSha256}, the release's zip has ${want.sha256}`);
  }
  if (inst && !(inst.InstallerType === "zip" && inst.NestedInstallerType === "portable")) problems.push("package.installer.yaml: want a zip with a nested portable exe (the exe has no install switches)");
  if (inst && inst.NestedInstallerFiles?.[0]?.RelativeFilePath !== want.exe) problems.push(`NestedInstallerFiles names ${inst.NestedInstallerFiles?.[0]?.RelativeFilePath}, the zip holds ${want.exe}`);
  return problems;
}

const sha256Of = (f: string) => createHash("sha256").update(readFileSync(f)).digest("hex");

export function prepare(ctx: Ctx, version: string, out: string, validateOn: string | null): Listing {
  if (!VERSION.test(version)) throw new Error(`--version must be X.Y.Z, got ${version}`);
  const { reg } = ctx;
  const id = reg.product.winget_id;
  const repo = repoOf(reg);
  const tag = tagOf(reg, version);
  const zip = assetName(reg, "windows.zip", version);
  const sums = assetName(reg, "all.sums", version);
  const state = upstreamState(ctx);
  if (state.listed.length) ctx.log(`note: ${reg.product.winget_upstream} already lists ${id} (${state.listed.join(", ")}); the bots carry new versions, so push will refuse`);
  if (state.openPr) ctx.log(`note: a pull request is already open: ${state.openPr}; push will refuse`);

  const rel = JSON.parse(must(ctx, ["gh", "release", "view", tag, "-R", repo, "--json", "isDraft,isPrerelease,publishedAt"], `reading release ${tag}`) || "{}");
  if (!ctx.dry && (rel.isDraft || rel.isPrerelease)) throw new Error(`${tag} is a draft or a pre-release; winget lists published releases only`);
  const assets = join(out, "assets");
  mkdirSync(assets, { recursive: true });
  must(ctx, ["gh", "release", "download", tag, "-R", repo, "-p", zip, "-p", sums, "-D", assets, "--clobber"], "downloading the zip and SHA256SUMS");
  const zipPath = join(assets, zip);
  let hex = "0".repeat(64);
  if (!ctx.dry) {
    const line = readFileSync(join(assets, sums), "utf8").split("\n").find((l) => l.trim().endsWith(`  ${zip}`));
    hex = sha256Of(zipPath);
    if (!line || line.split(/\s+/)[0] !== hex) throw new Error(`${zip} has SHA-256 ${hex}, ${sums} says ${line ?? "nothing"}`);
  }
  must(ctx, ["gh", "attestation", "verify", zipPath, "--repo", repo, "--signer-workflow", `${repo}/.github/workflows/release.yml`], `the build attestation of ${zip}`);
  const exe = `${reg.product.id_name}.exe`;
  const names = must(ctx, ["unzip", "-Z1", zipPath], "listing the zip");
  if (!ctx.dry && !names.split("\n").includes(exe)) throw new Error(`${zip} holds no ${exe} at its root (it has: ${names.replaceAll("\n", ", ")})`);

  const date = (rel.publishedAt ?? new Date().toISOString()).slice(0, 10);
  const scratch = mkdtempSync(join(tmpdir(), "winget-first-listing-"));
  render(WORKSPACE, reg, { version, date, sha256: { "windows.zip": hex }, example: false }, scratch, ["winget"]);
  const dir = manifestDir(id, version);
  mkdirSync(join(out, dir), { recursive: true });
  const texts: Record<string, string> = {};
  const files: string[] = [];
  for (const [tpl, name] of FILES) {
    const src = join(scratch, "winget", "winget", tpl);
    texts[tpl] = readFileSync(src, "utf8");
    copyFileSync(src, join(out, dir, name(id)));
    files.push(`${dir}/${name(id)}`);
  }
  rmSync(scratch, { recursive: true, force: true });
  const url = `https://github.com/${repo}/releases/download/${tag}/${zip}`;
  const problems = manifestProblems(texts, { id, version, url, sha256: hex.toUpperCase(), exe });
  if (problems.length) throw new Error(`the manifests do not match the release:\n  ${problems.join("\n  ")}`);
  // The URL itself, as winget will fetch it: the bytes behind it must be the release's.
  const fetched = join(out, "fetched.zip");
  must(ctx, ["curl", "-fsSL", "--proto", "=https", "-o", fetched, url], `downloading ${url}`);
  if (!ctx.dry && sha256Of(fetched) !== hex) throw new Error(`${url} serves bytes with another SHA-256 than the release's zip`);
  rmSync(fetched, { force: true });
  if (validateOn) wingetValidate(ctx, validateOn, join(out, dir), `winget-first-listing-${version}`);

  const listing: Listing = { id, version, tag, branch: `${id}-${version}`, dir, files, installerUrl: url, sha256: hex.toUpperCase(), upstream: reg.product.winget_upstream, fork: reg.product.winget_fork, validatedOn: validateOn };
  writeFileSync(join(out, "listing.json"), JSON.stringify(listing, null, 2) + "\n");
  return listing;
}

/** `winget validate` on a Windows host over ssh (its shell is PowerShell); the copy is removed afterwards. */
export function wingetValidate(ctx: Ctx, host: string, local: string, remote: string): void {
  must(ctx, ["ssh", host, `Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $HOME\\${remote}; New-Item -ItemType Directory $HOME\\${remote} | Out-Null`], `making ${remote} on ${host}`);
  must(ctx, ["scp", "-q", ...FILES.map(([, n]) => join(local, n(ctx.reg.product.winget_id))), `${host}:${remote}/`], `copying the manifests to ${host}`);
  // 0x8A150028 (-1978335192) is "validation succeeded with warnings"; the warnings are printed and must be none but the
  // schema header's (as release/msix.ps1 accepts).
  const r = ctx.run(["ssh", host, `$o = winget validate --manifest $HOME\\${remote} --disable-interactivity 2>&1 | Out-String; $c = $LASTEXITCODE; Remove-Item -Recurse -Force $HOME\\${remote}; Write-Output $o; exit $c`]);
  ctx.log(`winget validate on ${host}: exit ${r.code}\n${r.out.trim()}`);
  const warningsOnly = r.code === (0x8a150028 & 0xff); // ssh passes only the low 8 bits of PowerShell's exit code
  if (r.code !== 0 && !(warningsOnly && /schema/i.test(r.out) && !/error/i.test(r.out))) throw new Error(`winget validate on ${host} failed (exit ${r.code})`);
}

export function push(ctx: Ctx, l: Listing, files: Record<string, string>): string {
  const me = must(ctx, ["gh", "api", "user", "--jq", ".login"], "reading the token's account");
  const owner = l.fork.split("/")[0];
  if (!ctx.dry && me !== owner) throw new Error(`GH_TOKEN belongs to ${me}, not ${owner}, the fork's owner`);
  const state = upstreamState(ctx);
  if (state.listed.length) throw Object.assign(new Error(`${l.upstream} already lists ${l.id} (${state.listed.join(", ")}): later versions come from the bots`), { exit: NOTHING_TO_DO });
  if (state.openPr) throw Object.assign(new Error(`a pull request is already open: ${state.openPr}`), { exit: NOTHING_TO_DO });
  const fork = JSON.parse(must(ctx, ["gh", "api", `repos/${l.fork}`, "--jq", "{fork: .fork, parent: .parent.full_name}"], `reading ${l.fork}`) || "{}");
  if (!ctx.dry && (fork.fork !== true || fork.parent !== l.upstream)) throw new Error(`${l.fork} is not a fork of ${l.upstream}`);
  // The branch starts at upstream's master; a fork shares its parent's objects, and if GitHub still refuses the
  // commit, the fork's master is synced first (merge-upstream) and the branch starts there.
  const base = must(ctx, ["gh", "api", `repos/${l.upstream}/git/ref/heads/master`, "--jq", ".object.sha"], `reading ${l.upstream} master`);
  const mk = (sha: string) => ctx.run(["gh", "api", "-X", "POST", `repos/${l.fork}/git/refs`, "-f", `ref=refs/heads/${l.branch}`, "-f", `sha=${sha}`]);
  let made = mk(base);
  if (made.code !== 0 && /Object does not exist/i.test(made.out + made.err)) {
    must(ctx, ["gh", "api", "-X", "POST", `repos/${l.fork}/merge-upstream`, "-f", "branch=master"], `syncing ${l.fork} with ${l.upstream}`);
    made = mk(must(ctx, ["gh", "api", `repos/${l.fork}/git/ref/heads/master`, "--jq", ".object.sha"], `reading ${l.fork} master`));
  }
  if (made.code !== 0 && !/Reference already exists/i.test(made.out + made.err)) throw new Error(`creating ${l.branch} on ${l.fork} failed: ${(made.err || made.out).trim()}`);
  for (const path of l.files) {
    const prior = ctx.run(["gh", "api", `repos/${l.fork}/contents/${path}?ref=${l.branch}`, "--jq", ".sha"]);
    const sha = prior.code === 0 ? prior.out.trim() : "";
    const content = Buffer.from(files[path]).toString("base64");
    must(ctx, ["gh", "api", "-X", "PUT", `repos/${l.fork}/contents/${path}`, "-f", `message=New package: ${l.id} version ${l.version}`, "-f", `branch=${l.branch}`, "-f", `content=${content}`, ...(sha ? ["-f", `sha=${sha}`] : [])], `writing ${path}`);
  }
  return compareUrl(l);
}

export const prTitle = (l: Listing) => `New package: ${l.id} version ${l.version}`;
export function prBody(l: Listing, name: string): string {
  return [
    "## 📖 Description",
    "",
    `New package: ${name} (\`${l.id}\`) version ${l.version}, a dictation app. The installer is the release's own Windows zip (${l.installerUrl}), with a GitHub artifact attestation; the exe inside is installed as a portable app.`,
    "",
    "## ✅ Checklist",
    "",
    "- [ ] Signed the [Contributor License Agreement](https://cla.opensource.microsoft.com) (the company agrees when the policy bot asks: `cla`)",
    "- [ ] Linked to an issue (if applicable)",
    "",
    "## 📦 Manifest Checklist",
    "",
    "- [x] Checked that there aren't other open [pull requests](https://github.com/microsoft/winget-pkgs/pulls) for the same manifest update/change",
    "- [x] This PR only modifies one (1) manifest",
    `- [${l.validatedOn ? "x" : " "}] Validated manifest locally with \`winget validate --manifest <path>\``,
    "- [ ] Tested manifest locally with `winget install --manifest <path>`",
    "- [ ] Manifest conforms to the [1.28 schema](https://github.com/microsoft/winget-pkgs/tree/master/doc/manifest/schema/1.28.0) (it uses the 1.12 schema)",
    "",
  ].join("\n");
}
export function compareUrl(l: Listing): string {
  return `https://github.com/${l.upstream}/compare/master...${l.fork.replace("/", ":")}:${encodeURIComponent(l.branch)}`;
}

/** One mcp-drive step: open `url`, refuse unless signed in as `login`, run `act`, return what it returns. */
function step(url: string, login: string, act: string): object[] {
  const code = `async (page) => {
  await page.goto(${JSON.stringify(url)});
  const login = await page.locator('meta[name="user-login"]').getAttribute('content');
  if (login !== ${JSON.stringify(login)}) return JSON.stringify({ refused: 'signed in as ' + login + ', not ${login}' });
${act}
}`;
  return [{ tool: "browser_run_code_unsafe", args: { code }, max: 2000 }];
}

export function prSteps(l: Listing, name: string): object[] {
  const q = new URLSearchParams({ quick_pull: "1", title: prTitle(l), body: prBody(l, name) });
  return step(`${compareUrl(l)}?${q}`, l.fork.split("/")[0], `  await page.getByRole('button', { name: /^Create pull request$/ }).first().click();
  await page.waitForURL(/\\/pull\\/\\d+/, { timeout: 60000 });
  return JSON.stringify({ pr: page.url() });`);
}

export function claSteps(upstream: string, pr: number, login: string, company: string): object[] {
  const comment = `@microsoft-github-policy-service agree company="${company}"`;
  return step(`https://github.com/${upstream}/pull/${pr}`, login, `  // The bot's comment shows the template '@microsoft-github-policy-service agree [company="{your company}"]'; the PR body
  // also names the agreement, so only that template counts as asking.
  const asked = await page.getByText(/policy-service agree \\[company=/i).count();
  if (!asked) return JSON.stringify({ skipped: 'the policy bot has not asked on this pull request' });
  if (await page.getByText(${JSON.stringify(comment)}, { exact: false }).count()) return JSON.stringify({ skipped: 'already agreed on this pull request' });
  await page.locator('textarea[name="comment[body]"]').last().fill(${JSON.stringify(comment)});
  await page.getByRole('button', { name: /^Comment$/ }).last().click();
  await page.waitForTimeout(3000);
  return JSON.stringify({ commented: ${JSON.stringify(comment)} });`);
}

export const issueTitle = (id: string) => `[Add Package]: ${id}`;
export function issueBody(reg: Registry, version: string): string {
  const id = reg.product.winget_id;
  const repo = repoOf(reg);
  return [
    `PackageIdentifier in pkgs: [${id}](https://github.com/${reg.product.winget_upstream}/tree/master/${manifestDir(id, version)})`,
    `Recentmost version to have a known installer: [${version}](https://github.com/${repo}/releases/tag/${tagOf(reg, version)})`,
    "Covered by other pkgs update bots: No.",
    "",
    "### Technical details",
    `* Every release is a GitHub release of ${repo} tagged \`${reg.tags.windows.replace("{version}", "<version>")}\`; the installer is the asset \`${assetName(reg, "windows.zip", "<version>")}\` (a zip holding \`${reg.product.id_name}.exe\`, installed as a portable app), listed in the release's \`SHA256SUMS\` and carrying a GitHub artifact attestation.`,
    `* The latest release is GitHub's /releases/latest; no pre-releases are published.`,
    "* We (the publisher) made the first listing and would be glad for Dumplings to carry the later versions.",
  ].join("\n");
}

export function issueSteps(reg: Registry, version: string, login: string): object[] {
  const title = issueTitle(reg.product.winget_id);
  const q = new URLSearchParams({ title, body: issueBody(reg, version) });
  const search = `https://github.com/${DUMPLINGS}/issues?q=${encodeURIComponent(`"${title}" in:title`)}`;
  return step(search, login, `  const existing = await page.getByRole('link', { name: ${JSON.stringify(title)} }).count();
  if (existing) return JSON.stringify({ skipped: 'an issue with this title exists', url: page.url() });
  await page.goto(${JSON.stringify(`https://github.com/${DUMPLINGS}/issues/new?${q}`)});
  await page.getByRole('button', { name: /^(Create|Submit new issue)$/ }).first().click();
  await page.waitForURL(/\\/issues\\/\\d+/, { timeout: 60000 });
  return JSON.stringify({ issue: page.url() });`);
}

/** The Anthelion shard (shards/json/<id>.json), the fallback if Dumplings declines: a PR to UnownPlain/anthelion. */
export function anthelionShard(reg: Registry): string {
  const tag = reg.tags.windows; // Anthelion fills {version} itself
  return JSON.stringify({
    $schema: "https://anthelion.unownplain.dev/schema.json",
    strategy: "github-release",
    github: { owner: reg.product.owner, repo: reg.product.repo },
    urls: [`https://github.com/${repoOf(reg)}/releases/download/${tag}/${assetName(reg, "windows.zip", "{version}")}`],
  }, null, "\t") + "\n";
}

function drive(ctx: Ctx, out: string, steps: object[], email: string, apply: boolean): number {
  const file = join(out, "steps.json");
  writeFileSync(file, JSON.stringify(steps, null, 2) + "\n");
  const root = must(ctx, ["cc-plugin-root", "chrome-profiles"], "finding the chrome-profiles plugin");
  const argv = ["bun", join(root, "scripts", "mcp-drive.ts"), "ext", email, file];
  if (!apply) {
    ctx.log(`steps written to ${file}; run with --apply, or: ${argv.join(" ")}`);
    return 0;
  }
  const r = ctx.run(argv);
  ctx.log(r.out.trim());
  if (r.code !== 0 || /"refused"/.test(r.out)) {
    ctx.log(`mcp-drive failed (exit ${r.code}) ${r.err.trim()}`);
    return 1;
  }
  return 0;
}

export function check(ctx: Ctx, version: string, on: string | null): boolean {
  const id = ctx.reg.product.winget_id;
  const { listed, openPr } = upstreamState(ctx);
  const has = listed.includes(version);
  ctx.log(`${ctx.reg.product.winget_upstream}: ${listed.length ? `lists ${listed.join(", ")}` : "does not list it"}${openPr ? `; open pull request ${openPr}` : ""}`);
  if (on) {
    const r = ctx.run(["ssh", on, `winget source update --disable-interactivity | Out-Null; winget show --id ${id} --exact --source winget --versions --disable-interactivity; winget search ${ctx.reg.product.name} --source msstore --disable-interactivity`]);
    ctx.log(`winget on ${on} (exit ${r.code}):\n${r.out.trim()}`);
  }
  ctx.log(has ? `${id} ${version}: listed` : `${id} ${version}: not listed yet`);
  return has;
}

export const SPEC = {
  name: "release/winget-first-listing.ts",
  commands: {
    prepare: { args: ["--version X.Y.Z", "--out DIR", "[--validate-on SSH_HOST]"], effect: "reads the release; writes DIR/manifests/... and DIR/listing.json; with --validate-on runs winget validate on that Windows host" },
    push: { args: ["--dir DIR", "[--dry-run]"], effect: "with GH_TOKEN = the fork owner's fine-grained token: the manifests on branch <id>-<version> of product.winget_fork; prints the compare URL" },
    pr: { args: ["--dir DIR", "--chrome-profile EMAIL", "[--apply]"], effect: "opens the pull request on product.winget_upstream in the web UI of that Chrome profile (must be signed in as the fork's owner)" },
    cla: { args: ["--pr N", "--chrome-profile EMAIL", "[--apply]"], effect: "posts the Microsoft CLA agreement comment, only if the policy bot asked" },
    bots: { args: ["--dir DIR", "--chrome-profile EMAIL", "[--apply]"], effect: "files the Dumplings [Add Package] issue; writes the Anthelion shard to DIR/anthelion/" },
    check: { args: ["--version X.Y.Z", "[--on SSH_HOST]"], effect: "read-only: is the version listed in winget-pkgs; with --on, winget show on that host" },
    spec: { args: [], effect: "prints this JSON" },
  },
  exit: { "0": "ok", "1": "failed", "3": "nothing to do", "64": "usage" },
};

function flag(args: string[], name: string): string | null {
  const i = args.indexOf(name);
  if (i < 0) return null;
  const v = args[i + 1];
  if (v === undefined || v.startsWith("--")) throw new Error(`${name} needs a value`);
  return v;
}

async function main(argv: string[]): Promise<number> {
  const [cmd, ...rest] = argv;
  if (cmd === "spec") {
    console.log(JSON.stringify(SPEC, null, 2));
    return 0;
  }
  const dry = rest.includes("--dry-run");
  const ctx: Ctx = { reg: loadRegistry(WORKSPACE), run: dry ? dryRun(console.log) : realRun, log: console.log, dry };
  const login = ctx.reg.product.winget_fork.split("/")[0];
  if (cmd === "prepare") {
    const version = flag(rest, "--version");
    const out = flag(rest, "--out");
    if (!version || !out) return usage();
    const l = prepare(ctx, version, out, flag(rest, "--validate-on"));
    console.log(`ready: ${l.files.length} manifests under ${join(out, l.dir)}; installer ${l.installerUrl} (SHA-256 ${l.sha256})${l.validatedOn ? `; winget validate passed on ${l.validatedOn}` : "; winget validate not run (--validate-on)"}`);
    return 0;
  }
  if (cmd === "push") {
    const dir = flag(rest, "--dir");
    if (!dir) return usage();
    if (!dry && !process.env.GH_TOKEN) throw new Error("GH_TOKEN is not set: run through `vault run <scope> -- ...` with the fork owner's fine-grained token");
    const l = listingOf(dir);
    const files = Object.fromEntries(l.files.map((p) => [p, readFileSync(join(dir, p), "utf8")]));
    console.log(`pushed to ${l.fork} ${l.branch}; compare: ${push(ctx, l, files)}`);
    return 0;
  }
  const email = flag(rest, "--chrome-profile");
  const apply = rest.includes("--apply");
  if (cmd === "pr") {
    const dir = flag(rest, "--dir");
    if (!dir || !email) return usage();
    const l = listingOf(dir);
    const { listed, openPr } = upstreamState(ctx);
    if (listed.length || openPr) {
      console.error(`nothing to do: ${listed.length ? `already listed (${listed.join(", ")})` : `open pull request ${openPr}`}`);
      return NOTHING_TO_DO;
    }
    return drive(ctx, dir, prSteps(l, ctx.reg.product.name), email, apply);
  }
  if (cmd === "cla") {
    const pr = Number(flag(rest, "--pr"));
    if (!pr || !email) return usage();
    return drive(ctx, mkdtempSync(join(tmpdir(), "winget-cla-")), claSteps(ctx.reg.product.winget_upstream, pr, login, ctx.reg.product.publisher), email, apply);
  }
  if (cmd === "bots") {
    const dir = flag(rest, "--dir");
    if (!dir || !email) return usage();
    const l = listingOf(dir);
    if (!upstreamState(ctx).listed.includes(l.version)) {
      console.error(`${l.id} ${l.version} is not in ${l.upstream} yet: file the bot request after the listing merged`);
      return 1;
    }
    mkdirSync(join(dir, "anthelion", "shards", "json"), { recursive: true });
    writeFileSync(join(dir, "anthelion", "shards", "json", `${l.id}.json`), anthelionShard(ctx.reg));
    return drive(ctx, dir, issueSteps(ctx.reg, l.version, login), email, apply);
  }
  if (cmd === "check") {
    const version = flag(rest, "--version");
    if (!version) return usage();
    return check(ctx, version, flag(rest, "--on")) ? 0 : 1;
  }
  return usage();
}

const listingOf = (dir: string): Listing => JSON.parse(readFileSync(join(dir, "listing.json"), "utf8"));

function usage(): number {
  console.error("usage: bun release/winget-first-listing.ts prepare|push|pr|cla|bots|check ... | spec (see the header)");
  return 64;
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    console.error(`release/winget-first-listing: ${e instanceof Error ? e.message : e}`);
    process.exit((e as { exit?: number }).exit ?? 1);
  }
}

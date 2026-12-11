#!/usr/bin/env bun
/**
 * check.ts -- the privacy check: nothing personal and no secret goes into this repository. The git hooks
 * (tool/hooks) run it before every commit and push, and the release workflow runs it on the commit it releases.
 *
 *   tool/privacy-check                        every tracked file as staged (what the next commit holds)
 *   tool/privacy-check --staged               only the files the next commit adds or changes (the pre-commit hook)
 *   tool/privacy-check --rev <commit>         the whole tree of a commit (the pre-push hook, the release)
 *   tool/privacy-check --dir <folder>         every file under a folder
 *     [--commit-message <file>]               also screen a commit message
 *     [--json]                                the whole result as JSON
 *   tool/privacy-check --help=json
 *
 * The layers are layers.ts's: file-type, template, exact-match, detect-secrets, gitleaks, trufflehog. Everyone runs
 * all of them but exact-match, which needs a maintainer's own customization files: a maintainer names them once per
 * clone (`git config --add privacy.exactSource ~/.config/dictation`, one value per file or folder), and from then on
 * every run screens for them too. A named source that cannot be read is an error, never a skip.
 *
 * Exit 0: every layer that ran passed with zero findings. 1: findings. 2: a layer could not run (a missing scanner,
 * an unreadable list). 64: a bad argument. Output names the file, the line and the class, never the value.
 */
import { mkdtempSync, rmSync, readFileSync, existsSync, lstatSync, mkdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { homedir, tmpdir } from "node:os";
import { spawnSync } from "node:child_process";
import type { Finding } from "./finding.ts";
import { buildView, detectSecretsLayer, exactLayer, gitleaksLayer, loadCtx, loadPublicPolicy, templateLayer, trufflehogLayer, type Layer, type LayerResult } from "./layers.ts";

export interface CheckResult {
  ok: boolean;
  files: number;
  layers: LayerResult[];
  findings: Finding[];
}

/** Runs every layer over one folder. With no exact-match sources the layer is skipped (outside contributors). */
export function runCheck(opts: { dir: string; commitMessage?: string; exactSources: string[]; policy?: string }): CheckResult {
  const pol = loadPublicPolicy(opts.policy);
  const view = mkdtempSync(join(tmpdir(), "privacy-check-view-"));
  try {
    const { files, layer: fileType } = buildView(opts.dir, view, opts.commitMessage);
    const { ctx, error } = loadCtx(pol.templates);
    const exact: Layer = opts.exactSources.length
      ? exactLayer({ ...pol.exact, sources: opts.exactSources, optional_sources: [] }, view, ctx)
      : { res: { layer: "exact-match", status: "skipped", findings: 0, detail: "maintainers only: this clone names no privacy.exactSource" }, findings: [] };
    const all = [fileType, templateLayer(pol.templates, view, ctx, error), exact, detectSecretsLayer(pol.scanners, pol.templates, view), gitleaksLayer(pol.scanners, view), trufflehogLayer(pol.scanners, view)];
    const layers = all.map((l) => l.res);
    return { ok: layers.every((l) => l.status === "pass" || l.status === "skipped"), files, layers, findings: all.flatMap((l) => l.findings) };
  } finally {
    rmSync(view, { recursive: true, force: true });
  }
}

const git = (args: string[], input?: string) => {
  const r = spawnSync("git", args, { encoding: "utf8", input, maxBuffer: 256 * 1024 * 1024 });
  if (r.status !== 0) throw new Error(`git ${args[0]}: ${(r.stderr || "").trim().split("\n").pop()}`);
  return r.stdout;
};

/** The maintainer's exact-match sources from this clone's git config, "~/" expanded. */
export function exactSources(): string[] {
  const r = spawnSync("git", ["config", "--get-all", "privacy.exactSource"], { encoding: "utf8" });
  return r.status === 0 ? r.stdout.split("\n").filter(Boolean).map((p) => (p.startsWith("~/") ? join(homedir(), p.slice(2)) : resolve(p))) : [];
}

/** Writes the files to check into a scratch folder and returns the folder that stands for the current one. */
function materialize(mode: { staged?: boolean; rev?: string }, scratch: string): string {
  const prefix = git(["rev-parse", "--show-prefix"]).trim();
  if (mode.rev) {
    const tar = spawnSync("git", ["archive", "--format=tar", `${mode.rev}:${prefix}`], { maxBuffer: 1024 * 1024 * 1024 });
    if (tar.status !== 0) throw new Error(`git archive ${mode.rev}: ${tar.stderr.toString().trim().split("\n").pop()}`);
    const x = spawnSync("tar", ["-x", "-C", scratch], { input: tar.stdout });
    if (x.status !== 0) throw new Error(`tar: ${x.stderr.toString().trim()}`);
    return scratch;
  }
  const paths = mode.staged ? git(["diff", "--cached", "--name-only", "-z", "--diff-filter=ACMR", "--relative"]) : git(["ls-files", "-z", "--cached"]);
  if (paths) git(["checkout-index", "-z", "--stdin", `--prefix=${scratch}/`], paths);
  const dir = join(scratch, prefix);
  mkdirSync(dir, { recursive: true });
  return dir;
}

const FLAGS = {
  staged: "only the files the next commit adds or changes, as staged",
  rev: "the whole tree of this commit (at the current folder)",
  dir: "every file under this folder",
  "commit-message": "a file holding a commit message, screened as one more text",
  json: "print the whole result as JSON (masked matches only)",
};

if (import.meta.main) {
  const argv = Bun.argv.slice(2);
  if (argv.includes("--help=json")) {
    console.log(JSON.stringify({ command: "tool/privacy-check", flags: FLAGS, config: { "privacy.exactSource": "git config, repeatable: a maintainer's customization file or folder for the exact-match layer" }, exit: { 0: "every layer that ran passed, zero findings", 1: "findings", 2: "a layer could not run", 64: "a bad argument" } }));
    process.exit(0);
  }
  const o: Record<string, string> = {};
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i].replace(/^--/, "");
    if (!(k in FLAGS)) {
      console.error(`privacy-check: unknown argument ${argv[i]} (see --help=json)`);
      process.exit(64);
    }
    o[k] = k === "json" || k === "staged" ? "1" : (argv[++i] ?? "");
  }
  if ([o.staged, o.rev, o.dir].filter(Boolean).length > 1) {
    console.error("privacy-check: give one of --staged, --rev and --dir");
    process.exit(64);
  }
  if (o.dir && !(existsSync(o.dir) && lstatSync(o.dir).isDirectory())) {
    console.error(`privacy-check: no such folder ${o.dir}`);
    process.exit(64);
  }
  const scratch = mkdtempSync(join(tmpdir(), "privacy-check-tree-"));
  let r: CheckResult;
  try {
    const dir = o.dir ? resolve(o.dir) : materialize({ staged: !!o.staged, rev: o.rev }, scratch);
    r = runCheck({ dir, commitMessage: o["commit-message"] ? readFileSync(o["commit-message"], "utf8") : undefined, exactSources: exactSources() });
  } catch (e) {
    console.error(`privacy-check: ${(e as Error).message}`);
    process.exit(2);
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
  if (o.json) console.log(JSON.stringify(r, null, 1));
  else {
    for (const f of r.findings) console.log(`${f.layer.padEnd(14)}  ${f.file}:${f.line}  ${f.cls}  ${f.masked}`);
    for (const l of r.layers) console.error(`${l.status.toUpperCase().padEnd(7)}  ${l.layer.padEnd(14)}  ${l.findings} finding(s)${l.detail ? `  (${l.detail})` : ""}`);
    console.error(`privacy-check: ${r.files} files: ${r.ok ? "ZERO findings" : "REFUSED: fix each finding in the source (CONTRIBUTING.md § Keep personal data out)"}`);
  }
  process.exit(r.ok ? 0 : r.layers.some((l) => l.status === "error") ? 2 : 1);
}

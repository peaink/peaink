#!/usr/bin/env bun
/**
 * release/check.ts: the checks that keep the product's version in one place (release/README.md § Versioning).
 *
 *   bun release/check.ts members            every product crate (crates/*) is in release-plz.toml (the product's version
 *                                           group, or `release = false`) and inherits the workspace version; members
 *                                           under tool/ (harnesses) need no entry
 *   bun release/check.ts tag <vX.Y.Z>       the tag equals Cargo.toml's [workspace.package] version; prints the version
 *   bun release/check.ts notes <X.Y.Z>      release/notes/v<X.Y.Z>.md holds a narrative paragraph and at least four bullets
 *   bun release/check.ts version            prints the workspace version
 *   bun release/check.ts spec | --help=json every command as JSON
 * Exit codes: 0 ok · 1 a check failed · 64 usage. Run from the workspace root (the folder holding Cargo.toml).
 *
 * The local gate runs `members`; the release workflow runs `tag` before building (a tag that disagrees with the
 * manifest builds nothing) and `notes` before tagging (a release without its narrative is never tagged).
 */

import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

export const GROUP = "product";
export const TAG_PREFIX = "v";

interface PlzPackage {
  name: string;
  version_group?: string;
  release?: boolean;
  git_tag_enable?: boolean;
  git_tag_name?: string;
}
interface Plz {
  workspace?: Record<string, unknown>;
  package?: PlzPackage[];
}
interface Manifest {
  workspace?: { members?: string[]; package?: { version?: string } };
  package?: { name?: string; version?: string | { workspace?: boolean } };
}

const toml = <T>(path: string): T => Bun.TOML.parse(readFileSync(path, "utf8")) as T;

export function workspaceVersion(root: string): string {
  const v = toml<Manifest>(join(root, "Cargo.toml")).workspace?.package?.version;
  if (!v || !/^\d+\.\d+\.\d+$/.test(v)) throw new Error(`Cargo.toml: [workspace.package] version must be X.Y.Z, not ${v ?? "missing"}`);
  return v;
}

/** The workspace's members as { name, inherits }: the package name and whether it says version.workspace = true. */
export function members(root: string): { dir: string; name: string; inherits: boolean }[] {
  const dirs = toml<Manifest>(join(root, "Cargo.toml")).workspace?.members ?? [];
  return dirs.map((dir) => {
    const m = toml<Manifest>(join(root, dir, "Cargo.toml"));
    const v = m.package?.version;
    return { dir, name: m.package?.name ?? "", inherits: typeof v === "object" && v?.workspace === true };
  });
}

/** Every problem with release-plz.toml against the workspace; empty when it is right. */
export function memberProblems(root: string): string[] {
  const plz = toml<Plz>(join(root, "release-plz.toml"));
  const out: string[] = [];
  if (plz.workspace?.git_only !== true) out.push("release-plz.toml: [workspace] git_only must be true (versions come from the v* tags)");
  if (plz.workspace?.git_release_enable !== false) out.push("release-plz.toml: [workspace] git_release_enable must be false (the release workflow creates the release)");
  const byName = new Map((plz.package ?? []).map((p) => [p.name, p]));
  const ws = members(root);
  for (const m of ws) {
    // Members under tool/ are harnesses a checkout may add (a device's validation tool); the product is crates/*, and
    // only a product crate needs a release-plz.toml entry.
    if (m.dir.startsWith("tool/") && !byName.has(m.name)) continue;
    const p = byName.get(m.name);
    if (!p) {
      out.push(`${m.dir}: package ${m.name} is not in release-plz.toml (add it to version_group "${GROUP}", or release = false)`);
      continue;
    }
    if (p.release === false) continue;
    if (p.version_group !== GROUP) out.push(`release-plz.toml: ${m.name} must be in version_group "${GROUP}" or say release = false`);
    if (p.git_tag_name !== `${TAG_PREFIX}{{ version }}`) out.push(`release-plz.toml: ${m.name} needs git_tag_name = "${TAG_PREFIX}{{ version }}" (how release-plz finds the last release)`);
    if (!m.inherits) out.push(`${m.dir}/Cargo.toml: ${m.name} must say version.workspace = true (one version for the product)`);
  }
  for (const name of byName.keys()) if (!ws.some((m) => m.name === name)) out.push(`release-plz.toml: ${name} is not a workspace member`);
  const taggers = (plz.package ?? []).filter((p) => p.git_tag_enable === true);
  if (taggers.length !== 1) out.push(`release-plz.toml: exactly one package creates the tag (git_tag_enable = true), not ${taggers.length}`);
  return out;
}

export function tagProblem(root: string, tag: string): string | null {
  const v = workspaceVersion(root);
  return tag === `${TAG_PREFIX}${v}` ? null : `tag ${tag} does not match Cargo.toml's version ${v} (expected ${TAG_PREFIX}${v})`;
}

/** The release-notes doctrine: a narrative paragraph (the why) and at least four point-form bullets. */
export function notesProblem(root: string, version: string): string | null {
  const f = join(root, "release", "notes", `${TAG_PREFIX}${version}.md`);
  if (!existsSync(f)) return `${f} is missing: write the release's narrative and bullets before the release is tagged`;
  const lines = readFileSync(f, "utf8").split("\n");
  const bullets = lines.filter((l) => /^\s*[-*] \S/.test(l)).length;
  const narrative = lines.some((l) => l.trim().length >= 80 && !/^\s*([-*#>|]|\d+\.)/.test(l));
  if (!narrative) return `${f}: no narrative paragraph (one unbroken line of prose saying why this release exists)`;
  if (bullets < 4) return `${f}: ${bullets} bullet(s); the release-notes doctrine asks for at least four`;
  return null;
}

function fail(msg: string): never {
  console.error(`release/check: ${msg}`);
  process.exit(1);
}

const SPEC = {
  name: "release/check.ts",
  exit: { 0: "ok", 1: "a check failed", 64: "usage" },
  commands: {
    members: { args: [], does: "every workspace member is in release-plz.toml and product crates inherit the workspace version" },
    tag: { args: ["<vX.Y.Z>"], does: "the tag equals the workspace version; prints the version" },
    notes: { args: ["<X.Y.Z>"], does: "release/notes/v<X.Y.Z>.md has a narrative paragraph and at least four bullets" },
    version: { args: [], does: "prints the workspace version" },
    spec: { args: [], does: "this JSON" },
  },
};

if (import.meta.main) {
  const [cmd, arg] = process.argv.slice(2);
  const root = process.cwd();
  try {
    if (cmd === "spec" || cmd === "--help=json") console.log(JSON.stringify(SPEC, null, 2));
    else if (cmd === "members") {
      const p = memberProblems(root);
      if (p.length) fail(`\n  ${p.join("\n  ")}`);
      console.log(`release/check: ${members(root).length} workspace members, version ${workspaceVersion(root)}, release-plz.toml covers them`);
    } else if (cmd === "tag" && arg) {
      const p = tagProblem(root, arg);
      if (p) fail(p);
      console.log(workspaceVersion(root));
    } else if (cmd === "notes" && arg) {
      const p = notesProblem(root, arg);
      if (p) fail(p);
      console.log(`release/check: release/notes/${TAG_PREFIX}${arg}.md ok`);
    } else if (cmd === "version") console.log(workspaceVersion(root));
    else {
      console.error("usage: bun release/check.ts members | tag <vX.Y.Z> | notes <X.Y.Z> | version | spec");
      process.exit(64);
    }
  } catch (e) {
    fail((e as Error).message);
  }
}

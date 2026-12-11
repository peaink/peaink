#!/usr/bin/env bun
/**
 * release/tool.ts: install the release's outside tools at their pinned version and SHA-256 (release/tools.toml), so the
 * workflow and the local rehearsal run the same bytes.
 *
 *   bun release/tool.ts install <name>... --dir <bin>   download, check the SHA-256, unpack the binary into <bin>
 *                                                      (rcodesign: cargo install from the pinned commit, --locked)
 *   bun release/tool.ts hash <name> [--arch A]          download and print the SHA-256 (to move a pin)
 *   bun release/tool.ts list [--json] | spec
 * Exit codes: 0 ok · 1 failed (a checksum mismatch included) · 64 usage.
 */

import { createHash } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export interface Tool {
  name: string;
  version?: string;
  url?: string;
  arch?: Record<string, string>;
  sha256?: Record<string, string>;
  bin?: string;
  lib?: string;
  git?: string;
  rev?: string;
  package?: string;
  features?: string[];
}

export const TOOLS_FILE = join(import.meta.dir, "tools.toml");

export function loadTools(file = TOOLS_FILE): Tool[] {
  const t = Bun.TOML.parse(readFileSync(file, "utf8")) as Record<string, Omit<Tool, "name">>;
  return Object.entries(t).map(([name, v]) => ({ name, ...v }));
}

/** The machine's architecture in the names tools.toml uses. */
export function hostArch(): string {
  const a = process.arch;
  if (a === "x64") return "x86_64";
  if (a === "arm64") return "aarch64";
  throw new Error(`unsupported architecture ${a}`);
}

/** The download URL and expected SHA-256 for one tool on one architecture. */
export function resolve(t: Tool, arch: string): { url: string; sha256: string } {
  if (!t.url || !t.version || !t.arch || !t.sha256) throw new Error(`${t.name}: not a download (no url, version, arch, sha256)`);
  const a = t.arch[arch];
  const sha256 = t.sha256[arch];
  if (!a || !sha256) throw new Error(`${t.name}: no build for ${arch} (tools.toml has ${Object.keys(t.arch).join(", ")})`);
  if (!/^[0-9a-f]{64}$/.test(sha256)) throw new Error(`${t.name}: sha256 for ${arch} is not 64 hex digits`);
  return { url: t.url.replaceAll("{version}", t.version).replaceAll("{arch}", a), sha256 };
}

const sha256Of = (buf: Uint8Array) => createHash("sha256").update(buf).digest("hex");

function run(cmd: string[], cwd?: string) {
  const r = Bun.spawnSync(cmd, { cwd, stdout: "inherit", stderr: "inherit" });
  if (r.exitCode !== 0) throw new Error(`${cmd.join(" ")}: exit ${r.exitCode}`);
}

/** Every regular file under dir, depth first. */
function walk(dir: string): string[] {
  return readdirSync(dir).flatMap((n) => {
    const p = join(dir, n);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}

async function download(url: string): Promise<Uint8Array> {
  const res = await fetch(url, { redirect: "follow" });
  if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
  return new Uint8Array(await res.arrayBuffer());
}

export async function install(t: Tool, dir: string, arch: string): Promise<string> {
  mkdirSync(dir, { recursive: true });
  if (t.git) {
    if (!t.rev || !/^[0-9a-f]{40}$/.test(t.rev)) throw new Error(`${t.name}: rev must be a 40-hex commit`);
    const root = mkdtempSync(join(tmpdir(), `tool-${t.name}-`));
    const cmd = ["cargo", "install", "--locked", "--git", t.git, "--rev", t.rev, "--root", root, t.package ?? t.name];
    if (t.features?.length) cmd.push("--features", t.features.join(","));
    run(cmd);
    const out = join(dir, t.bin ?? t.name);
    copyFileSync(join(root, "bin", t.bin ?? t.name), out);
    chmodSync(out, 0o755);
    rmSync(root, { recursive: true, force: true });
    return out;
  }
  const { url, sha256 } = resolve(t, arch);
  const buf = await download(url);
  const got = sha256Of(buf);
  if (got !== sha256) throw new Error(`${t.name}: ${url} has SHA-256 ${got}, tools.toml pins ${sha256}; refused`);
  const work = mkdtempSync(join(tmpdir(), `tool-${t.name}-`));
  const archive = join(work, "download.tar.gz");
  writeFileSync(archive, buf);
  run(["tar", "-xzf", archive, "-C", work]);
  const want = t.bin ?? t.lib;
  if (!want) throw new Error(`${t.name}: tools.toml names neither bin nor lib`);
  const found = walk(work).find((p) => p.endsWith(`/${want}`));
  if (!found) throw new Error(`${t.name}: ${want} is not in ${url}`);
  const out = join(dir, want);
  copyFileSync(found, out);
  chmodSync(out, t.bin ? 0o755 : 0o644);
  rmSync(work, { recursive: true, force: true });
  return out;
}

const SPEC = {
  name: "release/tool.ts",
  file: "release/tools.toml",
  exit: { 0: "ok", 1: "failed (a checksum mismatch included)", 64: "usage" },
  commands: {
    install: { args: ["<name>...", "--dir <bin>", "[--arch x86_64|aarch64]"], does: "download, verify SHA-256, unpack (or cargo install a pinned commit)" },
    hash: { args: ["<name>", "[--arch A]"], does: "print the SHA-256 of the pinned URL's file" },
    list: { args: ["[--json]"], does: "the pinned tools" },
    spec: { args: [], does: "this JSON" },
  },
};

if (import.meta.main) {
  const args = process.argv.slice(2);
  const flag = (n: string) => {
    const i = args.indexOf(n);
    if (i < 0) return undefined;
    const v = args[i + 1];
    args.splice(i, 2);
    return v;
  };
  const dir = flag("--dir");
  const arch = flag("--arch") ?? hostArch();
  const json = args.includes("--json");
  const [cmd, ...names] = args.filter((a) => a !== "--json");
  const tools = loadTools();
  const byName = (n: string) => {
    const t = tools.find((x) => x.name === n);
    if (!t) throw new Error(`no tool ${n} in tools.toml (${tools.map((x) => x.name).join(", ")})`);
    return t;
  };
  try {
    if (cmd === "spec" || cmd === "--help=json") console.log(JSON.stringify(SPEC, null, 2));
    else if (cmd === "list") console.log(json ? JSON.stringify(tools, null, 2) : tools.map((t) => `${t.name} ${t.version ?? t.rev}`).join("\n"));
    else if (cmd === "install" && names.length && dir) {
      for (const n of names) console.log(`${n}: ${await install(byName(n), dir, arch)}`);
    } else if (cmd === "hash" && names.length === 1) {
      const t = byName(names[0]);
      if (!t.url || !t.version || !t.arch?.[arch]) throw new Error(`${t.name}: no download for ${arch}`);
      const url = t.url.replaceAll("{version}", t.version).replaceAll("{arch}", t.arch[arch]);
      console.log(`${sha256Of(await download(url))}  ${url}`);
    } else {
      console.error("usage: bun release/tool.ts install <name>... --dir <bin> [--arch A] | hash <name> [--arch A] | list [--json] | spec");
      process.exit(64);
    }
  } catch (e) {
    console.error(`release/tool: ${(e as Error).message}`);
    process.exit(1);
  }
}

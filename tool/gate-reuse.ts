#!/usr/bin/env bun
// gate-reuse -- reuse a gate's passing run when nothing it reads has changed (owner, 2026-12-13: "reuse a pass when
// the inputs match").
//
//   bun tool/gate-reuse.ts run UNIT [--units FILE]... [--units-only] [--full] [--salt S] -- CMD...
//   bun tool/gate-reuse.ts fingerprint UNIT [--units FILE]... [--rev REV] [--json]
//   bun tool/gate-reuse.ts status [UNIT...] [--units FILE]... [--json]
//   bun tool/gate-reuse.ts lint [--units FILE]...
//   bun tool/gate-reuse.ts replay [--units FILE]... [--since ISO] [--until ISO] [--runs FILE] [--json]
//   bun tool/gate-reuse.ts ledger-path
//
// WHY: the gate-time log of 2026-12-06..13 held 306 runs, 11.1 hours, that repeated a tier on a branch where it had
// just passed, mostly after a rebase onto a main that had moved somewhere the gate never reads. A gate's result is a
// function of what it reads, so it is keyed by a fingerprint of exactly that:
//   * a unit is one gate (a tier of one system) in a units file (TOML; gate-units.toml beside this file, more with
//     --units or DICTATION_GATE_UNITS, colon-separated): its input set, its tool set, the environment variables that
//     change what it runs (its own `env` and every units file's `[env] runs`), and the units whose pass also satisfies
//     it (a release tier satisfies its smoke tier);
//   * an input set: tracked paths (a leading `/` is the repository root, anything else is relative to the units file),
//     the roots of the moon projects carrying a tag (the gate runs their tasks), excluded globs, and a Cargo refinement:
//     a workspace member outside the dependency closure of the packages the gate builds (cargo metadata, per target)
//     counts by its Cargo.toml alone. The units file itself and this tool are always inputs;
//   * a tool set: commands whose output and exit code name the toolchain (rustc, cargo-xwin, Wine, the test machine's
//     packages, the OS);
//   * the fingerprint: SHA-256 over every input's git object id and path (from the commit's tree, `git ls-tree`), the
//     tool outputs, those variables' values and the salt (the extra arguments a caller passed).
// `run` looks the fingerprint up in the pass ledger; on a match it prints `UNIT: reused pass from <commit> at <time>:
// inputs unchanged` and exits 0 without running anything; otherwise it runs CMD through gate-summary.ts (the full
// output into a log file, a short summary printed; --verbose streams it too) and, when CMD exits 0 and the inputs
// still have the same fingerprint, records the pass. A failed, killed or interrupted run is never recorded, so never
// reused. An uncommitted change in an input, a variable in the unit's no_reuse_env, a tool set that cannot run or a
// missing moon/cargo means no fingerprint: the gate runs and nothing is recorded. --full (or DICTATION_GATE_FULL=1)
// runs and records whatever the ledger holds. `status` is the merge rule's check: every unit named (default: all) has a
// pass at the current fingerprint, else exit 1.
// The ledger lives beside the gate-time log, shared by every worktree and never committed:
// $(git rev-parse --git-common-dir)/inkwire-gate-times/passes.jsonl (DICTATION_GATE_PASSES overrides the file); one
// JSON line per pass or reuse: unit, fingerprint, commit, branch, host, time, wall seconds.
// `lint` checks the units against the build graph (every path exists, a satisfying unit shares the inputs, no
// include_str!/include_bytes! of a closure crate reads into an excluded member, every path a `covers` script copies or
// reads through its variable is an input, every variable of the project's prefixes a script of an input set or a tool
// command reads is declared in an `[env]` table: see "environment variables" below). `replay` measures what reuse would have saved on the gate-time log.
import { appendFileSync, existsSync, mkdirSync, readFileSync, realpathSync } from "node:fs";
import { dirname, isAbsolute, join, posix, relative, resolve } from "node:path";
import { hostname } from "node:os";
import { createHash } from "node:crypto";
import { captureRun } from "./gate-summary";
import { envNames, envVar, PREFIXES } from "./lib/env";

type Rec = Record<string, unknown>;
export interface Cover { file: string; var: string; base: string; ignore: string[] }
export interface InputSet {
  name: string; file: string; moon_tag?: string; paths: string[]; exclude: string[];
  cargo?: { manifest: string; packages: string[]; targets: string[] }; covers: Cover[]; extended_by?: string[];
}
export interface ToolSet { name: string; file: string; cmds: string[] }
export interface Unit {
  name: string; file: string; inputs: string; tools: string; env: string[]; no_reuse_env: string[];
  satisfied_by: string[]; labels: string[]; tier_end_label?: string;
}
/** The units files' `[env]` tables, merged: what each variable a gate's scripts read does to a run. */
export interface EnvDecl {
  /** it changes what a gate runs: its value is part of every unit's fingerprint */
  runs: string[];
  /** it points a gate at something outside its inputs (a binary): when set, the gate runs and records nothing */
  no_reuse: string[];
  /** it does not change what runs (where output goes, a lock, a cache), with the reason */
  ignore: Record<string, string>;
  /** the units file each declaration is in, by variable */
  where: Map<string, string[]>;
}
export interface Config { root: string; files: string[]; units: Map<string, Unit>; inputs: Map<string, InputSet>; tools: Map<string, ToolSet>; env: EnvDecl }
export type Fp = { ok: true; fingerprint: string; inputs_hash: string; tools_hash: string; files: number } | { ok: false; reason: string };

const HERE = realpathSync(import.meta.dir);
const sha256 = (s: string) => createHash("sha256").update(s).digest("hex");
function git(root: string, args: string[]): { code: number; out: string } {
  const p = Bun.spawnSync(["git", ...args], { cwd: root, stdout: "pipe", stderr: "pipe" });
  return { code: p.exitCode ?? 1, out: p.stdout.toString() };
}
function flags(args: string[], name: string): string[] {
  const out: string[] = [];
  args.forEach((a, i) => {
    if (a === name && args[i + 1] !== undefined) out.push(args[i + 1]);
  });
  return out;
}
const flag = (args: string[], name: string) => flags(args, name).at(-1);

/** The repository the gate runs in: the current directory's (callers run from inside the checkout they gate). */
export function repoRoot(dir = process.cwd()): string {
  const r = git(dir, ["rev-parse", "--show-toplevel"]);
  if (r.code !== 0) throw new Error(`gate-reuse: ${dir} is not in a git work tree`);
  return r.out.trim();
}

/** A path in a units file: `/x` is the repository's x, anything else is relative to the units file. Repo-relative, no trailing slash ("" is the root). */
export function repoPath(spec: string, fileDir: string, root: string): string {
  const abs = spec.startsWith("/") ? join(root, spec.slice(1)) : resolve(fileDir, spec);
  const rel = relative(root, abs).split("\\").join("/");
  if (rel.startsWith("..") || isAbsolute(rel)) throw new Error(`gate-reuse: ${spec} (in ${fileDir}) is outside the repository`);
  return rel.replace(/\/+$/, "");
}

export function loadConfig(files: string[], root = repoRoot()): Config {
  const cfg: Config = { root, files: [], units: new Map(), inputs: new Map(), tools: new Map(), env: { runs: [], no_reuse: [], ignore: {}, where: new Map() } };
  const extends_: { name: string; file: string; paths: string[]; exclude: string[] }[] = [];
  const load = (f0: string) => {
    const file = realpathSync(resolve(f0)); // the repository root is a real path (git's), so this must be one too
    if (cfg.files.includes(file)) return;
    cfg.files.push(file);
    const t = Bun.TOML.parse(readFileSync(file, "utf8")) as Rec;
    const dir = dirname(file);
    const P = (s: string) => repoPath(s, dir, root);
    const add = <T>(m: Map<string, T>, kind: string, name: string, v: T) => {
      if (m.has(name)) throw new Error(`gate-reuse: ${kind} ${name} is defined twice (${file})`);
      m.set(name, v);
    };
    for (const [name, v] of Object.entries((t.inputs ?? {}) as Record<string, Rec>)) {
      // `extend = true`: more paths and exclusions for a set another units file defines (a project's own file,
      // which may name what the file defining the set cannot, adds to it)
      if (v.extend === true) {
        extends_.push({ name, file, paths: ((v.paths ?? []) as string[]).map(P), exclude: ((v.exclude ?? []) as string[]).map(P) });
        continue;
      }
      const c = v.cargo as Rec | undefined;
      add(cfg.inputs, "inputs", name, {
        name, file, moon_tag: v.moon_tag as string | undefined,
        paths: ((v.paths ?? []) as string[]).map(P),
        exclude: ((v.exclude ?? []) as string[]).map(P),
        cargo: c ? { manifest: P(String(c.manifest)), packages: (c.packages ?? []) as string[], targets: (c.targets ?? []) as string[] } : undefined,
        covers: ((v.covers ?? []) as Rec[]).map((x) => ({ file: P(String(x.file)), var: String(x.var), base: P(String(x.base ?? ".")), ignore: ((x.ignore ?? []) as string[]) })),
      });
    }
    const e = (t.env ?? {}) as Rec;
    const note = (n: string) => cfg.env.where.set(envCanon(n), [...(cfg.env.where.get(envCanon(n)) ?? []), file]);
    for (const n of (e.runs ?? []) as string[]) (cfg.env.runs.push(envCanon(n)), note(n));
    for (const n of (e.no_reuse ?? []) as string[]) (cfg.env.no_reuse.push(envCanon(n)), note(n));
    for (const [n, why] of Object.entries((e.ignore ?? {}) as Record<string, string>)) ((cfg.env.ignore[envCanon(n)] = String(why)), note(n));
    for (const [name, v] of Object.entries((t.tools ?? {}) as Record<string, Rec>)) add(cfg.tools, "tools", name, { name, file, cmds: (v.cmds ?? []) as string[] });
    for (const [name, v] of Object.entries((t.unit ?? {}) as Record<string, Rec>)) {
      add(cfg.units, "unit", name, {
        name, file, inputs: String(v.inputs), tools: String(v.tools ?? ""), env: (v.env ?? []) as string[],
        no_reuse_env: (v.no_reuse_env ?? []) as string[], satisfied_by: (v.satisfied_by ?? []) as string[],
        labels: (v.labels ?? []) as string[], tier_end_label: v.tier_end_label as string | undefined,
      });
    }
  };
  for (const f of files) load(f);
  // Every moon project a set's tag names may hold a gate-units.toml at its root: its units and extensions load too
  // (the build graph says which files there are; nothing here names them).
  for (let i = 0; i < 4; i++) {
    const before = cfg.files.length;
    for (const set of [...cfg.inputs.values()]) {
      if (!set.moon_tag) continue;
      for (const p of moonSources(root, set.moon_tag)) if (existsSync(join(root, p, "gate-units.toml"))) load(join(root, p, "gate-units.toml"));
    }
    if (cfg.files.length === before) break;
  }
  for (const e of extends_) {
    const set = cfg.inputs.get(e.name);
    if (!set) throw new Error(`gate-reuse: ${e.file} extends the input set ${e.name}, which no units file defines`);
    set.paths.push(...e.paths);
    set.exclude.push(...e.exclude);
    set.extended_by = [...(set.extended_by ?? []), e.file];
  }
  return cfg;
}

export function unitFiles(args: string[]): string[] {
  const extra = (envVar("DICTATION_GATE_UNITS") ?? "").split(":").filter(Boolean);
  // --units-only: no default file (the tests' own repositories)
  return [...(args.includes("--units-only") ? [] : [join(HERE, "gate-units.toml")]), ...extra, ...flags(args, "--units")];
}

// ---- inputs ------------------------------------------------------------------------------------------------------

const memo = new Map<string, unknown>();
function cached<T>(key: string, f: () => T): T {
  if (!memo.has(key)) memo.set(key, f());
  return memo.get(key) as T;
}

/** Every source folder of the moon projects tagged `tag` (moon's own project graph). */
export function moonSources(root: string, tag: string): string[] {
  const r = moonQuery(root, tag);
  return typeof r === "string" ? [] : r;
}
/** The roots of the moon projects tagged `tag`, nested roots folded into their parent. */
export function moonRoots(root: string, tag: string): string[] | string {
  const src = moonQuery(root, tag);
  if (typeof src === "string") return src;
  return src.filter((s) => !src.some((o) => o !== s && (o === "" || o === "." || s.startsWith(o + "/"))));
}
function moonQuery(root: string, tag: string): string[] | string {
  return cached(`moon:${root}:${tag}`, () => {
    const p = Bun.spawnSync(["moon", "query", "projects", `tag=${tag}`], { cwd: root, stdout: "pipe", stderr: "pipe" });
    if (p.exitCode !== 0) return `moon query projects failed (${p.stderr.toString().trim().split("\n").at(-1) ?? p.exitCode})`;
    try {
      const src = ((JSON.parse(p.stdout.toString()).projects ?? []) as Rec[]).map((x) => String(x.source).replace(/\/+$/, "")).toSorted();
      if (!src.length) return `no moon project carries the tag ${tag}`;
      return src;
    } catch {
      return "moon query projects printed no JSON";
    }
  });
}

/** Workspace members outside the closure of `packages` (all dependency kinds, for every target): their folders, repo-relative. */
export function cargoExcluded(root: string, c: NonNullable<InputSet["cargo"]>): string[] | string {
  return cached(`cargo:${root}:${JSON.stringify(c)}`, () => {
    const manifest = join(root, c.manifest);
    const keep = new Set<string>();
    let members: { id: string; dir: string; name: string }[] = [];
    for (const target of c.targets.length ? c.targets : [""]) {
      const base = ["cargo", "metadata", "--format-version", "1", "--locked", "--manifest-path", manifest, ...(target ? ["--filter-platform", target] : [])];
      let p = Bun.spawnSync([...base, "--offline"], { cwd: root, stdout: "pipe", stderr: "pipe", env: { ...process.env, RUSTC_WRAPPER: "" } });
      if (p.exitCode !== 0) p = Bun.spawnSync(base, { cwd: root, stdout: "pipe", stderr: "pipe", env: { ...process.env, RUSTC_WRAPPER: "" } });
      if (p.exitCode !== 0) return `cargo metadata failed for ${c.manifest} ${target}`.trim();
      const m = JSON.parse(p.stdout.toString());
      const pkgs = new Map<string, Rec>((m.packages as Rec[]).map((x) => [String(x.id), x]));
      members = (m.workspace_members as string[]).map((id) => ({ id, name: String(pkgs.get(id)?.name), dir: relative(root, dirname(String(pkgs.get(id)?.manifest_path))) }));
      const deps = new Map<string, string[]>(((m.resolve?.nodes ?? []) as Rec[]).map((n) => [String(n.id), ((n.deps ?? []) as Rec[]).map((d) => String(d.pkg))]));
      const stack = members.filter((x) => c.packages.includes(x.name)).map((x) => x.id);
      const missing = c.packages.filter((n) => !members.some((x) => x.name === n));
      if (missing.length) return `no workspace member named ${missing.join(", ")} in ${c.manifest}`;
      while (stack.length) {
        const id = stack.pop()!;
        if (keep.has(id)) continue;
        keep.add(id);
        stack.push(...(deps.get(id) ?? []));
      }
    }
    return members.filter((x) => !keep.has(x.id)).map((x) => x.dir).toSorted();
  });
}

export interface Resolved { specs: string[]; keep: (path: string) => boolean; keepGlob: (path: string) => boolean }
export function resolveInputs(cfg: Config, set: InputSet): Resolved | string {
  const specs = new Set<string>(set.paths);
  // the units files that define the set and its units, and this tool (a tool outside the repository, as in its tests, is not)
  const own = [set.file, ...(set.extended_by ?? []), ...[...cfg.units.values()].filter((u) => u.inputs === set.name).map((u) => u.file)];
  for (const f of [...own, join(HERE, "gate-reuse.ts"), join(HERE, "lib", "env.ts"), join(HERE, "lib", "brand.ts")]) {
    const rel = relative(cfg.root, f).split("\\").join("/");
    if (!rel.startsWith("..") && !isAbsolute(rel)) specs.add(rel);
  }
  if (set.moon_tag) {
    const r = moonRoots(cfg.root, set.moon_tag);
    if (typeof r === "string") return r;
    for (const x of r) specs.add(x);
  }
  let excluded: string[] = [];
  if (set.cargo) {
    const r = cargoExcluded(cfg.root, set.cargo);
    if (typeof r === "string") return r;
    excluded = r;
  }
  const globs = set.exclude.map((g) => new Bun.Glob(g));
  const keepGlob = (p: string) => !globs.some((g) => g.match(p));
  const keep = (p: string) => keepGlob(p) && !excluded.some((d) => p.startsWith(d + "/") && p !== `${d}/Cargo.toml`);
  return { specs: [...specs].toSorted(), keep, keepGlob };
}

const pathspecs = (specs: string[]) => (specs.includes("") ? [] : ["--", ...specs]);

/** Every input file at `rev`: "mode oid path" lines, sorted (ls-tree's order). */
export function treeLines(root: string, rev: string, r: Resolved): string[] | string {
  const out = git(root, ["ls-tree", "-r", "-z", "--full-tree", rev, ...pathspecs(r.specs)]);
  if (out.code !== 0) return `git ls-tree ${rev} failed`;
  return out.out.split("\0").filter(Boolean).map((l) => {
    const [meta, path] = l.split("\t");
    const [mode, , oid] = meta.split(" ");
    return { mode, oid, path };
  }).filter((e) => r.keep(e.path)).map((e) => `${e.mode} ${e.oid} ${e.path}`);
}

/** The first input with an uncommitted change (modified, staged, deleted or untracked), if any. */
export function dirtyInput(root: string, r: Resolved): string | undefined {
  const out = git(root, ["status", "--porcelain=v1", "-z", "--untracked-files=all", ...pathspecs(r.specs)]);
  const ents = out.out.split("\0").filter(Boolean);
  for (let i = 0; i < ents.length; i++) {
    const e = ents[i];
    const path = e.slice(3);
    if (e[0] === "R" || e[0] === "C") i++; // the rename's source follows
    if (r.keep(path)) return path;
  }
  return undefined;
}

export function toolsHash(cfg: Config, unit: Unit): string {
  if (!unit.tools) return sha256("no tools");
  const t = cfg.tools.get(unit.tools)!;
  const parts = t.cmds.map((cmd) => {
    const p = Bun.spawnSync(["sh", "-c", cmd], { cwd: dirname(t.file), stdout: "pipe", stderr: "pipe", timeout: 120_000 });
    return `${cmd}\0${p.stdout.toString().trim()}\0${p.stderr.toString().trim()}\0exit ${p.exitCode ?? "signal"}`;
  });
  return sha256(parts.join("\n"));
}

// ---- environment variables: which ones change what a gate runs -------------------------------------------------------
// A gate's scripts read settings from the caller's environment (item 596: DICTATION_GATE_LINUX=0 drops the Linux smoke
// from the Mac tier, and a pass recorded so was reused for a full run). Every variable of the project's prefixes that
// an input set's scripts read is declared in a units file's `[env]` table: `runs` (it changes what runs: its value is
// part of every unit's fingerprint, as a unit's own `env` is), `no_reuse` (it points the gate at a binary outside its
// inputs: when set, the gate runs and records nothing, as a unit's `no_reuse_env`) or `ignore` (it does not: where
// output goes, a lock, a cache; with the reason). `lint` finds the reads in the scripts (envReads: shell, TypeScript,
// Python and Swift; not Rust, whose variables are the app's settings, which the suites set themselves) and fails on
// one not declared. And a variable of the project's prefixes that is set when a fingerprint is taken but that no units
// file declares means no fingerprint (the gate runs, nothing is recorded), so what lint cannot see is never reused.

/** This tool's and its harness's own controls (gate-reuse.ts, gate-summary.ts, gate-time.ts): they say how a gate is
 * logged, timed and reused, never what it runs. */
export const HARNESS_ENV: Record<string, string> = {
  DICTATION_GATE_FULL: "runs the gate whatever the ledger holds; the pass is recorded at the same fingerprint",
  DICTATION_GATE_PASSES: "where the pass ledger is",
  DICTATION_GATE_UNITS: "more units files to load; their units are named by name",
  DICTATION_GATE_REUSE_DEBUG: "prints the fingerprint",
  DICTATION_GATE_LOG: "set by gate-summary.ts for a nested gate: its output goes to the outer log",
  DICTATION_GATE_LOG_DIR: "where gate-summary.ts keeps its logs",
  DICTATION_GATE_VERBOSE: "streams the full output as well as the summary",
  DICTATION_GATE_TIME: "set by gate-time.ts for the commands it times, so they do not log twice",
  DICTATION_GATE_TIMES: "where the gate-time log is",
};

/** `name` under the newest prefix (DICTATION_X for INKWIRE_X), as units files declare it. */
export const envCanon = (name: string) => envNames(name)[0];
const PFX = `(?:${PREFIXES.join("|")})[A-Z0-9_]*[A-Z0-9]`;
const READS: Record<string, RegExp[]> = {
  sh: [new RegExp(`\\$\\{?(${PFX})`, "g")],
  ts: [new RegExp(`\\b(?:envVar|envNames)\\(\\s*["'\`](${PFX})["'\`]`, "g"), new RegExp(`\\b(?:process|Bun)\\.env(?:\\.|\\[\\s*["'\`])(${PFX})\\b`, "g"), new RegExp(`\\$\\{?(${PFX})`, "g")],
  py: [new RegExp(`\\b(?:environ(?:\\.get)?|get(?:env))\\s*[\\[(]\\s*["'](${PFX})["']`, "g")],
  swift: [new RegExp(`\\benvironment\\[\\s*"(${PFX})"`, "g")],
};
/** The language a gate script is read as, by its name and first line; undefined: not a script lint scans (Rust and
 * the docs: the app's settings, which the suites set themselves). */
export function scriptKind(path: string, firstLine: string): keyof typeof READS | undefined {
  if (/\.(sh|bash|zsh|ya?ml)$/.test(path)) return "sh";
  if (/\.(ts|tsx|js|mjs|cjs)$/.test(path)) return "ts";
  if (path.endsWith(".py")) return "py";
  if (path.endsWith(".swift")) return "swift";
  if (/\/[^./]+$|^[^./]+$/.test(path) && firstLine.startsWith("#!")) return /\b(bun|node|deno)\b/.test(firstLine) ? "ts" : /python/.test(firstLine) ? "py" : "sh";
  return undefined;
}
/** The project's variables a script reads (under any era's prefix, named as declared: DICTATION_X). */
export function envReads(text: string, kind: keyof typeof READS): string[] {
  const out = new Set<string>();
  for (const re of READS[kind]) for (const m of text.matchAll(re)) out.add(envCanon(m[1]));
  return [...out].toSorted();
}
/** The variables whose values are part of `unit`'s fingerprint: its own `env`, then every `[env] runs`. */
export function unitEnv(cfg: Config, unit: Unit): string[] {
  return [...new Set([...unit.env.map(envCanon), ...cfg.env.runs.toSorted()])];
}
/** What `unit` declares about variables: fingerprinted, no-reuse or ignored (the harness's own among them). */
function declaredFor(cfg: Config, unit: Unit): Set<string> {
  return new Set([...unitEnv(cfg, unit), ...unit.no_reuse_env.map(envCanon), ...cfg.env.no_reuse, ...Object.keys(cfg.env.ignore), ...Object.keys(HARNESS_ENV)]);
}
/** Every variable some loaded units file (or the harness) declares. */
function declaredAnywhere(cfg: Config): Set<string> {
  const d = new Set([...cfg.env.runs, ...cfg.env.no_reuse, ...Object.keys(cfg.env.ignore), ...Object.keys(HARNESS_ENV)]);
  for (const u of cfg.units.values()) for (const n of [...u.env, ...u.no_reuse_env]) d.add(envCanon(n));
  return d;
}
/** The first variable of the project's prefixes set (non-empty) in `env` that no units file declares, if any. */
export function undeclaredSet(cfg: Config, env: Record<string, string | undefined>): string | undefined {
  const d = declaredAnywhere(cfg);
  return Object.keys(env).toSorted().find((k) => PREFIXES.some((p) => k.startsWith(p) && k.length > p.length) && (env[k] ?? "") !== "" && !d.has(envCanon(k)));
}

export interface FpOpts { rev?: string; salt?: string; toolsHash?: string; env?: Record<string, string | undefined> }
export function fingerprint(cfg: Config, unitName: string, o: FpOpts = {}): Fp {
  const unit = cfg.units.get(unitName);
  if (!unit) return { ok: false, reason: `no unit ${unitName} (units: ${[...cfg.units.keys()].join(", ")})` };
  const set = cfg.inputs.get(unit.inputs);
  if (!set) return { ok: false, reason: `unit ${unitName} names no input set ${unit.inputs}` };
  if (unit.tools && !cfg.tools.has(unit.tools)) return { ok: false, reason: `unit ${unitName} names no tool set ${unit.tools}` };
  const env = o.env ?? process.env;
  const blocked = [...unit.no_reuse_env, ...cfg.env.no_reuse].find((n) => (envVar(n, env) ?? "") !== "");
  if (blocked) return { ok: false, reason: `${blocked} is set` };
  const unknown = undeclaredSet(cfg, env);
  if (unknown) return { ok: false, reason: `${unknown} is set and no units file declares it ([env] runs, no_reuse or ignore), so it may change what runs` };
  const r = resolveInputs(cfg, set);
  if (typeof r === "string") return { ok: false, reason: r };
  if (!o.rev) {
    const d = dirtyInput(cfg.root, r);
    if (d) return { ok: false, reason: `uncommitted change in an input: ${d}` };
  }
  const lines = treeLines(cfg.root, o.rev ?? "HEAD", r);
  if (typeof lines === "string") return { ok: false, reason: lines };
  const inputs_hash = sha256(lines.join("\n"));
  const tools_hash = o.toolsHash ?? (o.rev ? sha256("replay: tools not probed") : toolsHash(cfg, unit));
  const envPart = unitEnv(cfg, unit).map((n) => `${n}=${envVar(n, env) ?? ""}`).join("\n");
  const fp = sha256(["gate-reuse/1", inputs_hash, tools_hash, envPart, o.salt ?? ""].join("\n")).slice(0, 24);
  return { ok: true, fingerprint: fp, inputs_hash, tools_hash, files: lines.length };
}

// ---- the ledger --------------------------------------------------------------------------------------------------

export function ledgerPath(root = repoRoot()): string {
  const set = envVar("DICTATION_GATE_PASSES");
  if (set) return set;
  const common = git(root, ["rev-parse", "--path-format=absolute", "--git-common-dir"]).out.trim();
  return join(common || join(root, ".build"), "inkwire-gate-times", "passes.jsonl");
}
export function readLedger(file: string): Rec[] {
  if (!existsSync(file)) return [];
  return readFileSync(file, "utf8").split("\n").filter(Boolean).flatMap((l) => {
    try {
      return [JSON.parse(l) as Rec];
    } catch {
      return [];
    }
  });
}
/** The latest recorded pass of `unit` (or of a unit that satisfies it) at fingerprint `fp`. */
export function findPass(ledger: Rec[], unit: Unit, fp: string): Rec | undefined {
  const ok = new Set([unit.name, ...unit.satisfied_by]);
  return ledger.findLast((r) => r.event === "pass" && r.fingerprint === fp && ok.has(String(r.unit)));
}
function append(file: string, rec: Rec) {
  mkdirSync(dirname(file), { recursive: true });
  appendFileSync(file, JSON.stringify(rec) + "\n");
}
function head(root: string) {
  return {
    commit: git(root, ["rev-parse", "--short=12", "HEAD"]).out.trim(),
    branch: git(root, ["rev-parse", "--abbrev-ref", "HEAD"]).out.trim(),
  };
}

// ---- commands ----------------------------------------------------------------------------------------------------

async function run(args: string[]): Promise<number> {
  const sep = args.indexOf("--");
  const opts = sep < 0 ? args : args.slice(0, sep);
  const cmd = sep < 0 ? [] : args.slice(sep + 1);
  const unitName = opts[0];
  if (!unitName || unitName.startsWith("-") || !cmd.length) {
    console.error("usage: gate-reuse run UNIT [--units FILE]... [--full] [--verbose] [--salt S] -- CMD...");
    return 64;
  }
  const cfg = loadConfig(unitFiles(opts));
  const unit = cfg.units.get(unitName);
  if (!unit) {
    console.error(`gate-reuse: no unit ${unitName} (units: ${[...cfg.units.keys()].join(", ")})`);
    return 64;
  }
  const full = opts.includes("--full") || envVar("DICTATION_GATE_FULL") === "1";
  const salt = flag(opts, "--salt") ?? "";
  const ledger = ledgerPath(cfg.root);
  const fp0 = fingerprint(cfg, unitName, { salt });
  if (envVar("DICTATION_GATE_REUSE_DEBUG") === "1") console.error(`gate-reuse: ${unitName}: ${JSON.stringify(fp0)}`);
  if (fp0.ok && !full) {
    const p = findPass(readLedger(ledger), unit, fp0.fingerprint);
    if (p) {
      console.error(`${unitName}: reused pass from ${p.commit} at ${p.at}: inputs unchanged`);
      append(ledger, { v: 1, event: "reuse", at: new Date().toISOString(), unit: unitName, fingerprint: fp0.fingerprint, from_at: p.at, from_unit: p.unit, from_commit: p.commit, host: hostname().split(".")[0], ...head(cfg.root) });
      return 0;
    }
  }
  const t0 = performance.now();
  const startedAt = new Date().toISOString();
  // The full output goes to a log file; the caller sees gate-summary.ts's short summary (item 592).
  const code = await captureRun(unitName, cmd, { verbose: opts.includes("--verbose") });
  if (code === 0 && fp0.ok) {
    // Recorded only if the inputs are what they were when the run started (no commit, checkout or edit meanwhile).
    const fp1 = fingerprint(cfg, unitName, { salt, toolsHash: fp0.tools_hash });
    if (fp1.ok && fp1.fingerprint === fp0.fingerprint) {
      append(ledger, { v: 1, event: "pass", at: startedAt, unit: unitName, fingerprint: fp0.fingerprint, inputs_hash: fp0.inputs_hash, tools_hash: fp0.tools_hash, files: fp0.files, full, host: hostname().split(".")[0], ...head(cfg.root), wall_s: +((performance.now() - t0) / 1000).toFixed(1) });
    }
  }
  return code;
}

function fingerprintCmd(args: string[]): number {
  const unitName = args[0];
  const cfg = loadConfig(unitFiles(args));
  const fp = fingerprint(cfg, unitName, { rev: flag(args, "--rev"), salt: flag(args, "--salt") });
  if (args.includes("--json")) console.log(JSON.stringify({ unit: unitName, ...fp }));
  else console.log(fp.ok ? `${unitName} ${fp.fingerprint} (${fp.files} files)` : `${unitName}: no fingerprint: ${fp.reason}`);
  return fp.ok ? 0 : 1;
}

function status(args: string[]): number {
  const cfg = loadConfig(unitFiles(args));
  const named = args.filter((a, i) => !a.startsWith("-") && args[i - 1] !== "--units");
  const units = named.length ? named : [...cfg.units.keys()];
  const ledger = readLedger(ledgerPath(cfg.root));
  const rows = units.map((u) => {
    const fp = fingerprint(cfg, u);
    const unit = cfg.units.get(u);
    const p = fp.ok && unit ? findPass(ledger, unit, fp.fingerprint) : undefined;
    return { unit: u, fingerprint: fp.ok ? fp.fingerprint : null, pass: p ? `${p.unit} ${p.commit} at ${p.at}` : null, reason: fp.ok ? undefined : fp.reason };
  });
  if (args.includes("--json")) console.log(JSON.stringify(rows, null, 1));
  else for (const r of rows) console.log(`${r.pass ? "PASS" : "NONE"}  ${r.unit}  ${r.fingerprint ?? "-"}  ${r.pass ?? r.reason ?? "no pass at this fingerprint"}`);
  return rows.every((r) => r.pass) ? 0 : 1;
}

/** Path-shaped tokens `$VAR/x`, `${VAR}/x` (and `$VAR/./x`) in a script. */
export function coveredTokens(text: string, v: string): string[] {
  const re = new RegExp(`\\$\\{?${v}\\}?/(?:\\./)?([A-Za-z0-9_.@+-][A-Za-z0-9_./@+-]*)`, "g");
  return [...new Set([...text.matchAll(re)].map((m) => m[1].replace(/[./-]+$/, "")))].filter(Boolean);
}

export function lint(cfg: Config): string[] {
  const errs: string[] = [];
  const files = new Set(git(cfg.root, ["ls-files"]).out.split("\n").filter(Boolean));
  const exists = (p: string) => p === "" || files.has(p) || [...files].some((f) => f.startsWith(p + "/"));
  for (const u of cfg.units.values()) {
    if (!cfg.inputs.has(u.inputs)) errs.push(`unit ${u.name}: no input set ${u.inputs}`);
    if (u.tools && !cfg.tools.has(u.tools)) errs.push(`unit ${u.name}: no tool set ${u.tools}`);
    for (const s of u.satisfied_by) {
      const o = cfg.units.get(s);
      if (!o) errs.push(`unit ${u.name}: satisfied_by names no unit ${s}`);
      else if (o.inputs !== u.inputs || o.tools !== u.tools || unitEnv(cfg, o).join() !== unitEnv(cfg, u).join()) errs.push(`unit ${u.name}: ${s} has other inputs, tools or env, so its pass can never match`);
    }
  }
  for (const [n, files] of cfg.env.where) {
    const kinds = [cfg.env.runs.includes(n) && "runs", cfg.env.no_reuse.includes(n) && "no_reuse", n in cfg.env.ignore && "ignore"].filter(Boolean);
    if (kinds.length > 1 || files.length > 1) errs.push(`[env]: ${n} is declared more than once (${kinds.join(", ")}; ${[...new Set(files)].map((f) => relative(cfg.root, f)).join(", ")})`);
    if (n in cfg.env.ignore && !cfg.env.ignore[n].trim()) errs.push(`[env]: ignore ${n} gives no reason`);
    if (!PREFIXES.some((p) => n.startsWith(p))) errs.push(`[env]: ${n} is not a variable of the project's prefixes (${PREFIXES.join(", ")})`);
  }
  for (const set of cfg.inputs.values()) {
    for (const p of set.paths) if (!exists(p)) errs.push(`inputs ${set.name}: ${p || "/"} is not tracked`);
    const r = resolveInputs(cfg, set);
    if (typeof r === "string") {
      errs.push(`inputs ${set.name}: ${r}`);
      continue;
    }
    const inSpecs = (p: string) => r.specs.some((s) => s === "" || p === s || p.startsWith(s + "/"));
    const inSet = (p: string) => inSpecs(p) && r.keep(p);
    // a script's paths: the Cargo refinement is derived and checked above, so only the listed paths and globs count here
    const listed = (p: string) => inSpecs(p) && r.keepGlob(p);
    // A closure crate must not read a file the refinement dropped (include_str!, include_bytes!, #[path]).
    if (set.cargo) {
      const excl = cargoExcluded(cfg.root, set.cargo);
      if (Array.isArray(excl)) {
        for (const f of files) {
          if (!f.endsWith(".rs") || !inSet(f)) continue;
          const text = readFileSync(join(cfg.root, f), "utf8");
          for (const m of text.matchAll(/(?:include_(?:str|bytes)!\s*\(\s*(?:concat!\s*\(\s*env!\s*\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*,\s*)?|#\[path\s*=\s*)"([^"]+)"/g)) {
            const rel = m[1].startsWith("/") ? m[1].slice(1) : m[1];
            const target = posix.normalize(posix.join(posix.dirname(f), rel));
            if (files.has(target) && !inSet(target)) errs.push(`inputs ${set.name}: ${f} reads ${target}, which the input set leaves out`);
          }
          // a build script's declared reads: cargo:rerun-if-changed=PATH, relative to the crate
          if (f.endsWith("/build.rs")) {
            for (const m of text.matchAll(/rerun-if-changed=([^"{}\s]+)/g)) {
              const target = posix.normalize(posix.join(posix.dirname(f), m[1]));
              if (exists(target) && !inSet(target)) errs.push(`inputs ${set.name}: ${f} reads ${target}, which the input set leaves out`);
            }
          }
        }
      }
    }
    // Every variable the set's scripts (and its units' tool commands) read is declared for every unit on the set.
    const reads = new Map<string, string>(); // variable -> the first file reading it
    for (const f of [...files].toSorted()) {
      if (!inSet(f)) continue;
      const abs = join(cfg.root, f);
      let text = "";
      try {
        text = readFileSync(abs, "utf8");
      } catch {
        continue; // a tracked file deleted in the work tree
      }
      const kind = scriptKind(f, text.slice(0, text.indexOf("\n") + 1 || text.length));
      if (kind) for (const n of envReads(text, kind)) if (!reads.has(n)) reads.set(n, f);
    }
    const missing = new Map<string, string[]>(); // "variable\0file" -> the units that do not declare it
    for (const u of [...cfg.units.values()].filter((x) => x.inputs === set.name)) {
      const declared = declaredFor(cfg, u);
      const mine = new Map(reads);
      const t = u.tools ? cfg.tools.get(u.tools) : undefined;
      for (const c of t?.cmds ?? []) for (const n of envReads(c, "sh")) if (!mine.has(n)) mine.set(n, `${relative(cfg.root, t!.file)} [tools.${t!.name}]`);
      for (const [n, f] of mine) if (!declared.has(n)) missing.set(`${n}\0${f}`, [...(missing.get(`${n}\0${f}`) ?? []), u.name]);
    }
    for (const [k, us] of missing) {
      const [n, f] = k.split("\0");
      errs.push(`inputs ${set.name}: ${f} reads ${n}, which no [env] table declares (runs, no_reuse or ignore; units ${us.join(", ")})`);
    }
    for (const c of set.covers) {
      if (!files.has(c.file)) {
        errs.push(`inputs ${set.name}: covers ${c.file}, which is not tracked`);
        continue;
      }
      const ig = c.ignore.map((g) => new Bun.Glob(g));
      for (const tok of coveredTokens(readFileSync(join(cfg.root, c.file), "utf8"), c.var)) {
        if (ig.some((g) => g.match(tok))) continue;
        const p = posix.normalize(posix.join(c.base, tok));
        const under = [...files].filter((f) => f.startsWith(p + "/"));
        const covered = files.has(p) ? listed(p) : under.length > 0 && under.every(listed);
        if (exists(p) && !covered) errs.push(`inputs ${set.name}: ${c.file} uses $${c.var}/${tok} (${p}), which is not an input`);
      }
    }
  }
  return errs;
}

// ---- replay: what reuse would have saved on the gate-time log -----------------------------------------------------

export function gateTimesPath(root: string): string {
  const set = envVar("DICTATION_GATE_TIMES");
  if (set) return set;
  const common = git(root, ["rev-parse", "--path-format=absolute", "--git-common-dir"]).out.trim();
  return join(common, "inkwire-gate-times", "runs.jsonl");
}

export interface ReplayRow { label: string; unit?: string; sha: string; branch: string; dirty: boolean; exit: number; wall_s: number; started_at: string }
export function replayRows(rows: ReplayRow[], keyOf: (r: ReplayRow) => string | null, units: Map<string, Unit>) {
  // repeats: per branch and label in time order, a run whose previous run passed (gate-time ledger's definition)
  const sorted = rows.toSorted((a, b) => a.started_at.localeCompare(b.started_at));
  const prev = new Map<string, ReplayRow>();
  const passes = new Map<string, Set<string>>(); // label -> keys it passed at
  const tally = { runs: 0, run_h: 0, repeats: 0, repeat_h: 0, step: { runs: 0, h: 0, repeats: 0, repeat_h: 0 }, tier: { runs: 0, h: 0, repeats: 0, repeat_h: 0 } };
  const byUnit = new Map<string, typeof tally.step & { label_runs: number; label_repeats: number }>();
  const labelOf = (u: Unit | undefined, label: string) => (u ? [label, ...u.satisfied_by.flatMap((s) => units.get(s)?.labels ?? [])] : [label]);
  for (const r of sorted) {
    const k = `${r.branch}|${r.label}`;
    const isRepeat = prev.has(k) && prev.get(k)!.exit === 0;
    prev.set(k, r);
    const key = r.dirty ? null : keyOf(r);
    const unit = r.unit ? units.get(r.unit) : undefined;
    const h = r.wall_s / 3600;
    const step = key !== null && labelOf(unit, r.label).some((l) => passes.get(l)?.has(key));
    const end = unit?.tier_end_label;
    const tier = step && (!end || end === r.label || (passes.get(end)?.has(key) ?? false));
    tally.runs++; tally.run_h += h;
    if (isRepeat) { tally.repeats++; tally.repeat_h += h; }
    for (const [ok, t] of [[step, tally.step], [tier, tally.tier]] as const) {
      if (!ok) continue;
      t.runs++; t.h += h;
      if (isRepeat) { t.repeats++; t.repeat_h += h; }
    }
    const u = byUnit.get(r.label) ?? { runs: 0, h: 0, repeats: 0, repeat_h: 0, label_runs: 0, label_repeats: 0 };
    u.label_runs++; if (isRepeat) u.label_repeats++;
    if (tier) { u.runs++; u.h += h; if (isRepeat) { u.repeats++; u.repeat_h += h; } }
    byUnit.set(r.label, u);
    // a run that would have been reused never ran; a run that ran and passed is recorded
    if (!tier && r.exit === 0 && key !== null) (passes.get(r.label) ?? passes.set(r.label, new Set()).get(r.label)!).add(key);
  }
  return { tally, byLabel: Object.fromEntries(byUnit) };
}

const f1 = (x: number) => x.toFixed(1);

function replay(args: string[]): number {
  const cfg = loadConfig(unitFiles(args));
  const since = flag(args, "--since") ?? "2026-12-06T00:00:00Z";
  const until = flag(args, "--until") ?? "9999";
  const file = flag(args, "--runs") ?? gateTimesPath(cfg.root);
  const unitOfLabel = new Map<string, string>();
  for (const u of cfg.units.values()) for (const l of u.labels) if (!unitOfLabel.has(l)) unitOfLabel.set(l, u.name);
  const rows: ReplayRow[] = readFileSync(file, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l) as Rec)
    .filter((r) => String(r.started_at) >= since && String(r.started_at) < until)
    .map((r) => {
      const g = (r.git ?? {}) as Rec;
      return { label: String(r.label), unit: unitOfLabel.get(String(r.label)), sha: String(g.sha), branch: String(g.branch), dirty: Boolean(g.dirty), exit: Number(r.exit), wall_s: Number(r.wall_s ?? 0), started_at: String(r.started_at) };
    });
  const keys = new Map<string, string | null>();
  const keyOf = (r: ReplayRow) => {
    if (!r.unit) return null;
    const k = `${r.unit}@${r.sha}`;
    if (!keys.has(k)) {
      const fp = fingerprint(cfg, r.unit, { rev: r.sha, env: {} });
      keys.set(k, fp.ok ? fp.inputs_hash : null);
    }
    return keys.get(k)!;
  };
  const res = replayRows(rows, keyOf, cfg.units);
  const unmapped = [...new Set(rows.filter((r) => !r.unit).map((r) => r.label))];
  const out = { log: file, since, until, unmapped_labels: unmapped, ...res };
  if (args.includes("--json")) {
    console.log(JSON.stringify(out, null, 1));
    return 0;
  }
  const t = res.tally;
  console.log(`replay of ${file} from ${since}: ${t.runs} runs (${f1(t.run_h)} h), of which ${t.repeats} repeated a tier after a pass on the same branch (${f1(t.repeat_h)} h)`);
  console.log(`  reusable (the same step passed at the same inputs):          ${t.step.repeats} of the ${t.repeats} repeats (${f1(t.step.repeat_h)} h); ${t.step.runs} of all runs (${f1(t.step.h)} h)`);
  console.log(`  reusable (the whole tier had passed at the same inputs):     ${t.tier.repeats} of the ${t.repeats} repeats (${f1(t.tier.repeat_h)} h); ${t.tier.runs} of all runs (${f1(t.tier.h)} h)`);
  console.table(Object.entries(res.byLabel).map(([label, v]) => ({ label, runs: v.label_runs, repeats: v.label_repeats, reused: v.runs, reused_repeats: v.repeats, reused_h: +f1(v.h) })));
  if (unmapped.length) console.log(`labels no unit claims (never reused here): ${unmapped.join(", ")}`);
  return 0;
}

if (import.meta.main) {
  const [sub, ...rest] = process.argv.slice(2);
  try {
    if (sub === "run") process.exit(await run(rest));
    else if (sub === "fingerprint") process.exit(fingerprintCmd(rest));
    else if (sub === "status") process.exit(status(rest));
    else if (sub === "lint") {
      const errs = lint(loadConfig(unitFiles(rest)));
      for (const e of errs) console.error(`gate-reuse lint: ${e}`);
      console.log(`gate-reuse lint: ${errs.length} finding(s)`);
      process.exit(errs.length ? 1 : 0);
    } else if (sub === "replay") process.exit(replay(rest));
    else if (sub === "ledger-path") console.log(ledgerPath());
    else {
      console.error("usage: gate-reuse run|fingerprint|status|lint|replay|ledger-path (see the header)");
      process.exit(64);
    }
  } catch (e) {
    console.error((e as Error).message);
    process.exit(70);
  }
}

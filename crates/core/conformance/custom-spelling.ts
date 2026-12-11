#!/usr/bin/env bun
/**
 * Inkwire's custom spelling conformance: every binary that runs dictation-core's custom spelling (the
 * Mac's bridge through its C interface, Inkwire for Windows directly) must reproduce the
 * behaviour of the Swift implementation it replaced, or this fails.
 *
 *   bun conformance/custom-spelling.ts check --bin B    the gate (inkwire:conformance with the Mac
 *                                                  build, inkwire-windows:conformance with the
 *                                                  Windows host build): B against the golden
 *                                                  vectors, and the Mac's own test suite against B
 *   bun conformance/custom-spelling.ts diff [--a B] [--b B] [--n N] [--seeds 1,7,42] [--dict F]...
 *                                                  live: two binaries on the same generated texts
 *                                                  (default: the Mac build and the Windows host build)
 *   bun conformance/custom-spelling.ts golden --bin B   rewrite golden/*.jsonl.gz from B, only after
 *                                                  a deliberate change to the rules
 *
 * The golden vectors were written on 2026-11-26 by the Mac's Swift matcher
 * (NSRegularExpression), the reference both platforms were held to; it is retired, and
 * the vectors keep its behaviour, with one deliberate change: since 2026-11-30 (owner) a CJK
 * character bounds a Latin phrase as a space does (`在QBNK上`), so the outputs were rewritten
 * with `golden`, inputs unchanged; the 469 of 8000 records that changed (edge 250, real 219)
 * all have a Latin word character beside a CJK one. Since 2026-12-01 (owner) the second set is
 * synthetic: the engine reproduced the Swift-written set built from the owner's real custom
 * spelling with 0 differences, then wrote `synthetic` from a shape-preserving stand-in
 * (golden/synthetic.custom-spelling.toml's header says how), so no personal entry is kept here. A Mac build is refused when older than its Swift or
 * dictation-core sources (the Mac suite's own rule, inkwire/tool/lib/inkwire-bin.sh).
 *
 * Why (2026-11-26): the first Rust port disagreed with the Mac on 1.1 % of realistic
 * texts, from six rules (punctuation-edged phrases, trimmed replacements, cleaned heard
 * phrases, duplicate phrases, ICU case folding, ICU whitespace). Inputs mix the
 * custom spelling's own phrases in random case with fillers, punctuation, CJK, emoji and
 * every kind of Unicode whitespace; records are joined by U+0001, which no phrase can
 * cross. Exit: 0 identical, 1 a difference or a failed Mac test, 3 a binary missing, 64 usage.
 */

import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const HERE = import.meta.dir;
const CORE = resolve(HERE, "..");
const WORKSPACE = resolve(CORE, "..", ".."); // crates/core -> the Cargo workspace (the tool/, target/ and .build/ folders)
const GOLDEN = join(HERE, "golden");
const WIN_HOST = join(WORKSPACE, "target", "release", "dictation"); // the workspace's host build
const MAC_BUILD = join(WORKSPACE, ".build", "release", "dictation"); // tool/build.sh's staged Mac binary
const SEP = "\u0001";

class Missing extends Error {}
class Usage extends Error {}

/** A binary to test: must exist; the Mac build must also be newer than every source it is built from. */
function binary(path: string): string {
  const bin = resolve(path);
  if (!existsSync(bin)) throw new Missing(`no binary at ${bin}: moon run inkwire:build (Mac) or tool/cargo-fast build --profile fast -p dictation at the workspace root (the Windows binary's host build, target/fast/dictation)`);
  if (bin === MAC_BUILD) {
    const built = statSync(bin).mtimeMs;
    const sources = [join(WORKSPACE, "crates", "mac", "src"), join(CORE, "src")].flatMap((d) => readdirSync(d).map((f) => join(d, f)));
    const stale = sources.find((f) => /\.(swift|rs)$/.test(f) && statSync(f).mtimeMs > built);
    if (stale) throw new Missing(`the Mac build is older than ${stale.slice(WORKSPACE.length + 1)}: moon run inkwire:build`);
  }
  return bin;
}

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

function needBin(args: string[]): string {
  const b = flag(args, "--bin");
  if (!b) throw new Usage("--bin <inkwire binary> is required");
  return binary(b);
}

/** mulberry32: deterministic, full period; the inputs are part of the golden vectors anyway. */
function generator(seed: number) {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const WS = [" ", " ", " ", "  ", "\t", "\n", " \n ", " ", "\u000b", "\u0085", "　", " "];
const FILL = ["the", "a", "use", "clothes", "kill", "global", "markdown", "file", "Project", "nested", "x", "12", "_", "café", "naïve", "İstanbul", "straße", "我", "在", "家", "加拿大", "😀", "über", "café", "K", "ſ", "ς", "Σ", "ǅ", "ﬁ", "१२", "_x"];
const PUNCT = [".", ",", "!", "?", ";", ":", "(", ")", "[", "]", "`", "'", '"', "-", "/", "~", "。", "，", "…"];

export function records(spellingText: string, n: number, seed: number): string[] {
  const rnd = generator(seed);
  const pick = <T,>(a: T[]) => a[Math.floor(rnd() * a.length)];
  const heard: string[] = ((Bun.TOML.parse(spellingText) as any).term ?? []).flatMap((t: any) => t.heard ?? []);
  const vary = (p: string) => {
    const r = rnd();
    const s = r < 0.25 ? p.toLowerCase() : r < 0.4 ? p.toUpperCase() : r < 0.5 ? [...p].map((c) => (rnd() < 0.5 ? c.toUpperCase() : c.toLowerCase())).join("") : p;
    return s.split(" ").join(pick(WS));
  };
  return Array.from({ length: n }, () => {
    let s = "";
    const k = 2 + Math.floor(rnd() * 10);
    for (let i = 0; i < k; i++) {
      const r = rnd();
      const tok = r < 0.45 && heard.length ? vary(pick(heard)) : r < 0.75 ? pick(FILL) : pick(PUNCT);
      s += (i ? (rnd() < 0.3 ? "" : pick(WS)) : "") + tok;
    }
    return s;
  });
}

function apply(bin: string, spellingPath: string, inputs: string[]): string[] {
  const r = Bun.spawnSync([bin, "custom-spelling", "apply", "--file", spellingPath], { stdin: new TextEncoder().encode(inputs.join(SEP)), stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(`${bin} custom-spelling apply exit ${r.exitCode}: ${new TextDecoder().decode(r.stderr).slice(0, 300)}`);
  const out = new TextDecoder().decode(r.stdout).split(SEP);
  if (out.length !== inputs.length) throw new Error(`${bin}: ${out.length} records back for ${inputs.length}`);
  return out;
}

function report(label: string, inputs: string[], a: string[], b: string[], names: [string, string]): number {
  const bad = inputs.map((_, i) => i).filter((i) => a[i] !== b[i]);
  console.log(JSON.stringify({ case: label, records: inputs.length, differ: bad.length }));
  for (const i of bad.slice(0, 5)) {
    console.log(`  in     ${JSON.stringify(inputs[i])}\n  ${names[0].padEnd(6)} ${JSON.stringify(a[i])}\n  ${names[1].padEnd(6)} ${JSON.stringify(b[i])}`);
  }
  return bad.length;
}

/** golden/<name>.custom-spelling.toml + golden/<name>.jsonl.gz ({in, out} per line, out = the Mac's). */
const GOLDEN_SETS = [
  { name: "synthetic", seed: 20261126, n: 4000 },
  { name: "edge", seed: 7, n: 4000 },
];

function cmdGolden(args: string[]) {
  const mac = needBin(args);
  for (const g of GOLDEN_SETS) {
    const dict = join(GOLDEN, `${g.name}.custom-spelling.toml`);
    const inputs = records(readFileSync(dict, "utf8"), g.n, g.seed);
    const out = apply(mac, dict, inputs);
    const jsonl = inputs.map((x, i) => JSON.stringify({ in: x, out: out[i] })).join("\n") + "\n";
    writeFileSync(join(GOLDEN, `${g.name}.jsonl.gz`), Bun.gzipSync(new TextEncoder().encode(jsonl), { level: 9, mtime: 0 } as any));
    console.log(JSON.stringify({ golden: g.name, records: g.n, replaced: out.filter((o, i) => o !== inputs[i]).length, mac }));
  }
  return 0;
}

/** The Mac's tool/test-custom-spelling.sh against a binary, minus its Mac-only sections
 * (the MacWhisper import): every expectation that runs is the Mac's own text. */
function macSuite(bin: string): number {
  const src = readFileSync(join(WORKSPACE, "tool", "test-custom-spelling.sh"), "utf8");
  const start = src.indexOf('echo "=== import-macwhisper ==="');
  const end = src.indexOf('echo "=== the Custom spelling view');
  if (start < 0 || end < start) throw new Error("tool/test-custom-spelling.sh changed shape: update conformance/custom-spelling.ts macSuite()");
  const tmp = mkdtempSync(join(tmpdir(), "inkwire-conformance-"));
  try {
    mkdirSync(join(tmp, "tool"));
    symlinkSync(join(WORKSPACE, "tool", "lib"), join(tmp, "tool", "lib"));
    writeFileSync(join(tmp, "tool", "test-custom-spelling.sh"), src.slice(0, start) + src.slice(end));
    const r = Bun.spawnSync(["bash", join(tmp, "tool", "test-custom-spelling.sh")], { env: { ...process.env, DICTATION_BIN: bin }, stdout: "pipe", stderr: "pipe" });
    const out = new TextDecoder().decode(r.stdout) + new TextDecoder().decode(r.stderr);
    const summary = out.match(/custom-spelling: (\d+) passed, (\d+) failed/);
    for (const line of out.split("\n").filter((x) => x.includes("FAIL"))) console.log("  " + line.trim());
    console.log(JSON.stringify({ case: "mac-suite", passed: Number(summary?.[1] ?? 0), failed: Number(summary?.[2] ?? -1), exit: r.exitCode }));
    return r.exitCode === 0 && summary && summary[2] === "0" && Number(summary[1]) > 0 ? 0 : 1;
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

function cmdCheck(args: string[]) {
  const bin = needBin(args);
  let bad = 0;
  for (const g of GOLDEN_SETS) {
    const rows = new TextDecoder()
      .decode(Bun.gunzipSync(readFileSync(join(GOLDEN, `${g.name}.jsonl.gz`))))
      .trim()
      .split("\n")
      .map((l) => JSON.parse(l) as { in: string; out: string });
    const inputs = rows.map((r) => r.in);
    bad += report(`golden ${g.name}`, inputs, rows.map((r) => r.out), apply(bin, join(GOLDEN, `${g.name}.custom-spelling.toml`), inputs), ["golden", "bin"]);
  }
  bad += macSuite(bin);
  return bad ? 1 : 0;
}

function cmdDiff(args: string[]) {
  const n = Number(flag(args, "--n") ?? 20000);
  const seeds = (flag(args, "--seeds") ?? "1,7,42").split(",").map(Number);
  const dicts = args.flatMap((a, i) => (args[i - 1] === "--dict" ? [resolve(a)] : []));
  // Default: this Mac's own custom spelling (its settings folder, put there by chezmoi) when present, and the edge cases.
  const own = join(process.env.HOME ?? "", ".config/dictation/custom-spelling.toml");
  if (!dicts.length) dicts.push(...(existsSync(own) ? [own] : []), join(GOLDEN, "edge.custom-spelling.toml"));
  const a = binary(flag(args, "--a") ?? MAC_BUILD);
  const b = binary(flag(args, "--b") ?? WIN_HOST);
  let bad = 0;
  for (const d of dicts) {
    for (const seed of seeds) {
      const inputs = records(readFileSync(d, "utf8"), n, seed);
      bad += report(`${d.split("/").pop()} seed ${seed}`, inputs, apply(a, d, inputs), apply(b, d, inputs), ["a", "b"]);
    }
  }
  return bad ? 1 : 0;
}

if (import.meta.main) {
  const [cmd, ...rest] = process.argv.slice(2);
  try {
    const commands: Record<string, (a: string[]) => number> = { check: cmdCheck, diff: cmdDiff, golden: cmdGolden };
    if (!commands[cmd]) throw new Usage("unknown command");
    process.exit(commands[cmd](rest));
  } catch (e) {
    if (e instanceof Missing) {
      console.error(e.message);
      process.exit(3);
    }
    if (e instanceof Usage) {
      console.error(`${e.message}\nusage: custom-spelling.ts check --bin B | diff [--a B] [--b B] [--n N] [--seeds a,b] [--dict F]... | golden --bin B`);
      process.exit(64);
    }
    throw e;
  }
}

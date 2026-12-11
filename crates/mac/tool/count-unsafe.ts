#!/usr/bin/env bun
// PROCESS-STORM-OK: a lexer over the Mac shell's own sources; it starts no process and no loop spawns anything.
/**
 * count-unsafe.ts -- the hand-written unsafe count (phase 0 budgeted "no more than about 200 lines of hand-written unsafe FFI
 * beyond what the objc2 crates provide" for the spike). Counts, in the Mac shell's own sources (src/**.rs; the
 * objc2 crates and dictation-core are not written here):
 *   - every line of an `extern "..." { ... }` block (hand-declared foreign functions);
 *   - every line spanned by an `unsafe { ... }` block, `unsafe fn` body or `unsafe impl`;
 *   - any other line holding `unsafe` (a callback type, a call through an unsafe fn pointer);
 * blank and comment-only lines excluded, each line counted once, tests included.
 * Prints a JSON summary per file; exit 1 above --max (default 200).
 *
 *   bun crates/mac/tool/count-unsafe.ts [--max 200] [--list]
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";

const SRC = resolve(import.meta.dir, "..", "src");
const args = process.argv.slice(2);
const max = args.includes("--max") ? Number(args[args.indexOf("--max") + 1]) : 200;
const list = args.includes("--list");

function files(dir: string): string[] {
  return readdirSync(dir).flatMap((n) => {
    const p = join(dir, n);
    return statSync(p).isDirectory() ? files(p) : p.endsWith(".rs") ? [p] : [];
  });
}

/** Comments and string/char literals blanked to spaces (newlines kept), so braces count right. */
function strip(src: string): string {
  const blank = (t: string) => t.replace(/[^\n]/g, " ");
  return src.replace(/\/\/[^\n]*|\/\*[\s\S]*?\*\/|r(#*)"[\s\S]*?"\1|b?"(?:\\[\s\S]|[^"\\])*"|'(?:\\.|[^\\'\n])'/g, blank);
}

const lineOf = (s: string, at: number) => s.slice(0, at).split("\n").length;

function closeOf(s: string, open: number): number {
  let depth = 0;
  for (let i = open; i < s.length; i++) {
    if (s[i] === "{") depth++;
    else if (s[i] === "}" && --depth === 0) return i;
  }
  return s.length - 1;
}

const perFile: Record<string, number> = {};
const shown: string[] = [];
let total = 0;
for (const f of files(SRC).sort()) {
  const raw = readFileSync(f, "utf8");
  const s = strip(raw);
  const rawLines = raw.split("\n");
  const counted = new Set<number>();
  const add = (a: number, b: number) => {
    for (let l = a; l <= b; l++) if (s.split("\n")[l - 1]?.trim()) counted.add(l);
  };
  // `extern "C" {` reads `extern     {` once its string is blanked.
  for (const m of s.matchAll(/\bextern\s*\{/g)) add(lineOf(s, m.index!), lineOf(s, closeOf(s, m.index! + m[0].length - 1)));
  for (const m of s.matchAll(/\bunsafe\b/g)) {
    const at = m.index!;
    const rest = s.slice(at + 6);
    const block = /^\s*\{/.exec(rest);
    const item = /^\s*(fn|impl)\b[^;{]*\{/.exec(rest);
    const open = block ? block[0].length - 1 : item ? item[0].length - 1 : -1;
    add(lineOf(s, at), open < 0 ? lineOf(s, at) : lineOf(s, closeOf(s, at + 6 + open)));
  }
  const rel = relative(resolve(SRC, ".."), f);
  perFile[rel] = counted.size;
  total += counted.size;
  if (list) for (const l of [...counted].sort((a, b) => a - b)) shown.push(`${rel}:${l}: ${rawLines[l - 1].trim()}`);
}
if (list) console.log(shown.join("\n"));
console.log(JSON.stringify({ unsafe_lines: total, max, ok: total <= max, per_file: perFile }));
process.exit(total <= max ? 0 : 1);

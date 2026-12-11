/**
 * exact.ts -- the privacy check's exact-match layer, for maintainers (the method of Microsoft Purview's exact data
 * match): every distinctive word, value and short phrase of a maintainer's REAL local customization files (the app's
 * settings folder, named in the clone's git config as privacy.exactSource) is hashed, and the files being checked are
 * screened for the same hashes. No name list is kept by hand: whatever those files hold is what the layer looks for,
 * and a new entry there is covered on the next run.
 *
 * The hashes stay local, and live only in this process: they are SHA-256 with a random salt drawn per run, built
 * in memory from the files at run time and never written anywhere, so nothing derived from the files can reach git,
 * a log or a report. A finding prints only the match's first character and its length.
 *
 * What is indexed, from every string a source holds (TOML, JSON and JSONL leaves; other text by line):
 *   word     a token of letters and digits, 4 or more characters, that is not a common word (a given name always
 *            counts as distinctive) and not on the reviewed vocabulary list (vocabulary.toml, the escape for a
 *            generic technical word our files share with the code)
 *   name     a first name (policy given_names) that is also a common word, where our files write it capitalised
 *            after another word ("ask Grace"); looked for capitalised only, so the word stays usable in prose
 *   value    a whitespace-delimited chunk of 6 or more characters with a symbol or a digit in it (an address, a path,
 *            a handle, a trigger), unless every word in it is common or on the vocabulary list
 *   phrase   2 to 5 consecutive words of one string: 12 or more characters around a distinctive word, or 4 or more
 *            words of letters in 20 or more characters (a sentence copied out of a snippet or a prompt)
 *
 * Fails closed: a required source that cannot be read, or sources that yield no token at all, is an error.
 */
import { readFileSync, readdirSync, lstatSync, existsSync } from "node:fs";
import { join } from "node:path";
import { createHash, randomBytes } from "node:crypto";
import { mask, type Finding } from "./finding.ts";
import type { CommonWords, Vocabulary } from "./templates.ts";

export interface ExactPolicy {
  /** Files or folders that must be readable (the checkout's personal data files while they are in the repository). */
  sources: string[];
  /** Files or folders read when present (the app's settings folder on each system). */
  optional_sources: string[];
  /**
   * File-name endings skipped while walking a folder source: the settings folder is a git clone that also holds
   * its own tooling (a lint script, a hook), which is code about the files, not a customization, and shares
   * ordinary prose with our public docs. Dot-entries inside a folder (.git, .gitignore, tool caches) are always
   * skipped. A file named directly in sources is always read.
   */
  skip_in_folders?: string[];
  /**
   * Files reviewed as public although they share text with a maintainer's local files (a shipped default that began
   * as a maintainer's own customization). Each is keyed by the file's SHA-256, so any edit lapses it and the file is
   * screened again; the template layer screens it default-deny either way.
   */
  reviewed?: { path: string; sha256: string; reason: string }[];
  /**
   * Lines reviewed as product text that a maintainer's files share because the app writes it into them (a file's
   * preamble, a usage line). Each is keyed by the SHA-256 of the line's exact text, so an edit lapses it.
   */
  reviewed_lines?: { path: string; line_sha256: string; reason: string }[];
}

const MAX_BYTES = 8 * 1024 * 1024;
const UTF8 = new TextDecoder("utf-8", { fatal: true });
const norm = (s: string) => s.normalize("NFKC").toLowerCase();
const WORD = /[\p{L}\p{N}]+/gu;
const NAME = /(?<![\p{L}\p{N}])\p{Lu}\p{Ll}+(?![\p{L}\p{N}])/gu;
const CHUNK_TRIM = /^[\s"'`([{<,;:.!?]+|[\s"'`)\]}>,;:.!?]+$/g;

/**
 * Runs of plain words separated by whitespace only: the words of a sentence. A chunk with a symbol inside (a path, an
 * identifier, an address) ends the run, so `Library/Application Support` is not a phrase while `ask the clinic` is.
 */
export function proseRuns(line: string): string[][] {
  const runs: string[][] = [];
  let cur: string[] = [];
  for (const raw of line.split(/\s+/)) {
    const c = raw.replace(CHUNK_TRIM, "");
    if (/^[\p{L}\p{N}]+$/u.test(c)) cur.push(c);
    else {
      if (cur.length > 1) runs.push(cur);
      cur = [];
    }
  }
  if (cur.length > 1) runs.push(cur);
  return runs;
}

export class ExactIndex {
  private readonly salt = randomBytes(32);
  private readonly words = new Set<string>();
  private readonly values = new Set<string>();
  private readonly phrases = new Set<string>();
  private readonly names = new Set<string>();
  private readonly lengths = new Set<number>();
  readonly stats = { files: 0, words: 0, names: 0, values: 0, phrases: 0 };
  constructor(private readonly common: CommonWords, private readonly vocab: Vocabulary, private readonly skip: string[] = []) {}

  private h(s: string): string {
    return createHash("sha256").update(this.salt).update(s).digest("base64url").slice(0, 22);
  }
  /** A word worth looking for: long enough, not common, not a reviewed vocabulary word. */
  distinctive(w: string): boolean {
    return [...w].length >= 4 && /\p{L}/u.test(w) && !this.vocab.words.has(w) && !this.common.common(w);
  }
  private chunkWorthy(c: string): boolean {
    if ([...c].length < 6 || !/\p{L}/u.test(c) || !/[\p{N}@/\\._$#~:+-]/u.test(c)) return false;
    return (c.match(WORD) ?? []).some((w) => this.distinctive(w));
  }

  /** First names that are also common words ("Grace") as written capitalised; `mid` keeps only those after another word. */
  private nameTokens(s: string, mid: boolean): string[] {
    const t = s.normalize("NFKC");
    return [...t.matchAll(NAME)]
      .filter((m) => !mid || /[\p{L}\p{N}][ \t]+$/u.test(t.slice(0, m.index)))
      // Glued to an identifier by punctuation ("APT::Get::List-Cleanup", "Case.toml"): the name of a thing, not a person.
      .filter((m) => !/[:/._\\-]$/.test(t.slice(0, m.index)) && !/^[-_:/.][\p{L}\p{N}]/u.test(t.slice(m.index! + m[0].length)))
      .map((m) => m[0])
      .filter((w) => this.common.givenName(w) && this.common.common(w) && !this.vocab.words.has(w.toLowerCase()));
  }

  /** A phrase worth looking for: 12+ characters around a distinctive word, or 4+ words of letters in 20+ characters. */
  private phraseWorthy(g: string[], p: string): boolean {
    if (p.length >= 12 && g.some((w) => this.distinctive(w))) return true;
    return p.length >= 20 && g.filter((w) => /^\p{L}{2,}$/u.test(w)).length >= 4;
  }

  addString(s: string) {
    for (const w of this.nameTokens(s, true)) this.names.add(this.h(`N:${w}`));
    const t = norm(s);
    for (const w of t.match(WORD) ?? []) if (this.distinctive(w)) this.words.add(this.h(w));
    for (const raw of t.split(/\s+/)) {
      const c = raw.replace(CHUNK_TRIM, "");
      if (this.chunkWorthy(c)) this.values.add(this.h(c));
    }
    for (const line of t.split("\n"))
      for (const ws of proseRuns(line))
        for (let n = 2; n <= 5; n++)
          for (let i = 0; i + n <= ws.length; i++) {
            const g = ws.slice(i, i + n);
            const p = g.join(" ");
            if (!this.phraseWorthy(g, p)) continue;
            this.phrases.add(this.h(p));
            this.lengths.add(n);
          }
  }

  /** One source file: every string sourceStrings reads from it. */
  addFile(path: string) {
    const strings = sourceStrings(path);
    if (!strings) return;
    this.stats.files++;
    for (const s of strings) this.addString(s);
  }

  addPath(path: string) {
    for (const f of sourceFiles(path, this.skip)) this.addFile(f);
  }

  seal() {
    this.stats.words = this.words.size;
    this.stats.names = this.names.size;
    this.stats.values = this.values.size;
    this.stats.phrases = this.phrases.size;
  }

  /** Every match in one file's text, a finding each (masked). A value or phrase match hides the words inside it. */
  scan(rel: string, text: string): Finding[] {
    const out: Finding[] = [];
    const lines = text.split("\n");
    for (let i = 0; i < lines.length; i++) {
      const t = norm(lines[i]);
      const covered = new Set<string>();
      const add = (cls: string, v: string) => out.push({ layer: "exact-match", file: rel, line: i + 1, cls, masked: mask(v) });
      for (const raw of t.split(/\s+/)) {
        const c = raw.replace(CHUNK_TRIM, "");
        if (c && this.values.has(this.h(c))) {
          add("exact match: value from a local customization file", c);
          for (const w of c.match(WORD) ?? []) covered.add(w);
        }
      }
      // Phrases: every matching span of 2 to 5 words, overlapping spans merged, one finding per merged span.
      for (const ws of proseRuns(t)) {
        const spans: [number, number][] = [];
        for (const n of this.lengths)
          for (let k = 0; k + n <= ws.length; k++) {
            const p = ws.slice(k, k + n).join(" ");
            if (p.length >= 12 && this.phrases.has(this.h(p))) spans.push([k, k + n]);
          }
        spans.sort((a, b) => a[0] - b[0]);
        const merged: [number, number][] = [];
        for (const sp of spans) {
          const last = merged.at(-1);
          if (last && sp[0] <= last[1]) last[1] = Math.max(last[1], sp[1]);
          else merged.push([...sp]);
        }
        for (const [a, b] of merged) {
          const g = ws.slice(a, b);
          if (g.every((w) => covered.has(w))) continue;
          add("exact match: phrase from a local customization file", g.join(" "));
          for (const w of g) covered.add(w);
        }
      }
      const ws = t.match(WORD) ?? [];
      for (const w of ws) if (!covered.has(w) && this.distinctive(w) && this.words.has(this.h(w))) {
        add("exact match: word from a local customization file", w);
        covered.add(w);
      }
      for (const w of this.nameTokens(lines[i], false)) if (!covered.has(w.toLowerCase()) && this.names.has(this.h(`N:${w}`))) add("exact match: first name from a local customization file", w);
    }
    return out;
  }
}

/** The files a source path stands for, as the index reads them: a file itself; a folder (a settings folder that is a
 * git clone) walked in sorted order, without dot entries (its history, ignore files and tool caches are not
 * customizations), without files named by `skip` (the tooling it keeps beside the data) and without symbolic links. */
export function sourceFiles(path: string, skip: string[] = []): string[] {
  const st = lstatSync(path);
  if (st.isSymbolicLink()) return [];
  if (st.isFile()) return [path];
  if (!st.isDirectory()) return [];
  return readdirSync(path)
    .toSorted()
    .filter((e) => !e.startsWith("."))
    .flatMap((e) => {
      const sub = join(path, e);
      return skip.some((x) => e.endsWith(x)) && lstatSync(sub).isFile() ? [] : sourceFiles(sub, skip);
    });
}

/** The strings the index reads from one file: its string leaves and keys when it parses as TOML, JSON or JSONL
 * (comments are not read), else its whole text; null for a file it skips (too large, binary, not UTF-8). The
 * planted-PII suite draws its exact-match plant from these same strings. */
export function sourceStrings(path: string): string[] | null {
  const buf = readFileSync(path);
  if (buf.length > MAX_BYTES || buf.includes(0)) return null;
  let text: string;
  try {
    text = UTF8.decode(buf);
  } catch {
    return null;
  }
  const docs: unknown[] = [];
  try {
    if (path.endsWith(".toml")) docs.push(Bun.TOML.parse(text));
    else if (path.endsWith(".json")) docs.push(JSON.parse(text));
    else if (path.endsWith(".jsonl")) for (const l of text.split("\n")) if (l.trim()) docs.push(JSON.parse(l));
  } catch {
    docs.length = 0;
  }
  if (!docs.length) return [text];
  const out: string[] = [];
  const walk = (v: unknown) => {
    if (typeof v === "string") out.push(v);
    else if (Array.isArray(v)) v.forEach(walk);
    else if (v && typeof v === "object")
      for (const [k, x] of Object.entries(v)) {
        out.push(k);
        walk(x);
      }
  };
  docs.forEach(walk);
  return out;
}

/** Builds the index from the policy's sources; throws when a required source is missing or nothing was indexed. */
export function buildExactIndex(pol: ExactPolicy, common: CommonWords, vocab: Vocabulary): ExactIndex {
  const idx = new ExactIndex(common, vocab, pol.skip_in_folders ?? []);
  for (const s of pol.sources) {
    if (!existsSync(s)) throw new Error(`exact-match source not readable: ${s.replace(/^\/(Users|home)\/[^/]+/, "~")}`);
    idx.addPath(s);
  }
  for (const s of pol.optional_sources) if (existsSync(s)) idx.addPath(s);
  idx.seal();
  if (!idx.stats.words && !idx.stats.phrases) throw new Error("the exact-match sources gave nothing to look for");
  return idx;
}

/**
 * templates.ts -- the privacy check's default-deny template layer: in the shipped example configs (which are also the
 * compiled-in defaults) and the test fixtures, every value must be an approved placeholder, so a name, an address or
 * a key no list has ever seen fails by construction. A denylist catches only what it already knows; this layer passes
 * only what it already approves.
 *
 * What passes, value by value (every line of a template, its comments included):
 *   domains, URLs, e-mail   RFC 2606 / 6761 only: example.com, example.net, example.org and their subdomains, any
 *                           name under .example, .test, .invalid or .localhost, and localhost itself
 *   IP addresses            RFC 5737 (192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24), RFC 3849 (2001:db8::/32),
 *                           RFC 9637 (3fff::/20); loopback and the unspecified address (RFC 6761's localhost)
 *   phone numbers           the fictional 555-0100 .. 555-0199 block (NANPA), with or without an area code
 *   home paths              ~/ or the user "example": /Users/example, /home/example, C:\Users\example
 *   keys and tokens         one fixed fake literal (policy: fake_key); anything shaped like a key is refused
 *   capitalised words       a common word at the start of a sentence; anywhere else (mid-sentence, where names
 *                           live) and in CamelCase only a word on the reviewed vocabulary list
 *   spelling and keyterm    every word of a field the schema marks "x-vocabulary": on the reviewed vocabulary list,
 *   entries                 or a common word (a common first name only lowercase or in capitals)
 *   name fields             a key named like a person, owner, host or organisation (user, login, author, host,
 *                           clinic, company...) holds a name from the fictional list or a placeholder
 * And every template has a kind (policy [[templates.kind]]): TOML, JSON and JSONL kinds are validated against their
 * JSON Schema (schemas/), line kinds against their grammar; a file under a template folder with no kind is refused.
 *
 * The vocabulary list (vocabulary.toml) is committed and reviewed: fictional people, clinics and companies, the
 * technical and product words the templates use, and the fixtures' synthetic tokens. A name that also is a common
 * English word ("Hope") passes the capitalised-word rule at the start of a sentence; the exact-match layer
 * (exact.ts), built from a maintainer's real local files, is the net under that.
 */
import { readFileSync } from "node:fs";
import Ajv2020 from "ajv/dist/2020.js";
import { mask, type Finding } from "./finding.ts";
import { BRAND } from "../lib/brand.ts";

export interface TemplateKind {
  /** Exported-tree glob the kind applies to (the first matching kind wins). */
  glob: string;
  format: "toml" | "json" | "jsonl" | "lines" | "prose" | "code";
  /** JSON Schema file (toml, json, jsonl): relative to the policy file's folder as written, absolute once loaded. */
  schema?: string;
  /** One regular expression every non-comment, non-blank line must match (lines). */
  grammar?: string;
}
export interface TemplatePolicy {
  /** Exported-tree globs under default-deny. */
  globs: string[];
  vocabulary: string;
  /** A word list (one word per line): its lowercase entries are the common words. */
  words: string;
  /** Given-name lists: a capitalised word found in one is a name, even when it is also a common word. */
  given_names: string[];
  fake_key: string;
  kind: TemplateKind[];
}

export interface Vocabulary {
  /** Every word of every reviewed entry, lowercased. */
  words: Set<string>;
  /** Whole fictional names (people, clinics, companies), lowercased. */
  names: Set<string>;
  entries: { section: string; value: string }[];
}

const LETTERS = /[\p{L}][\p{L}\p{M}]*/gu;
const wordsOf = (s: string) => s.match(LETTERS) ?? [];

export function loadVocabulary(path: string): Vocabulary {
  const t = Bun.TOML.parse(readFileSync(path, "utf8")) as Record<string, unknown>;
  if (t.schema !== 1) throw new Error(`${path}: want schema = 1`);
  const entries: Vocabulary["entries"] = [];
  const names = new Set<string>();
  for (const [section, body] of Object.entries(t)) {
    if (section === "schema") continue;
    if (typeof body !== "object" || body === null) throw new Error(`${path}: [${section}] must be a table of lists`);
    for (const [k, list] of Object.entries(body)) {
      if (!Array.isArray(list) || !list.every((x) => typeof x === "string" && x.trim())) throw new Error(`${path}: ${section}.${k} must be a list of non-empty strings`);
      for (const v of list) {
        entries.push({ section: `${section}.${k}`, value: v });
        if (section === "names") names.add(v.toLowerCase());
      }
    }
  }
  // Whole tokens of letters and digits ("sha256") and their letter runs ("sha"), lowercased.
  const tokens = entries.flatMap((e) => [...(e.value.match(/[\p{L}\p{N}]+/gu) ?? []), ...wordsOf(e.value)]);
  return { words: new Set(tokens.map((w) => w.toLowerCase())), names, entries };
}

/** A list: one entry per line, or a JSON array of strings (a .json file). */
const readList = (p: string): string[] => {
  const t = readFileSync(p, "utf8");
  if (!p.endsWith(".json")) return t.split(/\r?\n/).map((w) => w.trim()).filter(Boolean);
  const a: unknown = JSON.parse(t);
  if (!Array.isArray(a) || !a.every((x) => typeof x === "string")) throw new Error(`${p}: want a JSON array of strings`);
  return a.map((w) => w.trim()).filter(Boolean);
};
const undouble = (b: string) => (b.length > 2 && b.at(-1) === b.at(-2) ? b.slice(0, -1) : b);

/**
 * The common words: a word list's lowercase entries (policy: words; the word-list package, SCOWL-derived, inflections
 * included and no proper nouns), plus simple inflections of them. The given-name lists say which capitalised words
 * are first names; a first name that is also a common word ("Grace") is common, and the exact-match layer looks for
 * it only where our own files write it capitalised.
 */
export class CommonWords {
  readonly lower: Set<string>;
  readonly given: Set<string>;
  constructor(wordsPath: string, givenPaths: string[]) {
    this.lower = new Set(readList(wordsPath).filter((w) => /^[a-z]+$/.test(w)));
    if (this.lower.size < 10_000) throw new Error(`${wordsPath}: fewer than 10,000 lowercase words; not a dictionary`);
    this.given = new Set(givenPaths.flatMap(readList).map((w) => w.toLowerCase()));
    if (givenPaths.length && this.given.size < 100) throw new Error(`${givenPaths.join(", ")}: fewer than 100 given names`);
  }
  /** A common word, in any case, with or without its accents ("naïve" is "naive"). */
  common(word: string): boolean {
    const w = word.toLowerCase();
    if (this.lower.has(w)) return true;
    const plain = w.normalize("NFD").replace(/\p{M}/gu, "");
    if (plain !== w) return this.common(plain);
    if (w.length < 4) return false;
    const has = (b: string) => b.length >= 2 && this.lower.has(b);
    for (const [suf, alts] of [["ies", ["y"]], ["es", [""]], ["s", [""]], ["ied", ["y"]], ["ier", ["y"]], ["iest", ["y"]], ["ed", ["", "e"]], ["ing", ["", "e"]], ["er", ["", "e"]], ["est", ["", "e"]], ["ly", [""]]] as const) {
      if (!w.endsWith(suf)) continue;
      const stem = w.slice(0, -suf.length);
      if (alts.some((a) => has(stem + a)) || has(undouble(stem))) return true;
    }
    return false;
  }
  /** A first name from the given-name lists, in any case. */
  givenName(word: string): boolean {
    return this.given.has(word.toLowerCase());
  }
}

// ---------------------------------------------------------------------------------------------- value rules

// Top-level domains that mark a bare token as a host name. Deliberately conservative: a TLD that is also a common
// identifier or file extension (name, store, page, rs, md, sh, py) is left out, so `file.name` and `main.rs` are not
// hosts; a host under one of those is still caught in a URL or an e-mail address.
const TLDS = new Set(
  "com net org io dev app ai co me info biz us ca uk de fr nl se no fi dk es it pt pl cz ch at be ie eu cn jp kr tw hk sg au nz in br mx ru ua tr il za xyz tech cloud online email gov edu mil int tv cc ly gg fm vc la ws example test invalid localhost local internal lan".split(" "),
);
const DOC_HOSTS = ["example.com", "example.net", "example.org"];
const DOC_TLDS = new Set(["example", "test", "invalid", "localhost"]);

export function approvedHost(host: string): boolean {
  const h = host.toLowerCase().replace(/\.$/, "");
  if (h === "localhost") return true;
  if (DOC_HOSTS.some((d) => h === d || h.endsWith(`.${d}`))) return true;
  return DOC_TLDS.has(h.split(".").pop()!);
}

export function approvedIPv4(ip: string): boolean {
  const o = ip.split(".").map(Number);
  if (o.length !== 4 || o.some((x) => !(x >= 0 && x <= 255))) return true; // not an address (a version, a date)
  const [a, b, c] = o;
  return (a === 192 && b === 0 && c === 2) || (a === 198 && b === 51 && c === 100) || (a === 203 && b === 0 && c === 113) || a === 127 || o.every((x) => x === 0);
}

/** The first two 16-bit groups of an IPv6 address, or undefined when it does not parse as one. */
function v6Head(addr: string): [number, number] | undefined {
  const a = addr.toLowerCase();
  if ((a.match(/::/g) ?? []).length > 1) return undefined;
  const [l, r] = a.includes("::") ? a.split("::") : [a, undefined];
  const left = l ? l.split(":") : [];
  const right = r ? r.split(":") : [];
  if (![...left, ...right].every((g) => /^[0-9a-f]{1,4}$/.test(g))) return undefined;
  const fill = r === undefined ? 0 : 8 - left.length - right.length;
  if (fill < 0 || (r === undefined && left.length !== 8)) return undefined;
  const groups = [...left, ...Array(fill).fill("0"), ...right].map((g) => parseInt(g, 16));
  return [groups[0], groups[1]];
}
export function approvedIPv6(addr: string): boolean {
  const a = addr.toLowerCase();
  if (a === "::" || a === "::1") return true;
  const h = v6Head(a);
  if (!h) return false;
  return (h[0] === 0x2001 && h[1] === 0x0db8) || (h[0] === 0x3fff && h[1] <= 0x0fff);
}

export const approvedPhone = (exchange: string, line: string) => exchange === "555" && /^01\d\d$/.test(line);

const PLACEHOLDER = /^[<{$%[]|^example$/i;
export const approvedHomeUser = (user: string, windows: boolean) => PLACEHOLDER.test(user) || (!windows && user === "Shared") || (windows && /^(Public|Default)$/i.test(user));

/** Shannon entropy in bits per character. */
export function entropy(s: string): number {
  const n = new Map<string, number>();
  for (const c of s) n.set(c, (n.get(c) ?? 0) + 1);
  let h = 0;
  for (const k of n.values()) h -= (k / s.length) * Math.log2(k / s.length);
  return h;
}
const KEY_PREFIX = /(?<![A-Za-z0-9_-])(?:sk-|sk_|pk_|rk_|ghp_|gho_|ghu_|ghs_|ghr_|github_pat_|xox[abposr]-|glpat-|AKIA|ASIA|AIza|eyJ)[A-Za-z0-9_\-+/=.]{4,}/g;
const LONG_TOKEN = /(?<![A-Za-z0-9_\-+/=])[A-Za-z0-9_\-+/=]{20,}(?![A-Za-z0-9_\-+/=])/g;
/** A long token with letters and digits mixed at high entropy is shaped like a key (one repeated character is not). */
export function keyShaped(tok: string): boolean {
  if (!/[A-Za-z]/.test(tok) || !/\d/.test(tok)) return false;
  if (/^(.)\1+$/.test(tok.replace(/[-_]/g, ""))) return false;
  if (tok.includes("/") && tok.split("/").every((p) => /^[a-z0-9._-]*$/.test(p))) return false; // a path
  return entropy(tok) >= 3.0;
}

/** The one non-placeholder URL a template may hold: a JSON Schema's own `$schema` draft identifier (a spec id, not a host we use). */
const SPEC_URL = /^https:\/\/json-schema\.org\/draft\/[\d-]+\/schema#?$/;
const URL_RE = /\b[a-z][a-z0-9+.-]*:\/\/(?:[^\s/@'"<>]*@)?(\[[0-9a-f:.]+\]|[^\s/:'"<>`)\]},;?#]+)/gi;
const EMAIL_RE = /(?<![\w.%+-])[A-Za-z0-9._%+-]+@((?:[A-Za-z0-9-]+\.)+[A-Za-z][A-Za-z0-9-]*)/g;
const HOST_RE = /(?<![\w.@/-])((?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+([a-z]{2,}))(?![\w-]|\.[a-z0-9])/gi;
const IPV4_RE = /(?<![\d.])\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}(?![\d.])/g;
const IPV6_RE = /(?<![\w:.])(?:[0-9a-f]{0,4}:){2,7}[0-9a-f]{0,4}(?![\w:])/gi;
const PHONE_RE = /(?<![\d+-])(?:\+?1[\s.-]?)?\(?([2-9]\d{2})\)?[\s.-]?(\d{3})[\s.-](\d{4})(?![\d-])|(?<![\d-])(\d{3})-(\d{4})(?![\d-])/g;
const INTL_PHONE_RE = /(?<![\w+])\+(?!1[\s.-]?\(?\d{3})\d[\d\s.-]{7,14}\d(?!\d)/g;
const HOME_RE: { re: RegExp; windows: boolean }[] = [
  { re: /\/Users\/([^/\s'"`\\:;,)]+)/g, windows: false },
  { re: /\/home\/([^/\s'"`\\:;,)]+)/g, windows: false },
  { re: /\b[A-Za-z]:[\\/]{1,2}Users[\\/]{1,2}([^\\/\s'"`:;,)]+)/gi, windows: true },
];
const TILDE_USER_RE = /(?<![\w/~])~([a-z][a-z0-9._-]*)(?=\/)/g;

export interface Ctx {
  vocab: Vocabulary;
  words: CommonWords;
  fakeKey: string;
}

type Hit = { line: number; cls: string; value: string };

/** The value rules over one template's text: every line, comments included. `prose` adds the capitalised-word rule. */
export function valueRules(text: string, ctx: Ctx, prose: boolean): Hit[] {
  const hits: Hit[] = [];
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const n = i + 1;
    const add = (cls: string, value: string) => hits.push({ line: n, cls, value });
    const seenHosts = new Set<number>();
    for (const m of line.matchAll(URL_RE)) {
      const host = m[1].replace(/^\[|\]$/g, "");
      seenHosts.add(m.index! + m[0].length - m[1].length);
      if (/^[\d.]+$/.test(host) || host.includes(":")) continue; // an address: the address rules below
      if (!approvedHost(host) && !SPEC_URL.test(line.slice(m.index!).match(/^[^\s"'<>`]+/)![0])) add("URL host outside RFC 2606/6761", host);
    }
    for (const m of line.matchAll(EMAIL_RE)) {
      seenHosts.add(m.index! + m[0].length - m[1].length);
      if (!approvedHost(m[1])) add("e-mail outside RFC 2606/6761", m[0]);
    }
    for (const m of line.matchAll(HOST_RE)) {
      if (seenHosts.has(m.index!) || !TLDS.has(m[2].toLowerCase())) continue;
      if (!approvedHost(m[1])) add("domain outside RFC 2606/6761", m[1]);
    }
    for (const m of line.matchAll(IPV4_RE)) if (!approvedIPv4(m[0])) add("IPv4 outside the documentation ranges", m[0]);
    for (const m of line.matchAll(IPV6_RE)) {
      const a = m[0];
      if (!a.includes("::") && (a.match(/:/g) ?? []).length < 3) continue; // a time or a ratio
      if (!/[0-9a-f]{3,4}|::/i.test(a)) continue;
      if (/^:+$/.test(a)) continue;
      if (!approvedIPv6(a)) add("IPv6 outside the documentation ranges", a);
    }
    for (const m of line.matchAll(PHONE_RE)) {
      const [exch, ln] = m[1] ? [m[2], m[3]] : [m[4], m[5]];
      if (!approvedPhone(exch, ln)) add("phone outside 555-0100..0199", m[0]);
    }
    for (const m of line.matchAll(INTL_PHONE_RE)) add("phone outside 555-0100..0199", m[0]);
    for (const { re, windows } of HOME_RE) for (const m of line.matchAll(re)) if (!approvedHomeUser(m[1], windows)) add("home path not the placeholder user", m[0]);
    for (const m of line.matchAll(TILDE_USER_RE)) add("home path not the placeholder user", m[0]);
    const keyAt = new Set<number>();
    for (const m of line.matchAll(KEY_PREFIX)) {
      keyAt.add(m.index!);
      if (m[0] !== ctx.fakeKey) add("key not the fixed fake literal", m[0]);
    }
    for (const m of line.matchAll(LONG_TOKEN)) if (!keyAt.has(m.index!) && m[0] !== ctx.fakeKey && keyShaped(m[0])) add("key not the fixed fake literal", m[0]);
    if (prose) for (const h of capitalised(line, ctx)) add(h.cls, h.value);
  }
  return hits;
}

/** The capitalised-word rule over one line. */
export function capitalised(line: string, ctx: Ctx): { cls: string; value: string }[] {
  const out: { cls: string; value: string }[] = [];
  const re = /[\p{L}][\p{L}\p{M}]*/gu;
  let prev: { end: number; lower: boolean } | undefined;
  for (const m of line.matchAll(re)) {
    const w = m[0];
    const start = m.index!;
    const between = prev ? line.slice(prev.end, start) : "";
    // Mid-sentence: right after a lowercase word, with only spaces (or a comma) between.
    const mid = !!prev && prev.lower && /^[ \t]*,?[ \t]+$/.test(between);
    prev = { end: start + w.length, lower: /^\p{Ll}/u.test(w) };
    if (!/^\p{Lu}|^\p{Lt}/u.test(w) || [...w].length < 2) continue;
    if (ctx.vocab.words.has(w.toLowerCase())) continue;
    if (mid) out.push({ cls: "capitalised word mid-sentence, not on the vocabulary list", value: w });
    else if (!ctx.words.common(w) || /\p{Ll}\p{Lu}/u.test(w)) out.push({ cls: "capitalised word not common and not on the vocabulary list", value: w });
  }
  return out;
}

/**
 * One spelling or keyterm entry: each word on the vocabulary list, or a common word that is not a first name in any
 * case, or a common first name ("Grace") written lowercase or in capitals. Entries have no sentence to start, so a
 * capitalised first name here is a name.
 */
export function vocabularyEntry(value: string, ctx: Ctx): string[] {
  // An approved address or host is the value rules' to judge; its labels (example, org) are not words of the entry.
  const v = value.replace(EMAIL_RE, (m, host: string) => (approvedHost(host) ? " " : m)).replace(HOST_RE, (m, host: string) => (approvedHost(host) ? " " : m));
  return wordsOf(v).filter((w) => {
    if ([...w].length === 1 || ctx.vocab.words.has(w.toLowerCase())) return false; // a letter is not a name
    if (!ctx.words.common(w)) return true;
    return ctx.words.givenName(w) && !/^\p{Ll}+$|^\p{Lu}{2,}$/u.test(w);
  });
}

const NAME_KEY = /(?:^|_)(?:user|username|login|owner|author|person|contact|clinic|company|organisation|organization|org|host|hostname|email)$/i;
/** A name-shaped field holds a fictional name, an approved host or address, or a placeholder. */
export function nameFieldOk(value: string, ctx: Ctx): boolean {
  const v = value.trim();
  if (!v || PLACEHOLDER.test(v) || ctx.vocab.names.has(v.toLowerCase())) return true;
  if (v.includes("@")) return approvedHost(v.split("@").pop()!);
  if (/^[a-z0-9.-]+\.[a-z]+$/i.test(v)) return approvedHost(v);
  return false;
}

// ---------------------------------------------------------------------------------------------- schema and file

let collected: { path: string; value: unknown }[] = [];
const ajv = new Ajv2020({ allErrors: true, strict: false });
ajv.addKeyword({
  keyword: "x-vocabulary",
  schemaType: "boolean",
  errors: false,
  validate: (on: boolean, data: unknown, _ps: unknown, cxt?: { instancePath: string }) => {
    if (on) collected.push({ path: cxt?.instancePath ?? "", value: data });
    return true;
  },
});
const compiled = new Map<string, ReturnType<typeof ajv.compile>>();
function validator(schemaPath: string) {
  if (!compiled.has(schemaPath)) compiled.set(schemaPath, ajv.compile(JSON.parse(readFileSync(schemaPath, "utf8"))));
  return compiled.get(schemaPath)!;
}

/** The line a value first appears on (its first line, as written), or 0. */
function lineOf(lines: string[], value: string): number {
  const first = value.split("\n").find((l) => l.trim()) ?? value;
  const i = lines.findIndex((l) => l.includes(first));
  return i + 1;
}

function* leaves(v: unknown, key = ""): Generator<{ key: string; value: string }> {
  if (typeof v === "string") yield { key, value: v };
  else if (Array.isArray(v)) for (const x of v) yield* leaves(x, key);
  else if (v && typeof v === "object") for (const [k, x] of Object.entries(v)) yield* leaves(x, k);
}

export const matchGlob = (glob: string, path: string) => new Bun.Glob(glob).match(path);

/** The whole layer over one file of the exported tree (path relative to the tree's root). */
export function checkTemplate(rel: string, text: string, pol: TemplatePolicy, ctx: Ctx): Finding[] {
  const kind = pol.kind.find((k) => matchGlob(k.glob, rel));
  const lines = text.split("\n");
  const hits: Hit[] = [];
  if (!kind) return [{ layer: "template", file: rel, line: 0, cls: "template without a kind or schema (policy [[templates.kind]])", masked: "-" }];
  // The value rules over every line; the capitalised-word rule over every line of a prose or lines kind, and over the
  // comments and the string values (other than vocabulary entries, which have their own rule) of a structured kind.
  const structured = ["toml", "json", "jsonl"].includes(kind.format);
  hits.push(...valueRules(text, ctx, kind.format === "prose" || kind.format === "lines"));
  const docs: unknown[] = [];
  try {
    if (kind.format === "toml") docs.push(Bun.TOML.parse(text));
    else if (kind.format === "json") docs.push(JSON.parse(text));
    else if (kind.format === "jsonl") for (const l of lines) if (l.trim()) docs.push(JSON.parse(l));
  } catch (e) {
    hits.push({ line: 0, cls: "unparsable template", value: String((e as Error).message).slice(0, 1) || "-" });
  }
  if (kind.format === "lines") {
    if (!kind.grammar) throw new Error(`templates kind ${kind.glob}: a lines kind needs a grammar`);
    const g = new RegExp(kind.grammar, "u");
    lines.forEach((l, i) => {
      if (l.trim() && !l.trimStart().startsWith("#") && !g.test(l)) hits.push({ line: i + 1, cls: "line outside the template grammar", value: l });
    });
  }
  if (structured && kind.format === "toml")
    lines.forEach((l, i) => {
      const hash = l.indexOf("#");
      if (hash >= 0 && /^\s*#/.test(l)) for (const c of capitalised(l.slice(hash + 1), ctx)) hits.push({ line: i + 1, cls: c.cls, value: c.value });
    });
  if (structured) {
    if (!kind.schema) throw new Error(`templates kind ${kind.glob}: a ${kind.format} kind needs a schema`);
    const validate = validator(kind.schema);
    for (const d of docs) {
      collected = [];
      if (!validate(d)) for (const e of validate.errors ?? []) hits.push({ line: 0, cls: `schema: ${e.instancePath || "/"} ${e.message}${e.params && "additionalProperty" in e.params ? ` (${e.params.additionalProperty})` : ""}`, value: "-" });
      for (const c of collected) {
        const values = typeof c.value === "string" ? [c.value] : Array.isArray(c.value) ? c.value.filter((x): x is string => typeof x === "string") : [];
        for (const v of values) for (const w of vocabularyEntry(v, ctx)) hits.push({ line: lineOf(lines, v), cls: "spelling or keyterm word not common and not on the vocabulary list", value: w });
      }
      const entries = new Set(collected.flatMap((c) => (typeof c.value === "string" ? [c.value] : Array.isArray(c.value) ? c.value : [])));
      for (const { key, value } of leaves(d)) {
        if (NAME_KEY.test(key) && !nameFieldOk(value, ctx)) hits.push({ line: lineOf(lines, value), cls: `name field (${key}) not on the fictional list`, value });
        if (!entries.has(value)) for (const part of value.split("\n")) for (const c of capitalised(part, ctx)) hits.push({ line: lineOf(lines, part), cls: c.cls, value: c.value });
      }
    }
  }
  return hits.map((h) => ({ layer: "template", file: rel, line: h.line, cls: h.cls, masked: h.value === "-" ? "-" : mask(h.value) }));
}

/** Loads what the layer needs once; throws (the check reports an error) when a list cannot be read. The product's own
 * public names come from the generated brand constants (tool/lib/brand.ts), so they are typed once. */
export function templateCtx(pol: TemplatePolicy): Ctx {
  const vocab = loadVocabulary(pol.vocabulary);
  const b = BRAND;
  for (const v of [b.display_name, b.short_name, b.slug, b.company, b.github_org, b.github_repo]) {
    vocab.entries.push({ section: "brand.toml", value: v });
    for (const w of v.match(/[\p{L}\p{N}]+/gu) ?? []) vocab.words.add(w.toLowerCase());
  }
  return { vocab, words: new CommonWords(pol.words, pol.given_names), fakeKey: pol.fake_key };
}

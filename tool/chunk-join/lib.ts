// Shared pieces for the chunk-join experiment (2026-11-20):
//   - normWords(): the ONE text normaliser, applied identically to hypothesis and reference
//   - tokens(): raw whitespace tokens, each with its normalised words (so a splice can land on a raw token)
//   - levenshteinAlign(): word-level edit alignment (S/I/D, unit costs) with a full backtrace
//   - loadRef(): YouTube json3 subtitles -> normalised words with an interpolated time per word
// No dependencies; Bun + TypeScript only.

const ONES = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen"];
const TENS = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
const ORD: Record<string, string> = { one: "first", two: "second", three: "third", five: "fifth", eight: "eighth", nine: "ninth", twelve: "twelfth" };

function under1000(n: number): string[] {
  const out: string[] = [];
  if (n >= 100) { out.push(ONES[Math.floor(n / 100)], "hundred"); n %= 100; }
  if (n >= 20) { out.push(TENS[Math.floor(n / 10)]); if (n % 10) out.push(ONES[n % 10]); }
  else if (n > 0 || out.length === 0) out.push(ONES[n]);
  return out;
}

export function cardinal(n: number): string[] {
  if (n === 0) return ["zero"];
  const out: string[] = [];
  const scales: [number, string][] = [[1e12, "trillion"], [1e9, "billion"], [1e6, "million"], [1e3, "thousand"]];
  for (const [v, w] of scales) if (n >= v) { out.push(...under1000(Math.floor(n / v)), w); n %= v; }
  if (n > 0) out.push(...under1000(n));
  return out;
}

// 4-digit numbers without a thousands comma that look like years: 1999 -> nineteen ninety nine, 2025 -> twenty twenty five.
function yearish(n: number): string[] {
  if (n >= 2000 && n < 2010) return cardinal(n);
  const hi = Math.floor(n / 100), lo = n % 100;
  if (lo === 0) return [...under1000(hi), "hundred"];
  return [...under1000(hi), ...(lo < 10 ? ["oh", ONES[lo]] : under1000(lo))];
}

function ordinal(words: string[]): string[] {
  const w = words.slice(); const last = w[w.length - 1];
  w[w.length - 1] = ORD[last] ?? (last.endsWith("y") ? last.slice(0, -1) + "ieth" : last + "th");
  return w;
}
function plural(words: string[]): string[] {
  const w = words.slice(); const last = w[w.length - 1];
  w[w.length - 1] = last.endsWith("y") ? last.slice(0, -1) + "ies" : last + "s";
  return w;
}

function numberWords(digits: string, hadComma: boolean): string[] {
  const n = Number(digits);
  if (!hadComma && digits.length === 4 && n >= 1100 && n <= 2099) return yearish(n);
  if (digits.length > 15) return digits.split("").map((d) => ONES[Number(d)]);
  return cardinal(n);
}

// One raw piece (no whitespace, no hyphen) -> normalised words.
function normPiece(p: string): string[] {
  p = p.replace(/^[^a-z0-9$']+/, "").replace(/[^a-z0-9%']+$/, "").replace(/^'+|'+$/g, "");
  if (!p) return [];
  let m: RegExpMatchArray | null;
  // $5, $1.5m, $20k
  if ((m = p.match(/^\$(\d[\d,]*)(?:\.(\d+))?([kmb])?$/))) {
    const w = [...numberWords(m[1].replace(/,/g, ""), m[1].includes(",")), ...(m[2] ? ["point", ...m[2].split("").map((d) => ONES[+d])] : [])];
    if (m[3]) w.push({ k: "thousand", m: "million", b: "billion" }[m[3] as "k" | "m" | "b"]);
    return [...w, "dollars"];
  }
  // 100%, 4.5%, 1,000x, 10x
  if ((m = p.match(/^(\d[\d,]*)(?:\.(\d+))?(%|x)?$/))) {
    const w = [...numberWords(m[1].replace(/,/g, ""), m[1].includes(",")), ...(m[2] ? ["point", ...m[2].split("").map((d) => ONES[+d])] : [])];
    if (m[3] === "%") w.push("percent"); else if (m[3] === "x") w.push("x");
    return w;
  }
  // 1st 2nd 3rd 26th
  if ((m = p.match(/^(\d+)(st|nd|rd|th)$/))) return ordinal(cardinal(Number(m[1])));
  // '90s 90s 1990s 2000s
  if ((m = p.match(/^'?(\d+0)'?s$/))) {
    const n = Number(m[1]);
    return plural(m[1].length === 4 ? yearish(n) : cardinal(n));
  }
  // 37signals, 4k, gpt5, m4 -> split letters/digits
  if (/\d/.test(p) && /[a-z]/.test(p)) {
    return p.replace(/'/g, "").split(/(\d+(?:\.\d+)?)/).filter(Boolean).flatMap((s) => (/^\d/.test(s) ? normPiece(s) : normPiece(s)));
  }
  return p.replace(/'/g, "").replace(/[^a-z0-9]+/g, " ").trim().split(" ").filter(Boolean);
}

const FILLERS = new Set(["hmm", "mm", "mhm", "mmm", "uh", "um"]);
const VARIANTS: Record<string, string[]> = {
  gonna: ["going", "to"], wanna: ["want", "to"], gotta: ["got", "to"], kinda: ["kind", "of"], sorta: ["sort", "of"],
  ok: ["okay"], alright: ["all", "right"], cause: ["because"], til: ["until"], till: ["until"],
};

/** Normalise one raw whitespace token into zero or more comparison words. */
export function normToken(raw: string): string[] {
  const t = raw.normalize("NFKD").replace(/\p{M}/gu, "").toLowerCase().replace(/ß/g, "ss").replace(/[‘’ʼ`]/g, "'").replace(/[“”«»]/g, '"');
  const out: string[] = [];
  for (const piece of t.split(/[-–—\/…+&]+|\.\.\.+/)) {
    for (const w of normPiece(piece)) {
      if (FILLERS.has(w)) continue;
      const v = VARIANTS[w];
      if (v) out.push(...v); else out.push(w);
    }
  }
  return out;
}

/** Phrase-level fixes after tokenisation ("a hundred" -> "one hundred"). Applied to a flat word array. */
export function phraseFix(words: string[]): string[] {
  const out: string[] = [];
  for (let i = 0; i < words.length; i++) {
    if (words[i] === "a" && (words[i + 1] === "hundred" || words[i + 1] === "thousand")) { out.push("one"); continue; }
    out.push(words[i]);
  }
  return out;
}

export interface Tok { raw: string; norm: string[] }
export function tokens(text: string): Tok[] {
  return text.split(/\s+/).filter(Boolean).map((raw) => ({ raw, norm: normToken(raw) }));
}

/** Flatten tokens to normalised words, keeping for every word the index of the raw token it came from. */
export function flatten(toks: Tok[]): { words: string[]; tokOf: number[] } {
  const words: string[] = [], tokOf: number[] = [];
  toks.forEach((t, i) => t.norm.forEach((w) => { words.push(w); tokOf.push(i); }));
  // phraseFix only rewrites word identity ("a" -> "one"), never the count, so tokOf stays valid
  return { words: phraseFix(words), tokOf };
}

export function normWords(text: string): string[] { return flatten(tokens(text)).words; }

// ---- word-level Levenshtein with backtrace -------------------------------------------------------
export type Op = { op: "C" | "S" | "I" | "D"; r: number; h: number }; // r/h = index in ref/hyp, -1 if none

export function levenshteinAlign(ref: string[], hyp: string[]): { ops: Op[]; S: number; I: number; D: number; C: number } {
  const ids = new Map<string, number>();
  const id = (w: string) => { let v = ids.get(w); if (v === undefined) { v = ids.size; ids.set(w, v); } return v; };
  const R = Int32Array.from(ref, id), H = Int32Array.from(hyp, id);
  const n = R.length, m = H.length, W = m + 1;
  const bt = new Uint8Array((n + 1) * W); // 0 diag, 1 up (D: ref word deleted), 2 left (I: hyp word inserted)
  let prev = new Int32Array(W), cur = new Int32Array(W);
  for (let j = 0; j <= m; j++) { prev[j] = j; bt[j] = 2; }
  for (let i = 1; i <= n; i++) {
    cur[0] = i; bt[i * W] = 1;
    const ri = R[i - 1], row = i * W;
    for (let j = 1; j <= m; j++) {
      const diag = prev[j - 1] + (ri === H[j - 1] ? 0 : 1);
      const up = prev[j] + 1, left = cur[j - 1] + 1;
      if (diag <= up && diag <= left) { cur[j] = diag; bt[row + j] = 0; }
      else if (up <= left) { cur[j] = up; bt[row + j] = 1; }
      else { cur[j] = left; bt[row + j] = 2; }
    }
    const t = prev; prev = cur; cur = t;
  }
  const ops: Op[] = [];
  let i = n, j = m, S = 0, I = 0, D = 0, C = 0;
  while (i > 0 || j > 0) {
    const b = i === 0 ? 2 : j === 0 ? 1 : bt[i * W + j];
    if (b === 0) { const same = R[i - 1] === H[j - 1]; ops.push({ op: same ? "C" : "S", r: i - 1, h: j - 1 }); same ? C++ : S++; i--; j--; }
    else if (b === 1) { ops.push({ op: "D", r: i - 1, h: -1 }); D++; i--; }
    else { ops.push({ op: "I", r: -1, h: j - 1 }); I++; j--; }
  }
  ops.reverse();
  return { ops, S, I, D, C };
}

// ---- reference ---------------------------------------------------------------------------------
export interface RefWord { w: string; t: number } // t in seconds
export async function loadRef(path: string): Promise<{ words: RefWord[]; events: { t0: number; t1: number; text: string }[] }> {
  const j = await Bun.file(path).json();
  const words: RefWord[] = [];
  const events: { t0: number; t1: number; text: string }[] = [];
  for (const ev of j.events ?? []) {
    if (!ev.segs) continue;
    const text: string = ev.segs.map((s: { utf8?: string }) => s.utf8 ?? "").join("").replace(/\s+/g, " ").trim();
    if (!text) continue;
    const t0 = ev.tStartMs / 1000, dur = (ev.dDurationMs ?? 0) / 1000;
    events.push({ t0, t1: t0 + dur, text });
    // interpolate each raw token's time by its character offset inside the event
    let off = 0; const total = text.length || 1;
    const raws = text.split(" ");
    const flat: { w: string; t: number }[] = [];
    for (const raw of raws) {
      const t = t0 + dur * (off / total);
      for (const w of normToken(raw)) flat.push({ w, t });
      off += raw.length + 1;
    }
    words.push(...flat);
  }
  const fixed = phraseFix(words.map((x) => x.w));
  fixed.forEach((w, i) => (words[i].w = w));
  return { words, events };
}

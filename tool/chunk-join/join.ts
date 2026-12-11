// join.ts — deterministic joiner for chunked transcripts (no LLM, no timestamps needed).
//
// usage: bun run join.ts [--algo sw|lcs|concat|proportional] [--fallback keep|proportional] [--out joined.json] CHUNK.json...
//   CHUNK.json = {start, end, text} (seconds on the source timeline), given in time order.
//
// For each pair of neighbours N, N+1 with overlap o = end(N) - start(N+1):
//   o <= 0.5 s   -> plain concatenation (cut without overlap).
//   otherwise    -> take the TAIL of N and the HEAD of N+1 that hold the overlap (o*1.5 + 10 s worth of words at
//                   each chunk's own words-per-second), normalise words (lib.ts normToken: lowercase, no punctuation,
//                   digits -> words, fillers dropped), and align them:
//     sw   Smith-Waterman local alignment (match +2, mismatch -1, gap -1); splice at the matched word nearest the
//          middle of the aligned span, preferring one inside a run of >= 3 consecutive matches.
//     lcs  longest common contiguous word run; splice at the middle of that run.
//   The splice keeps N up to and including the splice word and N+1 from the word after it, so the shared word
//   appears once and both chunk edges (where the ASR sees cut-off context) are discarded.
//
// Confidence per seam (reported): run = longest exact run, matched words, identity = matched / aligned columns,
// coverage = matched / expected overlap words, drift_s = disagreement between the two chunks' word-rate estimates
// of where the splice is (a spurious match on a repeated phrase shows up as a large drift).
//   high:   run >= 8 and |drift| <= max(10, o/2), and for sw also coverage >= 0.5 and identity >= 0.6
//   low:    run < 4 or matched < 6 or |drift| > o + 15          -> FALLBACK (see below), seam flagged
//   medium: anything else                                        -> splice accepted, seam flagged
// Fallback on a low seam (never silent: label "fallback", and the seam is listed in the output):
//   keep (default)  append N+1 whole, so the overlap is read twice: duplicates at most o seconds, never drops a word
//   proportional    cut both chunks at the overlap midpoint located by each chunk's average tokens per second
//                   (measured on this episode: drops 5-32 words per seam, more with longer overlaps)
// --algo concat forces keep on every seam, --algo proportional forces proportional. The better escalation, when a
// request can be spent, is a bridging chunk centred on the seam, joined to both sides with the same alignment.
import { tokens, flatten, type Tok } from "./lib.ts";

type Chunk = { start: number; end: number; text: string; file?: string };
type Seam = Record<string, unknown>;
const MATCH = 2, MISMATCH = -1, GAP = -1;

export function smithWaterman(a: string[], b: string[]) {
  const n = a.length, m = b.length, W = m + 1;
  const H = new Int32Array((n + 1) * W), bt = new Uint8Array((n + 1) * W); // 1 diag, 2 up, 3 left, 0 stop
  let best = 0, bi = 0, bj = 0;
  for (let i = 1; i <= n; i++) for (let j = 1; j <= m; j++) {
    const d = H[(i - 1) * W + j - 1] + (a[i - 1] === b[j - 1] ? MATCH : MISMATCH);
    const u = H[(i - 1) * W + j] + GAP, l = H[i * W + j - 1] + GAP;
    let v = 0, k = 0;
    if (d > v) { v = d; k = 1; } if (u > v) { v = u; k = 2; } if (l > v) { v = l; k = 3; }
    H[i * W + j] = v; bt[i * W + j] = k;
    if (v > best) { best = v; bi = i; bj = j; }
  }
  const cols: { i: number; j: number; match: boolean }[] = []; // i/j = word index in a/b, -1 for a gap
  let i = bi, j = bj;
  while (i > 0 && j > 0 && H[i * W + j] > 0) {
    const k = bt[i * W + j];
    if (k === 1) { cols.push({ i: i - 1, j: j - 1, match: a[i - 1] === b[j - 1] }); i--; j--; }
    else if (k === 2) { cols.push({ i: i - 1, j: -1, match: false }); i--; }
    else if (k === 3) { cols.push({ i: -1, j: j - 1, match: false }); j--; }
    else break;
  }
  cols.reverse();
  return { score: best, cols };
}

function longestRun(a: string[], b: string[]) {
  let best = 0, ai = 0, bj = 0; const prev = new Int32Array(b.length + 1), cur = new Int32Array(b.length + 1);
  for (let i = 1; i <= a.length; i++) {
    for (let j = 1; j <= b.length; j++) {
      cur[j] = a[i - 1] === b[j - 1] ? prev[j - 1] + 1 : 0;
      if (cur[j] > best) { best = cur[j]; ai = i - best; bj = j - best; }
    }
    prev.set(cur); cur.fill(0);
  }
  return { len: best, ai, bj };
}

function runsIn(cols: { match: boolean }[]) { let best = 0, cur = 0; for (const c of cols) { cur = c.match ? cur + 1 : 0; if (cur > best) best = cur; } return best; }

export function joinChunks(chunks: Chunk[], algo: "sw" | "lcs" | "concat" | "proportional", fallback: "keep" | "proportional" = "keep") {
  const t0 = performance.now();
  let out: Tok[] = tokens(chunks[0].text);
  let curStart = 0; // index in `out` where the current (last appended) chunk's tokens begin
  const seams: Seam[] = [];
  for (let k = 1; k < chunks.length; k++) {
    const A = chunks[k - 1], B = chunks[k];
    const bt = tokens(B.text);
    const o = A.end - B.start;
    const aToks = out.slice(curStart), aDur = A.end - A.start, bDur = B.end - B.start;
    const rateA = aToks.length / aDur, rateB = bt.length / bDur; // raw tokens per second
    const ts = performance.now();
    const seam: Seam = { seam: k, overlap_s: +o.toFixed(3), seam_time: +(o > 0.5 ? B.start + o / 2 : B.start).toFixed(3), algo };
    const tailBefore = aToks.slice(-30).map((t) => t.raw).join(" "), headBefore = bt.slice(0, 30).map((t) => t.raw).join(" ");
    let cutA = aToks.length, dropB = 0; // keep aToks[0..cutA), append bt[dropB..]
    if (o <= 0.5 || algo === "concat") {
      seam.label = o <= 0.5 ? "cut" : "concat";
    } else {
      const span = o * 1.5 + 10;
      const nTail = Math.min(aToks.length, Math.ceil(rateA * span)), nHead = Math.min(bt.length, Math.ceil(rateB * span));
      const tailOff = aToks.length - nTail;
      const fa = flatten(aToks.slice(tailOff)), fb = flatten(bt.slice(0, nHead));
      const wRateA = fa.words.length / (nTail / rateA), wRateB = fb.words.length / (nHead / rateB); // words per second
      const expected = o * (wRateA + wRateB) / 2;
      let si = -1, sj = -1, run = 0, matched = 0, identity = 0;
      if (algo === "sw") {
        const { cols, score } = smithWaterman(fa.words, fb.words);
        const ms = cols.map((c, idx) => ({ ...c, idx })).filter((c) => c.match);
        matched = ms.length; run = runsIn(cols); identity = cols.length ? matched / cols.length : 0;
        seam.sw_score = score;
        if (ms.length) {
          const mid = (cols.length - 1) / 2;
          const inRun = ms.filter((c) => cols[c.idx - 1]?.match && cols[c.idx + 1]?.match);
          const pool = inRun.length ? inRun : ms;
          const pick = pool.reduce((p, c) => (Math.abs(c.idx - mid) < Math.abs(p.idx - mid) ? c : p));
          si = pick.i; sj = pick.j;
        }
      } else if (algo === "lcs") {
        const r = longestRun(fa.words, fb.words);
        run = matched = r.len; identity = r.len ? 1 : 0;
        if (r.len) { const h = Math.floor((r.len - 1) / 2); si = r.ai + h; sj = r.bj + h; }
      }
      const coverage = expected ? matched / expected : 0;
      let drift = Infinity;
      if (si >= 0) {
        const tA = o - (fa.words.length - 1 - si) / wRateA; // seconds after B.start, estimated from A's end
        const tB = (sj + 1) / wRateB;                       // seconds after B.start, estimated from B's start
        drift = tA - tB;
      }
      Object.assign(seam, { run, matched, expected_words: +expected.toFixed(1), identity: +identity.toFixed(3), coverage: +coverage.toFixed(3), drift_s: Number.isFinite(drift) ? +drift.toFixed(1) : null });
      const low = algo === "proportional" || si < 0 || run < 4 || matched < 6 || Math.abs(drift) > o + 15;
      const high = !low && run >= 8 && (algo === "lcs" || (coverage >= 0.5 && identity >= 0.6)) && Math.abs(drift) <= Math.max(10, o / 2);
      if (low) {
        const how = algo === "proportional" ? "proportional" : fallback;
        seam.label = "fallback"; seam.fallback = how;
        if (how === "proportional") { cutA = aToks.length - Math.round((o / 2) * rateA); dropB = Math.round((o / 2) * rateB); }
      } else {
        seam.label = high ? "high" : "medium";
        cutA = tailOff + fa.tokOf[si] + 1;
        dropB = fb.tokOf[sj] + 1;
        seam.splice_word = fa.words[si];
      }
    }
    seam.align_ms = +(performance.now() - ts).toFixed(2);
    seam.dropped_tail_tokens = aToks.length - cutA; seam.dropped_head_tokens = dropB;
    out = out.slice(0, curStart + cutA);
    seam.splice_token = out.length; // index in the joined token list of the first token taken from chunk N+1
    seam.before = { tail_of_prev: tailBefore, head_of_next: headBefore };
    curStart = out.length;
    out = out.concat(bt.slice(dropB));
    seams.push(seam);
  }
  const ms = performance.now() - t0;
  return { text: out.map((t) => t.raw).join(" "), tokens: out.length, seams, join_ms: +ms.toFixed(2) };
}

if (import.meta.main) {
  const argv = process.argv.slice(2);
  const opt = (k: string, d: string) => { const i = argv.indexOf(k); return i >= 0 ? argv.splice(i, 2)[1] : d; };
  const algo = opt("--algo", "sw") as "sw" | "lcs" | "concat" | "proportional";
  const fallback = opt("--fallback", "keep") as "keep" | "proportional";
  const outPath = opt("--out", "");
  const chunks: Chunk[] = [];
  for (const f of argv) { const j = await Bun.file(f).json(); chunks.push({ start: j.start, end: j.end, text: j.text, file: f }); }
  chunks.sort((x, y) => x.start - y.start);
  const r = joinChunks(chunks, algo, fallback);
  const res = { algo, start: chunks[0].start, end: chunks[chunks.length - 1].end, chunks: chunks.map((c) => ({ start: c.start, end: c.end, file: c.file })), ...r };
  if (outPath) await Bun.write(outPath, JSON.stringify(res, null, 1));
  console.log(JSON.stringify({ algo, join_ms: r.join_ms, tokens: r.tokens, seams: r.seams.map(({ before, ...s }) => s) }));
}

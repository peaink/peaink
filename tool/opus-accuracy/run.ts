// run.ts -- the paired accuracy test for the upload's Opus settings: does a cheaper encoder setting cost
// transcription accuracy? The same real speech goes through the core's own encoder (crates/core/examples/opus_at.rs)
// at each setting, is decoded back, and is transcribed by one local recogniser; the word error rates are compared
// utterance by utterance against the setting that ships, with a bootstrap interval on the difference.
//
//   bun tool/opus-accuracy/run.ts --corpus DIR --model GGML.bin --work DIR [--every 10] [--complexity 9,6,5]
//                                 [--bitrate 32000[,24000,...]] [--margin-pp 0.3] [--seed 1] [--boot 10000] [--threads 8]
//
// --corpus is a LibriSpeech split (real read speech, CC BY 4.0, openslr.org/12): */*/*.flac with *.trans.txt beside.
// Every --every-th utterance in ID order is used, so a run is the same set every time. The settings are every
// complexity at every bitrate; the first of each list is the control (the setting that ships), and each other setting
// is judged against it: the upper end of the 95 % bootstrap interval
// of (its WER minus the control's), in percentage points, must be at most --margin-pp, stated before the run. The
// WAV row (no codec) is context, not a candidate.
//
// Needs ffmpeg (FLAC to WAV, Ogg Opus back to WAV) and whisper.cpp's whisper-cli (greedy decoding, so a run is
// deterministic for one model and build). Builds the example with tool/cargo-fast. Writes nothing outside --work.
// Prints one JSON object; exit 0 when every candidate is within the margin, 1 when one is not, 64 on usage.
import { $ } from "bun";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";

// Word-level edit distance (substitutions, insertions, deletions), the errors a word error rate counts.
const editDistance = (ref: string[], hyp: string[]): number => {
  let prev = Array.from({ length: hyp.length + 1 }, (_, j) => j);
  for (let i = 1; i <= ref.length; i++) {
    const cur = [i];
    for (let j = 1; j <= hyp.length; j++) cur[j] = Math.min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (ref[i - 1] === hyp[j - 1] ? 0 : 1));
    prev = cur;
  }
  return prev[hyp.length];
};

const arg = (name: string, dflt?: string) => {
  const i = process.argv.indexOf(`--${name}`);
  if (i >= 0 && process.argv[i + 1]) return process.argv[i + 1];
  if (dflt === undefined) { console.error(`run.ts: --${name} is required`); process.exit(64); }
  return dflt;
};
const corpus = resolve(arg("corpus")), model = resolve(arg("model")), work = resolve(arg("work"));
const every = Number(arg("every", "10"));
const bitrates = arg("bitrate", "32000").split(",").map(Number);
const complexities = arg("complexity", "9,6,5").split(",").map(Number);
const marginPp = Number(arg("margin-pp", "0.3")), boot = Number(arg("boot", "10000")), threads = arg("threads", "8");
let seed = Number(arg("seed", "1"));
if (complexities.some((c) => !(c >= 0 && c <= 10)) || bitrates.some((b) => !(b >= 6000 && b <= 510000)) || !(every >= 1)) {
  console.error("run.ts: bad --complexity, --bitrate or --every");
  process.exit(64);
}
// One condition per (complexity, bitrate); named c<complexity> while one bitrate is tested, as the first runs were.
const settings = complexities.flatMap((c) => bitrates.map((b) => ({ c, b, name: bitrates.length > 1 ? `c${c}b${b / 1000}k` : `c${c}` })));

const ws = resolve(import.meta.dir, "../..");
await $`${ws}/tool/cargo-fast build --profile fast -q -p dictation-core --features opus --example opus_at`.cwd(ws);
const opusAt = join(ws, "target/fast/examples/opus_at");

// The utterances: ID order, every n-th.
const truth = new Map<string, string>();
for (const spk of readdirSync(corpus).toSorted()) for (const ch of readdirSync(join(corpus, spk)).toSorted()) {
  const dir = join(corpus, spk, ch);
  for (const line of readFileSync(join(dir, `${spk}-${ch}.trans.txt`), "utf8").split("\n").filter(Boolean)) {
    const sp = line.indexOf(" ");
    truth.set(line.slice(0, sp), line.slice(sp + 1));
  }
}
const ids = [...truth.keys()].toSorted().filter((_, i) => i % every === 0);
const flac = (id: string) => { const [s, c] = id.split("-"); return join(corpus, s, c, `${id}.flac`); };

const conds = ["wav", ...settings.map((s) => s.name)];
for (const d of conds) mkdirSync(join(work, d), { recursive: true });
const enc: Record<string, { bytes: number; ms: number; audio_s: number }> = {};
for (const s of settings) enc[s.name] = { bytes: 0, ms: 0, audio_s: 0 };
for (const id of ids) {
  const wav = join(work, "wav", `${id}.wav`);
  if (!existsSync(wav)) await $`ffmpeg -nostdin -loglevel error -y -i ${flac(id)} -ac 1 -ar 16000 -c:a pcm_s16le ${wav}`;
  for (const { c, b, name } of settings) {
    const ogg = join(work, name, `${id}.ogg`), back = join(work, name, `${id}.wav`);
    const r = JSON.parse(await $`${opusAt} ${wav} ${ogg} ${c} ${b}`.text());
    enc[name].bytes += r.bytes; enc[name].ms += r.ms; enc[name].audio_s += r.audio_s;
    await $`ffmpeg -nostdin -loglevel error -y -i ${ogg} -ac 1 -ar 16000 -c:a pcm_s16le ${back}`;
    rmSync(`${back}.txt`, { force: true }); // a fresh encode (another --bitrate, another build) is transcribed again
  }
}

// One recogniser run per condition (the model loads once), greedy, plain text beside each file.
for (const d of conds) {
  const files = ids.map((id) => join(work, d, `${id}.wav`)).filter((f) => !existsSync(`${f}.txt`));
  for (let i = 0; i < files.length; i += 100) {
    await $`whisper-cli -m ${model} -l en -t ${threads} -bs 1 -bo 1 -nt -np -otxt ${files.slice(i, i + 100)}`.quiet();
  }
}

const norm = (s: string) => s.toUpperCase().replace(/[^A-Z0-9' ]+/g, " ").replace(/\s+/g, " ").trim().split(" ").filter(Boolean);
const errs: Record<string, number[]> = {}, refLen: number[] = [];
for (const id of ids) refLen.push(norm(truth.get(id)!).length);
for (const d of conds) errs[d] = ids.map((id) => editDistance(norm(truth.get(id)!), norm(readFileSync(join(work, d, `${id}.wav.txt`), "utf8"))));
const sum = (a: number[]) => a.reduce((x, y) => x + y, 0), N = sum(refLen);
const rate = (d: string) => (sum(errs[d]) / N) * 100;
const rand = () => { seed = (seed * 1664525 + 1013904223) >>> 0; return seed / 2 ** 32; }; // a fixed LCG: same interval every run
const control = settings[0].name;
const diffCI = (d: string) => {
  const n = ids.length, out: number[] = [];
  for (let b = 0; b < boot; b++) {
    let e = 0, r = 0;
    for (let k = 0; k < n; k++) { const i = Math.floor(rand() * n); e += errs[d][i] - errs[control][i]; r += refLen[i]; }
    out.push((e / r) * 100);
  }
  out.sort((a, b) => a - b);
  return [out[Math.floor(0.025 * boot)], out[Math.floor(0.975 * boot)]];
};
const rows = conds.map((d) => {
  const row: Record<string, unknown> = { cond: d, wer_pct: +rate(d).toFixed(3), errors: sum(errs[d]) };
  if (enc[d]) Object.assign(row, { bytes: enc[d].bytes, encode_ms: +enc[d].ms.toFixed(1), realtime_factor: Math.round((enc[d].audio_s * 1000) / enc[d].ms) });
  if (d !== control) {
    const [lo, hi] = diffCI(d);
    Object.assign(row, { diff_pp: +(rate(d) - rate(control)).toFixed(3), ci95_pp: [+lo.toFixed(3), +hi.toFixed(3)], changed_utterances: errs[d].filter((e, i) => e !== errs[control][i]).length });
    if (d !== "wav") row.within_margin = hi <= marginPp;
  }
  return row;
});
const result = { corpus: basename(corpus), utterances: ids.length, ref_words: N, audio_s: +(enc[control]?.audio_s ?? 0).toFixed(1), bitrates, control, margin_pp: marginPp, boot, rows };
writeFileSync(join(work, "result.json"), JSON.stringify(result, null, 2));
console.log(JSON.stringify(result, null, 2));
process.exit(rows.every((r) => r.within_margin !== false) ? 0 : 1);

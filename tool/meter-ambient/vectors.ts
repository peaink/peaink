// vectors.ts -- the ambient rule's test vectors (designed with the reference rule,
// ref.ts, on 2026-11-20). `bun vectors.ts` prints one line per vector:
//   name <TAB> meter dB ticks, comma-separated <TAB> final verdicts after look-back
//   recolouring (1 = speech) <TAB> the floor after the last tick (2 decimals)
// tool/test-gpt-dictate.sh feeds the ticks to `dictation --probe-ambient-vector` and
// expects the Swift port to print the same verdicts and floor.
import { Ambient, verdicts } from "./ref.ts";

const rep = (a: number[], n: number) => Array.from({ length: n }, () => a).flat();
const room = (lvl: number, n: number) => Array.from({ length: n }, (_, i) => lvl + (i % 2 ? -1 : 0));
const fall = (from: number, to: number, step = 2.4) => {
  const o: number[] = [];
  for (let v = from - step; v > to; v -= step) o.push(+v.toFixed(1));
  return o;
};
const cycle = [-24, -22, -26, -30, -35, -40, -44, -30, -25, -23];

export const VECTORS: [string, number[]][] = [
  ["T1 quiet room, one word, long decay", [...room(-65, 6), -50, -32, -30, -31, -33, ...fall(-33, -66), -65, -66, -65, -66]],
  ["T2 loud room, floor clamped at -40", [...room(-38, 6), -24, -18, -17, -19, ...fall(-19, -39), -38, -39, -38, -39]],
  ["T3 slow onset then decay", [...room(-60, 6), -57, -54, -51, -48, -45, -42, -39, -36, -33, -30, ...fall(-30, -61), -60, -61]],
  ["T4 click or knock", [...room(-60, 6), -30, ...fall(-30, -61), -60, -61, -60, -61]],
  ["T5 -160 before the first buffer", [-160, -160, -160, ...room(-62, 4), -40, -36, -38, ...fall(-38, -63), -62, -63]],
  ["T6 two words, a 250 ms gap", [...room(-64, 4), -40, -30, -28, -31, -35.8, -40.6, -45.4, -50.2, -38, -29, -27, ...fall(-27, -65), -64]],
  ["T7 a rise below close ends the tail", [...room(-64, 4), -35, -28, -30, -32.4, -34.8, -37.2, -39.6, -42.0, -44.4, -46.8, -49.2, -51.6, -54.0, -56.4, -58.8, -58.0, -60.4, -62.8, -64]],
  ["T8 10 s of continuous speech, the floor must not creep", [...room(-62, 20), ...rep(cycle, 20), ...fall(-23, -63), ...room(-62, 6)]],
  ["T9 a fan switches on (steady-sound escape)", [...room(-66, 60), ...room(-49, 120)]],
];

if (import.meta.main) {
  for (const [name, x] of VECTORS) {
    const a = new Ambient();
    for (const db of x) a.add(db);
    console.log([name, x.join(","), Array.from(verdicts(x)).join(""), (a.floor ?? -160).toFixed(2)].join("\t"));
  }
}

// double-tap-parity.ts -- the Mac and the Linux build must fire a double tap on exactly the same key
// sequences. Random sequences go through both: the shipped Swift binary's `--probe-option-double-tap`
// (the Mac's OptionDoubleTap) and dictation-core's port of it (crates/core/src/double_tap.rs, through
// examples/double_tap_probe.rs, built here with cargo), which the Linux build runs on evdev events
// (crates/linux/src/taps.rs, itself held to the retired Python client's taps.py by its unit tests).
// Any sequence where they disagree fails the run and is printed so it can be replayed.
//
// Events (the Mac probe's lines): down t / up t (Left Option), rdown t / rup t (Right Option),
// key t (another key), down t dirty (Left Option with another modifier held).
//
// Usage: bun tool/double-tap-parity.ts [--n 400] [--seed 1]   (exit 1 on any mismatch)
//   DICTATION_BIN=<binary> the reference (default .build/release/dictation, the Mac build). Any program
//   that speaks the probe's lines will do, so the harness itself can be checked with no Mac build.
// Until 2026-11-29 this was linux-client-tap-parity.ts, which held the Mac and the core to the
// Python client (deleted that day; its last copy is commit 15a8f2d7).
import { spawnSync } from "node:child_process";
import { dirname, join } from "node:path";
import { envVar } from "./lib/env";

const ROOT = join(dirname(import.meta.path), "..");
const BIN = envVar("DICTATION_BIN") ?? join(ROOT, ".build/release/dictation");
const REF_ARGS = envVar("DICTATION_BIN_ARGS")?.split(" ").filter(Boolean) ?? ["--probe-option-double-tap"];
const arg = (k: string, d: number) => {
  const i = Bun.argv.indexOf(k);
  return i > 0 ? Number(Bun.argv[i + 1]) : d;
};
const N = arg("--n", 400);
let seed = arg("--seed", 1);
const rnd = () => {
  seed = (seed * 1103515245 + 12345) % 2147483648;
  return seed / 2147483648;
};
const pick = <T>(xs: T[]) => xs[Math.floor(rnd() * xs.length)];

const build = spawnSync(join(ROOT, "tool/cargo-fast"), ["build", "-q", "--locked", "-p", "dictation-core", "--example", "double_tap_probe"], { cwd: ROOT, encoding: "utf8" });
if (build.status !== 0) {
  console.error(`cargo build of the core probe failed: ${build.stderr}`);
  process.exit(2);
}
const CORE = join(ROOT, "target/debug/examples/double_tap_probe");

type Step = { kind: "tap" | "key" | "hold" | "dirtytap"; side: "l" | "r"; gap: number; hold: number };
function sequence(): string[] {
  const lines: string[] = [];
  let t = 0;
  const n = 2 + Math.floor(rnd() * 6);
  for (let i = 0; i < n; i++) {
    const s: Step = {
      kind: pick(["tap", "tap", "tap", "key", "hold", "dirtytap"]),
      side: rnd() < 0.7 ? "l" : "r",
      gap: pick([0.05, 0.15, 0.3, 0.34, 0.349, 0.351, 0.36, 0.5, 2.0]),
      hold: pick([0.05, 0.1, 0.2, 0.24, 0.249, 0.251, 0.26, 0.4]),
    };
    t = +(t + s.gap).toFixed(3);
    if (s.kind === "key") {
      lines.push(`key ${t}`);
      continue;
    }
    if (s.kind === "dirtytap" && s.side === "r") s.kind = "tap"; // the probe's dirty flag is left-only
    const d = s.side === "l" ? "down" : "rdown",
      u = s.side === "l" ? "up" : "rup";
    lines.push(`${d} ${t}${s.kind === "dirtytap" ? " dirty" : ""}`);
    t = +(t + (s.kind === "hold" ? 0.4 : s.hold)).toFixed(3);
    lines.push(`${u} ${t}`);
  }
  return lines;
}

// One probe run per sequence; both sides print `t` as written, so numbers are normalised the same way.
function fires(bin: string, args: string[], lines: string[]): string {
  const r = spawnSync(bin, args, { input: lines.join("\n") + "\n", encoding: "utf8" });
  if (r.status !== 0) throw new Error(`${bin} failed: ${r.stderr}`);
  return r.stdout
    .trim()
    .split("\n")
    .filter(Boolean)
    .map((l) => l.replace(/(\d+\.\d*?)0+$/, "$1").replace(/\.$/, ""))
    .join(" ");
}

let bad = 0,
  fired = 0;
for (let i = 0; i < N; i++) {
  const lines = sequence();
  const mac = fires(BIN, REF_ARGS, lines);
  const core = fires(CORE, [], lines);
  if (mac) fired++;
  if (mac !== core) {
    bad++;
    if (bad <= 5) console.log(`MISMATCH #${i}\n  events: ${lines.join(" | ")}\n  mac:    ${mac || "(none)"}\n  core:   ${core || "(none)"}`);
  }
}
console.log(`double-tap parity (${BIN === CORE ? "dictation-core against itself" : BIN} vs dictation-core): ${N - bad}/${N} sequences agree (${fired} with a double tap), ${bad} mismatch(es)`);
process.exit(bad ? 1 : 0);

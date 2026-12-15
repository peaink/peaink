// gate-summary -- run a gate with its full output in a log file and print only a short summary (item 592).
//
//   bun tool/gate-summary.ts run --label L [--verbose] -- CMD...   run CMD, log everything, print the summary
//   bun tool/gate-summary.ts show LOG [--label L]                   the summary of a log written earlier
//   bun tool/gate-summary.ts log-dir                                where the logs are
//
// WHY (owner, 2026-12-13: "keep worker conversations small"): item 587's ledger found 97 % of a feature's tokens are
// cache reads of the conversation, and every byte a gate prints into a worker's conversation is read again on every
// later turn. A full Mac release tier printed hundreds of kilobytes. So every gate entry point (tool/gate, ops/
// gate-linux.sh, vm.sh, the Windows units, repo-check: all of them through gate-reuse.ts run, plus vm.sh run alone and
// the release driver) writes the full output to a log file and prints this, the one summary format:
//
//   <label>: PASS|FAIL (exit N) in S s; T steps (P pass, F fail, K skip); log <path>
//     pass     12.8s  inkwire-win:conformance              one line per step: a moon task, a `::gate-time::` suite,
//     FAIL      3.1s  inkwire:test-cancel                  or a nested gate-time run (vm.sh's commands)
//       failed: <test name>; <test name>                    a failed step: the failing tests' names (up to 10)
//       | <line>                                            and its last relevant lines (up to 8)
//
// A gate that is reused prints gate-reuse.ts's one line instead (`<unit>: reused pass from ...`).
// --verbose (or DICTATION_GATE_VERBOSE=1) also streams the full output, as before. Inside another summarized run
// (DICTATION_GATE_LOG is set) it only passes the output through, so a nested gate's lines land in the outer log once.
// Logs: $(git rev-parse --git-common-dir)/inkwire-gate-times/logs/ (DICTATION_GATE_LOG_DIR overrides), kept 14 days.
// Exit: the command's own; 64 usage; 127 the command could not start.
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, createWriteStream } from "node:fs";
import { join, basename } from "node:path";
import { constants } from "node:os";
import { envVar } from "./lib/env";

type Rec = Record<string, unknown>;
export type Step = { name: string; secs: number | null; status: string };

const sh = (cmd: string[], cwd?: string): string => {
  const p = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  return p.exitCode === 0 ? p.stdout.toString().trim() : "";
};

export function logDir(): string {
  const set = envVar("DICTATION_GATE_LOG_DIR");
  if (set) return set;
  const common = sh(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"]) || sh(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"], import.meta.dir);
  return join(common || join(import.meta.dir, "..", ".build"), "inkwire-gate-times", "logs");
}

// The moon tasks of the run that wrote .moon/cache/runReport.json at or after `since` (ms); [] when none did.
export function moonTasks(root: string, since: number): Rec[] {
  const f = join(root, ".moon", "cache", "runReport.json");
  if (!existsSync(f) || statSync(f).mtimeMs < since) return [];
  try {
    const r = JSON.parse(readFileSync(f, "utf8"));
    return (r.actions ?? [])
      .filter((a: Rec) => (a.node as Rec)?.action === "run-task")
      .map((a: Rec) => {
        const d = a.duration as { secs: number; nanos: number } | undefined;
        return {
          name: ((a.node as Rec).params as Rec).target,
          secs: d ? +(d.secs + d.nanos / 1e9).toFixed(3) : null,
          status: a.status,
          started: a.startedAt,
        };
      });
  } catch {
    return [];
  }
}

const ESC = String.fromCharCode(27);
const BEL = String.fromCharCode(7);
const ANSI = new RegExp(`${ESC}\\[[0-9;?]*[A-Za-z]|${ESC}\\][^${BEL}]*${BEL}|\\r`, "g");
const clip = (s: string, n = 160) => (s.length > n ? s.slice(0, n - 1) + "…" : s);
const norm = (s: string) => (/^(passed|pass|ok|success)$/i.test(s) ? "pass" : /^(failed|fail|failure|error|aborted|timed-?out)$/i.test(s) ? "FAIL" : /^(skipped|skip)$/i.test(s) ? "skip" : s.toLowerCase());

// The names of failing tests in these lines: shell suites' `FAIL  name`, nextest's `FAIL [ 0.01s] crate test`,
// cargo test's `test a::b ... FAILED`, bun's `(fail) a > b`, TAP's `not ok N - name`, `✗ name`.
export function failedTests(lines: string[]): string[] {
  const out: string[] = [];
  for (const l of lines) {
    const m =
      l.match(/^\s*FAIL\s+\[\s*[\d.]+s\]\s+(.+)$/) ??
      l.match(/^\s*FAIL:?\s+(.+)$/) ??
      l.match(/^\s*test (\S+) \.\.\. FAILED\b/) ??
      l.match(/^\s*\(fail\)\s+(.+?)(?:\s+\[[\d.]+m?s\])?$/) ??
      l.match(/^\s*not ok \d+\s*-?\s*(.+)$/) ??
      l.match(/^\s*[✗✘]\s+(.+)$/);
    if (m) {
      const n = clip(m[1].trim(), 120);
      if (!out.includes(n)) out.push(n);
    }
  }
  return out;
}

const RELEVANT = /fail|error|panic|assert|expected|refused|timed out|not ok|✗|✘|exit code|exited/i;
// The machine-readable lines are counted as steps, never shown as output.
const MARKER = /::gate-time(-junit)?:: /;
// A test runner's closing tally: bun's and cargo's counts, nextest's summary line.
const TALLY = /^\s*(\d+ (pass|fail|skip|todo)\b|\d+ expect\(\) calls|Ran \d+ tests? across|bun test v[\d.]|test result: |Summary \[)/;

// The steps a run's output names: `::gate-time:: {"suite":..}` lines, and the closing line of every nested
// tool/gate-time.ts run (`gate-time: LABEL [plat] exit N, wall S s`), unless moon tasks carry the detail.
export function stepsFromLog(lines: string[], moon: Rec[]): Step[] {
  const steps: Step[] = moon.map((t) => ({ name: String(t.name), secs: typeof t.secs === "number" ? t.secs : null, status: norm(String(t.status ?? "")) }));
  for (const l of lines) {
    const s = l.match(/::gate-time:: (\{.*\})\s*$/);
    if (s) {
      try {
        const j = JSON.parse(s[1]);
        steps.push({ name: String(j.suite), secs: typeof j.secs === "number" ? j.secs : null, status: norm(String(j.status ?? "")) });
      } catch {}
      continue;
    }
    const g = !moon.length && l.match(/^gate-time: (.+?) \[\w+\] exit (\d+), wall ([\d.]+) s/);
    if (g) steps.push({ name: g[1], secs: +g[3], status: g[2] === "0" ? "pass" : "FAIL" });
  }
  return steps;
}

export function summarize(o: { label: string; code: number; secs: number; log: string; logPath: string; moon?: Rec[] }): string {
  const lines = o.log.replace(ANSI, "").split("\n");
  const steps = stepsFromLog(lines, o.moon ?? []);
  const n = (st: string) => steps.filter((s) => s.status === st).length;
  const out = [
    `${o.label}: ${o.code === 0 ? "PASS" : "FAIL"} (exit ${o.code}) in ${o.secs.toFixed(1)} s; ${steps.length} steps (${n("pass")} pass, ${n("FAIL")} fail, ${n("skip")} skip); log ${o.logPath}`,
  ];
  const MAX = 120;
  // Failures first, so a reader who stops early has seen them.
  const ordered = [...steps.filter((s) => s.status === "FAIL"), ...steps.filter((s) => s.status !== "FAIL")];
  for (const s of ordered.slice(0, MAX)) {
    out.push(`  ${s.status.padEnd(5)} ${s.secs === null ? "     -" : `${s.secs.toFixed(1)}s`.padStart(7)}  ${s.name}`);
    if (s.status !== "FAIL") continue;
    // A moon task's own lines carry its target as a prefix (`proj:task | ...`); otherwise read the whole log.
    const own = lines.filter((l) => l.startsWith(`${s.name} | `) && !MARKER.test(l)).map((l) => l.slice(s.name.length + 3));
    const pool = own.length ? own : lines;
    const t = failedTests(pool);
    if (t.length) out.push(`      failed: ${t.slice(0, 10).join("; ")}${t.length > 10 ? `; … ${t.length - 10} more` : ""}`);
    // Its last 8 lines, leaving out a test runner's closing tally (it says nothing the header does not).
    const rel = (own.length ? own : lines.filter((l) => RELEVANT.test(l) && !MARKER.test(l))).filter((l) => l.trim() && !TALLY.test(l));
    for (const l of rel.slice(-8)) out.push(`      | ${clip(l.trimEnd())}`);
  }
  if (steps.length > MAX) out.push(`  … ${steps.length - MAX} more steps in the log`);
  if (o.code !== 0 && !steps.some((s) => s.status === "FAIL")) {
    // Failed before or outside any step: its last lines.
    for (const l of lines.filter((x) => x.trim()).slice(-8)) out.push(`  | ${clip(l.trimEnd())}`);
  }
  return out.join("\n");
}

function prune(dir: string) {
  const old = Date.now() - 14 * 86400_000;
  try {
    for (const f of readdirSync(dir)) if (f.endsWith(".log") && statSync(join(dir, f)).mtimeMs < old) rmSync(join(dir, f), { force: true });
  } catch {}
}

const exitOf = (p: { signalCode: string | null; exitCode: number | null }, exited: number) =>
  p.signalCode ? 128 + ((constants.signals as Record<string, number>)[p.signalCode] ?? 1) : exited;

// Run cmd the summarized way (see the header); returns its exit code. The one implementation every gate uses.
export async function captureRun(label: string, cmd: string[], o: { verbose?: boolean } = {}): Promise<number> {
  if (envVar("DICTATION_GATE_LOG")) {
    // Nested: the outer run logs and summarizes.
    let p: ReturnType<typeof Bun.spawn>;
    try {
      p = Bun.spawn(cmd, { stdio: ["inherit", "inherit", "inherit"] });
    } catch (e) {
      console.error(`gate-summary: cannot start ${cmd[0]}: ${(e as Error).message}`);
      return 127;
    }
    return exitOf(p, await p.exited);
  }
  const verbose = o.verbose || envVar("DICTATION_GATE_VERBOSE") === "1";
  const dir = logDir();
  mkdirSync(dir, { recursive: true });
  prune(dir);
  const stamp = new Date().toISOString().replace(/[-:]/g, "").replace(/\.\d+Z$/, "Z");
  const path = join(dir, `${label.replace(/[^\w.-]+/g, "_")}-${stamp}-${process.pid}.log`);
  const file = createWriteStream(path);
  const t0 = performance.now();
  const since = Date.now();
  let p: ReturnType<typeof Bun.spawn>;
  try {
    p = Bun.spawn(cmd, { stdin: "inherit", stdout: "pipe", stderr: "pipe", env: { ...process.env, DICTATION_GATE_LOG: path } });
  } catch (e) {
    console.error(`gate-summary: cannot start ${cmd[0]}: ${(e as Error).message}`);
    return 127;
  }
  const chunks: Buffer[] = [];
  const pump = async (s: ReadableStream<Uint8Array>, to: NodeJS.WriteStream) => {
    for await (const c of s) {
      const b = Buffer.from(c);
      chunks.push(b);
      file.write(b);
      if (verbose) to.write(b);
    }
  };
  await Promise.all([pump(p.stdout as ReadableStream<Uint8Array>, process.stdout), pump(p.stderr as ReadableStream<Uint8Array>, process.stderr)]);
  const code = exitOf(p, await p.exited);
  await new Promise<void>((r) => file.end(() => r()));
  const root = sh(["git", "rev-parse", "--show-toplevel"]) || process.cwd();
  console.error(summarize({ label, code, secs: (performance.now() - t0) / 1000, log: Buffer.concat(chunks).toString("utf8"), logPath: path, moon: moonTasks(root, since) }));
  return code;
}

if (import.meta.main) {
  const [sub, ...rest] = process.argv.slice(2);
  const flag = (n: string) => (rest.indexOf(n) >= 0 ? rest[rest.indexOf(n) + 1] : undefined);
  if (sub === "run") {
    const sep = rest.indexOf("--");
    const label = flag("--label");
    if (sep < 0 || sep === rest.length - 1 || !label) {
      console.error("usage: gate-summary run --label L [--verbose] -- CMD...");
      process.exit(64);
    }
    process.exit(await captureRun(label, rest.slice(sep + 1), { verbose: rest.slice(0, sep).includes("--verbose") }));
  } else if (sub === "show" && rest[0]) {
    const log = readFileSync(rest[0], "utf8");
    console.log(summarize({ label: flag("--label") ?? basename(rest[0], ".log"), code: /\bFAIL\b/.test(log) ? 1 : 0, secs: 0, log, logPath: rest[0] }));
  } else if (sub === "log-dir") console.log(logDir());
  else {
    console.error("usage: gate-summary run --label L [--verbose] -- CMD... | show LOG [--label L] | log-dir");
    process.exit(64);
  }
}

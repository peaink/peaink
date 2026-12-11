#!/usr/bin/env bun
// gate-time -- time every Inkwire test run and keep one JSON line per run, then say where the time goes.
//
//   bun tool/gate-time.ts run [--label L] [--platform mac|linux|windows|all] [--no-log] -- CMD...
//   bun tool/gate-time.ts report [--runs N] [--platform P] [--label L] [--top K] [--json]
//   bun tool/gate-time.ts log-path
//
// WHY (owner, 2026-11-29: "On every future test run, measure and log testing time, identify the most time-consuming
// tests, and minimize their duration"): moon prints a total and nothing else, cargo prints nothing per test, and the
// shell suites inside one task (crates/mac/tool/gate.sh, the scratch machine's suites) are invisible to both. So one
// wrapper runs the command and records, per run:
//   * wall time, CPU time (user and system, every descendant the command waited for), the largest single process's
//     peak RSS, and the whole process tree's peak RSS (sampled every 0.5 s, as run-capped's watchdog does);
//   * the machine's load when the run started and how many other rustc were running (other sessions build on this
//     Mac too: a run beside them is slower for reasons that are not the tests');
//   * the sccache hit and miss counts the run added (rustc under sccache runs in the sccache server, which is not a
//     child of the run, so its compile CPU is NOT in the CPU time; the hits say how much compiling was skipped);
//   * every moon task's duration and status, from the run's .moon/cache/runReport.json;
//   * every suite a script reported with a `::gate-time:: {"suite":...,"secs":...,"status":...}` line (tool/lib/
//     gate-time.sh prints them), and every test case in a JUnit file a script named with `::gate-time-junit:: PATH`
//     (cargo nextest's, target/nextest/<profile>/junit.xml).
// The log lives in the repository's local state, shared by every worktree and never committed:
// $(git rev-parse --git-common-dir)/inkwire-gate-times/runs.jsonl (DICTATION_GATE_TIMES overrides the file).
// The command's own exit code is gate-time's; the log line is written either way.
import { appendFileSync, existsSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { hostname, loadavg, cpus, platform as osPlatform } from "node:os";
import { envVar } from "./lib/env";

type Rec = Record<string, unknown>;
const argv = process.argv.slice(2);
const sh = (cmd: string[], cwd?: string): string => {
  const p = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  return p.exitCode === 0 ? p.stdout.toString().trim() : "";
};

function logPath(): string {
  const set = envVar("DICTATION_GATE_TIMES");
  if (set) return set;
  const common = sh(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"], import.meta.dir);
  return join(common || join(import.meta.dir, "..", ".build"), "inkwire-gate-times", "runs.jsonl");
}

function flag(args: string[], name: string, dflt?: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : dflt;
}

const sumValues = (o: Record<string, number> | undefined) => Object.values(o ?? {}).reduce((a, b) => a + b, 0);

function sccacheStats(): { hits: number; misses: number } | null {
  const out = sh(["sccache", "--show-stats", "--stats-format", "json"]);
  if (!out) return null;
  try {
    const s = JSON.parse(out).stats;
    return { hits: sumValues(s.cache_hits?.counts), misses: sumValues(s.cache_misses?.counts) };
  } catch {
    return null;
  }
}

// Sum of RSS (KB) over the process tree under `root`, from one `ps` call.
function treeRssKb(root: number): number {
  const out = sh(["ps", "-axo", "pid=,ppid=,rss="]);
  const kids = new Map<number, number[]>();
  const rss = new Map<number, number>();
  for (const line of out.split("\n")) {
    const [pid, ppid, kb] = line.trim().split(/\s+/).map(Number);
    if (!pid) continue;
    rss.set(pid, kb || 0);
    (kids.get(ppid) ?? kids.set(ppid, []).get(ppid)!).push(pid);
  }
  let total = 0;
  const stack = [root];
  while (stack.length) {
    const p = stack.pop()!;
    total += rss.get(p) ?? 0;
    stack.push(...(kids.get(p) ?? []));
  }
  return total;
}

function moonTasks(root: string, since: number): Rec[] {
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

// JUnit (cargo nextest's): <testcase name=".." classname=".." time=".."> with <failure>/<skipped> children.
function junitCases(file: string, suite: string): Rec[] {
  if (!existsSync(file)) return [];
  const xml = readFileSync(file, "utf8");
  const out: Rec[] = [];
  const re = /<testcase\b([^>]*?)(\/>|>([\s\S]*?)<\/testcase>)/g;
  for (const m of xml.matchAll(re)) {
    const attr = (k: string) => m[1].match(new RegExp(`\\b${k}="([^"]*)"`))?.[1] ?? "";
    const body = m[3] ?? "";
    const status = /<(failure|error)\b/.test(body) ? "fail" : /<skipped\b/.test(body) ? "skip" : "pass";
    out.push({ suite, name: `${attr("classname")}::${attr("name")}`, secs: +Number(attr("time")).toFixed(3), status });
  }
  return out;
}

async function run(args: string[]): Promise<number> {
  const sep = args.indexOf("--");
  if (sep < 0 || sep === args.length - 1) {
    console.error("usage: gate-time run [--label L] [--platform P] [--no-log] -- CMD...");
    return 64;
  }
  const opts = args.slice(0, sep);
  const cmd = args.slice(sep + 1);
  const label = flag(opts, "--label") ?? cmd.join(" ").slice(0, 80);
  const plat = flag(opts, "--platform") ?? "mac";
  const repo = sh(["git", "rev-parse", "--show-toplevel"]) || process.cwd();
  const startedAt = new Date();
  const t0 = performance.now();
  const sc0 = sccacheStats();
  const rustcOthers = sh(["pgrep", "-x", "rustc"]).split("\n").filter(Boolean).length;
  const load = loadavg().map((x) => +x.toFixed(2));

  let proc: ReturnType<typeof Bun.spawn>;
  try {
    proc = Bun.spawn(cmd, { stdin: "inherit", stdout: "pipe", stderr: "inherit", env: { ...process.env, DICTATION_GATE_TIME: "1" } });
  } catch (e) {
    console.error(`gate-time: cannot start ${cmd[0]}: ${(e as Error).message}`);
    return 127;
  }
  let peakKb = 0;
  const sampler = setInterval(() => {
    peakKb = Math.max(peakKb, treeRssKb(proc.pid));
  }, 500);
  const suites: Rec[] = [];
  const junits: [string, string][] = [];
  const dec = new TextDecoder();
  let buf = "";
  const scan = (line: string) => {
    const s = line.match(/::gate-time:: (\{.*\})\s*$/);
    if (s) {
      try {
        suites.push(JSON.parse(s[1]));
      } catch {}
    }
    const j = line.match(/::gate-time-junit:: (\S+)(?: (\S+))?\s*$/);
    if (j) junits.push([isAbsolute(j[1]) ? j[1] : resolve(process.cwd(), j[1]), j[2] ?? j[1]]);
  };
  for await (const chunk of proc.stdout as ReadableStream<Uint8Array>) {
    process.stdout.write(chunk);
    buf += dec.decode(chunk, { stream: true });
    const lines = buf.split("\n");
    buf = lines.pop()!;
    lines.forEach(scan);
  }
  if (buf) scan(buf);
  const code = await proc.exited;
  clearInterval(sampler);
  const wall = (performance.now() - t0) / 1000;
  const ru = proc.resourceUsage();
  const sc1 = sccacheStats();
  // ru_maxrss: bytes on macOS, KB on Linux.
  const maxRss = ru ? Number(ru.maxRSS) / (osPlatform() === "darwin" ? 1 : 1 / 1024) : 0;
  const tests = junits.flatMap(([f, s]) => junitCases(f, s));
  // Only a moon run's own report: another moon run in this worktree that ends meanwhile would write one too.
  const tasks = cmd.some((a) => /(^|\/)moon$/.test(a)) ? moonTasks(repo, startedAt.getTime()) : [];
  const rec: Rec = {
    v: 1,
    started_at: startedAt.toISOString(),
    host: hostname().split(".")[0],
    platform: plat,
    label,
    cmd: cmd.join(" "),
    git: {
      sha: sh(["git", "rev-parse", "--short=12", "HEAD"]),
      branch: sh(["git", "rev-parse", "--abbrev-ref", "HEAD"]),
      dirty: sh(["git", "status", "--porcelain", "--untracked-files=no"]) !== "",
    },
    exit: code,
    wall_s: +wall.toFixed(2),
    cpu_user_s: ru ? +(Number(ru.cpuTime.user) / 1e6).toFixed(2) : null,
    cpu_sys_s: ru ? +(Number(ru.cpuTime.system) / 1e6).toFixed(2) : null,
    max_rss_mb: +(maxRss / 1048576).toFixed(1),
    peak_tree_rss_mb: +(peakKb / 1024).toFixed(1),
    load_start: load,
    ncpu: cpus().length,
    rustc_running_at_start: rustcOthers,
    // null when the server restarted mid-run (its counters start again from zero).
    sccache: sc0 && sc1 && sc1.hits >= sc0.hits && sc1.misses >= sc0.misses ? { hits: sc1.hits - sc0.hits, misses: sc1.misses - sc0.misses } : null,
    tasks,
    suites,
    tests,
  };
  if (!opts.includes("--no-log")) {
    const f = logPath();
    mkdirSync(dirname(f), { recursive: true });
    appendFileSync(f, JSON.stringify(rec) + "\n");
  }
  const slow = [...tasks, ...suites].filter((t) => typeof t.secs === "number").toSorted((a, b) => (b.secs as number) - (a.secs as number));
  console.error(
    `gate-time: ${label} [${plat}] exit ${code}, wall ${rec.wall_s} s, cpu ${rec.cpu_user_s}+${rec.cpu_sys_s} s, peak tree ${rec.peak_tree_rss_mb} MB, ` +
      `load ${load[0]}, ${tasks.length} tasks, ${suites.length} suites, ${tests.length} tests` +
      (slow.length ? `; slowest: ${slow.slice(0, 5).map((t) => `${t.name ?? t.suite} ${t.secs}s`).join(", ")}` : ""),
  );
  return code;
}

const median = (xs: number[]) => {
  const s = xs.toSorted((a, b) => a - b);
  return s.length ? (s.length % 2 ? s[(s.length - 1) / 2] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2) : NaN;
};

function report(args: string[]): number {
  const f = logPath();
  if (!existsSync(f)) {
    console.error(`no runs logged yet (${f})`);
    return 1;
  }
  const nRuns = Number(flag(args, "--runs", "10"));
  const top = Number(flag(args, "--top", "15"));
  const plat = flag(args, "--platform");
  const label = flag(args, "--label");
  const runs = readFileSync(f, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l) as Rec)
    .filter((r) => (!plat || r.platform === plat) && (!label || r.label === label));
  const recent = runs.slice(-nRuns);
  // Slowest items: median over the recent runs that passed (a failed run stops early and times nothing useful).
  const items = new Map<string, { kind: string; secs: number[]; fails: number }>();
  for (const r of recent) {
    const add = (kind: string, name: string, secs: unknown, status: unknown) => {
      if (typeof secs !== "number") return;
      const k = `${kind}\t${name}`;
      const e = items.get(k) ?? items.set(k, { kind, secs: [], fails: 0 }).get(k)!;
      e.secs.push(secs);
      if (status === "fail" || status === "failed") e.fails++;
    };
    for (const t of (r.tasks as Rec[]) ?? []) add("task", String(t.name), t.secs, t.status);
    for (const s of (r.suites as Rec[]) ?? []) add("suite", String(s.suite), s.secs, s.status);
    for (const t of (r.tests as Rec[]) ?? []) add("test", `${t.suite}: ${t.name}`, t.secs, t.status);
  }
  const ranked = [...items.entries()]
    .map(([k, v]) => ({ kind: v.kind, name: k.split("\t")[1], median_s: +median(v.secs).toFixed(2), runs: v.secs.length, fails: v.fails }))
    .toSorted((a, b) => b.median_s - a.median_s);
  // Totals per platform and label, over time.
  const totals = recent.map((r) => ({
    at: String(r.started_at).slice(0, 16),
    platform: r.platform,
    label: r.label,
    sha: (r.git as Rec)?.sha,
    exit: r.exit,
    wall_s: r.wall_s,
    cpu_s: +(((r.cpu_user_s as number) ?? 0) + ((r.cpu_sys_s as number) ?? 0)).toFixed(1),
    peak_tree_mb: r.peak_tree_rss_mb,
    load: (r.load_start as number[])?.[0],
    sccache_hit_miss: r.sccache ? `${(r.sccache as Rec).hits}/${(r.sccache as Rec).misses}` : "",
  }));
  const trend = new Map<string, number[]>();
  for (const r of runs.filter((x) => x.exit === 0)) {
    const k = `${r.platform}\t${r.label}`;
    (trend.get(k) ?? trend.set(k, []).get(k)!).push(r.wall_s as number);
  }
  if (args.includes("--json")) {
    console.log(JSON.stringify({ log: f, totals, slowest: ranked.slice(0, top), trend: Object.fromEntries(trend) }, null, 1));
    return 0;
  }
  console.log(`log: ${f} (${runs.length} matching runs; the last ${recent.length} shown)\n`);
  console.log("RUNS");
  console.table(totals);
  console.log(`\nSLOWEST (median over the shown runs; ${top} of ${ranked.length})`);
  console.table(ranked.slice(0, top));
  console.log("\nTREND (passing runs: first, median, latest wall seconds)");
  console.table(
    [...trend.entries()].map(([k, v]) => ({ platform: k.split("\t")[0], label: k.split("\t")[1], runs: v.length, first: v[0], median: +median(v).toFixed(1), latest: v.at(-1) })),
  );
  return 0;
}

const [sub, ...rest] = argv;
if (sub === "run") process.exit(await run(rest));
else if (sub === "report") process.exit(report(rest));
else if (sub === "log-path") console.log(logPath());
else {
  console.error("usage: gate-time run|report|log-path (see the header)");
  process.exit(64);
}

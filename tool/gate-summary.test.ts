// gate-summary.test.ts -- the one summary format (item 592): what a worker sees of a gate run, and that the full output
// is in the log file, not on the terminal.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { failedTests, stepsFromLog, summarize } from "./gate-summary";

const TOOL = join(import.meta.dir, "gate-summary.ts");

describe("summarize", () => {
  test("a pass: one header line and one line per moon task, no output lines", () => {
    const log = Array.from({ length: 5000 }, (_, i) => `inkwire:test-a | line ${i}`).join("\n");
    const s = summarize({ label: "mac-release", code: 0, secs: 812.4, log, logPath: "/l", moon: [{ name: "inkwire:test-a", secs: 12.84, status: "passed" }, { name: "inkwire:build", secs: 0.3, status: "skipped" }] });
    expect(s.split("\n")).toEqual(["mac-release: PASS (exit 0) in 812.4 s; 2 steps (1 pass, 0 fail, 1 skip); log /l", "  pass    12.8s  inkwire:test-a", "  skip     0.3s  inkwire:build"]);
  });

  test("a failed moon task comes first, with its failing tests and its own last lines", () => {
    const log = ["inkwire:test-b | other", "inkwire:test-a | start", "inkwire:test-a |   FAIL  the cancel closes the request", "inkwire:test-a | expected 0 got 1", "unrelated error elsewhere"].join("\n");
    const s = summarize({ label: "u", code: 1, secs: 1, log, logPath: "/l", moon: [{ name: "inkwire:test-b", secs: 1, status: "passed" }, { name: "inkwire:test-a", secs: 2, status: "failed" }] }).split("\n");
    expect(s[1]).toBe("  FAIL     2.0s  inkwire:test-a");
    expect(s[2]).toBe("      failed: the cancel closes the request");
    expect(s.slice(3, 6)).toEqual(["      | start", "      |   FAIL  the cancel closes the request", "      | expected 0 got 1"]);
    expect(s.join("\n")).not.toContain("unrelated");
  });

  test("a failure's lines end at its last failure line, not at the runner's closing tally", () => {
    const own = ["- []", "+ [ a finding ]", "(fail) the export > zero findings [5.1ms]", " 50 pass", " 1 fail", "Ran 51 tests across 8 files."];
    const s = summarize({ label: "u", code: 1, secs: 1, log: own.map((l) => `repo:t | ${l}`).join("\n"), logPath: "/l", moon: [{ name: "repo:t", secs: 1, status: "failed" }] });
    expect(s).toContain("      | + [ a finding ]");
    expect(s).not.toContain("Ran 51 tests");
  });

  test("the failing test formats of every runner the gates use", () => {
    expect(
      failedTests([
        "  FAIL  shell suite check",
        "        FAIL [   0.010s] dictation-core keyterms::cap",
        "test pill::tests::hit ... FAILED",
        "(fail) gate-reuse > a docs-only commit reuses [12.00ms]",
        "not ok 3 - tap order",
        "✗ the panel opens",
        "test pill::tests::ok ... ok",
      ]),
    ).toEqual(["shell suite check", "dictation-core keyterms::cap", "pill::tests::hit", "gate-reuse > a docs-only commit reuses", "tap order", "the panel opens"]);
  });

  test("steps from ::gate-time:: suites and nested gate-time runs; the latter dropped when moon tasks carry the detail", () => {
    const lines = ['::gate-time:: {"suite":"wine:prefix","secs":1.5,"status":"pass"}', "gate-time: vm.sh build [linux] exit 0, wall 41.2 s, cpu 1+1 s", "gate-time: vm.sh validate [linux] exit 2, wall 9 s, cpu"];
    expect(stepsFromLog(lines, [])).toEqual([
      { name: "wine:prefix", secs: 1.5, status: "pass" },
      { name: "vm.sh build", secs: 41.2, status: "pass" },
      { name: "vm.sh validate", secs: 9, status: "FAIL" },
    ]);
    expect(stepsFromLog(lines, [{ name: "p:t", secs: 1, status: "passed" }]).map((s) => s.name)).toEqual(["p:t", "wine:prefix"]);
  });

  test("a failure outside any step prints the log's last lines; long lines are cut", () => {
    const s = summarize({ label: "u", code: 2, secs: 1, log: `a\nb\n${"x".repeat(500)}\n`, logPath: "/l" }).split("\n");
    expect(s[0]).toContain("FAIL (exit 2)");
    expect(s.slice(1, 3)).toEqual(["  | a", "  | b"]);
    expect(s[3].length).toBeLessThan(170);
  });
});

/** The limit of a test that starts another program (the gate-summary tool): its time depends on the load (issue 660). */
const SPAWNS_MS = 30_000;

describe("run", () => {
  const sh = "for i in $(seq 1 300); do echo out-line-$i; echo err-line-$i >&2; done; echo '  FAIL  planted check'; exit 3";
  const go = (env: Record<string, string>, extra: string[] = []) => {
    const dir = mkdtempSync(join(tmpdir(), "gate-summary-"));
    const p = Bun.spawnSync(["bun", TOOL, "run", "--label", "t", ...extra, "--", "sh", "-c", sh], { cwd: dir, stdout: "pipe", stderr: "pipe", env: { ...process.env, DICTATION_GATE_LOG: "", DICTATION_GATE_VERBOSE: "", DICTATION_GATE_LOG_DIR: join(dir, "logs"), ...env } });
    return { dir, code: p.exitCode, out: p.stdout.toString(), err: p.stderr.toString() };
  };

  test("the full output goes to the log; the terminal gets the summary and the exit code", () => {
    const r = go({});
    expect(r.code).toBe(3);
    expect(r.out).toBe("");
    expect(r.err).not.toContain("out-line-1\n");
    expect(r.err).toContain("t: FAIL (exit 3)");
    // stdout and stderr are pumped at once, so either stream's last line may end the log (under load, stderr's did).
    expect(r.err).toMatch(/  \| (out|err)-line-300\n/);
    expect(r.err.length).toBeLessThan(1200);
    const logs = readdirSync(join(r.dir, "logs"));
    expect(logs.length).toBe(1);
    const log = readFileSync(join(r.dir, "logs", logs[0]), "utf8");
    expect(log).toContain("out-line-150\n");
    expect(log).toContain("err-line-150\n");
    expect(r.err).toContain(join(r.dir, "logs", logs[0]));
  }, SPAWNS_MS);

  test("--verbose streams the full output as well", () => {
    const r = go({}, ["--verbose"]);
    expect(r.out).toContain("out-line-150\n");
    expect(r.err).toContain("t: FAIL (exit 3)");
  }, SPAWNS_MS);

  test("inside a run that already logs, it only passes the output through", () => {
    const r = go({ DICTATION_GATE_LOG: "/outer.log" });
    expect(r.code).toBe(3);
    expect(r.out).toContain("out-line-300\n");
    expect(r.err).not.toContain("t: FAIL");
  }, SPAWNS_MS);
});

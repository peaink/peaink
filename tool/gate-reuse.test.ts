// gate-reuse.test.ts -- the reuse rule on throwaway repositories: a pass is reused only at the same fingerprint (every
// input's git object, the tool outputs, the declared variables), never after a failed or interrupted run, never with an
// uncommitted input; plus the Cargo refinement, lint and the replay's arithmetic. `bun test tool/gate-reuse.test.ts`.
import { afterEach, beforeEach, describe, expect, test, setDefaultTimeout } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { envReads, fingerprint, lint, loadConfig, replayRows, resolveInputs, scriptKind, type ReplayRow, type Unit } from "./gate-reuse";
import { PREFIXES } from "./lib/env";

// Every test here starts git and the gate tool (bun): its time depends on how busy the Mac is, not on what it
// checks, and on a loaded Mac such tests hit Bun's 5 s limit (issue 660). So 30 s here; the checks are unchanged.
setDefaultTimeout(30_000);

const TOOL = join(import.meta.dir, "gate-reuse.ts");
let dir = "";
// the throwaway repositories get no global configuration, template or hooks (a machine's commit hooks are not under test)
const GIT_ISOLATED = { GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1", GIT_TEMPLATE_DIR: "" };
let ledger = "";
// the caller's own variables of the project's prefixes stay out (a gate started inside another sets some)
const CLEAN_ENV = Object.fromEntries(Object.entries(process.env).filter(([k]) => !PREFIXES.some((p) => k.startsWith(p))));

function sh(cmd: string[], cwd = dir) {
  const p = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe", env: { ...process.env, ...GIT_ISOLATED, GIT_AUTHOR_DATE: "2026-01-01T00:00:00Z", GIT_COMMITTER_DATE: "2026-01-01T00:00:00Z" } });
  if (p.exitCode !== 0) throw new Error(`${cmd.join(" ")}: ${p.stderr}`);
  return p.stdout.toString();
}
function write(path: string, text: string) {
  mkdirSync(join(dir, path, ".."), { recursive: true });
  writeFileSync(join(dir, path), text);
}
function commit(msg: string) {
  sh(["git", "add", "-A"]);
  sh(["git", "commit", "-qm", msg]);
}
const UNITS = `
[inputs.app]
paths = ["src", "fixtures"]
exclude = ["src/**/*.notes"]
[tools.app]
cmds = ["cat .tool-version"]
[unit.app-smoke]
inputs = "app"
tools = "app"
env = ["DICTATION_PROFILE"]
no_reuse_env = ["BIN"]
satisfied_by = ["app-release"]
[unit.app-release]
inputs = "app"
tools = "app"
env = ["DICTATION_PROFILE"]
`;
/** One gate run through the CLI: exit code, combined output, and whether the command itself ran. */
function gate(unit: string, code = 0, extra: string[] = [], env: Record<string, string> = {}) {
  const marker = join(dir, ".ran");
  rmSync(marker, { force: true });
  const p = Bun.spawnSync(["bun", TOOL, "run", unit, "--units-only", "--units", join(dir, "units.toml"), ...extra, "--", "sh", "-c", `touch ${marker}; exit ${code}`], {
    cwd: dir, stdout: "pipe", stderr: "pipe",
    env: { ...CLEAN_ENV, ...GIT_ISOLATED, DICTATION_GATE_PASSES: ledger, DICTATION_GATE_FULL: "", DICTATION_PROFILE: "", BIN: "", ...env },
  });
  return { code: p.exitCode, out: p.stdout.toString() + p.stderr.toString(), ran: existsSync(marker) };
}
const passes = () => (existsSync(ledger) ? readFileSync(ledger, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l)).filter((r) => r.event === "pass") : []);

beforeEach(() => {
  dir = realpathSync(mkdtempSync(join(tmpdir(), "gate-reuse-")));
  ledger = join(dir, ".ledger", "passes.jsonl");
  sh(["git", "init", "-q", "-b", "main"]);
  sh(["git", "config", "user.email", "gate-reuse-test"]);
  sh(["git", "config", "user.name", "t"]);
  write(".gitignore", ".ran\n.ledger/\n.tool-version\n");
  write(".tool-version", "tool 1.0\n");
  write("units.toml", UNITS);
  write("src/a.rs", "fn a() {}\n");
  write("src/a.notes", "notes\n");
  write("fixtures/f.txt", "fixture\n");
  write("docs/readme.md", "# docs\n");
  commit("one");
});
afterEach(() => rmSync(dir, { recursive: true, force: true }));

describe("run", () => {
  test("a pass is recorded, and the same inputs reuse it without running", () => {
    const a = gate("app-smoke");
    expect(a).toMatchObject({ code: 0, ran: true });
    expect(passes()).toHaveLength(1);
    const b = gate("app-smoke");
    expect(b.code).toBe(0);
    expect(b.ran).toBe(false);
    expect(b.out).toMatch(/^app-smoke: reused pass from [0-9a-f]{12} at \d{4}-\d\d-\d\dT[\d:.]+Z: inputs unchanged$/m);
  });

  test("a docs-only commit on top (a rebase onto a main that changed nothing read) reuses", () => {
    gate("app-smoke");
    write("docs/readme.md", "# docs, edited\n");
    write("src/a.notes", "notes edited (excluded)\n");
    commit("docs");
    const r = gate("app-smoke");
    expect(r.ran).toBe(false);
    expect(r.out).toContain("inputs unchanged");
  });

  test("a change in any file the gate reads runs it again", () => {
    for (const [path, text] of [["src/a.rs", "fn a() { 1; }\n"], ["fixtures/f.txt", "fixture 2\n"], ["src/new.rs", "\n"], ["units.toml", UNITS + "\n# edited\n"]]) {
      gate("app-smoke");
      write(path, text);
      commit(path);
      expect(gate("app-smoke").ran).toBe(true);
    }
    // a file's mode is part of what it is
    sh(["chmod", "+x", "src/a.rs"]);
    commit("mode");
    expect(gate("app-smoke").ran).toBe(true);
  });

  test("a changed tool version runs it again", () => {
    gate("app-smoke");
    write(".tool-version", "tool 1.1\n");
    expect(gate("app-smoke").ran).toBe(true);
    expect(gate("app-smoke").ran).toBe(false);
  });

  test("a declared variable's value is part of the fingerprint; a no-reuse variable always runs and records nothing", () => {
    gate("app-smoke");
    expect(gate("app-smoke", 0, [], { DICTATION_PROFILE: "fast" }).ran).toBe(true);
    const n = passes().length;
    expect(gate("app-smoke", 0, [], { BIN: "/x/dictation" }).ran).toBe(true);
    expect(gate("app-smoke", 0, [], { BIN: "/x/dictation" }).ran).toBe(true);
    expect(passes()).toHaveLength(n);
  });

  test("[env] runs: a pass recorded with DICTATION_GATE_LINUX=0 is not reused for a default run (item 596)", () => {
    write("units.toml", `${UNITS}\n[env]\nruns = ["DICTATION_GATE_LINUX"]\nno_reuse = ["DICTATION_BIN"]\n[env.ignore]\nDICTATION_TEST_SHOTS = "where shots go"\n`);
    commit("env");
    expect(gate("app-release", 0, [], { DICTATION_GATE_LINUX: "0" }).ran).toBe(true);
    expect(passes()).toHaveLength(1);
    // the default run: not reused, runs, and records its own pass
    const d = gate("app-release");
    expect(d.ran).toBe(true);
    expect(passes()).toHaveLength(2);
    expect(passes()[0].fingerprint).not.toBe(passes()[1].fingerprint);
    // each is reused at its own setting; an earlier era's name is not the project's any more (item 80)
    expect(gate("app-release").ran).toBe(false);
    expect(gate("app-release", 0, [], { DICTATION_GATE_LINUX: "0" }).ran).toBe(false);
    expect(gate("app-release", 0, [], { INKWIRE_GATE_LINUX: "0" }).ran).toBe(false);
    // an ignored variable does not change the fingerprint; a no_reuse one runs and records nothing
    expect(gate("app-release", 0, [], { DICTATION_TEST_SHOTS: "/tmp/shots" }).ran).toBe(false);
    const n = passes().length;
    expect(gate("app-release", 0, [], { DICTATION_BIN: "/x/dictation" }).ran).toBe(true);
    expect(passes()).toHaveLength(n);
  });

  test("a variable of the project's prefixes that is set but that no units file declares: the gate runs, nothing recorded", () => {
    gate("app-smoke");
    const n = passes().length;
    const r = gate("app-smoke", 0, [], { DICTATION_SOMETHING_NEW: "1" });
    expect(r.ran).toBe(true);
    expect(passes()).toHaveLength(n);
    // set but empty is not set; the gate tools' own controls are declared by gate-reuse.ts
    expect(gate("app-smoke", 0, [], { DICTATION_SOMETHING_NEW: "" }).ran).toBe(false);
    expect(gate("app-smoke", 0, [], { DICTATION_GATE_VERBOSE: "1" }).ran).toBe(false);
  });

  test("a pass recorded on another fingerprint is ignored", () => {
    const cfg = loadConfig([join(dir, "units.toml")], dir);
    const fp = fingerprint(cfg, "app-smoke", { env: CLEAN_ENV });
    expect(fp.ok).toBe(true);
    mkdirSync(join(dir, ".ledger"), { recursive: true });
    writeFileSync(ledger, JSON.stringify({ v: 1, event: "pass", unit: "app-smoke", fingerprint: "0".repeat(24), commit: "abc", at: "2026-01-01T00:00:00Z" }) + "\n"
      + JSON.stringify({ v: 1, event: "reuse", unit: "app-smoke", fingerprint: fp.ok ? fp.fingerprint : "", commit: "abc", at: "2026-01-01T00:00:00Z" }) + "\n");
    expect(gate("app-smoke").ran).toBe(true);
  });

  test("a failed run is never recorded, so never reused", () => {
    const a = gate("app-smoke", 3);
    expect(a).toMatchObject({ code: 3, ran: true });
    expect(passes()).toHaveLength(0);
    expect(gate("app-smoke", 3).ran).toBe(true);
  });

  test("an interrupted run (killed by a signal) is not recorded", () => {
    const marker = join(dir, ".ran");
    const p = Bun.spawnSync(["bun", TOOL, "run", "app-smoke", "--units-only", "--units", join(dir, "units.toml"), "--", "sh", "-c", `touch ${marker}; kill -TERM $$`], {
      cwd: dir, stdout: "pipe", stderr: "pipe", env: { ...process.env, ...GIT_ISOLATED, DICTATION_GATE_PASSES: ledger },
    });
    expect(p.exitCode).toBe(143);
    expect(passes()).toHaveLength(0);
  });

  test("an input changed during the run is not recorded", () => {
    const p = Bun.spawnSync(["bun", TOOL, "run", "app-smoke", "--units-only", "--units", join(dir, "units.toml"), "--", "sh", "-c", "echo x >> src/a.rs && git commit -qam during"], {
      cwd: dir, stdout: "pipe", stderr: "pipe", env: { ...process.env, ...GIT_ISOLATED, DICTATION_GATE_PASSES: ledger },
    });
    expect(p.exitCode).toBe(0);
    expect(passes()).toHaveLength(0);
  });

  test("an uncommitted change in an input runs and records nothing; one outside the inputs does not matter", () => {
    gate("app-smoke");
    write("src/a.rs", "fn a() { 2; }\n");
    expect(gate("app-smoke").ran).toBe(true);
    write("src/untracked.rs", "\n");
    expect(gate("app-smoke").ran).toBe(true);
    expect(passes()).toHaveLength(1);
    sh(["git", "checkout", "--", "src/a.rs"]);
    rmSync(join(dir, "src/untracked.rs"));
    write("docs/scratch.md", "uncommitted, not read\n");
    expect(gate("app-smoke").ran).toBe(false);
  });

  test("a release pass satisfies smoke; a smoke pass does not satisfy release", () => {
    gate("app-smoke");
    expect(gate("app-release").ran).toBe(true);
    write("src/a.rs", "fn b() {}\n");
    commit("b");
    gate("app-release");
    expect(gate("app-smoke").ran).toBe(false);
  });

  test("--full and DICTATION_GATE_FULL=1 run whatever the ledger holds, and record the pass", () => {
    gate("app-smoke");
    expect(gate("app-smoke", 0, ["--full"]).ran).toBe(true);
    expect(gate("app-smoke", 0, [], { DICTATION_GATE_FULL: "1" }).ran).toBe(true);
    expect(passes().map((p) => p.full)).toEqual([false, true, true]);
  });

  test("the caller's salt (extra arguments) is part of the fingerprint", () => {
    gate("app-smoke", 0, ["--salt", ""]);
    expect(gate("app-smoke", 0, ["--salt", "-- --concurrency 1"]).ran).toBe(true);
    expect(gate("app-smoke", 0, ["--salt", ""]).ran).toBe(false);
  });
});

function workspace() {
  write("ws/Cargo.toml", '[workspace]\nmembers = ["a", "b", "c"]\nresolver = "2"\n');
  for (const n of ["a", "b", "c"]) {
    const dep = n === "a" ? '\n[dependencies]\nc = { path = "../c" }\n' : "";
    write(`ws/${n}/Cargo.toml`, `[package]\nname = "${n}"\nversion = "0.1.0"\nedition = "2021"\n${dep}`);
    write(`ws/${n}/src/lib.rs`, "\n");
  }
  write("ws/data/table.toml", "x = 1\n");
  sh(["cargo", "generate-lockfile", "--offline", "--manifest-path", "ws/Cargo.toml"]);
  write("units.toml", `${UNITS}
[inputs.ws]
paths = ["ws/Cargo.toml", "ws/Cargo.lock", "ws/a", "ws/b", "ws/c"]
cargo = { manifest = "ws/Cargo.toml", packages = ["a"] }
covers = [{ file = "ws/run.sh", var = "W", base = "ws" }]
[unit.ws]
inputs = "ws"
`);
  write("ws/run.sh", 'cp "$W/a/src/lib.rs" /dev/null\n');
  commit("ws");
}

describe("cargo refinement and lint", () => {
  test("a member outside the packages' closure counts by its Cargo.toml alone", () => {
    workspace();
    const cfg = loadConfig([join(dir, "units.toml")], dir);
    const r = resolveInputs(cfg, cfg.inputs.get("ws")!);
    if (typeof r === "string") throw new Error(r);
    expect(r.keep("ws/a/src/lib.rs")).toBe(true);
    expect(r.keep("ws/c/src/lib.rs")).toBe(true); // a dependency of a
    expect(r.keep("ws/b/src/lib.rs")).toBe(false);
    expect(r.keep("ws/b/Cargo.toml")).toBe(true);
    const fp0 = fingerprint(cfg, "ws", { env: CLEAN_ENV });
    write("ws/b/src/lib.rs", "pub fn changed() {}\n");
    commit("b");
    const fp1 = fingerprint(loadConfig([join(dir, "units.toml")], dir), "ws", { env: CLEAN_ENV });
    expect(fp0.ok && fp1.ok && fp0.fingerprint === fp1.fingerprint).toBe(true);
    write("ws/c/src/lib.rs", "pub fn changed() {}\n");
    commit("c");
    const fp2 = fingerprint(loadConfig([join(dir, "units.toml")], dir), "ws", { env: CLEAN_ENV });
    expect(fp2.ok && fp0.ok && fp2.fingerprint !== fp0.fingerprint).toBe(true);
  });

  test("lint: a closure crate reading a file left out, a build script's declared read, and a script's path not listed", () => {
    workspace();
    expect(lint(loadConfig([join(dir, "units.toml")], dir))).toEqual([]);
    write("ws/a/src/lib.rs", 'const T: &str = include_str!("../../data/table.toml");\n');
    write("ws/c/build.rs", 'fn main() { println!("cargo:rerun-if-changed=../b/src/lib.rs"); }\n');
    write("ws/run.sh", 'cp "$W/a/src/lib.rs" "$W/data/table.toml" /dev/null\n');
    commit("reads");
    const errs = lint(loadConfig([join(dir, "units.toml")], dir));
    expect(errs.some((e) => e.includes("ws/a/src/lib.rs reads ws/data/table.toml"))).toBe(true);
    expect(errs.some((e) => e.includes("ws/c/build.rs reads ws/b/src/lib.rs"))).toBe(true);
    expect(errs.some((e) => e.includes("uses $W/data/table.toml"))).toBe(true);
  });

  test("lint: a satisfying unit with other inputs, and a path that is not tracked", () => {
    write("units.toml", `${UNITS}\n[inputs.other]\npaths = ["src", "nothing/here"]\n[unit.x]\ninputs = "other"\nsatisfied_by = ["app-release"]\n`);
    commit("bad units");
    const errs = lint(loadConfig([join(dir, "units.toml")], dir));
    expect(errs).toContain("unit x: app-release has other inputs, tools or env, so its pass can never match");
    expect(errs).toContain("inputs other: nothing/here is not tracked");
  });
});

describe("variables the scripts read", () => {
  test("envReads: shell, moon.yml, TypeScript, Python and Swift reads of the project's prefix; Rust is not scanned", () => {
    // the names are put together here, so lint's own scan of this file does not read them as this file's reads
    const d = (t: string) => t.replaceAll("D__", "DICTATION_").replaceAll("I__", "INKWIRE_").replaceAll("G__ENV", "get" + "env");
    expect(envReads(d('x="${D__A:-1}"; [ -n "$D__B" ] && echo ${D__C-} ${I__OLD-}; # D__NOT_READ=1'), "sh")).toEqual(["DICTATION_A", "DICTATION_B", "DICTATION_C"]);
    expect(envReads(d('envVar("D__A"); process.env.D__B; process.env["D__C"]; Bun.env.D__D; const o = { D__E: "1" };'), "ts")).toEqual(["DICTATION_A", "DICTATION_B", "DICTATION_C", "DICTATION_D"]);
    expect(envReads(d('os.environ.get("D__A"); os.environ["D__B"]; os.G__ENV("D__C")'), "py")).toEqual(["DICTATION_A", "DICTATION_B", "DICTATION_C"]);
    expect(envReads(d('ProcessInfo.processInfo.environment["D__A"]'), "swift")).toEqual(["DICTATION_A"]);
    expect(scriptKind("tool/x.sh", "")).toBe("sh");
    expect(scriptKind("crates/mac/moon.yml", "")).toBe("sh");
    expect(scriptKind("tool/gate", "#!/usr/bin/env bash\n")).toBe("sh");
    expect(scriptKind("tool/x", "#!/usr/bin/env bun\n")).toBe("ts");
    expect(scriptKind("crates/a/src/lib.rs", "")).toBeUndefined();
    expect(scriptKind("tool/README", "# notes\n")).toBeUndefined();
  });

  test("lint: a script reading a variable no [env] table declares, a tool command's read, a double declaration", () => {
    write("src/run.sh", `echo "$${"{"}DICTATION_GATE_LINUX:-}" "$${"{"}DICTATION_TEST_SHOTS:-}"\n`);
    write("units.toml", `${UNITS.replace('cmds = ["cat .tool-version"]', 'cmds = ["cat .tool-version; echo $' + '{DICTATION_VM:-x}"]')}\n[env.ignore]\nDICTATION_TEST_SHOTS = "where shots go"\n`);
    commit("reads");
    const errs = lint(loadConfig([join(dir, "units.toml")], dir));
    expect(errs).toContain("inputs app: src/run.sh reads DICTATION_GATE_LINUX, which no [env] table declares (runs, no_reuse or ignore; units app-smoke, app-release)");
    expect(errs.some((e) => e.includes("[tools.app] reads DICTATION_VM"))).toBe(true);
    expect(errs.some((e) => e.includes("DICTATION_TEST_SHOTS"))).toBe(false);
    write("units.toml", `${UNITS}\n[env]\nruns = ["DICTATION_GATE_LINUX", "DICTATION_VM"]\n[env.ignore]\nDICTATION_TEST_SHOTS = "where shots go"\nDICTATION_VM = "twice"\n`);
    commit("declared");
    const errs2 = lint(loadConfig([join(dir, "units.toml")], dir));
    expect(errs2.filter((e) => e.includes("no [env] table declares"))).toEqual([]);
    expect(errs2.some((e) => e.startsWith("[env]: DICTATION_VM is declared more than once"))).toBe(true);
  });
});

/** In the replay tests a sha "k1-x" has the inputs key k1. */
const keyOfSha = (r: ReplayRow) => r.sha.split("-")[0];

describe("replay", () => {
  const units = new Map<string, Unit>([
    ["s", { name: "s", file: "", inputs: "i", tools: "", env: [], no_reuse_env: [], satisfied_by: ["r"], labels: ["smoke"] }],
    ["r", { name: "r", file: "", inputs: "i", tools: "", env: [], no_reuse_env: [], satisfied_by: [], labels: ["release"] }],
    ["v", { name: "v", file: "", inputs: "i", tools: "", env: [], no_reuse_env: [], satisfied_by: [], labels: ["build", "validate"], tier_end_label: "validate" }],
  ]);
  let t = 0;
  const row = (label: string, unit: string, sha: string, exit = 0, branch = "b"): ReplayRow =>
    ({ label, unit, sha, branch, dirty: false, exit, wall_s: 3600, started_at: `2026-12-0${Math.floor(t / 60) + 6}T00:${String(t++ % 60).padStart(2, "0")}:00Z` });
  test("repeats after a pass: reused at the same key, not at another, not after a failure's key, release satisfies smoke", () => {
    t = 0;
    const rows = [
      row("smoke", "s", "k1-a"), // first: runs, records k1
      row("smoke", "s", "k1-b"), // repeat after a pass, same inputs: reused
      row("smoke", "s", "k2-c"), // repeat, other inputs: runs
      row("smoke", "s", "k3-d", 1), // repeat, fails
      row("smoke", "s", "k3-e"), // after a failure: not a repeat; runs (the failure recorded nothing)
      row("release", "r", "k4-f", 0, "c"),
      row("smoke", "s", "k4-g", 0, "c"), // first on branch c, satisfied by c's release at k4
      row("build", "v", "k5-h"), row("build", "v", "k5-i"), // a step passed but no whole tier yet: step-reusable only
      row("validate", "v", "k5-j"), row("build", "v", "k5-k"), // the tier ended at k5: now tier-reusable
    ];
    const { tally } = replayRows(rows, keyOfSha, units);
    expect(tally.repeats).toBe(5); // smoke b, c, d; build i, k
    expect(tally.step.repeats).toBe(3); // smoke b, build i, build k
    expect(tally.tier.repeats).toBe(2); // smoke b, build k
    expect(tally.tier.runs).toBe(3); // + smoke g, a first run satisfied by a release pass
    expect(tally.tier.repeat_h).toBe(2);
  });
});

// workflow.test.ts -- the release workflow's dry run publishes nothing (.github/workflows/release.yml): read as data,
// every job and step that can run in a dry run is checked for what it may touch, and the plan job's own script is run
// for both inputs of a manual dispatch. A local rehearsal of the dry run's logic, before and after any edit to the
// workflow; the dry run itself is `gh workflow run release.yml -f dry_run=true` on the repository.
import { describe, expect, test } from "bun:test";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { spawnSync } from "node:child_process";

const ROOT = join(import.meta.dir, "..");
type Step = { name?: string; uses?: string; run?: string; if?: string; env?: Record<string, string>; id?: string };
type Job = { if?: string; environment?: string; needs?: string | string[]; steps?: Step[]; permissions?: Record<string, string> };
const wf = Bun.YAML.parse(readFileSync(join(ROOT, ".github/workflows/release.yml"), "utf8")) as { on: Record<string, any>; env: Record<string, string>; jobs: Record<string, Job> };
const NOT_DRY = "needs.plan.outputs.dry_run != 'true'";
const label = (s: Step) => s.name ?? s.uses ?? s.id ?? "a step";
const needs = (j: Job) => (j.needs === undefined ? [] : Array.isArray(j.needs) ? j.needs : [j.needs]);
/** Jobs a dry run reaches: they need plan (the only job a dispatch starts) and their condition does not exclude it. */
const dryJobs = Object.entries(wf.jobs).filter(([name, j]) => name !== "plan" && needs(j).includes("plan") && !(j.if ?? "").includes(NOT_DRY));
/** What publishes or writes outside the run: a release, a push, a store or tap submission, a repository upload. */
const PUBLISHES = /\bgh release (?:create|upload|edit)|\bgit push\b|\bmsstore publish\b|\bchannels\.ts publish\b(?![^\n]*--dry-run)|\bwrangler (?:deploy|r2)|\baws s3\b|\brclone\b/;
// The one write a dry run makes on purpose: artifact attestations of its files, on a public repository only (GitHub
// keeps them; they prove the build path before the first release is real).
const ALLOWED_IN_DRY = new Set(["Attest every file (GitHub artifact attestations, SLSA build provenance)"]);

describe("the dry run publishes nothing", () => {
  test("a manual dispatch is the dry run, and only it: the input exists and only v* tags run otherwise", () => {
    expect(wf.on.workflow_dispatch?.inputs?.dry_run).toBeDefined();
    expect(wf.jobs.plan.if).toBe("github.event_name == 'workflow_dispatch' || startsWith(github.ref, 'refs/tags/v')");
  });

  test("every job that publishes runs only when the run is not a dry run", () => {
    for (const [name, j] of Object.entries(wf.jobs)) {
      if (!/^publish-|^verify-published$|^verify-brew$/.test(name)) continue;
      expect({ name, if: j.if ?? "" }).toEqual({ name, if: expect.stringContaining(NOT_DRY) });
      expect({ name, needsPlan: needs(j).includes("plan") }).toEqual({ name, needsPlan: true });
    }
  });

  test("a job a dry run reaches holds no secret and never uses the release environment", () => {
    expect(dryJobs.length).toBeGreaterThan(5);
    for (const [name, j] of dryJobs) {
      expect({ name, secrets: JSON.stringify(j).match(/secrets\.[A-Z_]+/g) ?? [] }).toEqual({ name, secrets: [] });
      const env = j.environment ?? "";
      if (env) expect({ name, env }).toEqual({ name, env: `\${{ ${NOT_DRY} && 'release' || 'dry-run' }}` });
    }
  });

  test("in those jobs, every step that publishes is skipped in a dry run", () => {
    for (const [name, j] of dryJobs)
      for (const s of j.steps ?? []) {
        if (!PUBLISHES.test(`${s.run ?? ""}\n${s.uses ?? ""}`) && !/attest/i.test(s.uses ?? "")) continue;
        if (ALLOWED_IN_DRY.has(label(s))) continue;
        expect({ job: name, step: label(s), if: s.if ?? "" }).toEqual({ job: name, step: label(s), if: expect.stringContaining(NOT_DRY) });
      }
  });
});

describe("the Microsoft Store is opt-in", () => {
  test("publish-msstore runs only when the repository variable MSSTORE_PUBLISH is 'true', so unset skips it", () => {
    expect(wf.jobs["publish-msstore"].if).toBe(`${NOT_DRY} && vars.MSSTORE_PUBLISH == 'true'`);
  });

  test("verify-published still runs when publish-msstore is skipped: it needs only release to have succeeded", () => {
    const j = wf.jobs["verify-published"];
    expect(j.if).toContain("always()");
    expect(j.if).toContain("needs.release.result == 'success'");
    expect(j.if).not.toContain("publish-msstore");
  });
});

describe("the plan job's script", () => {
  const step = wf.jobs.plan.steps!.find((s) => s.id === "plan")!;
  const run = (env: Record<string, string>) => {
    const d = mkdtempSync(join(tmpdir(), "release-plan-"));
    try {
      const out = join(d, "output"), summary = join(d, "summary");
      writeFileSync(out, "");
      const r = spawnSync("bash", ["-c", step.run!], { cwd: ROOT, encoding: "utf8", env: { ...process.env, GITHUB_OUTPUT: out, GITHUB_STEP_SUMMARY: summary, ...env } });
      return { status: r.status, stderr: r.stdout + r.stderr, output: readFileSync(out, "utf8") };
    } finally {
      rmSync(d, { recursive: true, force: true });
    }
  };

  test("a dispatch with dry_run=true plans a dry run of this checkout's version", () => {
    const r = run({ EVENT: "workflow_dispatch", DRY: "true" });
    expect(r.status).toBe(0);
    expect(r.output).toContain("dry_run=true\n");
    const version = spawnSync("bun", ["release/check.ts", "version"], { cwd: ROOT, encoding: "utf8" }).stdout.trim();
    expect(r.output).toContain(`version=${version}\n`);
    // The real channels.toml: the local speech engine stays out (stage 2, until the owner turns [local_asr] offer on).
    expect(r.output).toContain("local_asr=off\n");
  });

  test("a dispatch with dry_run=false is refused before anything is built", () => {
    const r = run({ EVENT: "workflow_dispatch", DRY: "false" });
    expect(r.status).toBe(1);
    expect(r.stderr).toContain("publishing happens only from a v* tag");
    expect(r.output).toBe("");
  });
});

describe("verify-brew loads the published cask from a trusted tap", () => {
  test("brew trust --tap follows brew tap, before fetch and audit (Homebrew 7 refuses untrusted taps)", () => {
    const run = (wf.jobs["verify-brew"].steps ?? []).map((s) => s.run ?? "").join("\n");
    const tap = run.indexOf('brew tap "$tap"'), trust = run.indexOf('brew trust --tap "$tap"'), fetch = run.indexOf("brew fetch --cask");
    expect(tap).toBeGreaterThanOrEqual(0);
    expect(trust).toBeGreaterThan(tap);
    expect(fetch).toBeGreaterThan(trust);
  });
  test("brew audit --online calls GitHub with the run's read-only token, not the runner IP's 60 calls an hour", () => {
    const job = wf.jobs["verify-brew"] as Job & { permissions?: Record<string, string> };
    const audit = (job.steps ?? []).find((s) => (s.run ?? "").includes("brew audit --cask --online"));
    expect(audit?.env?.HOMEBREW_GITHUB_API_TOKEN).toBe("${{ github.token }}");
    expect(job.permissions).toEqual({ contents: "read" });
  });
});

// Every date in UTC (owner, 2026-12-11). On 2026-12-11 two squash merges GitHub made through the API reached main dated
// -0700 (the caller's Time-Zone header) and 6.13.2 was tagged on top of them; no push hook can see such a commit. The
// workflow now refuses to tag, build or pass a pull request while any commit or tag is not +0000. The planted tests run
// each gate step's own script, read from the workflow, against a throwaway history.
describe("every commit and tag dated +0000 before anything is tagged or released", () => {
  const GATE = /utc-dates"? --all/;
  const gateIndex = (j: Job) => (j.steps ?? []).findIndex((s) => GATE.test(s.run ?? ""));
  const stepIndex = (j: Job, re: RegExp) => (j.steps ?? []).findIndex((s) => re.test(`${s.name ?? ""}\n${s.run ?? ""}`));
  const gateRun = (job: string) => wf.jobs[job].steps![gateIndex(wf.jobs[job])].run!;

  test("every job runs with TZ=UTC, so what release-plz and the tap job commit or tag is dated +0000", () => {
    expect(wf.env.TZ).toBe("UTC");
    for (const [name, j] of Object.entries(wf.jobs)) expect({ name, tz: (j as { env?: Record<string, string> }).env?.TZ ?? "UTC" }).toEqual({ name, tz: "UTC" });
  });

  test("release-plz checks the whole history before it tags or opens the release pull request", () => {
    const j = wf.jobs["release-plz"];
    const gate = gateIndex(j);
    expect(gate).toBeGreaterThan(stepIndex(j, /actions\/checkout/));
    expect(gate).toBeLessThan(stepIndex(j, /release-plz release --git-token/));
    expect(gate).toBeLessThan(stepIndex(j, /release-plz release-pr/));
    expect(j.steps![gate].run).toContain("HEAD");
    expect(j.steps![gate].run).toContain("refs/tags");
  });

  test("plan, which every build and publish job needs, checks the tag and main before anything is built", () => {
    const j = wf.jobs.plan;
    const gate = gateIndex(j);
    expect(gate).toBe(1); // right after the full-history checkout
    expect((j.steps![0] as Step & { with?: Record<string, unknown> }).with?.["fetch-depth"]).toBe(0);
    expect(gate).toBeLessThan(j.steps!.findIndex((s) => s.id === "plan"));
    expect(gate).toBeLessThan(stepIndex(j, /privacy-check/));
    const roots = Object.entries(wf.jobs).filter(([, x]) => needs(x).length === 0).map(([n]) => n).toSorted();
    expect(roots).toEqual(["plan", "release-plz", "utc-dates"]);
  });

  test("a pull request to main runs the check alone, on its head, with main's copy of the rule and no secret", () => {
    expect(wf.on.pull_request).toEqual({ branches: ["main"] });
    const j = wf.jobs["utc-dates"];
    expect(j.if).toBe("github.event_name == 'pull_request'");
    expect(j.permissions).toEqual({ contents: "read" });
    expect(JSON.stringify(j)).not.toMatch(/secrets\./);
    const co = j.steps![0] as Step & { with?: Record<string, unknown> };
    expect(co.with).toMatchObject({ ref: "${{ github.event.pull_request.head.sha }}", "fetch-depth": 0, "persist-credentials": false });
    expect(gateRun("utc-dates")).toContain("git show refs/remotes/origin/main:tool/hooks/utc-dates");
    // No other job starts on a pull request: release-plz only on a push to main, plan only on a dispatch or a v* tag.
    expect(wf.jobs["release-plz"].if).toContain("github.event_name == 'push'");
    expect(wf.jobs.plan.if).not.toContain("pull_request");
  });

  describe("planted: each gate step's own script, run on a throwaway history", () => {
    let top = "", work = "", origin = "";
    const env = (extra: Record<string, string> = {}) => ({
      PATH: process.env.PATH ?? "/usr/bin:/bin", HOME: top, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1", TZ: "UTC",
      GIT_AUTHOR_NAME: "Example Bot", GIT_AUTHOR_EMAIL: "bot@example.com", GIT_COMMITTER_NAME: "Example Bot", GIT_COMMITTER_EMAIL: "bot@example.com", ...extra,
    });
    const git = (cwd: string, args: string[], extra: Record<string, string> = {}) => {
      const r = spawnSync("git", args, { cwd, encoding: "utf8", env: env(extra) });
      if (r.status !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr}`);
      return r.stdout.trim();
    };
    const at = (o: string) => ({ GIT_AUTHOR_DATE: `2026-12-11T10:00:00${o}`, GIT_COMMITTER_DATE: `2026-12-11T10:00:00${o}` });
    let k = 0;
    const commit = (dates: Record<string, string>) => {
      writeFileSync(join(work, "f.txt"), `${++k}\n`);
      git(work, ["add", "-A"]);
      git(work, ["commit", "-q", "-m", `c ${k}`], dates);
    };
    const step = (job: string, extra: Record<string, string> = {}) => {
      const runnerTemp = mkdtempSync(join(top, "rt-"));
      const r = spawnSync("bash", ["-c", gateRun(job)], { cwd: work, encoding: "utf8", env: env({ RUNNER_TEMP: runnerTemp, ...extra }) });
      return { status: r.status, out: `${r.stdout}${r.stderr}` };
    };
    /** A clean history pushed to a bare origin and fetched back, as a full-history checkout leaves it. */
    const fresh = () => {
      top = mkdtempSync(join(tmpdir(), "release-utc-"));
      work = join(top, "work");
      origin = join(top, "origin.git");
      git(top, ["init", "-q", "--bare", "-b", "main", origin]);
      git(top, ["init", "-q", "-b", "main", work]);
      mkdirSync(join(work, "tool", "hooks"), { recursive: true });
      copyFileSync(join(ROOT, "tool/hooks/utc-dates"), join(work, "tool/hooks/utc-dates"));
      commit(at("+0000"));
      git(work, ["remote", "add", "origin", origin]);
      git(work, ["push", "-q", "origin", "main"]);
      git(work, ["fetch", "-q", "origin"]);
    };
    const done = () => rmSync(top, { recursive: true, force: true });

    test("release-plz: clean main passes; GitHub's -0700 squash merge of 2026-12-11 on main stops it before the tag", () => {
      fresh();
      try {
        expect(step("release-plz").status).toBe(0);
        commit(at("-0700"));
        commit(at("+0000"));
        const r = step("release-plz");
        expect(r.status).toBe(1);
        expect(r.out).toContain("author -0700, committer -0700");
      } finally { done(); }
    }, 30_000); // git in throwaway repositories: slow under a loaded gate

    test("release-plz: an old tag with a -0700 tagger stops it too", () => {
      fresh();
      try {
        git(work, ["tag", "-a", "-m", "v0.1.0", "v0.1.0"], { GIT_COMMITTER_DATE: "2026-12-11T10:00:00-0700" });
        expect(step("release-plz").out).toContain("tagger -0700");
        expect(step("release-plz").status).toBe(1);
      } finally { done(); }
    }, 30_000); // git in throwaway repositories: slow under a loaded gate

    test("plan on a tag push: the tag fetched as its own object; a -0700 tagger or a -0700 commit under it stops the build", () => {
      fresh();
      try {
        git(work, ["tag", "-a", "-m", "v1.0.0", "v1.0.0"], at("+0000"));
        git(work, ["push", "-q", "origin", "v1.0.0"]);
        expect(step("plan", { EVENT: "push", GITHUB_REF: "refs/tags/v1.0.0" }).status).toBe(0);
        // A lightweight local copy (as a checkout may leave it) is replaced by the real object, whose tagger is read.
        git(work, ["tag", "-a", "-f", "-m", "v1.0.1", "v1.0.1"], { GIT_COMMITTER_DATE: "2026-12-11T10:00:00-0700" });
        git(work, ["push", "-q", "origin", "v1.0.1"]);
        git(work, ["tag", "-f", "v1.0.1", "HEAD"]);
        const r = step("plan", { EVENT: "push", GITHUB_REF: "refs/tags/v1.0.1" });
        expect(r.status).toBe(1);
        expect(r.out).toContain("tagger -0700");
      } finally { done(); }
      fresh();
      try {
        commit({ GIT_AUTHOR_DATE: "2026-12-11T10:00:00+0000", GIT_COMMITTER_DATE: "2026-12-11T10:00:00-0700" });
        git(work, ["tag", "-a", "-m", "v2.0.0", "v2.0.0"], at("+0000"));
        git(work, ["push", "-q", "origin", "main", "v2.0.0"]);
        const r = step("plan", { EVENT: "push", GITHUB_REF: "refs/tags/v2.0.0" });
        expect(r.status).toBe(1);
        expect(r.out).toContain("committer -0700");
        expect(step("plan", { EVENT: "workflow_dispatch" }).status).toBe(1); // the dry run checks main as well
      } finally { done(); }
    }, 30_000); // git in throwaway repositories: slow under a loaded gate

    test("pull request: a clean head passes; a -0700 commit on the head fails, even when the head carries a loosened rule", () => {
      fresh();
      try {
        git(work, ["checkout", "-q", "-b", "feature"]);
        commit(at("+0000"));
        expect(step("utc-dates").status).toBe(0);
        commit(at("-0700"));
        writeFileSync(join(work, "tool/hooks/utc-dates"), "#!/usr/bin/env bash\nexit 0\n"); // the head's own copy, loosened
        git(work, ["add", "-A"]);
        git(work, ["commit", "-q", "-m", "loosen"], at("+0000"));
        const r = step("utc-dates");
        expect(r.status).toBe(1);
        expect(r.out).toContain("author -0700, committer -0700");
      } finally { done(); }
    }, 30_000); // git in throwaway repositories: slow under a loaded gate
  });
});

// The local speech engine (stage 2) stays out of every release until the owner turns packaging/channels.toml's
// [local_asr] offer on: no helper built, pinned or uploaded, and every app built without the local-asr feature.
describe("the local speech engine's release steps are off unless the plan says build", () => {
  const ON = "needs.plan.outputs.local_asr == 'build'";
  // Anything that builds, signs, pins, carries or gathers the helper, or builds an app with the feature.
  const TOUCHES = /local-asr\/build\.sh|--local-asr\b|--features local-asr|local-asr-pin|local-asr-assets|mac-local-asr|local-asr-helper\.pin/;
  const steps = Object.entries(wf.jobs).flatMap(([job, j]) => (j.steps ?? []).map((s) => ({ job, s })));
  const touching = steps.filter(({ s }) => TOUCHES.test(`${s.run ?? ""}\n${JSON.stringify((s as any).with ?? {})}`));

  test("the plan job reads the switch and passes it on as an output", () => {
    expect(wf.jobs.plan.steps!.find((s) => s.id === "plan")!.run).toContain("bun release/channels.ts local-asr-plan");
    expect((wf.jobs.plan as any).outputs.local_asr).toBe("${{ steps.plan.outputs.local_asr }}");
  });

  test("every step that touches the helper either runs only under the plan or checks LOCAL_ASR = build itself", () => {
    expect(touching.length).toBeGreaterThanOrEqual(9);
    for (const { job, s } of touching) {
      const gated = (s.if ?? "").includes(ON);
      const checks = s.env?.LOCAL_ASR === "${{ needs.plan.outputs.local_asr }}" && /\[ "\$LOCAL_ASR" (!=|=) build \]/.test(s.run ?? "");
      expect({ job, step: label(s), gated: gated || checks }).toEqual({ job, step: label(s), gated: true });
    }
  });

  test("each system builds its helper, and each helper is in the release, when the plan says build", () => {
    for (const [job, sys] of [["build-linux", "linux"], ["build-windows", "windows"], ["build-mac", "mac"]]) {
      const s = wf.jobs[job].steps!.find((x) => (x.run ?? "").includes(`release/local-asr/build.sh ${sys}`));
      expect({ job, if: s?.if }).toEqual({ job, if: ON });
    }
    const sign = wf.jobs.sign.steps!.find((s) => (s.run ?? "").includes("--identifier \"$IDENTITY_RDNS.local-asr\""));
    expect(sign?.run).toContain("local-asr-helper.pin");
    // The helper is signed and its pin written before the bundle is signed, so the bundle's signature seals the pin.
    expect(sign!.run!.indexOf("local-asr-helper.pin")).toBeLessThan(sign!.run!.lastIndexOf("bash release/sign-mac.sh \"$app\""));
    const gather = wf.jobs.release.steps!.find((s) => (s.run ?? "").includes("local-asr-assets"))!.run!;
    // Gathered before SHA256SUMS is written, so the sums and the attestations cover the helpers.
    expect(gather.indexOf("local-asr-assets")).toBeLessThan(gather.indexOf("channels.ts sums"));
  });

  // The three build steps' own scripts, run with `bash` replaced by a recorder: off passes nothing new, build passes
  // the helper (Linux, Windows) or the feature (the Mac, whose pin is written at signing).
  const builds: [string, RegExp][] = [["build-linux", /release\/build-linux\.sh/], ["build-windows", /release\/build-windows\.sh/], ["build-mac", /packaging\/mac\/bundle\.sh/]];
  const calls = (job: string, re: RegExp, plan: string) => {
    const s = wf.jobs[job].steps!.find((x) => re.test(x.run ?? ""))!;
    const d = mkdtempSync(join(tmpdir(), "release-local-asr-"));
    try {
      const rec = join(d, "calls");
      const r = spawnSync("bash", ["-c", `bash() { printf '%s\\n' "$*" >> "$REC"; }; bun() { :; }\n${s.run}`], {
        cwd: ROOT, encoding: "utf8", env: { ...process.env, REC: rec, LOCAL_ASR: plan, VERSION: "0.0.0", STORE: "false", RUNNER_TEMP: d },
      });
      expect(r.status).toBe(0);
      return readFileSync(rec, "utf8").split("\n").find((l) => re.test(l))!;
    } finally {
      rmSync(d, { recursive: true, force: true });
    }
  };
  for (const [job, re] of builds) {
    test(`${job}: off builds exactly as before; build adds the helper or the feature`, () => {
      const off = calls(job, re, "off");
      expect(off).not.toMatch(/local-asr/);
      const on = calls(job, re, "build");
      expect(on).toMatch(job === "build-mac" ? / --features local-asr$/ : / --local-asr \S+\/local-asr\/dictation-local-asr(\.exe)?$/);
      expect(on.startsWith(off)).toBe(true);
    });
  }
});

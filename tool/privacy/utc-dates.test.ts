// utc-dates.test.ts -- the planted test of tool/hooks/utc-dates through the real pre-push hook: commits and tags dated
// in another time zone are planted in a throwaway clone and pushed to a throwaway bare remote with core.hooksPath set
// as CONTRIBUTING.md says; every plant must be refused with the remote unchanged, and the clean controls must pass.
// The privacy check itself is stubbed (it has its own tests), so only the date rule decides here.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";

const HOOKS = join(import.meta.dir, "..", "hooks");
let root = "", work = "", remote = "";

/** git with no global or system config (no template hooks, no signing), in the given folder. */
function git(cwd: string, args: string[], env: Record<string, string> = {}) {
  const r = spawnSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      HOME: root,
      GIT_CONFIG_GLOBAL: "/dev/null",
      GIT_CONFIG_NOSYSTEM: "1",
      GIT_AUTHOR_NAME: "Example Maintainer",
      GIT_AUTHOR_EMAIL: "maintainer@example.com",
      GIT_COMMITTER_NAME: "Example Maintainer",
      GIT_COMMITTER_EMAIL: "maintainer@example.com",
      TZ: "UTC",
      ...env,
    },
  });
  return { status: r.status ?? -1, out: `${r.stdout}${r.stderr}` };
}
const at = (offset: string) => ({ GIT_AUTHOR_DATE: `2026-12-11T10:00:00${offset}`, GIT_COMMITTER_DATE: `2026-12-11T10:00:00${offset}` });
let n = 0;
function commit(env: Record<string, string>) {
  writeFileSync(join(work, "file.txt"), `change ${++n}\n`);
  expect(git(work, ["add", "file.txt"]).status).toBe(0);
  expect(git(work, ["commit", "-q", "-m", `change ${n}`], env).status).toBe(0);
}
const remoteHead = (ref = "main") => git(remote, ["rev-parse", "-q", "--verify", ref]).out.trim();
const push = (...args: string[]) => git(work, ["push", "origin", ...args]);

beforeAll(() => {
  root = mkdtempSync(join(tmpdir(), "utc-dates-"));
  work = join(root, "work");
  remote = join(root, "remote.git");
  expect(git(root, ["init", "-q", "--bare", "-b", "main", remote]).status).toBe(0);
  expect(git(root, ["init", "-q", "-b", "main", work]).status).toBe(0);
  mkdirSync(join(work, "tool", "hooks"), { recursive: true });
  for (const f of ["pre-push", "utc-dates"]) copyFileSync(join(HOOKS, f), join(work, "tool", "hooks", f));
  writeFileSync(join(work, "tool", "privacy-check"), "#!/usr/bin/env bash\nexit 0\n");
  chmodSync(join(work, "tool", "privacy-check"), 0o755);
  expect(git(work, ["config", "core.hooksPath", "tool/hooks"]).status).toBe(0);
  expect(git(work, ["remote", "add", "origin", remote]).status).toBe(0);
  expect(git(work, ["add", "-A"]).status).toBe(0);
  expect(git(work, ["commit", "-q", "-m", "the hooks"], at("+0000")).status).toBe(0);
});
afterAll(() => rmSync(root, { recursive: true, force: true }));

describe("pre-push refuses a commit or tag not dated in UTC", () => {
  test("control: a first push of +0000 commits goes through", () => {
    commit(at("+0000"));
    const r = push("main");
    expect(r.status).toBe(0);
    expect(remoteHead()).toBe(git(work, ["rev-parse", "HEAD"]).out.trim());
  });

  test("plant: an author and committer offset of -0700 is refused, the remote unchanged, the commit named", () => {
    const before = remoteHead();
    commit(at("-0700"));
    const r = push("main");
    expect(r.status).not.toBe(0);
    expect(r.out).toContain("author -0700, committer -0700");
    expect(r.out).toContain("TZ=UTC");
    expect(remoteHead()).toBe(before);
    expect(git(work, ["reset", "-q", "--hard", "origin/main"]).status).toBe(0);
  });

  test("plant: a committer offset alone (author +0000, as after a rebase or amend) is refused", () => {
    const before = remoteHead();
    commit({ GIT_AUTHOR_DATE: "2026-12-11T10:00:00+0000", GIT_COMMITTER_DATE: "2026-12-11T10:00:00+0530" });
    const r = push("main");
    expect(r.status).not.toBe(0);
    expect(r.out).toContain("committer +0530");
    expect(remoteHead()).toBe(before);
    expect(git(work, ["reset", "-q", "--hard", "origin/main"]).status).toBe(0);
  });

  test("plant: an author offset alone (committer +0000, as after a rebase in UTC without --reset-author) is refused", () => {
    const before = remoteHead();
    commit({ GIT_AUTHOR_DATE: "2026-12-11T10:00:00-0800", GIT_COMMITTER_DATE: "2026-12-11T10:00:00+0000" });
    const r = push("main");
    expect(r.status).not.toBe(0);
    expect(r.out).toContain("author -0800, committer +0000");
    expect(remoteHead()).toBe(before);
    expect(git(work, ["reset", "-q", "--hard", "origin/main"]).status).toBe(0);
  });

  test("plant: the real leak, a commit made in a shell whose TZ is not UTC (no dates given), is refused on a new branch", () => {
    commit({ TZ: "Etc/GMT+7" }); // POSIX sign: seven hours behind UTC, -0700
    const r = push("HEAD:refs/heads/feature");
    expect(r.status).not.toBe(0);
    expect(r.out).toContain("-0700");
    expect(remoteHead("refs/heads/feature")).toBe("");
  });

  test("the fix the hook prints repairs it: the same commit rebased with TZ=UTC is accepted", () => {
    const fix = git(work, ["rebase", "-q", "--force-rebase", "--exec", "git commit -q --amend --no-edit --reset-author", "origin/main"]);
    expect(fix.status).toBe(0);
    const r = push("HEAD:refs/heads/feature");
    expect(r.status).toBe(0);
    expect(git(work, ["log", "-1", "--format=%ad %cd", "--date=iso"]).out).not.toContain("-0700");
  });

  test("plant: an annotated tag whose tagger is -0700 is refused, though its commit is clean", () => {
    const r1 = git(work, ["tag", "-a", "-m", "v0.0.1", "v0.0.1"], { GIT_COMMITTER_DATE: "2026-12-11T10:00:00-0700" });
    expect(r1.status).toBe(0);
    const r = push("refs/tags/v0.0.1");
    expect(r.status).not.toBe(0);
    expect(r.out).toContain("tagger -0700");
    expect(git(remote, ["tag", "-l"]).out.trim()).toBe("");
  });

  test("control: the same tag made in UTC goes through", () => {
    expect(git(work, ["tag", "-f", "-a", "-m", "v0.0.1", "v0.0.1"], at("+0000")).status).toBe(0);
    expect(push("refs/tags/v0.0.1").status).toBe(0);
  });

  test("control: commits the remote already has are not judged again (only what the push adds)", () => {
    // An old offset already on the remote (pushed past the hook) does not block a clean commit on top of it.
    commit(at("-0700"));
    expect(git(work, ["push", "-q", "--no-verify", "origin", "HEAD:refs/heads/old"]).status).toBe(0);
    commit(at("+0000"));
    expect(push("HEAD:refs/heads/old").status).toBe(0);
  });

  test("utc-dates by hand: exit 1 for a planted commit, 0 for a clean one, 2 for an unknown object", () => {
    const script = join(work, "tool", "hooks", "utc-dates");
    const run = (...a: string[]) => spawnSync(script, a, { cwd: work, encoding: "utf8", env: { PATH: process.env.PATH ?? "", HOME: root, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" } }).status;
    const old = git(work, ["rev-parse", "HEAD~1"]).out.trim();
    expect(run(old, git(work, ["rev-parse", "HEAD~2"]).out.trim())).toBe(1);
    expect(run("HEAD", old)).toBe(0);
    expect(run("0123456789abcdef0123456789abcdef01234567")).toBe(2);
  });
});

// The release workflow's gate (release.yml: the pull-request check, the release-plz job before it tags, the plan job
// before anything is built): `utc-dates --all` over the whole history, remote or not. The plants are what reached
// peaink's main on 2026-12-11 (GitHub's own squash merges, dated -0700 from the caller's Time-Zone header) and their
// kin; the REST API would have shown each of them as Z, so the gate reads the raw objects.
describe("utc-dates --all: the whole history, whatever a remote already has", () => {
  let repo = "";
  const all = (...revs: string[]) => {
    const r = spawnSync(join(HOOKS, "utc-dates"), ["--all", ...revs], { cwd: repo, encoding: "utf8", env: { PATH: process.env.PATH ?? "", HOME: root, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" } });
    return { status: r.status, out: `${r.stdout}${r.stderr}` };
  };
  let m = 0;
  const commitIn = (env: Record<string, string>) => {
    writeFileSync(join(repo, "f.txt"), `${++m}\n`);
    expect(git(repo, ["add", "f.txt"]).status).toBe(0);
    expect(git(repo, ["commit", "-q", "-m", `c ${m}`], env).status).toBe(0);
    return git(repo, ["rev-parse", "HEAD"]).out.trim();
  };

  beforeAll(() => {
    repo = join(root, "history");
    expect(git(root, ["init", "-q", "-b", "main", repo]).status).toBe(0);
  });

  test("control: a history dated +0000 throughout, with a UTC annotated tag and a lightweight one, passes", () => {
    commitIn(at("+0000"));
    commitIn(at("+0000"));
    expect(git(repo, ["tag", "-a", "-m", "v1.0.0", "v1.0.0"], at("+0000")).status).toBe(0);
    expect(git(repo, ["tag", "light"]).status).toBe(0);
    expect(all("HEAD", "v1.0.0", "light").status).toBe(0);
  });

  test("plant: GitHub's squash merge of 2026-12-11 (author and committer -0700) two commits below the tip is found", () => {
    const leak = commitIn(at("-0700"));
    commitIn(at("+0000"));
    commitIn(at("+0000"));
    const r = all("HEAD");
    expect(r.status).toBe(1);
    expect(r.out).toContain(`commit ${leak.slice(0, 7)}`);
    expect(r.out).toContain("author -0700, committer -0700");
  });

  test("plant: the same commit is found when a remote branch already has it (the push hook's mode would skip it)", () => {
    expect(git(repo, ["update-ref", "refs/remotes/origin/main", "HEAD"]).status).toBe(0);
    expect(all("HEAD").status).toBe(1);
    expect(all("refs/remotes/origin/main").status).toBe(1);
  });

  test("plant: a committer offset alone (an API merge of a UTC-authored head) is found", () => {
    expect(git(repo, ["checkout", "-q", "--orphan", "clean"]).status).toBe(0);
    commitIn(at("+0000"));
    expect(all("HEAD").status).toBe(0);
    commitIn({ GIT_AUTHOR_DATE: "2026-12-11T10:00:00+0000", GIT_COMMITTER_DATE: "2026-12-11T10:00:00-0700" });
    const r = all("HEAD");
    expect(r.status).toBe(1);
    expect(r.out).toContain("author +0000, committer -0700");
    expect(git(repo, ["reset", "-q", "--hard", "HEAD~1"]).status).toBe(0);
  });

  test("plant: a tag whose tagger is -0700 on a clean commit is found, also through a tag of that tag", () => {
    expect(git(repo, ["tag", "-a", "-m", "v2.0.0", "v2.0.0"], { GIT_COMMITTER_DATE: "2026-12-11T10:00:00-0700" }).status).toBe(0);
    let r = all("HEAD", "v2.0.0");
    expect(r.status).toBe(1);
    expect(r.out).toContain("tagger -0700");
    expect(git(repo, ["tag", "-a", "-m", "outer", "outer", "v2.0.0"], at("+0000")).status).toBe(0);
    r = all("outer");
    expect(r.status).toBe(1);
    expect(r.out).toContain("tagger -0700");
    expect(all("HEAD").status).toBe(0);
  });

  test("an unknown revision is exit 2 (never read as clean), and no revision at all is a usage error", () => {
    expect(all("HEAD", "no-such-ref").status).toBe(2);
    expect(all().status).toBe(2);
  });
});

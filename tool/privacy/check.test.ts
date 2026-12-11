// check.test.ts -- the privacy check catches what it must, skips only the maintainers' layer, and never prints a value.
// Planted values are made at run time (the secret is random, the names and hosts are invented), so no literal secret
// sits in this file. Needs gitleaks, trufflehog and uv on PATH, as the check does.
import { describe, test, expect, beforeAll, afterAll, setDefaultTimeout } from "bun:test";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { spawnSync } from "node:child_process";
import { runCheck } from "./check.ts";

// Each run spawns three scanners: under a parallel gate one run can take several seconds.
setDefaultTimeout(60_000);

const CHECK = join(import.meta.dir, "..", "privacy-check");
const ALNUM = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const token = () => `${"ghp"}_${Array.from({ length: 36 }, () => ALNUM[Math.floor(Math.random() * ALNUM.length)]).join("")}`;
const CLEAN = { "src/lib.rs": "//! Joins chunks of a dictation.\npub fn join(a: &str, b: &str) -> String { format!(\"{a} {b}\") }\n", "examples/README.md": "# Examples\n\nWrite to ann@example.com about the build at build.example.org.\n" };
let base: string;

function tree(files: Record<string, string>, at = mkdtempSync(join(base, "tree-"))): string {
  for (const [p, c] of Object.entries(files)) {
    mkdirSync(join(at, p, ".."), { recursive: true });
    writeFileSync(join(at, p), c);
  }
  return at;
}
const status = (r: ReturnType<typeof runCheck>) => Object.fromEntries(r.layers.map((l) => [l.layer, l.status]));
// TZ=UTC: the pre-push hook refuses commits dated in any other zone (tool/hooks/utc-dates).
const git = (cwd: string, ...args: string[]) => spawnSync("git", ["-c", "core.hooksPath=/dev/null", "-c", "user.name=Ann Example", "-c", "user.email=ann@example.com", ...args], { cwd, encoding: "utf8", env: { ...process.env, TZ: "UTC" } });
function repo(files: Record<string, string>): string {
  const d = mkdtempSync(join(base, "repo-"));
  git(d, "init", "-q", "-b", "main", "--template=");
  tree(files, d);
  git(d, "add", "-A");
  git(d, "commit", "-q", "-m", "first");
  return d;
}

beforeAll(() => {
  base = mkdtempSync(join(tmpdir(), "privacy-check-test-"));
});
afterAll(() => rmSync(base, { recursive: true, force: true }));

describe("the privacy check", () => {
  test("a clean tree passes every layer; without a maintainer's sources the exact-match layer is skipped", () => {
    const r = runCheck({ dir: tree(CLEAN), exactSources: [] });
    expect(status(r)).toEqual({ "file-type": "pass", template: "pass", "exact-match": "skipped", "detect-secrets": "pass", gitleaks: "pass", trufflehog: "pass" });
    expect(r.ok).toBe(true);
  });

  test("a value outside the approved placeholders in a shipped example is a template finding", () => {
    const r = runCheck({ dir: tree({ ...CLEAN, "examples/README.md": "# Examples\n\nThe build runs on build.quillfeather-tools.io every night.\n" }), exactSources: [] });
    expect(r.ok).toBe(false);
    expect(r.findings.filter((f) => f.layer === "template").length).toBeGreaterThan(0);
  });

  test("a secret anywhere is found, and no output repeats it", () => {
    const t = token();
    const r = runCheck({ dir: tree({ ...CLEAN, "src/config.rs": `const TOKEN: &str = "${t}";\n` }), exactSources: [] });
    expect(status(r).gitleaks).toBe("fail");
    expect(JSON.stringify(r)).not.toContain(t.slice(4));
  });

  test("a binary file is a finding", () => {
    const d = tree(CLEAN);
    writeFileSync(join(d, "blob.bin"), Buffer.from([0, 1, 2, 3]));
    expect(status(runCheck({ dir: d, exactSources: [] }))["file-type"]).toBe("fail");
  });

  test("with a maintainer's source, text copied from it is an exact-match finding; a missing source is an error", () => {
    const own = tree({ "snippets.toml": 'schema = 1\n[[snippet]]\ntrigger = "zq9"\ntext = "Send it to the Brindlewick office before the quarterly review starts"\n' });
    const leaked = runCheck({ dir: tree({ ...CLEAN, "src/notes.rs": "// Send it to the Brindlewick office before the quarterly review starts\n" }), exactSources: [join(own, "snippets.toml")] });
    expect(status(leaked)["exact-match"]).toBe("fail");
    expect(JSON.stringify(leaked)).not.toMatch(/brindlewick/i);
    expect(status(runCheck({ dir: tree(CLEAN), exactSources: [join(own, "snippets.toml")] }))["exact-match"]).toBe("pass");
    const gone = runCheck({ dir: tree(CLEAN), exactSources: [join(own, "no-such-file.toml")] });
    expect(status(gone)["exact-match"]).toBe("error");
    expect(gone.ok).toBe(false);
  });

  test("a commit message is screened too", () => {
    const t = token();
    expect(status(runCheck({ dir: tree(CLEAN), commitMessage: `fix: rotate ${t}\n`, exactSources: [] })).gitleaks).toBe("fail");
  });
});

describe("the command and the hooks", () => {
  test("--staged screens only what the next commit adds, as staged; --rev screens a commit's tree", () => {
    const d = repo(CLEAN);
    writeFileSync(join(d, "examples/README.md"), "# Examples\n\nAsk at build.quillfeather-tools.io.\n");
    const unstaged = spawnSync(CHECK, ["--staged"], { cwd: d, encoding: "utf8" });
    expect(unstaged.status).toBe(0); // the change is not staged yet
    git(d, "add", "-A");
    const staged = spawnSync(CHECK, ["--staged"], { cwd: d, encoding: "utf8" });
    expect(staged.status).toBe(1);
    expect(staged.stdout).toContain("examples/README.md:3");
    expect(spawnSync(CHECK, ["--rev", "HEAD"], { cwd: d, encoding: "utf8" }).status).toBe(0);
  });

  test("the pre-push hook refuses a push whose tree holds a secret", () => {
    const remote = mkdtempSync(join(base, "remote-"));
    spawnSync("git", ["init", "-q", "--bare", "--template=", remote]);
    const d = repo({ ...CLEAN, "tool/hooks/pre-push": "" });
    // The hook as shipped, run against this repository's privacy-check through a one-line shim (its path from the
    // environment: a home folder written into the tree would be a finding of its own).
    tree({ "tool/privacy-check": '#!/usr/bin/env bash\nexec "$PRIVACY_CHECK" "$@"\n' }, d);
    for (const h of ["pre-push", "utc-dates"]) spawnSync("cp", [join(import.meta.dir, "..", "hooks", h), join(d, "tool/hooks", h)]);
    spawnSync("chmod", ["+x", join(d, "tool/privacy-check"), join(d, "tool/hooks/pre-push"), join(d, "tool/hooks/utc-dates")]);
    git(d, "add", "-A");
    git(d, "commit", "-q", "-m", "hooks");
    git(d, "remote", "add", "origin", remote);
    const push = () => spawnSync("git", ["-c", "core.hooksPath=tool/hooks", "push", "-q", "origin", "main"], { cwd: d, encoding: "utf8", env: { ...process.env, PRIVACY_CHECK: CHECK } });
    const first = push();
    expect(first.stderr).toContain("ZERO findings");
    expect(first.status).toBe(0);
    tree({ "src/config.rs": `const TOKEN: &str = "${token()}";\n` }, d);
    git(d, "add", "-A");
    git(d, "commit", "-q", "-m", "add a config");
    const refused = push();
    expect(refused.status).not.toBe(0);
    expect(refused.stdout + refused.stderr).toContain("src/config.rs");
  });
});

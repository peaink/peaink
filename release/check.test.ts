// Tests of release/check.ts: the real workspace passes; each way the one version could split is refused.
import { afterAll, describe, expect, test } from "bun:test";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { memberProblems, members, notesProblem, tagProblem, workspaceVersion } from "./check";

const ROOT = join(import.meta.dir, "..");
const dirs: string[] = [];
afterAll(() => {
  for (const d of dirs) rmSync(d, { recursive: true, force: true });
});

/** A copy of the workspace's manifests and release-plz.toml, which is all the checks read. */
function copy(): string {
  const d = mkdtempSync(join(tmpdir(), "release-check-"));
  dirs.push(d);
  const files = ["Cargo.toml", "release-plz.toml", ...members(ROOT).map((m) => `${m.dir}/Cargo.toml`)];
  for (const f of files) {
    mkdirSync(dirname(join(d, f)), { recursive: true });
    cpSync(join(ROOT, f), join(d, f));
  }
  return d;
}
const edit = (d: string, f: string, from: string | RegExp, to: string) => {
  const before = readFileSync(join(d, f), "utf8");
  const after = before.replace(from, to);
  expect(after).not.toBe(before);
  writeFileSync(join(d, f), after);
};

describe("the real workspace", () => {
  test("release-plz.toml covers every member and every product crate inherits the version", () => {
    expect(memberProblems(ROOT)).toEqual([]);
  });
  test("the version is X.Y.Z and the matching tag passes", () => {
    const v = workspaceVersion(ROOT);
    expect(v).toMatch(/^\d+\.\d+\.\d+$/);
    expect(tagProblem(ROOT, `v${v}`)).toBeNull();
  });
});

describe("accepted", () => {
  test("a harness under tool/ needs no release-plz.toml entry (the product is crates/*)", () => {
    const d = copy();
    edit(d, "Cargo.toml", /members = \[/, 'members = ["tool/zz-harness", ');
    mkdirSync(join(d, "tool/zz-harness"), { recursive: true });
    writeFileSync(join(d, "tool/zz-harness/Cargo.toml"), '[package]\nname = "zz-harness"\nversion = "0.1.0"\npublish = false\n');
    expect(memberProblems(d)).toEqual([]);
  });
});

describe("refused", () => {
  test("a new workspace member release-plz.toml does not name", () => {
    const d = copy();
    edit(d, "Cargo.toml", /members = \[/, 'members = ["crates/zz-new", ');
    mkdirSync(join(d, "crates/zz-new"), { recursive: true });
    writeFileSync(join(d, "crates/zz-new/Cargo.toml"), '[package]\nname = "zz-new"\nversion.workspace = true\n');
    expect(memberProblems(d).join("\n")).toContain("package zz-new is not in release-plz.toml");
  });
  test("a product crate with a version of its own", () => {
    const d = copy();
    edit(d, "crates/core/Cargo.toml", "version.workspace = true", 'version = "0.1.0"');
    expect(memberProblems(d).join("\n")).toContain("must say version.workspace = true");
  });
  test("a second package creating the tag, or none", () => {
    const d = copy();
    edit(d, "release-plz.toml", /(name = "dictation-core"\n)/, '$1git_tag_enable = true\n');
    expect(memberProblems(d).join("\n")).toContain("exactly one package creates the tag");
  });
  test("a package outside the version group", () => {
    const d = copy();
    edit(d, "release-plz.toml", /(name = "dictation-mac"\n)version_group = "product"/, '$1version_group = "mac"');
    expect(memberProblems(d).join("\n")).toContain('dictation-mac must be in version_group "product"');
  });
  test("git_only off or release-plz's own GitHub release on", () => {
    const d = copy();
    edit(d, "release-plz.toml", "git_only = true", "git_only = false");
    edit(d, "release-plz.toml", "git_release_enable = false   #", "git_release_enable = true   #");
    const p = memberProblems(d).join("\n");
    expect(p).toContain("git_only must be true");
    expect(p).toContain("git_release_enable must be false");
  });
  test("a tag that differs from the manifest", () => {
    const v = workspaceVersion(ROOT);
    expect(tagProblem(ROOT, `v${v}.1`)).toContain("does not match");
    expect(tagProblem(ROOT, v)).toContain("does not match"); // no prefix
  });
});

function notes(body: string) {
  const d = copy();
  mkdirSync(join(d, "release/notes"), { recursive: true });
  writeFileSync(join(d, "release/notes/v1.2.3.md"), body);
  return notesProblem(d, "1.2.3");
}

describe("release notes", () => {
  const narrative = "This release makes the pill quieter on slow machines, because the meter used to wake the process every frame.";
  test("missing", () => expect(notesProblem(copy(), "1.2.3")).toContain("is missing"));
  test("bullets without a narrative", () => expect(notes("## v1.2.3\n\n- a\n- b\n- c\n- d\n")).toContain("no narrative"));
  test("a narrative with three bullets", () => expect(notes(`${narrative}\n\n- a\n- b\n- c\n`)).toContain("3 bullet(s)"));
  test("a narrative and four bullets pass", () => expect(notes(`## v1.2.3\n\n${narrative}\n\n- a\n- b\n- c\n- d\n`)).toBeNull());
});

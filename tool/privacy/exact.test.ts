// exact.test.ts -- the exact-match layer's rules on their own (exact.ts): a name glued to an identifier names a thing,
// not a person; a generic public technology name is not looked for, while a private value beside it still is; a
// reviewed line passes, and only that line.
import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { exactLayer, lineSha, loadCtx, loadPublicPolicy } from "./layers.ts";
import { templateCtx } from "./templates.ts";
import { ExactIndex } from "./exact.ts";

const c = templateCtx(loadPublicPolicy().templates);
// A first name that is also a common word, as a local file writes it after another word.
const name = ["Grace", "Hope", "Will", "Mark", "Bill", "Faith"].find((w) => c.words.givenName(w) && c.words.common(w) && !c.vocab.words.has(w.toLowerCase()));

test("a first name after another word is found, wherever the public file writes it capitalised", () => {
  expect(name).toBeDefined();
  const idx = new ExactIndex(c.words, c.vocab);
  idx.addString(`please ask ${name} about it`);
  expect(idx.scan("a.md", `${name} wrote the first draft`).map((f) => f.cls)).toContain("exact match: first name from a local customization file");
});

test("the same word glued to an identifier by punctuation is not a name", () => {
  const idx = new ExactIndex(c.words, c.vocab);
  idx.addString(`please ask ${name} about it`);
  for (const line of [`APT::Get::${name}-Cleanup=0`, `see ${name}.toml`, `the ${name}_count field`, `path/${name}/x`])
    expect(idx.scan("a.md", line).filter((f) => f.cls.includes("first name"))).toEqual([]);
});

// Fictional: a distinctive word standing for a private name.
const secret = "quillsworth";
for (const tech of ["keychain", "devtools", "firefox"]) {
  test(`${tech}, a public technology name, is not a finding by itself or after a common word`, () => {
    const idx = new ExactIndex(c.words, c.vocab);
    idx.addString(`open the ${tech} first, then ask ${secret}`);
    for (const line of [tech, `the ${tech}`, `native-${tech}-store = 1`]) expect(idx.scan("a.md", line)).toEqual([]);
    // A whole sentence copied out is still a finding, whatever its words are.
    expect(idx.scan("a.md", `open the ${tech} first`).map((f) => f.cls)).toEqual(["exact match: phrase from a local customization file"]);
  });

  test(`a private value beside ${tech} is still found: as a word, in a phrase and glued to it`, () => {
    const idx = new ExactIndex(c.words, c.vocab);
    idx.addString(`the ${secret} ${tech} entry, ${secret}@${tech}.example and ~/${tech}/${secret}-2`);
    const found = (line: string) => idx.scan("a.md", line).map((f) => f.cls.replace(" from a local customization file", ""));
    expect(found(`// ${tech}: ${secret}`)).toEqual(["exact match: word"]);
    expect(found(`see the ${secret} ${tech} entry`)).toEqual(["exact match: phrase"]);
    expect(found(`write to ${secret}@${tech}.example`)).toEqual(["exact match: value"]);
    expect(found(`open ~/${tech}/${secret}-2`)).toEqual(["exact match: value"]);
  });
}

test("the device catalog's reviewed line passes; the same words on any other line, or in another file, are findings", () => {
  const pol = loadPublicPolicy();
  const { ctx } = loadCtx(pol.templates);
  const row = pol.exact.reviewed_lines?.find((r) => r.path === "examples/devices.toml");
  const line = readFileSync(join(import.meta.dir, "../../examples/devices.toml"), "utf8").split("\n").find((l) => lineSha(l) === row?.line_sha256);
  expect(line).toBeDefined(); // else the line changed, its row lapsed, and it needs a new review
  const dir = mkdtempSync(join(tmpdir(), "exact-reviewed-line-"));
  try {
    const view = join(dir, "view");
    mkdirSync(join(view, "examples"), { recursive: true });
    writeFileSync(join(dir, "local.txt"), `${line}\n`);
    const at = (path: string, text: string) => {
      writeFileSync(join(view, path), text);
      const r = exactLayer({ ...pol.exact, sources: [join(dir, "local.txt")], optional_sources: [] }, view, ctx).res;
      rmSync(join(view, path));
      return r.status;
    };
    expect(at("examples/devices.toml", `${line}\n`)).toBe("pass");
    expect(at("examples/devices.toml", `${line} Edited.\n`)).toBe("fail");
    expect(at("README.md", `${line}\n`)).toBe("fail");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

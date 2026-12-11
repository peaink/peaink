// exact.test.ts -- the exact-match layer's first-name rule on its own (exact.ts): a name glued to an identifier names
// a thing, not a person.
import { expect, test } from "bun:test";
import { loadPublicPolicy } from "./layers.ts";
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

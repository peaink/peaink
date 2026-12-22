import { expect, test } from "bun:test";
import { envNames, envVar, PREFIXES } from "./env";

test("only the neutral name is read (the rename's earlier names went at its cleanup, item 80)", () => {
  expect(PREFIXES).toEqual(["DICTATION_"]);
  expect(envNames("DICTATION_BIN")).toEqual(["DICTATION_BIN"]);
  expect(envVar("DICTATION_X", { DICTATION_X: "new" })).toBe("new");
  expect(envVar("DICTATION_X", { DICTATION_X: "" })).toBe("");
  expect(envVar("DICTATION_X", { INKWIRE_X: "old", VANSPEAK_X: "mid" })).toBeUndefined();
  expect(envVar("DICTATION_X", {})).toBeUndefined();
});

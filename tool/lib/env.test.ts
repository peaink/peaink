import { expect, test } from "bun:test";
import { envNames, envVar } from "./env";

test("any era's name reads, the newest one set wins", () => {
  for (const n of ["INKWIRE_BIN", "VANSPEAK_BIN", "DICTATION_BIN"]) expect(envNames(n)).toEqual(["DICTATION_BIN", "VANSPEAK_BIN", "INKWIRE_BIN"]);
  expect(envNames("HOME")).toEqual(["HOME"]);
  expect(envVar("DICTATION_X", { INKWIRE_X: "old" })).toBe("old");
  expect(envVar("INKWIRE_X", { VANSPEAK_X: "mid" })).toBe("mid");
  expect(envVar("INKWIRE_X", { DICTATION_X: "new" })).toBe("new");
  expect(envVar("VANSPEAK_X", { INKWIRE_X: "old", VANSPEAK_X: "mid", DICTATION_X: "new" })).toBe("new");
  expect(envVar("DICTATION_X", { INKWIRE_X: "old", VANSPEAK_X: "mid" })).toBe("mid");
  expect(envVar("INKWIRE_X", { INKWIRE_X: "old", DICTATION_X: "" })).toBe("");
  expect(envVar("DICTATION_X", {})).toBeUndefined();
  expect(envVar("X", { INKWIRE_X: "old" })).toBeUndefined();
});

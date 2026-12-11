// Tests for pe-imports.ts: the parser on a small PE image built here (one section holding an import directory
// and a delay-load directory, PE32+ and PE32), and the allow and deny rules on the DLL lists of 6.7.0 (before
// +crt-static) and after it.
import { describe, expect, test } from "bun:test";
import { offence, peImports } from "./pe-imports";

/** File offset of an RVA in the one section (RVA 0x1000 at file offset 0x200). */
const at = (rva: number) => rva - 0x1000 + 0x200;

/** A minimal PE image: MZ header, PE signature, COFF header, optional header with 16 data directories, one section at
 * RVA 0x1000 (file offset 0x200) holding the import descriptors, the delay descriptors and the names. */
function pe(imports: string[], delay: string[] = [], pe32 = false): Uint8Array {
  const buf = new Uint8Array(0x200 + 0x400);
  const dv = new DataView(buf.buffer);
  dv.setUint16(0, 0x5a4d, true);
  const peOff = 0x80;
  dv.setUint32(0x3c, peOff, true);
  dv.setUint32(peOff, 0x00004550, true);
  dv.setUint16(peOff + 4, pe32 ? 0x14c : 0x8664, true);
  dv.setUint16(peOff + 6, 1, true);
  const optSize = (pe32 ? 96 : 112) + 16 * 8;
  dv.setUint16(peOff + 20, optSize, true);
  const opt = peOff + 24;
  dv.setUint16(opt, pe32 ? 0x10b : 0x20b, true);
  const dirs = opt + (pe32 ? 96 : 112);
  dv.setUint32(dirs - 4, 16, true);
  const sec = opt + optSize;
  dv.setUint32(sec + 8, 0x400, true); // VirtualSize
  dv.setUint32(sec + 12, 0x1000, true); // VirtualAddress
  dv.setUint32(sec + 16, 0x400, true); // SizeOfRawData
  dv.setUint32(sec + 20, 0x200, true); // PointerToRawData
  // Layout in the section: import descriptors at 0x1000, delay descriptors at 0x1100, names from 0x1200.
  let name = 0x1200;
  const putName = (s: string) => {
    const rva = name;
    buf.set(new TextEncoder().encode(s + "\0"), at(rva));
    name += s.length + 1;
    return rva;
  };
  if (imports.length) {
    dv.setUint32(dirs + 8, 0x1000, true);
    imports.forEach((d, i) => {
      dv.setUint32(at(0x1000 + i * 20), 0x1300, true); // OriginalFirstThunk, any non-zero
      dv.setUint32(at(0x1000 + i * 20) + 12, putName(d), true);
    });
  }
  if (delay.length) {
    dv.setUint32(dirs + 13 * 8, 0x1100, true);
    delay.forEach((d, i) => {
      dv.setUint32(at(0x1100 + i * 32), 1, true);
      dv.setUint32(at(0x1100 + i * 32) + 4, putName(d), true);
    });
  }
  return buf;
}

describe("peImports", () => {
  test("reads the import and delay-load directories of a PE32+ image", () => {
    expect(peImports(pe(["KERNEL32.dll", "VCRUNTIME140.dll"], ["winhttp.dll"]))).toEqual([
      { dll: "KERNEL32.dll", delay: false },
      { dll: "VCRUNTIME140.dll", delay: false },
      { dll: "winhttp.dll", delay: true },
    ]);
  });
  test("reads a PE32 image", () => {
    expect(peImports(pe(["user32.dll"], [], true))).toEqual([{ dll: "user32.dll", delay: false }]);
  });
  test("an image with no imports names none", () => {
    expect(peImports(pe([]))).toEqual([]);
  });
  test("refuses what is not a PE image", () => {
    expect(() => peImports(new TextEncoder().encode("#!/usr/bin/env bash\n".repeat(8)))).toThrow(/no MZ header/);
    const noSig = pe(["a.dll"]);
    noSig[0x80] = 0;
    expect(() => peImports(noSig)).toThrow(/no PE signature/);
  });
});

describe("offence", () => {
  // llvm-readobj --coff-imports of 6.7.0 as build.sh made it before +crt-static (sha256 8e3d50bf...), and after.
  const system = ["user32.dll", "KERNEL32.dll", "bcrypt.dll", "gdi32.dll", "crypt32.dll", "winmm.dll", "bcryptprimitives.dll", "advapi32.dll", "ntdll.dll", "shell32.dll", "ws2_32.dll", "wtsapi32.dll", "api-ms-win-core-synch-l1-2-0.dll", "winhttp.dll"];
  const runtime = ["VCRUNTIME140.dll", "api-ms-win-crt-runtime-l1-1-0.dll", "api-ms-win-crt-stdio-l1-1-0.dll", "api-ms-win-crt-math-l1-1-0.dll", "api-ms-win-crt-locale-l1-1-0.dll", "api-ms-win-crt-heap-l1-1-0.dll"];
  test("every DLL the static build imports is a system DLL", () => {
    for (const d of system) expect(offence(d)).toBeNull();
  });
  test("the C runtime DLLs 6.7.0 imported are refused, in any case", () => {
    for (const d of [...runtime, "vcruntime140_1.dll", "MSVCP140.dll", "ucrtbase.dll", "libgcc_s_seh-1.dll"]) expect(offence(d)).toMatch(/crt-static/);
  });
  test("an unknown DLL is refused until it is listed", () => {
    expect(offence("someredist.dll")).toMatch(/not on the list/);
  });
});

#!/usr/bin/env bun
// pe-imports.ts -- the DLLs a Windows exe needs before it can start, read from its own PE import tables (the import
// directory and the delay-load directory), and the check build.sh runs on every dictation.exe: every DLL named must ship
// with Windows 10 and 11 itself.
//
//   bun pe-imports.ts list  FILE   one DLL per line, as the file names it (delay-loaded ones marked "(delay)")
//   bun pe-imports.ts check FILE   exit 0 when every DLL is a Windows system DLL; 1 with the offenders named;
//                                         2 when the file is not a PE image
//
// Why (2026-12-01): every build up to 6.7.0 imported VCRUNTIME140.dll (and the Universal CRT's api-ms-win-crt-*
// sets). Windows carries the Universal CRT since Windows 10 but not VCRUNTIME140, which comes with the Visual C++
// Redistributable, so on a PC without it the exe did not start at all: 0xC0000135, STATUS_DLL_NOT_FOUND, before any of
// our code ran, found by the rename rehearsal in a clean Windows 11 VM. build.sh now links the C runtime in
// (+crt-static) and this check keeps it that way: a dependency that brings back a redistributable DLL fails the build.
// A plain parser, no llvm-readobj or dumpbin, so it runs wherever bun does.
import { readFileSync } from "node:fs";

/** Never on a clean Windows: the Visual C++ runtime and C++ libraries (the Redistributable), the UCRT's own DLL and
 * API sets (system DLLs since Windows 10, but a static link takes them in too, so seeing them means +crt-static is
 * gone), and MinGW's runtimes. */
export const DENY: RegExp[] = [/^vcruntime\d+(_\d+)?\.dll$/, /^msvcp\d+(_\w+)?\.dll$/, /^concrt\d+\.dll$/, /^vccorlib\d+\.dll$/, /^vcomp\d+\.dll$/, /^ucrtbased?\.dll$/, /^api-ms-win-crt-/, /^msvcr\d+\.dll$/, /^libgcc/, /^libwinpthread/, /^libstdc\+\+/];

/** In System32 on every Windows 10 (1809+) and 11 edition, N editions included (so no Media Foundation). Lower case.
 * A new import outside this list fails the build until someone confirms it is a system DLL and adds it here. */
export const SYSTEM_DLLS = new Set([
  "advapi32.dll", "bcrypt.dll", "bcryptprimitives.dll", "comctl32.dll", "comdlg32.dll", "crypt32.dll", "dbghelp.dll",
  "dwmapi.dll", "gdi32.dll", "gdiplus.dll", "imm32.dll", "iphlpapi.dll", "kernel32.dll", "kernelbase.dll",
  "msimg32.dll", "ncrypt.dll", "netapi32.dll", "ntdll.dll", "ole32.dll", "oleaut32.dll", "powrprof.dll", "propsys.dll",
  "psapi.dll", "rpcrt4.dll", "secur32.dll", "setupapi.dll", "shcore.dll", "shell32.dll", "shlwapi.dll", "user32.dll",
  "userenv.dll", "uxtheme.dll", "version.dll", "winhttp.dll", "wininet.dll", "winmm.dll", "winspool.drv",
  "ws2_32.dll", "wtsapi32.dll",
]);

/** Windows' own API sets (api-ms-win-core-*, -security-*, ...), which the loader maps to system DLLs; the CRT's are
 * denied above first. */
const API_SET = /^(api|ext)-ms-win-/;

export type Import = { dll: string; delay: boolean };

/** The DLLs named by a PE image's import and delay-load directories. Throws on anything that is not a PE image. */
export function peImports(buf: Uint8Array): Import[] {
  const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  const u16 = (o: number) => dv.getUint16(o, true);
  const u32 = (o: number) => dv.getUint32(o, true);
  if (buf.length < 64 || u16(0) !== 0x5a4d) throw new Error("not a PE image (no MZ header)");
  const pe = u32(0x3c);
  if (pe + 24 > buf.length || u32(pe) !== 0x00004550) throw new Error("not a PE image (no PE signature)");
  const nSections = u16(pe + 6);
  const optSize = u16(pe + 20);
  const opt = pe + 24;
  const magic = u16(opt);
  const dirs = magic === 0x20b ? opt + 112 : magic === 0x10b ? opt + 96 : -1;
  if (dirs < 0) throw new Error(`not a PE image (optional header magic 0x${magic.toString(16)})`);
  const nDirs = u32(dirs - 4);
  const sections: { va: number; vsize: number; raw: number; rawSize: number }[] = [];
  for (let i = 0, s = opt + optSize; i < nSections; i++, s += 40) {
    sections.push({ vsize: u32(s + 8), va: u32(s + 12), rawSize: u32(s + 16), raw: u32(s + 20) });
  }
  const off = (rva: number) => {
    for (const s of sections) {
      if (rva >= s.va && rva < s.va + Math.max(s.vsize, s.rawSize)) {
        const o = rva - s.va + s.raw;
        if (o < buf.length) return o;
      }
    }
    throw new Error(`RVA 0x${rva.toString(16)} is in no section`);
  };
  const cstr = (rva: number) => {
    const o = off(rva);
    let e = o;
    while (e < buf.length && buf[e] !== 0) e++;
    return new TextDecoder("latin1").decode(buf.subarray(o, e));
  };
  const out: Import[] = [];
  // Import directory (index 1): 20-byte descriptors, the name's RVA at +12, ended by an all-zero one.
  if (nDirs > 1 && u32(dirs + 8)) {
    for (let d = off(u32(dirs + 8)); ; d += 20) {
      const name = u32(d + 12);
      if (!name && !u32(d) && !u32(d + 16)) break;
      out.push({ dll: cstr(name), delay: false });
    }
  }
  // Delay-load directory (index 13): 32-byte descriptors, the name's RVA at +4, ended by an all-zero one.
  if (nDirs > 13 && u32(dirs + 13 * 8)) {
    for (let d = off(u32(dirs + 13 * 8)); ; d += 32) {
      const name = u32(d + 4);
      if (!name) break;
      out.push({ dll: cstr(name), delay: true });
    }
  }
  return out;
}

/** Why a DLL may not be imported, or null when it is a Windows system DLL. */
export function offence(dll: string): string | null {
  const n = dll.toLowerCase();
  if (DENY.some((r) => r.test(n))) return "a C/C++ runtime DLL a clean Windows lacks, or the UCRT (link it in: +crt-static)";
  if (SYSTEM_DLLS.has(n) || API_SET.test(n)) return null;
  return "not on the list of Windows system DLLs (inkwire/packaging/windows/pe-imports.ts SYSTEM_DLLS): add it only once it is confirmed to ship with every Windows 10 and 11 edition";
}

if (import.meta.main) {
  const [cmd, file] = process.argv.slice(2);
  if ((cmd !== "list" && cmd !== "check") || !file) {
    console.error("usage: bun pe-imports.ts list|check FILE");
    process.exit(64);
  }
  let imports: Import[];
  try {
    imports = peImports(readFileSync(file));
  } catch (e) {
    console.error(`pe-imports: ${file}: ${(e as Error).message}`);
    process.exit(2);
  }
  if (cmd === "list") {
    for (const i of imports) console.log(i.delay ? `${i.dll} (delay)` : i.dll);
    process.exit(0);
  }
  const bad = imports.map((i) => ({ ...i, why: offence(i.dll) })).filter((i) => i.why);
  if (bad.length) {
    for (const b of bad) console.error(`pe-imports: ${file} imports ${b.dll}${b.delay ? " (delay-loaded)" : ""}: ${b.why}`);
    process.exit(1);
  }
  console.log(`pe-imports: ${imports.length} DLLs, all Windows system DLLs, in ${file}`);
}

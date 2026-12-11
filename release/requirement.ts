#!/usr/bin/env bun
/**
 * release/requirement.ts: the Mac bundle's designated requirement, compiled to the binary form a code signature holds,
 * on any system (Apple's `csreq` exists only on macOS; the bundle is signed on Linux by rcodesign, which needs the
 * compiled form and makes none itself for a self-signed certificate).
 *
 *   bun release/requirement.ts compile <identifier> <cert.pem> <out.bin>   identifier "X" and certificate leaf = H"<SHA-1>"
 *   bun release/requirement.ts text <identifier> <cert.pem>               the same requirement as csreq's text
 *
 * Why it matters: macOS keeps the Accessibility, Input Monitoring and Microphone grants, and Homebrew carries the
 * Gatekeeper approval to an upgrade, only while the new build satisfies the old build's designated requirement
 * (Apple TN3127). Without one in the signature, the system falls back to the build's own hash and every upgrade
 * costs the person every grant. The requirement names the identifier and the certificate itself (its SHA-1, the
 * form codesign uses), so it holds for as long as the release certificate does.
 *
 * Format (Apple's Security framework, requirement.h and reqreader.h): a Requirement blob, magic 0xfade0c00, its
 * length, kind 1 (expression), then the expression in operator form: opAnd(6) opIdent(2) <data> opAnchorHash(4)
 * <slot 0 = leaf> <data>, where <data> is a big-endian length and the bytes, zero-padded to 4. Checked byte for byte
 * against csreq in release/requirement.test.ts.
 */
import { createHash, X509Certificate } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";

const u32 = (n: number) => {
  const b = Buffer.alloc(4);
  b.writeUInt32BE(n >>> 0);
  return b;
};
const data = (bytes: Buffer) => Buffer.concat([u32(bytes.length), bytes, Buffer.alloc((4 - (bytes.length % 4)) % 4)]);

export function leafSha1(certPem: string): string {
  return createHash("sha1").update(new X509Certificate(certPem).raw).digest("hex");
}

export function compile(identifier: string, sha1Hex: string): Buffer {
  if (!/^[A-Za-z0-9.-]+$/.test(identifier)) throw new Error(`not a bundle identifier: ${identifier}`);
  if (!/^[0-9a-f]{40}$/.test(sha1Hex)) throw new Error("the certificate hash must be 40 hex digits (SHA-1)");
  const expr = Buffer.concat([u32(6), u32(2), data(Buffer.from(identifier, "utf8")), u32(4), u32(0), data(Buffer.from(sha1Hex, "hex"))]);
  return Buffer.concat([u32(0xfade0c00), u32(12 + expr.length), u32(1), expr]);
}

export const text = (identifier: string, sha1Hex: string) => `identifier "${identifier}" and certificate leaf = H"${sha1Hex}"`;

if (import.meta.main) {
  const [cmd, id, cert, out] = process.argv.slice(2);
  try {
    if (cmd === "compile" && id && cert && out) {
      writeFileSync(out, compile(id, leafSha1(readFileSync(cert, "utf8"))));
      console.log(text(id, leafSha1(readFileSync(cert, "utf8"))));
    } else if (cmd === "text" && id && cert) console.log(text(id, leafSha1(readFileSync(cert, "utf8"))));
    else {
      console.error("usage: bun release/requirement.ts compile <identifier> <cert.pem> <out.bin> | text <identifier> <cert.pem>");
      process.exit(64);
    }
  } catch (e) {
    console.error(`release/requirement: ${(e as Error).message}`);
    process.exit(1);
  }
}

#!/usr/bin/env bun
/**
 * check.ts: does a running signer hold the keys the repository's certificates name, under the policy we expect? Reads
 * only its public routes (GET /v1/policy, GET /v1/keys/<name>); used by release/infra/cf-signer.sh check for the real
 * Worker and by release/signer-local.sh for the dry run's.
 *
 *   bun check.ts URL --cert mac-codesign=FILE.pem --cert repository-signing=FILE.pem
 *                    [--repository-id N] [--environment E] [--ref-prefix P] [--issuer URL]
 *
 * Each --cert: the key's public half (SPKI SHA-256) must equal the certificate's. Each policy flag given must equal the
 * Worker's; the issuer, unless given, must be GitHub's. Prints one line per check; exit 0 all passed · 1 a check
 * failed · 64 usage.
 */

import { createHash, X509Certificate } from "node:crypto";
import { readFileSync } from "node:fs";
import { parseArgs } from "node:util";
import { GITHUB_ISSUER } from "./src/policy";

function usage(why: string): never {
  console.error(`check.ts: ${why}`);
  return process.exit(64) as never;
}

const { values, positionals } = parseArgs({
  args: process.argv.slice(2),
  allowPositionals: true,
  options: {
    cert: { type: "string", multiple: true },
    "repository-id": { type: "string" },
    environment: { type: "string" },
    "ref-prefix": { type: "string" },
    issuer: { type: "string" },
  },
});
const base = (positionals[0] || usage("URL is required")).replace(/\/$/, "");

let failed = false;
const report = (ok: boolean, line: string) => {
  console.log(`${ok ? "ok  " : "FAIL"}  ${line}`);
  if (!ok) failed = true;
};

async function get(path: string): Promise<Record<string, string>> {
  const res = await fetch(`${base}${path}`);
  if (!res.ok) throw new Error(`GET ${path}: HTTP ${res.status}`);
  return (await res.json()) as Record<string, string>;
}

const policy = await get("/v1/policy");
const want: Record<string, string | undefined> = {
  issuer: values.issuer ?? GITHUB_ISSUER,
  audience: base,
  repositoryId: values["repository-id"],
  environment: values.environment,
  refPrefix: values["ref-prefix"],
};
for (const [k, v] of Object.entries(want)) {
  if (v !== undefined) report(policy[k] === v, `policy ${k} = ${policy[k]}${policy[k] === v ? "" : ` (want ${v})`}`);
}

for (const pair of values.cert ?? usage("give at least one --cert NAME=FILE.pem")) {
  const [name, file] = pair.split("=", 2);
  if (!name || !file) usage(`--cert ${pair} is not NAME=FILE.pem`);
  const spki = new X509Certificate(readFileSync(file)).publicKey.export({ type: "spki", format: "der" });
  const wantSha = createHash("sha256").update(spki).digest("hex");
  const k = await get(`/v1/keys/${name}`);
  report(k.sha256 === wantSha, `${name}: the Worker's key ${k.sha256} ${k.sha256 === wantSha ? "is" : "is NOT"} ${file}'s`);
}
process.exit(failed ? 1 : 0);

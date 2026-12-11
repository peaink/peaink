#!/usr/bin/env bun
/**
 * config.ts: render the signer Worker's wrangler configuration from wrangler.jsonc, for the real Worker
 * (release/infra/cf-signer.sh deploy) and for the dry run's local one (release/signer-local.sh). Every value the
 * template leaves empty must be given; the policy is checked with the Worker's own rules (src/policy.ts) before
 * anything is written, so a configuration the Worker would refuse is never deployed.
 *
 *   bun config.ts render --out FILE --audience A --repository-id N --store-id S [--name NAME]
 *                        [--environment E] [--ref-prefix P] [--issuer URL]
 *   bun config.ts secret-name LABEL   the Secrets Store secret holding a key (mac-codesign, repository-signing)
 *   bun config.ts spec   the flags as JSON
 *
 * --name defaults to "<brand slug>-release-signer"; --environment, --ref-prefix and --issuer keep the template's
 * values (release, refs/tags/v, GitHub) unless given: the dry run sets its own environment and branch prefix.
 * Exit codes: 0 written · 1 refused · 64 usage.
 */

import { readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { BRAND } from "../../tool/lib/brand";
import { KEYS } from "./src/index";
import { policyFromVars, type PolicyVars } from "./src/policy";

const here = import.meta.dir;
const options = {
  out: { type: "string" },
  name: { type: "string" },
  audience: { type: "string" },
  "repository-id": { type: "string" },
  "store-id": { type: "string" },
  environment: { type: "string" },
  "ref-prefix": { type: "string" },
  issuer: { type: "string" },
} as const;

interface WranglerConfig {
  name: string;
  main: string;
  vars: Required<PolicyVars>;
  secrets_store_secrets: { binding: string; store_id: string; secret_name: string }[];
  [k: string]: unknown;
}

function template(): WranglerConfig {
  return Bun.JSONC.parse(readFileSync(join(here, "wrangler.jsonc"), "utf8")) as WranglerConfig;
}

/** The Secrets Store secret name bound for a key label (wrangler.jsonc's binding for KEYS[label]). */
export function secretName(label: string): string {
  const binding = (KEYS as Record<string, string>)[label];
  const s = binding && template().secrets_store_secrets.find((x) => x.binding === binding);
  if (!s) throw new Error(`no key labelled ${label} (known: ${Object.keys(KEYS).join(", ")})`);
  return s.secret_name;
}

export function render(a: Record<string, string | undefined>): WranglerConfig {
  const t = template();
  const need = (k: string) => {
    const v = a[k];
    if (!v) throw new Error(`--${k} is required`);
    return v;
  };
  const storeId = need("store-id");
  if (!/^[\w-]+$/.test(storeId)) throw new Error("--store-id is not a Secrets Store id");
  const name = a.name ?? `${BRAND.slug}-release-signer`;
  if (!/^[a-z0-9-]{1,63}$/.test(name)) throw new Error("--name is not a Worker name");
  const vars: Required<PolicyVars> = {
    ...t.vars,
    AUDIENCE: need("audience"),
    REPOSITORY_ID: need("repository-id"),
    ...(a.environment ? { ENVIRONMENT: a.environment } : {}),
    ...(a["ref-prefix"] ? { REF_PREFIX: a["ref-prefix"] } : {}),
    ...(a.issuer ? { OIDC_ISSUER: a.issuer } : {}),
  };
  policyFromVars(vars); // throws PolicyError on anything the Worker would refuse
  return {
    ...t,
    $schema: undefined,
    name,
    // The rendered file lives elsewhere; wrangler resolves `main` from the configuration's folder.
    main: resolve(here, t.main),
    vars,
    secrets_store_secrets: t.secrets_store_secrets.map((s) => ({ ...s, store_id: storeId })),
  };
}

function usage(why: string): never {
  console.error(`config.ts: ${why}`);
  return process.exit(64) as never;
}

if (import.meta.main) {
  const [cmd, ...rest] = process.argv.slice(2);
  if (cmd === "spec") {
    console.log(JSON.stringify({ commands: { render: options, "secret-name": { args: ["LABEL"] } } }, null, 2));
    process.exit(0);
  }
  if (cmd === "secret-name") {
    try {
      console.log(secretName(rest[0] ?? ""));
      process.exit(0);
    } catch (e) {
      console.error(`config.ts: ${(e as Error).message}`);
      process.exit(1);
    }
  }
  if (cmd !== "render") {
    console.error("usage: bun config.ts render --out FILE --audience A --repository-id N --store-id S [...] | spec");
    process.exit(64);
  }
  let values: Record<string, string | undefined> = {};
  try {
    ({ values } = parseArgs({ args: rest, options, strict: true }));
  } catch (e) {
    console.error(`config.ts: ${(e as Error).message}`);
    process.exit(64);
  }
  const out = values.out || usage("--out is required");
  try {
    const c = render(values);
    writeFileSync(out, `${JSON.stringify(c, null, 2)}\n`);
    console.error(`config.ts: wrote ${out} (${c.name}, environment ${c.vars.ENVIRONMENT}, refs ${c.vars.REF_PREFIX}*)`);
  } catch (e) {
    console.error(`config.ts: ${(e as Error).message}`);
    process.exit(1);
  }
}

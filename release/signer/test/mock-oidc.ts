#!/usr/bin/env bun
/**
 * mock-oidc.ts: a stand-in for GitHub Actions' OIDC token service on the loopback interface, for proving the signer
 * and the PKCS#11 module end to end on a machine that is not a GitHub runner (release/signer/README.md § Proving it).
 * It serves the two things the real ones do:
 *
 *   GET /.well-known/jwks          the issuer's public keys (the signer, started with --issuer http://127.0.0.1:PORT,
 *                                  verifies tokens against them)
 *   GET /token?...&audience=AUD    what ACTIONS_ID_TOKEN_REQUEST_URL answers: {"value": "<signed JWT>"}; it requires
 *                                  "Authorization: bearer <ACTIONS_ID_TOKEN_REQUEST_TOKEN>"
 *
 *   bun test/mock-oidc.ts --env-file FILE [--port N] [--claims JSON]
 *
 * Writes FILE with the environment a job step would have (ACTIONS_ID_TOKEN_REQUEST_URL, ACTIONS_ID_TOKEN_REQUEST_TOKEN,
 * MOCK_OIDC_ISSUER), then serves until killed. --claims overrides the default release claims (a v0.0.0-test tag of
 * repository 1 in the `release` environment), for refusal tests. The signing key exists only in this process.
 */

import { writeFileSync } from "node:fs";
import { parseArgs } from "node:util";
import { exportJWK, generateKeyPair, SignJWT } from "jose";

const { values } = parseArgs({
  args: process.argv.slice(2),
  options: { "env-file": { type: "string" }, port: { type: "string" }, claims: { type: "string" } },
  strict: true,
});
function usage(): never {
  console.error("usage: bun test/mock-oidc.ts --env-file FILE [--port N] [--claims JSON]");
  return process.exit(64) as never;
}
const envFile = values["env-file"] || usage();

const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
const jwk = { ...(await exportJWK(publicKey)), kid: "mock-1", alg: "RS256", use: "sig" };
const requestToken = crypto.randomUUID();
const ref = "refs/tags/v0.0.0-test";
const repository = "example/example";
const defaults: Record<string, unknown> = {
  repository,
  repository_id: "1",
  repository_owner: "example",
  environment: "release",
  ref,
  ref_type: "tag",
  sha: "0000000000000000000000000000000000000000",
  job_workflow_ref: `${repository}/.github/workflows/release.yml@${ref}`,
  workflow_ref: `${repository}/.github/workflows/release.yml@${ref}`,
  runner_environment: "github-hosted",
  run_id: "1",
  run_attempt: "1",
  event_name: "push",
};
const claims = { ...defaults, ...(values.claims ? JSON.parse(values.claims) : {}) };

let issuer = "";
const server = Bun.serve({
  hostname: "127.0.0.1",
  port: values.port ? Number(values.port) : 0,
  async fetch(req): Promise<Response> {
    const url = new URL(req.url);
    if (url.pathname === "/.well-known/jwks") return Response.json({ keys: [jwk] });
    if (url.pathname === "/token") {
      if (req.headers.get("authorization")?.toLowerCase() !== `bearer ${requestToken}`) return new Response("unauthorized", { status: 401 });
      const audience = url.searchParams.get("audience");
      if (!audience) return new Response("audience is required", { status: 400 });
      const value: string = await new SignJWT(claims)
        .setProtectedHeader({ alg: "RS256", kid: jwk.kid, typ: "JWT" })
        .setIssuer(issuer)
        .setAudience(audience)
        .setSubject(`repo:${claims.repository}:environment:${claims.environment}`)
        .setIssuedAt()
        .setNotBefore("0s")
        .setExpirationTime("5m")
        .sign(privateKey);
      return Response.json({ count: 1, value });
    }
    return new Response("not found", { status: 404 });
  },
});
issuer = `http://127.0.0.1:${server.port}`;
writeFileSync(
  envFile,
  [
    `export ACTIONS_ID_TOKEN_REQUEST_URL='${issuer}/token?api-version=2.0'`,
    `export ACTIONS_ID_TOKEN_REQUEST_TOKEN='${requestToken}'`,
    `export MOCK_OIDC_ISSUER='${issuer}'`,
    "",
  ].join("\n"),
  { mode: 0o600 },
);
console.error(`mock-oidc: issuer ${issuer}`);

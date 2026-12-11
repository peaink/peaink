/**
 * The release signer, a Cloudflare Worker (README.md). Three routes:
 *
 *   POST /v1/sign           {"key": "mac-codesign" | "repository-signing", "input": "<base64 DigestInfo>"} with
 *                           "Authorization: Bearer <GitHub OIDC token>"; returns {"signature": "<base64>"}.
 *                           401 refused (any token fault), 400 a malformed request, 429 over the rate, 503 misconfigured.
 *   GET  /v1/keys/<name>    the key's public half: {"key", "spki" (base64 DER), "sha256" (of the DER)}; public data.
 *   GET  /v1/policy         the policy every token is checked against (issuer, audience, repository id, environment,
 *                           ref prefix, workflow); public data, read by `release/infra/cf-signer.sh check`.
 *
 * Every request writes one JSON log line (Workers Logs): the route, the key name, the caller's run id, ref and sha once
 * its token passed, the client address, the result and the refusal reason. Never the token, the input or any key
 * material. Two rate limits: per client address before the token is read, per workflow run after it passed.
 *
 * The private keys come from Cloudflare Secrets Store bindings (`await env.X.get()`), read on every signature so that
 * deleting the secret revokes at once; a plain Worker secret (a string) is accepted too, so falling back to Worker
 * secrets is a configuration change only.
 */

import { createRemoteJWKSet, type JWTVerifyGetKey } from "jose";
import { digestInfoAlgorithm, loadKey, publicKeyDer, signDigestInfo } from "./digest";
import { type Caller, IssuerUnavailable, type Policy, PolicyError, policyFromVars, type PolicyVars, Refused, verifyCaller } from "./policy";

interface SecretBinding {
  get(): Promise<string>;
}
interface RateLimit {
  limit(options: { key: string }): Promise<{ success: boolean }>;
}

export interface Env extends PolicyVars {
  MAC_CODESIGN_KEY?: SecretBinding | string;
  REPOSITORY_SIGNING_KEY?: SecretBinding | string;
  REQUEST_LIMIT?: RateLimit;
  SIGN_LIMIT?: RateLimit;
}

/** The two keys, by the name callers use (also their PKCS#11 labels). */
export const KEYS = { "mac-codesign": "MAC_CODESIGN_KEY", "repository-signing": "REPOSITORY_SIGNING_KEY" } as const;
type KeyName = keyof typeof KEYS;
const isKeyName = (k: unknown): k is KeyName => typeof k === "string" && Object.hasOwn(KEYS, k);

/** The largest request body read (a SHA-512 DigestInfo in base64 plus the key name is under 200 bytes). */
const MAX_BODY = 2048;

export interface Deps {
  /** The issuer's keys; default: its JWKS at <issuer>/.well-known/jwks, cached per isolate by jose. */
  jwks?: JWTVerifyGetKey;
  now?: Date;
  log?: (line: Record<string, unknown>) => void;
}

const remoteSets = new Map<string, JWTVerifyGetKey>();
function remoteJwks(issuer: string): JWTVerifyGetKey {
  let s = remoteSets.get(issuer);
  if (!s) {
    s = createRemoteJWKSet(new URL(`${issuer}/.well-known/jwks`), { timeoutDuration: 5000, cooldownDuration: 30_000 });
    remoteSets.set(issuer, s);
  }
  return s;
}

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", "cache-control": "no-store" } });

const b64 = (b: Uint8Array) => btoa(String.fromCharCode(...b));
function unb64(s: string): Uint8Array | null {
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(s)) return null;
  try {
    return Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
  } catch {
    return null;
  }
}

async function privateKeyPem(env: Env, name: KeyName): Promise<string> {
  const b = env[KEYS[name]];
  if (b === undefined) throw new PolicyError(`${KEYS[name]} is not bound`);
  return typeof b === "string" ? b : await b.get();
}

async function sha256Hex(b: Uint8Array): Promise<string> {
  const d = new Uint8Array(await crypto.subtle.digest("SHA-256", b));
  return Array.from(d, (x) => x.toString(16).padStart(2, "0")).join("");
}

export async function handle(request: Request, env: Env, deps: Deps = {}): Promise<Response> {
  const log = deps.log ?? ((l) => console.log(JSON.stringify(l)));
  const url = new URL(request.url);
  // Cloudflare sets cf-connecting-ip on every request; a local `wrangler dev` may not, and then the field is omitted.
  const ip = request.headers.get("cf-connecting-ip");
  const entry: Record<string, unknown> = { event: "signer", method: request.method, path: url.pathname, ...(ip ? { ip } : {}) };
  const done = (status: number, body: unknown, result: string, reason?: string) => {
    log({ ...entry, status, result, ...(reason ? { reason } : {}) });
    return json(status, body);
  };

  if (env.REQUEST_LIMIT && !(await env.REQUEST_LIMIT.limit({ key: `ip:${ip}` })).success) {
    return done(429, { error: "rate limited" }, "refused", "rate-limit-address");
  }

  let policy: Policy;
  try {
    policy = policyFromVars(env);
  } catch (e) {
    return done(503, { error: "the signer is not configured" }, "error", `config: ${(e as Error).message}`);
  }

  if (request.method === "GET" && url.pathname === "/v1/policy") {
    return done(200, policy, "ok");
  }

  const keyRoute = url.pathname.match(/^\/v1\/keys\/([\w-]+)$/);
  if (request.method === "GET" && keyRoute) {
    const name = keyRoute[1];
    entry.key = name;
    if (!isKeyName(name)) return done(404, { error: "no such key" }, "refused", "unknown-key");
    try {
      const der = publicKeyDer(loadKey(await privateKeyPem(env, name)));
      return done(200, { key: name, spki: b64(der), sha256: await sha256Hex(der) }, "ok");
    } catch (e) {
      return done(503, { error: "the key is unavailable" }, "error", `key: ${(e as Error).message}`);
    }
  }

  if (url.pathname !== "/v1/sign") return done(404, { error: "not found" }, "refused", "no-route");
  if (request.method !== "POST") return done(405, { error: "POST only" }, "refused", "method");

  // The token first: nothing about the request is looked at for an unauthenticated caller.
  const auth = request.headers.get("authorization") ?? "";
  const bearer = auth.match(/^Bearer ([A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*)$/);
  if (!bearer) return done(401, { error: "refused" }, "refused", "no-bearer-token");
  let caller: Caller;
  try {
    caller = await verifyCaller(bearer[1], policy, deps.jwks ?? remoteJwks(policy.issuer), deps.now);
  } catch (e) {
    if (e instanceof Refused) return done(401, { error: "refused" }, "refused", e.reason);
    if (e instanceof IssuerUnavailable) return done(503, { error: "the issuer's keys are unavailable; retry" }, "error", `jwks: ${e.message}`);
    throw e;
  }
  Object.assign(entry, { repository: caller.repository, run_id: caller.runId, run_attempt: caller.runAttempt, ref: caller.ref, sha: caller.sha });

  if (env.SIGN_LIMIT && !(await env.SIGN_LIMIT.limit({ key: `run:${policy.repositoryId}:${caller.runId}` })).success) {
    return done(429, { error: "rate limited" }, "refused", "rate-limit-run");
  }

  const raw = await request.text();
  if (raw.length > MAX_BODY) return done(400, { error: "request too large" }, "refused", "body-too-large");
  let body: { key?: unknown; input?: unknown };
  try {
    body = JSON.parse(raw);
  } catch {
    return done(400, { error: "the body is not JSON" }, "refused", "body-not-json");
  }
  if (!isKeyName(body.key)) return done(400, { error: "unknown key" }, "refused", "unknown-key");
  entry.key = body.key;
  const input = typeof body.input === "string" ? unb64(body.input) : null;
  if (!input) return done(400, { error: "input must be base64" }, "refused", "input-not-base64");
  const digest = digestInfoAlgorithm(input);
  if (!digest) return done(400, { error: "input must be a SHA-256, SHA-384 or SHA-512 DigestInfo" }, "refused", "not-a-digestinfo");
  entry.digest = digest;

  let signature: Uint8Array;
  try {
    signature = signDigestInfo(loadKey(await privateKeyPem(env, body.key)), input);
  } catch (e) {
    // The message names the step, never the key (node:crypto does not put key material in its errors).
    return done(503, { error: "the key is unavailable" }, "error", `key: ${(e as Error).message}`);
  }
  return done(200, { signature: b64(signature) }, "signed");
}

export default {
  fetch(request: Request, env: Env): Promise<Response> {
    return handle(request, env);
  },
};

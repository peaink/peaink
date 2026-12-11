// The signer's refusals and its one signature, through handle() (the Worker's fetch) with a local issuer: tokens that
// are forged, expired, for another repository, ref, environment, audience, issuer or workflow, from a self-hosted
// runner, or not tokens at all must all be refused (401) before any key is read; a good token gets a PKCS#1 v1.5
// signature that verifies against the key's public half. bun test release/signer/test/
import { describe, expect, test } from "bun:test";
import { constants, createHash, createHmac, createPublicKey, generateKeyPairSync, publicDecrypt, verify } from "node:crypto";
import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT, type JWTPayload } from "jose";
import { digestInfoAlgorithm } from "../src/digest";
import { type Env, handle } from "../src/index";
import { policyFromVars, PolicyError } from "../src/policy";

const ISSUER = "https://token.actions.githubusercontent.com";
const AUD = "https://signer.example.test";
const REPO = "acme/widget";
const REF = "refs/tags/v1.2.3";

const issuerKeys = await generateKeyPair("RS256", { extractable: true });
const forgerKeys = await generateKeyPair("RS256", { extractable: true });
const jwks = createLocalJWKSet({ keys: [{ ...(await exportJWK(issuerKeys.publicKey)), kid: "gh-1", alg: "RS256" }] });

const signing = generateKeyPairSync("rsa", { modulusLength: 3072 });
const codesign = generateKeyPairSync("rsa", { modulusLength: 3072 });
const pem = (k: typeof signing) => k.privateKey.export({ type: "pkcs8", format: "pem" }) as string;

let reads = 0;
const secret = (v: string) => ({
  get: async () => {
    reads++;
    return v;
  },
});
const env: Env = {
  OIDC_ISSUER: ISSUER,
  AUDIENCE: AUD,
  REPOSITORY_ID: "4242",
  ENVIRONMENT: "release",
  REF_PREFIX: "refs/tags/v",
  WORKFLOW: ".github/workflows/release.yml",
  MAC_CODESIGN_KEY: secret(pem(codesign)),
  REPOSITORY_SIGNING_KEY: pem(signing), // a plain Worker secret is accepted too
};

const good: JWTPayload = {
  repository: REPO,
  repository_id: "4242",
  environment: "release",
  ref: REF,
  ref_type: "tag",
  sha: "a".repeat(40),
  job_workflow_ref: `${REPO}/.github/workflows/release.yml@${REF}`,
  runner_environment: "github-hosted",
  run_id: "987654",
  run_attempt: "1",
};

interface TokenOpts {
  claims?: JWTPayload;
  drop?: string[];
  key?: CryptoKey;
  kid?: string;
  iss?: string;
  aud?: string;
  iat?: number;
  exp?: number;
}
async function token(o: TokenOpts = {}): Promise<string> {
  const claims: JWTPayload = { ...good, ...o.claims };
  for (const d of o.drop ?? []) delete claims[d];
  const now = Math.floor(Date.now() / 1000);
  return new SignJWT(claims)
    .setProtectedHeader({ alg: "RS256", kid: o.kid ?? "gh-1" })
    .setIssuer(o.iss ?? ISSUER)
    .setAudience(o.aud ?? AUD)
    .setIssuedAt(o.iat ?? now)
    .setNotBefore(o.iat ?? now)
    .setExpirationTime(o.exp ?? now + 300)
    .sign(o.key ?? issuerKeys.privateKey);
}

const enc = (o: object) => Buffer.from(JSON.stringify(o)).toString("base64url");

const digestInfo = (msg: string, alg: "sha256" | "sha384" | "sha512" | "sha1" = "sha256") => {
  const prefix = {
    sha1: "3021300906052b0e03021a05000414",
    sha256: "3031300d060960864801650304020105000420",
    sha384: "3041300d060960864801650304020205000430",
    sha512: "3051300d060960864801650304020305000440",
  }[alg];
  return Buffer.concat([Buffer.from(prefix, "hex"), createHash(alg).update(msg).digest()]);
};

async function call(opts: { auth?: string | null; body?: unknown; env?: Env; path?: string; method?: string }) {
  const lines: Record<string, unknown>[] = [];
  const headers: Record<string, string> = { "cf-connecting-ip": "192.0.2.7" };
  if (opts.auth !== null) headers.authorization = opts.auth ?? `Bearer ${await token()}`;
  const req = new Request(`https://signer.example.test${opts.path ?? "/v1/sign"}`, {
    method: opts.method ?? "POST",
    headers,
    body: (opts.method ?? "POST") === "POST" ? JSON.stringify(opts.body ?? { key: "repository-signing", input: digestInfo("x").toString("base64") }) : undefined,
  });
  const res = await handle(req, opts.env ?? env, { jwks, log: (l) => lines.push(l) });
  return { status: res.status, body: (await res.json()) as Record<string, string>, lines };
}

describe("refused tokens", () => {
  const cases: [string, () => Promise<string>, string][] = [
    ["forged: signed by another key under GitHub's key id", () => token({ key: forgerKeys.privateKey }), "bad-signature"],
    ["forged: an unknown key id", () => token({ key: forgerKeys.privateKey, kid: "other" }), "unknown-signing-key"],
    ["expired", () => token({ iat: Math.floor(Date.now() / 1000) - 900, exp: Math.floor(Date.now() / 1000) - 600 }), "token-expired"],
    ["issued too long ago (over an hour)", () => token({ iat: Math.floor(Date.now() / 1000) - 7200, exp: Math.floor(Date.now() / 1000) + 300 }), "token-expired"],
    ["wrong repository id", () => token({ claims: { repository_id: "4243" } }), "wrong-repository"],
    ["no repository id", () => token({ drop: ["repository_id"] }), "missing-repository_id"],
    ["wrong ref: a branch", () => token({ claims: { ref: "refs/heads/main", job_workflow_ref: `${REPO}/.github/workflows/release.yml@refs/heads/main` } }), "wrong-ref"],
    ["wrong ref: a tag not starting v", () => token({ claims: { ref: "refs/tags/x1", job_workflow_ref: `${REPO}/.github/workflows/release.yml@refs/tags/x1` } }), "wrong-ref"],
    ["wrong environment", () => token({ claims: { environment: "tag" } }), "wrong-environment"],
    ["no environment", () => token({ drop: ["environment"] }), "wrong-environment"],
    ["wrong audience", () => token({ aud: "https://elsewhere.example" }), "bad-claim-aud"],
    ["wrong issuer", () => token({ iss: "https://token.actions.githubusercontent.com.evil.example" }), "bad-claim-iss"],
    ["another workflow file", () => token({ claims: { job_workflow_ref: `${REPO}/.github/workflows/other.yml@${REF}` } }), "wrong-workflow"],
    ["release.yml from another ref", () => token({ claims: { job_workflow_ref: `${REPO}/.github/workflows/release.yml@refs/heads/main` } }), "wrong-workflow"],
    ["a reusable workflow in another repository", () => token({ claims: { job_workflow_ref: `evil/repo/.github/workflows/release.yml@${REF}` } }), "wrong-workflow"],
    ["a self-hosted runner", () => token({ claims: { runner_environment: "self-hosted" } }), "not-github-hosted"],
  ];
  for (const [name, make, reason] of cases) {
    test(name, async () => {
      reads = 0;
      const r = await call({ auth: `Bearer ${await make()}` });
      expect(r.status).toBe(401);
      expect(r.body).toEqual({ error: "refused" });
      expect(r.lines[0]).toMatchObject({ result: "refused", reason });
      expect(reads).toBe(0); // no key was read for a refused caller
    });
  }

  test("alg none", async () => {
    const now = Math.floor(Date.now() / 1000);
    const t = `${enc({ alg: "none", typ: "JWT" })}.${enc({ ...good, iss: ISSUER, aud: AUD, iat: now, nbf: now, exp: now + 300 })}.`;
    const r = await call({ auth: `Bearer ${t}` });
    expect(r.status).toBe(401);
    expect(r.lines[0].result).toBe("refused");
  });

  test("HS256 with the public key as the secret", async () => {
    const now = Math.floor(Date.now() / 1000);
    const body = `${enc({ alg: "HS256", kid: "gh-1" })}.${enc({ ...good, iss: ISSUER, aud: AUD, iat: now, nbf: now, exp: now + 300 })}`;
    const der = Buffer.from(await crypto.subtle.exportKey("spki", issuerKeys.publicKey));
    const spki = createPublicKey({ key: der, format: "der", type: "spki" }).export({ type: "spki", format: "pem" });
    const mac = createHmac("sha256", spki).update(body).digest("base64url");
    const r = await call({ auth: `Bearer ${body}.${mac}` });
    expect(r.status).toBe(401);
  });

  test("no token, a malformed header, a basic credential", async () => {
    for (const auth of [null, "Bearer", "Bearer not-a-jwt", "Basic dXNlcjpwYXNz", `bearer ${await token()}`]) {
      const r = await call({ auth });
      expect(r.status).toBe(401);
    }
  });
});

describe("the signature", () => {
  test("a good token gets a PKCS#1 v1.5 signature of the DigestInfo, verifiable with the public key", async () => {
    for (const alg of ["sha256", "sha384", "sha512"] as const) {
      const input = digestInfo("release index", alg);
      const r = await call({ body: { key: "repository-signing", input: input.toString("base64") } });
      expect(r.status).toBe(200);
      const sig = Buffer.from(r.body.signature, "base64");
      expect(verify(alg, Buffer.from("release index"), signing.publicKey, sig)).toBe(true);
      expect(publicDecrypt({ key: signing.publicKey, padding: constants.RSA_PKCS1_PADDING }, sig).equals(input)).toBe(true);
      expect(r.lines[0]).toMatchObject({ result: "signed", key: "repository-signing", run_id: "987654", ref: REF, digest: alg });
    }
  });

  test("each key signs with its own private key (the Secrets Store binding)", async () => {
    reads = 0;
    const r = await call({ body: { key: "mac-codesign", input: digestInfo("bundle").toString("base64") } });
    expect(r.status).toBe(200);
    expect(verify("sha256", Buffer.from("bundle"), codesign.publicKey, Buffer.from(r.body.signature, "base64"))).toBe(true);
    expect(reads).toBe(1);
  });

  test("the log line carries neither the token, the input nor the signature", async () => {
    const t = await token();
    const input = digestInfo("secret context").toString("base64");
    const r = await call({ auth: `Bearer ${t}`, body: { key: "repository-signing", input } });
    const text = JSON.stringify(r.lines);
    expect(text).not.toContain(t.split(".")[2]);
    expect(text).not.toContain(input);
    expect(text).not.toContain(r.body.signature);
  });

  test("anything but a SHA-2 DigestInfo, an unknown key or a bad body is refused", async () => {
    const bad: unknown[] = [
      { key: "repository-signing", input: digestInfo("x", "sha1").toString("base64") },
      { key: "repository-signing", input: createHash("sha256").update("x").digest("base64") },
      { key: "repository-signing", input: Buffer.alloc(300, 1).toString("base64") },
      { key: "repository-signing", input: "!!!" },
      { key: "repository-signing" },
      { key: "someone-elses", input: digestInfo("x").toString("base64") },
    ];
    for (const body of bad) expect((await call({ body })).status).toBe(400);
  });

  test("DigestInfo recognition", () => {
    expect(digestInfoAlgorithm(digestInfo("x"))).toBe("sha256");
    expect(digestInfoAlgorithm(digestInfo("x", "sha1"))).toBeNull();
    expect(digestInfoAlgorithm(digestInfo("x").subarray(1))).toBeNull();
  });
});

describe("rate limits, configuration, public routes", () => {
  test("over the per-run rate: 429, after the token passed", async () => {
    const seen: string[] = [];
    const limited: Env = {
      ...env,
      SIGN_LIMIT: {
        limit: async ({ key }) => {
          seen.push(key);
          return { success: false };
        },
      },
    };
    const r = await call({ env: limited });
    expect(r.status).toBe(429);
    expect(seen).toEqual(["run:4242:987654"]);
  });

  test("GitHub's keys unreachable: 503 (retryable), not a refusal", async () => {
    const lines: Record<string, unknown>[] = [];
    const req = new Request("https://signer.example.test/v1/sign", {
      method: "POST",
      headers: { authorization: `Bearer ${await token()}` },
      body: JSON.stringify({ key: "repository-signing", input: digestInfo("x").toString("base64") }),
    });
    const down = async () => {
      throw new TypeError("fetch failed");
    };
    const res = await handle(req, env, { jwks: down, log: (l) => lines.push(l) });
    expect(res.status).toBe(503);
    expect(lines[0]).toMatchObject({ result: "error" });
  });

  test("over the per-address rate: 429, before the token is read", async () => {
    const limited: Env = { ...env, REQUEST_LIMIT: { limit: async () => ({ success: false }) } };
    const r = await call({ env: limited, auth: "Bearer x.y.z" });
    expect(r.status).toBe(429);
    expect(r.lines[0].reason).toBe("rate-limit-address");
  });

  test("a misconfigured Worker refuses everything (503)", async () => {
    for (const broken of [{ REPOSITORY_ID: "" }, { AUDIENCE: "" }, { ENVIRONMENT: "" }, { OIDC_ISSUER: "https://evil.example" }, { REF_PREFIX: "v" }]) {
      expect((await call({ env: { ...env, ...broken } })).status).toBe(503);
    }
  });

  test("the policy accepts GitHub's issuer or a loopback test issuer, nothing else", () => {
    const base = { AUDIENCE: "a", REPOSITORY_ID: "1", ENVIRONMENT: "release", REF_PREFIX: "refs/tags/v", WORKFLOW: ".github/workflows/release.yml" };
    expect(policyFromVars(base).issuer).toBe(ISSUER);
    expect(policyFromVars({ ...base, OIDC_ISSUER: "http://127.0.0.1:4000" }).issuer).toBe("http://127.0.0.1:4000");
    for (const bad of ["http://192.0.2.1:4000", "http://127.0.0.1.evil.example", "https://localhost.evil.example", "http://localhost:80/x"]) {
      expect(() => policyFromVars({ ...base, OIDC_ISSUER: bad })).toThrow(PolicyError);
    }
  });

  test("GET /v1/keys/<name> gives the public half; GET /v1/policy the policy", async () => {
    const k = await call({ method: "GET", path: "/v1/keys/repository-signing", auth: null });
    expect(k.status).toBe(200);
    const der = signing.publicKey.export({ type: "spki", format: "der" });
    expect(k.body.spki).toBe(der.toString("base64"));
    expect(k.body.sha256).toBe(createHash("sha256").update(der).digest("hex"));
    expect((await call({ method: "GET", path: "/v1/keys/nope", auth: null })).status).toBe(404);
    const p = await call({ method: "GET", path: "/v1/policy", auth: null });
    expect(p.body).toMatchObject({ issuer: ISSUER, audience: AUD, repositoryId: "4242", environment: "release" });
    expect((await call({ method: "GET", path: "/v1/sign", auth: null })).status).toBe(405);
  });
});

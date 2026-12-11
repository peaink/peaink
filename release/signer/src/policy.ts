/**
 * policy.ts: who may have a signature. Only the release workflow's own GitHub OIDC token passes: GitHub's issuer, this
 * Worker's audience, the configured repository id, the configured environment, a ref under the configured prefix, the
 * job running release.yml at that same ref, and a GitHub-hosted runner. Everything else is refused with a reason that
 * goes to the log and nowhere else (the caller learns only "refused").
 *
 * The token's signature, expiry and not-before are checked by jose (a maintained JOSE library) against the issuer's
 * JWKS; the claims after that are checked here, each exactly.
 */

import { errors, jwtVerify, type JWTPayload, type JWTVerifyGetKey } from "jose";

export const GITHUB_ISSUER = "https://token.actions.githubusercontent.com";

/** The release's policy, from the Worker's configuration (wrangler.jsonc vars, rendered by config.ts). */
export interface Policy {
  issuer: string;
  audience: string;
  repositoryId: string;
  environment: string;
  refPrefix: string;
  workflow: string;
}

export interface PolicyVars {
  OIDC_ISSUER?: string;
  AUDIENCE?: string;
  REPOSITORY_ID?: string;
  ENVIRONMENT?: string;
  REF_PREFIX?: string;
  WORKFLOW?: string;
}

/** A configuration fault: the Worker refuses every request until it is fixed (fail closed). */
export class PolicyError extends Error {}

/** The caller was refused; `reason` is for the log only. */
export class Refused extends Error {
  constructor(readonly reason: string) {
    super(reason);
  }
}

/**
 * GitHub's issuer, or (local tests and the dry run's own rehearsal only) an http issuer on the loopback interface. A
 * deployed Worker cannot reach a loopback address, so that exception can never admit anyone in production.
 */
export function issuerAllowed(iss: string): boolean {
  if (iss === GITHUB_ISSUER) return true;
  return /^http:\/\/(127\.0\.0\.1|localhost)(:\d{1,5})?$/.test(iss);
}

export function policyFromVars(v: PolicyVars): Policy {
  const p: Policy = {
    issuer: v.OIDC_ISSUER ?? GITHUB_ISSUER,
    audience: v.AUDIENCE ?? "",
    repositoryId: v.REPOSITORY_ID ?? "",
    environment: v.ENVIRONMENT ?? "",
    refPrefix: v.REF_PREFIX ?? "",
    workflow: v.WORKFLOW ?? "",
  };
  if (!issuerAllowed(p.issuer)) throw new PolicyError(`OIDC_ISSUER ${p.issuer} is neither GitHub's nor a loopback test issuer`);
  if (!p.audience) throw new PolicyError("AUDIENCE is not set");
  if (!/^[0-9]+$/.test(p.repositoryId)) throw new PolicyError("REPOSITORY_ID is not a numeric repository id");
  if (!p.environment) throw new PolicyError("ENVIRONMENT is not set");
  if (!/^refs\/(tags|heads)\/./.test(p.refPrefix)) throw new PolicyError("REF_PREFIX must start refs/tags/ or refs/heads/ and name more");
  if (!/^\.github\/workflows\/[\w.-]+\.ya?ml$/.test(p.workflow)) throw new PolicyError("WORKFLOW must be .github/workflows/<file>.yml");
  return p;
}

/** What a passing token tells the log. */
export interface Caller {
  repository: string;
  runId: string;
  runAttempt: string;
  ref: string;
  sha: string;
}

function str(payload: JWTPayload, name: string): string {
  const v = payload[name];
  if (typeof v !== "string" || v === "") throw new Refused(`missing-${name}`);
  return v;
}

/** The issuer's keys could not be fetched (a timeout, a network or HTTP error): retryable, never the caller's fault. */
export class IssuerUnavailable extends Error {}

/** jose's error, as one short reason for the log. */
function joseReason(e: unknown): string {
  if (e instanceof errors.JWTExpired) return "token-expired";
  if (e instanceof errors.JWTClaimValidationFailed) return `bad-claim-${e.claim}`;
  if (e instanceof errors.JWSSignatureVerificationFailed) return "bad-signature";
  if (e instanceof errors.JWKSNoMatchingKey) return "unknown-signing-key";
  if (e instanceof errors.JOSEAlgNotAllowed) return "algorithm-not-allowed";
  if (e instanceof errors.JWTInvalid || e instanceof errors.JWSInvalid) return "malformed-token";
  if (e instanceof errors.JOSEError) return `jose-${e.code}`;
  return `jose-${(e as Error).name}`;
}

/**
 * Verify the bearer token against `keys` (the issuer's JWKS) and the policy; returns the caller or throws Refused.
 * `currentDate` is for tests.
 */
export async function verifyCaller(token: string, policy: Policy, keys: JWTVerifyGetKey, currentDate?: Date): Promise<Caller> {
  let payload: JWTPayload;
  try {
    ({ payload } = await jwtVerify(token, keys, {
      issuer: policy.issuer,
      audience: policy.audience,
      algorithms: ["RS256"],
      requiredClaims: ["iat", "exp", "nbf"],
      maxTokenAge: "1h",
      clockTolerance: 30,
      currentDate,
    }));
  } catch (e) {
    // A JWKS that cannot be fetched is not a refusal: the caller may retry (the PKCS#11 module retries a 503).
    if (e instanceof errors.JWKSTimeout || !(e instanceof errors.JOSEError)) throw new IssuerUnavailable(e instanceof Error ? e.message : String(e));
    throw new Refused(joseReason(e));
  }
  if (str(payload, "repository_id") !== policy.repositoryId) throw new Refused("wrong-repository");
  if (payload.environment !== policy.environment) throw new Refused("wrong-environment");
  const ref = str(payload, "ref");
  if (!ref.startsWith(policy.refPrefix)) throw new Refused("wrong-ref");
  const repository = str(payload, "repository");
  if (!/^[\w.-]+\/[\w.-]+$/.test(repository)) throw new Refused("malformed-repository");
  // The job itself must be running the release workflow, from the same ref (a reusable workflow called from elsewhere,
  // or release.yml from another branch, is refused).
  if (str(payload, "job_workflow_ref") !== `${repository}/${policy.workflow}@${ref}`) throw new Refused("wrong-workflow");
  if (payload.runner_environment !== "github-hosted") throw new Refused("not-github-hosted");
  return {
    repository,
    runId: str(payload, "run_id"),
    runAttempt: typeof payload.run_attempt === "string" ? payload.run_attempt : "",
    ref,
    sha: typeof payload.sha === "string" ? payload.sha : "",
  };
}

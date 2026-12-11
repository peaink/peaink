/**
 * digest.ts: the one operation the signer performs. The input must be a PKCS#1 v1.5 DigestInfo (RFC 8017 § 9.2) for
 * SHA-256, SHA-384 or SHA-512, exactly what CKM_RSA_PKCS callers (rcodesign, gnupg-pkcs11-scd) hand a token; it is
 * padded (EMSA-PKCS1-v1_5, block type 1) and raised to the private exponent by node:crypto's privateEncrypt.
 *
 * WebCrypto cannot do this: RSASSA-PKCS1-v1_5 there always hashes its input, so it can only sign a message, never a
 * DigestInfo someone else hashed. SHA-1 and any other prefix are refused, so the Worker is not a general RSA oracle.
 */

import { constants, createPrivateKey, createPublicKey, privateEncrypt, type KeyObject } from "node:crypto";

/** The DER prefix of each accepted DigestInfo, followed by the digest itself (RFC 8017 § 9.2, note 1). */
const PREFIXES = {
  sha256: { prefix: "3031300d060960864801650304020105000420", length: 32 },
  sha384: { prefix: "3041300d060960864801650304020205000430", length: 48 },
  sha512: { prefix: "3051300d060960864801650304020305000440", length: 64 },
} as const;

export type DigestName = keyof typeof PREFIXES;

const hex = (b: Uint8Array) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");

/** Which digest `input` carries, or null when it is not an accepted DigestInfo. */
export function digestInfoAlgorithm(input: Uint8Array): DigestName | null {
  for (const [name, { prefix, length }] of Object.entries(PREFIXES) as [DigestName, (typeof PREFIXES)[DigestName]][]) {
    const p = prefix.length / 2;
    if (input.length === p + length && hex(input.subarray(0, p)) === prefix) return name;
  }
  return null;
}

/** The private key from its PEM (PKCS#8 or PKCS#1); only RSA keys are accepted. */
export function loadKey(pem: string): KeyObject {
  const key = createPrivateKey(pem);
  if (key.asymmetricKeyType !== "rsa") throw new Error(`the key is ${key.asymmetricKeyType}, not rsa`);
  return key;
}

/** The PKCS#1 v1.5 signature of a DigestInfo. */
export function signDigestInfo(key: KeyObject, digestInfo: Uint8Array): Uint8Array {
  return new Uint8Array(privateEncrypt({ key, padding: constants.RSA_PKCS1_PADDING }, digestInfo));
}

/** The key's public half as SubjectPublicKeyInfo DER (what `check` compares with the committed certificate). */
export function publicKeyDer(key: KeyObject): Uint8Array {
  return new Uint8Array(createPublicKey(key).export({ type: "spki", format: "der" }));
}

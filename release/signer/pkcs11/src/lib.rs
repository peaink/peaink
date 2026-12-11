//! release-signer-pkcs11: a PKCS#11 module whose two RSA keys live behind the release signer Worker
//! (release/signer/README.md). rcodesign (the Mac bundle) and gnupg-pkcs11-scd (the apt and rpm repository) load it
//! like any token; each C_Sign becomes one POST of the PKCS#1 DigestInfo to the Worker, authenticated with the job's
//! GitHub OIDC token, and the signature it returns.
//!
//! Configuration, from the environment of the process that loads the module:
//!
//! - `RELEASE_SIGNER_URL`       the Worker's base URL (`https://…`, or `http://127.0.0.1:…` for a local signer)
//! - `RELEASE_SIGNER_AUDIENCE`  the audience the Worker requires in the token
//! - `RELEASE_SIGNER_CERTS`     `label=cert.pem,label=cert.pem`: each key's certificate (the token shows a private
//!   key, its public key and this certificate under the label, one CKA_ID for the three, as gnupg-pkcs11-scd needs)
//! - `ACTIONS_ID_TOKEN_REQUEST_URL`, `ACTIONS_ID_TOKEN_REQUEST_TOKEN`  set by GitHub Actions in a job with
//!   `id-token: write`; the module asks for a fresh token for every signature (`&audience=<RELEASE_SIGNER_AUDIENCE>`)
//!
//! The token is labelled `release`. Mechanisms: CKM_RSA_PKCS with a DigestInfo (what rcodesign and gnupg-pkcs11-scd
//! use), and CKM_SHA256/384/512_RSA_PKCS, hashed here into a DigestInfo. Nothing else: no SHA-1, PSS, raw RSA, key
//! generation, decryption or verification. Errors go to standard error as one line each; the module never prints a
//! token or a signature.

use std::{
    sync::{Arc, Mutex, Once},
    thread::sleep,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use native_pkcs11_traits::{
    Backend, Certificate, KeyAlgorithm, KeySearchOptions, PrivateKey, PublicKey, Result, SignatureAlgorithm,
    register_backend,
};
use sha2::{Digest, Sha256, Sha384, Sha512};
use x509_cert::der::{DecodePem, Encode};

/// The token's label (CKA_LABEL of the token, what `--pkcs11-token-label` names).
pub const TOKEN_LABEL: &str = "release";

const SHA256_PREFIX: &[u8] = &[0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20];
const SHA384_PREFIX: &[u8] = &[0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00, 0x04, 0x30];
const SHA512_PREFIX: &[u8] = &[0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0x04, 0x40];

fn err(msg: impl Into<String>) -> Box<dyn std::error::Error> {
    let msg = msg.into();
    eprintln!("release-signer-pkcs11: {msg}");
    msg.into()
}

/// The DigestInfo the Worker signs, for one PKCS#11 signature request.
pub fn digest_info(algorithm: &SignatureAlgorithm, data: &[u8]) -> Result<Vec<u8>> {
    let with = |prefix: &[u8], digest: &[u8]| [prefix, digest].concat();
    match algorithm {
        SignatureAlgorithm::RsaPkcs1v15Raw => Ok(data.to_vec()),
        SignatureAlgorithm::RsaPkcs1v15Sha256 => Ok(with(SHA256_PREFIX, &Sha256::digest(data))),
        SignatureAlgorithm::RsaPkcs1v15Sha384 => Ok(with(SHA384_PREFIX, &Sha384::digest(data))),
        SignatureAlgorithm::RsaPkcs1v15Sha512 => Ok(with(SHA512_PREFIX, &Sha512::digest(data))),
        other => Err(err(format!("{other:?} is not supported: the signer makes PKCS#1 v1.5 signatures of SHA-2 digests only"))),
    }
}

/// How the module reaches the Worker.
#[derive(Debug)]
pub struct Client {
    url: String,
    audience: String,
    agent: ureq::Agent,
}

#[derive(serde::Deserialize)]
struct TokenResponse {
    value: String,
}
#[derive(serde::Deserialize)]
struct SignResponse {
    signature: String,
}

impl Client {
    pub fn new(url: &str, audience: &str) -> Result<Self> {
        let url = url.trim_end_matches('/').to_string();
        let loopback = url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:");
        if !url.starts_with("https://") && !loopback {
            return Err(err(format!("RELEASE_SIGNER_URL must be https:// (or http:// on the loopback interface), not {url}")));
        }
        if audience.is_empty() {
            return Err(err("RELEASE_SIGNER_AUDIENCE is not set"));
        }
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        Ok(Self { url, audience: audience.to_string(), agent })
    }

    /// A fresh GitHub OIDC token for the Worker's audience (GitHub's documented request: the job's request URL plus
    /// `&audience=`, with its request token as the bearer).
    fn oidc_token(&self) -> Result<String> {
        let (Ok(req_url), Ok(req_token)) = (std::env::var("ACTIONS_ID_TOKEN_REQUEST_URL"), std::env::var("ACTIONS_ID_TOKEN_REQUEST_TOKEN")) else {
            return Err(err("ACTIONS_ID_TOKEN_REQUEST_URL/TOKEN are not set: the job needs `permissions: id-token: write`"));
        };
        let sep = if req_url.contains('?') { '&' } else { '?' };
        let url = format!("{req_url}{sep}audience={}", encode_query(&self.audience));
        let mut res = self.agent.get(&url).header("Authorization", &format!("bearer {req_token}")).call()?;
        let status = res.status().as_u16();
        let body = res.body_mut().read_to_string()?;
        if status != 200 {
            return Err(err(format!("the OIDC token request answered HTTP {status}")));
        }
        Ok(serde_json::from_str::<TokenResponse>(&body)?.value)
    }

    /// One signature: POST /v1/sign. Retried (three tries, 2 s and 4 s apart) only for a transport error, 429 or a
    /// 5xx; a refusal (401) or a bad request (400) fails at once.
    pub fn sign(&self, key: &str, digest_info: &[u8]) -> Result<Vec<u8>> {
        let body = serde_json::json!({ "key": key, "input": B64.encode(digest_info) }).to_string();
        let mut last = String::new();
        for attempt in 0..3 {
            if attempt > 0 {
                sleep(Duration::from_secs(2 << (attempt - 1)));
            }
            let token = self.oidc_token()?;
            let res = self
                .agent
                .post(&format!("{}/v1/sign", self.url))
                .header("Authorization", &format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .send(&body);
            let mut res = match res {
                Ok(r) => r,
                Err(e) => {
                    last = format!("the signer could not be reached: {e}");
                    eprintln!("release-signer-pkcs11: {last} (try {})", attempt + 1);
                    continue;
                }
            };
            let status = res.status().as_u16();
            let text = res.body_mut().read_to_string().unwrap_or_default();
            match status {
                200 => {
                    let sig = B64.decode(serde_json::from_str::<SignResponse>(&text)?.signature)?;
                    // One line per signature in the job's own log (kept 90 days, beside the Worker's own log).
                    eprintln!("release-signer-pkcs11: {key} signed a {}-byte DigestInfo", digest_info.len());
                    return Ok(sig);
                }
                429 | 500..=599 => {
                    last = format!("the signer answered HTTP {status}: {text}");
                    eprintln!("release-signer-pkcs11: {last} (try {})", attempt + 1);
                }
                _ => return Err(err(format!("the signer refused {key}: HTTP {status}: {text}"))),
            }
        }
        Err(err(last))
    }
}

/// Percent-encode a query value (RFC 3986 unreserved characters pass).
fn encode_query(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// One key the Worker holds, as the token shows it.
#[derive(Debug)]
pub struct RemoteKey {
    label: String,
    id: Vec<u8>,
    cert_der: Vec<u8>,
    /// PKCS#1 RSAPublicKey DER (what native-pkcs11 reads CKA_MODULUS and CKA_PUBLIC_EXPONENT from).
    public_der: Vec<u8>,
    client: Arc<Client>,
    /// The last DigestInfo and its signature: native-pkcs11 signs again when a caller first asks for the length
    /// (C_Sign with no buffer), and PKCS#1 v1.5 is deterministic, so the second call reuses the first answer.
    last: Mutex<Option<(Vec<u8>, Vec<u8>)>>,
}

impl RemoteKey {
    pub fn from_pem(label: &str, pem: &[u8], client: Arc<Client>) -> Result<Self> {
        let cert = x509_cert::Certificate::from_pem(pem).map_err(|e| err(format!("{label}: not a PEM certificate: {e}")))?;
        let spki = cert.tbs_certificate().subject_public_key_info();
        if spki.algorithm.oid != x509_cert::der::oid::db::rfc5912::RSA_ENCRYPTION {
            return Err(err(format!("{label}: the certificate's key is not RSA")));
        }
        let public_der = spki.subject_public_key.raw_bytes().to_vec();
        let id = Sha256::digest(spki.to_der()?)[..16].to_vec();
        Ok(Self { label: label.into(), id, cert_der: cert.to_der()?, public_der, client, last: Mutex::new(None) })
    }

    fn public(&self) -> RemotePublicKey {
        RemotePublicKey { label: self.label.clone(), id: self.id.clone(), der: self.public_der.clone() }
    }
}

impl PrivateKey for RemoteKey {
    fn id(&self) -> Vec<u8> {
        self.id.clone()
    }
    fn label(&self) -> String {
        self.label.clone()
    }
    fn sign(&self, algorithm: &SignatureAlgorithm, data: &[u8]) -> Result<Vec<u8>> {
        let input = digest_info(algorithm, data)?;
        let mut last = self.last.lock().map_err(|_| err("lock poisoned"))?;
        if let Some((prev, sig)) = last.as_ref()
            && *prev == input
        {
            return Ok(sig.clone());
        }
        let sig = self.client.sign(&self.label, &input)?;
        *last = Some((input, sig.clone()));
        Ok(sig)
    }
    fn delete(&self) {}
    fn algorithm(&self) -> KeyAlgorithm {
        KeyAlgorithm::Rsa
    }
}

#[derive(Debug, Clone)]
pub struct RemotePublicKey {
    label: String,
    id: Vec<u8>,
    der: Vec<u8>,
}

impl PublicKey for RemotePublicKey {
    fn id(&self) -> Vec<u8> {
        self.id.clone()
    }
    fn label(&self) -> String {
        self.label.clone()
    }
    fn to_der(&self) -> Vec<u8> {
        self.der.clone()
    }
    fn verify(&self, _: &SignatureAlgorithm, _: &[u8], _: &[u8]) -> Result<()> {
        Err(err("verification is not offered by this token"))
    }
    fn delete(self: Box<Self>) {}
    fn algorithm(&self) -> KeyAlgorithm {
        KeyAlgorithm::Rsa
    }
}

#[derive(Debug)]
pub struct RemoteCertificate {
    key: Arc<RemoteKey>,
    public: RemotePublicKey,
}

impl Certificate for RemoteCertificate {
    fn id(&self) -> Vec<u8> {
        self.key.id.clone()
    }
    fn label(&self) -> String {
        self.key.label.clone()
    }
    fn to_der(&self) -> Vec<u8> {
        self.key.cert_der.clone()
    }
    fn public_key(&self) -> &dyn PublicKey {
        &self.public
    }
    fn delete(self: Box<Self>) {}
}

/// The backend: the configured keys, or the configuration's fault, reported on every lookup.
pub struct SignerBackend {
    keys: std::result::Result<Vec<Arc<RemoteKey>>, String>,
}

impl SignerBackend {
    pub fn new(keys: Vec<Arc<RemoteKey>>) -> Self {
        Self { keys: Ok(keys) }
    }

    pub fn from_env() -> Self {
        let load = || -> Result<Vec<Arc<RemoteKey>>> {
            let var = |n: &str| std::env::var(n).map_err(|_| err(format!("{n} is not set")));
            let client = Arc::new(Client::new(&var("RELEASE_SIGNER_URL")?, &var("RELEASE_SIGNER_AUDIENCE")?)?);
            let mut keys = Vec::new();
            for pair in var("RELEASE_SIGNER_CERTS")?.split(',').filter(|p| !p.is_empty()) {
                let Some((label, path)) = pair.split_once('=') else {
                    return Err(err(format!("RELEASE_SIGNER_CERTS: '{pair}' is not label=path")));
                };
                let pem = std::fs::read(path).map_err(|e| err(format!("{path}: {e}")))?;
                keys.push(Arc::new(RemoteKey::from_pem(label, &pem, client.clone())?));
            }
            if keys.is_empty() {
                return Err(err("RELEASE_SIGNER_CERTS names no key"));
            }
            Ok(keys)
        };
        Self { keys: load().map_err(|e| e.to_string()) }
    }

    fn keys(&self) -> Result<&[Arc<RemoteKey>]> {
        self.keys.as_deref().map_err(|e| e.clone().into())
    }

    fn find(&self, q: &KeySearchOptions) -> Result<Option<Arc<RemoteKey>>> {
        Ok(self
            .keys()?
            .iter()
            .find(|k| match q {
                KeySearchOptions::Id(id) => k.id == *id,
                KeySearchOptions::Label(l) => k.label == *l,
            })
            .cloned())
    }
}

impl Backend for SignerBackend {
    fn name(&self) -> String {
        TOKEN_LABEL.into()
    }
    fn find_all_certificates(&self) -> Result<Vec<Box<dyn Certificate>>> {
        Ok(self
            .keys()?
            .iter()
            .map(|k| Box::new(RemoteCertificate { key: k.clone(), public: k.public() }) as Box<dyn Certificate>)
            .collect())
    }
    fn find_private_key(&self, query: KeySearchOptions) -> Result<Option<Arc<dyn PrivateKey>>> {
        Ok(self.find(&query)?.map(|k| k as Arc<dyn PrivateKey>))
    }
    fn find_public_key(&self, query: KeySearchOptions) -> Result<Option<Box<dyn PublicKey>>> {
        Ok(self.find(&query)?.map(|k| Box::new(k.public()) as Box<dyn PublicKey>))
    }
    fn find_all_private_keys(&self) -> Result<Vec<Arc<dyn PrivateKey>>> {
        Ok(self.keys()?.iter().map(|k| k.clone() as Arc<dyn PrivateKey>).collect())
    }
    fn find_all_public_keys(&self) -> Result<Vec<Arc<dyn PublicKey>>> {
        Ok(self.keys()?.iter().map(|k| Arc::new(k.public()) as Arc<dyn PublicKey>).collect())
    }
    fn generate_key(&self, _: KeyAlgorithm, _: Option<&str>) -> Result<Arc<dyn PrivateKey>> {
        Err(err("this token cannot generate keys"))
    }
}

static REGISTER: Once = Once::new();
/// native-pkcs11's function list with C_Initialize wrapped (`c_initialize`); filled once, before its first use.
static mut FUNCTION_LIST: Option<pkcs11_sys::CK_FUNCTION_LIST> = None;

/// C_Initialize, tolerant of a caller that never finalized. rcodesign opens a fresh cryptoki context for each signature
/// and cryptoki 0.12 never calls C_Finalize, while a Rust module, once loaded, is never unloaded: so the second
/// signature's C_Initialize would be refused with CKR_CRYPTOKI_ALREADY_INITIALIZED (measured 2026-12-02; SoftHSM
/// escaped it only because its library is unloaded between contexts). Finalize and initialize again instead: the
/// module holds no state a finalize would lose.
unsafe extern "C" fn c_initialize(args: pkcs11_sys::CK_VOID_PTR) -> pkcs11_sys::CK_RV {
    // SAFETY: FUNC_LIST is a static native-pkcs11 fills at compile time; it is only read.
    let list = unsafe { std::ptr::addr_of!(native_pkcs11::FUNC_LIST).read() };
    let (Some(init), Some(fini)) = (list.C_Initialize, list.C_Finalize) else {
        return pkcs11_sys::CKR_GENERAL_ERROR;
    };
    // SAFETY: the arguments are passed through as the caller gave them.
    let rv = unsafe { init(args) };
    if rv != pkcs11_sys::CKR_CRYPTOKI_ALREADY_INITIALIZED {
        return rv;
    }
    // SAFETY: C_Finalize takes a reserved pointer that must be null.
    unsafe {
        fini(std::ptr::null_mut());
        init(args)
    }
}

/// The module's entry point (PKCS#11 § 5.2): register the backend once, then hand out native-pkcs11's function list
/// with C_Initialize wrapped.
///
/// # Safety
/// `pp_function_list` must be null or point to writable storage for one pointer, as the PKCS#11 standard requires.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn C_GetFunctionList(pp_function_list: pkcs11_sys::CK_FUNCTION_LIST_PTR_PTR) -> pkcs11_sys::CK_RV {
    if pp_function_list.is_null() {
        return pkcs11_sys::CKR_ARGUMENTS_BAD;
    }
    REGISTER.call_once(|| {
        register_backend(Box::new(SignerBackend::from_env()));
        // SAFETY: written once, inside call_once, before any pointer to it is handed out.
        unsafe {
            let mut list = std::ptr::addr_of!(native_pkcs11::FUNC_LIST).read();
            list.C_Initialize = Some(c_initialize);
            *std::ptr::addr_of_mut!(FUNCTION_LIST) = Some(list);
        }
    });
    // SAFETY: checked non-null above; FUNCTION_LIST was filled by call_once and lives for the whole process.
    unsafe {
        let list = (*std::ptr::addr_of_mut!(FUNCTION_LIST)).as_mut().map_or(std::ptr::null_mut(), |l| l as *mut pkcs11_sys::CK_FUNCTION_LIST);
        if list.is_null() {
            return pkcs11_sys::CKR_GENERAL_ERROR;
        }
        *pp_function_list = list;
    }
    pkcs11_sys::CKR_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_infos() {
        let d = digest_info(&SignatureAlgorithm::RsaPkcs1v15Sha256, b"abc").unwrap();
        assert_eq!(&d[..19], SHA256_PREFIX);
        assert_eq!(&d[19..], Sha256::digest(b"abc").as_slice());
        assert_eq!(digest_info(&SignatureAlgorithm::RsaPkcs1v15Raw, b"xyz").unwrap(), b"xyz");
        assert!(digest_info(&SignatureAlgorithm::RsaPkcs1v15Sha1, b"abc").is_err());
        assert!(digest_info(&SignatureAlgorithm::RsaRaw, b"abc").is_err());
    }

    #[test]
    fn urls() {
        assert!(Client::new("http://192.0.2.1:8787", "a").is_err());
        assert!(Client::new("https://x.example/", "").is_err());
        assert_eq!(Client::new("https://x.example/", "a").unwrap().url, "https://x.example");
        assert_eq!(encode_query("https://a.b/c d"), "https%3A%2F%2Fa.b%2Fc%20d");
    }
}

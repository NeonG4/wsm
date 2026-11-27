//! Web Push, implemented directly on pure-Rust crypto (no OpenSSL):
//! - payload encryption per RFC 8291 (`aes128gcm`, RFC 8188),
//! - sender identification per RFC 8292 (VAPID, an ES256 JWT).
//!
//! The VAPID key pair is created once and kept in the hub database. The watchdog Worker is
//! given the same pair, so the phone accepts pushes from either.

use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::Aes128Gcm;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::{PublicKey, SecretKey};
use sha2::Sha256;
use wsm_protocol::PushNotification;

use crate::store::{PushSubscription, Store};

const KV_PRIVATE: &str = "vapid_private";
const KV_PUBLIC: &str = "vapid_public";
/// How long a push service should keep trying to deliver (1 day).
const TTL_SECS: u32 = 24 * 60 * 60;
const RECORD_SIZE: u32 = 4096;

pub struct Push {
    secret: SecretKey,
    private_b64: String,
    pub public_b64: String,
    /// VAPID "sub" claim: who push services can contact about this sender.
    subject: String,
    http: reqwest::Client,
}

pub enum SendError {
    /// The subscription is dead (phone unsubscribed or app removed); forget it.
    Gone,
    Other(String),
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS random number generator unavailable");
    b
}

fn random_secret() -> SecretKey {
    loop {
        // Nearly every 32-byte value is a valid P-256 scalar; retry the astronomically rare miss.
        if let Ok(key) = SecretKey::from_slice(&random::<32>()) {
            return key;
        }
    }
}

fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Raw base64url VAPID keys `(private, public)`, created on first use.
pub fn vapid_keys(store: &Store) -> anyhow::Result<(String, String)> {
    if let (Some(private), Some(public)) = (store.kv_get(KV_PRIVATE)?, store.kv_get(KV_PUBLIC)?) {
        return Ok((private, public));
    }
    let secret = random_secret();
    let private = b64(secret.to_bytes());
    let public = b64(secret.public_key().to_sec1_bytes());
    store.kv_set(KV_PRIVATE, &private)?;
    store.kv_set(KV_PUBLIC, &public)?;
    tracing::info!("created Web Push (VAPID) keys");
    Ok((private, public))
}

/// RFC 8291 + RFC 8188: encrypt `plaintext` for one subscription (single record).
fn encrypt(ua_public: &[u8], auth_secret: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, String> {
    encrypt_with(ua_public, auth_secret, plaintext, &random_secret(), random::<16>())
}

fn encrypt_with(
    ua_public: &[u8],
    auth_secret: &[u8],
    plaintext: &[u8],
    as_secret: &SecretKey,
    salt: [u8; 16],
) -> Result<Vec<u8>, String> {
    let ua_key = PublicKey::from_sec1_bytes(ua_public).map_err(|_| "bad subscription key".to_string())?;
    let as_public = as_secret.public_key().to_sec1_bytes();
    let shared = p256::ecdh::diffie_hellman(as_secret.to_nonzero_scalar(), ua_key.as_affine());

    // IKM = HKDF(auth_secret, ecdh_secret, "WebPush: info" || 0 || ua_public || as_public)
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(&as_public);
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth_secret), shared.raw_secret_bytes().as_slice())
        .expand(&key_info, &mut ikm)
        .map_err(|e| e.to_string())?;

    let prk = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let mut cek = [0u8; 16];
    let mut nonce = [0u8; 12];
    prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|e| e.to_string())?;
    prk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|e| e.to_string())?;

    // One record: plaintext followed by the 0x02 "last record" delimiter.
    let mut padded = plaintext.to_vec();
    padded.push(0x02);
    let cipher = Aes128Gcm::new_from_slice(&cek).map_err(|e| e.to_string())?;
    let ciphertext = cipher.encrypt(&nonce.into(), padded.as_slice()).map_err(|e| e.to_string())?;

    let mut body = Vec::with_capacity(16 + 4 + 1 + as_public.len() + ciphertext.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(as_public.len() as u8);
    body.extend_from_slice(&as_public);
    body.extend_from_slice(&ciphertext);
    Ok(body)
}

/// RFC 8292 VAPID JWT for a push service origin.
fn vapid_jwt(secret: &SecretKey, audience: &str, subject: &str) -> String {
    let exp = wsm_protocol::now_ms() / 1000 + 12 * 3600;
    let header = b64(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = b64(serde_json::json!({ "aud": audience, "exp": exp, "sub": subject }).to_string());
    let signing_input = format!("{header}.{claims}");
    let signature: Signature = SigningKey::from(secret).sign(signing_input.as_bytes());
    format!("{signing_input}.{}", b64(signature.to_bytes()))
}

/// "https://web.push.apple.com/abc…" → "https://web.push.apple.com"
fn origin(endpoint: &str) -> Option<String> {
    let rest = endpoint.strip_prefix("https://")?;
    let host = rest.split('/').next().filter(|h| !h.is_empty())?;
    Some(format!("https://{host}"))
}

impl Push {
    pub fn new(store: &Store, subject: String) -> anyhow::Result<Self> {
        let (private_b64, public_b64) = vapid_keys(store)?;
        let secret = SecretKey::from_slice(&URL_SAFE_NO_PAD.decode(&private_b64)?)?;
        // rustls needs a crypto provider chosen once per process; ignore "already installed".
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
        Ok(Self { secret, private_b64, public_b64, subject, http })
    }

    /// Private key, for configuring the watchdog Worker.
    pub fn private_key(&self) -> &str {
        &self.private_b64
    }

    pub async fn send(&self, sub: &PushSubscription, note: &PushNotification) -> Result<(), SendError> {
        let audience = origin(&sub.endpoint).ok_or_else(|| SendError::Other("bad push endpoint".into()))?;
        let ua_public = URL_SAFE_NO_PAD.decode(sub.p256dh.trim_end_matches('=')).map_err(|_| SendError::Gone)?;
        let auth = URL_SAFE_NO_PAD.decode(sub.auth.trim_end_matches('=')).map_err(|_| SendError::Gone)?;
        let payload = serde_json::to_vec(note).map_err(|e| SendError::Other(e.to_string()))?;
        let body = encrypt(&ua_public, &auth, &payload).map_err(SendError::Other)?;

        let jwt = vapid_jwt(&self.secret, &audience, &self.subject);
        let response = self
            .http
            .post(&sub.endpoint)
            .header("Authorization", format!("vapid t={jwt}, k={}", self.public_b64))
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", TTL_SECS.to_string())
            .header("Urgency", "high")
            .body(body)
            .send()
            .await
            .map_err(|e| SendError::Other(e.to_string()))?;

        match response.status().as_u16() {
            200..=299 => Ok(()),
            404 | 410 => Err(SendError::Gone),
            code => {
                let text = response.text().await.unwrap_or_default();
                Err(SendError::Other(format!("push service answered {code}: {}", text.trim())))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::VerifyingKey;
    use p256::ecdsa::signature::Verifier;

    #[test]
    fn keys_are_created_once_and_well_formed() {
        let store = Store::open_in_memory().unwrap();
        let (private, public) = vapid_keys(&store).unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(&private).unwrap().len(), 32);
        let public_bytes = URL_SAFE_NO_PAD.decode(&public).unwrap();
        assert_eq!(public_bytes.len(), 65, "uncompressed P-256 point");
        assert_eq!(public_bytes[0], 0x04);
        assert_eq!(vapid_keys(&store).unwrap(), (private, public), "stable across calls");
    }

    /// Decrypt as the browser would (RFC 8291 receiver side) and compare.
    #[test]
    fn encryption_round_trip() {
        let ua_secret = random_secret();
        let ua_public = ua_secret.public_key().to_sec1_bytes();
        let auth = random::<16>();
        let message = br#"{"title":"Thunderbolt is offline","body":"..."}"#;

        let body = encrypt(&ua_public, &auth, message).unwrap();
        let (salt, rest) = body.split_at(16);
        assert_eq!(u32::from_be_bytes(rest[..4].try_into().unwrap()), RECORD_SIZE);
        let idlen = rest[4] as usize;
        let as_public = &rest[5..5 + idlen];
        let ciphertext = &rest[5 + idlen..];

        let as_key = PublicKey::from_sec1_bytes(as_public).unwrap();
        let shared = p256::ecdh::diffie_hellman(ua_secret.to_nonzero_scalar(), as_key.as_affine());
        let mut key_info = b"WebPush: info\0".to_vec();
        key_info.extend_from_slice(&ua_public);
        key_info.extend_from_slice(as_public);
        let mut ikm = [0u8; 32];
        Hkdf::<Sha256>::new(Some(&auth), shared.raw_secret_bytes().as_slice()).expand(&key_info, &mut ikm).unwrap();
        let prk = Hkdf::<Sha256>::new(Some(salt), &ikm);
        let (mut cek, mut nonce) = ([0u8; 16], [0u8; 12]);
        prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).unwrap();
        prk.expand(b"Content-Encoding: nonce\0", &mut nonce).unwrap();
        let plain = Aes128Gcm::new_from_slice(&cek).unwrap().decrypt(&nonce.into(), ciphertext).unwrap();

        assert_eq!(plain.last(), Some(&0x02), "last-record delimiter");
        assert_eq!(&plain[..plain.len() - 1], message);
    }

    /// The worked example from RFC 8291 §5 (fixed keys and salt), byte for byte.
    #[test]
    fn rfc8291_example() {
        let d = |s: &str| URL_SAFE_NO_PAD.decode(s).unwrap();
        let as_secret = SecretKey::from_slice(&d("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let ua_public = d("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        let auth = d("BTBZMqHH6r4Tts7J_aSIgg");
        let salt: [u8; 16] = d("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = encrypt_with(&ua_public, &auth, b"When I grow up, I want to be a watermelon", &as_secret, salt).unwrap();
        assert_eq!(
            b64(body),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }

    #[test]
    fn vapid_jwt_verifies() {
        let secret = random_secret();
        let jwt = vapid_jwt(&secret, "https://web.push.apple.com", "https://example.com");
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://web.push.apple.com");
        let sig = Signature::from_slice(&URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
        VerifyingKey::from(secret.public_key())
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
            .expect("signature verifies");
    }

    #[test]
    fn audience_is_the_push_service_origin() {
        assert_eq!(origin("https://web.push.apple.com/QGx4/abc").as_deref(), Some("https://web.push.apple.com"));
        assert_eq!(origin("http://insecure/x"), None);
    }
}

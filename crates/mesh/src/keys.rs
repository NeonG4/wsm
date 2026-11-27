//! P-256 keys, signatures and signed documents (certificates, tickets, adverts).
//!
//! Signatures are raw `r || s` (64 bytes, base64), the same format WebCrypto produces, so the
//! phone can check or make them later without converting.

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wsm_protocol::mesh::Signed;

/// A private signing key: a workstation's node key, or the mesh key itself.
#[derive(Clone)]
pub struct Key(SigningKey);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Key({})", self.public())
    }
}

impl Key {
    pub fn generate() -> Self {
        loop {
            let mut b = [0u8; 32];
            getrandom::fill(&mut b).expect("system randomness");
            if let Ok(key) = SigningKey::from_slice(&b) {
                return Self(key);
            }
        }
    }

    pub fn from_b64(private_b64: &str) -> Result<Self, String> {
        let bytes = STANDARD.decode(private_b64.trim()).map_err(|_| "the key isn't base64")?;
        SigningKey::from_slice(&bytes).map(Self).map_err(|_| "that isn't a P-256 private key".into())
    }

    pub fn to_b64(&self) -> String {
        STANDARD.encode(self.0.to_bytes())
    }

    /// The public key, base64 SEC1 (uncompressed).
    pub fn public(&self) -> String {
        STANDARD.encode(self.0.verifying_key().to_sec1_bytes())
    }

    pub fn sign(&self, text: &str) -> String {
        let sig: Signature = self.0.sign(text.as_bytes());
        STANDARD.encode(sig.to_bytes())
    }

    /// Sign `value` as JSON.
    pub fn sign_json<T: Serialize>(&self, value: &T) -> Signed {
        let body = serde_json::to_string(value).expect("serializes");
        let sig = self.sign(&body);
        Signed { body, sig }
    }

    /// Read the key from `path`, or make one and save it there (private: owner-only on Unix).
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        if let Ok(text) = std::fs::read_to_string(path) {
            return Self::from_b64(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()));
        }
        let key = Self::generate();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, key.to_b64())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(key)
    }
}

/// Does `sig` (base64 raw) by `public_b64` (base64 SEC1) cover `text`?
pub fn verify(public_b64: &str, text: &str, sig_b64: &str) -> bool {
    let Ok(public) = STANDARD.decode(public_b64.trim()) else { return false };
    let Ok(key) = VerifyingKey::from_sec1_bytes(&public) else { return false };
    let Some(sig) = STANDARD.decode(sig_b64.trim()).ok().and_then(|b| Signature::from_slice(&b).ok()) else {
        return false;
    };
    key.verify(text.as_bytes(), &sig).is_ok()
}

/// Check `signed` against `public_b64` and parse it.
pub fn open<T: DeserializeOwned>(signed: &Signed, public_b64: &str) -> Result<T, String> {
    if !verify(public_b64, &signed.body, &signed.sig) {
        return Err("bad signature".into());
    }
    serde_json::from_str(&signed.body).map_err(|e| format!("unreadable: {e}"))
}

/// A random id or nonce (128 bits, hex).
pub fn random_id() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("system randomness");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_open() {
        let k = Key::generate();
        let s = k.sign_json(&serde_json::json!({"a": 1}));
        assert_eq!(open::<serde_json::Value>(&s, &k.public()).unwrap()["a"], 1);
        let other = Key::generate();
        assert!(open::<serde_json::Value>(&s, &other.public()).is_err());
        let mut tampered = s.clone();
        tampered.body = r#"{"a":2}"#.into();
        assert!(open::<serde_json::Value>(&tampered, &k.public()).is_err());
        assert_eq!(Key::from_b64(&k.to_b64()).unwrap().public(), k.public());
    }

    #[test]
    fn signature_is_raw_64_bytes() {
        let sig = Key::generate().sign("x");
        assert_eq!(STANDARD.decode(sig).unwrap().len(), 64);
    }
}

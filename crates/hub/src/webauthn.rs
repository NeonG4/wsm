//! Passkeys (Face ID / Touch ID) for risky actions, verified by the hub.
//!
//! A phone that opts in registers a passkey (WebAuthn, ES256, no attestation). Afterwards,
//! risky requests from that phone only succeed within a few minutes of a successful Face ID
//! check, so a stolen device token alone isn't enough to open a terminal or shut a PC down.
//!
//! Only what's needed is implemented: `none` attestation, P-256 keys, user verification required.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ciborium::Value;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// How long one Face ID check covers risky actions.
pub const VERIFIED_FOR: Duration = Duration::from_secs(5 * 60);
const CHALLENGE_TTL: Duration = Duration::from_secs(120);

const FLAG_USER_PRESENT: u8 = 0x01;
const FLAG_USER_VERIFIED: u8 = 0x04;
const FLAG_ATTESTED_DATA: u8 = 0x40;

/// Single-use challenges and recent verifications, per device.
#[derive(Default)]
pub struct Sessions {
    challenges: Mutex<HashMap<String, (String, Instant)>>,
    verified: Mutex<HashMap<String, Instant>>,
}

impl Sessions {
    pub fn issue(&self, device_id: &str) -> String {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("OS random number generator unavailable");
        let challenge = URL_SAFE_NO_PAD.encode(bytes);
        let mut map = self.challenges.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (_, at)| at.elapsed() < CHALLENGE_TTL);
        map.insert(challenge.clone(), (device_id.to_string(), Instant::now()));
        challenge
    }

    /// Use up a challenge; it must belong to this device and be fresh.
    fn take(&self, challenge: &str, device_id: &str) -> bool {
        let mut map = self.challenges.lock().unwrap_or_else(|e| e.into_inner());
        matches!(map.remove(challenge), Some((d, at)) if d == device_id && at.elapsed() < CHALLENGE_TTL)
    }

    pub fn mark_verified(&self, device_id: &str) {
        self.verified.lock().unwrap_or_else(|e| e.into_inner()).insert(device_id.to_string(), Instant::now());
    }

    /// Time left on this device's last Face ID check.
    pub fn verified_left(&self, device_id: &str) -> Option<Duration> {
        let map = self.verified.lock().unwrap_or_else(|e| e.into_inner());
        map.get(device_id).and_then(|at| VERIFIED_FOR.checked_sub(at.elapsed()))
    }

    pub fn forget(&self, device_id: &str) {
        self.verified.lock().unwrap_or_else(|e| e.into_inner()).remove(device_id);
    }
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
}

fn b64(s: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).map_err(|_| "bad base64".to_string())
}

/// Check clientDataJSON: right ceremony, an unused challenge for this device, an allowed origin.
/// Returns the RP ID (the origin's host) the authenticator must have signed for.
fn check_client_data(
    sessions: &Sessions,
    device_id: &str,
    client_data_json: &[u8],
    kind: &str,
    allowed_origins: &[String],
) -> Result<String, String> {
    let cd: ClientData = serde_json::from_slice(client_data_json).map_err(|_| "unreadable client data")?;
    if cd.kind != kind {
        return Err("wrong WebAuthn ceremony".into());
    }
    if !allowed_origins.iter().any(|o| o == &cd.origin) {
        return Err(format!("passkeys from {} aren't accepted", cd.origin));
    }
    if !sessions.take(&cd.challenge, device_id) {
        return Err("that Face ID request expired; try again".into());
    }
    let host = cd.origin.split("://").nth(1).unwrap_or("").split([':', '/']).next().unwrap_or("");
    Ok(host.to_string())
}

/// Parsed authenticatorData.
struct AuthData<'a> {
    rp_id_hash: &'a [u8],
    flags: u8,
    sign_count: u32,
    rest: &'a [u8],
}

fn parse_auth_data(data: &[u8]) -> Result<AuthData<'_>, String> {
    if data.len() < 37 {
        return Err("authenticator data too short".into());
    }
    Ok(AuthData {
        rp_id_hash: &data[..32],
        flags: data[32],
        sign_count: u32::from_be_bytes(data[33..37].try_into().expect("4 bytes")),
        rest: &data[37..],
    })
}

fn check_flags_and_rp(auth: &AuthData<'_>, rp_id: &str) -> Result<(), String> {
    if auth.rp_id_hash != Sha256::digest(rp_id.as_bytes()).as_slice() {
        return Err("passkey is for a different site".into());
    }
    if auth.flags & FLAG_USER_PRESENT == 0 || auth.flags & FLAG_USER_VERIFIED == 0 {
        return Err("Face ID (user verification) wasn't performed".into());
    }
    Ok(())
}

fn map_get<'a>(map: &'a [(Value, Value)], key: &Value) -> Option<&'a Value> {
    map.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// COSE_Key (EC2, P-256) → uncompressed SEC1 point.
fn cose_to_sec1(cose: &Value) -> Result<Vec<u8>, String> {
    let Value::Map(map) = cose else { return Err("bad public key".into()) };
    let int = |i: i64| Value::Integer(i.into());
    let is = |k: i64, v: i64| map_get(map, &int(k)) == Some(&int(v));
    if !is(1, 2) || !is(3, -7) || !is(-1, 1) {
        return Err("only P-256 (ES256) passkeys are supported".into());
    }
    let coord = |k: i64| match map_get(map, &int(k)) {
        Some(Value::Bytes(b)) if b.len() == 32 => Ok(b.clone()),
        _ => Err("bad public key coordinates".to_string()),
    };
    let mut sec1 = vec![0x04];
    sec1.extend(coord(-2)?);
    sec1.extend(coord(-3)?);
    VerifyingKey::from_sec1_bytes(&sec1).map_err(|_| "public key isn't on the curve")?;
    Ok(sec1)
}

/// A new passkey: its id and public key.
pub struct Registered {
    pub credential_id: Vec<u8>,
    pub public_key: Vec<u8>,
    pub sign_count: u32,
}

pub fn verify_registration(
    sessions: &Sessions,
    device_id: &str,
    client_data_b64: &str,
    attestation_object_b64: &str,
    allowed_origins: &[String],
) -> Result<Registered, String> {
    let client_data = b64(client_data_b64)?;
    let rp_id = check_client_data(sessions, device_id, &client_data, "webauthn.create", allowed_origins)?;

    let att: Value = ciborium::from_reader(b64(attestation_object_b64)?.as_slice()).map_err(|_| "unreadable attestation")?;
    let Value::Map(att) = att else { return Err("unreadable attestation".into()) };
    let Some(Value::Bytes(auth_bytes)) = map_get(&att, &Value::Text("authData".into())) else {
        return Err("attestation has no authenticator data".into());
    };
    let auth = parse_auth_data(auth_bytes)?;
    check_flags_and_rp(&auth, &rp_id)?;
    if auth.flags & FLAG_ATTESTED_DATA == 0 || auth.rest.len() < 18 {
        return Err("no credential in the attestation".into());
    }
    let id_len = u16::from_be_bytes([auth.rest[16], auth.rest[17]]) as usize;
    let id_end = 18 + id_len;
    if auth.rest.len() < id_end {
        return Err("credential id is truncated".into());
    }
    let credential_id = auth.rest[18..id_end].to_vec();
    let cose: Value = ciborium::from_reader(&auth.rest[id_end..]).map_err(|_| "unreadable public key")?;
    Ok(Registered { credential_id, public_key: cose_to_sec1(&cose)?, sign_count: auth.sign_count })
}

/// What the phone sends back from a Face ID check (all base64url).
pub struct Assertion<'a> {
    pub client_data: &'a str,
    pub authenticator_data: &'a str,
    pub signature: &'a str,
}

/// Check a Face ID assertion. Returns the new signature counter.
pub fn verify_assertion(
    sessions: &Sessions,
    device_id: &str,
    key: &crate::store::Passkey,
    assertion: &Assertion<'_>,
    allowed_origins: &[String],
) -> Result<u32, String> {
    let (public_key, stored_sign_count) = (&key.public_key, key.sign_count);
    let (client_data_b64, authenticator_data_b64, signature_b64) =
        (assertion.client_data, assertion.authenticator_data, assertion.signature);
    let client_data = b64(client_data_b64)?;
    let rp_id = check_client_data(sessions, device_id, &client_data, "webauthn.get", allowed_origins)?;
    let auth_bytes = b64(authenticator_data_b64)?;
    let auth = parse_auth_data(&auth_bytes)?;
    check_flags_and_rp(&auth, &rp_id)?;
    // Apple passkeys report 0 forever; otherwise the counter must move forward (clone detection).
    if auth.sign_count != 0 && auth.sign_count <= stored_sign_count {
        return Err("this passkey's counter went backwards; it may have been copied".into());
    }
    let mut signed = auth_bytes.clone();
    signed.extend_from_slice(&Sha256::digest(&client_data));
    let key = VerifyingKey::from_sec1_bytes(public_key).map_err(|_| "stored key is invalid")?;
    let sig = Signature::from_der(&b64(signature_b64)?).map_err(|_| "unreadable signature")?;
    key.verify(&signed, &sig).map_err(|_| "Face ID signature didn't verify".to_string())?;
    sessions.mark_verified(device_id);
    Ok(auth.sign_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;

    const ORIGIN: &str = "https://workstations.example.dev";

    fn origins() -> Vec<String> {
        vec![ORIGIN.to_string()]
    }

    fn client_data(kind: &str, challenge: &str, origin: &str) -> String {
        URL_SAFE_NO_PAD.encode(format!(r#"{{"type":"{kind}","challenge":"{challenge}","origin":"{origin}"}}"#))
    }

    fn auth_data(flags: u8, count: u32, attested: Option<(&[u8], &SigningKey)>) -> Vec<u8> {
        let mut d = Sha256::digest(b"workstations.example.dev").to_vec();
        d.push(flags);
        d.extend(count.to_be_bytes());
        if let Some((cred_id, key)) = attested {
            d.extend([0u8; 16]); // aaguid
            d.extend((cred_id.len() as u16).to_be_bytes());
            d.extend(cred_id);
            let point = key.verifying_key().to_sec1_bytes();
            let int = |i: i64| Value::Integer(i.into());
            let cose = Value::Map(vec![
                (int(1), int(2)),
                (int(3), int(-7)),
                (int(-1), int(1)),
                (int(-2), Value::Bytes(point[1..33].to_vec())),
                (int(-3), Value::Bytes(point[33..65].to_vec())),
            ]);
            ciborium::into_writer(&cose, &mut d).unwrap();
        }
        d
    }

    fn register(sessions: &Sessions, key: &SigningKey) -> Registered {
        let challenge = sessions.issue("dev1");
        let auth = auth_data(0x45, 0, Some((b"cred-1", key)));
        let att = Value::Map(vec![
            (Value::Text("fmt".into()), Value::Text("none".into())),
            (Value::Text("attStmt".into()), Value::Map(vec![])),
            (Value::Text("authData".into()), Value::Bytes(auth)),
        ]);
        let mut att_bytes = Vec::new();
        ciborium::into_writer(&att, &mut att_bytes).unwrap();
        verify_registration(
            sessions,
            "dev1",
            &client_data("webauthn.create", &challenge, ORIGIN),
            &URL_SAFE_NO_PAD.encode(att_bytes),
            &origins(),
        )
        .unwrap()
    }

    fn assert_with(sessions: &Sessions, key: &SigningKey, reg: &Registered, flags: u8, origin: &str) -> Result<u32, String> {
        let challenge = sessions.issue("dev1");
        let cd = client_data("webauthn.get", &challenge, origin);
        let auth = auth_data(flags, 0, None);
        let mut signed = auth.clone();
        signed.extend_from_slice(&Sha256::digest(URL_SAFE_NO_PAD.decode(&cd).unwrap()));
        let sig: Signature = key.sign(&signed);
        let key = crate::store::Passkey {
            credential_id: reg.credential_id.clone(),
            public_key: reg.public_key.clone(),
            sign_count: reg.sign_count,
        };
        let (auth_b64, sig_b64) = (URL_SAFE_NO_PAD.encode(&auth), URL_SAFE_NO_PAD.encode(sig.to_der().as_bytes()));
        let assertion = Assertion { client_data: &cd, authenticator_data: &auth_b64, signature: &sig_b64 };
        verify_assertion(sessions, "dev1", &key, &assertion, &origins())
    }

    fn key() -> SigningKey {
        let mut b = [7u8; 32];
        b[0] = 1;
        SigningKey::from_slice(&b).unwrap()
    }

    #[test]
    fn register_then_verify() {
        let sessions = Sessions::default();
        let k = key();
        let reg = register(&sessions, &k);
        assert_eq!(reg.credential_id, b"cred-1");
        assert!(sessions.verified_left("dev1").is_none());
        assert_with(&sessions, &k, &reg, 0x05, ORIGIN).unwrap();
        assert!(sessions.verified_left("dev1").is_some());
    }

    #[test]
    fn rejects_missing_face_id_wrong_key_wrong_origin_and_replay() {
        let sessions = Sessions::default();
        let k = key();
        let reg = register(&sessions, &k);
        assert!(assert_with(&sessions, &k, &reg, 0x01, ORIGIN).is_err(), "user presence only, no verification");
        let other = SigningKey::from_slice(&[9u8; 32]).unwrap();
        assert!(assert_with(&sessions, &other, &reg, 0x05, ORIGIN).is_err(), "signed by another key");
        assert!(assert_with(&sessions, &k, &reg, 0x05, "https://evil.example").is_err(), "foreign origin");

        // A challenge works once.
        let challenge = sessions.issue("dev1");
        assert!(sessions.take(&challenge, "dev1"));
        assert!(!sessions.take(&challenge, "dev1"));
        // …and only for the device it was issued to.
        let c2 = sessions.issue("dev1");
        assert!(!sessions.take(&c2, "dev2"));
    }
}

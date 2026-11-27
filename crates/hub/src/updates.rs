//! Agent updates: signed builds kept by the hub, installed by workstations from the phone.
//!
//! `wsm updates publish` (on the hub's computer, with the private key) copies builds into
//! `<data dir>/updates/<version>/` with a manifest of their SHA-256s, signed with ECDSA P-256.
//! Agents check the signature against the public key compiled into them, so the hub only ever
//! hands out what you signed.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::Serialize;
use sha2::{Digest, Sha256};
use wsm_protocol::update::{is_newer, platform_of, valid_version};
use wsm_protocol::{AgentToHub, HubToAgent, Os, UpdateManifest, UpdateStatus, WorkstationView, now_ms};

use crate::api::{ApiError, caller_name, require_device, require_face_id, require_workstation, unexpected};
use crate::state::{AgentAuth, Hub};

pub const MANIFEST: &str = "manifest.json";
pub const SIGNATURE: &str = "manifest.sig";

/// A new signing key: (private key to keep secret, public key to build into agents), base64.
pub fn generate_key() -> (String, String) {
    loop {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("system randomness");
        if let Ok(key) = SigningKey::from_slice(&b) {
            let public = key.verifying_key().to_sec1_bytes();
            return (STANDARD.encode(b), STANDARD.encode(public));
        }
    }
}

/// The public key for a private one (both base64).
pub fn public_key_of(private_b64: &str) -> Result<String, String> {
    let key = signing_key(private_b64)?;
    Ok(STANDARD.encode(key.verifying_key().to_sec1_bytes()))
}

fn signing_key(private_b64: &str) -> Result<SigningKey, String> {
    let bytes = STANDARD.decode(private_b64.trim()).map_err(|_| "that private key isn't base64")?;
    SigningKey::from_slice(&bytes).map_err(|_| "that isn't a P-256 private key".to_string())
}

/// Sign a manifest's exact text. Returns the base64 DER signature.
pub fn sign(private_b64: &str, manifest: &str) -> Result<String, String> {
    let sig: Signature = signing_key(private_b64)?.sign(manifest.as_bytes());
    Ok(STANDARD.encode(sig.to_der().as_bytes()))
}

/// Check a manifest against a public key (base64 SEC1). Returns it parsed.
pub fn verify(public_b64: &str, manifest: &str, signature_b64: &str) -> Result<UpdateManifest, String> {
    let public = STANDARD.decode(public_b64.trim()).map_err(|_| "the update key isn't base64")?;
    let key = VerifyingKey::from_sec1_bytes(&public).map_err(|_| "the update key is invalid")?;
    let sig = STANDARD.decode(signature_b64.trim()).ok().and_then(|b| Signature::from_der(&b).ok()).ok_or("the update's signature is unreadable")?;
    key.verify(manifest.as_bytes(), &sig).map_err(|_| "the update isn't signed with this agent's update key")?;
    let m: UpdateManifest = serde_json::from_str(manifest).map_err(|_| "the update's manifest is unreadable")?;
    if !valid_version(&m.version) {
        return Err("the update's version is invalid".into());
    }
    Ok(m)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// File names in a manifest: plain names, nothing that walks out of the folder.
fn safe_file(name: &str) -> bool {
    !name.is_empty() && name.len() <= 80 && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && !name.starts_with('.')
}

/// `<data dir>/updates`.
pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("updates")
}

/// Copy builds into the update store and sign them. `builds`: (platform, file).
pub fn publish(data_dir: &Path, version: &str, private_b64: &str, builds: &[(String, PathBuf)]) -> anyhow::Result<UpdateManifest> {
    anyhow::ensure!(valid_version(version), "\"{version}\" isn't a version like 0.2.0");
    anyhow::ensure!(!builds.is_empty(), "give at least one build");
    signing_key(private_b64).map_err(anyhow::Error::msg)?;
    let target = dir(data_dir).join(version);
    std::fs::create_dir_all(&target)?;
    let mut files = std::collections::BTreeMap::new();
    for (platform, path) in builds {
        anyhow::ensure!(wsm_protocol::update::PLATFORMS.contains(&platform.as_str()), "unknown platform {platform}");
        let bytes = std::fs::read(path).map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
        let file = format!("wsm-{platform}{}", if platform.starts_with("windows") { ".exe" } else { "" });
        std::fs::write(target.join(&file), &bytes)?;
        files.insert(platform.clone(), wsm_protocol::update::UpdateFile { file, sha256: sha256_hex(&bytes), size: bytes.len() as u64 });
    }
    let manifest = UpdateManifest { version: version.to_string(), files, published_ms: now_ms() };
    let text = serde_json::to_string_pretty(&manifest)?;
    let signature = sign(private_b64, &text).map_err(anyhow::Error::msg)?;
    std::fs::write(target.join(MANIFEST), &text)?;
    std::fs::write(target.join(SIGNATURE), signature)?;
    Ok(manifest)
}

/// The newest published version: (manifest, its exact text, signature).
pub fn latest(data_dir: &Path) -> Option<(UpdateManifest, String, String)> {
    let mut best: Option<(UpdateManifest, String, String)> = None;
    for entry in std::fs::read_dir(dir(data_dir)).ok()?.flatten() {
        let folder = entry.path();
        let (Ok(text), Ok(sig)) = (std::fs::read_to_string(folder.join(MANIFEST)), std::fs::read_to_string(folder.join(SIGNATURE))) else {
            continue;
        };
        let Ok(m) = serde_json::from_str::<UpdateManifest>(&text) else { continue };
        if !valid_version(&m.version) || entry.file_name().to_string_lossy() != m.version {
            continue;
        }
        if best.as_ref().is_none_or(|(b, _, _)| is_newer(&m.version, &b.version)) {
            best = Some((m, text, sig.trim().to_string()));
        }
    }
    best
}

/// A workstation's platform name, from what it reported.
pub fn platform_for(w: &WorkstationView) -> String {
    let os = match w.info.os {
        Os::Windows => "windows",
        Os::Macos => "macos",
        Os::Linux => "linux",
        Os::Other => "other",
    };
    platform_of(os, &w.info.arch)
}

fn status_for(w: &WorkstationView, latest: Option<&UpdateManifest>) -> UpdateStatus {
    let available = latest
        .filter(|m| m.files.contains_key(&platform_for(w)) && is_newer(&m.version, &w.info.agent_version))
        .map(|m| m.version.clone());
    UpdateStatus { workstation_id: w.info.id.clone(), current: w.info.agent_version.clone(), available }
}

#[derive(Serialize)]
pub struct Overview {
    latest: Option<String>,
    workstations: Vec<UpdateStatus>,
}

/// `GET /api/updates`: the newest published version, and who could get it.
pub async fn overview(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Overview>, ApiError> {
    require_device(&hub, &headers)?;
    let latest = hub.config.data_dir.as_deref().and_then(latest);
    let m = latest.as_ref().map(|(m, _, _)| m);
    Ok(Json(Overview {
        latest: m.map(|m| m.version.clone()),
        workstations: hub.snapshot().iter().map(|w| status_for(w, m)).collect(),
    }))
}

/// How long installing may take (download included).
const INSTALL_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Serialize)]
pub struct Installed {
    version: String,
}

/// `POST /api/workstations/{id}/update`: install the newest version there.
pub async fn install(State(hub): State<Arc<Hub>>, UrlPath(id): UrlPath<String>, headers: HeaderMap) -> Result<Json<Installed>, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    let w = require_workstation(&hub, &id)?;
    if !w.capabilities.updates.can_write() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Agent updates are turned off on this workstation"));
    }
    let (m, text, signature) = hub
        .config
        .data_dir
        .as_deref()
        .and_then(latest)
        .ok_or(ApiError::new(StatusCode::NOT_FOUND, "no updates have been published on the hub"))?;
    if status_for(&w, Some(&m)).available.is_none() {
        return Err(ApiError::new(StatusCode::CONFLICT, format!("{} already has the newest version for it", w.info.name)));
    }
    let answer = hub
        .request_with_timeout(&id, |request_id| HubToAgent::InstallUpdate { request_id, manifest: text, signature, requested_by: caller_name(&device) }, INSTALL_WAIT)
        .await?;
    match answer {
        AgentToHub::InstallResult { result: Ok(version), .. } => {
            tracing::info!(workstation = %w.info.name, %version, "agent updated; it restarts now");
            Ok(Json(Installed { version }))
        }
        AgentToHub::InstallResult { result: Err(e), .. } => Err(ApiError::new(StatusCode::CONFLICT, e)),
        other => Err(unexpected(other)),
    }
}

/// `GET /api/agent/updates/{version}/{file}`: a build, for agents (their own token).
pub async fn download(State(hub): State<Arc<Hub>>, UrlPath((version, file)): UrlPath<(String, String)>, headers: HeaderMap) -> Response {
    let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    if hub.authorize_agent(token) == AgentAuth::Refused {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let Some(data_dir) = hub.config.data_dir.as_deref() else { return StatusCode::NOT_FOUND.into_response() };
    if !valid_version(&version) || !safe_file(&file) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match tokio::fs::read(dir(data_dir).join(&version).join(&file)).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/octet-stream")], Body::from(bytes)).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_manifests_verify_and_tampering_doesnt() {
        let (private, public) = generate_key();
        assert_eq!(public_key_of(&private).unwrap(), public);
        let text = r#"{"version":"0.2.0","files":{},"published_ms":1}"#;
        let sig = sign(&private, text).unwrap();
        assert_eq!(verify(&public, text, &sig).unwrap().version, "0.2.0");
        assert!(verify(&public, &text.replace("0.2.0", "9.9.9"), &sig).is_err(), "changed manifest");
        let (_, other) = generate_key();
        assert!(verify(&other, text, &sig).is_err(), "another key");
        assert!(verify(&public, text, "garbage").is_err());
    }

    #[test]
    fn publishing_keeps_the_newest_and_checks_names() {
        let dir = std::env::temp_dir().join(format!("wsm-updates-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let build = dir.join("wsm.exe");
        std::fs::write(&build, b"binary").unwrap();
        let (private, public) = generate_key();
        publish(&dir, "0.2.0", &private, &[("windows-x86_64".into(), build.clone())]).unwrap();
        publish(&dir, "0.10.0", &private, &[("windows-x86_64".into(), build.clone())]).unwrap();
        assert!(publish(&dir, "../x", &private, &[("windows-x86_64".into(), build.clone())]).is_err());
        assert!(publish(&dir, "0.3.0", &private, &[("plan9-mips".into(), build)]).is_err());
        let (m, text, sig) = latest(&dir).unwrap();
        assert_eq!(m.version, "0.10.0");
        let f = &verify(&public, &text, &sig).unwrap().files["windows-x86_64"];
        assert_eq!((f.file.as_str(), f.sha256.as_str(), f.size), ("wsm-windows-x86_64.exe", sha256_hex(b"binary").as_str(), 6));
        assert!(safe_file("wsm-linux-aarch64") && !safe_file("../hub.db") && !safe_file(".hidden"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

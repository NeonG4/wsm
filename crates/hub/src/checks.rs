//! Network checks: the hub keeps an eye on your own services (a NAS, the router, a dev server)
//! with an HTTP request, a TCP connection or a ping, and pushes when one goes down or comes
//! back, the same way it does for workstations.
//!
//! Only the phone app can add checks (not Shortcuts keys or Claude): they make the hub reach
//! into your network.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use wsm_protocol::{PushNotification, now_ms};

use crate::api::{ApiError, require_device, require_phone};
use crate::state::Hub;

const KEY: &str = "checks.list";
pub const MAX_CHECKS: usize = 30;
const TICK: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
/// Failures in a row before a check counts as down (one blip isn't an outage).
const DOWN_AFTER: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    /// GET a URL; up if it answers below 400.
    Http,
    /// Connect to host:port.
    Tcp,
    /// The system `ping`, once.
    Ping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetCheck {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub kind: CheckKind,
    /// URL, host:port or host.
    pub target: String,
    #[serde(default = "default_interval")]
    pub interval_secs: u64,
    #[serde(default)]
    pub created_ms: u64,
}

fn default_interval() -> u64 {
    60
}

/// How a check is doing.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CheckStatus {
    /// `None` until the first answer.
    pub up: Option<bool>,
    pub last_ms: Option<u64>,
    pub latency_ms: Option<u64>,
    /// What went wrong, or the HTTP status.
    pub detail: Option<String>,
    /// Since when it's been up / down.
    pub since_ms: Option<u64>,
    #[serde(skip)]
    failures: u32,
}

#[derive(Default)]
pub struct Checks {
    status: Mutex<HashMap<String, CheckStatus>>,
    changed: tokio::sync::Notify,
}

fn load(hub: &Hub) -> Vec<NetCheck> {
    hub.store.kv_get(KEY).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn store(hub: &Hub, all: &[NetCheck]) -> Result<(), ApiError> {
    hub.store.kv_set(KEY, &serde_json::to_string(all).unwrap_or_default())?;
    hub.checks.changed.notify_one();
    Ok(())
}

/// A host name or IP address: letters, digits, `.`, `-`, `:` (IPv6), `[]`.
fn valid_host(h: &str) -> bool {
    !h.is_empty() && h.len() <= 253 && !h.starts_with('-') && h.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
}

impl NetCheck {
    pub fn validate(&mut self) -> Result<(), String> {
        self.name = self.name.trim().to_string();
        self.target = self.target.trim().to_string();
        if self.name.is_empty() || self.name.chars().count() > 40 {
            return Err("give the check a name (up to 40 characters)".into());
        }
        if self.target.len() > 300 {
            return Err("that address is too long".into());
        }
        self.interval_secs = self.interval_secs.clamp(30, 3600);
        match self.kind {
            CheckKind::Http => {
                let rest = self.target.strip_prefix("https://").or_else(|| self.target.strip_prefix("http://")).ok_or("web checks need an http:// or https:// address")?;
                let host = rest.split(['/', '?', '#']).next().unwrap_or("");
                if host.contains('@') || !valid_host(host.rsplit_once(':').filter(|(_, p)| p.parse::<u16>().is_ok()).map_or(host, |(h, _)| h)) {
                    return Err("that address isn't a plain web address".into());
                }
            }
            CheckKind::Tcp => {
                let (host, port) = self.target.rsplit_once(':').ok_or("write it as host:port, e.g. nas.local:445")?;
                if !valid_host(host) || port.parse::<u16>().map_or(true, |p| p == 0) {
                    return Err("write it as host:port, e.g. nas.local:445".into());
                }
            }
            CheckKind::Ping => {
                if !valid_host(&self.target) {
                    return Err("that isn't a host name or IP address".into());
                }
            }
        }
        Ok(())
    }
}

/// Try once: Ok(latency) or Err(what went wrong).
async fn probe(check: &NetCheck) -> (Result<u64, String>, Option<String>) {
    let started = Instant::now();
    let ms = |s: Instant| s.elapsed().as_millis() as u64;
    match check.kind {
        CheckKind::Http => {
            let client = reqwest::Client::builder()
                .timeout(PROBE_TIMEOUT)
                .redirect(reqwest::redirect::Policy::limited(3))
                .build();
            let Ok(client) = client else { return (Err("couldn't make a web client".into()), None) };
            match client.get(&check.target).send().await {
                Ok(r) if r.status().as_u16() < 400 => (Ok(ms(started)), Some(format!("HTTP {}", r.status().as_u16()))),
                Ok(r) => (Err(format!("HTTP {}", r.status().as_u16())), None),
                Err(e) if e.is_timeout() => (Err("no answer in time".into()), None),
                Err(e) if e.is_connect() => (Err("couldn't connect".into()), None),
                Err(_) => (Err("the request failed".into()), None),
            }
        }
        CheckKind::Tcp => match tokio::time::timeout(PROBE_TIMEOUT, tokio::net::TcpStream::connect(&check.target)).await {
            Ok(Ok(_)) => (Ok(ms(started)), None),
            Ok(Err(e)) => (Err(format!("couldn't connect ({})", e.kind())), None),
            Err(_) => (Err("no answer in time".into()), None),
        },
        CheckKind::Ping => {
            let target = check.target.trim_matches(['[', ']']).to_string();
            let args: Vec<String> = if cfg!(windows) {
                vec!["-n".into(), "1".into(), "-w".into(), "4000".into(), target]
            } else {
                vec!["-c".into(), "1".into(), "-W".into(), "4".into(), target]
            };
            let mut cmd = tokio::process::Command::new("ping");
            cmd.args(&args).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
            #[cfg(windows)]
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            match tokio::time::timeout(PROBE_TIMEOUT, cmd.output()).await {
                // Windows `ping` exits 0 for "Destination host unreachable" too; look for a reply.
                Ok(Ok(out)) if out.status.success() && String::from_utf8_lossy(&out.stdout).to_lowercase().contains("ttl=") => (Ok(ms(started)), None),
                Ok(Ok(_)) => (Err("no reply".into()), None),
                Ok(Err(_)) => (Err("couldn't run ping".into()), None),
                Err(_) => (Err("no reply in time".into()), None),
            }
        }
    }
}

/// Record a result; returns a notification if the check just went down or came back.
fn record(hub: &Hub, check: &NetCheck, result: Result<u64, String>, detail: Option<String>) -> Option<PushNotification> {
    let now = now_ms();
    let mut all = hub.checks.status.lock().unwrap_or_else(|e| e.into_inner());
    let s = all.entry(check.id.clone()).or_default();
    s.last_ms = Some(now);
    let was = s.up;
    match result {
        Ok(latency) => {
            s.failures = 0;
            s.latency_ms = Some(latency);
            s.detail = detail;
            if was != Some(true) {
                s.up = Some(true);
                s.since_ms = Some(now);
                if was == Some(false) {
                    return Some(PushNotification {
                        title: format!("✅ {} is back", check.name),
                        body: format!("{} answers again.", check.target),
                        tag: Some(format!("check:{}", check.id)),
                        url: Some("#/".into()),
                    });
                }
            }
        }
        Err(why) => {
            s.failures += 1;
            s.latency_ms = None;
            s.detail = Some(why.clone());
            // The first answer ever sets the state at once; after that a blip isn't an outage.
            if was.is_none() || (was == Some(true) && s.failures >= DOWN_AFTER) {
                s.up = Some(false);
                s.since_ms = Some(now);
                if was == Some(true) {
                    return Some(PushNotification {
                        title: format!("⚠️ {} is down", check.name),
                        body: format!("{}: {why}.", check.target),
                        tag: Some(format!("check:{}", check.id)),
                        url: Some("#/".into()),
                    });
                }
            }
        }
    }
    None
}

/// Run every check when it's due.
pub async fn run(hub: Arc<Hub>) {
    let mut due: HashMap<String, Instant> = HashMap::new();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(TICK) => {}
            _ = hub.checks.changed.notified() => {}
        }
        let checks = load(&hub);
        due.retain(|id, _| checks.iter().any(|c| &c.id == id));
        for check in checks {
            if due.get(&check.id).is_some_and(|at| at.elapsed() < Duration::from_secs(check.interval_secs)) {
                continue;
            }
            due.insert(check.id.clone(), Instant::now());
            let hub = hub.clone();
            tokio::spawn(async move {
                let (result, detail) = probe(&check).await;
                if let Some(note) = record(&hub, &check, result, detail) {
                    hub.broadcast(note);
                }
            });
        }
    }
}

#[derive(Serialize)]
pub struct CheckView {
    #[serde(flatten)]
    check: NetCheck,
    status: CheckStatus,
}

fn views(hub: &Hub) -> Vec<CheckView> {
    let status = hub.checks.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
    load(hub).into_iter().map(|c| CheckView { status: status.get(&c.id).cloned().unwrap_or_default(), check: c }).collect()
}

/// `GET /api/checks`.
pub async fn list(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Vec<CheckView>>, ApiError> {
    require_device(&hub, &headers)?;
    Ok(Json(views(&hub)))
}

/// `POST /api/checks`: add one (the app only).
pub async fn add(State(hub): State<Arc<Hub>>, headers: HeaderMap, Json(mut check): Json<NetCheck>) -> Result<Json<NetCheck>, ApiError> {
    require_phone(&hub, &headers)?;
    check.validate().map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    let mut all = load(&hub);
    if all.len() >= MAX_CHECKS {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, format!("at most {MAX_CHECKS} checks")));
    }
    check.id = crate::store::Store::new_id();
    check.created_ms = now_ms();
    all.push(check.clone());
    store(&hub, &all)?;
    Ok(Json(check))
}

/// `DELETE /api/checks/{id}`.
pub async fn remove(State(hub): State<Arc<Hub>>, Path(id): Path<String>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    require_phone(&hub, &headers)?;
    let mut all = load(&hub);
    let before = all.len();
    all.retain(|c| c.id != id);
    if all.len() == before {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such check"));
    }
    store(&hub, &all)?;
    hub.checks.status.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(kind: CheckKind, target: &str) -> NetCheck {
        NetCheck { id: "c".into(), name: "NAS".into(), kind, target: target.into(), interval_secs: 5, created_ms: 0 }
    }

    #[test]
    fn targets_are_checked() {
        let mut ok = check(CheckKind::Http, "https://nas.local:5001/health");
        ok.validate().unwrap();
        assert_eq!(ok.interval_secs, 30, "no faster than every 30 s");
        assert!(check(CheckKind::Http, "ftp://x").validate().is_err());
        assert!(check(CheckKind::Http, "http://user@host/").validate().is_err());
        check(CheckKind::Tcp, "192.168.1.10:445").validate().unwrap();
        assert!(check(CheckKind::Tcp, "nas.local").validate().is_err());
        assert!(check(CheckKind::Tcp, "nas.local:0").validate().is_err());
        check(CheckKind::Ping, "router.lan").validate().unwrap();
        assert!(check(CheckKind::Ping, "-c 100 x").validate().is_err(), "no options smuggled into ping");
        assert!(check(CheckKind::Ping, "a;b").validate().is_err());
    }

    #[test]
    fn down_after_two_failures_and_back_once() {
        let hub = Hub::new(crate::HubConfig::default(), crate::Store::open_in_memory().unwrap());
        let c = check(CheckKind::Tcp, "x:1");
        assert!(record(&hub, &c, Ok(3), None).is_none(), "first answer: no push");
        assert!(record(&hub, &c, Err("no answer".into()), None).is_none(), "one blip");
        let down = record(&hub, &c, Err("no answer".into()), None).unwrap();
        assert!(down.title.contains("is down"));
        assert!(record(&hub, &c, Err("no answer".into()), None).is_none(), "told once");
        assert!(record(&hub, &c, Ok(2), None).unwrap().title.contains("is back"));
        let s = &views(&hub);
        assert!(s.is_empty(), "status alone isn't a check");
    }

    #[tokio::test]
    async fn tcp_probe_against_a_local_listener() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (result, _) = probe(&check(CheckKind::Tcp, &format!("127.0.0.1:{port}"))).await;
        assert!(result.is_ok());
        drop(listener);
        let (result, _) = probe(&check(CheckKind::Tcp, &format!("127.0.0.1:{port}"))).await;
        assert!(result.is_err());
    }
}

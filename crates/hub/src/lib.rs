//! The hub: runs on the primary workstation, tracks agents, and serves the phone PWA.

mod agent_ws;
mod agents;
pub mod assistant;
mod alerts;
mod checks;
mod checkups;
mod claude_remote;
pub mod coding;
mod groups;
mod api;
mod history;
mod input_ws;
mod mcp;
mod muse;
pub mod prompts;
pub mod mesh;
mod phone_ws;
mod push;
mod queue;
mod runs;
mod scheduler;
mod siri;
mod state;
pub mod store;
mod talk;
mod term_ws;
pub mod updates;
pub mod watchdog;
mod wol;
mod webauthn;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{Method, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use tower_http::cors::{Any, CorsLayer};
use wsm_protocol::{DEFAULT_HUB_PORT, PROTOCOL_VERSION};

pub use muse::{MAX_MAIL as MUSE_MAX_MAIL, Message as MuseMessage, MuseHere, letters as muse_letters, mail_muse, muse_here, start_muse_here};
pub use assistant::{Answer, Progress};
pub use state::{AgentAuth, Hub};
pub use talk::{cancel_here, confirm_here, talk_available, talk_here};
pub use store::Store;

/// File name of the hub database inside the data directory.
pub const DB_FILE: &str = "hub.db";

#[derive(Debug, Clone)]
pub struct HubConfig {
    /// Defaults to localhost. Tailscale (`tailscale serve`) publishes it to the tailnet over HTTPS.
    pub bind: SocketAddr,
    /// Secret the primary's own in-process agent presents. Join tokens for secondaries come in M8.
    pub local_agent_token: Option<String>,
    /// Where `hub.db` lives. `None` keeps everything in memory (tests, throwaway runs).
    pub data_dir: Option<PathBuf>,
    /// Contact for push services (VAPID "sub"): the app's https URL.
    pub push_subject: Option<String>,
    /// Watchdog Worker settings; can change while running (set from the settings page).
    pub watchdog: Option<tokio::sync::watch::Receiver<Option<watchdog::WatchdogConfig>>>,
    /// Shown in "hub is back online" notifications.
    pub hub_name: String,
    /// Claude settings (on/off, model, web search); can change while running.
    pub assistant: Option<tokio::sync::watch::Receiver<Option<assistant::AssistantConfig>>>,
    /// Filled with the running hub, for the primary's own agent (its tray window's Muse button).
    pub handle: Option<Arc<std::sync::OnceLock<std::sync::Weak<Hub>>>>,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_HUB_PORT)),
            local_agent_token: None,
            data_dir: None,
            push_subject: None,
            watchdog: None,
            hub_name: "Your primary workstation".into(),
            assistant: None,
            handle: None,
        }
    }
}

#[derive(Serialize)]
struct Health {
    ok: bool,
    version: &'static str,
    protocol_version: u32,
}

async fn health() -> Json<Health> {
    Json(Health { ok: true, version: env!("CARGO_PKG_VERSION"), protocol_version: PROTOCOL_VERSION })
}

pub fn router(hub: Arc<Hub>) -> Router {
    // Any origin may call the API: phones authenticate with a bearer token kept in the PWA's
    // own storage (no cookies), so other sites gain nothing from CORS access. This also means
    // moving the PWA to a new URL needs no hub configuration.
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::PATCH, Method::DELETE])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        // The app reads these from picture responses (image size, where the pointer is).
        .expose_headers([header::HeaderName::from_static("x-image-size"), header::HeaderName::from_static("x-cursor")])
        // Chrome asks before a public site (the PWA) talks to a private address (Tailscale).
        .allow_private_network(true)
        .max_age(Duration::from_secs(3600));

    Router::new()
        .route("/api/health", get(health))
        .route("/api/mesh", get(mesh::info))
        .route("/api/pair", post(api::pair))
        .route("/api/me", get(api::me).delete(api::unpair))
        .route("/api/workstations", get(api::workstations))
        .route("/api/workstations/{id}/processes", get(api::processes))
        .route("/api/workstations/{id}/processes/{pid}/kill", post(api::kill_process))
        .route("/api/workstations/{id}/control", post(api::control))
        .route("/api/workstations/{id}/capture/{source}", get(api::capture))
        .route("/api/workstations/{id}/cursor", get(api::cursor))
        .route("/api/workstations/{id}/apps", get(api::list_apps))
        .route("/api/workstations/{id}/location", get(api::location))
        .route("/api/workstations/{id}/activity", get(api::activity))
        .route("/api/workstations/{id}/wake", post(api::wake))
        .route("/api/workstations/{id}/commands", get(api::list_commands))
        .route("/api/workstations/{id}/media", get(api::media))
        .route("/api/workstations/{id}/commands/run", post(api::run_command))
        .route("/api/workstations/{id}/commands/start", post(api::start_command))
        .route("/api/workstations/{id}/commands/runs", get(api::command_runs))
        .route("/api/workstations/{id}/services", get(api::list_services))
        .route("/api/workstations/{id}/services/action", post(api::service_action))
        .route("/api/workstations/{id}/files", get(api::list_dir))
        .route("/api/workstations/{id}/files/download", get(api::download))
        .route(
            "/api/workstations/{id}/files/upload",
            post(api::upload).layer(axum::extract::DefaultBodyLimit::max(30 * 1024 * 1024)),
        )
        .route("/api/workstations/{id}/clipboard", get(api::get_clipboard).put(api::set_clipboard))
        .route("/api/workstations/{id}/hud", get(api::get_hud).put(api::set_hud))
        .route("/api/workstations/{id}/apps/launch", post(api::launch_app))
        .route("/api/workstations/{id}/processes/{pid}/watch", post(api::watch_process))
        .route("/api/push/key", get(api::push_key))
        .route("/api/push/subscribe", post(api::push_subscribe).delete(api::push_unsubscribe))
        .route("/api/push/test", post(api::push_test))
        .route("/api/alerts", get(api::get_alerts).put(api::put_alerts))
        .route("/api/watchdog", get(api::watchdog_info))
        .route("/api/schedules", get(api::list_schedules).post(api::create_schedule))
        .route("/api/keys", get(api::list_keys).post(api::create_key))
        .route("/api/assistant", get(api::assistant_info).post(api::ask_assistant))
        .route("/api/assistant/memories", get(api::list_memories))
        .route("/api/assistant/memories/{id}", axum::routing::delete(api::delete_memory))
        .route("/api/assistant/pending", get(api::list_pending))
        .route("/api/assistant/pending/{id}", post(api::confirm_pending).delete(api::cancel_pending))
        // Claude Code's way to the workstation tools while it answers a question.
        .route("/mcp", post(mcp::handler).get(mcp::no_stream).delete(mcp::no_stream))
        .route("/api/keys/{id}", axum::routing::delete(api::delete_key))
        .route("/api/s/status", get(siri::status_all))
        .route("/api/s/widget", get(siri::widget))
        .route("/api/groups", get(groups::list).put(groups::save))
        .route("/api/checks", get(checks::list).post(checks::add))
        .route("/api/checks/{id}", axum::routing::delete(checks::remove))
        .route("/api/groups/{id}/control", post(groups::control))
        .route("/api/s/{ws}", get(siri::status_one))
        .route("/api/s/{ws}/{action}", post(siri::action))
        .route("/api/s/{ws}/run/{command}", post(siri::run_command))
        .route("/api/agents", get(api::list_agents).post(api::start_agent))
        .route("/api/agents/{id}", get(api::get_agent).delete(api::delete_agent))
        .route("/api/muse", get(api::muse_info).post(api::start_muse))
        .route("/api/queue", get(api::list_queue).post(api::create_queue_item))
        .route("/api/queue/{id}", axum::routing::delete(api::delete_queue_item))
        .route("/api/workstations/{id}/claude", get(api::claude_sessions))
        .route("/api/workstations/{id}/claude/away", axum::routing::put(claude_remote::set_away))
        .route("/api/workstations/{id}/claude/message", post(claude_remote::message))
        .route("/api/claude", get(claude_remote::overview))
        .route("/api/updates", get(updates::overview))
        .route("/api/workstations/{id}/history", get(checkups::history))
        .route("/api/workstations/{id}/checkup", get(checkups::get_checkup).post(checkups::run_checkup))
        .route("/api/workstations/{id}/files/tail", get(checkups::tail))
        .route("/api/workstations/{id}/files/sizes", get(checkups::sizes))
        .route("/api/workstations/{id}/update", post(updates::install))
        .route("/api/agent/updates/{version}/{file}", get(updates::download))
        .route("/api/claude/asks/{ws}/{id}", post(claude_remote::answer))
        .route("/api/schedules/{id}", axum::routing::patch(api::patch_schedule).delete(api::delete_schedule))
        .route("/api/faceid", get(api::faceid_status).delete(api::faceid_remove))
        .route("/api/faceid/challenge", post(api::faceid_challenge))
        .route("/api/faceid/register", post(api::faceid_register))
        .route("/api/faceid/verify", post(api::faceid_verify))
        .route("/ws/agent", get(agent_ws::handler))
        .route("/ws/phone", get(phone_ws::handler))
        .route("/ws/term/{id}", get(term_ws::handler))
        .route("/ws/input/{id}", get(input_ws::handler))
        .layer(axum::middleware::from_fn(log_shortcut_requests))
        .layer(cors)
        .with_state(hub)
}

/// Log every Shortcuts / Siri / Claude request with how it ended, so "the shortcut failed"
/// can be told apart from "the shortcut never got here". Never logs the key itself.
async fn log_shortcut_requests(req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let path = req.uri().path().to_string();
    if !(path.starts_with("/api/s/") || path == "/api/assistant") {
        return next.run(req).await;
    }
    let method = req.method().clone();
    let auth = match req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        Some(v) if v.starts_with("Bearer wsmk_") => "Shortcuts key",
        Some(v) if v.starts_with("Bearer wsmd_") => "app token",
        Some(v) if v.starts_with("Bearer ") => "unknown token",
        Some(_) => "malformed Authorization header (should be \"Bearer <key>\")",
        None => "no Authorization header",
    };
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("none")
        .to_string();
    let started = std::time::Instant::now();
    let resp = next.run(req).await;
    tracing::info!(
        %method,
        %path,
        auth,
        content_type = %content_type,
        status = resp.status().as_u16(),
        ms = started.elapsed().as_millis() as u64,
        "shortcut request"
    );
    resp
}

/// Serve the hub until `shutdown` resolves.
pub async fn run(
    config: HubConfig,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    run_with(config, Router::new(), shutdown).await
}

/// Like `run`, also serving `extra` routes on the same port (the agent's mesh routes, so
/// `tailscale serve` publishes them along with the hub).
pub async fn run_with(
    config: HubConfig,
    extra: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let store = match &config.data_dir {
        Some(dir) => Store::open(&dir.join(DB_FILE))?,
        None => Store::open_in_memory()?,
    };
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    tracing::info!("hub listening on http://{}", listener.local_addr()?);

    let subject = config.push_subject.clone().unwrap_or_else(|| "https://github.com".into());
    let watchdog_config = config.watchdog.clone();
    let hub_name = config.hub_name.clone();
    let port = listener.local_addr()?.port();
    let hub = Arc::new(Hub::new(config, store));
    hub.assistant.set_port(port);
    if let Some(slot) = &hub.config.handle {
        let _ = slot.set(Arc::downgrade(&hub));
    }

    // Push notifications and the alert engine.
    let alert_task = match push::Push::new(&hub.store, subject.clone()) {
        Ok(push) => {
            let push = Arc::new(push);
            let _ = hub.push.set(push.clone());
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            hub.set_alerts(tx);
            Some(tokio::spawn(alerts::run(hub.clone(), push, rx)))
        }
        Err(e) => {
            tracing::error!("push notifications unavailable: {e:#}");
            None
        }
    };
    let watchdog_task = watchdog_config
        .map(|rx| tokio::spawn(watchdog::run(hub.clone(), rx, hub_name, subject.clone())));

    let scheduler_task = tokio::spawn(scheduler::run(hub.clone()));
    let queue_task = tokio::spawn(queue::run(hub.clone()));
    let checkup_task = tokio::spawn(checkups::run(hub.clone()));
    let checks_task = tokio::spawn(checks::run(hub.clone()));
    let mesh_task = tokio::spawn(mesh::run(hub.clone()));

    let sweeper = {
        let hub = hub.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                hub.expire();
            }
        })
    };

    let result = axum::serve(listener, router(hub).merge(extra)).with_graceful_shutdown(shutdown).await;
    mesh_task.abort();
    sweeper.abort();
    scheduler_task.abort();
    queue_task.abort();
    checkup_task.abort();
    checks_task.abort();
    for task in [alert_task, watchdog_task].into_iter().flatten() {
        task.abort();
    }
    Ok(result?)
}

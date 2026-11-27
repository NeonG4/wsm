//! Local settings page at http://127.0.0.1:7421 (opened from the tray or `wsm settings`).
//!
//! Only reachable from this computer: it binds to localhost, and `tailscale serve` publishes
//! only the hub's port (7420), never this one. Because any website open in a local browser
//! can still send requests to localhost, every API call must carry a per-run secret that only
//! the tray / `wsm settings` link knows, and the Host header must be localhost (which stops
//! DNS-rebinding tricks).

use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use wsm_hub::store::Device;
use wsm_protocol::{Capabilities, DEFAULT_HUB_PORT, FEATURES, FeatureInfo, Os, Shell, WorkstationInfo};

use crate::config::{AgentConfig, Role};
use crate::pairing;
use crate::state::AgentState;
use crate::tailscale;

pub const SETTINGS_PORT: u16 = 7421;
pub const TOKEN_FILE: &str = "settings.token";
const PAGE: &str = include_str!("settings.html");
/// The page's fonts, the same files the phone app uses (SIL Open Font License).
pub(crate) const FONT_DISPLAY: &[u8] = include_bytes!("../assets/fonts/orbitron.woff2");
pub(crate) const FONT_MONO: &[u8] = include_bytes!("../assets/fonts/jetbrains-mono.woff2");

fn font(bytes: &'static [u8]) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "font/woff2")], bytes)
}

/// Link that opens the settings page already authorized. `pair` jumps to phone pairing.
pub fn url(token: &str, pair: bool) -> String {
    let pair = if pair { "&pair=1" } else { "" };
    format!("http://127.0.0.1:{SETTINGS_PORT}/#t={token}{pair}")
}

/// The running agent's settings link, for `wsm settings`.
pub fn running_url(pair: bool) -> anyhow::Result<String> {
    let path = AgentConfig::data_dir()?.join(TOKEN_FILE);
    let token = std::fs::read_to_string(&path)
        .map_err(|_| anyhow::anyhow!("the agent doesn't seem to be running (start it with `wsm`)"))?;
    Ok(url(token.trim(), pair))
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError(StatusCode::BAD_REQUEST, format!("{e:#}"))
    }
}

type ApiResult<T> = Result<T, ApiError>;

/// Serve the settings page until the agent shuts down.
pub async fn serve(state: Arc<AgentState>) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", SETTINGS_PORT)).await?;
    // Let `wsm settings` find the link. The data dir belongs to this OS user only.
    let token_path = AgentConfig::data_dir()?.join(TOKEN_FILE);
    std::fs::write(&token_path, &state.settings_token)?;
    tracing::info!("settings page: {}", url(&state.settings_token, false));

    let app = Router::new()
        .route("/", get(|| async { Html(PAGE) }))
        .route("/fonts/orbitron.woff2", get(|| async { font(FONT_DISPLAY) }))
        .route("/fonts/jetbrains-mono.woff2", get(|| async { font(FONT_MONO) }))
        .route("/api/state", get(get_state))
        .route("/api/capabilities", put(put_capabilities))
        .route("/api/name", put(put_name))
        .route("/api/pair", post(pair))
        .route("/api/devices/{id}", delete(delete_device))
        .route("/api/tailscale/publish", post(publish))
        .route("/api/watchdog", put(put_watchdog).delete(delete_watchdog))
        .route("/api/assistant", get(get_assistant).put(put_assistant).delete(delete_assistant))
        .route("/api/assistant/test", post(test_assistant))
        .route("/api/commands", get(get_commands).put(put_commands))
        .route("/api/activity", get(|| async { Json(crate::activity::recent(30)) }))
        .route("/api/mesh", get(get_mesh))
        .route("/api/notify", post(post_notify))
        .route("/api/claude-event", post(post_claude_event))
        .route("/api/claude-ask", post(post_claude_ask))
        .route("/api/claude-away", get(get_claude_away).put(put_claude_away))
        .route("/api/claude-hooks", get(get_claude_hooks).put(put_claude_hooks).delete(delete_claude_hooks))
        .route("/api/autostart", get(get_autostart).put(put_autostart))
        .route("/api/hud", get(get_hud).put(put_hud))
        .route("/api/hud/preview", post(post_hud_preview))
        .route("/api/hud/reset-panels", post(post_hud_reset))
        .route("/api/open-window", post(post_open_window))
        .route("/api/joined", get(get_joined).post(post_joined))
        .route("/api/joined/{id}", delete(delete_joined))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state.clone());

    let shutdown = state.shutdown.clone();
    axum::serve(listener, app).with_graceful_shutdown(shutdown.cancelled_owned()).await?;
    let _ = std::fs::remove_file(token_path);
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn guard(State(state): State<Arc<AgentState>>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let host_ok = host == format!("127.0.0.1:{SETTINGS_PORT}") || host == format!("localhost:{SETTINGS_PORT}");
    if !host_ok {
        return (StatusCode::FORBIDDEN, "settings are only available at 127.0.0.1").into_response();
    }
    if req.uri().path().starts_with("/api/") {
        let token = req.headers().get("x-wsm-token").and_then(|h| h.to_str().ok()).unwrap_or("");
        if !constant_time_eq(token.as_bytes(), state.settings_token.as_bytes()) {
            return ApiError(
                StatusCode::UNAUTHORIZED,
                "this settings link has expired; open settings again from the tray icon".into(),
            )
            .into_response();
        }
    }
    let mut response = next.run(req).await;
    // Never let another site frame this page.
    response.headers_mut().insert("x-frame-options", "DENY".parse().expect("static header"));
    response.headers_mut().insert(header::CACHE_CONTROL, "no-store".parse().expect("static header"));
    response
}

#[derive(Serialize)]
struct HubView {
    public_url: Option<String>,
    pwa_url: Option<String>,
    /// Watchdog Worker address, if hub-down alerts are set up.
    watchdog_url: Option<String>,
    /// Is `tailscale serve` publishing the hub? `None` if Tailscale couldn't be asked.
    published: Option<bool>,
    devices: Vec<Device>,
}

#[derive(Serialize)]
struct StateView {
    info: WorkstationInfo,
    capabilities: Capabilities,
    /// Describes each row of the access matrix.
    features: &'static [FeatureInfo],
    role: Role,
    shells: &'static [Shell],
    hub: Option<HubView>,
}

async fn get_state(State(state): State<Arc<AgentState>>) -> ApiResult<Json<StateView>> {
    let config = state.config();
    let hub = if config.role == Role::Primary {
        // Asking Tailscale runs a subprocess; keep it off the async threads.
        let published = tokio::task::spawn_blocking(|| tailscale::serve_published(DEFAULT_HUB_PORT))
            .await
            .unwrap_or(None);
        Some(HubView {
            public_url: config.hub.public_url.clone(),
            pwa_url: config.hub.pwa_url.clone(),
            watchdog_url: config.hub.watchdog.as_ref().map(|w| w.url.clone()),
            published,
            devices: pairing::open_store()?.list_devices()?,
        })
    } else {
        None
    };
    Ok(Json(StateView {
        info: state.info().borrow().clone(),
        capabilities: config.capabilities,
        features: FEATURES,
        role: config.role,
        shells: Shell::options_for(Os::current()),
        hub,
    }))
}

async fn put_capabilities(
    State(state): State<Arc<AgentState>>,
    Json(capabilities): Json<Capabilities>,
) -> ApiResult<Json<Capabilities>> {
    // Deserializing already normalized it; send back exactly what's now in force.
    state.set_capabilities(capabilities.clone())?;
    Ok(Json(capabilities))
}

/// A message for the phones, from `wsm notify` / `wsm done` (or any local script).
#[derive(Deserialize)]
struct NotifyBody {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    tag: Option<String>,
}

async fn post_notify(State(state): State<Arc<AgentState>>, Json(n): Json<NotifyBody>) -> ApiResult<StatusCode> {
    let title: String = n.title.trim().chars().take(wsm_protocol::MAX_NOTIFY_TITLE).collect();
    if title.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "the message needs a title".into()));
    }
    let body: String = n.body.trim().chars().take(wsm_protocol::MAX_NOTIFY_BODY).collect();
    crate::activity::log(&format!("sent a message to phones: {title}"));
    state.to_hub(wsm_protocol::AgentToHub::Notify { title, body, tag: n.tag });
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
struct ClaudeEvent {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    cwd: String,
    state: wsm_protocol::ClaudeState,
    #[serde(default)]
    last_message: Option<String>,
}

/// From `wsm claude-hook`: passed on to the hub only while Claude Code activity is switched on.
async fn post_claude_event(State(state): State<Arc<AgentState>>, Json(e): Json<ClaudeEvent>) -> StatusCode {
    if state.config().capabilities.claude_code.can_read() {
        let clip = |s: &str, n: usize| s.chars().take(n).collect::<String>();
        state.to_hub(wsm_protocol::AgentToHub::ClaudeActivity {
            session_id: clip(&e.session_id, 100),
            cwd: clip(&e.cwd, 500),
            state: e.state,
            last_message: e.last_message.map(|m| clip(&m, 300)),
        });
    }
    StatusCode::ACCEPTED
}

#[derive(Deserialize)]
struct ClaudeAskBody {
    kind: wsm_protocol::AskKind,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    tool_input: serde_json::Value,
    #[serde(default)]
    last_message: Option<String>,
}

/// From `wsm claude-hook`: wait for the phone's answer while away mode is on (or answer
/// right away). `{"answer": null}` means "carry on as usual".
async fn post_claude_ask(State(state): State<Arc<AgentState>>, Json(b): Json<ClaudeAskBody>) -> Json<serde_json::Value> {
    let detail = match b.kind {
        wsm_protocol::AskKind::Permission => wsm_protocol::claude::describe_tool_input(b.tool_name.as_deref().unwrap_or(""), &b.tool_input),
        wsm_protocol::AskKind::Reply => b.last_message.unwrap_or_default(),
    };
    let hook = crate::claude_remote::HookAsk { kind: b.kind, session_id: b.session_id, cwd: b.cwd, tool: b.tool_name, detail };
    let answer = crate::claude_remote::ask(&state, hook).await;
    if let Some(a) = &answer {
        crate::activity::log(&format!("answered Claude Code from the phone: {}", match a {
            wsm_protocol::ClaudeAnswer::Allow => "allowed",
            wsm_protocol::ClaudeAnswer::Deny { .. } => "denied",
            wsm_protocol::ClaudeAnswer::Reply { .. } => "replied",
            wsm_protocol::ClaudeAnswer::Release => "left it to the terminal",
        }));
    }
    Json(json!({ "answer": answer }))
}

#[derive(Serialize, Deserialize)]
struct AwayBody {
    away: bool,
}

/// `wsm mesh status`.
async fn get_mesh(State(state): State<Arc<AgentState>>) -> Json<serde_json::Value> {
    Json(match state.mesh.get() {
        Some(m) => m.status(),
        None => serde_json::json!({ "off": "the mesh is turned off in this workstation's config ([mesh] enabled = false)" }),
    })
}

async fn get_claude_away(State(state): State<Arc<AgentState>>) -> Json<AwayBody> {
    Json(AwayBody { away: state.claude.away() })
}

/// `wsm away on|off`.
async fn put_claude_away(State(state): State<Arc<AgentState>>, Json(b): Json<AwayBody>) -> ApiResult<Json<AwayBody>> {
    if b.away && !state.config().capabilities.claude_remote.can_write() {
        return Err(ApiError(StatusCode::CONFLICT, "turn on \"Claude Code remote\" on the settings page first".into()));
    }
    state.claude.set_away(&state, b.away);
    tracing::info!(away = b.away, "Claude Code away mode changed here");
    Ok(Json(AwayBody { away: b.away }))
}

#[derive(Deserialize)]
struct HudBody {
    frame: crate::hud::FrameMode,
}

/// Claude's HUD: where the glow goes, and whether it can show here at all.
async fn get_hud() -> Json<serde_json::Value> {
    Json(json!({ "frame": crate::hud::prefs().frame, "unavailable": crate::hud::unavailable() }))
}

async fn put_hud(Json(b): Json<HudBody>) -> Json<serde_json::Value> {
    crate::hud::set_frame(b.frame);
    get_hud().await
}

/// Play the HUD demo here, held up for a while so the panels can be tried out.
#[derive(Deserialize)]
struct OpenWindow {
    #[serde(default)]
    pair: bool,
}

/// `wsm settings`: show this page in the HUD's settings window (409 where there's none).
async fn post_open_window(State(state): State<Arc<AgentState>>, Json(req): Json<OpenWindow>) -> ApiResult<StatusCode> {
    if crate::hud::open_settings(&url(&state.settings_token, req.pair)) {
        Ok(StatusCode::ACCEPTED)
    } else {
        Err(ApiError(StatusCode::CONFLICT, "no settings window here; use the browser".into()))
    }
}

async fn post_hud_preview(State(state): State<Arc<AgentState>>) -> ApiResult<StatusCode> {
    if let Some(why) = crate::hud::unavailable() {
        return Err(ApiError(StatusCode::CONFLICT, why.into()));
    }
    if !state.config().capabilities.hud.can_write() {
        return Err(ApiError(StatusCode::CONFLICT, "turn on Claude's HUD above first".into()));
    }
    if crate::hud::prefs().off {
        return Err(ApiError(StatusCode::CONFLICT, "Claude's HUD is switched off from the phone (View tab)".into()));
    }
    #[cfg(all(windows, feature = "tray"))]
    std::thread::spawn(|| crate::hud_window::demo_script("Preview", None, std::time::Duration::from_secs(25)));
    Ok(StatusCode::ACCEPTED)
}

async fn post_hud_reset() -> StatusCode {
    crate::hud::reset_panels();
    StatusCode::NO_CONTENT
}

async fn get_claude_hooks() -> Json<serde_json::Value> {
    Json(json!({ "installed": tokio::task::block_in_place(crate::claude_hook::installed) }))
}

async fn put_claude_hooks() -> ApiResult<Json<serde_json::Value>> {
    let path = tokio::task::block_in_place(crate::claude_hook::install).map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?;
    tracing::info!("Claude Code hooks installed in {}", path.display());
    Ok(Json(json!({ "installed": true })))
}

async fn delete_claude_hooks() -> ApiResult<Json<serde_json::Value>> {
    tokio::task::block_in_place(crate::claude_hook::uninstall).map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?;
    tracing::info!("Claude Code hooks removed");
    Ok(Json(json!({ "installed": false })))
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

async fn put_name(State(state): State<Arc<AgentState>>, Json(body): Json<NameBody>) -> ApiResult<StatusCode> {
    state.set_name(&body.name)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct PairView {
    #[serde(flatten)]
    info: pairing::PairInfo,
    qr_svg: Option<String>,
}

async fn pair(State(state): State<Arc<AgentState>>) -> ApiResult<Json<PairView>> {
    let mut config = state.config();
    if tokio::task::block_in_place(|| pairing::ensure_hub_url(&mut config))? {
        let url = config.hub.public_url.clone();
        state.update(|c| c.hub.public_url = url)?;
    }
    let info = pairing::create_code(&config, false)?;
    let qr_svg = info.qr_svg();
    tracing::info!("pairing code created from the settings page");
    Ok(Json(PairView { info, qr_svg }))
}

async fn delete_device(Path(id): Path<String>) -> ApiResult<StatusCode> {
    let device = pairing::open_store()?.revoke_device(&id)?;
    tracing::info!(device = %device.name, "phone unpaired from the settings page");
    Ok(StatusCode::NO_CONTENT)
}

async fn publish() -> ApiResult<StatusCode> {
    tokio::task::spawn_blocking(|| tailscale::publish(DEFAULT_HUB_PORT))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    tracing::info!("published the hub on the tailnet with tailscale serve");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct WatchdogBody {
    url: String,
    secret: String,
}

async fn put_watchdog(State(state): State<Arc<AgentState>>, Json(body): Json<WatchdogBody>) -> ApiResult<StatusCode> {
    let url = pairing::clean_url(&body.url)?;
    let secret = body.secret.trim().to_string();
    if secret.len() < 16 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "the watchdog secret is too short".into()));
    }
    state.update(|c| c.hub.watchdog = Some(wsm_hub::watchdog::WatchdogConfig { url, secret }))?;
    tracing::info!("watchdog configured from the settings page");
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_watchdog(State(state): State<Arc<AgentState>>) -> ApiResult<StatusCode> {
    state.update(|c| c.hub.watchdog = None)?;
    tracing::info!("watchdog turned off from the settings page");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct AssistantView {
    configured: bool,
    model: String,
    web: bool,
    explain_alerts: bool,
    agent_model: String,
    coding: Vec<wsm_hub::coding::CodingProject>,
    /// Where Claude Code was found, and its version.
    claude_path: Option<String>,
    claude_version: Option<String>,
}

async fn get_assistant(State(state): State<Arc<AgentState>>) -> Json<AssistantView> {
    let a = state.config().hub.assistant;
    let path = wsm_hub::assistant::find_claude(a.as_ref().and_then(|a| a.claude_path.as_deref()));
    let version = match &path {
        Some(p) => wsm_hub::assistant::claude_version(p).await,
        None => None,
    };
    Json(AssistantView {
        configured: a.is_some(),
        model: a.as_ref().map(|a| a.model.clone()).unwrap_or_else(|| wsm_hub::assistant::DEFAULT_MODEL.into()),
        web: a.as_ref().is_none_or(|a| a.web),
        explain_alerts: a.as_ref().is_none_or(|a| a.explain_alerts),
        agent_model: a.as_ref().map(|a| a.agent_model.clone()).unwrap_or_else(|| wsm_hub::assistant::DEFAULT_MODEL.into()),
        coding: a.as_ref().map(|a| a.coding.clone()).unwrap_or_default(),
        claude_path: path.map(|p| p.display().to_string()),
        claude_version: version,
    })
}

#[derive(Deserialize)]
struct AssistantBody {
    #[serde(default)]
    model: String,
    #[serde(default = "yes")]
    web: bool,
    #[serde(default = "yes")]
    explain_alerts: bool,
    #[serde(default)]
    agent_model: String,
    #[serde(default)]
    coding: Vec<wsm_hub::coding::CodingProject>,
}

fn model_name(m: &str) -> Result<String, ApiError> {
    match m.trim() {
        "" => Ok(wsm_hub::assistant::DEFAULT_MODEL.to_string()),
        m if m.len() > 64 || !m.chars().all(|c| c.is_ascii_alphanumeric() || "-._[]".contains(c)) => {
            Err(ApiError(StatusCode::BAD_REQUEST, "that isn't a model name".into()))
        }
        m => Ok(m.to_string()),
    }
}

fn yes() -> bool {
    true
}

/// Turn Claude on, or change its model or web access.
async fn put_assistant(State(state): State<Arc<AgentState>>, Json(body): Json<AssistantBody>) -> ApiResult<Json<AssistantView>> {
    let model = model_name(&body.model)?;
    let agent_model = model_name(&body.agent_model)?;
    let mut coding = Vec::new();
    for p in body.coding {
        let p = wsm_hub::coding::CodingProject { name: p.name.trim().into(), path: p.path.trim().into(), deploy: p.deploy.trim().into(), push: p.push };
        p.validate().map_err(|e| ApiError(StatusCode::BAD_REQUEST, e))?;
        if coding.iter().any(|q: &wsm_hub::coding::CodingProject| q.name.eq_ignore_ascii_case(&p.name)) {
            return Err(ApiError(StatusCode::BAD_REQUEST, format!("two projects are called {}", p.name)));
        }
        coding.push(p);
    }
    let current = state.config().hub.assistant;
    if current.is_none() && wsm_hub::assistant::find_claude(None).is_none() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Claude Code isn't installed on this computer yet".into()));
    }
    let claude_path = current.and_then(|c| c.claude_path);
    let coding_count = coding.len();
    state.update(|c| c.hub.assistant = Some(wsm_hub::assistant::AssistantConfig { model, web: body.web, explain_alerts: body.explain_alerts, claude_path, agent_model, coding }))?;
    tracing::info!(projects = coding_count, "coding agents' projects saved");
    tracing::info!("Claude assistant configured from the settings page");
    Ok(get_assistant(State(state)).await)
}

async fn delete_assistant(State(state): State<Arc<AgentState>>) -> ApiResult<StatusCode> {
    state.update(|c| c.hub.assistant = None)?;
    tracing::info!("Claude assistant turned off from the settings page");
    Ok(StatusCode::NO_CONTENT)
}

/// Ask Claude Code for one word, to check it runs and is signed in.
async fn test_assistant(State(state): State<Arc<AgentState>>) -> ApiResult<Json<serde_json::Value>> {
    let cfg = state.config().hub.assistant.unwrap_or_default();
    let reply = wsm_hub::assistant::test_claude(&cfg).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({ "reply": reply, "model": cfg.model })))
}

async fn get_commands(State(state): State<Arc<AgentState>>) -> Json<Vec<wsm_protocol::SavedCommand>> {
    Json(state.config().commands)
}

async fn put_commands(
    State(state): State<Arc<AgentState>>,
    Json(commands): Json<Vec<wsm_protocol::SavedCommand>>,
) -> ApiResult<StatusCode> {
    let commands: Vec<_> = commands
        .into_iter()
        .map(|c| wsm_protocol::SavedCommand { name: c.name.trim().to_string(), command: c.command.trim().to_string() })
        .collect();
    crate::commands::validate(&commands).map_err(|e| ApiError(StatusCode::BAD_REQUEST, e))?;
    let count = commands.len();
    state.update(|c| c.commands = commands)?;
    tracing::info!(count, "saved commands updated from the settings page");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, Deserialize)]
struct Autostart {
    enabled: bool,
}

async fn get_autostart() -> Json<Autostart> {
    Json(Autostart { enabled: tokio::task::spawn_blocking(crate::autostart::enabled).await.unwrap_or(false) })
}

async fn put_autostart(Json(body): Json<Autostart>) -> ApiResult<StatusCode> {
    tokio::task::spawn_blocking(move || crate::autostart::set(body.enabled))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e))?;
    tracing::info!(enabled = body.enabled, "start at sign-in changed");
    Ok(StatusCode::NO_CONTENT)
}

async fn get_joined() -> ApiResult<Json<Vec<wsm_hub::store::AgentToken>>> {
    Ok(Json(pairing::open_store()?.agent_tokens()?))
}

#[derive(Deserialize)]
struct JoinBody {
    name: String,
}

#[derive(Serialize)]
struct JoinView {
    name: String,
    command: String,
}

async fn post_joined(State(state): State<Arc<AgentState>>, Json(body): Json<JoinBody>) -> ApiResult<Json<JoinView>> {
    let mut config = state.config();
    let (join, changed) = tokio::task::block_in_place(|| pairing::create_join(&mut config, &body.name))?;
    if changed {
        let url = config.hub.public_url.clone();
        state.update(|c| c.hub.public_url = url)?;
    }
    tracing::info!(name = %join.name, "join token created for a new workstation");
    Ok(Json(JoinView { name: join.name, command: join.command }))
}

async fn delete_joined(Path(id): Path<String>) -> ApiResult<StatusCode> {
    if !pairing::open_store()?.revoke_agent_token(&id)? {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such workstation".into()));
    }
    tracing::info!(%id, "joined workstation removed");
    Ok(StatusCode::NO_CONTENT)
}

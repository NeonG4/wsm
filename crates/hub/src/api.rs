//! Phone-facing REST API.
//!
//! Phones authenticate with `Authorization: Bearer <device token>`, obtained by redeeming a
//! one-time pairing code at `POST /api/pair`.

use std::borrow::Cow;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use wsm_protocol::{
    AgentToHub, AlertPrefs, CaptureSource, CommandOutput, Control, ControlGroup, DirListing, HubToAgent,
    CommandRun, LaunchableApp, Location, MAX_FILE_BYTES, NewSchedule, Schedule, ScheduledAction, ProcessInfo, ServiceAction, ServiceInfo, ServiceKind, WorkstationView, now_ms,
};

use crate::alerts::AlertEvent;
use crate::state::{Hub, RequestError};
use crate::store::{Device, PushSubscription};

#[derive(Debug)]
pub struct ApiError(pub(crate) StatusCode, pub(crate) Cow<'static, str>);

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: impl Into<Cow<'static, str>>) -> Self {
        Self(status, message.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!("internal error: {e:#}");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

impl From<RequestError> for ApiError {
    fn from(e: RequestError) -> Self {
        match e {
            RequestError::UnknownWorkstation => ApiError::new(StatusCode::NOT_FOUND, "no such workstation"),
            RequestError::Offline => ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "the workstation is offline"),
            RequestError::Timeout => {
                ApiError::new(StatusCode::GATEWAY_TIMEOUT, "the workstation didn't answer in time")
            }
        }
    }
}

const UNAUTHORIZED: ApiError = ApiError(StatusCode::UNAUTHORIZED, Cow::Borrowed("unauthorized"));

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")
}

/// Like `require_device`, but only for the phone app itself (not a Shortcuts key): pairing,
/// Face ID, notifications, keys and schedules are managed from the app.
pub(crate) fn require_phone(hub: &Hub, headers: &HeaderMap) -> Result<Device, ApiError> {
    let device = require_device(hub, headers)?;
    if device.via_key.is_some() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Shortcuts keys can't do this; use the app"));
    }
    Ok(device)
}

/// Resolve the caller from its bearer token: the phone app's token, or one of its Shortcuts keys.
pub(crate) fn require_device(hub: &Hub, headers: &HeaderMap) -> Result<Device, ApiError> {
    let token = bearer(headers).ok_or(UNAUTHORIZED)?;
    let device = if token.starts_with("wsmk_") { hub.store.authenticate_key(token)? } else { hub.store.authenticate(token)? };
    device.ok_or(UNAUTHORIZED)
}

/// How the caller appears in activity logs: "iPhone", or "iPhone (Shortcuts: Siri)".
pub(crate) fn caller_name(device: &Device) -> String {
    match &device.via_key {
        Some(key) => format!("{} (Shortcuts: {})", device.name, key.name),
        None => device.name.clone(),
    }
}

pub(crate) fn require_workstation(hub: &Hub, id: &str) -> Result<WorkstationView, ApiError> {
    hub.view(id).ok_or(ApiError::new(StatusCode::NOT_FOUND, "no such workstation"))
}

/// An agent answered with something other than what was asked for.
pub(crate) fn unexpected(answer: AgentToHub) -> ApiError {
    match answer {
        // The agent refused (e.g. the toggle was switched off a moment ago).
        AgentToHub::Error { message, .. } => ApiError::new(StatusCode::FORBIDDEN, message),
        other => {
            tracing::warn!(?other, "unexpected answer from agent");
            ApiError::new(StatusCode::BAD_GATEWAY, "unexpected answer from the workstation")
        }
    }
}

#[derive(Deserialize)]
pub struct PairRequest {
    code: String,
    device_name: String,
}

#[derive(Serialize)]
pub struct PairResponse {
    token: String,
    device: Device,
}

pub async fn pair(
    State(hub): State<Arc<Hub>>,
    Json(req): Json<PairRequest>,
) -> Result<Json<PairResponse>, ApiError> {
    match hub.store.redeem_pairing_code(&req.code, &req.device_name)? {
        Some((device, token)) => {
            tracing::info!(device = %device.name, id = %device.id, "phone paired");
            Ok(Json(PairResponse { token, device }))
        }
        None => {
            tracing::warn!("rejected pairing attempt: wrong, used, or expired code");
            hub.record_pairing_failure()?;
            Err(ApiError::new(StatusCode::UNAUTHORIZED, "invalid or expired code"))
        }
    }
}

pub async fn me(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Device>, ApiError> {
    Ok(Json(require_device(&hub, &headers)?))
}

/// The phone unpairs itself.
pub async fn unpair(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let device = require_phone(&hub, &headers)?;
    hub.store.revoke_device(&device.id)?;
    tracing::info!(device = %device.name, "phone unpaired itself");
    Ok(StatusCode::NO_CONTENT)
}

pub async fn workstations(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
) -> Result<Json<Vec<WorkstationView>>, ApiError> {
    require_device(&hub, &headers)?;
    Ok(Json(hub.snapshot()))
}

pub async fn processes(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<ProcessInfo>>, ApiError> {
    require_device(&hub, &headers)?;
    // The agent enforces this too; checking here gives a clear error without a round trip.
    if !require_workstation(&hub, &id)?.capabilities.processes.can_read() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "the process list is turned off on this workstation"));
    }
    match hub.request(&id, |request_id| HubToAgent::ListProcesses { request_id }).await? {
        AgentToHub::ProcessList { processes, .. } => Ok(Json(processes)),
        other => Err(unexpected(other)),
    }
}

pub async fn kill_process(
    State(hub): State<Arc<Hub>>,
    Path((id, pid)): Path<(String, u32)>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    let ws = require_workstation(&hub, &id)?;
    if !ws.capabilities.processes.can_write() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "ending processes is turned off on this workstation"));
    }
    match hub.request(&id, |request_id| HubToAgent::KillProcess { request_id, pid }).await? {
        AgentToHub::KillResult { result: Ok(()), .. } => {
            tracing::info!(device = %device.name, workstation = %ws.info.name, pid, "phone ended a process");
            Ok(StatusCode::NO_CONTENT)
        }
        AgentToHub::KillResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

pub async fn control(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(control): Json<Control>,
) -> Result<StatusCode, ApiError> {
    let device = require_device(&hub, &headers)?;
    perform_control(&hub, &device, &id, control).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Check and send a control. Shared by the app API and the Siri routes.
pub(crate) async fn perform_control(hub: &Hub, device: &Device, id: &str, control: Control) -> Result<(), ApiError> {
    control.validate().map_err(|m| ApiError::new(StatusCode::BAD_REQUEST, m))?;
    if control.group() == ControlGroup::Power {
        require_face_id(hub, device)?;
    }
    let ws = require_workstation(hub, id)?;
    if !control.allowed_by(&ws.capabilities) {
        let which = match control.group() {
            ControlGroup::Power => "Power controls are",
            ControlGroup::Quick => "Quick controls are",
            ControlGroup::Media => "Media controls are",
        };
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("{which} turned off on this workstation (tray icon → Open settings)."),
        ));
    }
    let what = control.describe();
    let answer = hub
        .request(id, |request_id| HubToAgent::Control {
            request_id,
            control: control.clone(),
            requested_by: Some(caller_name(device)),
        })
        .await?;
    match answer {
        AgentToHub::ControlResult { result: Ok(()), .. } => {
            tracing::info!(device = %caller_name(device), workstation = %ws.info.name, "phone control: {what}");
            hub.after_control(id, &control);
            Ok(())
        }
        AgentToHub::ControlResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

#[derive(Serialize)]
pub struct WatchResponse {
    name: String,
}

/// "Notify me when this process ends."
pub async fn watch_process(
    State(hub): State<Arc<Hub>>,
    Path((id, pid)): Path<(String, u32)>,
    headers: HeaderMap,
) -> Result<Json<WatchResponse>, ApiError> {
    let device = require_device(&hub, &headers)?;
    if !require_workstation(&hub, &id)?.capabilities.processes.can_read() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "the process list is turned off on this workstation"));
    }
    match hub.request(&id, |request_id| HubToAgent::WatchProcess { request_id, pid }).await? {
        AgentToHub::WatchResult { result: Ok(name), .. } => {
            hub.add_watch(&id, pid, &device.id);
            tracing::info!(device = %device.name, pid, %name, "watching a process");
            Ok(Json(WatchResponse { name }))
        }
        AgentToHub::WatchResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

#[derive(Serialize)]
pub struct PushKey {
    public_key: String,
}

pub async fn push_key(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<PushKey>, ApiError> {
    require_device(&hub, &headers)?;
    let push = hub.push.get().ok_or(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "push isn't available"))?;
    Ok(Json(PushKey { public_key: push.public_b64.clone() }))
}

#[derive(Deserialize)]
pub struct SubscriptionKeys {
    p256dh: String,
    auth: String,
}

#[derive(Deserialize)]
pub struct SubscribeRequest {
    endpoint: String,
    keys: SubscriptionKeys,
}

/// Push endpoints from Apple, Google, Mozilla and Microsoft only, so a paired phone can't
/// point the hub (which sits inside your network) at arbitrary URLs.
fn is_push_service(endpoint: &str) -> bool {
    const HOSTS: [&str; 4] = ["push.apple.com", "fcm.googleapis.com", "push.services.mozilla.com", "notify.windows.com"];
    let Some(rest) = endpoint.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.contains(['@', ':']) {
        return false;
    }
    let host = host.to_ascii_lowercase();
    HOSTS.iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

pub async fn push_subscribe(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(req): Json<SubscribeRequest>,
) -> Result<StatusCode, ApiError> {
    let device = require_phone(&hub, &headers)?;
    // Only real push services; never let a phone make the hub call arbitrary URLs.
    if !is_push_service(&req.endpoint) || req.endpoint.len() > 1024 || req.keys.p256dh.len() > 200 || req.keys.auth.len() > 100 {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "that doesn't look like a push subscription"));
    }
    hub.store.add_subscription(&PushSubscription {
        device_id: device.id.clone(),
        endpoint: req.endpoint,
        p256dh: req.keys.p256dh,
        auth: req.keys.auth,
    })?;
    hub.alert(AlertEvent::Refresh);
    tracing::info!(device = %device.name, "phone turned on notifications");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct UnsubscribeRequest {
    endpoint: String,
}

pub async fn push_unsubscribe(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(req): Json<UnsubscribeRequest>,
) -> Result<StatusCode, ApiError> {
    let device = require_phone(&hub, &headers)?;
    hub.store.remove_subscription(&req.endpoint, Some(&device.id))?;
    hub.alert(AlertEvent::Refresh);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn push_test(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let device = require_phone(&hub, &headers)?;
    hub.alert(AlertEvent::Test { device_id: device.id });
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_alerts(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<AlertPrefs>, ApiError> {
    let device = require_device(&hub, &headers)?;
    Ok(Json(hub.store.prefs(&device.id)?))
}

pub async fn put_alerts(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(prefs): Json<AlertPrefs>,
) -> Result<Json<AlertPrefs>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    let prefs = prefs.sanitized();
    hub.store.set_prefs(&device.id, &prefs)?;
    hub.alert(AlertEvent::Refresh);
    Ok(Json(prefs))
}

#[derive(Serialize)]
pub struct WatchdogInfo {
    url: Option<String>,
}

pub async fn watchdog_info(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<WatchdogInfo>, ApiError> {
    require_device(&hub, &headers)?;
    let url = hub.config.watchdog.as_ref().and_then(|rx| rx.borrow().as_ref().map(|w| w.url.clone()));
    Ok(Json(WatchdogInfo { url }))
}

#[derive(Deserialize)]
pub struct CaptureQuery {
    #[serde(default = "default_capture_width")]
    max_width: u32,
}

fn default_capture_width() -> u32 {
    1280
}

/// A JPEG of the workstation's screen or camera.
#[derive(Deserialize)]
pub struct CursorQuery {
    #[serde(default = "default_cursor_radius")]
    radius: u32,
    #[serde(default = "default_cursor_width")]
    max_width: u32,
}

fn default_cursor_radius() -> u32 {
    150
}

fn default_cursor_width() -> u32 {
    480
}

/// A close-up JPEG of the screen around the pointer. The pointer's position in it comes in the
/// `x-cursor` header as "x,y" fractions (the pointer itself isn't in screenshots).
pub async fn cursor(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    Query(q): Query<CursorQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    require_cap(&hub, &id, |c| c.screen.can_read(), "The screen view is")?;
    let answer = hub
        .request(&id, |request_id| HubToAgent::CaptureCursor {
            request_id,
            radius: q.radius,
            max_width: q.max_width.clamp(120, 1200),
            requested_by: Some(caller_name(&device)),
        })
        .await?;
    match answer {
        AgentToHub::CursorResult { result: Ok(shot), .. } => {
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(shot.image.jpeg_base64)
                .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "the workstation sent a broken image"))?;
            Ok((
                [
                    (header::CONTENT_TYPE, "image/jpeg".to_string()),
                    (header::CACHE_CONTROL, "no-store".to_string()),
                    (header::HeaderName::from_static("x-cursor"), format!("{:.4},{:.4}", shot.x, shot.y)),
                ],
                bytes,
            )
                .into_response())
        }
        AgentToHub::CursorResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

pub async fn capture(
    State(hub): State<Arc<Hub>>,
    Path((id, source)): Path<(String, String)>,
    Query(q): Query<CaptureQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    let source = match source.as_str() {
        "screen" => CaptureSource::Screen,
        "camera" => CaptureSource::Camera,
        _ => return Err(ApiError::new(StatusCode::NOT_FOUND, "unknown capture source")),
    };
    let caps = require_workstation(&hub, &id)?.capabilities;
    let allowed = match source {
        CaptureSource::Screen => caps.screen.can_read(),
        CaptureSource::Camera => caps.camera.can_read(),
    };
    if !allowed {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "that view is turned off on this workstation"));
    }
    let answer = hub
        .request(&id, |request_id| HubToAgent::Capture {
            request_id,
            source,
            max_width: q.max_width.clamp(320, 3840),
            requested_by: Some(device.name.clone()),
            hide_hud: false,
        })
        .await?;
    match answer {
        AgentToHub::CaptureResult { result: Ok(img), .. } => {
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(img.jpeg_base64)
                .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "the workstation sent a broken image"))?;
            Ok((
                [
                    (header::CONTENT_TYPE, "image/jpeg".to_string()),
                    (header::CACHE_CONTROL, "no-store".to_string()),
                    (header::HeaderName::from_static("x-image-size"), format!("{}x{}", img.width, img.height)),
                ],
                bytes,
            )
                .into_response())
        }
        AgentToHub::CaptureResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

fn require_launch(hub: &Hub, id: &str, write: bool) -> Result<(), ApiError> {
    let apps = require_workstation(hub, id)?.capabilities.launch_apps;
    if if write { apps.can_write() } else { apps.can_read() } {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::FORBIDDEN, "opening apps is turned off on this workstation (tray icon → Open settings)"))
    }
}

pub async fn list_apps(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<LaunchableApp>>, ApiError> {
    require_device(&hub, &headers)?;
    require_launch(&hub, &id, false)?;
    match hub.request(&id, |request_id| HubToAgent::ListApps { request_id }).await? {
        AgentToHub::AppList { result: Ok(apps), .. } => Ok(Json(apps)),
        AgentToHub::AppList { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

#[derive(Deserialize)]
pub struct LaunchRequest {
    id: String,
}

#[derive(Serialize)]
pub struct LaunchResponse {
    name: String,
}

pub async fn launch_app(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<LaunchRequest>,
) -> Result<Json<LaunchResponse>, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_launch(&hub, &id, true)?;
    if req.id.len() > 1024 {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "that app id is too long"));
    }
    let answer = hub
        .request(&id, |request_id| HubToAgent::LaunchApp { request_id, id: req.id, requested_by: Some(device.name.clone()) })
        .await?;
    match answer {
        AgentToHub::LaunchResult { result: Ok(name), .. } => {
            tracing::info!(device = %device.name, "phone opened app {name}");
            Ok(Json(LaunchResponse { name }))
        }
        AgentToHub::LaunchResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

pub async fn location(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Location>, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    if !require_workstation(&hub, &id)?.capabilities.location.can_read() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "location is turned off on this workstation (tray icon → Open settings)"));
    }
    let answer = hub
        .request(&id, |request_id| HubToAgent::GetLocation { request_id, requested_by: Some(device.name.clone()) })
        .await?;
    match answer {
        AgentToHub::LocationResult { result: Ok(location), .. } => Ok(Json(location)),
        AgentToHub::LocationResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

fn require_cap(hub: &Hub, id: &str, on: impl Fn(&wsm_protocol::Capabilities) -> bool, what: &str) -> Result<(), ApiError> {
    if on(&require_workstation(hub, id)?.capabilities) {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::FORBIDDEN, format!("{what} turned off on this workstation (tray icon → Open settings)")))
    }
}

/// Saved commands run for up to 2 minutes on the workstation.
const SLOW_REQUEST: std::time::Duration = std::time::Duration::from_secs(135);

#[derive(Deserialize, Default)]
pub struct CommandListQuery {
    /// Answer with each command's `{{parameters}}` too.
    #[serde(default)]
    detail: bool,
}

#[derive(Serialize)]
pub struct CommandInfo {
    name: String,
    params: Vec<String>,
}

/// Saved command names (`?detail=1`: with the values each one asks for).
pub async fn list_commands(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    Query(q): Query<CommandListQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_device(&hub, &headers)?;
    require_cap(&hub, &id, |c| c.commands.can_read(), "Quick commands are")?;
    match hub.request(&id, |request_id| HubToAgent::ListCommands { request_id }).await? {
        AgentToHub::CommandList { commands, mut params, .. } if q.detail => Ok(Json(
            commands
                .into_iter()
                .map(|name| CommandInfo { params: params.remove(&name).unwrap_or_default(), name })
                .collect::<Vec<_>>(),
        )
        .into_response()),
        AgentToHub::CommandList { commands, .. } => Ok(Json(commands).into_response()),
        other => Err(unexpected(other)),
    }
}

#[derive(Deserialize)]
pub struct RunCommandRequest {
    name: String,
    /// Values for the command's `{{parameters}}`.
    #[serde(default)]
    args: std::collections::BTreeMap<String, String>,
}

/// What's playing on the workstation, and its volume.
pub async fn media(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<wsm_protocol::MediaInfo>, ApiError> {
    require_device(&hub, &headers)?;
    require_cap(&hub, &id, |c| c.media.can_read(), "Media is")?;
    match hub.request(&id, |request_id| HubToAgent::GetMedia { request_id }).await? {
        AgentToHub::MediaResult { result: Ok(info), .. } => Ok(Json(info)),
        AgentToHub::MediaResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

/// Start a saved command in the background; the phone gets a push when it ends.
pub async fn start_command(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<RunCommandRequest>,
) -> Result<Json<CommandRun>, ApiError> {
    let device = require_device(&hub, &headers)?;
    Ok(Json(start_command_for(&hub, &device, &id, &req.name, req.args).await?))
}

/// Start a saved command in the background for this caller (who gets the "finished" push).
pub(crate) async fn start_command_for(
    hub: &Hub,
    device: &Device,
    id: &str,
    name: &str,
    args: std::collections::BTreeMap<String, String>,
) -> Result<CommandRun, ApiError> {
    require_face_id(hub, device)?;
    require_cap(hub, id, |c| c.commands.can_write(), "Quick commands are")?;
    let run = hub.runs.start(id, name, &device.id);
    let answer = hub
        .request(id, |request_id| HubToAgent::RunCommand {
            request_id,
            name: name.to_string(),
            requested_by: Some(caller_name(device)),
            background_run: Some(run.id),
            args,
        })
        .await;
    match answer {
        Ok(AgentToHub::CommandResult { result: Ok(_), .. }) => Ok(run),
        Ok(AgentToHub::CommandResult { result: Err(message), .. }) => {
            hub.runs.forget(run.id);
            Err(ApiError::new(StatusCode::CONFLICT, message))
        }
        Ok(other) => {
            hub.runs.forget(run.id);
            Err(unexpected(other))
        }
        Err(e) => {
            hub.runs.forget(run.id);
            Err(e.into())
        }
    }
}

pub async fn command_runs(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<CommandRun>>, ApiError> {
    require_device(&hub, &headers)?;
    require_cap(&hub, &id, |c| c.commands.any(), "Quick commands are")?;
    Ok(Json(hub.runs.list(&id)))
}

pub async fn run_command(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<RunCommandRequest>,
) -> Result<Json<CommandOutput>, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    require_cap(&hub, &id, |c| c.commands.can_write(), "Quick commands are")?;
    let answer = hub
        .request_with_timeout(
            &id,
            |request_id| HubToAgent::RunCommand {
                request_id,
                name: req.name,
                requested_by: Some(device.name.clone()),
                background_run: None,
                args: req.args,
            },
            SLOW_REQUEST,
        )
        .await?;
    match answer {
        AgentToHub::CommandResult { result: Ok(output), .. } => Ok(Json(output)),
        AgentToHub::CommandResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

pub async fn list_services(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<ServiceInfo>>, ApiError> {
    require_device(&hub, &headers)?;
    require_cap(&hub, &id, |c| c.services.can_read(), "Services are")?;
    let answer = hub.request_with_timeout(&id, |request_id| HubToAgent::ListServices { request_id }, SLOW_REQUEST).await?;
    match answer {
        AgentToHub::ServiceList { result: Ok(list), .. } => Ok(Json(list)),
        AgentToHub::ServiceList { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

#[derive(Deserialize)]
pub struct ServiceActionRequest {
    kind: ServiceKind,
    id: String,
    action: ServiceAction,
}

pub async fn service_action(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<ServiceActionRequest>,
) -> Result<StatusCode, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    require_cap(&hub, &id, |c| c.services.can_write(), "Services are")?;
    if req.id.len() > 512 {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "that service id is too long"));
    }
    let answer = hub
        .request_with_timeout(
            &id,
            |request_id| HubToAgent::ServiceAction {
                request_id,
                kind: req.kind,
                id: req.id,
                action: req.action,
                requested_by: Some(device.name.clone()),
            },
            SLOW_REQUEST,
        )
        .await?;
    match answer {
        AgentToHub::ServiceResult { result: Ok(()), .. } => Ok(StatusCode::NO_CONTENT),
        AgentToHub::ServiceResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

#[derive(Deserialize)]
pub struct PathQuery {
    #[serde(default)]
    path: String,
}

pub async fn list_dir(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
    headers: HeaderMap,
) -> Result<Json<DirListing>, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    require_cap(&hub, &id, |c| c.files.can_read(), "Files are")?;
    match hub.request(&id, |request_id| HubToAgent::ListDir { request_id, path: q.path }).await? {
        AgentToHub::DirResult { result: Ok(listing), .. } => Ok(Json(listing)),
        AgentToHub::DirResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

/// Raw file bytes, as a download.
pub async fn download(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    require_cap(&hub, &id, |c| c.files.can_read(), "Files are")?;
    let answer = hub
        .request_with_timeout(
            &id,
            |request_id| HubToAgent::ReadFile { request_id, path: q.path, requested_by: Some(device.name.clone()) },
            SLOW_REQUEST,
        )
        .await?;
    match answer {
        AgentToHub::FileResult { result: Ok(file), .. } => {
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(file.data_base64)
                .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "the workstation sent a broken file"))?;
            // RFC 5987 filename so non-ASCII names survive.
            let encoded: String = file
                .name
                .bytes()
                .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
                .collect();
            Ok((
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                    (header::CONTENT_DISPOSITION, format!("attachment; filename*=UTF-8''{encoded}")),
                    (header::CACHE_CONTROL, "no-store".to_string()),
                ],
                bytes,
            )
                .into_response())
        }
        AgentToHub::FileResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

#[derive(Deserialize)]
pub struct UploadQuery {
    #[serde(default)]
    dir: String,
    name: String,
}

#[derive(Serialize)]
pub struct UploadResponse {
    saved_as: String,
}

pub async fn upload(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    Query(q): Query<UploadQuery>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<UploadResponse>, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    require_cap(&hub, &id, |c| c.files.can_write(), "Files are")?;
    if body.len() as u64 > MAX_FILE_BYTES {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "that file is too big (limit 25 MB)"));
    }
    use base64::Engine;
    let data_base64 = base64::engine::general_purpose::STANDARD.encode(&body);
    let answer = hub
        .request_with_timeout(
            &id,
            |request_id| HubToAgent::WriteFile {
                request_id,
                dir: q.dir,
                name: q.name,
                data_base64,
                requested_by: Some(device.name.clone()),
            },
            SLOW_REQUEST,
        )
        .await?;
    match answer {
        AgentToHub::WriteResult { result: Ok(saved_as), .. } => Ok(Json(UploadResponse { saved_as })),
        AgentToHub::WriteResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

#[derive(Serialize, Deserialize)]
pub struct ClipboardText {
    text: Option<String>,
}

#[derive(Deserialize)]
pub struct HudSwitch {
    on: bool,
}

/// Claude's HUD on this workstation: on or off, and whether it's showing.
pub async fn get_hud(State(hub): State<Arc<Hub>>, Path(id): Path<String>, headers: HeaderMap) -> Result<Json<wsm_protocol::hud::HudState>, ApiError> {
    let device = require_device(&hub, &headers)?;
    hud_request(&hub, &id, wsm_protocol::hud::HudOp::Read, &device.name).await
}

/// Turn Claude's HUD on or off on this workstation (the phone only; never Claude).
pub async fn set_hud(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<HudSwitch>,
) -> Result<Json<wsm_protocol::hud::HudState>, ApiError> {
    let device = require_device(&hub, &headers)?;
    hud_request(&hub, &id, wsm_protocol::hud::HudOp::SetEnabled { on: body.on }, &device.name).await
}

async fn hud_request(hub: &Hub, id: &str, op: wsm_protocol::hud::HudOp, by: &str) -> Result<Json<wsm_protocol::hud::HudState>, ApiError> {
    require_cap(hub, id, |c| c.hud.can_write(), "Claude's HUD is")?;
    let requested_by = by.to_string();
    match hub.request(id, |request_id| HubToAgent::Hud { request_id, op, requested_by }).await? {
        AgentToHub::HudResult { result: Ok(state), .. } => Ok(Json(state)),
        AgentToHub::HudResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

pub async fn get_clipboard(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<ClipboardText>, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    require_cap(&hub, &id, |c| c.clipboard.can_read(), "The clipboard is")?;
    match hub.request(&id, |request_id| HubToAgent::GetClipboard { request_id }).await? {
        AgentToHub::ClipboardResult { result: Ok(text), .. } => Ok(Json(ClipboardText { text })),
        AgentToHub::ClipboardResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

pub async fn set_clipboard(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ClipboardText>,
) -> Result<StatusCode, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    require_cap(&hub, &id, |c| c.clipboard.can_write(), "The clipboard is")?;
    let text = body.text.unwrap_or_default();
    match hub.request(&id, |request_id| HubToAgent::SetClipboard { request_id, text }).await? {
        AgentToHub::ClipboardResult { result: Ok(_), .. } => Ok(StatusCode::NO_CONTENT),
        AgentToHub::ClipboardResult { result: Err(message), .. } => Err(ApiError::new(StatusCode::CONFLICT, message)),
        other => Err(unexpected(other)),
    }
}

// --- Face ID (passkeys) --------------------------------------------------------------------

/// Status code the phone treats as "do a Face ID check, then retry".
const FACE_ID_NEEDED: StatusCode = StatusCode::PRECONDITION_REQUIRED;

pub(crate) fn require_face_id(hub: &Hub, device: &Device) -> Result<(), ApiError> {
    // Shortcuts can't show a Face ID prompt: a key either may do risky things or may not.
    if let Some(key) = &device.via_key {
        return if key.allow_risky {
            Ok(())
        } else {
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                format!("The Shortcuts key “{}” isn't allowed to do this. Allow risky actions for it in the app's Settings.", key.name),
            ))
        };
    }
    if hub.needs_face_id(&device.id) {
        Err(ApiError::new(FACE_ID_NEEDED, "Face ID check needed"))
    } else {
        Ok(())
    }
}

#[derive(Serialize)]
pub struct FaceIdStatus {
    registered: bool,
    credential_id: Option<String>,
    verified_secs_left: Option<u64>,
}

pub async fn faceid_status(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<FaceIdStatus>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    let key = hub.store.passkey(&device.id)?;
    use base64::Engine;
    Ok(Json(FaceIdStatus {
        registered: key.is_some(),
        credential_id: key.map(|k| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(k.credential_id)),
        verified_secs_left: hub.webauthn.verified_left(&device.id).map(|d| d.as_secs()),
    }))
}

#[derive(Serialize)]
pub struct Challenge {
    challenge: String,
}

pub async fn faceid_challenge(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Challenge>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    Ok(Json(Challenge { challenge: hub.webauthn.issue(&device.id) }))
}

#[derive(Deserialize)]
pub struct RegisterRequest {
    client_data: String,
    attestation_object: String,
}

pub async fn faceid_register(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Result<StatusCode, ApiError> {
    let device = require_phone(&hub, &headers)?;
    // Replacing an existing passkey needs the old one first.
    require_face_id(&hub, &device)?;
    let reg = crate::webauthn::verify_registration(
        &hub.webauthn,
        &device.id,
        &req.client_data,
        &req.attestation_object,
        &hub.allowed_origins(),
    )
    .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    hub.store.set_passkey(
        &device.id,
        &crate::store::Passkey { credential_id: reg.credential_id, public_key: reg.public_key, sign_count: reg.sign_count },
    )?;
    hub.webauthn.mark_verified(&device.id);
    tracing::info!(device = %device.name, "phone turned on Face ID for risky actions");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct VerifyRequest {
    client_data: String,
    authenticator_data: String,
    signature: String,
}

pub async fn faceid_verify(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(req): Json<VerifyRequest>,
) -> Result<StatusCode, ApiError> {
    let device = require_phone(&hub, &headers)?;
    let key = hub
        .store
        .passkey(&device.id)?
        .ok_or(ApiError::new(StatusCode::BAD_REQUEST, "Face ID isn't set up on this phone"))?;
    let assertion = crate::webauthn::Assertion {
        client_data: &req.client_data,
        authenticator_data: &req.authenticator_data,
        signature: &req.signature,
    };
    let count = crate::webauthn::verify_assertion(&hub.webauthn, &device.id, &key, &assertion, &hub.allowed_origins())
    .map_err(|e| ApiError::new(StatusCode::UNAUTHORIZED, e))?;
    hub.store.set_sign_count(&device.id, count)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn faceid_remove(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let device = require_phone(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    hub.store.delete_passkey(&device.id)?;
    hub.webauthn.forget(&device.id);
    tracing::info!(device = %device.name, "phone turned off Face ID");
    Ok(StatusCode::NO_CONTENT)
}

/// What phones have done on this workstation (read-only, for any paired phone).
pub async fn activity(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<String>>, ApiError> {
    require_device(&hub, &headers)?;
    require_workstation(&hub, &id)?;
    match hub.request(&id, |request_id| HubToAgent::GetActivity { request_id }).await? {
        AgentToHub::ActivityResult { lines, .. } => Ok(Json(lines)),
        other => Err(unexpected(other)),
    }
}

/// Wake-on-LAN for an offline workstation on the hub's local network.
pub async fn wake(State(hub): State<Arc<Hub>>, Path(id): Path<String>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let device = require_device(&hub, &headers)?;
    perform_wake(&hub, &device, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Send Wake-on-LAN for an offline workstation.
pub(crate) async fn perform_wake(hub: &Hub, device: &Device, id: &str) -> Result<(), ApiError> {
    let ws = require_workstation(hub, id)?;
    if ws.presence == wsm_protocol::Presence::Online {
        return Err(ApiError::new(StatusCode::CONFLICT, "it's already awake"));
    }
    if ws.info.mac_addresses.is_empty() {
        return Err(ApiError::new(StatusCode::CONFLICT, "this workstation didn't report a network adapter to wake"));
    }
    let macs = ws.info.mac_addresses.clone();
    tokio::task::spawn_blocking(move || crate::wol::wake(&macs))
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, e))?;
    tracing::info!(device = %caller_name(device), workstation = %ws.info.name, "sent Wake-on-LAN");
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Shortcuts keys (managed from the app)
// ---------------------------------------------------------------------------------------------

pub async fn list_keys(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Vec<crate::store::ApiKey>>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    Ok(Json(hub.store.api_keys(&device.id)?))
}

#[derive(Deserialize)]
pub struct NewKey {
    name: String,
    #[serde(default)]
    allow_risky: bool,
}

#[derive(Serialize)]
pub struct CreatedKey {
    key: crate::store::ApiKey,
    /// Shown once; only its hash is kept.
    token: String,
}

pub async fn create_key(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(new): Json<NewKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    // A key that skips Face ID is only made after a Face ID check.
    if new.allow_risky {
        require_face_id(&hub, &device)?;
    }
    let (key, token) = hub
        .store
        .create_api_key(&device.id, &new.name, new.allow_risky)
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, e.to_string()))?;
    tracing::info!(device = %device.name, key = %key.name, allow_risky = key.allow_risky, "Shortcuts key created");
    Ok(Json(CreatedKey { key, token }))
}

pub async fn delete_key(State(hub): State<Arc<Hub>>, Path(id): Path<String>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let device = require_phone(&hub, &headers)?;
    if hub.store.revoke_api_key(&device.id, &id)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "no such key"))
    }
}

// ---------------------------------------------------------------------------------------------
// Schedules
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ScheduleQuery {
    workstation: Option<String>,
}

pub async fn list_schedules(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<ScheduleQuery>,
) -> Result<Json<Vec<Schedule>>, ApiError> {
    require_device(&hub, &headers)?;
    let mut list = hub.store.schedules()?;
    if let Some(ws) = q.workstation {
        list.retain(|s| s.workstation_id == ws);
    }
    Ok(Json(list))
}

/// Check and save a new schedule. Shared by the phone API and the assistant.
pub fn create_schedule_for(hub: &Hub, device: &Device, new: NewSchedule) -> Result<Schedule, ApiError> {
    new.action.validate().map_err(|m| ApiError::new(StatusCode::BAD_REQUEST, m))?;
    new.when.validate().map_err(|m| ApiError::new(StatusCode::BAD_REQUEST, m))?;
    let ws = require_workstation(hub, &new.workstation_id)?;
    if !new.action.allowed_by(&ws.capabilities) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "that action is turned off on this workstation (tray icon → Open settings)",
        ));
    }
    if matches!(new.action, ScheduledAction::Wake) && (ws.info.is_primary || ws.info.mac_addresses.is_empty()) {
        return Err(ApiError::new(StatusCode::CONFLICT, "this workstation can't be woken by the hub"));
    }
    let now = now_ms();
    let next_run_ms = crate::scheduler::next_run(&new.when, now);
    if next_run_ms.is_none() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "that time has already passed"));
    }
    if hub.store.schedules()?.len() >= wsm_protocol::schedule::MAX_SCHEDULES {
        return Err(ApiError::new(StatusCode::CONFLICT, "there are too many schedules; delete some first"));
    }
    let label: String = new
        .label
        .map(|l| l.trim().chars().take(wsm_protocol::schedule::MAX_LABEL).collect::<String>())
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| new.action.describe());
    let schedule = Schedule {
        id: crate::store::Store::new_id(),
        workstation_id: new.workstation_id,
        label,
        action: new.action,
        when: new.when,
        notify: new.notify,
        enabled: true,
        created_by: device.id.clone(),
        created_by_name: device.name.clone(),
        created_ms: now,
        next_run_ms,
        last_run_ms: None,
        last_ok: None,
        last_result: None,
    };
    hub.store.save_schedule(&schedule)?;
    hub.schedules_updated();
    tracing::info!(device = %device.name, workstation = %ws.info.name, label = %schedule.label, "schedule created");
    Ok(schedule)
}

pub async fn create_schedule(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(new): Json<NewSchedule>,
) -> Result<Json<Schedule>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    // Setting up something that would need Face ID right now needs it now too.
    if new.action.is_risky() {
        require_face_id(&hub, &device)?;
    }
    Ok(Json(create_schedule_for(&hub, &device, new)?))
}

#[derive(Deserialize)]
pub struct SchedulePatch {
    enabled: bool,
}

pub async fn patch_schedule(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(patch): Json<SchedulePatch>,
) -> Result<Json<Schedule>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    let current = hub.store.schedule(&id)?.ok_or(ApiError::new(StatusCode::NOT_FOUND, "no such schedule"))?;
    if patch.enabled && current.action.is_risky() {
        require_face_id(&hub, &device)?;
    }
    let next = if patch.enabled { crate::scheduler::next_run(&current.when, now_ms()) } else { current.next_run_ms };
    if patch.enabled && next.is_none() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "that time has already passed"));
    }
    let updated = hub
        .store
        .update_schedule(&id, |s| {
            s.enabled = patch.enabled;
            s.next_run_ms = next;
        })?
        .ok_or(ApiError::new(StatusCode::NOT_FOUND, "no such schedule"))?;
    hub.schedules_updated();
    Ok(Json(updated))
}

pub async fn delete_schedule(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    require_phone(&hub, &headers)?;
    if hub.store.delete_schedule(&id)? {
        hub.schedules_updated();
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "no such schedule"))
    }
}

// ---------------------------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------------------------

#[derive(Serialize)]
pub struct AssistantInfo {
    enabled: bool,
    model: Option<String>,
}

pub async fn assistant_info(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<AssistantInfo>, ApiError> {
    require_device(&hub, &headers)?;
    let cfg = hub.assistant_config();
    Ok(Json(AssistantInfo { enabled: cfg.is_some(), model: cfg.map(|c| c.model) }))
}

// ---------------------------------------------------------------------------------------------
// Background agents
// ---------------------------------------------------------------------------------------------

pub async fn list_agents(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Vec<crate::agents::AgentRun>>, ApiError> {
    require_device(&hub, &headers)?;
    Ok(Json(hub.agents.list(&hub)))
}

pub async fn get_agent(State(hub): State<Arc<Hub>>, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<crate::agents::AgentRun>, ApiError> {
    require_device(&hub, &headers)?;
    hub.agents.get(&hub, &id).map(Json).ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such agent"))
}

#[derive(Deserialize)]
pub struct NewAgent {
    #[serde(default)]
    title: String,
    task: String,
    /// The phone's time zone (for "this morning", "at 9").
    #[serde(default)]
    tz: Option<String>,
}

/// The first few words of a task, for an agent started without a title.
fn title_from(task: &str) -> String {
    let words: Vec<&str> = task.split_whitespace().take(6).collect();
    let t = words.join(" ");
    if task.split_whitespace().count() > 6 { format!("{t}…") } else { t }
}

pub async fn start_agent(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(new): Json<NewAgent>,
) -> Result<Json<crate::agents::AgentRun>, ApiError> {
    let device = require_device(&hub, &headers)?;
    if hub.assistant_config().is_none() {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, crate::assistant::AskError::NotSetUp.message()));
    }
    let title = if new.title.trim().is_empty() { title_from(&new.task) } else { new.title };
    let tz = new.tz.filter(|t| jiff::tz::TimeZone::get(t).is_ok()).unwrap_or_else(crate::scheduler::hub_zone_name);
    crate::agents::Agents::start(&hub, &device, &title, &new.task, tz).map(Json).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))
}

/// Stop a running agent, or forget a finished one.
pub async fn delete_agent(State(hub): State<Arc<Hub>>, headers: HeaderMap, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    require_device(&hub, &headers)?;
    if hub.agents.cancel(&hub, &id) || hub.agents.remove(&hub, &id) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "no such agent"))
    }
}

#[derive(Deserialize)]
pub struct NewMuse {
    #[serde(default)]
    nudge: String,
    /// Start a new session even if one was cut off (it stays as it was left).
    #[serde(default)]
    fresh: bool,
}

pub async fn muse_info(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<crate::muse::MuseInfo>, ApiError> {
    require_device(&hub, &headers)?;
    Ok(Json(crate::muse::info(&hub)))
}

/// The Muse button: start a session in Muse's workshop on the primary workstation.
pub async fn start_muse(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(new): Json<NewMuse>,
) -> Result<Json<crate::agents::AgentRun>, ApiError> {
    // Muse can run any program in its folder: only the app starts it, not Siri keys.
    let device = require_phone(&hub, &headers)?;
    if hub.assistant_config().is_none() {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, crate::assistant::AskError::NotSetUp.message()));
    }
    if new.nudge.chars().count() > crate::muse::MAX_NUDGE {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, format!("keep the nudge under {} characters", crate::muse::MAX_NUDGE)));
    }
    crate::agents::Agents::start_muse(&hub, &device, &new.nudge, new.fresh).map(Json).map_err(|e| ApiError::new(StatusCode::CONFLICT, e))
}

// ---------------------------------------------------------------------------------------------
// The queue
// ---------------------------------------------------------------------------------------------

pub async fn list_queue(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Vec<wsm_protocol::QueueItem>>, ApiError> {
    require_device(&hub, &headers)?;
    Ok(Json(hub.queue.items(&hub)))
}

pub async fn create_queue_item(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(new): Json<wsm_protocol::NewQueueItem>,
) -> Result<Json<wsm_protocol::QueueItem>, ApiError> {
    let device = require_device(&hub, &headers)?;
    // Queuing a risky action is as risky as doing it.
    if new.actions.iter().any(wsm_protocol::QueueAction::is_risky) {
        require_face_id(&hub, &device)?;
    }
    crate::queue::add(&hub, &device, new, false).await.map(Json).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))
}

pub async fn delete_queue_item(State(hub): State<Arc<Hub>>, headers: HeaderMap, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    require_device(&hub, &headers)?;
    match hub.queue.remove(&hub, &id).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))? {
        Some(_) => Ok(StatusCode::NO_CONTENT),
        None => Err(ApiError::new(StatusCode::NOT_FOUND, "no such item")),
    }
}

/// Claude Code sessions the workstation's hooks reported, newest first.
pub async fn claude_sessions(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<wsm_protocol::ClaudeSession>>, ApiError> {
    require_device(&hub, &headers)?;
    require_cap(&hub, &id, |c| c.claude_code.can_read(), "Claude Code activity is")?;
    Ok(Json(hub.queue.claude_sessions(&id)))
}

/// What Claude remembers about the user (the app's Memory list).
pub async fn list_memories(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Vec<crate::assistant::Memory>>, ApiError> {
    require_phone(&hub, &headers)?;
    Ok(Json(crate::assistant::memories(&hub)))
}

pub async fn delete_memory(State(hub): State<Arc<Hub>>, headers: HeaderMap, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    require_phone(&hub, &headers)?;
    match crate::assistant::forget(&hub, &id).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))? {
        Some(_) => Ok(StatusCode::NO_CONTENT),
        None => Err(ApiError::new(StatusCode::NOT_FOUND, "no such note")),
    }
}

#[derive(Deserialize)]
pub struct AskQuery {
    /// `text`: answer with just the reply as plain text (for Shortcuts' "Speak Text").
    #[serde(default)]
    format: Option<String>,
    /// Present: answer as a stream of progress lines (the app's live view).
    #[serde(default)]
    stream: Option<String>,
}

/// The question, however Shortcuts sends it: JSON `{"text": …}`, a form field `text=…`, or the
/// body as plain text.
fn parse_ask(body: &[u8]) -> crate::assistant::AskRequest {
    if let Ok(req) = serde_json::from_slice::<crate::assistant::AskRequest>(body) {
        return req;
    }
    let raw = String::from_utf8_lossy(body);
    let form_text = raw.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "text").then(|| {
            let v = v.replace('+', " ");
            percent_decode(&v)
        })
    });
    crate::assistant::AskRequest { text: form_text.unwrap_or_else(|| raw.trim().to_string()), ..Default::default() }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn ask_status(e: &crate::assistant::AskError) -> StatusCode {
    use crate::assistant::AskError;
    match e {
        AskError::NotSetUp | AskError::NoClaudeCode | AskError::NotSignedIn => StatusCode::SERVICE_UNAVAILABLE,
        AskError::Busy => StatusCode::TOO_MANY_REQUESTS,
        AskError::Failed(_) => StatusCode::BAD_GATEWAY,
    }
}

pub async fn ask_assistant(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<AskQuery>,
    body: axum::body::Bytes,
) -> Response {
    let plain = q.format.as_deref() == Some("text");
    let req = parse_ask(&body);
    let device = match require_device(&hub, &headers) {
        Ok(d) => d,
        Err(e) if plain => return crate::siri::Say::from(e).into_response(),
        Err(e) => return e.into_response(),
    };
    if q.stream.is_some() && !plain {
        return stream_answer(hub, device, req);
    }
    let result = hub.assistant.ask(&hub, &device, req, None).await;
    match (result, plain) {
        (Ok(answer), true) => (StatusCode::OK, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], answer.reply).into_response(),
        (Ok(answer), false) => Json(answer).into_response(),
        // Siri should still say something useful.
        (Err(e), true) => (StatusCode::OK, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], e.message()).into_response(),
        (Err(e), false) => ApiError::new(ask_status(&e), e.message()).into_response(),
    }
}

/// The app's live view: one JSON object per line (status, reply text as it's written, then the
/// answer or an error). The question carries on if the app goes away mid-way.
fn stream_answer(hub: Arc<Hub>, device: Device, req: crate::assistant::AskRequest) -> Response {
    use crate::assistant::Progress;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Progress>();
    tokio::spawn(async move {
        let last = match hub.assistant.ask(&hub, &device, req, Some(tx.clone())).await {
            Ok(answer) => Progress::Answer(answer),
            Err(e) => Progress::Error { status: ask_status(&e).as_u16(), message: e.message() },
        };
        let _ = tx.send(last);
    });
    let lines = futures_util::stream::unfold(rx, |mut rx| async move {
        let p = rx.recv().await?;
        let mut line = serde_json::to_string(&p).unwrap_or_default();
        line.push('\n');
        Some((Ok::<_, std::convert::Infallible>(line), rx))
    });
    (
        [
            (header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        axum::body::Body::from_stream(lines),
    )
        .into_response()
}

/// Claude's risky actions waiting for this phone's OK.
pub async fn list_pending(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Vec<crate::assistant::PendingView>>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    Ok(Json(hub.assistant.pending_for(&device.id)))
}

/// The user approves one: Face ID first, as for the app's own risky actions.
pub async fn confirm_pending(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<crate::assistant::Answer>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    require_face_id(&hub, &device)?;
    match hub.assistant.confirm(&hub, &device, &id).await {
        Ok(answer) => Ok(Json(answer)),
        Err(crate::assistant::ConfirmError::NotFound) => {
            Err(ApiError::new(StatusCode::NOT_FOUND, "That request has expired or was already handled."))
        }
        Err(crate::assistant::ConfirmError::Failed(e)) => Err(ApiError::new(StatusCode::CONFLICT, e)),
    }
}

pub async fn cancel_pending(State(hub): State<Arc<Hub>>, headers: HeaderMap, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    let device = require_phone(&hub, &headers)?;
    if hub.assistant.cancel(&device, &id) { Ok(StatusCode::NO_CONTENT) } else { Err(ApiError::new(StatusCode::NOT_FOUND, "no such request")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_titles_come_from_the_task() {
        assert_eq!(title_from("Find patterns in my CPU usage this week please"), "Find patterns in my CPU usage…");
        assert_eq!(title_from("  Check disks "), "Check disks");
    }

    #[test]
    fn questions_arrive_however_shortcuts_sends_them() {
        assert_eq!(parse_ask(br#"{"text":"lock it","tz":"UTC"}"#).text, "lock it");
        assert_eq!(parse_ask(b"text=is+it+hot%3F&other=1").text, "is it hot?");
        assert_eq!(parse_ask("  what's playing  ".as_bytes()).text, "what's playing");
        assert_eq!(parse_ask(b"text=50%25").text, "50%");
    }

    #[test]
    fn shortcuts_keys_follow_their_risky_setting_and_stay_out_of_app_only_routes() {
        let hub = Hub::new(crate::HubConfig::default(), crate::Store::open_in_memory().unwrap());
        let code = hub.store.create_pairing_code(std::time::Duration::from_secs(60)).unwrap();
        let (_, app_token) = hub.store.redeem_pairing_code(&code, "iPhone").unwrap().unwrap();
        let device = hub.store.authenticate(&app_token).unwrap().unwrap();
        let (_, careful) = hub.store.create_api_key(&device.id, "Siri", false).unwrap();
        let (_, trusted) = hub.store.create_api_key(&device.id, "Automations", true).unwrap();
        let headers = |token: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
            h
        };
        let careful_caller = require_device(&hub, &headers(&careful)).unwrap();
        let err = require_face_id(&hub, &careful_caller).unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);
        assert!(err.1.contains("Siri"));
        assert!(require_face_id(&hub, &require_device(&hub, &headers(&trusted)).unwrap()).is_ok());
        // The app's own token works everywhere; keys don't manage the app.
        assert!(require_phone(&hub, &headers(&app_token)).is_ok());
        assert_eq!(require_phone(&hub, &headers(&careful)).unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(caller_name(&careful_caller), "iPhone (Shortcuts: Siri)");
        assert_eq!(require_device(&hub, &headers("wsmk_nope")).unwrap_err().0, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn only_real_push_services() {
        assert!(is_push_service("https://web.push.apple.com/QGk3"));
        assert!(is_push_service("https://fcm.googleapis.com/fcm/send/x"));
        assert!(is_push_service("https://wns2-bl2p.notify.windows.com/w/?token=x"));
        for bad in [
            "http://web.push.apple.com/x",
            "https://169.254.169.254/latest",
            "https://evilpush.apple.com/x",
            "https://push.apple.com.evil.net/x",
            "https://web.push.apple.com@evil.net/x",
            "https://web.push.apple.com:8443/x",
            "https://localhost:7420/api",
        ] {
            assert!(!is_push_service(bad), "{bad}");
        }
    }
}

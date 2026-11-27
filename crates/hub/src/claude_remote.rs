//! Claude Code remote on the hub: what's waiting for the phone on each workstation (away
//! mode), the notifications for it, and the phone's answers going back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use wsm_protocol::claude::{MAX_REPLY, clip};
use wsm_protocol::{AskKind, ClaudeAnswer, ClaudeAsk, ClaudeSession, HubToAgent, PushNotification};

use crate::api::{ApiError, caller_name, require_device, require_face_id, require_workstation};
use crate::queue::folder_name;
use crate::state::{Hub, ToAgent};

#[derive(Default)]
pub struct ClaudeRemote {
    asks: Mutex<Vec<ClaudeAsk>>,
    away: Mutex<HashMap<String, bool>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ClaudeRemote {
    pub fn asks(&self) -> Vec<ClaudeAsk> {
        lock(&self.asks).clone()
    }

    pub fn is_away(&self, workstation_id: &str) -> bool {
        lock(&self.away).get(workstation_id).copied().unwrap_or(false)
    }

    fn take(&self, workstation_id: &str, id: &str) -> Option<ClaudeAsk> {
        let mut asks = lock(&self.asks);
        let at = asks.iter().position(|a| a.workstation_id == workstation_id && a.id == id)?;
        Some(asks.remove(at))
    }
}

/// A workstation's hook is waiting: remember it and tell the phones.
pub fn on_ask(hub: &Hub, workstation_id: &str, mut ask: ClaudeAsk) {
    if !hub.view(workstation_id).is_some_and(|w| w.capabilities.claude_remote.can_write()) {
        return;
    }
    ask.workstation_id = workstation_id.to_string();
    {
        let mut asks = lock(&hub.claude.asks);
        asks.retain(|a| !(a.workstation_id == workstation_id && a.id == ask.id));
        asks.push(ask.clone());
    }
    let ws = hub.view(workstation_id).map(|w| w.info.name).unwrap_or_else(|| "a workstation".into());
    let folder = folder_name(&ask.cwd);
    let (title, body) = match ask.kind {
        AskKind::Permission => (
            format!("Claude Code wants to use {} in {folder}", ask.tool.as_deref().unwrap_or("a tool")),
            format!("{} · on {ws}. Tap to allow or deny.", clip(&ask.detail, 200)),
        ),
        AskKind::Reply => (
            format!("Claude finished in {folder}"),
            format!("{} · on {ws}. Tap to reply.", clip(&ask.detail, 200)),
        ),
    };
    hub.broadcast(PushNotification {
        title,
        body: clip(&body, wsm_protocol::MAX_NOTIFY_BODY),
        tag: Some(format!("claude-ask:{}", ask.id)),
        url: Some("#/claude".into()),
    });
}

pub fn on_ask_ended(hub: &Hub, workstation_id: &str, id: &str) {
    hub.claude.take(workstation_id, id);
}

pub fn on_away(hub: &Hub, workstation_id: &str, away: bool) {
    lock(&hub.claude.away).insert(workstation_id.to_string(), away);
    if !away {
        lock(&hub.claude.asks).retain(|a| a.workstation_id != workstation_id);
    }
}

/// The workstation went away: its hooks were let go with it (the agent sends any still
/// waiting again when it's back).
pub fn on_disconnect(hub: &Hub, workstation_id: &str) {
    lock(&hub.claude.asks).retain(|a| a.workstation_id != workstation_id);
}

#[derive(Serialize)]
pub struct WorkstationClaude {
    id: String,
    name: String,
    online: bool,
    away: bool,
    /// The phone may answer and turn away mode on here.
    remote: bool,
    sessions: Vec<ClaudeSession>,
}

#[derive(Serialize)]
pub struct Overview {
    workstations: Vec<WorkstationClaude>,
    asks: Vec<ClaudeAsk>,
}

/// `GET /api/claude`: away mode, sessions and waiting prompts on every workstation.
pub async fn overview(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Overview>, ApiError> {
    require_device(&hub, &headers)?;
    let workstations = hub
        .snapshot()
        .into_iter()
        .filter(|w| w.capabilities.claude_code.can_read() || w.capabilities.claude_remote.can_write())
        .map(|w| WorkstationClaude {
            away: hub.claude.is_away(&w.info.id),
            remote: w.capabilities.claude_remote.can_write(),
            online: w.presence == wsm_protocol::Presence::Online,
            sessions: if w.capabilities.claude_code.can_read() { hub.queue.claude_sessions(&w.info.id) } else { Vec::new() },
            id: w.info.id,
            name: w.info.name,
        })
        .collect();
    let mut asks = hub.claude.asks();
    asks.sort_by_key(|a| a.created_ms);
    Ok(Json(Overview { workstations, asks }))
}

fn require_remote(hub: &Hub, id: &str) -> Result<(), ApiError> {
    if !require_workstation(hub, id)?.capabilities.claude_remote.can_write() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Claude Code remote is turned off on this workstation"));
    }
    Ok(())
}

/// `POST /api/claude/asks/{workstation}/{id}`: the phone's answer.
pub async fn answer(
    State(hub): State<Arc<Hub>>,
    Path((ws, id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(answer): Json<ClaudeAnswer>,
) -> Result<StatusCode, ApiError> {
    let device = require_device(&hub, &headers)?;
    answer.validate().map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    require_remote(&hub, &ws)?;
    // Letting Claude Code run a tool is as risky as running it yourself.
    if answer == ClaudeAnswer::Allow {
        require_face_id(&hub, &device)?;
    }
    let ask = hub.claude.take(&ws, &id).ok_or(ApiError::new(StatusCode::GONE, "Claude Code isn't waiting for that any more"))?;
    let msg = HubToAgent::ClaudeAnswer { id: ask.id.clone(), answer, requested_by: caller_name(&device) };
    if let Err(e) = hub.send_to_agent(&ws, ToAgent::Json(msg)).await {
        // Put it back: it's still waiting there.
        lock(&hub.claude.asks).push(ask);
        return Err(e.into());
    }
    tracing::info!(device = %caller_name(&device), "answered Claude Code from the phone");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct AwayRequest {
    away: bool,
}

/// `PUT /api/workstations/{id}/claude/away`.
pub async fn set_away(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<AwayRequest>,
) -> Result<StatusCode, ApiError> {
    let device = require_device(&hub, &headers)?;
    if req.away {
        require_remote(&hub, &id)?;
    }
    hub.send_to_agent(&id, ToAgent::Json(HubToAgent::SetClaudeAway { away: req.away, requested_by: caller_name(&device) })).await?;
    // The agent confirms with `ClaudeAway`; show it right away.
    on_away(&hub, &id, req.away);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct MessageRequest {
    session_id: String,
    text: String,
}

/// `POST /api/workstations/{id}/claude/message`: for a session, at its next stop.
pub async fn message(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<MessageRequest>,
) -> Result<StatusCode, ApiError> {
    let device = require_device(&hub, &headers)?;
    require_remote(&hub, &id)?;
    let text = req.text.trim().to_string();
    if text.is_empty() || text.chars().count() > MAX_REPLY || req.session_id.is_empty() || req.session_id.len() > 100 {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "that message is empty or too long"));
    }
    // A session waiting for a reply right now gets it as the answer.
    let waiting = hub.claude.asks().into_iter().find(|a| a.workstation_id == id && a.session_id == req.session_id && a.kind == AskKind::Reply);
    if let Some(ask) = waiting {
        hub.claude.take(&id, &ask.id);
    }
    let msg = HubToAgent::ClaudeMessage { session_id: req.session_id, text, requested_by: caller_name(&device) };
    hub.send_to_agent(&id, ToAgent::Json(msg)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// How many prompts are waiting (for the widget and Siri).
pub fn waiting_count(hub: &Hub) -> usize {
    lock(&hub.claude.asks).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_protocol::Capabilities;

    fn ask(id: &str) -> ClaudeAsk {
        ClaudeAsk {
            id: id.into(),
            kind: AskKind::Permission,
            session_id: "s".into(),
            cwd: "/src/app".into(),
            tool: Some("Bash".into()),
            detail: "npm test".into(),
            created_ms: 1,
            workstation_id: String::new(),
        }
    }

    #[test]
    fn asks_need_the_switch_and_go_with_the_workstation() {
        let hub = Hub::new(crate::HubConfig::default(), crate::Store::open_in_memory().unwrap());
        hub.connect_for_tests("off", "Off", Capabilities::default());
        on_ask(&hub, "off", ask("a"));
        assert!(hub.claude.asks().is_empty(), "ignored with Claude Code remote off");

        let mut caps = Capabilities::default();
        caps.claude_remote.write = true;
        hub.connect_for_tests("on", "On", caps);
        on_ask(&hub, "on", ask("a"));
        on_ask(&hub, "on", ask("b"));
        assert_eq!(hub.claude.asks().len(), 2);
        assert_eq!(hub.claude.asks()[0].workstation_id, "on");
        on_ask_ended(&hub, "on", "a");
        assert_eq!(hub.claude.asks().len(), 1);
        on_away(&hub, "on", true);
        assert!(hub.claude.is_away("on"));
        on_disconnect(&hub, "on");
        assert!(hub.claude.asks().is_empty());
        assert_eq!(waiting_count(&hub), 0);
    }
}

//! `/ws/agent`: one long-lived socket per workstation agent.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use wsm_protocol::{AgentToHub, HubToAgent, PROTOCOL_VERSION, term};

use crate::state::{AgentAuth, ConnId, Hub, TermEvent, ToAgent};

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn handler(ws: WebSocketUpgrade, State(hub): State<Arc<Hub>>) -> Response {
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = handle(socket, hub).await {
            tracing::warn!("agent socket error: {e:#}");
        }
    })
}

fn text(msg: &HubToAgent) -> anyhow::Result<Message> {
    Ok(Message::Text(serde_json::to_string(msg)?.into()))
}

fn outgoing(msg: ToAgent) -> anyhow::Result<Message> {
    match msg {
        ToAgent::Json(m) => text(&m),
        ToAgent::Binary(b) => Ok(Message::Binary(b.into())),
    }
}

async fn handle(mut socket: WebSocket, hub: Arc<Hub>) -> anyhow::Result<()> {
    let hello = tokio::time::timeout(HELLO_TIMEOUT, socket.recv()).await;
    let hello = match hello {
        Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<AgentToHub>(&t)?,
        Ok(_) => anyhow::bail!("agent closed before saying hello"),
        Err(_) => anyhow::bail!("agent did not say hello within {HELLO_TIMEOUT:?}"),
    };

    let AgentToHub::Hello { protocol_version, token, mut info, capabilities, mesh } = hello else {
        return reject(socket, "first message must be hello").await;
    };
    if protocol_version != PROTOCOL_VERSION {
        return reject(
            socket,
            &format!("protocol {protocol_version} not supported (hub speaks {PROTOCOL_VERSION})"),
        )
        .await;
    }
    let auth = hub.authorize_agent(token.as_deref());
    match &auth {
        AgentAuth::Primary => {}
        // Only the in-process agent is the primary, whatever a secondary claims.
        AgentAuth::Secondary(_) => info.is_primary = false,
        AgentAuth::Refused => {
            tracing::warn!(name = %info.name, "rejected agent with invalid token");
            return reject(socket, "unauthorized: this workstation's join token isn't valid on this hub").await;
        }
    }
    // A joined workstation can only ever be itself (no taking over another's id).
    if let Err(reason) = hub.claim_identity(&auth, &info.id) {
        tracing::warn!(name = %info.name, id = %info.id, "rejected agent: {reason}");
        return reject(socket, &reason).await;
    }

    socket.send(text(&HubToAgent::Welcome)?).await?;
    tracing::info!(name = %info.name, os = ?info.os, "agent connected");
    let mesh_member = mesh.is_some();
    if let Some(mesh) = mesh {
        let (grant, news) = hub.mesh.grant(&hub.store, &info.id, &info.name, &mesh);
        socket.send(text(&HubToAgent::MeshGrant { grant })?).await?;
        if news {
            crate::mesh::tell_members(&hub, Some(&info.id)).await;
        }
    }

    let id = info.id.clone();
    let name = info.name.clone();
    let (tx, rx) = mpsc::channel(32);
    let conn = hub.connect(info, capabilities, tx);
    if mesh_member {
        hub.mesh.member_connected(&id);
    }
    crate::queue::on_connected(hub.clone(), id.clone());

    let result = session(socket, &hub, &id, conn, rx).await;
    let graceful = matches!(result, Ok(true));
    hub.disconnect(&id, conn, graceful);
    crate::claude_remote::on_disconnect(&hub, &id);
    tracing::info!(%name, graceful, "agent disconnected");
    result.map(|_| ())
}

async fn reject(mut socket: WebSocket, reason: &str) -> anyhow::Result<()> {
    socket.send(text(&HubToAgent::Rejected { reason: reason.into() })?).await?;
    let _ = socket.close().await;
    Ok(())
}

/// Pump messages until the socket closes. Returns `true` if the agent said goodbye.
async fn session(
    socket: WebSocket,
    hub: &Arc<Hub>,
    id: &str,
    conn: ConnId,
    mut outbox: mpsc::Receiver<ToAgent>,
) -> anyhow::Result<bool> {
    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
            incoming = stream.next() => {
                let msg = match incoming {
                    None | Some(Ok(Message::Close(_))) => return Ok(false),
                    Some(Err(e)) => return Err(e.into()),
                    Some(Ok(m)) => m,
                };
                match msg {
                    Message::Text(t) => match serde_json::from_str::<AgentToHub>(&t) {
                        Ok(AgentToHub::GoingOffline) => return Ok(true),
                        Ok(m) => handle_message(hub, id, conn, m),
                        Err(e) => tracing::warn!("bad message from agent: {e}"),
                    },
                    // Terminal output, prefixed with its session id.
                    Message::Binary(frame) => {
                        hub.touch(id, conn);
                        match term::decode(&frame) {
                            Ok((session, payload)) => hub.term_event(id, session, TermEvent::Output(payload.to_vec())),
                            Err(e) => tracing::debug!("bad terminal frame from agent: {e}"),
                        }
                    }
                    // Pings/pongs count as liveness.
                    _ => hub.touch(id, conn),
                }
            }
            Some(out) = outbox.recv() => sink.send(outgoing(out)?).await?,
        }
    }
}

fn handle_message(hub: &Arc<Hub>, id: &str, conn: ConnId, msg: AgentToHub) {
    match msg {
        AgentToHub::Heartbeat => hub.touch(id, conn),
        AgentToHub::Stats { stats } => hub.update_stats(id, conn, stats),
        AgentToHub::CapabilitiesChanged { capabilities } => {
            hub.update_capabilities(id, conn, capabilities)
        }
        AgentToHub::InfoChanged { info } => hub.update_info(id, conn, info),
        // Answers to requests a phone made through the hub.
        AgentToHub::ProcessList { request_id, .. }
        | AgentToHub::KillResult { request_id, .. }
        | AgentToHub::ControlResult { request_id, .. }
        | AgentToHub::WatchResult { request_id, .. }
        | AgentToHub::CaptureResult { request_id, .. }
        | AgentToHub::CursorResult { request_id, .. }
        | AgentToHub::HudResult { request_id, .. }
        | AgentToHub::AppList { request_id, .. }
        | AgentToHub::LocationResult { request_id, .. }
        | AgentToHub::CommandList { request_id, .. }
        | AgentToHub::ActivityResult { request_id, .. }
        | AgentToHub::DirResult { request_id, .. }
        | AgentToHub::FileResult { request_id, .. }
        | AgentToHub::WriteResult { request_id, .. }
        | AgentToHub::ClipboardResult { request_id, .. }
        | AgentToHub::CommandResult { request_id, .. }
        | AgentToHub::MediaResult { request_id, .. }
        | AgentToHub::ServiceList { request_id, .. }
        | AgentToHub::ServiceResult { request_id, .. }
        | AgentToHub::LaunchResult { request_id, .. }
        | AgentToHub::TailResult { request_id, .. }
        | AgentToHub::SizesResult { request_id, .. }
        | AgentToHub::DrivesResult { request_id, .. }
        | AgentToHub::UpdatesResult { request_id, .. }
        | AgentToHub::InstallResult { request_id, .. }
        | AgentToHub::Error { request_id: Some(request_id), .. } => {
            hub.touch(id, conn);
            hub.resolve(id, request_id, msg);
        }
        AgentToHub::Error { request_id: None, message } => {
            hub.touch(id, conn);
            tracing::debug!(%message, "agent reported an error");
        }
        AgentToHub::ProcessExited { pid, name, ran_secs } => {
            hub.touch(id, conn);
            crate::queue::on_process_exit(hub, id, pid, &name, ran_secs);
            let devices = hub.take_watch(id, pid);
            if !devices.is_empty() {
                hub.alert(crate::alerts::AlertEvent::ProcessExited { id: id.to_string(), devices, name, ran_secs });
            }
        }
        AgentToHub::TermOpened { session } => {
            hub.touch(id, conn);
            hub.term_event(id, session, TermEvent::Opened);
        }
        AgentToHub::TermExited { session, code } => {
            hub.touch(id, conn);
            hub.term_event(id, session, TermEvent::Exited(code));
        }
        AgentToHub::TermFailed { session, message } => {
            hub.touch(id, conn);
            hub.term_event(id, session, TermEvent::Failed(message));
        }
        AgentToHub::ClaudeActivity { session_id, cwd, state, last_message } => {
            hub.touch(id, conn);
            crate::queue::on_claude(hub, id, session_id, cwd, state, last_message);
        }
        AgentToHub::ClaudeAsk { ask } => {
            hub.touch(id, conn);
            crate::claude_remote::on_ask(hub, id, ask);
        }
        AgentToHub::ClaudeAskEnded { id: ask } => {
            hub.touch(id, conn);
            crate::claude_remote::on_ask_ended(hub, id, &ask);
        }
        AgentToHub::ClaudeAway { away } => {
            hub.touch(id, conn);
            crate::claude_remote::on_away(hub, id, away);
        }
        AgentToHub::Notify { title, body, tag } => {
            hub.touch(id, conn);
            hub.alert(crate::alerts::AlertEvent::Message { id: id.to_string(), title, body, tag });
        }
        AgentToHub::CommandFinished { run_id, output } => {
            hub.touch(id, conn);
            if let Some((run, device)) = hub.runs.finish(id, run_id, output) {
                let ws = hub.view(id).map(|v| v.info.name).unwrap_or_else(|| "your workstation".into());
                hub.alert(crate::alerts::AlertEvent::ToDevices {
                    devices: vec![device],
                    note: crate::alerts::command_finished_note(&ws, &run),
                });
            }
        }
        AgentToHub::Hello { .. } | AgentToHub::GoingOffline => {}
    }
}

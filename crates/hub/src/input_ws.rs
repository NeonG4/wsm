//! `/ws/input/{workstation id}`: a phone's remote mouse and keyboard.
//!
//! The phone's first message is `start` (its token). After `ready`, it streams small batches
//! of input events, which are relayed to the agent without waiting for answers. The agent
//! checks its own "Mouse & keyboard" switch again for every batch.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use wsm_protocol::{CLOSE_UNAUTHORIZED, HubToAgent, InputClient, InputServer, input::validate_batch};

use crate::state::{Hub, ToAgent};

const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Error text the phone recognizes as "do a Face ID check, then reconnect".
const FACE_ID_NEEDED: &str = "FACE_ID_NEEDED";
/// Re-check the phone, its Face ID window and the workstation's switch this often.
const REVALIDATE_EVERY: Duration = Duration::from_secs(15);
const MAX_FRAME: usize = 64 * 1024;

pub async fn handler(ws: WebSocketUpgrade, Path(id): Path<String>, State(hub): State<Arc<Hub>>) -> Response {
    ws.max_message_size(MAX_FRAME).on_upgrade(move |socket| async move {
        if let Err(e) = handle(socket, hub, id).await {
            tracing::debug!("input socket closed: {e:#}");
        }
    })
}

fn status(msg: &InputServer) -> Message {
    Message::Text(serde_json::to_string(msg).expect("serializes").into())
}

async fn fail(mut socket: WebSocket, message: impl Into<String>) -> anyhow::Result<()> {
    socket.send(status(&InputServer::Error { message: message.into() })).await?;
    let _ = socket.close().await;
    Ok(())
}

/// Why this phone can't control that workstation right now, if it can't.
fn refusal(hub: &Hub, ws_id: &str) -> Option<&'static str> {
    match hub.view(ws_id) {
        None => Some("no such workstation"),
        Some(view) if !view.capabilities.input.can_write() => {
            Some("Mouse & keyboard is turned off on this workstation. Turn it on in its settings (tray icon).")
        }
        Some(view) if view.presence != wsm_protocol::Presence::Online => Some("the workstation is offline"),
        Some(_) => None,
    }
}

async fn handle(mut socket: WebSocket, hub: Arc<Hub>, ws_id: String) -> anyhow::Result<()> {
    let token = match tokio::time::timeout(START_TIMEOUT, socket.recv()).await {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<InputClient>(&t) {
            Ok(InputClient::Start { token }) => token,
            _ => return fail(socket, "expected a start message").await,
        },
        _ => return Ok(()),
    };
    let Some(device) = hub.store.authenticate(&token)? else {
        socket
            .send(Message::Close(Some(CloseFrame { code: CLOSE_UNAUTHORIZED, reason: "unauthorized".into() })))
            .await?;
        return Ok(());
    };
    if hub.needs_face_id(&device.id) {
        return fail(socket, FACE_ID_NEEDED).await;
    }
    if let Some(why) = refusal(&hub, &ws_id) {
        return fail(socket, why).await;
    }
    tracing::info!(device = %device.name, workstation = %ws_id, "remote input started");
    socket.send(status(&InputServer::Ready)).await?;

    let (mut sink, mut stream) = socket.split();
    let mut revalidate = tokio::time::interval(REVALIDATE_EVERY);
    revalidate.tick().await;
    loop {
        tokio::select! {
            incoming = stream.next() => match incoming {
                None | Some(Ok(Message::Close(_))) => break,
                Some(Err(e)) => return Err(e.into()),
                Some(Ok(Message::Text(t))) => {
                    let Ok(InputClient::Events { events }) = serde_json::from_str::<InputClient>(&t) else { continue };
                    if events.is_empty() {
                        continue;
                    }
                    if let Err(message) = validate_batch(&events) {
                        sink.send(status(&InputServer::Error { message })).await?;
                        continue;
                    }
                    let msg = HubToAgent::Input { events, requested_by: Some(device.name.clone()) };
                    if hub.send_to_agent(&ws_id, ToAgent::Json(msg)).await.is_err() {
                        sink.send(status(&InputServer::Error { message: "the workstation went offline".into() })).await?;
                        break;
                    }
                }
                Some(Ok(_)) => {}
            },
            _ = revalidate.tick() => {
                if !hub.store.device_exists(&device.id)? {
                    sink.send(Message::Close(Some(CloseFrame { code: CLOSE_UNAUTHORIZED, reason: "unpaired".into() }))).await?;
                    break;
                }
                let why = if hub.needs_face_id(&device.id) { Some(FACE_ID_NEEDED) } else { refusal(&hub, &ws_id) };
                if let Some(why) = why {
                    sink.send(status(&InputServer::Error { message: why.into() })).await?;
                    break;
                }
            }
        }
    }
    tracing::info!(device = %device.name, workstation = %ws_id, "remote input ended");
    Ok(())
}

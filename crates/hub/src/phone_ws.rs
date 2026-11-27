//! `/ws/phone`: live updates for the PWA.
//!
//! The phone's first message must be `auth` with its device token. Then it gets a full
//! `Snapshot`, followed by incremental events. The token is re-checked periodically so a
//! revoked phone is cut off within [`REVALIDATE_EVERY`].

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::broadcast::error::RecvError;
use wsm_protocol::{CLOSE_UNAUTHORIZED, HubToPhone, PhoneToHub};

use crate::state::Hub;

const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const REVALIDATE_EVERY: Duration = Duration::from_secs(30);

pub async fn handler(ws: WebSocketUpgrade, State(hub): State<Arc<Hub>>) -> Response {
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = handle(socket, hub).await {
            tracing::debug!("phone socket closed: {e:#}");
        }
    })
}

fn text(msg: &HubToPhone) -> anyhow::Result<Message> {
    Ok(Message::Text(serde_json::to_string(msg)?.into()))
}

async fn close_unauthorized(mut socket: WebSocket) -> anyhow::Result<()> {
    socket
        .send(Message::Close(Some(CloseFrame {
            code: CLOSE_UNAUTHORIZED,
            reason: "unauthorized".into(),
        })))
        .await?;
    Ok(())
}

async fn handle(mut socket: WebSocket, hub: Arc<Hub>) -> anyhow::Result<()> {
    let token = match tokio::time::timeout(AUTH_TIMEOUT, socket.recv()).await {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<PhoneToHub>(&t) {
            Ok(PhoneToHub::Auth { token }) => token,
            Err(_) => return close_unauthorized(socket).await,
        },
        _ => return close_unauthorized(socket).await,
    };
    let Some(device) = hub.store.authenticate(&token)? else {
        return close_unauthorized(socket).await;
    };
    tracing::info!(device = %device.name, "phone connected");

    let (mut sink, mut stream) = socket.split();
    // Subscribe before taking the snapshot so no event falls in between.
    let mut events = hub.subscribe();
    sink.send(text(&HubToPhone::Snapshot { workstations: hub.snapshot() })?).await?;

    let mut revalidate = tokio::time::interval(REVALIDATE_EVERY);
    revalidate.tick().await; // the first tick is immediate

    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(e) => sink.send(text(&e)?).await?,
                // Phone fell behind (slow network): resync with a fresh snapshot.
                Err(RecvError::Lagged(_)) => {
                    sink.send(text(&HubToPhone::Snapshot { workstations: hub.snapshot() })?).await?
                }
                Err(RecvError::Closed) => return Ok(()),
            },
            _ = revalidate.tick() => {
                if !hub.store.device_exists(&device.id)? {
                    tracing::info!(device = %device.name, "phone was unpaired; disconnecting");
                    sink.send(Message::Close(Some(CloseFrame {
                        code: CLOSE_UNAUTHORIZED,
                        reason: "unpaired".into(),
                    })))
                    .await?;
                    return Ok(());
                }
            }
            incoming = stream.next() => match incoming {
                None | Some(Ok(Message::Close(_))) => return Ok(()),
                Some(Err(e)) => return Err(e.into()),
                // Further phone → hub messages come in later milestones.
                Some(Ok(_)) => {}
            },
        }
    }
}

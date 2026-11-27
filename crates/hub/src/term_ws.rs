//! `/ws/term/{workstation id}`: an interactive terminal session for a phone.
//!
//! The phone's first message is `start` (token + size, and the session to resume if it had
//! one). After that, binary frames are keystrokes one way and terminal output the other;
//! `resize`, `close` and the status messages (`opened`, `exited`, `error`) are JSON text frames.
//!
//! Sessions outlive the socket: when the phone leaves the tab, locks the screen or loses the
//! connection, the shell keeps running and its recent output is kept. Coming back reattaches
//! and replays that output. A session ends when its shell exits, the phone sends `close`, or
//! nobody has looked at it for `KEEP_DETACHED`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use wsm_protocol::messages::SessionId;
use wsm_protocol::{CLOSE_UNAUTHORIZED, HubToAgent, TermClient, TermServer, term};

use crate::state::{Hub, RequestError, TermEvent, ToAgent};

const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Error text the phone recognizes as "do a Face ID check, then reconnect".
const FACE_ID_NEEDED: &str = "FACE_ID_NEEDED";
const REVALIDATE_EVERY: Duration = Duration::from_secs(30);
/// Largest single paste we forward in one frame.
const MAX_INPUT_FRAME: usize = 64 * 1024;
/// How long a session nobody is looking at keeps running.
const KEEP_DETACHED: Duration = Duration::from_secs(8 * 60 * 60);
/// Recent output kept per session, replayed when a phone comes back.
const REPLAY_BYTES: usize = 256 * 1024;
/// Output queued for a slow phone before it's detached (it gets the replay when it's back).
const PHONE_BUFFER: usize = 1024;

/// One session's state while it runs.
struct KeptSession {
    workstation: String,
    device: String,
    opened: bool,
    replay: VecDeque<u8>,
    /// The socket showing it now (its number, and where its events go).
    attached: Option<(u64, mpsc::Sender<TermEvent>)>,
    detached_at: Option<Instant>,
}

/// Terminal sessions that outlive their socket.
#[derive(Default)]
pub struct KeptTerms {
    sessions: Mutex<HashMap<SessionId, KeptSession>>,
    next_attach: std::sync::atomic::AtomicU64,
}

impl KeptTerms {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, KeptSession>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Show `session` on a new socket; returns what to replay and whether it already opened.
    fn attach(&self, session: SessionId, ws_id: &str, device_id: &str) -> Option<(u64, mpsc::Receiver<TermEvent>, Vec<u8>, bool)> {
        let mut all = self.lock();
        let s = all.get_mut(&session).filter(|s| s.workstation == ws_id && s.device == device_id)?;
        let id = self.next_attach.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(PHONE_BUFFER);
        // A socket still showing it (another tab, or one that hasn't noticed it's gone) lets go.
        if let Some((_, old)) = s.attached.replace((id, tx)) {
            let _ = old.try_send(TermEvent::Failed("This terminal was opened somewhere else.".into()));
        }
        s.detached_at = None;
        Some((id, rx, s.replay.iter().copied().collect(), s.opened))
    }

    fn detach(&self, session: SessionId, attach_id: u64) {
        if let Some(s) = self.lock().get_mut(&session)
            && s.attached.as_ref().is_some_and(|(id, _)| *id == attach_id) {
                s.attached = None;
                s.detached_at = Some(Instant::now());
            }
    }
}

/// Keep a session going: record its output and pass events to whichever socket shows it.
async fn keep(hub: Arc<Hub>, session: SessionId, mut events: mpsc::Receiver<TermEvent>) {
    let mut check = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            event = events.recv() => {
                let event = event.unwrap_or_else(|| TermEvent::Failed("The session ended.".into()));
                let ends = matches!(event, TermEvent::Exited(_) | TermEvent::Failed(_));
                let mut all = hub.kept_terms.lock();
                let Some(s) = all.get_mut(&session) else { return };
                match &event {
                    TermEvent::Output(bytes) => {
                        s.replay.extend(bytes);
                        let extra = s.replay.len().saturating_sub(REPLAY_BYTES);
                        s.replay.drain(..extra);
                    }
                    TermEvent::Opened => s.opened = true,
                    _ => {}
                }
                if let Some((_, tx)) = &s.attached
                    && tx.try_send(event).is_err() {
                        // Too slow (or gone): let it go; it gets the replay when it comes back.
                        s.attached = None;
                        s.detached_at = Some(Instant::now());
                    }
                if ends {
                    all.remove(&session);
                    return;
                }
            }
            _ = check.tick() => {
                let expired = hub.kept_terms.lock().get(&session).is_none_or(|s| s.detached_at.is_some_and(|t| t.elapsed() > KEEP_DETACHED));
                if expired {
                    hub.kept_terms.lock().remove(&session);
                    hub.close_terminal(session);
                    tracing::info!(session, "terminal ended: nobody looked at it for a while");
                    return;
                }
            }
        }
    }
}

pub async fn handler(ws: WebSocketUpgrade, Path(id): Path<String>, State(hub): State<Arc<Hub>>) -> Response {
    ws.max_message_size(MAX_INPUT_FRAME * 2).on_upgrade(move |socket| async move {
        if let Err(e) = handle(socket, hub, id).await {
            tracing::debug!("terminal socket closed: {e:#}");
        }
    })
}

fn status(msg: &TermServer) -> Message {
    Message::Text(serde_json::to_string(msg).expect("serializes").into())
}

async fn fail(mut socket: WebSocket, message: impl Into<String>) -> anyhow::Result<()> {
    socket.send(status(&TermServer::Error { message: message.into() })).await?;
    let _ = socket.close().await;
    Ok(())
}

async fn handle(mut socket: WebSocket, hub: Arc<Hub>, ws_id: String) -> anyhow::Result<()> {
    let (token, cols, rows, resume) = match tokio::time::timeout(START_TIMEOUT, socket.recv()).await {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<TermClient>(&t) {
            Ok(TermClient::Start { token, cols, rows, resume }) => (token, cols, rows, resume),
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
    let Some(view) = hub.view(&ws_id) else {
        return fail(socket, "no such workstation").await;
    };
    if !view.capabilities.terminal.can_write() {
        if let Some(s) = resume {
            // Turned off since: the session goes too.
            hub.kept_terms.lock().remove(&s);
            hub.close_terminal(s);
        }
        return fail(socket, "The terminal is turned off on this workstation. Turn it on in its settings (tray icon).")
            .await;
    }

    // Come back to the session left running, if it still is.
    let resumed = resume.and_then(|s| hub.kept_terms.attach(s, &ws_id, &device.id).map(|a| (s, a)));
    let (session, attach_id, mut events, resumed) = match resumed {
        Some((session, (attach_id, events, replay, opened))) => {
            tracing::info!(device = %device.name, workstation = %view.info.name, session, "terminal resumed");
            let _ = hub.send_to_agent(&ws_id, ToAgent::Json(HubToAgent::TermResize { session, cols, rows })).await;
            if opened {
                socket.send(status(&TermServer::Opened { session, resumed: true })).await?;
            }
            if !replay.is_empty() {
                socket.send(Message::Binary(replay.into())).await?;
            }
            (session, attach_id, events, true)
        }
        None => {
            let (session, agent_events) = match hub.open_terminal(&ws_id, cols, rows, &device.name).await {
                Ok(opened) => opened,
                Err(RequestError::Offline) => return fail(socket, "the workstation is offline").await,
                Err(_) => return fail(socket, "no such workstation").await,
            };
            hub.kept_terms.lock().insert(
                session,
                KeptSession {
                    workstation: ws_id.clone(),
                    device: device.id.clone(),
                    opened: false,
                    replay: VecDeque::new(),
                    attached: None,
                    detached_at: None,
                },
            );
            let (attach_id, events, _, _) = hub.kept_terms.attach(session, &ws_id, &device.id).expect("just added");
            tokio::spawn(keep(hub.clone(), session, agent_events));
            tracing::info!(device = %device.name, workstation = %view.info.name, session, "terminal requested");
            (session, attach_id, events, false)
        }
    };

    let ended = pump(socket, &hub, &ws_id, session, resumed, &device.id, &mut events).await;
    hub.kept_terms.detach(session, attach_id);
    match &ended {
        Ok(Ending::Close) => {
            hub.kept_terms.lock().remove(&session);
            hub.close_terminal(session);
            tracing::info!(device = %device.name, workstation = %view.info.name, session, "terminal ended");
        }
        Ok(Ending::Done) => {}
        Ok(Ending::Detached) | Err(_) => {
            tracing::info!(device = %device.name, workstation = %view.info.name, session, "terminal left running");
        }
    }
    ended.map(|_| ())
}

enum Ending {
    /// The phone left; the session keeps running.
    Detached,
    /// The session ended on its own (or was taken over).
    Done,
    /// End the session.
    Close,
}

async fn pump(
    socket: WebSocket,
    hub: &Hub,
    ws_id: &str,
    session: SessionId,
    resumed: bool,
    device_id: &str,
    events: &mut mpsc::Receiver<TermEvent>,
) -> anyhow::Result<Ending> {
    let (mut sink, mut stream) = socket.split();
    let mut revalidate = tokio::time::interval(REVALIDATE_EVERY);
    revalidate.tick().await;

    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(TermEvent::Output(bytes)) => sink.send(Message::Binary(bytes.into())).await?,
                Some(TermEvent::Opened) => sink.send(status(&TermServer::Opened { session, resumed })).await?,
                Some(TermEvent::Exited(code)) => {
                    sink.send(status(&TermServer::Exited { code })).await?;
                    return Ok(Ending::Done);
                }
                Some(TermEvent::Failed(message)) => {
                    sink.send(status(&TermServer::Error { message })).await?;
                    return Ok(Ending::Done);
                }
                // Detached for being slow: the phone reconnects and gets the replay.
                None => {
                    let _ = sink.send(Message::Close(None)).await;
                    return Ok(Ending::Detached);
                }
            },
            incoming = stream.next() => match incoming {
                None | Some(Ok(Message::Close(_))) => return Ok(Ending::Detached),
                Some(Err(e)) => return Err(e.into()),
                Some(Ok(Message::Binary(keys))) => {
                    for chunk in keys.chunks(MAX_INPUT_FRAME) {
                        let frame = ToAgent::Binary(term::encode(session, chunk));
                        if hub.send_to_agent(ws_id, frame).await.is_err() {
                            sink.send(status(&TermServer::Error { message: "the workstation went offline".into() })).await?;
                            return Ok(Ending::Close);
                        }
                    }
                }
                Some(Ok(Message::Text(t))) => match serde_json::from_str(&t) {
                    Ok(TermClient::Resize { cols, rows }) => {
                        let _ = hub.send_to_agent(ws_id, ToAgent::Json(HubToAgent::TermResize { session, cols, rows })).await;
                    }
                    Ok(TermClient::Close) => {
                        sink.send(status(&TermServer::Exited { code: None })).await?;
                        return Ok(Ending::Close);
                    }
                    _ => {}
                },
                Some(Ok(_)) => {}
            },
            _ = revalidate.tick() => {
                if !hub.store.device_exists(device_id)? {
                    sink.send(Message::Close(Some(CloseFrame { code: CLOSE_UNAUTHORIZED, reason: "unpaired".into() }))).await?;
                    return Ok(Ending::Close);
                }
            }
        }
    }
}

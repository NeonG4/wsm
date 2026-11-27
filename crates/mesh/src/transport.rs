//! WebSocket links: the `/ws/mesh/peer` route, dialing peers, and the mutual handshake.
//!
//! Handshake (both sides at once): send `Hello{cert, nonce}`; check the other's certificate
//! against the mesh key; sign the other's nonce with our node key (`Proof`); check theirs. Only
//! then does the link carry anything else.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message as AxMessage, WebSocket, WebSocketUpgrade};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message as TMessage;
use wsm_protocol::mesh::{MESH_PROTOCOL, PeerMsg};

use crate::keys::{self, random_id};
use crate::node::Node;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);

/// The node, once this workstation has a certificate (it may arrive or change while running).
#[derive(Clone, Default)]
pub struct NodeSlot(Arc<RwLock<Option<Arc<Node>>>>);

impl NodeSlot {
    pub fn get(&self) -> Option<Arc<Node>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, node: Option<Arc<Node>>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = node;
    }
}

/// `/ws/mesh/peer` and `/api/mesh/hello` (for discovery probes).
pub fn router(slot: NodeSlot) -> Router {
    Router::new().route("/ws/mesh/peer", get(peer_ws)).route("/api/mesh/hello", get(hello)).with_state(slot)
}

async fn hello(State(slot): State<NodeSlot>) -> Response {
    match slot.get() {
        Some(node) => Json(serde_json::json!({
            "id": node.id,
            "name": node.name,
            "protocol": MESH_PROTOCOL,
            "mesh_key": node.mesh_key(),
        }))
        .into_response(),
        None => (axum::http::StatusCode::SERVICE_UNAVAILABLE, "not in a mesh yet").into_response(),
    }
}

async fn peer_ws(ws: WebSocketUpgrade, State(slot): State<NodeSlot>) -> Response {
    let Some(node) = slot.get() else {
        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "not in a mesh yet").into_response();
    };
    ws.on_upgrade(move |socket| async move {
        let (out, inp) = pump_axum(socket);
        if let Err(e) = run_link(node, out, inp, false, None).await {
            tracing::debug!("incoming mesh link refused: {e}");
        }
    })
}

/// Text frames in and out of an axum socket, as channels.
pub fn pump_axum(socket: WebSocket) -> (mpsc::Sender<String>, mpsc::Receiver<String>) {
    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
    let (in_tx, in_rx) = mpsc::channel::<String>(256);
    tokio::spawn(async move {
        while let Some(t) = out_rx.recv().await {
            if sink.send(AxMessage::Text(t.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    tokio::spawn(async move {
        while let Some(Ok(msg)) = stream.next().await {
            match msg {
                AxMessage::Text(t) => {
                    if in_tx.send(t.to_string()).await.is_err() {
                        break;
                    }
                }
                AxMessage::Close(_) => break,
                _ => {}
            }
        }
    });
    (out_tx, in_rx)
}

/// Same for a dialed (tungstenite) socket.
fn pump_tungstenite<S>(ws: tokio_tungstenite::WebSocketStream<S>) -> (mpsc::Sender<String>, mpsc::Receiver<String>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws.split();
    let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
    let (in_tx, in_rx) = mpsc::channel::<String>(256);
    tokio::spawn(async move {
        while let Some(t) = out_rx.recv().await {
            if sink.send(TMessage::Text(t.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    tokio::spawn(async move {
        while let Some(Ok(msg)) = stream.next().await {
            match msg {
                TMessage::Text(t) => {
                    if in_tx.send(t.to_string()).await.is_err() {
                        break;
                    }
                }
                TMessage::Close(_) => break,
                _ => {}
            }
        }
    });
    (out_tx, in_rx)
}

fn proof_text(nonce: &str, signer: &str, other: &str) -> String {
    format!("wsm-mesh-proof\n{nonce}\n{signer}\n{other}")
}

async fn send(out: &mpsc::Sender<String>, msg: &PeerMsg) -> Result<(), String> {
    out.send(serde_json::to_string(msg).expect("serializes")).await.map_err(|_| "the socket closed".to_string())
}

async fn recv(inp: &mut mpsc::Receiver<String>) -> Result<PeerMsg, String> {
    let text = timeout(HANDSHAKE_TIMEOUT, inp.recv())
        .await
        .map_err(|_| "no answer during the handshake".to_string())?
        .ok_or("the socket closed during the handshake")?;
    let msg: PeerMsg = serde_json::from_str(&text).map_err(|e| format!("unreadable handshake message: {e}"))?;
    if let PeerMsg::Reject { reason } = msg {
        return Err(format!("the peer refused: {reason}"));
    }
    Ok(msg)
}

/// Handshake on a fresh socket (as channels), then carry the link until it ends.
/// `expect`: the peer id we meant to dial. Returns `Ok` once an established link ends.
pub async fn run_link(
    node: Arc<Node>,
    out: mpsc::Sender<String>,
    mut inp: mpsc::Receiver<String>,
    dialer: bool,
    expect: Option<&str>,
) -> Result<(), String> {
    let nonce = random_id();
    send(&out, &PeerMsg::Hello { protocol: MESH_PROTOCOL, mesh_key: node.mesh_key().to_string(), cert: node.cert().clone(), nonce: nonce.clone() }).await?;
    let PeerMsg::Hello { protocol, mesh_key, cert, nonce: their_nonce } = recv(&mut inp).await? else {
        return Err("expected hello".into());
    };
    let reject = |reason: String| {
        let out = out.clone();
        async move {
            let _ = send(&out, &PeerMsg::Reject { reason: reason.clone() }).await;
            Err::<(), String>(reason)
        }
    };
    if protocol != MESH_PROTOCOL {
        return reject(format!("mesh protocol {protocol} isn't {MESH_PROTOCOL}; update both workstations")).await;
    }
    if mesh_key != node.mesh_key() {
        return reject("different mesh".into()).await;
    }
    let peer = match node.check_cert(&cert) {
        Ok(c) => c,
        Err(e) => return reject(e).await,
    };
    if peer.id == node.id {
        return reject("that's this workstation".into()).await;
    }
    if let Some(want) = expect
        && want != peer.id
    {
        return reject(format!("expected {want}, reached {}", peer.id)).await;
    }
    send(&out, &PeerMsg::Proof { sig: node.key().sign(&proof_text(&their_nonce, &node.id, &peer.id)) }).await?;
    let PeerMsg::Proof { sig } = recv(&mut inp).await? else {
        return Err("expected proof".into());
    };
    if !keys::verify(&peer.node_key, &proof_text(&nonce, &peer.id, &node.id), &sig) {
        return reject("the proof doesn't match the certificate".into()).await;
    }

    let peer_id = peer.id.clone();
    let Some((link, mut from_node)) = node.attach(peer, dialer) else {
        return reject("already linked".into()).await;
    };
    loop {
        tokio::select! {
            msg = from_node.recv() => match msg {
                Some(m) => if send(&out, &m).await.is_err() { break },
                // Replaced by a newer link, or dropped as dead.
                None => break,
            },
            text = inp.recv() => match text {
                Some(t) => match serde_json::from_str::<PeerMsg>(&t) {
                    Ok(m) => node.on_message(&peer_id, link, m),
                    Err(e) => tracing::debug!(peer = %peer_id, "unreadable mesh message: {e}"),
                },
                None => break,
            },
        }
    }
    node.detach(&peer_id, link);
    Ok(())
}

/// `https://host` → `wss://host/ws/mesh/peer` (and `http` → `ws` for local tests).
pub fn peer_url(endpoint: &str) -> String {
    let e = endpoint.trim_end_matches('/');
    let e = if let Some(rest) = e.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = e.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        e.to_string()
    };
    format!("{e}/ws/mesh/peer")
}

/// Dial whoever the node says to, forever (until the node is dropped).
pub fn spawn_dialer(node: &Arc<Node>) -> tokio::task::JoinHandle<()> {
    let weak = Arc::downgrade(node);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let Some(node) = weak.upgrade() else { return };
            for addr in node.dial_candidates() {
                let node = node.clone();
                tokio::spawn(async move {
                    let url = peer_url(&addr.endpoint);
                    let ok = match timeout(DIAL_TIMEOUT, tokio_tungstenite::connect_async(&url)).await {
                        Ok(Ok((ws, _))) => {
                            let (out, inp) = pump_tungstenite(ws);
                            match run_link(node.clone(), out, inp, true, Some(&addr.id)).await {
                                Ok(()) => true,
                                Err(e) => {
                                    tracing::debug!(peer = %addr.id, "mesh handshake with {url} failed: {e}");
                                    false
                                }
                            }
                        }
                        Ok(Err(e)) => {
                            tracing::debug!(peer = %addr.id, "can't reach {url}: {e}");
                            false
                        }
                        Err(_) => {
                            tracing::debug!(peer = %addr.id, "timed out reaching {url}");
                            false
                        }
                    };
                    node.dial_finished(&addr.id, ok);
                });
            }
        }
    })
}

/// Everything a running node needs besides the routes: its ticker and its dialer.
pub struct Running {
    pub node: Arc<Node>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Running {
    pub fn start(node: Arc<Node>) -> Self {
        let tasks = vec![crate::node::spawn_ticker(&node), spawn_dialer(&node)];
        Self { node, tasks }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.node.close();
        for t in &self.tasks {
            t.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn peer_urls() {
        assert_eq!(super::peer_url("https://a.ts.net/"), "wss://a.ts.net/ws/mesh/peer");
        assert_eq!(super::peer_url("http://127.0.0.1:9"), "ws://127.0.0.1:9/ws/mesh/peer");
    }
}

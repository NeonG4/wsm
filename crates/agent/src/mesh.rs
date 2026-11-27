//! This workstation's side of the mesh (docs/architecture-leaderless-mesh.md).
//!
//! - Gets its certificate from the hub (`MeshGrant`) and keeps it on disk, so after a restart it
//!   joins the mesh even while the hub is down.
//! - Listens for peers on `/ws/mesh/peer` (on the hub's port on the primary, its own port
//!   otherwise) and dials the peers it knows of (hub, saved list, Tailscale, gossip).
//! - Serves phones on `/ws/mesh/phone`: its own live state, and requests to any workstation
//!   routed through the mesh.
//! - Answers routed requests with the same `handle_request` the hub link uses, so this
//!   workstation's switches still decide. On top of that, only phones may make requests, some
//!   requests still need the hub, and risky ones need a recent Face ID check (as on the hub).
//!
//! The hub link stays as it is: the mesh is an extra path, not a replacement yet.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message as AxMessage, WebSocket, WebSocketUpgrade};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use wsm_mesh::{BoxFuture, Handler, Identity, Key, Node, NodeOptions, NodeSlot, Running};
use wsm_protocol::mesh::{
    MeshErrorCode, MeshGrant, MeshHello, MeshReply, MeshRequest, MeshToPhone, NodeCert, PeerAddr, PhoneTicket,
    PhoneToMesh,
};
use wsm_protocol::{AgentToHub, CLOSE_UNAUTHORIZED, ControlGroup, HubToAgent, Presence, WorkstationView, now_ms};

use crate::config::{AgentConfig, Role};
use crate::connection::{AgentSession, Toolbox, Tools, handle_request};
use crate::state::AgentState;
use crate::terminal::Terminals;

const KEY_FILE: &str = "mesh-node.key";
const GRANT_FILE: &str = "mesh.json";
const PEERS_FILE: &str = "mesh-peers.json";
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const DISCOVERY_EVERY: Duration = Duration::from_secs(30);

pub struct MeshRuntime {
    state: Arc<AgentState>,
    toolbox: Arc<Toolbox>,
    key: Key,
    endpoint: Option<String>,
    slot: NodeSlot,
    running: Mutex<Option<Running>>,
    dir: PathBuf,
}

/// Where peers and phones can reach this workstation: set in the config, the hub's public
/// address on the primary, or this machine's Tailscale address if it publishes the mesh port.
fn detect_endpoint(config: &AgentConfig, port: u16) -> Option<String> {
    if let Some(e) = &config.mesh.endpoint {
        return Some(e.trim_end_matches('/').to_string());
    }
    if config.role == Role::Primary
        && let Some(url) = &config.hub.public_url
    {
        return Some(url.trim_end_matches('/').to_string());
    }
    let ts = crate::tailscale::status()?;
    match crate::tailscale::serve_published(port) {
        Some(true) => Some(ts.https_url),
        _ => {
            tracing::info!("mesh: Tailscale doesn't publish port {port} here, so other workstations can't dial this one (run `wsm mesh publish`); it still dials them");
            None
        }
    }
}

/// The local port the mesh is served on.
pub fn port(config: &AgentConfig) -> u16 {
    if config.role == Role::Primary {
        wsm_protocol::DEFAULT_HUB_PORT
    } else {
        config.mesh.port.unwrap_or(wsm_protocol::DEFAULT_HUB_PORT)
    }
}

impl MeshRuntime {
    /// Load the node key and any saved certificate (joining the mesh right away if there is one).
    pub async fn start(state: Arc<AgentState>, toolbox: Arc<Toolbox>) -> anyhow::Result<Arc<Self>> {
        let dir = AgentConfig::data_dir()?;
        let key = Key::load_or_create(&dir.join(KEY_FILE))?;
        let config = state.config();
        let port = port(&config);
        let endpoint = tokio::task::spawn_blocking(move || detect_endpoint(&config, port)).await.ok().flatten();
        let rt = Arc::new(Self { state, toolbox, key, endpoint, slot: NodeSlot::default(), running: Mutex::new(None), dir });
        let saved = std::fs::read_to_string(rt.dir.join(GRANT_FILE)).ok().and_then(|t| serde_json::from_str::<MeshGrant>(&t).ok());
        if let Some(grant) = saved {
            tracing::info!("mesh: joining with the saved certificate");
            rt.on_grant(grant);
        } else {
            tracing::info!("mesh: waiting for a certificate from the hub");
        }
        Ok(rt)
    }

    /// What the agent tells the hub in `Hello`.
    pub fn hello(&self) -> MeshHello {
        MeshHello { node_key: self.key.public(), endpoint: self.endpoint.clone() }
    }

    pub fn node(&self) -> Option<Arc<Node>> {
        self.slot.get()
    }

    /// The hub certified us (on every connect): (re)start the node if anything changed.
    pub fn on_grant(self: &Arc<Self>, grant: MeshGrant) {
        let identity = match Identity::new(self.key.clone(), grant.cert.clone(), grant.mesh_key.clone()) {
            Ok(i) => i,
            Err(e) => return tracing::warn!("mesh: the hub's certificate doesn't fit: {e}"),
        };
        let path = self.dir.join(GRANT_FILE);
        if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&grant).expect("serializes")) {
            tracing::warn!("mesh: couldn't save {}: {e}", path.display());
        }
        let fresh = identity.cert_body();
        let same = self.node().is_some_and(|n| {
            let old: Option<NodeCert> = serde_json::from_str(&n.cert().body).ok();
            n.mesh_key() == grant.mesh_key && old.is_some_and(|o| o.id == fresh.id && o.name == fresh.name && o.node_key == fresh.node_key)
        });
        if !same {
            let node = Node::new(identity, NodeOptions { endpoint: self.endpoint.clone(), peers_file: Some(self.dir.join(PEERS_FILE)) });
            node.set_handler(Arc::new(AgentHandler { state: self.state.clone(), toolbox: self.toolbox.clone() }));
            self.slot.set(Some(node.clone()));
            // Dropping the old one closes its links.
            *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(Running::start(node));
            tracing::info!(endpoint = ?self.endpoint, "mesh: node started");
        }
        self.on_peers(grant.peers, grant.revoked);
    }

    pub fn on_peers(&self, peers: Vec<PeerAddr>, revoked: Vec<String>) {
        if let Some(node) = self.node() {
            for p in peers {
                node.add_peer(p);
            }
            node.revoke_phones(revoked);
        }
    }

    /// `/ws/mesh/peer`, `/api/mesh/hello` and `/ws/mesh/phone`.
    pub fn router(self: &Arc<Self>) -> Router {
        wsm_mesh::transport::router(self.slot.clone()).merge(Router::new().route("/ws/mesh/phone", get(phone_ws)).with_state(self.clone()))
    }

    /// On a workstation without the hub: serve the mesh routes on their own port.
    pub async fn serve(self: Arc<Self>, port: u16) {
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => l,
            Err(e) => return tracing::warn!("mesh: can't listen on port {port} ({e}); this workstation will only dial out"),
        };
        tracing::info!("mesh listening on http://127.0.0.1:{port}");
        let shutdown = self.state.shutdown.clone();
        if let Err(e) = axum::serve(listener, self.router()).with_graceful_shutdown(shutdown.cancelled_owned()).await {
            tracing::warn!("mesh server stopped: {e}");
        }
    }

    /// For `wsm mesh status`.
    pub fn status(&self) -> serde_json::Value {
        match self.node() {
            Some(n) => n.status(),
            None => serde_json::json!({ "waiting": "for a certificate from the hub (connect to it once)", "endpoint": self.endpoint }),
        }
    }

    /// Find mesh members on the tailnet: probe each online peer's `/api/mesh/hello`.
    pub async fn discover(self: Arc<Self>) {
        let client = match reqwest::Client::builder().timeout(Duration::from_secs(3)).build() {
            Ok(c) => c,
            Err(e) => return tracing::warn!("mesh discovery off: {e}"),
        };
        let mut tick = tokio::time::interval(DISCOVERY_EVERY);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = self.state.shutdown.cancelled() => return,
            }
            let Some(node) = self.node() else { continue };
            let known: Vec<String> = node.members().into_iter().filter_map(|m| m.endpoint).collect();
            let candidates = tokio::task::spawn_blocking(crate::tailscale::online_peers).await.unwrap_or_default();
            for url in candidates.into_iter().filter(|u| !known.contains(u) && Some(u) != self.endpoint.as_ref()) {
                let Ok(resp) = client.get(format!("{url}/api/mesh/hello")).send().await else { continue };
                let Ok(hello) = resp.json::<serde_json::Value>().await else { continue };
                if hello["mesh_key"].as_str() == Some(node.mesh_key())
                    && let Some(id) = hello["id"].as_str()
                {
                    let name = hello["name"].as_str().unwrap_or_default().to_string();
                    tracing::info!(%id, %url, "mesh: found a member on the tailnet");
                    node.add_peer(PeerAddr { id: id.into(), name, endpoint: url });
                }
            }
        }
    }
}

// --- answering routed requests -------------------------------------------------------------

struct AgentHandler {
    state: Arc<AgentState>,
    toolbox: Arc<Toolbox>,
}

fn refused(message: impl Into<String>) -> MeshReply {
    MeshReply::Error { code: MeshErrorCode::Refused, message: message.into() }
}

/// May a phone ask for this through the mesh? `Ok(true)`: yes, after a recent Face ID check
/// (the same requests the hub guards with Face ID).
fn policy(r: &HubToAgent) -> Result<bool, String> {
    use HubToAgent as H;
    match r {
        H::ListProcesses { .. }
        | H::ListApps { .. }
        | H::LaunchApp { .. }
        | H::ListCommands { .. }
        | H::ListServices { .. }
        | H::GetMedia { .. }
        | H::Input { .. }
        | H::GetActivity { .. }
        | H::GetDrives { .. }
        | H::GetOsUpdates { .. } => Ok(false),
        H::Hud { op: wsm_protocol::hud::HudOp::Read | wsm_protocol::hud::HudOp::SetEnabled { .. }, .. } => Ok(false),
        H::Control { control, .. } => {
            control.validate()?;
            Ok(control.group() == ControlGroup::Power)
        }
        H::RunCommand { background_run: Some(_), .. } => Err("background commands need the hub".into()),
        H::CaptureCursor { radius, .. } if !wsm_protocol::CURSOR_RADIUS.contains(radius) => Err("that zoom is out of range".into()),
        H::Capture { max_width, .. } | H::CaptureCursor { max_width, .. } if *max_width > 4096 => Err("that picture is too wide".into()),
        H::KillProcess { .. }
        | H::Capture { .. }
        | H::CaptureCursor { .. }
        | H::GetLocation { .. }
        | H::RunCommand { .. }
        | H::ServiceAction { .. }
        | H::ListDir { .. }
        | H::ReadFile { .. }
        | H::WriteFile { .. }
        | H::GetClipboard { .. }
        | H::SetClipboard { .. }
        | H::TailFile { .. }
        | H::FolderSizes { .. } => Ok(true),
        _ => Err("that isn't available through the mesh yet; it needs the hub".into()),
    }
}

/// Fill in `requested_by` for the activity log, whatever the phone put there.
fn with_requester(request: HubToAgent, by: &str) -> HubToAgent {
    let Ok(mut v) = serde_json::to_value(&request) else { return request };
    if v.get("requested_by").is_some() {
        v["requested_by"] = serde_json::json!(by);
        return serde_json::from_value(v).unwrap_or(request);
    }
    request
}

fn answer_timeout(request: &HubToAgent) -> Duration {
    match request {
        HubToAgent::RunCommand { .. } => crate::commands::TIMEOUT + Duration::from_secs(10),
        _ => Duration::from_secs(30),
    }
}

/// This workstation as the phone shows it.
pub fn view(state: &AgentState) -> WorkstationView {
    WorkstationView {
        info: state.info().borrow().clone(),
        capabilities: state.capabilities().borrow().clone(),
        presence: Presence::Online,
        last_seen_ms: now_ms(),
        stats: state.stats().borrow().clone(),
        pending_power: None,
    }
}

impl AgentHandler {
    async fn run(&self, request: HubToAgent) -> MeshReply {
        let (tx, mut rx) = mpsc::channel::<Message>(16);
        let wait = answer_timeout(&request);
        let no_answer = matches!(request, HubToAgent::Input { .. });
        {
            let config = self.state.config();
            let agent = AgentSession { hub_url: config.hub_url, token: config.token, state: self.state.clone() };
            let caps = self.state.capabilities().borrow().clone();
            // Nothing that opens a terminal gets this far, so this one stays empty.
            let mut terminals = Terminals::new(tx.clone());
            let tools = Tools { toolbox: &self.toolbox, state: &self.state, agent: &agent };
            handle_request(request, &caps, &tools, &mut terminals, &tx);
        }
        drop(tx);
        if no_answer {
            return MeshReply::Pong;
        }
        match tokio::time::timeout(wait, rx.recv()).await {
            Ok(Some(Message::Text(t))) => match serde_json::from_str::<AgentToHub>(&t) {
                Ok(answer) => MeshReply::Agent { answer },
                Err(e) => MeshReply::Error { code: MeshErrorCode::BadRequest, message: format!("unreadable answer: {e}") },
            },
            _ => MeshReply::Error { code: MeshErrorCode::Timeout, message: "the workstation didn't finish in time".into() },
        }
    }
}

impl Handler for AgentHandler {
    fn handle(&self, src: String, request: MeshRequest, phone: Option<PhoneTicket>) -> BoxFuture<MeshReply> {
        match request {
            MeshRequest::Ping => Box::pin(async { MeshReply::Pong }),
            MeshRequest::View => {
                let workstation = view(&self.state);
                Box::pin(async move { MeshReply::View { workstation } })
            }
            MeshRequest::Agent { request } => {
                let Some(phone) = phone else {
                    tracing::warn!(%src, "refused a mesh request that no phone made");
                    return Box::pin(async { refused("only phones can ask workstations for things through the mesh") });
                };
                let risky = match policy(&request) {
                    Ok(r) => r,
                    Err(e) => return Box::pin(async move { refused(e) }),
                };
                if risky && phone.passkey && phone.face_until_ms.is_none_or(|t| t <= now_ms()) {
                    return Box::pin(async {
                        MeshReply::Error { code: MeshErrorCode::FaceId, message: "Face ID check needed".into() }
                    });
                }
                let request = with_requester(request, &format!("{} (via the mesh)", phone.device_name));
                let this = AgentHandler { state: self.state.clone(), toolbox: self.toolbox.clone() };
                Box::pin(async move { this.run(request).await })
            }
        }
    }
}

// --- phones --------------------------------------------------------------------------------

async fn phone_ws(ws: WebSocketUpgrade, State(rt): State<Arc<MeshRuntime>>) -> Response {
    let Some(node) = rt.node() else {
        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "not in a mesh yet").into_response();
    };
    ws.on_upgrade(move |socket| async move { phone_session(rt, node, socket).await })
}

fn json(msg: &MeshToPhone) -> AxMessage {
    AxMessage::Text(serde_json::to_string(msg).expect("serializes").into())
}

fn request_timeout(request: &MeshRequest) -> Duration {
    match request {
        MeshRequest::Agent { request } => answer_timeout(request) + Duration::from_secs(5),
        _ => Duration::from_secs(10),
    }
}

async fn phone_session(rt: Arc<MeshRuntime>, node: Arc<Node>, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let mut signed = match tokio::time::timeout(AUTH_TIMEOUT, stream.next()).await {
        Ok(Some(Ok(AxMessage::Text(t)))) => match serde_json::from_str::<PhoneToMesh>(&t) {
            Ok(PhoneToMesh::Auth { ticket }) => ticket,
            _ => return,
        },
        _ => return,
    };
    let mut ticket = match node.check_ticket(&signed) {
        Ok(t) => t,
        Err(reason) => {
            tracing::info!("refused a phone on the mesh: {reason}");
            let frame = CloseFrame { code: CLOSE_UNAUTHORIZED, reason: reason.into() };
            let _ = sink.send(AxMessage::Close(Some(frame))).await;
            return;
        }
    };
    tracing::info!(phone = %ticket.device_name, "phone connected over the mesh");
    let state = rt.state.clone();
    let (out_tx, mut out_rx) = mpsc::channel::<MeshToPhone>(64);
    let mut members_rx = node.watch();
    let mut stats_rx = state.stats();
    let mut caps_rx = state.capabilities();
    let mut info_rx = state.info();
    let mut recheck = tokio::time::interval(Duration::from_secs(60));
    recheck.tick().await;
    let hello = [
        MeshToPhone::Welcome { node: node.id.clone(), members: node.members() },
        MeshToPhone::Workstation { workstation: view(&state) },
    ];
    for m in &hello {
        if sink.send(json(m)).await.is_err() {
            return;
        }
    }
    loop {
        let msg = tokio::select! {
            _ = state.shutdown.cancelled() => break,
            Some(m) = out_rx.recv() => m,
            Ok(()) = members_rx.changed() => MeshToPhone::Members { members: node.members() },
            Ok(()) = stats_rx.changed() => {
                let Some(stats) = stats_rx.borrow_and_update().clone() else { continue };
                MeshToPhone::Stats { id: node.id.clone(), stats }
            }
            Ok(()) = caps_rx.changed() => MeshToPhone::Workstation { workstation: view(&state) },
            Ok(()) = info_rx.changed() => MeshToPhone::Workstation { workstation: view(&state) },
            _ = recheck.tick() => match node.check_ticket(&signed) {
                Ok(_) => continue,
                Err(reason) => {
                    let frame = CloseFrame { code: CLOSE_UNAUTHORIZED, reason: reason.into() };
                    let _ = sink.send(AxMessage::Close(Some(frame))).await;
                    break;
                }
            },
            incoming = stream.next() => match incoming {
                Some(Ok(AxMessage::Text(t))) => {
                    match serde_json::from_str::<PhoneToMesh>(&t) {
                        Ok(PhoneToMesh::Request { id, dst, msg_id, request }) => {
                            let (node, out, signed) = (node.clone(), out_tx.clone(), signed.clone());
                            tokio::spawn(async move {
                                let wait = request_timeout(&request);
                                let reply = node.request(&dst, &request, Some(signed), Some(msg_id), wait).await;
                                let _ = out.send(MeshToPhone::Reply { id, reply }).await;
                            });
                        }
                        Ok(PhoneToMesh::Ticket { ticket: fresh }) => match node.check_ticket(&fresh) {
                            Ok(t) if t.device_id == ticket.device_id => {
                                ticket = t;
                                signed = fresh;
                            }
                            _ => tracing::debug!("ignored a ticket that doesn't fit this phone"),
                        },
                        Ok(PhoneToMesh::Auth { .. }) => {}
                        Err(e) => tracing::debug!("unreadable message from a phone: {e}"),
                    }
                    continue;
                }
                Some(Ok(AxMessage::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => continue,
            },
        };
        if sink.send(json(&msg)).await.is_err() {
            break;
        }
    }
    tracing::info!(phone = %ticket.device_name, "phone left the mesh");
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_protocol::Control;

    #[test]
    fn risky_requests_need_face_id_and_hub_only_ones_are_refused() {
        assert_eq!(policy(&HubToAgent::ListProcesses { request_id: 1 }), Ok(false));
        assert_eq!(policy(&HubToAgent::KillProcess { request_id: 1, pid: 4 }), Ok(true));
        assert_eq!(policy(&HubToAgent::ReadFile { request_id: 1, path: "a".into(), requested_by: None }), Ok(true));
        assert!(policy(&HubToAgent::TermOpen { session: 1, cols: 80, rows: 24, requested_by: None }).is_err());
        assert!(policy(&HubToAgent::WatchProcess { request_id: 1, pid: 3 }).is_err());
        assert!(policy(&HubToAgent::Assisted { inner: Box::new(HubToAgent::ListProcesses { request_id: 1 }) }).is_err());
        let run = |bg| HubToAgent::RunCommand { request_id: 1, name: "x".into(), requested_by: None, background_run: bg, args: Default::default() };
        assert_eq!(policy(&run(None)), Ok(true));
        assert!(policy(&run(Some(3))).is_err());
        assert!(policy(&HubToAgent::CaptureCursor { request_id: 1, radius: 1, max_width: 100, requested_by: None }).is_err());
        let control = |c| HubToAgent::Control { request_id: 1, control: c, requested_by: None };
        assert_eq!(policy(&control(Control::Lock)), Ok(false));
        assert_eq!(policy(&control(Control::Shutdown { delay_secs: 0 })), Ok(true));
    }

    /// A workstation's mesh side, serving on localhost, with its data in a temp folder.
    async fn workstation(auth: &wsm_mesh::Authority, id: &str, peers: Vec<PeerAddr>) -> (Arc<MeshRuntime>, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let config = AgentConfig {
            id: id.into(),
            name: format!("Desk {id}"),
            role: Role::Secondary,
            hub_url: "ws://127.0.0.1:9/ws/agent".into(),
            token: None,
            capabilities: Default::default(),
            hub: Default::default(),
            commands: Vec::new(),
            mesh: Default::default(),
        };
        let dir = std::env::temp_dir().join(format!("wsm-mesh-test-{}", wsm_mesh::keys::random_id()));
        let key = Key::generate();
        let rt = Arc::new(MeshRuntime {
            state: Arc::new(AgentState::new(config)),
            toolbox: Arc::new(Toolbox::new()),
            key: key.clone(),
            endpoint: Some(endpoint.clone()),
            slot: NodeSlot::default(),
            running: Mutex::new(None),
            dir,
        });
        rt.on_grant(MeshGrant {
            mesh_key: auth.public(),
            cert: auth.certify(id, &format!("Desk {id}"), &key.public()),
            peers,
            revoked: Vec::new(),
        });
        let router = rt.router();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (rt, endpoint)
    }

    type Phone = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

    async fn phone(endpoint: &str, ticket: wsm_protocol::mesh::Signed) -> Phone {
        let url = format!("{}/ws/mesh/phone", endpoint.replace("http://", "ws://"));
        let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        let auth = serde_json::to_string(&PhoneToMesh::Auth { ticket }).unwrap();
        ws.send(Message::Text(auth.into())).await.unwrap();
        ws
    }

    async fn next(ws: &mut Phone) -> Option<MeshToPhone> {
        loop {
            match tokio::time::timeout(Duration::from_secs(10), ws.next()).await.ok()?? {
                Ok(Message::Text(t)) => return Some(serde_json::from_str(&t).unwrap()),
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    async fn ask(ws: &mut Phone, id: u64, dst: &str, request: MeshRequest) -> MeshReply {
        let msg = PhoneToMesh::Request { id, dst: dst.into(), msg_id: format!("m{id}"), request };
        ws.send(Message::Text(serde_json::to_string(&msg).unwrap().into())).await.unwrap();
        loop {
            match next(ws).await.expect("an answer") {
                MeshToPhone::Reply { id: got, reply } if got == id => return reply,
                _ => {}
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_phone_reaches_a_workstation_through_another() {
        let auth = wsm_mesh::Authority::new(Key::generate());
        let (b, b_url) = workstation(&auth, "b", Vec::new()).await;
        // a knows where b is and dials it (the lower id dials).
        let (_a, a_url) = workstation(&auth, "a", vec![PeerAddr { id: "b".into(), name: "Desk b".into(), endpoint: b_url }]).await;

        let mut ws = phone(&a_url, auth.ticket("p1", "Test phone", false, None)).await;
        let Some(MeshToPhone::Welcome { node, .. }) = next(&mut ws).await else { panic!("no welcome") };
        assert_eq!(node, "a");
        // Wait until a sees b in the mesh.
        loop {
            match next(&mut ws).await.expect("members") {
                MeshToPhone::Welcome { members, .. } | MeshToPhone::Members { members }
                    if members.iter().any(|m| m.id == "b" && m.online) => break,
                _ => {}
            }
        }

        // b's own view, through a.
        let MeshReply::View { workstation } = ask(&mut ws, 1, "b", MeshRequest::View).await else { panic!() };
        assert_eq!(workstation.info.id, "b");
        // A real request runs on b, checked against b's switches (the process list is on by default).
        let reply = ask(&mut ws, 2, "b", MeshRequest::Agent { request: HubToAgent::ListProcesses { request_id: 7 } }).await;
        let MeshReply::Agent { answer: AgentToHub::ProcessList { processes, .. } } = reply else { panic!("{reply:?}") };
        assert!(!processes.is_empty());
        // Ending processes is off by default: b refuses.
        let reply = ask(&mut ws, 3, "b", MeshRequest::Agent { request: HubToAgent::KillProcess { request_id: 8, pid: 1 } }).await;
        assert!(matches!(&reply, MeshReply::Agent { answer: AgentToHub::Error { message, .. } } if message.contains("turned off")), "{reply:?}");
        // Needs the hub: refused before it gets anywhere.
        let reply = ask(&mut ws, 4, "b", MeshRequest::Agent { request: HubToAgent::WatchProcess { request_id: 9, pid: 1 } }).await;
        assert!(matches!(reply, MeshReply::Error { code: MeshErrorCode::Refused, .. }), "{reply:?}");
        assert_eq!(b.node().unwrap().linked(), vec!["a".to_string()]);

        // A phone with Face ID set up and no recent check: risky requests need one.
        let mut careful = phone(&a_url, auth.ticket("p2", "Careful phone", true, None)).await;
        let reply = ask(&mut careful, 1, "b", MeshRequest::Agent { request: HubToAgent::KillProcess { request_id: 1, pid: 1 } }).await;
        assert!(matches!(reply, MeshReply::Error { code: MeshErrorCode::FaceId, .. }), "{reply:?}");

        // A ticket from another mesh: shut out.
        let other = wsm_mesh::Authority::new(Key::generate());
        let mut stranger = phone(&a_url, other.ticket("p3", "Stranger", false, None)).await;
        assert!(next(&mut stranger).await.is_none(), "closed without a welcome");
    }

    /// Manual check of the phone app against two real workstation nodes (no hub):
    /// `WSM_MESH_DEMO_OUT=<file> cargo test -p wsm-agent mesh_demo -- --ignored --nocapture`
    /// writes what `GET /api/mesh` would return (the phone only learns workstation a; b is one
    /// hop further) and keeps both running for ten minutes.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn mesh_demo() {
        let auth = wsm_mesh::Authority::new(Key::generate());
        let (_b, b_url) = workstation(&auth, "b", Vec::new()).await;
        let (_a, a_url) = workstation(&auth, "a", vec![PeerAddr { id: "b".into(), name: "Desk b".into(), endpoint: b_url }]).await;
        let info = wsm_protocol::mesh::PhoneMeshInfo {
            mesh_key: auth.public(),
            ticket: auth.ticket("demo-phone", "Demo phone", false, None),
            members: vec![PeerAddr { id: "a".into(), name: "Desk a".into(), endpoint: a_url }],
        };
        let out = std::env::var("WSM_MESH_DEMO_OUT").expect("set WSM_MESH_DEMO_OUT");
        std::fs::write(&out, serde_json::to_string(&info).unwrap()).unwrap();
        println!("mesh demo running; phone info in {out}");
        tokio::time::sleep(Duration::from_secs(600)).await;
    }

    #[test]
    fn the_log_names_the_phone() {
        let r = with_requester(HubToAgent::GetLocation { request_id: 2, requested_by: Some("liar".into()) }, "iPhone (via the mesh)");
        assert_eq!(r, HubToAgent::GetLocation { request_id: 2, requested_by: Some("iPhone (via the mesh)".into()) });
        let r = with_requester(HubToAgent::ListApps { request_id: 2 }, "x");
        assert_eq!(r, HubToAgent::ListApps { request_id: 2 });
    }
}

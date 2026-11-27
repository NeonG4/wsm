//! One mesh node: its links to peers, the routing graph, forwarding, and requests it makes or
//! answers. Transport-agnostic: a link is just a channel of [`PeerMsg`]s (see `transport.rs` for
//! WebSockets, and the tests for in-memory links).

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use wsm_protocol::mesh::{
    DEFAULT_TTL, Envelope, EnvelopeKind, LINK_DEAD_SECS, LSA_EXPIRY_SECS, LSA_REFRESH_SECS, LinkInfo, LsaBody,
    MeshErrorCode, MeshMember, MeshReply, MeshRequest, NodeCert, PING_SECS, PeerAddr, PeerMsg, PhoneTicket,
    SEEN_SECS, Signed,
};
use wsm_protocol::now_ms;

use crate::keys::{self, Key};
use crate::routing::{Graph, Seen};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Answers requests addressed to this node.
pub trait Handler: Send + Sync + 'static {
    /// `src`: the workstation that sent it. `phone`: the checked ticket, when a phone asked.
    fn handle(&self, src: String, request: MeshRequest, phone: Option<PhoneTicket>) -> BoxFuture<MeshReply>;
}

/// Who this node is: its key and the certificate the mesh key signed for it.
#[derive(Clone)]
pub struct Identity {
    pub key: Key,
    pub cert: Signed,
    pub mesh_key: String,
}

impl Identity {
    /// Check that `cert` is the mesh key's certificate for `key`.
    pub fn new(key: Key, cert: Signed, mesh_key: String) -> Result<Self, String> {
        let body: NodeCert = keys::open(&cert, &mesh_key).map_err(|e| format!("certificate: {e}"))?;
        if body.node_key != key.public() {
            return Err("the certificate is for a different node key".into());
        }
        Ok(Self { key, cert, mesh_key })
    }

    pub fn cert_body(&self) -> NodeCert {
        serde_json::from_str(&self.cert.body).expect("checked in new")
    }
}

#[derive(Default, Clone)]
pub struct NodeOptions {
    /// Where peers can dial this node (`None`: it only dials out).
    pub endpoint: Option<String>,
    /// Where to remember peers and revoked phones between runs.
    pub peers_file: Option<PathBuf>,
}

struct Link {
    id: u64,
    tx: mpsc::UnboundedSender<PeerMsg>,
    rtt_ms: u32,
    last_rx: Instant,
    last_ping: Instant,
    dialed_by_me: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    peers: Vec<PeerAddr>,
    #[serde(default)]
    revoked: Vec<String>,
}

struct DialState {
    unlinked_since: Instant,
    next_try: Instant,
    backoff: Duration,
    dialing: bool,
}

struct Inner {
    links: HashMap<String, Link>,
    next_link: u64,
    graph: Graph,
    /// Certificates (checked) of every node we've heard from.
    certs: HashMap<String, NodeCert>,
    /// The latest advert per origin as received, to hand to new neighbours.
    adverts: HashMap<String, (Signed, Signed)>,
    seq: u64,
    links_changed: bool,
    last_lsa: Option<Instant>,
    last_gossip: Option<Instant>,
    seen: Seen,
    /// Requests this node answered recently: msg_id → reply (a retry gets the same answer).
    replied: HashMap<String, (MeshReply, Instant)>,
    /// Requests being answered now, with duplicates that arrived meanwhile (answered together).
    in_flight: HashMap<String, Vec<Envelope>>,
    pending: HashMap<String, Vec<oneshot::Sender<MeshReply>>>,
    addrs: HashMap<String, PeerAddr>,
    revoked: BTreeSet<String>,
    dial: HashMap<String, DialState>,
    dirty: bool,
    closed: bool,
}

pub struct Node {
    pub id: String,
    pub name: String,
    identity: Identity,
    endpoint: Option<String>,
    peers_file: Option<PathBuf>,
    inner: Mutex<Inner>,
    handler: OnceLock<Arc<dyn Handler>>,
    changed: watch::Sender<u64>,
}

/// After a link fails to come up from our side, wait before the higher id dials instead.
const TAKE_OVER_DIAL: Duration = Duration::from_secs(30);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const GOSSIP_EVERY: Duration = Duration::from_secs(30);

/// What a request turned into after the lock was let go.
enum After {
    Nothing,
    Deliver(Envelope),
    ReplyOffline(Envelope),
}

impl Node {
    pub fn new(identity: Identity, options: NodeOptions) -> Arc<Self> {
        let cert = identity.cert_body();
        let saved: Saved = options
            .peers_file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let mut certs = HashMap::new();
        certs.insert(cert.id.clone(), cert.clone());
        let inner = Inner {
            links: HashMap::new(),
            next_link: 1,
            graph: Graph::default(),
            certs,
            adverts: HashMap::new(),
            seq: 0,
            links_changed: true,
            last_lsa: None,
            last_gossip: None,
            seen: Seen::new(Duration::from_secs(SEEN_SECS)),
            replied: HashMap::new(),
            in_flight: HashMap::new(),
            pending: HashMap::new(),
            addrs: saved.peers.into_iter().filter(|p| p.id != cert.id).map(|p| (p.id.clone(), p)).collect(),
            revoked: saved.revoked.into_iter().collect(),
            dial: HashMap::new(),
            dirty: false,
            closed: false,
        };
        let node = Arc::new(Self {
            id: cert.id,
            name: cert.name,
            identity,
            endpoint: options.endpoint,
            peers_file: options.peers_file,
            inner: Mutex::new(inner),
            handler: OnceLock::new(),
            changed: watch::Sender::new(0),
        });
        // Our own advert goes in right away so routes work from the first link.
        node.tick();
        node
    }

    pub fn set_handler(&self, handler: Arc<dyn Handler>) {
        let _ = self.handler.set(handler);
    }

    pub fn mesh_key(&self) -> &str {
        &self.identity.mesh_key
    }

    pub fn cert(&self) -> &Signed {
        &self.identity.cert
    }

    pub fn key(&self) -> &Key {
        &self.identity.key
    }

    pub fn endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    /// Bumped whenever links, members or routes change.
    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump(&self) {
        self.changed.send_modify(|v| *v += 1);
    }

    // --- membership -----------------------------------------------------------------------

    /// Learn where a member can be dialed (seed list, hub, discovery, gossip).
    pub fn add_peer(&self, addr: PeerAddr) {
        if addr.id == self.id || addr.endpoint.is_empty() {
            return;
        }
        let mut inner = self.lock();
        if inner.addrs.get(&addr.id) != Some(&addr) {
            inner.addrs.insert(addr.id.clone(), addr);
            inner.dirty = true;
        }
    }

    /// Phones that were unpaired: their tickets stop working here, and we tell our peers.
    pub fn revoke_phones(&self, device_ids: impl IntoIterator<Item = String>) {
        let mut inner = self.lock();
        for id in device_ids {
            if inner.revoked.insert(id) {
                inner.dirty = true;
                inner.last_gossip = None;
            }
        }
    }

    /// Check a phone's ticket: signed by the mesh key, not expired, not revoked.
    pub fn check_ticket(&self, ticket: &Signed) -> Result<PhoneTicket, String> {
        let t: PhoneTicket = keys::open(ticket, &self.identity.mesh_key).map_err(|e| format!("phone ticket: {e}"))?;
        if t.expires_ms <= now_ms() {
            return Err("the phone ticket has expired; open the app while the hub is reachable to renew it".into());
        }
        if self.lock().revoked.contains(&t.device_id) {
            return Err("this phone was unpaired".into());
        }
        Ok(t)
    }

    /// Check a peer's certificate (from its handshake or an advert).
    pub fn check_cert(&self, cert: &Signed) -> Result<NodeCert, String> {
        keys::open(cert, &self.identity.mesh_key).map_err(|e| format!("certificate: {e}"))
    }

    /// Everyone we know of, and whether they're reachable now.
    pub fn members(&self) -> Vec<MeshMember> {
        let mut inner = self.lock();
        let hops = inner.graph.hops_from(&self.id);
        let mut ids: BTreeSet<String> = inner.certs.keys().cloned().collect();
        ids.extend(inner.addrs.keys().cloned());
        ids.into_iter()
            .map(|id| {
                let name = inner
                    .certs
                    .get(&id)
                    .map(|c| c.name.clone())
                    .or_else(|| inner.addrs.get(&id).map(|a| a.name.clone()))
                    .unwrap_or_default();
                let endpoint = if id == self.id {
                    self.endpoint.clone()
                } else {
                    inner.addrs.get(&id).map(|a| a.endpoint.clone())
                };
                let h = hops.get(&id).copied();
                MeshMember { online: h.is_some(), hops: h, endpoint, name, id }
            })
            .collect()
    }

    /// Is `id` reachable through the mesh right now?
    pub fn reachable(&self, id: &str) -> bool {
        id == self.id || {
            let mut inner = self.lock();
            inner.links.contains_key(id) || inner.graph.next_hop(&self.id, id).is_some()
        }
    }

    /// Ids of the peers with a live direct link.
    pub fn linked(&self) -> Vec<String> {
        let mut v: Vec<String> = self.lock().links.keys().cloned().collect();
        v.sort();
        v
    }

    /// For `wsm mesh status`.
    pub fn status(&self) -> serde_json::Value {
        let mut inner = self.lock();
        let links: Vec<_> = inner
            .links
            .iter()
            .map(|(peer, l)| serde_json::json!({ "peer": peer, "rtt_ms": l.rtt_ms, "dialed_by_me": l.dialed_by_me }))
            .collect();
        let origins: Vec<String> = inner.graph.origins().map(|l| l.origin.clone()).collect();
        let mut routes = serde_json::Map::new();
        for o in origins.iter().filter(|o| **o != self.id) {
            let hop = inner.graph.next_hop(&self.id, o);
            routes.insert(o.clone(), serde_json::json!(hop));
        }
        drop(inner);
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "endpoint": self.endpoint,
            "links": links,
            "routes": routes,
            "members": self.members(),
        })
    }

    // --- links ----------------------------------------------------------------------------

    /// A peer passed the handshake. Returns the link id and what to send it, or `None` if an
    /// existing link to it is the one to keep (only the lower id's dial is preferred).
    pub fn attach(&self, cert: NodeCert, dialed_by_me: bool) -> Option<(u64, mpsc::UnboundedReceiver<PeerMsg>)> {
        let peer = cert.id.clone();
        if peer == self.id {
            return None;
        }
        let preferred = |by_me: bool| if by_me { self.id < peer } else { peer < self.id };
        let mut inner = self.lock();
        if inner.closed {
            return None;
        }
        if let Some(old) = inner.links.get(&peer)
            && preferred(old.dialed_by_me)
            && !preferred(dialed_by_me)
        {
            return None;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let id = inner.next_link;
        inner.next_link += 1;
        let now = Instant::now();
        // Bring the newcomer up to date: every advert we hold, and who we know.
        for (cert, lsa) in inner.adverts.values() {
            let _ = tx.send(PeerMsg::Lsa { cert: cert.clone(), lsa: lsa.clone() });
        }
        let _ = tx.send(Self::gossip_msg(&inner));
        inner.links.insert(peer.clone(), Link { id, tx, rtt_ms: 50, last_rx: now, last_ping: now, dialed_by_me });
        inner.certs.insert(peer.clone(), cert);
        inner.links_changed = true;
        if let Some(d) = inner.dial.get_mut(&peer) {
            d.backoff = Duration::from_secs(1);
        }
        drop(inner);
        tracing::info!(peer = %peer, dialed_by_me, "mesh link up");
        self.tick();
        Some((id, rx))
    }

    /// Stop: drop every link (their sockets close) and accept no new ones.
    pub fn close(&self) {
        let mut inner = self.lock();
        inner.closed = true;
        inner.links.clear();
        for (_, waiters) in inner.pending.drain() {
            drop(waiters);
        }
    }

    /// A link's socket ended.
    pub fn detach(&self, peer: &str, link: u64) {
        let mut inner = self.lock();
        if inner.links.get(peer).is_some_and(|l| l.id == link) {
            inner.links.remove(peer);
            inner.links_changed = true;
            drop(inner);
            tracing::info!(peer, "mesh link down");
            self.tick();
        }
    }

    /// A message arrived on a link.
    pub fn on_message(self: &Arc<Self>, peer: &str, link: u64, msg: PeerMsg) {
        let mut inner = self.lock();
        let Some(l) = inner.links.get_mut(peer).filter(|l| l.id == link) else { return };
        l.last_rx = Instant::now();
        match msg {
            PeerMsg::Ping { t } => {
                let _ = l.tx.send(PeerMsg::Pong { t });
            }
            PeerMsg::Pong { t } => {
                let rtt = now_ms().saturating_sub(t).min(60_000) as u32;
                // Smooth it so one slow ping doesn't flip routes.
                l.rtt_ms = (l.rtt_ms * 3 + rtt) / 4;
            }
            PeerMsg::Lsa { cert, lsa } => {
                drop(inner);
                self.on_lsa(peer, cert, lsa);
            }
            PeerMsg::Route { env } => {
                drop(inner);
                self.forward(env, Some(peer));
            }
            PeerMsg::Gossip { peers, revoked } => {
                for p in peers {
                    if p.id != self.id && !p.endpoint.is_empty() && !inner.addrs.contains_key(&p.id) {
                        inner.addrs.insert(p.id.clone(), p);
                        inner.dirty = true;
                    }
                }
                for r in revoked {
                    if inner.revoked.insert(r) {
                        inner.dirty = true;
                    }
                }
            }
            PeerMsg::Hello { .. } | PeerMsg::Proof { .. } | PeerMsg::Reject { .. } => {}
        }
    }

    fn on_lsa(&self, from: &str, cert: Signed, lsa: Signed) {
        let Ok(c) = self.check_cert(&cert) else {
            return tracing::debug!(from, "dropped an advert with a bad certificate");
        };
        let Ok(body) = keys::open::<LsaBody>(&lsa, &c.node_key) else {
            return tracing::debug!(from, "dropped an advert with a bad signature");
        };
        if body.origin != c.id {
            return;
        }
        let mut inner = self.lock();
        if body.origin == self.id {
            // An advert of ours from before a restart: carry on above it.
            inner.seq = inner.seq.max(body.seq);
            return;
        }
        if !inner.graph.insert(body.clone(), Instant::now()) {
            return;
        }
        if let Some(endpoint) = body.endpoint.clone().filter(|e| !e.is_empty()) {
            let addr = PeerAddr { id: c.id.clone(), name: c.name.clone(), endpoint };
            if inner.addrs.get(&c.id) != Some(&addr) {
                inner.addrs.insert(c.id.clone(), addr);
                inner.dirty = true;
            }
        }
        inner.certs.insert(c.id.clone(), c);
        inner.adverts.insert(body.origin.clone(), (cert.clone(), lsa.clone()));
        for (peer, l) in &inner.links {
            if peer != from {
                let _ = l.tx.send(PeerMsg::Lsa { cert: cert.clone(), lsa: lsa.clone() });
            }
        }
        drop(inner);
        self.bump();
    }

    fn gossip_msg(inner: &Inner) -> PeerMsg {
        PeerMsg::Gossip { peers: inner.addrs.values().cloned().collect(), revoked: inner.revoked.iter().cloned().collect() }
    }

    /// Housekeeping, about once a second: pings, dead links, adverts, expiry, saving peers.
    pub fn tick(&self) {
        let now = Instant::now();
        let mut inner = self.lock();
        let mut changed = false;

        let dead: Vec<String> = inner
            .links
            .iter()
            .filter(|(_, l)| now.duration_since(l.last_rx) > Duration::from_secs(LINK_DEAD_SECS) || l.tx.is_closed())
            .map(|(p, _)| p.clone())
            .collect();
        for p in dead {
            tracing::info!(peer = %p, "mesh link timed out");
            inner.links.remove(&p);
            inner.links_changed = true;
        }
        let t = now_ms();
        for l in inner.links.values_mut() {
            if now.duration_since(l.last_ping) >= Duration::from_secs(PING_SECS) {
                l.last_ping = now;
                let _ = l.tx.send(PeerMsg::Ping { t });
            }
        }

        let gone = inner.graph.expire(now, Duration::from_secs(LSA_EXPIRY_SECS), &self.id);
        for g in &gone {
            inner.adverts.remove(g);
            changed = true;
        }

        let refresh = inner.last_lsa.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(LSA_REFRESH_SECS));
        if inner.links_changed || refresh {
            changed |= inner.links_changed;
            inner.links_changed = false;
            inner.last_lsa = Some(now);
            inner.seq = (inner.seq + 1).max(t);
            let mut links: Vec<LinkInfo> =
                inner.links.iter().map(|(p, l)| LinkInfo { peer: p.clone(), rtt_ms: l.rtt_ms }).collect();
            links.sort_by(|a, b| a.peer.cmp(&b.peer));
            let body = LsaBody { origin: self.id.clone(), seq: inner.seq, links, ts_ms: t, endpoint: self.endpoint.clone() };
            let lsa = self.identity.key.sign_json(&body);
            inner.graph.insert(body, now);
            let cert = self.identity.cert.clone();
            for l in inner.links.values() {
                let _ = l.tx.send(PeerMsg::Lsa { cert: cert.clone(), lsa: lsa.clone() });
            }
            inner.adverts.insert(self.id.clone(), (cert, lsa));
        }

        if inner.last_gossip.is_none_or(|t| now.duration_since(t) >= GOSSIP_EVERY) {
            inner.last_gossip = Some(now);
            let msg = Self::gossip_msg(&inner);
            for l in inner.links.values() {
                let _ = l.tx.send(msg.clone());
            }
        }

        inner.seen.sweep(now);
        inner.replied.retain(|_, (_, at)| now.duration_since(*at) < Duration::from_secs(SEEN_SECS));

        let save = std::mem::take(&mut inner.dirty).then(|| Saved {
            peers: inner.addrs.values().cloned().collect(),
            revoked: inner.revoked.iter().cloned().collect(),
        });
        drop(inner);
        if let (Some(saved), Some(path)) = (save, &self.peers_file) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = std::fs::write(path, serde_json::to_string_pretty(&saved).expect("serializes")) {
                tracing::warn!("couldn't save mesh peers: {e}");
            }
        }
        if changed {
            self.bump();
        }
    }

    // --- dialing --------------------------------------------------------------------------

    /// Peers the transport should dial now. Only the lower id dials, unless it hasn't managed
    /// to for 30 s (NAT, firewall), then the higher id tries too.
    pub fn dial_candidates(&self) -> Vec<PeerAddr> {
        let now = Instant::now();
        let mut inner = self.lock();
        let Inner { addrs, links, dial, .. } = &mut *inner;
        let mut out = Vec::new();
        for (id, addr) in addrs.iter() {
            if links.contains_key(id) {
                dial.remove(id);
                continue;
            }
            let d = dial.entry(id.clone()).or_insert(DialState {
                unlinked_since: now,
                next_try: now,
                backoff: Duration::from_secs(1),
                dialing: false,
            });
            let my_turn = self.id < *id || now.duration_since(d.unlinked_since) >= TAKE_OVER_DIAL;
            if my_turn && !d.dialing && d.next_try <= now {
                d.dialing = true;
                out.push(addr.clone());
            }
        }
        out
    }

    /// How a dial from `dial_candidates` went.
    pub fn dial_finished(&self, id: &str, ok: bool) {
        let mut inner = self.lock();
        if let Some(d) = inner.dial.get_mut(id) {
            d.dialing = false;
            if ok {
                d.backoff = Duration::from_secs(1);
            } else {
                // 1, 2, 4 … 30 s, plus up to 20% jitter so peers don't retry in lockstep.
                let mut b = [0u8; 1];
                let _ = getrandom::fill(&mut b);
                let jitter = d.backoff.mul_f64(f64::from(b[0]) / 255.0 * 0.2);
                d.next_try = Instant::now() + d.backoff + jitter;
                d.backoff = (d.backoff * 2).min(MAX_BACKOFF);
            }
        }
    }

    // --- routing --------------------------------------------------------------------------

    fn sign_env(&self, mut env: Envelope) -> Envelope {
        env.sig = self.identity.key.sign(&env.signed_text());
        env
    }

    /// Send `msg` toward `dst`: direct if linked, else via the best next hop; if that link is
    /// gone, try once more around it.
    fn send_toward(&self, inner: &mut Inner, dst: &str, msg: PeerMsg) -> bool {
        let mut avoid: Option<String> = None;
        for _ in 0..2 {
            let hop = if avoid.is_none() && inner.links.contains_key(dst) {
                Some(dst.to_string())
            } else {
                match &avoid {
                    None => inner.graph.next_hop(&self.id, dst),
                    Some(a) => inner.graph.next_hop_avoiding(&self.id, dst, a),
                }
            };
            let Some(hop) = hop else { return false };
            match inner.links.get(&hop) {
                Some(l) if l.tx.send(msg.clone()).is_ok() => return true,
                Some(_) => {
                    inner.links.remove(&hop);
                    inner.links_changed = true;
                }
                None => {}
            }
            avoid = Some(hop);
        }
        false
    }

    /// Route an envelope: deliver it here, or pass it on. `from`: the link it came in on.
    pub fn forward(self: &Arc<Self>, mut env: Envelope, from: Option<&str>) {
        let after = {
            let mut inner = self.lock();
            if env.dst == self.id {
                After::Deliver(env)
            } else {
                // The same transmission twice is a duplicate (a retry is a new transmission).
                if !inner.seen.first(&seen_key(&env), Instant::now()) && from.is_some() {
                    return;
                }
                if from.is_some() {
                    if env.ttl == 0 || env.hops.iter().any(|h| *h == self.id) {
                        return tracing::debug!(msg = %env.msg_id, "dropped: out of hops or looping");
                    }
                    env.ttl -= 1;
                    env.hops.push(self.id.clone());
                }
                let dst = env.dst.clone();
                let kind = env.kind;
                if self.send_toward(&mut inner, &dst, PeerMsg::Route { env: env.clone() }) {
                    After::Nothing
                } else if kind == EnvelopeKind::Request {
                    After::ReplyOffline(env)
                } else {
                    After::Nothing
                }
            }
        };
        match after {
            After::Nothing => {}
            After::Deliver(env) => self.deliver(env),
            After::ReplyOffline(env) => {
                let reply = MeshReply::Error { code: MeshErrorCode::Offline, message: format!("{} isn't reachable in the mesh right now", self.member_name(&env.dst)) };
                self.reply(&env, reply);
            }
        }
    }

    fn member_name(&self, id: &str) -> String {
        let inner = self.lock();
        inner.certs.get(id).map(|c| c.name.clone()).or_else(|| inner.addrs.get(id).map(|a| a.name.clone())).unwrap_or_else(|| id.to_string())
    }

    fn reply(self: &Arc<Self>, request: &Envelope, reply: MeshReply) {
        if request.src == self.id {
            // Our own request: hand it straight to the waiter.
            for tx in self.lock().pending.remove(&request.msg_id).unwrap_or_default() {
                let _ = tx.send(reply.clone());
            }
            return;
        }
        let env = self.sign_env(Envelope {
            msg_id: keys::random_id(),
            src: self.id.clone(),
            dst: request.src.clone(),
            ttl: DEFAULT_TTL,
            hops: Vec::new(),
            send: random_u32(),
            kind: EnvelopeKind::Response,
            req_id: Some(request.msg_id.clone()),
            body: serde_json::to_string(&reply).expect("serializes"),
            phone: None,
            sig: String::new(),
        });
        self.forward(env, None);
    }

    fn deliver(self: &Arc<Self>, env: Envelope) {
        let src_key = if env.src == self.id {
            Some(self.identity.key.public())
        } else {
            self.lock().certs.get(&env.src).map(|c| c.node_key.clone())
        };
        if !src_key.is_some_and(|k| keys::verify(&k, &env.signed_text(), &env.sig)) {
            return tracing::warn!(src = %env.src, "dropped a mesh message with a bad or unknown signature");
        }
        // Only after the signature checks out, so a forged copy can't shadow the real one.
        if !self.lock().seen.first(&seen_key(&env), Instant::now()) {
            return;
        }
        match env.kind {
            EnvelopeKind::Response => {
                let Some(req_id) = env.req_id.as_deref() else { return };
                let Some(waiters) = self.lock().pending.remove(req_id) else { return };
                let reply: MeshReply = serde_json::from_str(&env.body).unwrap_or_else(|e| MeshReply::Error {
                    code: MeshErrorCode::BadRequest,
                    message: format!("unreadable answer: {e}"),
                });
                for tx in waiters {
                    let _ = tx.send(reply.clone());
                }
            }
            EnvelopeKind::Request => {
                let phone = match env.phone.as_ref().map(|t| self.check_ticket(t)).transpose() {
                    Ok(p) => p,
                    Err(message) => return self.reply(&env, MeshReply::Error { code: MeshErrorCode::Refused, message }),
                };
                // A retry is the same asker with the same msg_id: the same phone (through any
                // workstation), or the same workstation. Never someone else's answer.
                let key = match &phone {
                    Some(p) => format!("phone:{}|{}", p.device_id, env.msg_id),
                    None => format!("node:{}|{}", env.src, env.msg_id),
                };
                {
                    let mut inner = self.lock();
                    if let Some((cached, _)) = inner.replied.get(&key) {
                        let cached = cached.clone();
                        drop(inner);
                        return self.reply(&env, cached);
                    }
                    if let Some(waiting) = inner.in_flight.get_mut(&key) {
                        waiting.push(env);
                        return;
                    }
                    inner.in_flight.insert(key.clone(), Vec::new());
                }
                let request: MeshRequest = match serde_json::from_str(&env.body) {
                    Ok(r) => r,
                    Err(e) => {
                        self.finish(&key, None);
                        let message = format!("unreadable request: {e}");
                        return self.reply(&env, MeshReply::Error { code: MeshErrorCode::BadRequest, message });
                    }
                };
                let Some(handler) = self.handler.get().cloned() else {
                    self.finish(&key, None);
                    let message = "this workstation isn't ready yet".to_string();
                    return self.reply(&env, MeshReply::Error { code: MeshErrorCode::Offline, message });
                };
                let node = self.clone();
                tokio::spawn(async move {
                    let reply = handler.handle(env.src.clone(), request, phone).await;
                    for waiting in node.finish(&key, Some(&reply)) {
                        node.reply(&waiting, reply.clone());
                    }
                    node.reply(&env, reply);
                });
            }
        }
    }

    /// A request is answered (or refused before it started): forget it as in flight, remember
    /// the answer for retries, and return the duplicates that waited for it.
    fn finish(&self, key: &str, reply: Option<&MeshReply>) -> Vec<Envelope> {
        let mut inner = self.lock();
        if let Some(reply) = reply {
            inner.replied.insert(key.to_string(), (reply.clone(), Instant::now()));
        }
        inner.in_flight.remove(key).unwrap_or_default()
    }

    /// Ask `dst` (any member, or this node) to do something, and wait for the answer.
    /// `msg_id`: reuse the caller's id on a retry so the target answers it only once.
    pub async fn request(
        self: &Arc<Self>,
        dst: &str,
        request: &MeshRequest,
        phone: Option<Signed>,
        msg_id: Option<String>,
        timeout: Duration,
    ) -> MeshReply {
        let msg_id = msg_id.filter(|m| !m.is_empty() && m.len() <= 64).unwrap_or_else(keys::random_id);
        let (tx, rx) = oneshot::channel();
        self.lock().pending.entry(msg_id.clone()).or_default().push(tx);
        let env = self.sign_env(Envelope {
            msg_id: msg_id.clone(),
            src: self.id.clone(),
            dst: dst.to_string(),
            ttl: DEFAULT_TTL,
            hops: Vec::new(),
            send: random_u32(),
            kind: EnvelopeKind::Request,
            req_id: None,
            body: serde_json::to_string(request).expect("serializes"),
            phone,
            sig: String::new(),
        });
        self.forward(env, None);
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => reply,
            _ => {
                self.lock().pending.remove(&msg_id);
                MeshReply::Error { code: MeshErrorCode::Timeout, message: format!("{} didn't answer in time", self.member_name(dst)) }
            }
        }
    }
}

fn seen_key(env: &Envelope) -> String {
    format!("{}|{}|{}", env.src, env.msg_id, env.send)
}

fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    getrandom::fill(&mut b).expect("system randomness");
    u32::from_le_bytes(b)
}

/// Keep `node` ticking until it's dropped by everyone else.
pub fn spawn_ticker(node: &Arc<Node>) -> tokio::task::JoinHandle<()> {
    let weak = Arc::downgrade(node);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let Some(node) = weak.upgrade() else { return };
            node.tick();
        }
    })
}

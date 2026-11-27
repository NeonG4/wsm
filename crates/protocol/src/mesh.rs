//! Leaderless mesh (see `docs/architecture-leaderless-mesh.md`): workstations link to each other
//! directly over `/ws/mesh/peer`, flood link-state adverts, and route requests through each other.
//! Phones dial any workstation over `/ws/mesh/phone` and reach the rest through it.
//!
//! Trust: the mesh has one **mesh key** (P-256). It signs a [`NodeCert`] for every workstation and
//! a [`PhoneTicket`] for every paired phone. For now the hub holds the mesh key and hands out
//! certificates to agents that authenticate to it the usual way; later the phone takes over.
//!
//! Everything signed travels as [`Signed`]: the exact JSON text that was signed, plus the signature,
//! so nobody has to re-serialize anything to check it.

use serde::{Deserialize, Serialize};

use crate::{AgentToHub, HubToAgent, Stats, WorkstationView};

/// Bumped on any breaking change to the mesh wire format.
pub const MESH_PROTOCOL: u32 = 1;
/// Keepalive ping on every peer link.
pub const PING_SECS: u64 = 5;
/// A link with no traffic for this long is dead (matches `OFFLINE_AFTER_SECS`).
pub const LINK_DEAD_SECS: u64 = 15;
/// Every node re-floods its link-state advert this often (and whenever its links change).
pub const LSA_REFRESH_SECS: u64 = 10;
/// A node whose advert hasn't been refreshed for this long is gone from the graph.
pub const LSA_EXPIRY_SECS: u64 = 45;
/// Hops an envelope may take.
pub const DEFAULT_TTL: u8 = 4;
/// Extra cost per hop on top of the measured round-trip time, so short paths win ties.
pub const HOP_COST_MS: u32 = 20;
/// How long a message id is remembered to drop duplicates.
pub const SEEN_SECS: u64 = 60;
/// Phone tickets last this long; the hub refreshes them while it's reachable.
pub const TICKET_DAYS: u64 = 7;

/// JSON text and a base64 (standard, padded) DER-free P-256 ECDSA signature (r||s, 64 bytes) over it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    pub body: String,
    pub sig: String,
}

/// A workstation's membership certificate, signed by the mesh key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeCert {
    /// The workstation id (the routing address).
    pub id: String,
    pub name: String,
    /// The node's P-256 public key, base64 SEC1 (uncompressed).
    pub node_key: String,
    pub issued_ms: u64,
}

/// A paired phone's pass into the mesh, signed by the mesh key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneTicket {
    pub device_id: String,
    pub device_name: String,
    /// The phone has Face ID set up: risky requests need `face_until_ms` in the future.
    pub passkey: bool,
    /// Until when a Face ID check done on the hub counts (Unix ms).
    #[serde(default)]
    pub face_until_ms: Option<u64>,
    pub issued_ms: u64,
    pub expires_ms: u64,
}

/// Where a mesh member can be dialed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAddr {
    pub id: String,
    pub name: String,
    /// `https://machine.tailnet.ts.net` (or `http://127.0.0.1:port` in tests).
    pub endpoint: String,
}

/// One live link in a link-state advert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkInfo {
    pub peer: String,
    pub rtt_ms: u32,
}

/// Link-state advert: who `origin` is directly linked to right now. Signed by origin's node key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LsaBody {
    pub origin: String,
    /// Grows with every advert, also across restarts (it starts from the clock).
    pub seq: u64,
    pub links: Vec<LinkInfo>,
    pub ts_ms: u64,
    /// Where origin can be dialed, if it listens.
    #[serde(default)]
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvelopeKind {
    Request,
    Response,
}

/// A message routed through the mesh. `src` signs it, so relays can't change it; relays only
/// lower `ttl` and append themselves to `hops`, which aren't signed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub msg_id: String,
    pub src: String,
    pub dst: String,
    pub ttl: u8,
    #[serde(default)]
    pub hops: Vec<String>,
    /// Random per transmission (a retry reuses `msg_id` but gets a new `send`), for the
    /// duplicate filter. Not signed.
    #[serde(default)]
    pub send: u32,
    pub kind: EnvelopeKind,
    /// For a response: the `msg_id` of the request it answers.
    #[serde(default)]
    pub req_id: Option<String>,
    /// JSON text: a [`MeshRequest`] or a [`MeshReply`].
    pub body: String,
    /// The phone this request is for, when a phone asked (the target checks it itself).
    #[serde(default)]
    pub phone: Option<Signed>,
    /// `src`'s signature over [`Envelope::signed_text`].
    pub sig: String,
}

impl Envelope {
    /// What `src` signs: everything except the fields relays change.
    pub fn signed_text(&self) -> String {
        let kind = match self.kind {
            EnvelopeKind::Request => "request",
            EnvelopeKind::Response => "response",
        };
        let phone = self.phone.as_ref().map(|p| p.sig.as_str()).unwrap_or("");
        format!(
            "wsm-mesh-env\n{}\n{}\n{}\n{kind}\n{}\n{phone}\n{}",
            self.msg_id,
            self.src,
            self.dst,
            self.req_id.as_deref().unwrap_or(""),
            self.body
        )
    }
}

/// What a routed request asks the target to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MeshRequest {
    /// Run a workstation request on the target, as if the hub had sent it. The target checks its
    /// own switches, and the phone ticket for risky ones.
    Agent { request: HubToAgent },
    /// The target's current view of itself (info, switches, latest stats).
    View,
    /// Is it there? Answered with `Pong`.
    Ping,
}

/// Why a mesh request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeshErrorCode {
    /// The target isn't in the mesh right now.
    Offline,
    /// No answer in time.
    Timeout,
    /// Refused by the target (switch off, not allowed over the mesh, bad ticket).
    Refused,
    /// The phone needs a fresh Face ID check (done through the hub), then retries.
    FaceId,
    /// The request didn't make sense.
    BadRequest,
}

/// The answer to a [`MeshRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
// Serialized straight away and never held in bulk.
#[allow(clippy::large_enum_variant)]
pub enum MeshReply {
    Agent { answer: AgentToHub },
    View { workstation: WorkstationView },
    Pong,
    Error { code: MeshErrorCode, message: String },
}

/// Workstation ↔ workstation, on `/ws/mesh/peer`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PeerMsg {
    /// First message from both sides. `nonce` is what the other side must sign.
    Hello { protocol: u32, mesh_key: String, cert: Signed, nonce: String },
    /// Signature (by the node key) over `wsm-mesh-proof\n<other's nonce>\n<my id>\n<other's id>`.
    Proof { sig: String },
    /// Handshake failed; the socket closes after this.
    Reject { reason: String },
    /// A link-state advert, with its origin's certificate so anyone can check it.
    Lsa { cert: Signed, lsa: Signed },
    Route { env: Envelope },
    /// Members we know how to dial, and phones that were unpaired.
    Gossip {
        peers: Vec<PeerAddr>,
        #[serde(default)]
        revoked: Vec<String>,
    },
    Ping { t: u64 },
    Pong { t: u64 },
}

/// A mesh member as the phone sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshMember {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub endpoint: Option<String>,
    /// In the routing graph right now.
    pub online: bool,
    /// Hops from the node the phone is talking to (0 = that node itself).
    #[serde(default)]
    pub hops: Option<u32>,
}

/// Phone → workstation on `/ws/mesh/phone`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PhoneToMesh {
    /// Must come first.
    Auth { ticket: Signed },
    /// `id` is the phone's own, echoed in the reply. The same `msg_id` on a retry through another
    /// workstation lets the target drop the duplicate.
    Request { id: u64, dst: String, msg_id: String, request: MeshRequest },
    /// A fresher ticket (after a Face ID check).
    Ticket { ticket: Signed },
}

/// Workstation → phone on `/ws/mesh/phone`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum MeshToPhone {
    /// Auth accepted: which workstation this is, and the mesh as it sees it.
    Welcome { node: String, members: Vec<MeshMember> },
    /// Membership or reachability changed.
    Members { members: Vec<MeshMember> },
    /// This workstation's own view (sent on connect and when it changes).
    Workstation { workstation: WorkstationView },
    /// This workstation's latest stats.
    Stats { id: String, stats: Stats },
    Reply { id: u64, reply: MeshReply },
}

/// `GET /api/mesh` on the hub: what a phone needs to talk to workstations without the hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneMeshInfo {
    pub mesh_key: String,
    pub ticket: Signed,
    pub members: Vec<PeerAddr>,
}

/// What a workstation tells the hub about its mesh side, in `Hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshHello {
    pub node_key: String,
    #[serde(default)]
    pub endpoint: Option<String>,
}

/// The hub's answer to a [`MeshHello`]: this workstation's certificate and who else is in the mesh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshGrant {
    pub mesh_key: String,
    pub cert: Signed,
    pub peers: Vec<PeerAddr>,
    #[serde(default)]
    pub revoked: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_text_ignores_relay_fields() {
        let mut env = Envelope {
            msg_id: "m".into(),
            src: "a".into(),
            dst: "c".into(),
            ttl: 4,
            hops: vec![],
            send: 0,
            kind: EnvelopeKind::Request,
            req_id: None,
            body: "{}".into(),
            phone: None,
            sig: String::new(),
        };
        let before = env.signed_text();
        env.ttl = 3;
        env.hops.push("b".into());
        env.send = 9;
        assert_eq!(env.signed_text(), before);
        env.dst = "x".into();
        assert_ne!(env.signed_text(), before);
    }

    #[test]
    fn peer_messages_are_tagged() {
        let json = serde_json::to_value(PeerMsg::Ping { t: 3 }).unwrap();
        assert_eq!(json, serde_json::json!({"type": "ping", "t": 3}));
        let req: PhoneToMesh = serde_json::from_value(serde_json::json!({
            "type": "request", "id": 1, "dst": "w", "msg_id": "x",
            "request": {"type": "agent", "request": {"type": "list_processes", "request_id": 9}}
        }))
        .unwrap();
        assert!(matches!(req, PhoneToMesh::Request { request: MeshRequest::Agent { .. }, .. }));
    }
}

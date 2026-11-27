//! The leaderless mesh (docs/architecture-leaderless-mesh.md): workstations link to each other
//! directly, flood link-state adverts, and route requests through each other, so no single
//! machine has to be up for the rest to be reachable.
//!
//! - [`keys`]: P-256 keys and signed documents.
//! - [`routing`]: the link-state graph (Dijkstra) and the duplicate filter.
//! - [`node`]: one node: links, adverts, forwarding, requests.
//! - [`transport`]: WebSocket links, dialing and the handshake.

pub mod keys;
pub mod node;
pub mod routing;
pub mod transport;

pub use keys::Key;
pub use node::{BoxFuture, Handler, Identity, Node, NodeOptions};
pub use transport::{NodeSlot, Running};

use wsm_protocol::mesh::{NodeCert, PhoneTicket, Signed, TICKET_DAYS};
use wsm_protocol::now_ms;

/// The mesh key's side: certificates for workstations and tickets for phones.
pub struct Authority {
    key: Key,
}

impl Authority {
    pub fn new(key: Key) -> Self {
        Self { key }
    }

    /// The mesh id everyone checks against.
    pub fn public(&self) -> String {
        self.key.public()
    }

    pub fn key(&self) -> &Key {
        &self.key
    }

    pub fn certify(&self, id: &str, name: &str, node_key: &str) -> Signed {
        self.key.sign_json(&NodeCert { id: id.into(), name: name.into(), node_key: node_key.into(), issued_ms: now_ms() })
    }

    /// A phone's ticket. `face_until_ms`: until when its last Face ID check counts.
    pub fn ticket(&self, device_id: &str, device_name: &str, passkey: bool, face_until_ms: Option<u64>) -> Signed {
        let now = now_ms();
        self.key.sign_json(&PhoneTicket {
            device_id: device_id.into(),
            device_name: device_name.into(),
            passkey,
            face_until_ms,
            issued_ms: now,
            expires_ms: now + TICKET_DAYS * 24 * 3600 * 1000,
        })
    }
}

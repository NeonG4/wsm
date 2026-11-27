//! The hub's part in the mesh, for the transition: it holds the mesh key, certifies agents that
//! authenticate to it the usual way, and gives paired phones a ticket so they can talk to
//! workstations directly when the hub is down. Unpaired phones are announced to the mesh.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use wsm_mesh::{Authority, Key};
use wsm_protocol::mesh::{MeshGrant, MeshHello, PeerAddr, PhoneMeshInfo};
use wsm_protocol::{HubToAgent, now_ms};

use crate::api::{ApiError, require_phone};
use crate::state::{Hub, ToAgent};
use crate::store::Store;

const KEY: &str = "mesh.key";
const MEMBERS: &str = "mesh.members";
const ISSUED: &str = "mesh.issued";
const REVOKED: &str = "mesh.revoked";

#[derive(Default)]
struct MeshState {
    members: BTreeMap<String, PeerAddr>,
    /// Phones that got a ticket (so we notice when one is unpaired).
    issued: BTreeSet<String>,
    revoked: BTreeSet<String>,
    /// Workstations that asked for a mesh certificate (they understand mesh messages).
    agents: HashSet<String>,
}

pub struct MeshHub {
    authority: Authority,
    state: Mutex<MeshState>,
}

fn load<T: serde::de::DeserializeOwned + Default>(store: &Store, key: &str) -> T {
    store.kv_get(key).ok().flatten().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save<T: serde::Serialize>(store: &Store, key: &str, value: &T) {
    if let Err(e) = store.kv_set(key, &serde_json::to_string(value).expect("serializes")) {
        tracing::warn!("couldn't save {key}: {e:#}");
    }
}

/// Only plain web addresses: `https://…`, or `http://` for local tests.
fn valid_endpoint(e: &str) -> bool {
    e.len() <= 200
        && (e.starts_with("https://") || e.starts_with("http://"))
        && !e.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl MeshHub {
    /// The mesh key and what we know, from the hub database (a new key on first use).
    pub fn load(store: &Store) -> Self {
        let key = store
            .kv_get(KEY)
            .ok()
            .flatten()
            .and_then(|k| Key::from_b64(&k).ok())
            .unwrap_or_else(|| {
                let k = Key::generate();
                if let Err(e) = store.kv_set(KEY, &k.to_b64()) {
                    tracing::warn!("couldn't save the mesh key: {e:#}");
                }
                k
            });
        let members: Vec<PeerAddr> = load(store, MEMBERS);
        let state = MeshState {
            members: members.into_iter().map(|m| (m.id.clone(), m)).collect(),
            issued: load(store, ISSUED),
            revoked: load(store, REVOKED),
            agents: HashSet::new(),
        };
        Self { authority: Authority::new(key), state: Mutex::new(state) }
    }

    fn lock(&self) -> MutexGuard<'_, MeshState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn public(&self) -> String {
        self.authority.public()
    }

    /// Certify an agent that just authenticated. Returns its grant, and whether the other
    /// members should hear about it (new or moved endpoint).
    pub fn grant(&self, store: &Store, id: &str, name: &str, hello: &MeshHello) -> (MeshGrant, bool) {
        let mut st = self.lock();
        let mut news = false;
        if let Some(endpoint) = hello.endpoint.as_deref().filter(|e| valid_endpoint(e)) {
            let addr = PeerAddr { id: id.into(), name: name.into(), endpoint: endpoint.trim_end_matches('/').into() };
            if st.members.get(id) != Some(&addr) {
                st.members.insert(id.into(), addr);
                save(store, MEMBERS, &st.members.values().collect::<Vec<_>>());
                news = true;
            }
        }
        let grant = MeshGrant {
            mesh_key: self.authority.public(),
            cert: self.authority.certify(id, name, &hello.node_key),
            peers: st.members.values().filter(|m| m.id != id).cloned().collect(),
            revoked: st.revoked.iter().cloned().collect(),
        };
        (grant, news)
    }

    pub fn member_connected(&self, id: &str) {
        self.lock().agents.insert(id.to_string());
    }

    /// A ticket for a phone, plus where the workstations are.
    pub fn phone_info(&self, store: &Store, device_id: &str, device_name: &str, passkey: bool, face_until_ms: Option<u64>) -> PhoneMeshInfo {
        let mut st = self.lock();
        if st.issued.insert(device_id.to_string()) {
            save(store, ISSUED, &st.issued);
        }
        PhoneMeshInfo {
            mesh_key: self.authority.public(),
            ticket: self.authority.ticket(device_id, device_name, passkey, face_until_ms),
            members: st.members.values().cloned().collect(),
        }
    }

    /// Phones that had tickets and are no longer paired. Returns whether the list grew.
    pub fn sweep_unpaired(&self, store: &Store) -> bool {
        let Ok(devices) = store.list_devices() else { return false };
        let paired: HashSet<String> = devices.into_iter().map(|d| d.id).collect();
        let mut st = self.lock();
        let gone: Vec<String> = st.issued.iter().filter(|d| !paired.contains(*d)).cloned().collect();
        if gone.is_empty() {
            return false;
        }
        for d in gone {
            st.issued.remove(&d);
            tracing::info!(device = %d, "phone unpaired: telling the mesh its ticket is void");
            st.revoked.insert(d);
        }
        save(store, ISSUED, &st.issued);
        save(store, REVOKED, &st.revoked);
        true
    }

    fn news(&self) -> (Vec<String>, Vec<PeerAddr>, Vec<String>) {
        let st = self.lock();
        (st.agents.iter().cloned().collect(), st.members.values().cloned().collect(), st.revoked.iter().cloned().collect())
    }
}

/// Send the member list and revocations to every connected mesh agent (but `except`).
pub async fn tell_members(hub: &Arc<Hub>, except: Option<&str>) {
    let (agents, peers, revoked) = hub.mesh.news();
    for id in agents.iter().filter(|a| Some(a.as_str()) != except) {
        let peers = peers.iter().filter(|p| p.id != *id).cloned().collect();
        let msg = HubToAgent::MeshPeers { peers, revoked: revoked.clone() };
        // Offline ones hear it in their grant next time.
        let _ = hub.send_to_agent(id, ToAgent::Json(msg)).await;
    }
}

/// Notice unpaired phones (`wsm revoke` edits the database from another process).
pub async fn run(hub: Arc<Hub>) {
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    loop {
        tick.tick().await;
        if hub.mesh.sweep_unpaired(&hub.store) {
            tell_members(&hub, None).await;
        }
    }
}

/// `GET /api/mesh`: the phone's ticket and the workstations' addresses.
pub async fn info(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<PhoneMeshInfo>, ApiError> {
    let device = require_phone(&hub, &headers)?;
    let passkey = hub.store.passkey(&device.id)?.is_some();
    let face_until = hub.webauthn.verified_left(&device.id).map(|left| now_ms() + left.as_millis() as u64);
    Ok(Json(hub.mesh.phone_info(&hub.store, &device.id, &device.name, passkey, face_until)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_protocol::mesh::{NodeCert, PhoneTicket};

    #[test]
    fn grants_certify_and_share_members() {
        let store = Store::open_in_memory().unwrap();
        let mesh = MeshHub::load(&store);
        let node = Key::generate();
        let hello = MeshHello { node_key: node.public(), endpoint: Some("https://a.ts.net/".into()) };
        let (g, news) = mesh.grant(&store, "a", "A", &hello);
        assert!(news);
        let cert: NodeCert = wsm_mesh::keys::open(&g.cert, &g.mesh_key).unwrap();
        assert_eq!((cert.id.as_str(), cert.node_key.as_str()), ("a", node.public().as_str()));
        assert!(g.peers.is_empty());
        let (_, news) = mesh.grant(&store, "a", "A", &hello);
        assert!(!news, "same endpoint again isn't news");
        let (g, _) = mesh.grant(&store, "b", "B", &MeshHello { node_key: Key::generate().public(), endpoint: Some("javascript:x".into()) });
        assert_eq!(g.peers.len(), 1);
        assert_eq!(g.peers[0].endpoint, "https://a.ts.net");
        // Survives a restart with the same key.
        let again = MeshHub::load(&store);
        assert_eq!(again.public(), mesh.public());
        assert_eq!(again.lock().members.len(), 1);
    }

    #[test]
    fn unpaired_phones_are_revoked() {
        let store = Store::open_in_memory().unwrap();
        let mesh = MeshHub::load(&store);
        let info = mesh.phone_info(&store, "gone-phone", "Old iPhone", true, None);
        let t: PhoneTicket = wsm_mesh::keys::open(&info.ticket, &info.mesh_key).unwrap();
        assert!(t.passkey && t.expires_ms > now_ms());
        assert!(mesh.sweep_unpaired(&store));
        assert!(mesh.lock().revoked.contains("gone-phone"));
        assert!(!mesh.sweep_unpaired(&store));
    }
}

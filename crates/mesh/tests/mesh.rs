//! In-process mesh tests: nodes linked by channels (through the real handshake), and one test
//! over real WebSockets on localhost. Covers the graph cases from the design's test plan.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use wsm_mesh::{Authority, BoxFuture, Handler, Identity, Key, Node, NodeOptions, NodeSlot, Running};
use wsm_protocol::mesh::{
    DEFAULT_TTL, Envelope, EnvelopeKind, MeshErrorCode, MeshReply, MeshRequest, PeerAddr, PhoneTicket,
};

/// Answers every request with who handled it, for whom, and counts the requests.
struct Recorder {
    id: String,
    count: AtomicUsize,
}

impl Handler for Recorder {
    fn handle(&self, src: String, request: MeshRequest, phone: Option<PhoneTicket>) -> BoxFuture<MeshReply> {
        self.count.fetch_add(1, Ordering::SeqCst);
        let id = self.id.clone();
        Box::pin(async move {
            if matches!(request, MeshRequest::View) {
                // Slow, so retries arrive while it's still working.
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let who = phone.map(|p| p.device_name).unwrap_or_default();
            MeshReply::Error { code: MeshErrorCode::Refused, message: format!("{id} from {src} phone={who}") }
        })
    }
}

struct TestNode {
    run: Running,
    rec: Arc<Recorder>,
}

impl TestNode {
    fn node(&self) -> &Arc<Node> {
        &self.run.node
    }
}

fn make(auth: &Authority, id: &str, endpoint: Option<String>) -> TestNode {
    let key = Key::generate();
    let cert = auth.certify(id, &format!("Node {id}"), &key.public());
    let node = Node::new(Identity::new(key, cert, auth.public()).unwrap(), NodeOptions { endpoint, peers_file: None });
    let rec = Arc::new(Recorder { id: id.into(), count: AtomicUsize::new(0) });
    node.set_handler(rec.clone());
    TestNode { run: Running::start(node), rec }
}

/// An in-memory link through the real handshake. Abort the handles to cut it.
fn link(a: &Arc<Node>, b: &Arc<Node>) -> [JoinHandle<()>; 2] {
    let (a_out, b_in) = mpsc::channel(256);
    let (b_out, a_in) = mpsc::channel(256);
    let (a, b) = (a.clone(), b.clone());
    let b_id = b.id.clone();
    [
        tokio::spawn(async move {
            let _ = wsm_mesh::transport::run_link(a, a_out, a_in, true, Some(&b_id)).await;
        }),
        tokio::spawn(async move {
            let _ = wsm_mesh::transport::run_link(b, b_out, b_in, false, None).await;
        }),
    ]
}

fn cut(handles: [JoinHandle<()>; 2]) {
    for h in handles {
        h.abort();
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

async fn ping(from: &Arc<Node>, to: &str) -> MeshReply {
    from.request(to, &MeshRequest::Ping, None, None, Duration::from_secs(3)).await
}

fn handled_by(reply: &MeshReply) -> String {
    match reply {
        MeshReply::Error { code: MeshErrorCode::Refused, message } => message.split(' ').next().unwrap().to_string(),
        other => panic!("unexpected reply {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn relays_through_a_middle_node() {
    let auth = Authority::new(Key::generate());
    let (a, b, c) = (make(&auth, "a", None), make(&auth, "b", None), make(&auth, "c", None));
    let _ab = link(a.node(), b.node());
    let _bc = link(b.node(), c.node());
    until("a can route to c", || a.node().reachable("c")).await;
    let reply = ping(a.node(), "c").await;
    assert_eq!(handled_by(&reply), "c");
    assert_eq!(a.node().status()["routes"]["c"], "b");
    // The answer came back the same way.
    assert_eq!(c.rec.count.load(Ordering::SeqCst), 1);
    assert_eq!(b.rec.count.load(Ordering::SeqCst), 0);
    // Hop counts as the phone sees them.
    let members = a.node().members();
    let hops: HashMap<_, _> = members.iter().map(|m| (m.id.as_str(), m.hops)).collect();
    assert_eq!(hops["a"], Some(0));
    assert_eq!(hops["b"], Some(1));
    assert_eq!(hops["c"], Some(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn reroutes_when_a_node_goes_down() {
    let auth = Authority::new(Key::generate());
    let nodes: Vec<TestNode> = ["a", "b", "c", "d"].iter().map(|id| make(&auth, id, None)).collect();
    let n = |i: usize| nodes[i].node();
    // Square a-b-c-d-a: two ways from a to c.
    let ab = link(n(0), n(1));
    let bc = link(n(1), n(2));
    let _cd = link(n(2), n(3));
    let _da = link(n(3), n(0));
    until("a reaches c", || n(0).reachable("c")).await;
    assert_eq!(handled_by(&ping(n(0), "c").await), "c");

    // b dies: both its links drop.
    cut(ab);
    cut(bc);
    nodes[1].node().close();
    until("a's route to c avoids b", || n(0).status()["routes"]["c"] == "d").await;
    assert_eq!(handled_by(&ping(n(0), "c").await), "c");
    until("b is offline for a", || n(0).members().iter().any(|m| m.id == "b" && !m.online)).await;
    let reply = ping(n(0), "b").await;
    assert!(matches!(reply, MeshReply::Error { code: MeshErrorCode::Offline, .. }), "{reply:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn partition_heals_and_unknown_targets_are_offline() {
    let auth = Authority::new(Key::generate());
    let (a, b) = (make(&auth, "a", None), make(&auth, "b", None));
    let reply = ping(a.node(), "b").await;
    assert!(matches!(reply, MeshReply::Error { code: MeshErrorCode::Offline, .. }), "{reply:?}");
    let ab = link(a.node(), b.node());
    until("linked", || a.node().reachable("b")).await;
    cut(ab);
    until("partitioned", || !a.node().reachable("b")).await;
    let _ab = link(a.node(), b.node());
    until("healed", || a.node().reachable("b")).await;
    assert_eq!(handled_by(&ping(a.node(), "b").await), "b");
    // A node answers requests to itself too.
    assert_eq!(handled_by(&ping(a.node(), "a").await), "a");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_retry_through_another_node_runs_once() {
    let auth = Authority::new(Key::generate());
    let (a, b, c) = (make(&auth, "a", None), make(&auth, "b", None), make(&auth, "c", None));
    let _ab = link(a.node(), b.node());
    let _bc = link(b.node(), c.node());
    let _ac = link(a.node(), c.node());
    until("full mesh", || a.node().reachable("c") && b.node().reachable("c")).await;
    let ticket = auth.ticket("phone-1", "iPhone", false, None);
    // The phone sends through a, gives up, and retries through b with the same msg_id while
    // c is still working on it; later a third copy comes in after it finished.
    let first = a.node().request("c", &MeshRequest::View, Some(ticket.clone()), Some("m-1".into()), Duration::from_secs(3));
    let second = b.node().request("c", &MeshRequest::View, Some(ticket.clone()), Some("m-1".into()), Duration::from_secs(3));
    let (r1, r2) = tokio::join!(first, second);
    let r3 = a.node().request("c", &MeshRequest::View, Some(ticket), Some("m-1".into()), Duration::from_secs(3)).await;
    for r in [&r1, &r2, &r3] {
        assert_eq!(handled_by(r), "c");
        let MeshReply::Error { message, .. } = r else { unreachable!() };
        assert!(message.ends_with("phone=iPhone"), "{message}");
    }
    assert_eq!(c.rec.count.load(Ordering::SeqCst), 1, "the target ran the request once");

    // Another phone that happens to use the same msg_id gets its own answer, not phone-1's.
    let other = auth.ticket("phone-2", "iPad", false, None);
    let r = a.node().request("c", &MeshRequest::View, Some(other), Some("m-1".into()), Duration::from_secs(3)).await;
    let MeshReply::Error { message, .. } = &r else { panic!("{r:?}") };
    assert!(message.ends_with("phone=iPad"), "{message}");
    assert_eq!(c.rec.count.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn tickets_are_checked_and_revocations_spread() {
    let auth = Authority::new(Key::generate());
    let (a, b) = (make(&auth, "a", None), make(&auth, "b", None));
    let _ab = link(a.node(), b.node());
    until("linked", || a.node().reachable("b")).await;

    let forged = Authority::new(Key::generate()).ticket("phone-1", "iPhone", false, None);
    let reply = a.node().request("b", &MeshRequest::Ping, Some(forged), None, Duration::from_secs(3)).await;
    assert!(matches!(&reply, MeshReply::Error { code: MeshErrorCode::Refused, message } if message.contains("phone ticket")), "{reply:?}");

    let ticket = auth.ticket("phone-1", "iPhone", false, None);
    assert!(b.node().check_ticket(&ticket).is_ok());
    a.node().revoke_phones(["phone-1".to_string()]);
    a.node().tick();
    until("b hears of the revocation", || b.node().check_ticket(&ticket).is_err()).await;
    let reply = a.node().request("b", &MeshRequest::Ping, Some(ticket), None, Duration::from_secs(3)).await;
    assert!(matches!(&reply, MeshReply::Error { code: MeshErrorCode::Refused, message } if message.contains("unpaired")), "{reply:?}");
    assert_eq!(b.rec.count.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_and_tampering_are_refused() {
    let auth = Authority::new(Key::generate());
    let other = Authority::new(Key::generate());
    let (a, b, c) = (make(&auth, "a", None), make(&auth, "b", None), make(&auth, "c", None));
    let stranger = make(&other, "x", None);
    let _ax = link(a.node(), stranger.node());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(a.node().linked().is_empty(), "different mesh");
    // A node can't run with a certificate made out for someone else's key.
    let thief_key = Key::generate();
    assert!(Identity::new(thief_key, auth.certify("b", "fake b", &Key::generate().public()), auth.public()).is_err());
    let _ab = link(a.node(), b.node());
    let _bc = link(b.node(), c.node());
    until("a reaches c", || a.node().reachable("c")).await;

    // A relay that changes a signed request: c drops it, so nothing runs.
    let mut env = Envelope {
        msg_id: "t-1".into(),
        src: "a".into(),
        dst: "c".into(),
        ttl: DEFAULT_TTL,
        hops: vec![],
        send: 1,
        kind: EnvelopeKind::Request,
        req_id: None,
        body: serde_json::to_string(&MeshRequest::Ping).unwrap(),
        phone: None,
        sig: String::new(),
    };
    env.sig = a.node().key().sign(&env.signed_text());
    let mut tampered = env.clone();
    tampered.body = serde_json::to_string(&MeshRequest::View).unwrap();
    c.node().forward(tampered, Some("b"));
    // Out of hops: dropped by the relay.
    let mut spent = env.clone();
    spent.msg_id = "t-2".into();
    spent.ttl = 0;
    spent.sig = a.node().key().sign(&spent.signed_text());
    b.node().forward(spent, Some("a"));
    // A loop (the relay is already in the path): dropped.
    let mut looped = env.clone();
    looped.msg_id = "t-3".into();
    looped.hops = vec!["b".into()];
    looped.sig = a.node().key().sign(&looped.signed_text());
    b.node().forward(looped, Some("a"));
    // The genuine one, twice over the link: runs once.
    c.node().forward(env.clone(), Some("b"));
    c.node().forward(env, Some("b"));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(c.rec.count.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn three_nodes_over_websockets() {
    let auth = Authority::new(Key::generate());
    let mut nodes = Vec::new();
    for id in ["a", "b", "c"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let t = make(&auth, id, Some(endpoint.clone()));
        let slot = NodeSlot::default();
        slot.set(Some(t.node().clone()));
        tokio::spawn(async move { axum::serve(listener, wsm_mesh::transport::router(slot)).await.unwrap() });
        nodes.push((t, endpoint));
    }
    let addr = |i: usize| PeerAddr { id: nodes[i].0.node().id.clone(), name: String::new(), endpoint: nodes[i].1.clone() };
    // The lower id dials: a dials b, b dials c. Nobody is told about a<->c.
    nodes[0].0.node().add_peer(addr(1));
    nodes[2].0.node().add_peer(addr(1));
    nodes[1].0.node().add_peer(addr(2));
    let a = nodes[0].0.node().clone();
    until("a reaches c through b", || a.reachable("c")).await;
    assert_eq!(handled_by(&ping(&a, "c").await), "c");
    // Gossip and adverts teach a where c is; a (lower id) then dials c directly.
    until("a links c directly", || a.linked().contains(&"c".to_string())).await;
    until("a's route to c is direct", || a.status()["routes"]["c"] == "c").await;
}

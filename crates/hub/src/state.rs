//! In-memory registry of workstations and their presence.
//!
//! Every change is broadcast to connected phones as a [`HubToPhone`] event.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, oneshot};
use wsm_protocol::messages::{RequestId, SessionId};
use wsm_protocol::{
    AgentToHub, Capabilities, HubToAgent, HubToPhone, OFFLINE_AFTER_SECS, PendingPower, Presence,
    Stats, WorkstationInfo, WorkstationView, now_ms,
};

use crate::HubConfig;
use crate::alerts::AlertEvent;
use crate::push::Push;
use crate::store::Store;

/// Wrong pairing codes tolerated within [`PAIRING_FAILURE_WINDOW_MS`] before all codes are voided.
const MAX_PAIRING_FAILURES: usize = 5;
const PAIRING_FAILURE_WINDOW_MS: u64 = 10 * 60 * 1000;

/// How long to wait for an agent to answer a request from a phone.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Identifies one agent socket, so a stale socket can't overwrite a newer connection's state.
pub type ConnId = u64;

/// Something to send down an agent's socket.
#[derive(Debug)]
pub enum ToAgent {
    Json(HubToAgent),
    /// Terminal keystrokes, already framed with their session id.
    Binary(Vec<u8>),
}

struct Conn {
    id: ConnId,
    /// Requests to the agent (process list, kill, terminal…).
    tx: mpsc::Sender<ToAgent>,
}

/// What a phone's terminal socket hears about its session.
#[derive(Debug, PartialEq)]
pub enum TermEvent {
    Output(Vec<u8>),
    Opened,
    Exited(Option<i32>),
    Failed(String),
}

/// Buffered terminal events per session before a slow phone is cut off.
const TERM_BUFFER: usize = 1024;

struct TermRoute {
    workstation: String,
    phone: mpsc::Sender<TermEvent>,
}

/// Result of checking an agent's token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentAuth {
    /// The primary's own agent (in-process secret).
    Primary,
    /// A secondary that joined with a token from this hub (the token's id).
    Secondary(String),
    Refused,
}

/// Why a request to an agent didn't get an answer.
#[derive(Debug, PartialEq, Eq)]
pub enum RequestError {
    UnknownWorkstation,
    Offline,
    Timeout,
}

/// Waiting requests: which workstation was asked, and who to hand the answer to.
type PendingMap = HashMap<RequestId, (String, oneshot::Sender<AgentToHub>)>;

struct Entry {
    view: WorkstationView,
    conn: Option<Conn>,
}

#[derive(Default)]
struct Registry {
    workstations: HashMap<String, Entry>,
}

impl Registry {
    /// The entry for `id`, only if `conn` is still its current connection.
    fn current(&mut self, id: &str, conn: ConnId) -> Option<&mut Entry> {
        self.workstations.get_mut(id).filter(|e| e.conn.as_ref().is_some_and(|c| c.id == conn))
    }

    /// Mark online workstations that have gone quiet as `Lost`. Returns the changed views.
    fn expire(&mut self, now: u64) -> Vec<WorkstationView> {
        let cutoff = now.saturating_sub(OFFLINE_AFTER_SECS * 1000);
        self.workstations
            .values_mut()
            .filter(|e| e.view.presence == Presence::Online && e.view.last_seen_ms < cutoff)
            .map(|e| {
                e.view.presence = Presence::Lost;
                e.view.clone()
            })
            .collect()
    }

    fn snapshot(&self) -> Vec<WorkstationView> {
        let mut list: Vec<_> = self.workstations.values().map(|e| e.view.clone()).collect();
        // Primary first, then alphabetical.
        list.sort_by(|a, b| {
            b.info
                .is_primary
                .cmp(&a.info.is_primary)
                .then_with(|| a.info.name.to_lowercase().cmp(&b.info.name.to_lowercase()))
        });
        list
    }
}

pub struct Hub {
    pub config: HubConfig,
    pub store: Store,
    registry: Mutex<Registry>,
    pairing_failures: Mutex<Vec<u64>>,
    events: broadcast::Sender<HubToPhone>,
    next_conn: AtomicU64,
    /// Requests sent to agents, waiting for their response.
    pending: Mutex<PendingMap>,
    next_request: AtomicU64,
    /// Open terminal sessions: which phone socket gets each session's output.
    terms: Mutex<HashMap<SessionId, TermRoute>>,
    next_session: AtomicU32,
    /// Feeds the alert engine (set once it's running; tests run without it).
    alerts: OnceLock<mpsc::UnboundedSender<AlertEvent>>,
    pub push: OnceLock<std::sync::Arc<Push>>,
    /// "Notify me when it ends": (workstation, pid) → devices that asked.
    watches: Mutex<HashMap<(String, u32), Vec<String>>>,
    /// Face ID challenges and recent verifications.
    pub webauthn: crate::webauthn::Sessions,
    /// Saved commands running in the background for a phone.
    pub runs: crate::runs::Runs,
    /// Wakes the scheduler when a schedule is added or changed.
    pub schedules_changed: tokio::sync::Notify,
    /// Claude conversations.
    pub assistant: crate::assistant::Assistant,
    pub queue: crate::queue::Queue,
    pub history: crate::history::History,
    pub agents: crate::agents::Agents,
    /// Claude Code hooks waiting for the phone (away mode).
    pub claude: crate::claude_remote::ClaudeRemote,
    /// Network checks' latest results.
    pub checks: crate::checks::Checks,
    /// Terminal sessions, kept running while no phone shows them.
    pub kept_terms: crate::term_ws::KeptTerms,
    /// The mesh key, certificates for agents and tickets for phones.
    pub mesh: crate::mesh::MeshHub,
}

impl Hub {
    pub fn new(config: HubConfig, store: Store) -> Self {
        // Workstations seen before are listed as offline until they reconnect.
        let mut registry = Registry::default();
        for view in store.known_workstations().unwrap_or_default() {
            registry.workstations.insert(view.info.id.clone(), Entry { view, conn: None });
        }
        let mesh = crate::mesh::MeshHub::load(&store);
        Self {
            mesh,
            config,
            store,
            registry: Mutex::new(registry),
            pairing_failures: Mutex::default(),
            events: broadcast::channel(256).0,
            next_conn: AtomicU64::new(1),
            pending: Mutex::default(),
            next_request: AtomicU64::new(1),
            terms: Mutex::default(),
            next_session: AtomicU32::new(1),
            alerts: OnceLock::new(),
            push: OnceLock::new(),
            watches: Mutex::default(),
            webauthn: crate::webauthn::Sessions::default(),
            runs: crate::runs::Runs::default(),
            schedules_changed: tokio::sync::Notify::new(),
            assistant: crate::assistant::Assistant::default(),
            queue: crate::queue::Queue::default(),
            history: crate::history::History::default(),
            agents: crate::agents::Agents::default(),
            claude: Default::default(),
            checks: Default::default(),
            kept_terms: Default::default(),
        }
    }

    /// Web origins passkeys may come from: the hosted app, plus the local dev server only when
    /// `WSM_DEV=1` (otherwise any page on localhost:5173 on a paired phone could pass Face ID).
    pub fn allowed_origins(&self) -> Vec<String> {
        let mut origins = Vec::new();
        if std::env::var("WSM_DEV").is_ok_and(|v| v == "1") {
            origins.extend(["http://localhost:5173".to_string(), "http://127.0.0.1:5173".to_string()]);
        }
        if let Some(app) = &self.config.push_subject
            && app.starts_with("https://")
        {
            origins.push(app.trim_end_matches('/').to_string());
        }
        origins
    }

    /// Does this phone need a fresh Face ID check before a risky action?
    pub fn needs_face_id(&self, device_id: &str) -> bool {
        self.store.passkey(device_id).ok().flatten().is_some() && self.webauthn.verified_left(device_id).is_none()
    }

    /// The current Claude settings, if Claude is turned on.
    pub fn assistant_config(&self) -> Option<crate::assistant::AssistantConfig> {
        self.config.assistant.as_ref().and_then(|rx| rx.borrow().clone())
    }

    /// Schedules changed: let the scheduler look again now.
    pub fn schedules_updated(&self) {
        self.schedules_changed.notify_one();
    }

    /// Bookkeeping after a control went through: remember a pending shutdown/restart so
    /// phones can show it and offer Cancel.
    pub fn after_control(&self, id: &str, control: &wsm_protocol::Control) {
        use wsm_protocol::Control;
        match control {
            Control::Shutdown { delay_secs } | Control::Restart { delay_secs } if *delay_secs > 0 => {
                let restart = matches!(control, Control::Restart { .. });
                let at_ms = now_ms() + u64::from(*delay_secs) * 1000;
                self.set_pending_power(id, Some(PendingPower { restart, at_ms }));
            }
            Control::CancelShutdown => self.set_pending_power(id, None),
            _ => {}
        }
    }

    pub fn set_alerts(&self, tx: mpsc::UnboundedSender<AlertEvent>) {
        let _ = self.alerts.set(tx);
    }

    pub fn alert(&self, event: AlertEvent) {
        if let Some(tx) = self.alerts.get() {
            let _ = tx.send(event);
        }
    }

    /// Notify every phone that has notifications on.
    pub fn broadcast(&self, note: wsm_protocol::PushNotification) {
        self.alert(AlertEvent::Broadcast(note));
    }

    pub fn add_watch(&self, workstation: &str, pid: u32, device_id: &str) {
        let mut watches = self.watches.lock().unwrap_or_else(|e| e.into_inner());
        let devices = watches.entry((workstation.to_string(), pid)).or_default();
        if !devices.iter().any(|d| d == device_id) {
            devices.push(device_id.to_string());
        }
    }

    pub fn take_watch(&self, workstation: &str, pid: u32) -> Vec<String> {
        self.watches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(workstation.to_string(), pid))
            .unwrap_or_default()
    }

    fn terms(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, TermRoute>> {
        self.terms.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn agent_tx(&self, id: &str) -> Result<mpsc::Sender<ToAgent>, RequestError> {
        let reg = self.registry();
        let entry = reg.workstations.get(id).ok_or(RequestError::UnknownWorkstation)?;
        match (&entry.conn, entry.view.presence) {
            (Some(conn), Presence::Online) => Ok(conn.tx.clone()),
            _ => Err(RequestError::Offline),
        }
    }

    /// Send something to an agent without waiting for an answer.
    pub async fn send_to_agent(&self, id: &str, msg: ToAgent) -> Result<(), RequestError> {
        self.agent_tx(id)?.send(msg).await.map_err(|_| RequestError::Offline)
    }

    /// Ask a workstation to start a terminal. Events for it arrive on the returned channel.
    pub async fn open_terminal(
        &self,
        id: &str,
        cols: u16,
        rows: u16,
        requested_by: &str,
    ) -> Result<(SessionId, mpsc::Receiver<TermEvent>), RequestError> {
        let agent = self.agent_tx(id)?;
        let session = self.next_session.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(TERM_BUFFER);
        self.terms().insert(session, TermRoute { workstation: id.to_string(), phone: tx });
        let open = HubToAgent::TermOpen { session, cols, rows, requested_by: Some(requested_by.to_string()) };
        if agent.send(ToAgent::Json(open)).await.is_err() {
            self.terms().remove(&session);
            return Err(RequestError::Offline);
        }
        Ok((session, rx))
    }

    /// Something happened in a terminal session (from the agent `from`). Delivered to its phone,
    /// but only if the session really is on that workstation.
    pub fn term_event(&self, from: &str, session: SessionId, event: TermEvent) {
        let ends = matches!(event, TermEvent::Exited(_) | TermEvent::Failed(_));
        let mut terms = self.terms();
        let Some(route) = terms.get(&session) else { return };
        if route.workstation != from {
            tracing::warn!(from, session, "agent tried to write into another workstation's terminal");
            return;
        }
        if route.phone.try_send(event).is_err() {
            // The phone can't keep up (or left). Dropping output would garble the screen, so end it.
            tracing::warn!(session, "terminal output backed up; closing the session");
            let route = terms.remove(&session).expect("present");
            drop(terms);
            self.close_on_agent(&route.workstation, session);
            return;
        }
        if ends {
            terms.remove(&session);
        }
    }

    /// The phone left: stop routing and tell the agent to end the shell.
    pub fn close_terminal(&self, session: SessionId) {
        let route = self.terms().remove(&session);
        if let Some(route) = route {
            self.close_on_agent(&route.workstation, session);
        }
    }

    fn close_on_agent(&self, workstation: &str, session: SessionId) {
        if let Ok(agent) = self.agent_tx(workstation) {
            let _ = agent.try_send(ToAgent::Json(HubToAgent::TermClose { session }));
        }
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, PendingMap> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Current view of one workstation.
    pub fn view(&self, id: &str) -> Option<WorkstationView> {
        self.registry().workstations.get(id).map(|e| e.view.clone())
    }

    /// Send a request to a workstation's agent and wait for its answer.
    pub async fn request(
        &self,
        id: &str,
        make: impl FnOnce(RequestId) -> HubToAgent,
    ) -> Result<AgentToHub, RequestError> {
        self.request_with_timeout(id, make, REQUEST_TIMEOUT).await
    }

    /// Like `request`, for things that legitimately take a while (saved commands, services).
    pub async fn request_with_timeout(
        &self,
        id: &str,
        make: impl FnOnce(RequestId) -> HubToAgent,
        wait: Duration,
    ) -> Result<AgentToHub, RequestError> {
        let agent = self.agent_tx(id)?;
        let request_id = self.next_request.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending().insert(request_id, (id.to_string(), tx));

        let outcome = async {
            agent.send(ToAgent::Json(make(request_id))).await.map_err(|_| RequestError::Offline)?;
            match tokio::time::timeout(wait, rx).await {
                Ok(Ok(response)) => Ok(response),
                // Sender dropped: the agent disconnected mid-request.
                Ok(Err(_)) => Err(RequestError::Offline),
                Err(_) => Err(RequestError::Timeout),
            }
        }
        .await;
        self.pending().remove(&request_id);
        outcome
    }

    /// Hand an agent's response to whoever is waiting for it. Only the workstation that was
    /// asked can answer; anything else (late, unknown, or another agent's guess) is dropped.
    pub fn resolve(&self, from: &str, request_id: RequestId, response: AgentToHub) {
        let mut pending = self.pending();
        if pending.get(&request_id).is_some_and(|(asked, _)| asked == from) {
            let (_, waiter) = pending.remove(&request_id).expect("checked");
            let _ = waiter.send(response);
        } else if pending.contains_key(&request_id) {
            tracing::warn!(from, request_id, "agent tried to answer another workstation's request");
        }
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        // A panic while holding the lock can't leave the map half-updated in a harmful way.
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit(&self, event: HubToPhone) {
        // No phones connected is fine.
        let _ = self.events.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HubToPhone> {
        self.events.subscribe()
    }

    pub fn snapshot(&self) -> Vec<WorkstationView> {
        self.registry().snapshot()
    }

    /// Count a wrong pairing code. Too many in a short window voids every outstanding code,
    /// so guessing a 40-bit code is hopeless.
    pub fn record_pairing_failure(&self) -> anyhow::Result<()> {
        let now = now_ms();
        let tripped = {
            let mut failures = self.pairing_failures.lock().unwrap_or_else(|e| e.into_inner());
            failures.retain(|t| now.saturating_sub(*t) < PAIRING_FAILURE_WINDOW_MS);
            failures.push(now);
            let tripped = failures.len() >= MAX_PAIRING_FAILURES;
            if tripped {
                failures.clear();
            }
            tripped
        };
        if tripped {
            let voided = self.store.clear_pairing_codes()?;
            tracing::warn!(voided, "too many wrong pairing codes; voided all outstanding codes");
        }
        Ok(())
    }

    /// May an agent with this auth use this workstation id? The primary's id is reserved for
    /// the primary, and a join token is bound to the first id it connects as.
    pub fn claim_identity(&self, auth: &AgentAuth, workstation_id: &str) -> Result<(), String> {
        match auth {
            AgentAuth::Primary => {
                let _ = self.store.kv_set("primary_id", workstation_id);
                Ok(())
            }
            AgentAuth::Secondary(token_id) => {
                if self.store.kv_get("primary_id").ok().flatten().as_deref() == Some(workstation_id) {
                    return Err("that id belongs to the primary workstation".into());
                }
                self.store.bind_agent_token(token_id, workstation_id).unwrap_or_else(|e| Err(e.to_string()))
            }
            AgentAuth::Refused => Err("unauthorized".into()),
        }
    }

    /// Who an agent is, by its token: the primary's own in-process agent, a joined secondary,
    /// or nobody.
    pub fn authorize_agent(&self, token: Option<&str>) -> AgentAuth {
        let Some(given) = token else { return AgentAuth::Refused };
        if let Some(expected) = &self.config.local_agent_token
            && constant_time_eq(expected.as_bytes(), given.as_bytes())
        {
            return AgentAuth::Primary;
        }
        // Join tokens are stored hashed, so the lookup itself doesn't leak timing about them.
        match self.store.agent_token_id(given) {
            Ok(Some(id)) => AgentAuth::Secondary(id),
            _ => AgentAuth::Refused,
        }
    }

    /// Register a freshly connected agent. Replaces any previous connection with the same id.
    /// Tests: a workstation that's connected (its messages go nowhere).
    #[cfg(test)]
    pub fn connect_for_tests(&self, id: &str, name: &str, capabilities: Capabilities) -> ConnId {
        self.connect_for_tests_with(id, name, capabilities).0
    }

    /// Tests: like `connect_for_tests`, also handing back what the hub sends the agent.
    #[cfg(test)]
    pub fn connect_for_tests_with(&self, id: &str, name: &str, capabilities: Capabilities) -> (ConnId, mpsc::Receiver<ToAgent>) {
        let info = WorkstationInfo {
            id: id.into(),
            name: name.into(),
            hostname: name.into(),
            os: wsm_protocol::Os::Windows,
            os_version: String::new(),
            arch: String::new(),
            agent_version: String::new(),
            is_primary: false,
            mac_addresses: vec![],
        };
        let (tx, rx) = mpsc::channel(8);
        (self.connect(info, capabilities, tx), rx)
    }

    pub fn connect(
        &self,
        info: WorkstationInfo,
        capabilities: Capabilities,
        tx: mpsc::Sender<ToAgent>,
    ) -> ConnId {
        let conn = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let view = WorkstationView {
            info,
            capabilities,
            presence: Presence::Online,
            last_seen_ms: now_ms(),
            stats: None,
            pending_power: None,
        };
        let id = view.info.id.clone();
        self.registry()
            .workstations
            .insert(id.clone(), Entry { view: view.clone(), conn: Some(Conn { id: conn, tx }) });
        if let Err(e) = self.store.save_workstation(&view) {
            tracing::warn!("couldn't remember workstation: {e:#}");
        }
        self.emit(HubToPhone::Workstation { workstation: view });
        self.alert(AlertEvent::CameOnline { id });
        conn
    }

    /// Record that we heard from the agent. Revives a workstation that was marked `Lost`.
    pub fn touch(&self, id: &str, conn: ConnId) {
        let revived = {
            let mut reg = self.registry();
            let Some(e) = reg.current(id, conn) else { return };
            e.view.last_seen_ms = now_ms();
            (e.view.presence != Presence::Online).then(|| {
                e.view.presence = Presence::Online;
                e.view.clone()
            })
        };
        if let Some(view) = revived {
            self.emit(HubToPhone::Workstation { workstation: view });
            self.alert(AlertEvent::CameOnline { id: id.to_string() });
        }
    }

    pub fn update_stats(&self, id: &str, conn: ConnId, stats: Stats) {
        self.touch(id, conn);
        {
            let mut reg = self.registry();
            let Some(e) = reg.current(id, conn) else { return };
            e.view.stats = Some(stats.clone());
        }
        self.history.record(&self.store, id, &stats);
        self.alert(AlertEvent::Stats { id: id.to_string(), stats: stats.clone() });
        self.emit(HubToPhone::Stats { id: id.to_string(), stats });
    }

    pub fn update_capabilities(&self, id: &str, conn: ConnId, capabilities: Capabilities) {
        let view = {
            let mut reg = self.registry();
            let Some(e) = reg.current(id, conn) else { return };
            e.view.last_seen_ms = now_ms();
            e.view.presence = Presence::Online;
            if !capabilities.stats.can_read() {
                e.view.stats = None;
            }
            e.view.capabilities = capabilities;
            e.view.clone()
        };
        self.emit(HubToPhone::Workstation { workstation: view });
    }

    /// Record (or clear) a scheduled shutdown/restart so phones can show it and offer Cancel.
    pub fn set_pending_power(&self, id: &str, pending: Option<PendingPower>) {
        let view = {
            let mut reg = self.registry();
            let Some(e) = reg.workstations.get_mut(id) else { return };
            e.view.pending_power = pending;
            e.view.clone()
        };
        self.emit(HubToPhone::Workstation { workstation: view });
    }

    pub fn update_info(&self, id: &str, conn: ConnId, info: WorkstationInfo) {
        let view = {
            let mut reg = self.registry();
            let Some(e) = reg.current(id, conn) else { return };
            // The id is the registry key; an agent can't move itself to another id.
            if info.id != id {
                return;
            }
            e.view.last_seen_ms = now_ms();
            e.view.info = info;
            e.view.clone()
        };
        self.emit(HubToPhone::Workstation { workstation: view });
    }

    /// The agent's socket closed. `graceful` means it sent `GoingOffline` first.
    pub fn disconnect(&self, id: &str, conn: ConnId, graceful: bool) {
        let view = {
            let mut reg = self.registry();
            let Some(e) = reg.current(id, conn) else { return };
            e.conn = None;
            e.view.presence = if graceful { Presence::ShutDown } else { Presence::Lost };
            e.view.clone()
        };
        let _ = self.store.save_workstation(&view);
        // Any terminals on that workstation are gone with it.
        let orphaned: Vec<_> = {
            let mut terms = self.terms();
            let ids: Vec<_> = terms.iter().filter(|(_, r)| r.workstation == id).map(|(s, _)| *s).collect();
            ids.into_iter().filter_map(|s| terms.remove(&s)).collect()
        };
        for route in orphaned {
            let _ = route.phone.try_send(TermEvent::Failed("the workstation went offline".into()));
        }
        self.alert(AlertEvent::WentOffline { id: id.to_string() });
        self.emit(HubToPhone::Workstation { workstation: view });
    }

    /// Run periodically: mark silent agents as `Lost`.
    pub fn expire(&self) {
        let changed = self.registry().expire(now_ms());
        for view in changed {
            tracing::info!(name = %view.info.name, "workstation went quiet, marking lost");
            self.alert(AlertEvent::WentOffline { id: view.info.id.clone() });
            self.emit(HubToPhone::Workstation { workstation: view });
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_protocol::Os;

    fn info(id: &str, name: &str, primary: bool) -> WorkstationInfo {
        WorkstationInfo {
            id: id.into(),
            name: name.into(),
            hostname: name.into(),
            os: Os::Linux,
            os_version: String::new(),
            arch: "x86_64".into(),
            agent_version: "0".into(),
            is_primary: primary,
            mac_addresses: vec![],
        }
    }

    fn hub() -> Hub {
        Hub::new(
            HubConfig { local_agent_token: Some("secret".into()), ..HubConfig::default() },
            Store::open_in_memory().unwrap(),
        )
    }

    fn connect(hub: &Hub, id: &str) -> ConnId {
        hub.connect(info(id, id, false), Capabilities::default(), mpsc::channel(1).0)
    }

    fn presence(hub: &Hub, id: &str) -> Presence {
        hub.snapshot().into_iter().find(|v| v.info.id == id).unwrap().presence
    }

    #[test]
    fn expire_marks_only_stale_online_entries() {
        let hub = hub();
        connect(&hub, "a");
        connect(&hub, "b");
        let now = now_ms();
        {
            let mut reg = hub.registry();
            reg.workstations.get_mut("a").unwrap().view.last_seen_ms =
                now - (OFFLINE_AFTER_SECS + 1) * 1000;
        }
        let changed = hub.registry().expire(now);
        assert_eq!(changed.len(), 1);
        assert_eq!(presence(&hub, "a"), Presence::Lost);
        assert_eq!(presence(&hub, "b"), Presence::Online);
        // Already lost: not reported again.
        assert!(hub.registry().expire(now).is_empty());
    }

    #[test]
    fn touch_revives_lost_workstation() {
        let hub = hub();
        let c = connect(&hub, "a");
        hub.registry().workstations.get_mut("a").unwrap().view.presence = Presence::Lost;
        hub.touch("a", c);
        assert_eq!(presence(&hub, "a"), Presence::Online);
    }

    #[test]
    fn graceful_vs_lost_disconnect() {
        let hub = hub();
        let a = connect(&hub, "a");
        let b = connect(&hub, "b");
        hub.disconnect("a", a, true);
        hub.disconnect("b", b, false);
        assert_eq!(presence(&hub, "a"), Presence::ShutDown);
        assert_eq!(presence(&hub, "b"), Presence::Lost);
    }

    #[test]
    fn stale_connection_cannot_clobber_reconnect() {
        let hub = hub();
        let old = connect(&hub, "a");
        let _new = connect(&hub, "a");
        hub.disconnect("a", old, false);
        assert_eq!(presence(&hub, "a"), Presence::Online);
    }

    #[test]
    fn snapshot_puts_primary_first() {
        let hub = hub();
        hub.connect(info("1", "alpha", false), Capabilities::default(), mpsc::channel(1).0);
        hub.connect(info("2", "zeta", true), Capabilities::default(), mpsc::channel(1).0);
        let names: Vec<_> = hub.snapshot().into_iter().map(|v| v.info.name).collect();
        assert_eq!(names, ["zeta", "alpha"]);
    }

    #[test]
    fn agent_token_checked() {
        let hub = hub();
        assert_eq!(hub.authorize_agent(Some("secret")), AgentAuth::Primary);
        assert_eq!(hub.authorize_agent(Some("secreT")), AgentAuth::Refused);
        assert_eq!(hub.authorize_agent(None), AgentAuth::Refused);
        let (record, join) = hub.store.create_agent_token("Mac").unwrap();
        assert_eq!(hub.authorize_agent(Some(&join)), AgentAuth::Secondary(record.id));
        assert_eq!(
            Hub::new(HubConfig::default(), Store::open_in_memory().unwrap()).authorize_agent(Some("")),
            AgentAuth::Refused
        );
    }

    #[tokio::test]
    async fn request_round_trip_and_offline() {
        let hub = std::sync::Arc::new(hub());
        let (tx, mut rx) = mpsc::channel(4);
        let conn = hub.connect(info("a", "a", false), Capabilities::default(), tx);

        // Fake agent: answer the next request.
        let responder = {
            let hub = hub.clone();
            tokio::spawn(async move {
                let Some(ToAgent::Json(HubToAgent::ListProcesses { request_id })) = rx.recv().await else {
                    panic!("expected ListProcesses")
                };
                // Another workstation guessing the id is ignored…
                hub.resolve("intruder", request_id, AgentToHub::ProcessList { request_id, processes: vec![] });
                assert_eq!(hub.pending().len(), 1);
                // …the real one is accepted.
                hub.resolve("a", request_id, AgentToHub::ProcessList { request_id, processes: vec![] });
            })
        };
        let answer = hub.request("a", |request_id| HubToAgent::ListProcesses { request_id }).await;
        assert!(matches!(answer, Ok(AgentToHub::ProcessList { .. })));
        responder.await.unwrap();
        assert!(hub.pending().is_empty());

        hub.disconnect("a", conn, true);
        let offline = hub.request("a", |request_id| HubToAgent::ListProcesses { request_id }).await;
        assert_eq!(offline.unwrap_err(), RequestError::Offline);
        let unknown = hub.request("zz", |request_id| HubToAgent::ListProcesses { request_id }).await;
        assert_eq!(unknown.unwrap_err(), RequestError::UnknownWorkstation);
    }

    #[tokio::test]
    async fn terminal_routing_and_cleanup() {
        let hub = hub();
        let (tx, mut agent_rx) = mpsc::channel(8);
        let conn = hub.connect(info("a", "a", false), Capabilities::default(), tx);

        let (session, mut phone_rx) = hub.open_terminal("a", 80, 24, "iPhone").await.unwrap();
        match agent_rx.recv().await {
            Some(ToAgent::Json(HubToAgent::TermOpen { session: s, requested_by, .. })) => {
                assert_eq!(s, session);
                assert_eq!(requested_by.as_deref(), Some("iPhone"));
            }
            other => panic!("expected TermOpen, got {other:?}"),
        }
        hub.term_event("intruder", session, TermEvent::Output(b"fake prompt".to_vec()));
        hub.term_event("a", session, TermEvent::Output(b"hi".to_vec()));
        assert_eq!(phone_rx.recv().await, Some(TermEvent::Output(b"hi".to_vec())), "intruder's output dropped");

        // Phone leaves: agent is told to close the shell.
        hub.close_terminal(session);
        assert!(matches!(
            agent_rx.recv().await,
            Some(ToAgent::Json(HubToAgent::TermClose { session: s })) if s == session
        ));

        // Workstation drops: open sessions fail on the phone side.
        let (session2, mut phone2) = hub.open_terminal("a", 80, 24, "iPhone").await.unwrap();
        let _ = agent_rx.recv().await;
        hub.disconnect("a", conn, false);
        assert!(matches!(phone2.recv().await, Some(TermEvent::Failed(_))));
        assert!(hub.terms().get(&session2).is_none());
    }

    #[test]
    fn secondaries_cannot_take_the_primarys_or_each_others_ids() {
        let hub = hub();
        assert!(hub.claim_identity(&AgentAuth::Primary, "thunderbolt").is_ok());
        let (a, _) = hub.store.create_agent_token("A").unwrap();
        let (b, _) = hub.store.create_agent_token("B").unwrap();
        let (a, b) = (AgentAuth::Secondary(a.id), AgentAuth::Secondary(b.id));
        assert!(hub.claim_identity(&a, "thunderbolt").is_err(), "primary's id is reserved");
        assert!(hub.claim_identity(&a, "mac").is_ok());
        assert!(hub.claim_identity(&b, "mac").is_err(), "already bound to A");
        assert!(hub.claim_identity(&a, "other").is_err(), "A is bound to mac");
    }

    #[test]
    fn rename_keeps_registry_key() {
        let hub = hub();
        let c = connect(&hub, "a");
        hub.update_info("a", c, info("a", "Renamed", false));
        assert_eq!(hub.snapshot()[0].info.name, "Renamed");
        hub.update_info("a", c, info("b", "Hijack", false));
        assert_eq!(hub.snapshot()[0].info.id, "a");
    }

    #[test]
    fn repeated_wrong_codes_void_outstanding_codes() {
        let hub = hub();
        let code = hub.store.create_pairing_code(std::time::Duration::from_secs(600)).unwrap();
        for _ in 0..MAX_PAIRING_FAILURES {
            hub.record_pairing_failure().unwrap();
        }
        assert!(hub.store.redeem_pairing_code(&code, "x").unwrap().is_none());
    }

    #[test]
    fn disabling_stats_clears_last_sample() {
        let hub = hub();
        let c = connect(&hub, "a");
        hub.registry().workstations.get_mut("a").unwrap().view.stats = Some(Stats {
            timestamp_ms: 0,
            cpu_percent: 0.0,
            cpu_per_core: vec![],
            mem_used_bytes: 0,
            mem_total_bytes: 0,
            swap_used_bytes: 0,
            swap_total_bytes: 0,
            uptime_secs: 0,
            load_avg: None,
            disks: vec![],
            battery: None,
            net: None,
            gpus: vec![],
            temps: vec![],
            idle_secs: None,
        });
        hub.update_capabilities("a", c, Capabilities { stats: wsm_protocol::Access::OFF, ..Capabilities::default() });
        assert!(hub.snapshot()[0].stats.is_none());
    }
}

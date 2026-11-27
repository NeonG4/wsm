//! The queue: "when this happens, do that", once (or every time, for Claude Code).
//!
//! Items live in the hub's key-value store. Times are checked every few seconds; process
//! endings come from the agent's process watches (re-armed whenever the agent reconnects); and
//! Claude Code reports through its hooks (`wsm claude-hook`) when it starts and finishes a reply.
//! A firing item is claimed first (a one-off is marked done) and only then carried out, so it
//! can't run twice.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wsm_protocol::queue::{KEEP_DONE_MS, MAX_QUEUE};
use wsm_protocol::{
    AgentToHub, ClaudeSession, ClaudeState, HubToAgent, NewQueueItem, PushNotification, QueueAction, QueueItem, ScheduledAction,
    Trigger, now_ms,
};

use crate::alerts::AlertEvent;
use crate::scheduler::Outcome;
use crate::state::Hub;
use crate::store::Device;

const KEY: &str = "queue.items";
const TICK: Duration = Duration::from_secs(5);
const WATCH_WAIT: Duration = Duration::from_secs(15);
/// Claude Code sessions remembered per workstation (for the app's picker).
const MAX_SESSIONS: usize = 12;
/// Sessions not heard from in this long are forgotten.
const SESSION_TTL_MS: u64 = 24 * 3600 * 1000;
const MAX_MESSAGE: usize = 160;

#[derive(Default)]
pub struct Queue {
    /// Held across each read-modify-write of the stored list.
    edit: Mutex<()>,
    /// Claude Code sessions per workstation, newest first.
    claude: Mutex<HashMap<String, Vec<ClaudeSession>>>,
    changed: tokio::sync::Notify,
}

/// What happened, for the notification and the item's result.
struct Event {
    /// "pwsh.exe ended", "Claude finished in workstation-manager".
    what: String,
    /// More about it: the start of Claude's reply, how long a process ran.
    detail: Option<String>,
}

fn load(hub: &Hub) -> Vec<QueueItem> {
    hub.store.kv_get(KEY).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn clip(text: &str, max: usize) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= max { t } else { format!("{}…", t.chars().take(max - 1).collect::<String>()) }
}

/// The last part of a path: "workstation manager" for `C:\Users\me\source\repos\workstation manager`.
pub fn folder_name(cwd: &str) -> String {
    cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(cwd).to_string()
}

impl Queue {
    /// Every item, waiting ones first.
    pub fn items(&self, hub: &Hub) -> Vec<QueueItem> {
        let mut all = load(hub);
        all.sort_by_key(|i| (i.done, std::cmp::Reverse(if i.done { i.last_fired_ms.unwrap_or(0) } else { u64::MAX - i.created_ms })));
        all
    }

    /// Change the stored list under the lock.
    fn update<R>(&self, hub: &Hub, change: impl FnOnce(&mut Vec<QueueItem>) -> R) -> Result<R, String> {
        let _held = self.edit.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = load(hub);
        let r = change(&mut all);
        hub.store.kv_set(KEY, &serde_json::to_string(&all).unwrap_or_default()).map_err(|e| e.to_string())?;
        Ok(r)
    }

    /// Claude Code sessions on a workstation, newest first.
    pub fn claude_sessions(&self, workstation_id: &str) -> Vec<ClaudeSession> {
        let now = now_ms();
        let mut all = self.claude.lock().unwrap_or_else(|e| e.into_inner());
        let list = all.entry(workstation_id.to_string()).or_default();
        list.retain(|s| now.saturating_sub(s.updated_ms) < SESSION_TTL_MS);
        list.clone()
    }

    fn note_claude(&self, workstation_id: &str, session: ClaudeSession) {
        let mut all = self.claude.lock().unwrap_or_else(|e| e.into_inner());
        let list = all.entry(workstation_id.to_string()).or_default();
        list.retain(|s| s.session_id != session.session_id);
        list.insert(0, session);
        list.truncate(MAX_SESSIONS);
    }

    pub fn remove(&self, hub: &Hub, id: &str) -> Result<Option<QueueItem>, String> {
        let gone = self.update(hub, |all| all.iter().position(|i| i.id == id).map(|p| all.remove(p)))?;
        self.changed.notify_one();
        Ok(gone)
    }
}

/// Wrap a request as Claude's when Claude set the item up, so the agent checks its Claude switches.
fn as_caller(by_claude: bool, msg: HubToAgent) -> HubToAgent {
    if by_claude { HubToAgent::Assisted { inner: Box::new(msg) } } else { msg }
}

/// Ask the agent to say when a process ends. Returns its name.
async fn watch(hub: &Hub, workstation_id: &str, pid: u32, by_claude: bool) -> Result<String, String> {
    let answer = hub
        .request_with_timeout(workstation_id, |request_id| as_caller(by_claude, HubToAgent::WatchProcess { request_id, pid }), WATCH_WAIT)
        .await
        .map_err(|e| match e {
            crate::state::RequestError::Offline => "the workstation is offline".to_string(),
            crate::state::RequestError::UnknownWorkstation => "that workstation was removed".to_string(),
            crate::state::RequestError::Timeout => "the workstation didn't answer in time".to_string(),
        })?;
    match answer {
        AgentToHub::WatchResult { result, .. } => result,
        AgentToHub::Error { message, .. } => Err(message),
        _ => Err("unexpected answer from the workstation".into()),
    }
}

/// Check and keep a new item (the caller has done any Face ID check). `by_claude` applies
/// Claude's switches instead of the phone's.
pub async fn add(hub: &Arc<Hub>, device: &Device, mut new: NewQueueItem, by_claude: bool) -> Result<QueueItem, String> {
    new.validate()?;
    let w = hub.view(&new.workstation_id).ok_or("unknown workstation")?;
    let caps = &w.capabilities;
    let (trigger_ok, action_ok) = if by_claude {
        (new.trigger.ai_allowed_by(caps), new.actions.iter().all(|a| a.ai_allowed_by(caps)))
    } else {
        (new.trigger.allowed_by(caps), new.actions.iter().all(|a| a.allowed_by(caps)))
    };
    if !trigger_ok {
        return Err(match new.trigger {
            Trigger::ClaudeDone { .. } => format!("Claude Code activity is turned off on {}", w.info.name),
            _ => format!("the process list is turned off on {}", w.info.name),
        });
    }
    if !action_ok {
        return Err(format!("some of that is turned off on {}", w.info.name));
    }
    match &mut new.trigger {
        Trigger::At { at_ms } if *at_ms <= now_ms() => return Err("that time has already passed".into()),
        // Start watching now (this also checks the process is running).
        Trigger::ProcessExit { pid, name } => *name = watch(hub, &new.workstation_id, *pid, by_claude).await?,
        _ => {}
    }
    let item = QueueItem {
        id: crate::store::Store::new_id(),
        label: new.describe(),
        workstation_id: new.workstation_id,
        trigger: new.trigger,
        actions: new.actions,
        repeat: new.repeat,
        created_by: device.id.clone(),
        created_by_name: crate::api::caller_name(device),
        created_ms: now_ms(),
        by_claude,
        done: false,
        fired_count: 0,
        last_fired_ms: None,
        last_ok: None,
        last_result: None,
    };
    let queue = &hub.queue;
    queue.update(hub, |all| {
        if all.iter().filter(|i| !i.done).count() >= MAX_QUEUE {
            return Err(format!("the queue is full ({MAX_QUEUE} items)"));
        }
        // Make room by dropping the oldest finished ones.
        while all.len() >= MAX_QUEUE {
            match all.iter().position(|i| i.done) {
                Some(p) => {
                    all.remove(p);
                }
                None => break,
            }
        }
        all.push(item.clone());
        Ok(())
    })??;
    queue.changed.notify_one();
    tracing::info!(by = %item.created_by_name, label = %item.label, "queued");
    Ok(item)
}

/// Fire due times and forget long-finished items.
pub async fn run(hub: Arc<Hub>) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = hub.queue.changed.notified() => {}
        }
        let now = now_ms();
        let all = load(&hub);
        if all.iter().any(|i| i.done && now.saturating_sub(i.last_fired_ms.unwrap_or(0)) > KEEP_DONE_MS) {
            let _ = hub.queue.update(&hub, |all| all.retain(|i| !(i.done && now.saturating_sub(i.last_fired_ms.unwrap_or(0)) > KEEP_DONE_MS)));
        }
        for item in all.iter().filter(|i| !i.done) {
            if let Trigger::At { at_ms } = item.trigger
                && at_ms <= now
            {
                fire(&hub, &item.id, Event { what: "It's time".into(), detail: None });
            }
        }
    }
}

/// A watched process ended on a workstation.
pub fn on_process_exit(hub: &Arc<Hub>, workstation_id: &str, pid: u32, name: &str, ran_secs: Option<u64>) {
    for item in load(hub) {
        if !item.done && item.workstation_id == workstation_id && matches!(item.trigger, Trigger::ProcessExit { pid: p, .. } if p == pid) {
            let ran = ran_secs.map(|s| format!("It ran for {}.", crate::alerts::minutes(s)));
            fire(hub, &item.id, Event { what: format!("{name} ended"), detail: ran });
        }
    }
}

/// Claude Code started or finished a reply on a workstation.
pub fn on_claude(hub: &Arc<Hub>, workstation_id: &str, session_id: String, cwd: String, state: ClaudeState, last_message: Option<String>) {
    if !hub.view(workstation_id).is_some_and(|w| w.capabilities.claude_code.can_read()) {
        return;
    }
    let last_message = last_message.map(|m| clip(&m, MAX_MESSAGE)).filter(|m| !m.is_empty());
    hub.queue.note_claude(
        workstation_id,
        ClaudeSession { session_id, cwd: cwd.clone(), state, updated_ms: now_ms(), last_message: last_message.clone() },
    );
    if state != ClaudeState::Done {
        return;
    }
    for item in load(hub) {
        if !item.done && item.workstation_id == workstation_id && item.trigger.matches_claude(&cwd) {
            fire(hub, &item.id, Event { what: format!("Claude finished in {}", folder_name(&cwd)), detail: last_message.clone() });
        }
    }
}

/// An agent (re)connected: watch its queued processes again. One that's gone (or whose id now
/// belongs to something else) ended while it was away.
pub fn on_connected(hub: Arc<Hub>, workstation_id: String) {
    let waiting: Vec<QueueItem> = load(&hub)
        .into_iter()
        .filter(|i| !i.done && i.workstation_id == workstation_id && matches!(i.trigger, Trigger::ProcessExit { .. }))
        .collect();
    if waiting.is_empty() {
        return;
    }
    tokio::spawn(async move {
        for item in waiting {
            let Trigger::ProcessExit { pid, name } = &item.trigger else { continue };
            match watch(&hub, &workstation_id, *pid, item.by_claude).await {
                Ok(now_named) if &now_named == name => {}
                Ok(_) | Err(_) => fire(&hub, &item.id, Event { what: format!("{name} ended"), detail: Some("It ended while the workstation was disconnected.".into()) }),
            }
        }
    });
}

/// Claim an item, then carry out its actions in the background.
fn fire(hub: &Arc<Hub>, id: &str, event: Event) {
    let now = now_ms();
    let claimed = hub.queue.update(hub, |all| {
        let item = all.iter_mut().find(|i| i.id == id && !i.done)?;
        item.done = !item.repeat;
        item.fired_count += 1;
        item.last_fired_ms = Some(now);
        Some(item.clone())
    });
    let Ok(Some(item)) = claimed else { return };
    hub.queue.changed.notify_one();
    let hub = hub.clone();
    tokio::spawn(async move {
        let ws = hub.view(&item.workstation_id).map(|v| v.info.name).unwrap_or_else(|| "the workstation".into());
        let by = format!("queue “{}” set by {}", item.label, item.created_by_name);
        let mut results = Vec::new();
        for action in &item.actions {
            results.push(perform(&hub, &item, action, &event, &ws, &by).await);
        }
        let ok = results.iter().all(|(ok, _)| *ok);
        let text = results.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join(" ");
        tracing::info!(label = %item.label, ok, "queue item fired: {text}");
        let _ = hub.queue.update(&hub, |all| {
            if let Some(i) = all.iter_mut().find(|i| i.id == item.id) {
                i.last_ok = Some(ok);
                i.last_result = Some(clip(&text, 300));
            }
        });
        // Failures are always told, even without a "notify me".
        if !ok && !item.actions.iter().any(|a| matches!(a, QueueAction::Notify { .. })) {
            let note = PushNotification {
                title: format!("⚠️ {} on {ws}", event.what),
                body: clip(&format!("Queued: {}. {text}", item.label), wsm_protocol::MAX_NOTIFY_BODY),
                tag: Some(format!("queue:{}", item.id)),
                url: Some(format!("#/w/{}", item.workstation_id)),
            };
            hub.alert(AlertEvent::ToDevices { devices: vec![item.created_by.clone()], note });
        }
    });
}

/// Do one action. Returns whether it worked and what to say.
async fn perform(hub: &Arc<Hub>, item: &QueueItem, action: &QueueAction, event: &Event, ws: &str, by: &str) -> (bool, String) {
    let id = &item.workstation_id;
    let outcome = |o: Outcome| match o {
        Outcome::Done(t) => (true, t),
        Outcome::Failed(why) => (false, format!("Didn't work: {why}.")),
        Outcome::Offline => (false, format!("Skipped: {ws} was offline.")),
        Outcome::Missed => (false, "Missed.".into()),
    };
    match action {
        QueueAction::Notify { text } => {
            let (title, body) = if text.trim().is_empty() {
                (format!("{} on {ws}", event.what), event.detail.clone().unwrap_or_else(|| item.label.clone()))
            } else {
                (clip(text, wsm_protocol::MAX_NOTIFY_TITLE), format!("{} on {ws}.{}", event.what, event.detail.as_ref().map(|d| format!(" {d}")).unwrap_or_default()))
            };
            let note = PushNotification {
                title,
                body: clip(&body, wsm_protocol::MAX_NOTIFY_BODY),
                tag: Some(format!("queue:{}:{}", item.id, item.fired_count)),
                url: Some(format!("#/w/{id}")),
            };
            hub.alert(AlertEvent::ToDevices { devices: vec![item.created_by.clone()], note });
            (true, "Notified.".into())
        }
        QueueAction::OpenApp { app_id, name } => {
            let msg = |request_id| as_caller(item.by_claude, HubToAgent::LaunchApp { request_id, id: app_id.clone(), requested_by: Some(by.to_string()) });
            match hub.request(id, msg).await {
                Ok(AgentToHub::LaunchResult { result: Ok(app), .. }) => (true, format!("Opened {app}.")),
                Ok(AgentToHub::LaunchResult { result: Err(e), .. }) | Ok(AgentToHub::Error { message: e, .. }) => (false, format!("Couldn't open {name}: {e}.")),
                Ok(_) => (false, "Unexpected answer from the workstation.".into()),
                Err(crate::state::RequestError::Offline) => (false, format!("Skipped opening {name}: {ws} was offline.")),
                Err(_) => (false, format!("Couldn't open {name}: the workstation didn't answer.")),
            }
        }
        QueueAction::RunCommand { name } => {
            // In the background: its result arrives as its own notification.
            let run = hub.runs.start(id, name, &item.created_by);
            let msg = |request_id| {
                as_caller(item.by_claude, HubToAgent::RunCommand { request_id, name: name.clone(), requested_by: Some(by.to_string()), background_run: Some(run.id), args: Default::default() })
            };
            match hub.request(id, msg).await {
                Ok(AgentToHub::CommandResult { result: Ok(_), .. }) => (true, format!("Started “{name}”.")),
                other => {
                    hub.runs.forget(run.id);
                    match other {
                        Ok(AgentToHub::CommandResult { result: Err(e), .. }) | Ok(AgentToHub::Error { message: e, .. }) => {
                            (false, format!("Couldn't run “{name}”: {e}."))
                        }
                        Err(crate::state::RequestError::Offline) => (false, format!("Skipped “{name}”: {ws} was offline.")),
                        _ => (false, format!("Couldn't run “{name}”.")),
                    }
                }
            }
        }
        QueueAction::Control { control } => {
            outcome(crate::scheduler::perform(hub, id, &ScheduledAction::Control { control: control.clone() }, by.to_string(), item.by_claude).await)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_protocol::{Capabilities, Control};

    fn hub() -> (Arc<Hub>, Device) {
        let hub = Arc::new(Hub::new(crate::HubConfig::default(), crate::Store::open_in_memory().unwrap()));
        let code = hub.store.create_pairing_code(Duration::from_secs(60)).unwrap();
        let (device, _) = hub.store.redeem_pairing_code(&code, "iPhone").unwrap().unwrap();
        (hub, device)
    }

    fn notify() -> QueueAction {
        QueueAction::Notify { text: String::new() }
    }

    #[tokio::test]
    async fn claude_finishing_fires_matching_items_once_or_every_time() {
        let (hub, device) = hub();
        let mut caps = Capabilities::default();
        caps.claude_code.read = true;
        hub.connect_for_tests("ws1", "Thunderbolt", caps);
        let mk = |folder: &str, repeat| NewQueueItem {
            workstation_id: "ws1".into(),
            trigger: Trigger::ClaudeDone { folder: folder.into() },
            actions: vec![notify()],
            repeat,
        };
        let once = add(&hub, &device, mk("workstation manager", false), false).await.unwrap();
        let every = add(&hub, &device, mk("", true), false).await.unwrap();
        let other = add(&hub, &device, mk("elsewhere", false), false).await.unwrap();

        // Starting a prompt fires nothing, but is remembered for the picker.
        on_claude(&hub, "ws1", "s1".into(), r"C:\src\workstation manager".into(), ClaudeState::Working, None);
        assert_eq!(hub.queue.claude_sessions("ws1")[0].state, ClaudeState::Working);
        assert!(hub.queue.items(&hub).iter().all(|i| i.fired_count == 0));

        on_claude(&hub, "ws1", "s1".into(), r"C:\src\workstation manager".into(), ClaudeState::Done, Some("All   tests pass.".into()));
        let items = hub.queue.items(&hub);
        let get = |id: &str| items.iter().find(|i| i.id == id).unwrap().clone();
        assert!(get(&once.id).done, "a one-off is done");
        assert_eq!(get(&every.id).fired_count, 1);
        assert!(!get(&every.id).done, "a repeating one stays");
        assert_eq!(get(&other.id).fired_count, 0, "another folder doesn't match");
        assert_eq!(hub.queue.claude_sessions("ws1")[0].last_message.as_deref(), Some("All tests pass."));

        // Again: only the repeating one fires.
        on_claude(&hub, "ws1", "s1".into(), r"C:\src\workstation manager".into(), ClaudeState::Done, None);
        let items = hub.queue.items(&hub);
        assert_eq!(items.iter().find(|i| i.id == once.id).unwrap().fired_count, 1);
        assert_eq!(items.iter().find(|i| i.id == every.id).unwrap().fired_count, 2);
    }

    #[tokio::test]
    async fn claude_activity_needs_its_switch() {
        let (hub, device) = hub();
        hub.connect_for_tests("ws1", "Thunderbolt", Capabilities::default());
        let new = NewQueueItem { workstation_id: "ws1".into(), trigger: Trigger::ClaudeDone { folder: String::new() }, actions: vec![notify()], repeat: false };
        let err = add(&hub, &device, new, false).await.unwrap_err();
        assert!(err.contains("Claude Code activity is turned off"), "{err}");
        on_claude(&hub, "ws1", "s".into(), "/x".into(), ClaudeState::Done, None);
        assert!(hub.queue.claude_sessions("ws1").is_empty(), "ignored while the switch is off");
    }

    #[tokio::test]
    async fn process_endings_and_times_fire_their_actions() {
        let (hub, device) = hub();
        let mut caps = Capabilities::default();
        caps.launch_apps.write = true;
        caps.quick_controls.write = true;
        let (_, mut to_agent) = hub.connect_for_tests_with("ws1", "Thunderbolt", caps);
        let did: Arc<Mutex<Vec<String>>> = Arc::default();
        let (agent_hub, log) = (hub.clone(), did.clone());
        tokio::spawn(async move {
            while let Some(msg) = to_agent.recv().await {
                let crate::state::ToAgent::Json(m) = msg else { continue };
                match m {
                    HubToAgent::WatchProcess { request_id, pid } => {
                        let result = if pid == 42 { Ok("pwsh.exe".to_string()) } else { Err("no such process".to_string()) };
                        agent_hub.resolve("ws1", request_id, AgentToHub::WatchResult { request_id, result });
                    }
                    HubToAgent::LaunchApp { request_id, id, .. } => {
                        log.lock().unwrap().push(format!("open {id}"));
                        agent_hub.resolve("ws1", request_id, AgentToHub::LaunchResult { request_id, result: Ok("Clock".into()) });
                    }
                    HubToAgent::Control { request_id, control, .. } => {
                        log.lock().unwrap().push(format!("{control:?}"));
                        agent_hub.resolve("ws1", request_id, AgentToHub::ControlResult { request_id, result: Ok(()) });
                    }
                    _ => {}
                }
            }
        });
        let open = QueueAction::OpenApp { app_id: "Microsoft.WindowsAlarms".into(), name: "Clock".into() };
        let item = add(
            &hub,
            &device,
            NewQueueItem { workstation_id: "ws1".into(), trigger: Trigger::ProcessExit { pid: 42, name: String::new() }, actions: vec![open], repeat: false },
            false,
        )
        .await
        .unwrap();
        assert_eq!(item.label, "When pwsh.exe (PID 42) ends: Open Clock", "the agent's name for it is kept");
        // A process that isn't running can't be waited for.
        let missing = NewQueueItem { workstation_id: "ws1".into(), trigger: Trigger::ProcessExit { pid: 7, name: String::new() }, actions: vec![notify()], repeat: false };
        assert_eq!(add(&hub, &device, missing, false).await.unwrap_err(), "no such process");

        on_process_exit(&hub, "ws1", 42, "pwsh.exe", Some(90));
        for _ in 0..50 {
            if hub.queue.items(&hub)[0].last_ok.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let fired = hub.queue.items(&hub).into_iter().find(|i| i.id == item.id).unwrap();
        assert!(fired.done);
        assert_eq!(fired.last_result.as_deref(), Some("Opened Clock."));
        assert_eq!(*did.lock().unwrap(), vec!["open Microsoft.WindowsAlarms".to_string()]);

        // Times: in the past is refused; a due one fires on the next tick.
        let at = |at_ms| NewQueueItem { workstation_id: "ws1".into(), trigger: Trigger::At { at_ms }, actions: vec![QueueAction::Control { control: Control::Lock }], repeat: false };
        assert!(add(&hub, &device, at(1), false).await.is_err());
        let soon = add(&hub, &device, at(now_ms() + 50), false).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        tokio::spawn(run(hub.clone()));
        for _ in 0..100 {
            if did.lock().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(did.lock().unwrap()[1], "Lock");
        assert!(hub.queue.items(&hub).iter().find(|i| i.id == soon.id).unwrap().done);
    }

    #[test]
    fn folder_names() {
        assert_eq!(folder_name(r"C:\Users\me\source\repos\workstation manager"), "workstation manager");
        assert_eq!(folder_name("/home/me/proj/"), "proj");
    }
}

//! The agent's connection to the hub: hello, stats, heartbeats, requests, terminals, live
//! setting changes, and reconnect with backoff.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use wsm_protocol::{
    AgentToHub, Capabilities, CaptureSource, HEARTBEAT_INTERVAL_SECS, HubToAgent, PROTOCOL_VERSION,
    STATS_INTERVAL_SECS, term,
};

use crate::activity;
use crate::capture::{self, Camera};
use crate::controls::Controls;
use crate::launcher::Launcher;
use crate::processes::ProcessTable;
use crate::state::AgentState;
use crate::stats::Collector;
use crate::terminal::Terminals;

const MAX_BACKOFF: Duration = Duration::from_secs(30);
const WELCOME_TIMEOUT: Duration = Duration::from_secs(10);

pub struct AgentSession {
    pub hub_url: String,
    pub token: Option<String>,
    pub state: Arc<AgentState>,
}

enum End {
    /// We were asked to stop and said goodbye.
    Shutdown,
    /// The hub went away after accepting us.
    Disconnected,
}

/// Created on first use; `None` inside if this OS won't let us read processes.
type SharedProcesses = Arc<Mutex<Option<ProcessTable>>>;

/// Long-lived helpers requests are carried out with, shared by the hub connection and the mesh.
/// They live across reconnects (so a scheduled shutdown can still be cancelled).
pub struct Toolbox {
    processes: SharedProcesses,
    controls: Arc<Controls>,
    camera: Arc<Camera>,
    launcher: Arc<Launcher>,
}

impl Toolbox {
    pub fn new() -> Self {
        Self {
            processes: Arc::default(),
            controls: Arc::new(Controls::new()),
            camera: Arc::new(Camera::new()),
            launcher: Arc::new(Launcher::new()),
        }
    }
}

/// Sample stats every couple of seconds while they're switched on, for the hub connection and
/// the mesh alike (so phones get stats straight from the workstation when the hub is down).
pub async fn sample_stats(state: Arc<AgentState>) {
    let Ok(mut collector) = Collector::new().inspect_err(|e| tracing::error!("cannot read system stats, sending none: {e:#}")) else {
        return;
    };
    let caps = state.capabilities();
    let mut tick = interval(Duration::from_secs(STATS_INTERVAL_SECS));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = state.shutdown.cancelled() => return,
        }
        if !caps.borrow().stats.can_read() {
            state.set_stats(None);
            continue;
        }
        // Disk queries can block briefly (network drives); keep the runtime responsive.
        let stats = tokio::task::block_in_place(|| collector.sample());
        state.set_stats(Some(stats));
    }
}

/// Stay connected to the hub until the agent shuts down.
pub async fn run(agent: AgentSession, toolbox: Arc<Toolbox>) {
    let shutdown = agent.state.shutdown.clone();
    let mut backoff = Duration::from_secs(1);
    loop {
        match session(&agent, &toolbox).await {
            Ok(End::Shutdown) => return,
            Ok(End::Disconnected) => {
                tracing::warn!("lost connection to hub, reconnecting");
                backoff = Duration::from_secs(1);
            }
            Err(e) => tracing::warn!("hub connection failed: {e:#} (retrying in {backoff:?})"),
        }
        tokio::select! {
            _ = sleep(backoff) => {}
            _ = shutdown.cancelled() => return,
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

fn text(msg: &AgentToHub) -> anyhow::Result<Message> {
    Ok(Message::Text(serde_json::to_string(msg)?.into()))
}

async fn session(agent: &AgentSession, toolbox: &Toolbox) -> anyhow::Result<End> {
    let state = &agent.state;
    let mut caps_rx = state.capabilities();
    let mut info_rx = state.info();
    let mut stats_rx = state.stats();

    let (ws, _) = tokio_tungstenite::connect_async(&agent.hub_url)
        .await
        .with_context(|| format!("connecting to {}", agent.hub_url))?;
    let (mut sink, mut stream) = ws.split();

    // Build the message first: watch read-guards must not be held across an await.
    let hello = text(&AgentToHub::Hello {
        protocol_version: PROTOCOL_VERSION,
        token: agent.token.clone(),
        info: info_rx.borrow_and_update().clone(),
        capabilities: caps_rx.borrow_and_update().clone(),
        mesh: state.mesh.get().map(|m| m.hello()),
    })?;
    sink.send(hello).await?;

    match timeout(WELCOME_TIMEOUT, stream.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<HubToAgent>(&t)? {
            HubToAgent::Welcome => tracing::info!("connected to hub"),
            HubToAgent::Rejected { reason } => anyhow::bail!("hub rejected us: {reason}"),
            other => anyhow::bail!("expected welcome, got {other:?}"),
        },
        Ok(_) => anyhow::bail!("hub closed the connection during hello"),
        Err(_) => anyhow::bail!("hub did not answer hello within {WELCOME_TIMEOUT:?}"),
    }
    // Claude Code: whether away mode is on, and any hooks still waiting for the phone.
    sink.send(text(&AgentToHub::ClaudeAway { away: state.claude.away() })?).await?;
    for ask in state.claude.waiting() {
        sink.send(text(&AgentToHub::ClaudeAsk { ask })?).await?;
    }

    stats_rx.mark_unchanged();
    let mut heartbeat = interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // Everything produced off this task (process lists, terminal output) comes back through
    // here, in order.
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(256);
    // Dropped (and every shell killed) when this connection ends.
    let mut terminals = Terminals::new(out_tx.clone());
    // Notifications and finished background commands, including any queued while offline.
    let mut outbox = state.hub_outbox().await;

    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => {
                terminals.close_all("the workstation is shutting down");
                while let Ok(msg) = out_rx.try_recv() {
                    let _ = sink.send(msg).await;
                }
                let _ = sink.send(text(&AgentToHub::GoingOffline)?).await;
                let _ = sink.close().await;
                return Ok(End::Shutdown);
            }
            Ok(()) = caps_rx.changed() => {
                let capabilities = caps_rx.borrow_and_update().clone();
                if !capabilities.terminal.can_write() {
                    terminals.close_all("the terminal was turned off on the workstation");
                }
                if !capabilities.claude_remote.can_write() && state.claude.away() {
                    state.claude.set_away(state, false);
                }
                sink.send(text(&AgentToHub::CapabilitiesChanged { capabilities })?).await?;
            }
            Ok(()) = info_rx.changed() => {
                let info = info_rx.borrow_and_update().clone();
                sink.send(text(&AgentToHub::InfoChanged { info })?).await?;
            }
            Ok(()) = stats_rx.changed() => {
                let stats = stats_rx.borrow_and_update().clone();
                if let Some(stats) = stats {
                    sink.send(text(&AgentToHub::Stats { stats })?).await?;
                }
            }
            _ = heartbeat.tick() => sink.send(text(&AgentToHub::Heartbeat)?).await?,
            Some(msg) = out_rx.recv() => sink.send(msg).await?,
            Some(msg) = outbox.recv() => sink.send(text(&msg)?).await?,
            incoming = stream.next() => match incoming {
                None | Some(Ok(Message::Close(_))) => return Ok(End::Disconnected),
                Some(Err(e)) => return Err(e.into()),
                Some(Ok(Message::Text(t))) => {
                    let caps = caps_rx.borrow().clone();
                    let tools = Tools { toolbox, state, agent };
                    handle_request(serde_json::from_str(&t)?, &caps, &tools, &mut terminals, &out_tx);
                }
                // Keystrokes for a terminal session.
                Some(Ok(Message::Binary(frame))) => match term::decode(&frame) {
                    Ok((session, data)) if caps_rx.borrow().terminal.can_write() => terminals.input(session, data),
                    Ok(_) => {}
                    Err(e) => tracing::debug!("bad terminal frame: {e}"),
                },
                Some(Ok(_)) => {}
            },
        }
    }
}

/// What a request is carried out with.
pub(crate) struct Tools<'a> {
    pub toolbox: &'a Toolbox,
    pub state: &'a Arc<AgentState>,
    pub agent: &'a AgentSession,
}

/// Log the start of a viewing session (not every frame): a gap of a minute starts a new one.
fn note_view(what: &str, by: &str) {
    use std::collections::HashMap;
    use std::sync::LazyLock;
    use std::time::Instant;
    static LAST: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let key = format!("{what}|{by}");
    if last.get(&key).is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
        tracing::info!(%by, "{what} viewed from a phone");
        activity::log(&format!("{what} viewed (requested by {by})"));
    }
    last.insert(key, Instant::now());
}

/// Act on a request from the hub (or, after its own checks, the mesh). Every feature is checked
/// against this workstation's own toggles here, so the hub (or anyone who compromised it) can't
/// get around them.
pub(crate) fn handle_request(
    msg: HubToAgent,
    caps: &Capabilities,
    tools: &Tools<'_>,
    terminals: &mut Terminals,
    out: &mpsc::Sender<Message>,
) {
    let Tools { toolbox, state, agent } = *tools;
    let Toolbox { processes, controls, camera, launcher } = toolbox;
    let reply = |out: &mpsc::Sender<Message>, msg: &AgentToHub| {
        let _ = out.blocking_send(Message::Text(serde_json::to_string(msg).expect("serializes").into()));
    };
    let send = |msg: AgentToHub| {
        let _ = out.try_send(Message::Text(serde_json::to_string(&msg).expect("serializes").into()));
    };
    let refuse = |request_id, message: &str| {
        send(AgentToHub::Error { request_id, message: message.into() });
    };
    match msg {
        HubToAgent::ListProcesses { request_id } => {
            if !caps.processes.can_read() {
                return refuse(Some(request_id), "the process list is turned off on this workstation");
            }
            let (processes, out) = (processes.clone(), out.clone());
            tokio::task::spawn_blocking(move || {
                let answer = match with_table(&processes, |t| t.list()) {
                    Ok(processes) => AgentToHub::ProcessList { request_id, processes },
                    Err(message) => AgentToHub::Error { request_id: Some(request_id), message },
                };
                let _ = out.blocking_send(Message::Text(serde_json::to_string(&answer).expect("serializes").into()));
            });
        }
        HubToAgent::KillProcess { request_id, pid } => {
            if !caps.processes.can_write() {
                return refuse(Some(request_id), "ending processes is turned off on this workstation");
            }
            let (processes, out) = (processes.clone(), out.clone());
            tokio::task::spawn_blocking(move || {
                let result = with_table(&processes, |t| t.kill(pid)).and_then(|r| r);
                match &result {
                    Ok(name) => {
                        tracing::info!(pid, %name, "ended a process at the phone's request");
                        activity::log(&format!("ended process {name} (PID {pid})"));
                    }
                    Err(e) => tracing::warn!(pid, "phone asked to end a process: {e}"),
                }
                let answer = AgentToHub::KillResult { request_id, result: result.map(|_| ()) };
                let _ = out.blocking_send(Message::Text(serde_json::to_string(&answer).expect("serializes").into()));
            });
        }
        HubToAgent::ListDir { request_id, path } => {
            if !caps.files.can_read() {
                return refuse(Some(request_id), "files are turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || reply(&out, &AgentToHub::DirResult { request_id, result: crate::files::list(&path) }));
        }
        HubToAgent::ReadFile { request_id, path, requested_by } => {
            if !caps.files.can_read() {
                return refuse(Some(request_id), "files are turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                let result = crate::files::read(&path);
                if result.is_ok() {
                    activity::log(&format!("downloaded file {path} (requested by {})", requested_by.as_deref().unwrap_or("a phone")));
                }
                reply(&out, &AgentToHub::FileResult { request_id, result });
            });
        }
        HubToAgent::WriteFile { request_id, dir, name, data_base64, requested_by } => {
            if !caps.files.can_write() {
                return refuse(Some(request_id), "uploading files is turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                let result = crate::files::write(&dir, &name, &data_base64);
                if let Ok(saved) = &result {
                    activity::log(&format!("uploaded {saved} into /{dir} (requested by {})", requested_by.as_deref().unwrap_or("a phone")));
                }
                reply(&out, &AgentToHub::WriteResult { request_id, result });
            });
        }
        HubToAgent::Assisted { inner } => match *inner {
            // Claude never gets a terminal, and can't nest its own requests.
            HubToAgent::Assisted { .. } | HubToAgent::TermOpen { .. } | HubToAgent::TermResize { .. } | HubToAgent::TermClose { .. } => {
                tracing::warn!("refused a request Claude may not make");
            }
            // Only the phone turns the HUD on or off.
            HubToAgent::Hud { request_id, ref op, .. } if op.phone_only() => {
                refuse(Some(request_id), "only the phone can turn the HUD on or off");
            }
            inner => handle_request(inner, &caps.for_ai(), tools, terminals, out),
        },
        HubToAgent::TailFile { request_id, path, from } => {
            if !caps.files.can_read() {
                return refuse(Some(request_id), "files are turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || reply(&out, &AgentToHub::TailResult { request_id, result: crate::files::tail(&path, from) }));
        }
        HubToAgent::FolderSizes { request_id, path } => {
            if !caps.files.can_read() {
                return refuse(Some(request_id), "files are turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || reply(&out, &AgentToHub::SizesResult { request_id, result: crate::files::sizes(&path) }));
        }
        HubToAgent::GetDrives { request_id } => {
            if !caps.stats.can_read() {
                return refuse(Some(request_id), "stats are turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || reply(&out, &AgentToHub::DrivesResult { request_id, result: crate::health::drives() }));
        }
        HubToAgent::GetOsUpdates { request_id } => {
            if !caps.stats.can_read() {
                return refuse(Some(request_id), "stats are turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || reply(&out, &AgentToHub::UpdatesResult { request_id, result: crate::health::os_updates() }));
        }
        HubToAgent::InstallUpdate { request_id, manifest, signature, requested_by } => {
            if !caps.updates.can_write() {
                return refuse(Some(request_id), "agent updates are turned off on this workstation");
            }
            let (out, state, hub_url, token) = (out.clone(), state.clone(), agent.hub_url.clone(), agent.token.clone());
            tokio::spawn(async move {
                tracing::info!(by = %requested_by, "installing an update");
                let result = crate::self_update::install(&manifest, &signature, &hub_url, token.as_deref()).await;
                let ok = result.is_ok();
                if let Err(e) = &result {
                    tracing::warn!("update not installed: {e}");
                }
                let _ = out.send(Message::Text(serde_json::to_string(&AgentToHub::InstallResult { request_id, result }).expect("serializes").into())).await;
                if ok {
                    // Let the answer reach the hub, then hand over to the new version.
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    crate::self_update::restart(&state);
                }
            });
        }
        HubToAgent::GetMedia { request_id } => {
            if !caps.media.can_read() {
                return refuse(Some(request_id), "media is turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                reply(&out, &AgentToHub::MediaResult { request_id, result: crate::media::info() });
            });
        }
        HubToAgent::Input { events, requested_by } => {
            // No answer either way: the phone streams these.
            if !caps.input.can_write() {
                return tracing::debug!("ignoring input: mouse and keyboard are turned off here");
            }
            if let Err(e) = wsm_protocol::input::validate_batch(&events) {
                return tracing::debug!("ignoring input: {e}");
            }
            crate::input::inject(events, requested_by.unwrap_or_else(|| "a phone".into()));
        }
        HubToAgent::GetClipboard { request_id } => {
            if !caps.clipboard.can_read() {
                return refuse(Some(request_id), "the clipboard is turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                reply(&out, &AgentToHub::ClipboardResult { request_id, result: crate::files::get_clipboard() })
            });
        }
        HubToAgent::SetClipboard { request_id, text } => {
            if !caps.clipboard.can_write() {
                return refuse(Some(request_id), "the clipboard is turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                let result = crate::files::set_clipboard(&text).map(|()| None);
                reply(&out, &AgentToHub::ClipboardResult { request_id, result });
            });
        }
        HubToAgent::GetActivity { request_id } => {
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                reply(&out, &AgentToHub::ActivityResult { request_id, lines: activity::recent(200) });
            });
        }
        HubToAgent::ListCommands { request_id } => {
            if !caps.commands.can_read() {
                return refuse(Some(request_id), "quick commands are turned off on this workstation");
            }
            let saved = state.config().commands;
            let params = saved.iter().filter(|c| !c.params().is_empty()).map(|c| (c.name.clone(), c.params())).collect();
            let commands = saved.into_iter().map(|c| c.name).collect();
            send(AgentToHub::CommandList { request_id, commands, params });
        }
        HubToAgent::RunCommand { request_id, name, requested_by, background_run, args } => {
            if !caps.commands.can_write() {
                return refuse(Some(request_id), "quick commands are turned off on this workstation");
            }
            // Only commands saved on this workstation can run; the phone sends just a name.
            let Some(mut command) = state.config().commands.into_iter().find(|c| c.name == name) else {
                return refuse(Some(request_id), "that command isn't saved on this workstation");
            };
            // `{{parameters}}` get the phone's values, checked and quoted.
            match command.fill(&args) {
                Ok(filled) => command.command = filled,
                Err(e) => return refuse(Some(request_id), &e),
            }
            let out = out.clone();
            let state = state.clone();
            tokio::task::spawn_blocking(move || {
                let by = requested_by.unwrap_or_else(|| "a phone".into());
                activity::log(&format!("ran command '{}' (requested by {by})", command.name));
                tracing::info!(%by, "running saved command '{}'", command.name);
                let Some(run_id) = background_run else {
                    let result = crate::commands::run(&command, crate::commands::TIMEOUT);
                    return reply(&out, &AgentToHub::CommandResult { request_id, result });
                };
                // Answer now; report the outcome whenever it ends (even after a reconnect).
                let started = wsm_protocol::CommandOutput { exit_code: None, output: String::new(), timed_out: false };
                reply(&out, &AgentToHub::CommandResult { request_id, result: Ok(started) });
                let output = crate::commands::run(&command, crate::commands::BACKGROUND_TIMEOUT)
                    .unwrap_or_else(|e| wsm_protocol::CommandOutput { exit_code: None, output: e, timed_out: false });
                activity::log(&format!("command '{}' ended (exit code {:?})", command.name, output.exit_code));
                state.to_hub(AgentToHub::CommandFinished { run_id, output });
            });
        }
        HubToAgent::ListServices { request_id } => {
            if !caps.services.can_read() {
                return refuse(Some(request_id), "services are turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                reply(&out, &AgentToHub::ServiceList { request_id, result: crate::services::list() });
            });
        }
        HubToAgent::ServiceAction { request_id, kind, id, action, requested_by } => {
            if !caps.services.can_write() {
                return refuse(Some(request_id), "services are turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                let by = requested_by.unwrap_or_else(|| "a phone".into());
                let result = crate::services::act(kind, &id, action);
                if result.is_ok() {
                    activity::log(&format!("{action:?} {kind:?} '{id}' (requested by {by})").to_lowercase());
                }
                reply(&out, &AgentToHub::ServiceResult { request_id, result });
            });
        }
        HubToAgent::GetLocation { request_id, requested_by } => {
            if !caps.location.can_read() {
                return refuse(Some(request_id), "location is turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                let by = requested_by.unwrap_or_else(|| "a phone".into());
                let result = crate::location::locate();
                if result.is_ok() {
                    activity::log(&format!("location requested by {by}"));
                }
                reply(&out, &AgentToHub::LocationResult { request_id, result });
            });
        }
        HubToAgent::ListApps { request_id } => {
            if !caps.launch_apps.can_read() {
                return refuse(Some(request_id), "opening apps is turned off on this workstation");
            }
            let (launcher, out) = (launcher.clone(), out.clone());
            tokio::task::spawn_blocking(move || {
                reply(&out, &AgentToHub::AppList { request_id, result: launcher.list() });
            });
        }
        HubToAgent::LaunchApp { request_id, id, requested_by } => {
            if !caps.launch_apps.can_write() {
                return refuse(Some(request_id), "opening apps is turned off on this workstation");
            }
            let (launcher, out) = (launcher.clone(), out.clone());
            tokio::task::spawn_blocking(move || {
                let result = launcher.launch(&id);
                let by = requested_by.unwrap_or_else(|| "a phone".into());
                match &result {
                    Ok(name) => {
                        tracing::info!(%by, "opened app {name}");
                        activity::log(&format!("opened app {name} (requested by {by})"));
                    }
                    Err(e) => tracing::warn!(%by, "couldn't open app: {e}"),
                }
                reply(&out, &AgentToHub::LaunchResult { request_id, result });
            });
        }
        HubToAgent::CaptureCursor { request_id, radius, max_width, requested_by } => {
            if !caps.screen.can_read() {
                return refuse(Some(request_id), "the screen view is turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                note_view("screen", requested_by.as_deref().unwrap_or("a phone"));
                reply(&out, &AgentToHub::CursorResult { request_id, result: capture::around_cursor(radius, max_width) });
            });
        }
        HubToAgent::Hud { request_id, op, requested_by } => {
            if !caps.hud.can_write() {
                return refuse(Some(request_id), "Claude's HUD is turned off on this workstation");
            }
            let out = out.clone();
            tokio::task::spawn_blocking(move || {
                reply(&out, &AgentToHub::HudResult { request_id, result: crate::hud::handle(op, &requested_by) });
            });
        }
        HubToAgent::Capture { request_id, source, max_width, requested_by, hide_hud } => {
            let (allowed, what) = match source {
                CaptureSource::Screen => (caps.screen.can_read(), "screen"),
                CaptureSource::Camera => (caps.camera.can_read(), "camera"),
            };
            if !allowed {
                return refuse(Some(request_id), &format!("the {what} view is turned off on this workstation"));
            }
            let (camera, out) = (camera.clone(), out.clone());
            tokio::task::spawn_blocking(move || {
                note_view(what, requested_by.as_deref().unwrap_or("a phone"));
                let result = match source {
                    CaptureSource::Screen if hide_hud => crate::hud::without_hud(|| capture::screen(max_width)),
                    CaptureSource::Screen => capture::screen(max_width),
                    CaptureSource::Camera => camera.frame(max_width),
                };
                if let Err(e) = &result {
                    tracing::warn!("{what} capture failed: {e}");
                }
                let answer = AgentToHub::CaptureResult { request_id, result };
                let _ = out.blocking_send(Message::Text(serde_json::to_string(&answer).expect("serializes").into()));
            });
        }
        HubToAgent::WatchProcess { request_id, pid } => {
            if !caps.processes.can_read() {
                return refuse(Some(request_id), "the process list is turned off on this workstation");
            }
            let (out_start, out_exit, out_alive) = (out.clone(), out.clone(), out.clone());
            let json = |m: &AgentToHub| Message::Text(serde_json::to_string(m).expect("serializes").into());
            crate::processes::watch(
                pid,
                move |result| {
                    let _ = out_start.blocking_send(json(&AgentToHub::WatchResult { request_id, result }));
                },
                move |name, ran_secs| {
                    tracing::info!(pid, %name, "watched process ended");
                    let _ = out_exit.blocking_send(json(&AgentToHub::ProcessExited { pid, name, ran_secs }));
                },
                // Stop watching once this hub connection is gone.
                move || !out_alive.is_closed(),
            );
        }
        HubToAgent::Control { request_id, control, requested_by } => {
            if !control.allowed_by(caps) {
                return refuse(Some(request_id), "that control is turned off on this workstation");
            }
            // Messages show on the HUD when it's allowed here and can show them.
            let use_hud = matches!(control, wsm_protocol::Control::ShowMessage { .. }) && caps.hud.can_write();
            let (controls, out) = (controls.clone(), out.clone());
            tokio::task::spawn_blocking(move || {
                let what = control.describe();
                let by = requested_by.unwrap_or_else(|| "a phone".into());
                let on_hud = match &control {
                    wsm_protocol::Control::ShowMessage { title, body } if use_hud => crate::hud::message(title, body, &by).is_ok(),
                    _ => false,
                };
                let result = if on_hud { Ok(()) } else { controls.run(&control) };
                match &result {
                    Ok(()) => {
                        tracing::info!(%by, "control: {what}");
                        activity::log(&format!("{what} (requested by {by})"));
                    }
                    Err(e) => tracing::warn!(%by, "control failed: {what}: {e}"),
                }
                let answer = AgentToHub::ControlResult { request_id, result };
                let _ = out.blocking_send(Message::Text(serde_json::to_string(&answer).expect("serializes").into()));
            });
        }
        HubToAgent::TermOpen { session, cols, rows, requested_by } => {
            if !caps.terminal.can_write() {
                return send(AgentToHub::TermFailed {
                    session,
                    message: "the terminal is turned off on this workstation".into(),
                });
            }
            if let Err(message) = terminals.open(session, cols, rows, caps.shell, requested_by) {
                tracing::warn!(session, "couldn't open terminal: {message}");
                send(AgentToHub::TermFailed { session, message });
            }
        }
        HubToAgent::ClaudeAnswer { id, answer, requested_by } => {
            if !caps.claude_remote.can_write() {
                return tracing::warn!("ignored an answer for Claude Code: Claude Code remote is turned off");
            }
            if answer.validate().is_ok() && state.claude.answer(&id, answer) {
                tracing::info!(by = %requested_by, "answered Claude Code from the phone");
            }
        }
        HubToAgent::ClaudeMessage { session_id, text, requested_by } => {
            if !caps.claude_remote.can_write() {
                return tracing::warn!("ignored a message for Claude Code: Claude Code remote is turned off");
            }
            match state.claude.queue_message(&session_id, &text) {
                Ok(()) => activity::log(&format!("message for Claude Code from {requested_by}")),
                Err(e) => tracing::warn!("couldn't pass a message to Claude Code: {e}"),
            }
        }
        HubToAgent::SetClaudeAway { away, requested_by } => {
            if away && !caps.claude_remote.can_write() {
                return tracing::warn!("ignored away mode: Claude Code remote is turned off");
            }
            state.claude.set_away(state, away);
            activity::log(&format!("Claude Code away mode {} (requested by {requested_by})", if away { "on" } else { "off" }));
        }
        HubToAgent::TermResize { session, cols, rows } => terminals.resize(session, cols, rows),
        HubToAgent::TermClose { session } => terminals.close(session),
        HubToAgent::MeshGrant { grant } => {
            if let Some(mesh) = state.mesh.get() {
                mesh.on_grant(grant);
            }
        }
        HubToAgent::MeshPeers { peers, revoked } => {
            if let Some(mesh) = state.mesh.get() {
                mesh.on_peers(peers, revoked);
            }
        }
        HubToAgent::Welcome | HubToAgent::Rejected { .. } => {}
    }
}

fn with_table<T>(processes: &SharedProcesses, f: impl FnOnce(&mut ProcessTable) -> T) -> Result<T, String> {
    let mut guard = processes.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(ProcessTable::new().map_err(|e| format!("can't read processes: {e:#}"))?);
    }
    Ok(f(guard.as_mut().expect("just set")))
}

//! Background agents: Claude working on a bigger job on its own ("find patterns in my CPU
//! usage this week", "check why the Mac keeps waking up"), started from a conversation (or
//! the app). Each is a Claude Code run with the same tools and switches as a question, a
//! longer deadline, and nobody waiting: the phone's home screen shows its steps as it works,
//! and a notification brings the result. Risky actions still wait for the user's OK.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use wsm_protocol::{PushNotification, now_ms};

use crate::alerts::AlertEvent;
use crate::assistant::Progress;
use crate::state::Hub;
use crate::store::Device;

/// Agents working at once.
pub const MAX_RUNNING: usize = 3;
/// How long an agent may work.
pub const DEADLINE: Duration = Duration::from_secs(20 * 60);
/// Agents kept (finished ones are dropped oldest first).
const KEEP: usize = 30;
const KEY: &str = "agents.runs";
const MAX_STEPS: usize = 60;
const MAX_DRAFT: usize = 4000;
const MAX_TITLE: usize = 60;
const MAX_TASK: usize = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub at_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRun {
    pub id: String,
    pub title: String,
    pub task: String,
    /// The phone it reports to.
    pub created_by: String,
    pub created_by_name: String,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub status: AgentStatus,
    /// What it did, as it went ("Looking at what's running on Thunderbolt").
    pub steps: Vec<Step>,
    /// The reply as it's being written (while running).
    #[serde(default)]
    pub draft: String,
    /// Its report (or why it failed).
    pub result: Option<String>,
    #[serde(default)]
    pub actions: Vec<String>,
    /// A coding agent's project (None: an ordinary agent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// What Muse wrote to the user from its outbox, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<crate::muse::Message>,
}

/// What an agent works on.
enum Job {
    Ask { tz: String },
    Code(crate::coding::CodingProject),
    Muse { nudge: String, fresh: bool },
}

/// Messages kept on one run.
const MAX_MESSAGES: usize = 20;

#[derive(Default)]
pub struct Agents {
    runs: Mutex<Vec<AgentRun>>,
    handles: Mutex<HashMap<String, tokio::task::AbortHandle>>,
    restored: std::sync::OnceLock<()>,
}

fn clip(text: &str, max: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= max { t.to_string() } else { format!("{}…", t.chars().take(max - 1).collect::<String>()) }
}

/// The first sentence (for the notification).
pub(crate) fn first_sentence(text: &str) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = t.char_indices().find(|(i, c)| matches!(c, '.' | '!' | '?') && t[i + 1..].starts_with(' ')).map(|(i, _)| i + 1);
    clip(&t[..end.unwrap_or(t.len())], 180)
}

impl Agents {
    fn runs(&self, hub: &Hub) -> std::sync::MutexGuard<'_, Vec<AgentRun>> {
        // Load what finished before a restart; anything still "running" then didn't finish.
        self.restored.get_or_init(|| {
            let mut saved: Vec<AgentRun> =
                hub.store.kv_get(KEY).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            for r in saved.iter_mut().filter(|r| r.status == AgentStatus::Running) {
                r.status = AgentStatus::Failed;
                r.result = Some("Stopped: the hub restarted while it was working.".into());
                r.finished_ms = Some(now_ms());
            }
            *self.runs.lock().unwrap_or_else(|e| e.into_inner()) = saved;
        });
        self.runs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, hub: &Hub, runs: &[AgentRun]) {
        if let Err(e) = hub.store.kv_set(KEY, &serde_json::to_string(runs).unwrap_or_default()) {
            tracing::warn!("couldn't save agents: {e:#}");
        }
    }

    /// Running ones first, then newest.
    pub fn list(&self, hub: &Hub) -> Vec<AgentRun> {
        let mut all = self.runs(hub).clone();
        all.sort_by_key(|r| (r.status != AgentStatus::Running, std::cmp::Reverse(r.started_ms)));
        all
    }

    pub fn get(&self, hub: &Hub, id: &str) -> Option<AgentRun> {
        self.runs(hub).iter().find(|r| r.id == id).cloned()
    }

    /// A step from the run (status line, or the reply as it's written).
    pub(crate) fn progress(&self, hub: &Hub, id: &str, p: Progress) {
        let mut runs = self.runs(hub);
        let Some(r) = runs.iter_mut().find(|r| r.id == id && r.status == AgentStatus::Running) else { return };
        match p {
            Progress::Status { text } => {
                if r.steps.last().is_none_or(|s| s.text != text) {
                    r.steps.push(Step { at_ms: now_ms(), text });
                    if r.steps.len() > MAX_STEPS {
                        r.steps.remove(0);
                    }
                }
            }
            Progress::Delta { text } => {
                r.draft.push_str(&text);
                if r.draft.len() > MAX_DRAFT {
                    let cut = r.draft.len() - MAX_DRAFT;
                    let cut = (cut..r.draft.len()).find(|i| r.draft.is_char_boundary(*i)).unwrap_or(0);
                    r.draft.drain(..cut);
                }
            }
            Progress::Reset => r.draft.clear(),
            Progress::Goals { .. } | Progress::Answer(_) | Progress::Error { .. } => {}
        }
    }

    /// A message Muse wrote to the user while working (kept on its run, and noted in its steps).
    pub(crate) fn add_message(&self, hub: &Hub, id: &str, message: crate::muse::Message) {
        let mut runs = self.runs(hub);
        let Some(r) = runs.iter_mut().find(|r| r.id == id) else { return };
        r.steps.push(Step { at_ms: message.at_ms, text: format!("Wrote to you: {}", message.title) });
        if r.steps.len() > MAX_STEPS {
            r.steps.remove(0);
        }
        r.messages.push(message);
        if r.messages.len() > MAX_MESSAGES {
            r.messages.remove(0);
        }
        self.save(hub, &runs);
    }

    /// Start an agent on `task` for `device`. Returns it at once; it works in the background.
    pub fn start(hub: &Arc<Hub>, device: &Device, title: &str, task: &str, tz: String) -> Result<AgentRun, String> {
        Self::launch(hub, device, title, task, Job::Ask { tz })
    }

    /// Start a coding agent in `project` (the user already said yes).
    pub fn start_coding(hub: &Arc<Hub>, device: &Device, title: &str, task: &str, project: crate::coding::CodingProject) -> Result<AgentRun, String> {
        Self::launch(hub, device, title, task, Job::Code(project))
    }

    /// Start a Muse session (with an optional nudge from the user). A cut-off session is picked
    /// up where it stopped, unless `fresh`.
    pub fn start_muse(hub: &Arc<Hub>, device: &Device, nudge: &str, fresh: bool) -> Result<AgentRun, String> {
        let nudge = nudge.trim();
        let resuming = if fresh { None } else { crate::muse::unfinished(hub) };
        let (title, mut task) = match resuming {
            Some(n) => (format!("Muse #{n}, continued"), format!("Pick up session #{n} where it stopped.")),
            None => ("Muse".to_string(), "Think and make something of your own choosing.".to_string()),
        };
        if !nudge.is_empty() {
            task = if resuming.is_some() { format!("{task} Nudge: {nudge}") } else { format!("Nudge: {nudge}") };
        }
        Self::launch(hub, device, &title, &task, Job::Muse { nudge: nudge.to_string(), fresh })
    }

    /// The Muse session working now, if any.
    pub fn running_muse(&self, hub: &Hub) -> Option<String> {
        self.runs(hub)
            .iter()
            .find(|r| r.status == AgentStatus::Running && r.project.as_deref() == Some(crate::muse::NAME))
            .map(|r| r.id.clone())
    }

    fn launch(hub: &Arc<Hub>, device: &Device, title: &str, task: &str, job: Job) -> Result<AgentRun, String> {
        let title = clip(title, MAX_TITLE);
        let task = task.trim();
        if title.is_empty() || task.is_empty() {
            return Err("an agent needs a title and a task".into());
        }
        if task.chars().count() > MAX_TASK {
            return Err(format!("keep the task under {MAX_TASK} characters"));
        }
        let agents = &hub.agents;
        let run = {
            let mut runs = agents.runs(hub);
            if runs.iter().filter(|r| r.status == AgentStatus::Running).count() >= MAX_RUNNING {
                return Err(format!("{MAX_RUNNING} agents are already working; wait for one to finish"));
            }
            if matches!(job, Job::Muse { .. })
                && runs.iter().any(|r| r.status == AgentStatus::Running && r.project.as_deref() == Some(crate::muse::NAME)) {
                    return Err("Muse is already thinking; wait for this session to finish".into());
                }
            if let Job::Code(p) = &job
                && runs.iter().any(|r| r.status == AgentStatus::Running && r.project.as_deref() == Some(p.name.as_str())) {
                    return Err(format!("a coding agent is already working on {}; wait for it to finish", p.name));
                }
            let run = AgentRun {
                id: crate::store::Store::new_id(),
                title,
                task: task.to_string(),
                created_by: device.id.clone(),
                created_by_name: crate::api::caller_name(device),
                started_ms: now_ms(),
                finished_ms: None,
                status: AgentStatus::Running,
                steps: vec![Step { at_ms: now_ms(), text: "Starting".into() }],
                draft: String::new(),
                result: None,
                actions: vec![],
                messages: vec![],
                project: match &job {
                    Job::Code(p) => Some(p.name.clone()),
                    Job::Muse { .. } => Some(crate::muse::NAME.into()),
                    Job::Ask { .. } => None,
                },
            };
            runs.insert(0, run.clone());
            while runs.len() > KEEP {
                match runs.iter().rposition(|r| r.status != AgentStatus::Running) {
                    Some(p) => {
                        runs.remove(p);
                    }
                    None => break,
                }
            }
            agents.save(hub, &runs);
            run
        };
        tracing::info!(by = %run.created_by_name, title = %run.title, "agent started");
        let (hub2, device, id, title, task) = (hub.clone(), device.clone(), run.id.clone(), run.title.clone(), run.task.clone());
        let handle = tokio::spawn(async move {
            let out = match job {
                Job::Ask { tz } => hub2.assistant.run_agent(&hub2, &device, &id, &title, &task, tz).await,
                job => {
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Progress>();
                    let muse = matches!(job, Job::Muse { .. });
                    let consumer = {
                        let (hub, id) = (hub2.clone(), id.clone());
                        tokio::spawn(async move {
                            let mut card = crate::muse::HudCard::default();
                            loop {
                                // A quiet spell also lets the card catch up (it's throttled).
                                let p = match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                                    Ok(Some(p)) => p,
                                    Ok(None) => break,
                                    Err(_) => {
                                        if muse {
                                            card.quiet(&hub);
                                        }
                                        continue;
                                    }
                                };
                                if muse {
                                    card.feed(&hub, &p);
                                }
                                hub.agents.progress(&hub, &id, p);
                            }
                            card
                        })
                    };
                    let out = match job {
                        Job::Code(project) => crate::coding::run(&hub2, &project, &title, &task, &tx).await,
                        Job::Muse { nudge, fresh } => crate::muse::run(&hub2, &id, &nudge, fresh, &tx).await,
                        Job::Ask { .. } => unreachable!("handled above"),
                    };
                    drop(tx);
                    let card = tokio::time::timeout(Duration::from_secs(2), consumer).await.ok().and_then(Result::ok);
                    if muse {
                        card.unwrap_or_default().finished(&hub2, &out);
                    }
                    out
                }
            };
            hub2.agents.finish(&hub2, &id, out);
        });
        agents.handles.lock().unwrap_or_else(|e| e.into_inner()).insert(run.id.clone(), handle.abort_handle());
        Ok(run)
    }

    fn finish(&self, hub: &Hub, id: &str, out: Result<(String, Vec<String>), String>) {
        self.handles.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        let done = {
            let mut runs = self.runs(hub);
            let Some(r) = runs.iter_mut().find(|r| r.id == id && r.status == AgentStatus::Running) else { return };
            r.finished_ms = Some(now_ms());
            r.draft.clear();
            match out {
                Ok((report, actions)) => {
                    r.status = AgentStatus::Done;
                    r.result = Some(report);
                    r.actions = actions;
                }
                Err(e) => {
                    r.status = AgentStatus::Failed;
                    r.result = Some(e);
                }
            }
            let done = r.clone();
            self.save(hub, &runs);
            done
        };
        tracing::info!(title = %done.title, status = ?done.status, "agent finished");
        let ok = done.status == AgentStatus::Done;
        let note = PushNotification {
            title: format!("{} {}", if ok { "✅" } else { "⚠️" }, done.title),
            body: done.result.as_deref().map(first_sentence).unwrap_or_default(),
            tag: Some(format!("agent:{}", done.id)),
            url: Some(format!("#/agent/{}", done.id)),
        };
        hub.alert(AlertEvent::ToDevices { devices: vec![done.created_by.clone()], note });
    }

    /// Stop a running agent; returns whether it was running.
    pub fn cancel(&self, hub: &Hub, id: &str) -> bool {
        let handle = self.handles.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        let mut runs = self.runs(hub);
        let Some(r) = runs.iter_mut().find(|r| r.id == id && r.status == AgentStatus::Running) else { return false };
        if let Some(h) = handle {
            h.abort(); // drops the Claude Code process, which kills it
        }
        r.status = AgentStatus::Cancelled;
        r.finished_ms = Some(now_ms());
        r.result = Some("Stopped by the user.".into());
        r.draft.clear();
        self.save(hub, &runs);
        true
    }

    /// Forget a finished agent.
    pub fn remove(&self, hub: &Hub, id: &str) -> bool {
        let mut runs = self.runs(hub);
        let before = runs.len();
        runs.retain(|r| !(r.id == id && r.status != AgentStatus::Running));
        let gone = runs.len() != before;
        if gone {
            self.save(hub, &runs);
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_text_is_the_first_sentence() {
        assert_eq!(first_sentence("CPU peaks at 9 pm every weekday. Details: blah."), "CPU peaks at 9 pm every weekday.");
        assert_eq!(first_sentence("Version 1.2 is out"), "Version 1.2 is out");
        assert_eq!(first_sentence("v1.2.3 works. Next."), "v1.2.3 works.");
    }
}

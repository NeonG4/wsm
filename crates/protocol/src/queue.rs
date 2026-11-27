//! The queue: "when this happens on a workstation, do that". A trigger (a time, a process
//! ending, Claude Code finishing a reply) and one or more actions (notify the phone, open an
//! app, run a saved command, a control). Items fire once, unless they repeat (only events that
//! happen again and again, like Claude Code finishing, can). The hub keeps and runs them; the
//! agent still checks its own switches for every action.

use serde::{Deserialize, Serialize};

use crate::{Capabilities, Control, ControlGroup};

/// Most items the hub keeps (done ones included).
pub const MAX_QUEUE: usize = 100;
pub const MAX_ACTIONS: usize = 4;
pub const MAX_NOTIFY_TEXT: usize = 200;
/// Fired one-off items stay visible (with how it went) this long.
pub const KEEP_DONE_MS: u64 = 24 * 3600 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Trigger {
    /// At this moment (Unix ms).
    At { at_ms: u64 },
    /// When this process on the workstation ends.
    ProcessExit { pid: u32, name: String },
    /// When Claude Code finishes a reply on the workstation: in a folder whose path contains
    /// `folder` (any case), or in any session when it's empty.
    ClaudeDone {
        #[serde(default)]
        folder: String,
    },
}

impl Trigger {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Trigger::At { .. } => Ok(()),
            Trigger::ProcessExit { pid, .. } if *pid == 0 => Err("which process?".into()),
            Trigger::ProcessExit { .. } => Ok(()),
            Trigger::ClaudeDone { folder } if folder.len() > 200 => Err("that folder name is too long".into()),
            Trigger::ClaudeDone { .. } => Ok(()),
        }
    }

    /// Only events that keep happening can repeat.
    pub fn can_repeat(&self) -> bool {
        matches!(self, Trigger::ClaudeDone { .. })
    }

    /// May a phone with these switches wait for this?
    pub fn allowed_by(&self, caps: &Capabilities) -> bool {
        match self {
            Trigger::At { .. } => true,
            Trigger::ProcessExit { .. } => caps.processes.can_read(),
            Trigger::ClaudeDone { .. } => caps.claude_code.can_read(),
        }
    }

    /// May Claude set up a wait for this?
    pub fn ai_allowed_by(&self, caps: &Capabilities) -> bool {
        match self {
            Trigger::At { .. } => true,
            Trigger::ProcessExit { .. } => caps.processes.ai_can_read(),
            Trigger::ClaudeDone { .. } => caps.claude_code.ai_can_read(),
        }
    }

    /// "When pwsh.exe ends", "When Claude finishes in workstation-manager". Times are
    /// described by the app, which knows the phone's time zone.
    pub fn describe(&self) -> String {
        match self {
            Trigger::At { .. } => "At a set time".into(),
            Trigger::ProcessExit { name, pid } => format!("When {name} (PID {pid}) ends"),
            Trigger::ClaudeDone { folder } if folder.trim().is_empty() => "When Claude Code finishes a reply".into(),
            Trigger::ClaudeDone { folder } => format!("When Claude Code finishes in {}", folder.trim()),
        }
    }

    /// Does Claude Code finishing in `cwd` match?
    pub fn matches_claude(&self, cwd: &str) -> bool {
        match self {
            Trigger::ClaudeDone { folder } => {
                let f = folder.trim().to_lowercase().replace('\\', "/");
                f.is_empty() || cwd.to_lowercase().replace('\\', "/").contains(f.trim_end_matches('/'))
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum QueueAction {
    /// A push notification to the phone that queued it. Empty text: say what happened.
    Notify {
        #[serde(default)]
        text: String,
    },
    /// Open an app from the workstation's app list.
    OpenApp { app_id: String, name: String },
    /// A command saved on the workstation, by name (run in the background; its result is a
    /// notification).
    RunCommand { name: String },
    Control { control: Control },
}

impl QueueAction {
    pub fn describe(&self) -> String {
        match self {
            QueueAction::Notify { text } if text.trim().is_empty() => "Notify me".into(),
            QueueAction::Notify { text } => format!("Notify me: “{}”", text.trim()),
            QueueAction::OpenApp { name, .. } => format!("Open {name}"),
            QueueAction::RunCommand { name } => format!("Run “{name}”"),
            QueueAction::Control { control } => {
                let d = control.describe();
                let mut c = d.chars();
                c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or(d)
            }
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            QueueAction::Notify { text } if text.chars().count() > MAX_NOTIFY_TEXT => {
                Err(format!("keep the message under {MAX_NOTIFY_TEXT} characters"))
            }
            QueueAction::OpenApp { app_id, .. } if app_id.trim().is_empty() || app_id.len() > 1000 => Err("which app?".into()),
            QueueAction::RunCommand { name } if name.trim().is_empty() || name.len() > 60 => Err("which command?".into()),
            QueueAction::Control { control } => {
                if matches!(control, Control::CancelShutdown | Control::OpenUrl { .. } | Control::ShowMessage { .. }) {
                    return Err("that control can't be queued".into());
                }
                control.validate()
            }
            _ => Ok(()),
        }
    }

    /// May a phone with these switches queue this?
    pub fn allowed_by(&self, caps: &Capabilities) -> bool {
        match self {
            QueueAction::Notify { .. } => true,
            QueueAction::OpenApp { .. } => caps.launch_apps.can_write(),
            QueueAction::RunCommand { .. } => caps.commands.can_write(),
            QueueAction::Control { control } => control.allowed_by(caps),
        }
    }

    /// May Claude queue this?
    pub fn ai_allowed_by(&self, caps: &Capabilities) -> bool {
        match self {
            QueueAction::Notify { .. } => true,
            QueueAction::OpenApp { .. } => caps.launch_apps.ai_can_write(),
            QueueAction::RunCommand { .. } => caps.commands.ai_can_write(),
            QueueAction::Control { control } => control.ai_allowed_by(caps),
        }
    }

    /// Would doing this right now from the phone need a Face ID check?
    pub fn is_risky(&self) -> bool {
        match self {
            QueueAction::Control { control } => control.group() == ControlGroup::Power,
            QueueAction::RunCommand { .. } => true,
            _ => false,
        }
    }
}

/// What a phone sends to queue something.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewQueueItem {
    pub workstation_id: String,
    pub trigger: Trigger,
    pub actions: Vec<QueueAction>,
    #[serde(default)]
    pub repeat: bool,
}

impl NewQueueItem {
    pub fn validate(&self) -> Result<(), String> {
        self.trigger.validate()?;
        if self.actions.is_empty() {
            return Err("add something to do".into());
        }
        if self.actions.len() > MAX_ACTIONS {
            return Err(format!("at most {MAX_ACTIONS} things per item"));
        }
        if self.repeat && !self.trigger.can_repeat() {
            return Err("only Claude Code finishing can repeat".into());
        }
        self.actions.iter().try_for_each(QueueAction::validate)
    }

    /// "When pwsh.exe (PID 42) ends: Open Clock, notify me".
    pub fn describe(&self) -> String {
        let then: Vec<String> = self
            .actions
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let d = a.describe();
                if i == 0 { d } else { d.chars().next().map(|f| f.to_lowercase().chain(d.chars().skip(1)).collect()).unwrap_or(d) }
            })
            .collect();
        format!("{}: {}", self.trigger.describe(), then.join(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    pub id: String,
    pub workstation_id: String,
    pub trigger: Trigger,
    pub actions: Vec<QueueAction>,
    pub repeat: bool,
    pub label: String,
    /// The phone that queued it (it gets the notifications).
    pub created_by: String,
    pub created_by_name: String,
    pub created_ms: u64,
    /// Set up by Claude: the agent checks Claude's switches when it fires.
    #[serde(default)]
    pub by_claude: bool,
    /// A one-off that has fired (kept a while to show how it went).
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub fired_count: u32,
    #[serde(default)]
    pub last_fired_ms: Option<u64>,
    #[serde(default)]
    pub last_ok: Option<bool>,
    #[serde(default)]
    pub last_result: Option<String>,
}

/// Claude Code on a workstation, as its hooks report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeState {
    /// A prompt was sent; Claude is working on it.
    Working,
    /// Claude finished its reply.
    Done,
}

/// One Claude Code session the hub has heard about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeSession {
    pub session_id: String,
    /// Its working folder.
    pub cwd: String,
    pub state: ClaudeState,
    pub updated_ms: u64,
    /// The start of Claude's last reply, when finished.
    #[serde(default)]
    pub last_message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_folders_match_loosely() {
        let any = Trigger::ClaudeDone { folder: String::new() };
        let wm = Trigger::ClaudeDone { folder: "Workstation Manager".into() };
        assert!(any.matches_claude(r"C:\anything"));
        assert!(wm.matches_claude(r"C:\Users\me\source\repos\workstation manager"));
        assert!(wm.matches_claude("/Users/me/Workstation Manager/web"));
        assert!(!wm.matches_claude(r"C:\Users\me\other"));
        assert!(!Trigger::At { at_ms: 1 }.matches_claude("x"));
    }

    #[test]
    fn items_are_checked() {
        let notify = QueueAction::Notify { text: String::new() };
        let ok = NewQueueItem { workstation_id: "w".into(), trigger: Trigger::ClaudeDone { folder: String::new() }, actions: vec![notify.clone()], repeat: true };
        assert!(ok.validate().is_ok());
        let once_only = NewQueueItem { trigger: Trigger::At { at_ms: 1 }, ..ok.clone() };
        assert!(once_only.validate().is_err(), "a time can't repeat");
        assert!(NewQueueItem { actions: vec![], ..ok.clone() }.validate().is_err());
        assert!(NewQueueItem { actions: vec![notify; 5], ..ok.clone() }.validate().is_err());
        let open = QueueAction::OpenApp { app_id: "Microsoft.WindowsAlarms".into(), name: "Clock".into() };
        let item = NewQueueItem {
            workstation_id: "w".into(),
            trigger: Trigger::ProcessExit { pid: 42, name: "pwsh.exe".into() },
            actions: vec![open, QueueAction::Notify { text: String::new() }],
            repeat: false,
        };
        assert_eq!(item.describe(), "When pwsh.exe (PID 42) ends: Open Clock, notify me");
        assert!(QueueAction::Control { control: Control::CancelShutdown }.validate().is_err());
        assert!(QueueAction::Control { control: Control::Shutdown { delay_secs: 0 } }.is_risky());
    }
}

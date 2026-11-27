//! Scheduled actions: "lock Thunderbolt at 23:00 on weekdays", "run Backup at 07:00",
//! "shut down tonight at 1:30". The hub keeps and runs them; the agent still checks its own
//! switches when each one fires.

use serde::{Deserialize, Serialize};

use crate::{Capabilities, Control, ControlGroup};

/// Most schedules the hub keeps.
pub const MAX_SCHEDULES: usize = 100;
pub const MAX_LABEL: usize = 60;
/// A run this late (the hub was down when it was due) is reported as missed instead.
pub const MISSED_AFTER_MS: u64 = 5 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduledAction {
    Control { control: Control },
    /// A command saved on the workstation, by name.
    RunCommand { name: String },
    /// Wake-on-LAN (for a secondary workstation that's off).
    Wake,
}

impl ScheduledAction {
    pub fn describe(&self) -> String {
        match self {
            ScheduledAction::Control { control } => {
                let d = control.describe();
                let mut c = d.chars();
                c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or(d)
            }
            ScheduledAction::RunCommand { name } => format!("Run “{name}”"),
            ScheduledAction::Wake => "Wake".into(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            ScheduledAction::Control { control } => {
                if matches!(control, Control::CancelShutdown) {
                    return Err("cancelling a shutdown can't be scheduled".into());
                }
                control.validate()
            }
            ScheduledAction::RunCommand { name } if name.trim().is_empty() || name.len() > 60 => {
                Err("which command?".into())
            }
            _ => Ok(()),
        }
    }

    /// May a phone with these switches set this up?
    pub fn allowed_by(&self, caps: &Capabilities) -> bool {
        match self {
            ScheduledAction::Control { control } => control.allowed_by(caps),
            ScheduledAction::RunCommand { .. } => caps.commands.can_write(),
            // Waking needs nothing from the (sleeping) agent; it's the hub's own feature.
            ScheduledAction::Wake => true,
        }
    }

    /// May Claude set this up?
    pub fn ai_allowed_by(&self, caps: &Capabilities) -> bool {
        match self {
            ScheduledAction::Control { control } => control.ai_allowed_by(caps),
            ScheduledAction::RunCommand { .. } => caps.commands.ai_can_write(),
            ScheduledAction::Wake => caps.power.ai_can_write(),
        }
    }

    /// Would doing this right now from the phone need a Face ID check?
    pub fn is_risky(&self) -> bool {
        match self {
            ScheduledAction::Control { control } => control.group() == ControlGroup::Power,
            ScheduledAction::RunCommand { .. } => true,
            ScheduledAction::Wake => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum When {
    /// Once, at this moment (Unix ms).
    Once { at_ms: u64 },
    /// Every week on these days (0 = Monday … 6 = Sunday) at this local time.
    Weekly {
        days: Vec<u8>,
        /// Minutes after midnight, 0–1439.
        minute_of_day: u16,
        /// IANA time zone the time is in, e.g. "Europe/Amsterdam".
        tz: String,
    },
}

impl When {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            When::Once { .. } => Ok(()),
            When::Weekly { days, minute_of_day, tz } => {
                if days.is_empty() {
                    Err("pick at least one day".into())
                } else if days.iter().any(|d| *d > 6) {
                    Err("days go from 0 (Monday) to 6 (Sunday)".into())
                } else if *minute_of_day >= 24 * 60 {
                    Err("that time isn't on the clock".into())
                } else if tz.is_empty() || tz.len() > 64 {
                    Err("missing time zone".into())
                } else {
                    Ok(())
                }
            }
        }
    }

    /// "Once", "Every day at 23:00", "Mon–Fri at 07:30", "Sat, Sun at 10:00".
    pub fn describe(&self) -> String {
        match self {
            When::Once { .. } => "Once".into(),
            When::Weekly { days, minute_of_day, .. } => {
                const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
                let mut d: Vec<u8> = days.clone();
                d.sort_unstable();
                d.dedup();
                let which = match d.as_slice() {
                    [0, 1, 2, 3, 4, 5, 6] => "Every day".to_string(),
                    [0, 1, 2, 3, 4] => "Mon–Fri".to_string(),
                    [5, 6] => "Weekends".to_string(),
                    _ => d.iter().map(|i| NAMES[*i as usize]).collect::<Vec<_>>().join(", "),
                };
                format!("{which} at {:02}:{:02}", minute_of_day / 60, minute_of_day % 60)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyWhen {
    Never,
    /// Failed, skipped (offline) or missed.
    #[default]
    OnFailure,
    Always,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub workstation_id: String,
    pub label: String,
    pub action: ScheduledAction,
    pub when: When,
    pub notify: NotifyWhen,
    pub enabled: bool,
    /// The phone that set it up; it gets the notifications.
    pub created_by: String,
    pub created_by_name: String,
    pub created_ms: u64,
    /// When it will next run (Unix ms); `None` once a one-off has run.
    pub next_run_ms: Option<u64>,
    pub last_run_ms: Option<u64>,
    pub last_ok: Option<bool>,
    pub last_result: Option<String>,
}

/// What a phone sends to set one up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSchedule {
    pub workstation_id: String,
    #[serde(default)]
    pub label: Option<String>,
    pub action: ScheduledAction,
    pub when: When,
    #[serde(default)]
    pub notify: NotifyWhen,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shape() {
        let s: NewSchedule = serde_json::from_str(
            r#"{"workstation_id":"w","action":{"type":"control","control":{"action":"lock"}},
                "when":{"type":"weekly","days":[0,1,2,3,4],"minute_of_day":1380,"tz":"Europe/Amsterdam"}}"#,
        )
        .unwrap();
        assert_eq!(s.action, ScheduledAction::Control { control: Control::Lock });
        assert_eq!(s.notify, NotifyWhen::OnFailure);
        assert_eq!(s.when.describe(), "Mon–Fri at 23:00");
        assert_eq!(s.action.describe(), "Lock");
    }

    #[test]
    fn validation() {
        let weekly = |days: Vec<u8>, m| When::Weekly { days, minute_of_day: m, tz: "UTC".into() };
        assert!(weekly(vec![], 60).validate().is_err());
        assert!(weekly(vec![7], 60).validate().is_err());
        assert!(weekly(vec![1], 1440).validate().is_err());
        assert!(weekly(vec![5, 6], 600).validate().is_ok());
        assert_eq!(weekly(vec![6, 5], 600).describe(), "Weekends at 10:00");
        assert!(ScheduledAction::Control { control: Control::CancelShutdown }.validate().is_err());
        assert!(ScheduledAction::RunCommand { name: " ".into() }.validate().is_err());
    }

    #[test]
    fn permissions_follow_the_switches() {
        let mut caps = Capabilities::default();
        let shutdown = ScheduledAction::Control { control: Control::Shutdown { delay_secs: 0 } };
        assert!(!shutdown.allowed_by(&caps));
        caps.power.write = true;
        assert!(shutdown.allowed_by(&caps) && !shutdown.ai_allowed_by(&caps));
        assert!(shutdown.is_risky());
        assert!(!ScheduledAction::Control { control: Control::Lock }.is_risky());
    }
}

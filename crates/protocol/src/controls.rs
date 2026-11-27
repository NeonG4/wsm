//! One-tap controls the phone can send to a workstation.
//!
//! Three switches gate them on the workstation (all "write"): **Power** (shut down, restart,
//! sleep, hibernate, sign out), **Quick controls** (lock, display off, open a link, show a
//! message) and **Media** (play/pause, next/previous, volume, mute).

use serde::{Deserialize, Serialize};

use crate::{Access, Capabilities};

/// Longest delay accepted for a scheduled shutdown or restart (24 h).
pub const MAX_POWER_DELAY_SECS: u32 = 24 * 60 * 60;
pub const MAX_URL_LEN: usize = 2048;
pub const MAX_MESSAGE_TITLE: usize = 80;
pub const MAX_MESSAGE_BODY: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Control {
    // Power
    Shutdown { delay_secs: u32 },
    Restart { delay_secs: u32 },
    /// Cancel a scheduled shutdown or restart.
    CancelShutdown,
    Sleep,
    Hibernate,
    SignOut,
    // Quick controls
    Lock,
    // Media
    VolumeUp,
    VolumeDown,
    ToggleMute,
    MediaPlayPause,
    MediaNext,
    MediaPrevious,
    /// Set the output volume, 0–100.
    SetVolume { percent: u8 },
    /// Jump to this many seconds into what's playing.
    MediaSeek { secs: u32 },
    // Quick controls
    DisplayOff,
    OpenUrl { url: String },
    ShowMessage { title: String, body: String },
}

/// Which toggle a control needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlGroup {
    Power,
    Quick,
    Media,
}

impl Control {
    pub fn group(&self) -> ControlGroup {
        match self {
            Control::Shutdown { .. }
            | Control::Restart { .. }
            | Control::CancelShutdown
            | Control::Sleep
            | Control::Hibernate
            | Control::SignOut => ControlGroup::Power,
            Control::VolumeUp
            | Control::VolumeDown
            | Control::ToggleMute
            | Control::MediaPlayPause
            | Control::MediaNext
            | Control::MediaPrevious
            | Control::SetVolume { .. }
            | Control::MediaSeek { .. } => ControlGroup::Media,
            Control::Lock | Control::DisplayOff | Control::OpenUrl { .. } | Control::ShowMessage { .. } => {
                ControlGroup::Quick
            }
        }
    }

    /// The switches that gate this control.
    pub fn access<'a>(&self, caps: &'a Capabilities) -> &'a Access {
        match self.group() {
            ControlGroup::Power => &caps.power,
            ControlGroup::Quick => &caps.quick_controls,
            ControlGroup::Media => &caps.media,
        }
    }

    /// May the phone send this control?
    pub fn allowed_by(&self, caps: &Capabilities) -> bool {
        self.access(caps).can_write()
    }

    /// May Claude send this control?
    pub fn ai_allowed_by(&self, caps: &Capabilities) -> bool {
        self.access(caps).ai_can_write()
    }

    /// Reject malformed input before anything runs. Both the hub and the agent check this.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Control::Shutdown { delay_secs } | Control::Restart { delay_secs } if *delay_secs > MAX_POWER_DELAY_SECS => {
                Err("the delay can be at most 24 hours".into())
            }
            Control::SetVolume { percent } if *percent > 100 => Err("volume goes from 0 to 100".into()),
            Control::OpenUrl { url } => {
                let lower = url.trim().to_ascii_lowercase();
                if url.len() > MAX_URL_LEN {
                    Err("that link is too long".into())
                } else if !(lower.starts_with("https://") || lower.starts_with("http://")) {
                    Err("only http:// and https:// links can be opened".into())
                } else if url.chars().any(char::is_control) {
                    Err("that link contains invalid characters".into())
                } else {
                    Ok(())
                }
            }
            Control::ShowMessage { title, body } => {
                if body.trim().is_empty() {
                    Err("the message is empty".into())
                } else if title.chars().count() > MAX_MESSAGE_TITLE || body.chars().count() > MAX_MESSAGE_BODY {
                    Err("the message is too long".into())
                } else {
                    Ok(())
                }
            }
            _ => Ok(()),
        }
    }

    /// Short description for logs and the audit trail.
    pub fn describe(&self) -> String {
        match self {
            Control::Shutdown { delay_secs: 0 } => "shut down now".into(),
            Control::Shutdown { delay_secs } => format!("shut down in {}", human_delay(*delay_secs)),
            Control::Restart { delay_secs: 0 } => "restart now".into(),
            Control::Restart { delay_secs } => format!("restart in {}", human_delay(*delay_secs)),
            Control::CancelShutdown => "cancel scheduled shutdown/restart".into(),
            Control::Sleep => "sleep".into(),
            Control::Hibernate => "hibernate".into(),
            Control::SignOut => "sign out".into(),
            Control::Lock => "lock".into(),
            Control::VolumeUp => "volume up".into(),
            Control::VolumeDown => "volume down".into(),
            Control::ToggleMute => "mute/unmute".into(),
            Control::MediaPlayPause => "play/pause".into(),
            Control::MediaNext => "next track".into(),
            Control::MediaPrevious => "previous track".into(),
            Control::SetVolume { percent } => format!("set volume to {percent}%"),
            Control::MediaSeek { secs } => format!("seek to {}:{:02}", secs / 60, secs % 60),
            Control::DisplayOff => "turn display off".into(),
            Control::OpenUrl { url } => format!("open {url}"),
            Control::ShowMessage { .. } => "show a message".into(),
        }
    }
}

pub fn human_delay(secs: u32) -> String {
    match secs {
        s if s % 3600 == 0 => format!("{} h", s / 3600),
        s if s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

/// A shutdown or restart that's been scheduled but hasn't happened yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPower {
    pub restart: bool,
    /// Unix ms when it will happen.
    pub at_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shape() {
        let c: Control = serde_json::from_str(r#"{"action":"shutdown","delay_secs":300}"#).unwrap();
        assert_eq!(c, Control::Shutdown { delay_secs: 300 });
        assert_eq!(serde_json::to_string(&Control::Lock).unwrap(), r#"{"action":"lock"}"#);
    }

    #[test]
    fn groups_follow_toggles() {
        let mut caps = Capabilities::default();
        assert!(!Control::Sleep.allowed_by(&caps));
        assert!(!Control::Lock.allowed_by(&caps));
        caps.quick_controls.write = true;
        assert!(Control::Lock.allowed_by(&caps));
        assert!(!Control::Lock.ai_allowed_by(&caps));
        assert!(!Control::MediaNext.allowed_by(&caps));
        assert!(!Control::Restart { delay_secs: 0 }.allowed_by(&caps));
        caps.power.write = true;
        assert!(Control::Restart { delay_secs: 0 }.allowed_by(&caps));
        caps.media.write = true;
        caps.media.ai_write = true;
        assert!(Control::VolumeUp.ai_allowed_by(&caps));
    }

    #[test]
    fn validation() {
        assert!(Control::OpenUrl { url: "https://example.com".into() }.validate().is_ok());
        assert!(Control::OpenUrl { url: "file:///C:/Windows".into() }.validate().is_err());
        assert!(Control::OpenUrl { url: "javascript:alert(1)".into() }.validate().is_err());
        assert!(Control::OpenUrl { url: "https://x\n".into() }.validate().is_err());
        assert!(Control::Shutdown { delay_secs: MAX_POWER_DELAY_SECS + 1 }.validate().is_err());
        assert!(Control::ShowMessage { title: "".into(), body: "  ".into() }.validate().is_err());
        assert!(Control::ShowMessage { title: "Hi".into(), body: "Dinner!".into() }.validate().is_ok());
        assert!(Control::SetVolume { percent: 101 }.validate().is_err());
        assert!(Control::SetVolume { percent: 40 }.validate().is_ok());
        assert_eq!(Control::SetVolume { percent: 40 }.group(), ControlGroup::Media);
    }

    #[test]
    fn delays_read_naturally() {
        assert_eq!(Control::Shutdown { delay_secs: 300 }.describe(), "shut down in 5 min");
        assert_eq!(Control::Restart { delay_secs: 3600 }.describe(), "restart in 1 h");
    }
}

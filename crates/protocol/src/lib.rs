//! Shared wire types for Workstation Manager.
//!
//! Three parties speak this protocol:
//! - **agent**: runs on every workstation and talks to the hub over a WebSocket.
//! - **hub**: runs on the primary workstation, tracks agents and serves the phone.
//! - **phone**: the PWA. Its TypeScript types mirror the `phone` module.
//!
//! JSON messages use an internally tagged `"type"` field in `snake_case`.
//! Terminal bytes travel as binary WebSocket frames (see [`term`]).

use serde::{Deserialize, Serialize};

pub mod alerts;
pub mod caps;
pub mod claude;
pub mod controls;
pub mod health;
pub mod hud;
pub mod input;
pub mod listen;
pub mod mesh;
pub mod messages;
pub mod queue;
pub mod schedule;
pub mod stats;
pub mod term;
pub mod update;

pub use alerts::{AlertPrefs, AlertRules, PushNotification};
pub use claude::{AskKind, ClaudeAnswer, ClaudeAsk};
pub use health::{Checkup, DriveHealth, FileTail, FolderSize, FolderSizes, OsUpdates};
pub use update::{UpdateManifest, UpdateStatus};
pub use caps::{Access, AccessKind, Capabilities, FeatureInfo, Shell, FEATURES};
pub use controls::{Control, ControlGroup, PendingPower};
pub use input::{
    ButtonAction, InputClient, InputEvent, InputServer, MAX_INPUT_BATCH, MediaInfo, Modifier, MouseButton,
};
pub use messages::{
    AgentToHub, CLOSE_UNAUTHORIZED, CaptureSource, CapturedImage, CommandOutput, CommandRun, CursorShot, CURSOR_RADIUS, DirListing, FileData, FileEntry,
    LaunchableApp, Location, MAX_FILE_BYTES, MAX_PARAM_LEN, MAX_PARAMS, check_param_value, MAX_NOTIFY_BODY, MAX_NOTIFY_TITLE,
    SavedCommand, ServiceAction, ServiceInfo, ServiceKind, HubToAgent, HubToPhone, PhoneToHub, Presence, TermClient,
    TermServer, WorkstationView,
};
pub use queue::{ClaudeSession, ClaudeState, NewQueueItem, QueueAction, QueueItem, Trigger};
pub use schedule::{NewSchedule, NotifyWhen, Schedule, ScheduledAction, When};
pub use stats::{
    BatteryStats, DiskStats, GpuStats, NetStats, ProcessInfo, ProcessKind, Stats, TempReading,
};

/// Bumped on any breaking change to the wire format.
pub const PROTOCOL_VERSION: u32 = 1;

/// Default port the hub listens on (localhost only; Tailscale serves it to the tailnet).
pub const DEFAULT_HUB_PORT: u16 = 7420;

/// How often agents send a heartbeat.
pub const HEARTBEAT_INTERVAL_SECS: u64 = 5;
/// How long without hearing from an agent before the hub marks it `Lost`.
pub const OFFLINE_AFTER_SECS: u64 = 15;
/// How often agents send stats.
pub const STATS_INTERVAL_SECS: u64 = 2;

/// Current Unix time in milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Operating system family of a workstation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Windows,
    Macos,
    Linux,
    Other,
}

impl Os {
    /// The OS this binary was compiled for.
    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else if cfg!(target_os = "linux") {
            Os::Linux
        } else {
            Os::Other
        }
    }
}

/// Static facts about a workstation, sent once when the agent connects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkstationInfo {
    /// Stable id the agent generates and stores on first run.
    pub id: String,
    /// User-chosen display name ("Studio Mac", "Gaming PC").
    pub name: String,
    pub hostname: String,
    pub os: Os,
    /// Human-readable OS version, e.g. "Windows 11 Home 26200".
    pub os_version: String,
    /// CPU architecture, e.g. "x86_64", "aarch64".
    pub arch: String,
    pub agent_version: String,
    /// True for the workstation that hosts the hub.
    pub is_primary: bool,
    /// Wired/Wi-Fi adapter MACs, for Wake-on-LAN.
    #[serde(default)]
    pub mac_addresses: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_serializes_snake_case() {
        assert_eq!(serde_json::to_string(&Os::Macos).unwrap(), "\"macos\"");
    }

    #[test]
    fn current_os_is_known_on_supported_targets() {
        if cfg!(any(target_os = "windows", target_os = "macos", target_os = "linux")) {
            assert_ne!(Os::current(), Os::Other);
        }
    }
}

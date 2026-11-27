//! Looking after a workstation: drive health, OS updates, what's filling a folder, and the end
//! of a log file.

use serde::{Deserialize, Serialize};

/// One physical drive, as the OS reports it. Anything the OS won't say (often without admin
/// rights) is `None`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriveHealth {
    pub name: String,
    /// "SSD", "HDD", "NVMe"…
    #[serde(default)]
    pub media: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// `Some(false)`: the drive itself reports trouble (SMART failing, "Unhealthy").
    #[serde(default)]
    pub healthy: Option<bool>,
    /// The OS's own words: "Healthy", "Warning", "Verified", "PASSED".
    pub status: String,
    /// How much of its rated life an SSD has used, 0–100 (can pass 100).
    #[serde(default)]
    pub wear_percent: Option<f32>,
    #[serde(default)]
    pub temperature_c: Option<f32>,
    #[serde(default)]
    pub power_on_hours: Option<u64>,
}

impl DriveHealth {
    /// Worth a notification: failing, or nearly worn out.
    pub fn trouble(&self) -> Option<String> {
        if self.healthy == Some(false) {
            return Some(format!("{} reports a problem ({})", self.name, self.status));
        }
        match self.wear_percent {
            Some(w) if w >= WEAR_WARN_PERCENT => Some(format!("{} has used {w:.0}% of its rated life", self.name)),
            _ => None,
        }
    }
}

/// SSD wear that's worth telling the user about.
pub const WEAR_WARN_PERCENT: f32 = 90.0;

/// Pending operating-system updates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsUpdates {
    /// Where they come from: "Windows Update", "Software Update", "apt", "dnf".
    pub source: String,
    /// Their names (at most [`MAX_UPDATE_TITLES`]).
    pub pending: Vec<String>,
    /// How many there are in all.
    pub count: usize,
    /// Installed updates need a restart to finish.
    pub reboot_required: bool,
    /// Anything worth knowing ("couldn't check for new updates; showing restart state only").
    #[serde(default)]
    pub note: Option<String>,
}

pub const MAX_UPDATE_TITLES: usize = 40;

/// The latest look at a workstation's drives and updates (kept by the hub).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkup {
    pub checked_ms: u64,
    #[serde(default)]
    pub drives: Option<Vec<DriveHealth>>,
    #[serde(default)]
    pub drives_error: Option<String>,
    #[serde(default)]
    pub updates: Option<OsUpdates>,
    #[serde(default)]
    pub updates_error: Option<String>,
}

/// The end of a text file, or what was added since `offset` (for following a log).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTail {
    pub path: String,
    /// Where the text ends: ask from here next time.
    pub offset: u64,
    pub size: u64,
    pub text: String,
    /// The file was replaced or shrank (log rotation): this is a fresh start, not more of it.
    pub reset: bool,
}

/// Most of a file one tail request returns.
pub const MAX_TAIL_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSize {
    pub name: String,
    pub is_dir: bool,
    pub bytes: u64,
}

/// What takes up the space in a folder, biggest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSizes {
    pub path: String,
    pub entries: Vec<FolderSize>,
    pub total_bytes: u64,
    /// Stopped early (too many files, or it took too long): sizes are at least this much.
    pub partial: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(healthy: Option<bool>, wear: Option<f32>) -> DriveHealth {
        DriveHealth {
            name: "Samsung 990".into(),
            media: Some("SSD".into()),
            size_bytes: None,
            healthy,
            status: "Healthy".into(),
            wear_percent: wear,
            temperature_c: None,
            power_on_hours: None,
        }
    }

    #[test]
    fn trouble_is_failing_or_worn_out() {
        assert!(drive(Some(true), Some(12.0)).trouble().is_none());
        assert!(drive(None, None).trouble().is_none());
        assert!(drive(Some(false), None).trouble().unwrap().contains("reports a problem"));
        assert!(drive(Some(true), Some(93.0)).trouble().unwrap().contains("93%"));
    }
}

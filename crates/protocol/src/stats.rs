//! Live system stats and process info.

use serde::{Deserialize, Serialize};

/// A periodic snapshot of a workstation's health.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// Unix time in milliseconds when the sample was taken.
    pub timestamp_ms: u64,
    /// Overall CPU usage, 0–100.
    pub cpu_percent: f32,
    /// Per-core usage, 0–100.
    pub cpu_per_core: Vec<f32>,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_total_bytes: u64,
    pub uptime_secs: u64,
    /// 1/5/15-minute load average. `None` on Windows.
    pub load_avg: Option<[f64; 3]>,
    pub disks: Vec<DiskStats>,
    /// `None` on machines without a battery.
    pub battery: Option<BatteryStats>,
    /// Network throughput across all non-loopback interfaces.
    #[serde(default)]
    pub net: Option<NetStats>,
    #[serde(default)]
    pub gpus: Vec<GpuStats>,
    /// Temperature sensors the OS exposes (often none on Windows without admin rights).
    #[serde(default)]
    pub temps: Vec<TempReading>,
    /// Seconds since the last keyboard or mouse input (`None` where the OS won't say).
    #[serde(default)]
    pub idle_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetStats {
    pub rx_bytes_per_sec: u64,
    pub tx_bytes_per_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuStats {
    pub name: String,
    /// Busiest engine's load, 0–100 (what Task Manager shows).
    pub utilization_percent: Option<f32>,
    /// Dedicated video memory in use / available.
    pub mem_used_bytes: Option<u64>,
    pub mem_total_bytes: Option<u64>,
    pub temperature_c: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempReading {
    pub label: String,
    pub celsius: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskStats {
    /// Mount point ("C:\\", "/", "/Volumes/Data").
    pub mount: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatteryStats {
    /// Charge level, 0–100.
    pub percent: f32,
    pub charging: bool,
    /// On mains power (charging, or full and plugged in).
    #[serde(default)]
    pub plugged_in: bool,
    /// Time until empty (on battery) or full (charging), if the OS knows.
    #[serde(default)]
    pub time_remaining_secs: Option<u64>,
}

/// One row in the process list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
    /// Share of the whole machine's CPU, 0–100 (like Task Manager, not `top`'s per-core %).
    pub cpu_percent: f32,
    pub mem_bytes: u64,
    pub user: Option<String>,
    pub command: Option<String>,
    #[serde(default)]
    pub kind: ProcessKind,
}

/// What sort of process this is, for filtering on the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessKind {
    /// Something the user would call an app: it has a visible window
    /// (Windows, Linux) or is a `.app` bundle (macOS).
    App,
    /// Belongs to the logged-in user but has no window.
    #[default]
    Background,
    /// Runs as another account (SYSTEM, root, services…).
    System,
}

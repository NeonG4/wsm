//! Stats history: each workstation's stats, averaged per minute and kept for two weeks, so
//! Claude can look for patterns ("when is Thunderbolt busiest?", "does it run hot at night?").
//!
//! Stats arrive every couple of seconds; they're summed up per minute here and written once the
//! minute is over.

use std::collections::HashMap;
use std::sync::Mutex;

use wsm_protocol::{Stats, now_ms};

use crate::store::{MinuteStats, Store};

/// How long history is kept.
pub const KEEP_DAYS: u64 = 14;
/// Old minutes are cleared out this often (in minutes).
const PRUNE_EVERY: u64 = 60;

#[derive(Default)]
struct Sums {
    minute: u64,
    n: u32,
    cpu: f64,
    cpu_max: f32,
    mem: f64,
    mem_n: u32,
    temp_max: Option<f32>,
    gpu: f64,
    gpu_n: u32,
    rx: f64,
    tx: f64,
    net_n: u32,
    /// Samples where idle time was known, and those with someone at the keyboard.
    idle_n: u32,
    active_n: u32,
}

/// Input within this long counts as "in use".
const ACTIVE_WITHIN_SECS: u64 = 120;
/// Disk use is written at most this often (per workstation).
const DISK_EVERY_MS: u64 = 15 * 60 * 1000;

impl Sums {
    fn finish(&self) -> MinuteStats {
        let avg = |sum: f64, n: u32| (n > 0).then(|| (sum / f64::from(n)) as f32);
        MinuteStats {
            minute: self.minute,
            cpu_avg: (self.cpu / f64::from(self.n.max(1))) as f32,
            cpu_max: self.cpu_max,
            mem_avg: avg(self.mem, self.mem_n),
            temp_max: self.temp_max,
            gpu_avg: avg(self.gpu, self.gpu_n),
            rx_avg: (self.net_n > 0).then(|| self.rx / f64::from(self.net_n)),
            tx_avg: (self.net_n > 0).then(|| self.tx / f64::from(self.net_n)),
            active: (self.idle_n > 0).then(|| self.active_n as f32 / self.idle_n as f32),
        }
    }
}

#[derive(Default)]
pub struct History {
    current: Mutex<HashMap<String, Sums>>,
    last_prune: Mutex<u64>,
    /// When each workstation's disk use was last written.
    disks_written: Mutex<HashMap<String, u64>>,
}

impl History {
    /// Count one stats sample; writes the previous minute when a new one starts.
    pub fn record(&self, store: &Store, workstation_id: &str, stats: &Stats) {
        let ts = if stats.timestamp_ms > 0 { stats.timestamp_ms } else { now_ms() };
        let minute = ts / 60_000;
        let finished = {
            let mut all = self.current.lock().unwrap_or_else(|e| e.into_inner());
            let sums = all.entry(workstation_id.to_string()).or_default();
            let done = (sums.n > 0 && sums.minute != minute).then(|| sums.finish());
            if sums.minute != minute {
                *sums = Sums { minute, ..Default::default() };
            }
            sums.n += 1;
            sums.cpu += f64::from(stats.cpu_percent);
            sums.cpu_max = sums.cpu_max.max(stats.cpu_percent);
            if stats.mem_total_bytes > 0 {
                sums.mem += 100.0 * stats.mem_used_bytes as f64 / stats.mem_total_bytes as f64;
                sums.mem_n += 1;
            }
            let hottest = stats
                .temps
                .iter()
                .map(|t| t.celsius)
                .chain(stats.gpus.iter().filter_map(|g| g.temperature_c))
                .filter(|c| c.is_finite() && *c > 0.0 && *c < 150.0)
                .fold(None::<f32>, |a, c| Some(a.map_or(c, |a| a.max(c))));
            if let Some(c) = hottest {
                sums.temp_max = Some(sums.temp_max.map_or(c, |t| t.max(c)));
            }
            let gpu = stats.gpus.iter().filter_map(|g| g.utilization_percent).fold(None::<f32>, |a, u| Some(a.map_or(u, |a| a.max(u))));
            if let Some(u) = gpu {
                sums.gpu += f64::from(u);
                sums.gpu_n += 1;
            }
            if let Some(net) = &stats.net {
                sums.rx += net.rx_bytes_per_sec as f64;
                sums.tx += net.tx_bytes_per_sec as f64;
                sums.net_n += 1;
            }
            if let Some(idle) = stats.idle_secs {
                sums.idle_n += 1;
                sums.active_n += u32::from(idle < ACTIVE_WITHIN_SECS);
            }
            done
        };
        self.record_disks(store, workstation_id, ts, stats);
        if let Some(m) = finished {
            if let Err(e) = store.add_minute_stats(workstation_id, &m) {
                tracing::warn!("couldn't save stats history: {e:#}");
            }
            let mut last = self.last_prune.lock().unwrap_or_else(|e| e.into_inner());
            if minute.saturating_sub(*last) >= PRUNE_EVERY {
                *last = minute;
                let _ = store.forget_stats_before(minute.saturating_sub(KEEP_DAYS * 24 * 60));
            }
        }
    }
}

impl History {
    /// Keep each day's last reading of every disk (for "it filled up by 20 GB this week").
    fn record_disks(&self, store: &Store, workstation_id: &str, ts: u64, stats: &Stats) {
        {
            let mut written = self.disks_written.lock().unwrap_or_else(|e| e.into_inner());
            let last = written.entry(workstation_id.to_string()).or_insert(0);
            if ts.saturating_sub(*last) < DISK_EVERY_MS {
                return;
            }
            *last = ts;
        }
        let day = ts / 86_400_000;
        for d in stats.disks.iter().filter(|d| d.total_bytes > 0) {
            let row = crate::store::DiskDay {
                day,
                mount: d.mount.clone(),
                used_bytes: d.total_bytes.saturating_sub(d.available_bytes),
                total_bytes: d.total_bytes,
            };
            if let Err(e) = store.set_disk_day(workstation_id, &row) {
                tracing::warn!("couldn't save disk use: {e:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ms: u64, cpu: f32) -> Stats {
        let mut s: Stats = serde_json::from_value(serde_json::json!({
            "timestamp_ms": ms, "cpu_percent": cpu, "cpu_per_core": [], "mem_used_bytes": 4, "mem_total_bytes": 8,
            "swap_used_bytes": 0, "swap_total_bytes": 0, "uptime_secs": 1, "disks": []
        }))
        .unwrap();
        s.timestamp_ms = ms;
        s
    }

    #[test]
    fn minutes_are_averaged_and_bucketed() {
        let store = Store::open_in_memory().unwrap();
        let h = History::default();
        let t0 = 1_000 * 60_000; // minute 1000
        h.record(&store, "w", &sample(t0, 10.0));
        h.record(&store, "w", &sample(t0 + 2_000, 30.0));
        h.record(&store, "w", &sample(t0 + 60_000, 50.0)); // minute 1001 starts: 1000 is written
        h.record(&store, "w", &sample(t0 + 120_000, 70.0)); // 1001 written
        let rows = store.stats_history("w", 0, 1).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].minute, rows[0].cpu_avg, rows[0].cpu_max), (1000, 20.0, 30.0));
        assert_eq!(rows[0].mem_avg, Some(50.0));
        let hourly = store.stats_history("w", 0, 60).unwrap();
        assert_eq!(hourly.len(), 1);
        assert_eq!((hourly[0].minute, hourly[0].cpu_avg, hourly[0].cpu_max), (960, 35.0, 50.0));
        assert!(store.stats_history("other", 0, 1).unwrap().is_empty());
    }
}

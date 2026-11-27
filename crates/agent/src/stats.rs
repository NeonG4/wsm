//! Samples live system stats with `sysinfo`.

use std::collections::HashSet;

use std::time::Instant;

use sysinfo::{Components, Disks, Networks, System};
use wsm_protocol::{BatteryStats, DiskStats, NetStats, Os, Stats, TempReading, now_ms};

use crate::gpu::GpuMonitor;

/// Most temperature sensors reported (the hottest ones).
const MAX_TEMPS: usize = 8;

pub struct Collector {
    sys: System,
    disks: Disks,
    networks: Option<Networks>,
    net_sampled: Instant,
    components: Option<Components>,
    gpus: GpuMonitor,
    /// `None` when the OS gives no battery information at all.
    batteries: Option<starship_battery::Manager>,
}

impl Collector {
    pub fn new() -> anyhow::Result<Self> {
        let mut sys = System::new()?;
        // CPU usage is a delta between two refreshes; prime the first one.
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let disks = Disks::new_with_refreshed_list().or_else(|_| Disks::new())?;
        let batteries = starship_battery::Manager::new().ok();
        Ok(Self {
            sys,
            disks,
            networks: Networks::new_with_refreshed_list().ok(),
            net_sampled: Instant::now(),
            components: Components::new_with_refreshed_list().ok(),
            gpus: GpuMonitor::new(),
            batteries,
        })
    }

    /// Take a sample. Call at a steady interval; CPU usage covers the time since the last call.
    pub fn sample(&mut self) -> Stats {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        // `true` drops disks that were unplugged since the last refresh.
        self.disks.refresh(true);

        let load_avg = match Os::current() {
            // Windows has no load average; sysinfo reports zeros.
            Os::Windows => None,
            _ => System::load_average().ok().map(|l| [l.one, l.five, l.fifteen]),
        };

        Stats {
            timestamp_ms: now_ms(),
            cpu_percent: self.sys.global_cpu_usage(),
            cpu_per_core: self.sys.cpus().iter().map(|c| c.usage()).collect(),
            mem_used_bytes: self.sys.used_memory(),
            mem_total_bytes: self.sys.total_memory(),
            swap_used_bytes: self.sys.used_swap(),
            swap_total_bytes: self.sys.total_swap(),
            uptime_secs: System::uptime().unwrap_or(0),
            load_avg,
            disks: self.disk_stats(),
            battery: self.battery(),
            net: self.net(),
            gpus: self.gpus.sample(),
            temps: self.temps(),
            idle_secs: crate::idle::idle_secs(),
        }
    }

    /// Bytes per second since the previous sample, all real interfaces together.
    fn net(&mut self) -> Option<NetStats> {
        let networks = self.networks.as_mut()?;
        networks.refresh(true);
        let secs = self.net_sampled.elapsed().as_secs_f64().max(0.001);
        self.net_sampled = Instant::now();
        let (mut rx, mut tx) = (0u64, 0u64);
        for (name, data) in networks.iter() {
            let lower = name.to_string_lossy().to_ascii_lowercase();
            if lower == "lo" || lower.starts_with("loopback") || lower.contains("pseudo") {
                continue;
            }
            rx += data.received();
            tx += data.transmitted();
        }
        Some(NetStats { rx_bytes_per_sec: (rx as f64 / secs) as u64, tx_bytes_per_sec: (tx as f64 / secs) as u64 })
    }

    fn temps(&mut self) -> Vec<TempReading> {
        let mut temps: Vec<TempReading> = match self.components.as_mut() {
            Some(components) => {
                components.refresh(true);
                components
                    .iter()
                    .filter_map(|c| {
                        let celsius = c.temperature()?;
                        (celsius.is_finite() && celsius > 0.0)
                            .then(|| TempReading { label: c.label().to_string(), celsius })
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        // sysinfo finds few sensors on Windows without admin rights; add the thermal zones.
        temps.extend(self.gpus.extra_temps());
        temps.sort_by(|a, b| b.celsius.total_cmp(&a.celsius));
        temps.truncate(MAX_TEMPS);
        temps
    }

    /// The first battery, if this machine has one (desktops don't).
    fn battery(&self) -> Option<BatteryStats> {
        use starship_battery::State;
        use starship_battery::units::ratio::percent;
        use starship_battery::units::time::second;

        let battery = self.batteries.as_ref()?.batteries().ok()?.flatten().next()?;
        let state = battery.state();
        let charging = state == State::Charging;
        let time = if charging { battery.time_to_full() } else { battery.time_to_empty() };
        Some(BatteryStats {
            percent: battery.state_of_charge().get::<percent>().clamp(0.0, 100.0),
            charging,
            plugged_in: matches!(state, State::Charging | State::Full),
            time_remaining_secs: time.map(|t| t.get::<second>().max(0.0) as u64),
        })
    }

    fn disk_stats(&self) -> Vec<DiskStats> {
        let mut seen = HashSet::new();
        self.disks
            .iter()
            .filter(|d| d.total_space() > 0)
            .filter_map(|d| {
                let mount = d.mount_point().to_string_lossy().into_owned();
                // Skip pseudo and system-internal mounts that just add noise on macOS/Linux.
                let noisy = ["/System/Volumes/", "/private/var/vm", "/boot/efi", "/snap/"]
                    .iter()
                    .any(|p| mount.starts_with(p));
                (!noisy && seen.insert(mount.clone())).then(|| DiskStats {
                    mount,
                    total_bytes: d.total_space(),
                    available_bytes: d.available_space(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_has_sane_values() {
        let mut c = Collector::new().unwrap();
        let s = c.sample();
        assert!(s.mem_total_bytes > 0);
        assert!(s.mem_used_bytes <= s.mem_total_bytes);
        assert!(!s.cpu_per_core.is_empty());
        assert!((0.0..=100.0).contains(&s.cpu_percent));
    }

    /// Shows what this machine reports: `cargo test -p wsm-agent temperatures -- --ignored --nocapture`
    #[test]
    #[ignore = "diagnostic; prints this machine's sensors"]
    fn temperatures() {
        let mut c = Collector::new().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let s = c.sample();
        for g in &s.gpus {
            println!("GPU {}: {:?} °C", g.name, g.temperature_c);
        }
        for t in &s.temps {
            println!("{}: {:.1} °C", t.label, t.celsius);
        }
    }
}

//! Turns hub events into push notifications, per phone, using each phone's alert settings.
//!
//! - Offline: only after a grace period, so a quick reconnect doesn't buzz your phone; then
//!   "back online" when it returns.
//! - Thresholds (disk, battery, CPU, memory, temperature): fire once when crossed, re-arm only
//!   after the value moves clearly back (hysteresis), so a reading hovering at the line doesn't
//!   spam. CPU, memory and temperature must also stay over the line for a while first.
//! - Messages from a workstation (`wsm notify` / `wsm done`), rate-limited per workstation.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use wsm_protocol::{AlertPrefs, AlertRules, MAX_NOTIFY_BODY, MAX_NOTIFY_TITLE, Presence, PushNotification, Stats};

use crate::push::{Push, SendError};
use crate::state::Hub;
use crate::store::PushSubscription;

/// How long a workstation must stay offline before phones are told.
pub const OFFLINE_GRACE: Duration = Duration::from_secs(30);
/// Phone settings are re-read at most this often.
const PREFS_CACHE: Duration = Duration::from_secs(10);
/// At most this many workstation messages per minute per workstation (a runaway script
/// shouldn't be able to flood your phone).
const MESSAGES_PER_MINUTE: usize = 6;

#[derive(Debug)]
pub enum AlertEvent {
    WentOffline { id: String },
    CameOnline { id: String },
    Stats { id: String, stats: Stats },
    ProcessExited { id: String, devices: Vec<String>, name: String, ran_secs: Option<u64> },
    /// "Send me a test notification" from a phone.
    Test { device_id: String },
    /// A phone changed its settings or subscriptions: re-read them now.
    Refresh,
    /// Something every phone with notifications should hear (e.g. the hub is back).
    Broadcast(PushNotification),
    /// A message from a workstation (`wsm notify`, `wsm done`).
    Message { id: String, title: String, body: String, tag: Option<String> },
    /// A notification for particular phones (e.g. the one that started a background command).
    ToDevices { devices: Vec<String>, note: PushNotification },
}

/// "Stays over the line for a while" alerts (CPU, memory, temperature), one entry per key.
#[derive(Default)]
struct Sustained {
    since: HashMap<String, Instant>,
    fired: HashSet<String>,
}

impl Sustained {
    /// Feed one reading. `over`: at or above the threshold. `rearm`: clearly back below it.
    /// Returns true exactly once per episode: when it has been over for `needed`.
    fn update(&mut self, key: &str, now: Instant, over: bool, rearm: bool, needed: Duration) -> bool {
        if over {
            let since = *self.since.entry(key.to_string()).or_insert(now);
            now.duration_since(since) >= needed && self.fired.insert(key.to_string())
        } else {
            if rearm {
                self.since.remove(key);
                self.fired.remove(key);
            }
            false
        }
    }
}

/// The hottest plausible reading: CPU/board sensors and GPUs.
fn hottest(stats: &Stats) -> Option<(String, f32)> {
    let sensors = stats.temps.iter().map(|t| (t.label.clone(), t.celsius));
    let gpus = stats.gpus.iter().filter_map(|g| g.temperature_c.map(|c| (g.name.clone(), c)));
    sensors
        .chain(gpus)
        .filter(|(_, c)| c.is_finite() && *c > 0.0 && *c < 150.0)
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

fn mem_percent(stats: &Stats) -> Option<f64> {
    (stats.mem_total_bytes > 0).then(|| 100.0 * stats.mem_used_bytes as f64 / stats.mem_total_bytes as f64)
}

/// "Backup finished on Thunderbolt" with how it went and the last line of output.
pub fn command_finished_note(workstation: &str, run: &wsm_protocol::CommandRun) -> PushNotification {
    let output = run.output.as_ref();
    let ok = output.is_some_and(|o| o.exit_code == Some(0) && !o.timed_out);
    let took = run.finished_ms.map(|f| minutes(f.saturating_sub(run.started_ms) / 1000));
    let status = match output {
        Some(o) if o.timed_out => "was stopped after running too long".to_string(),
        Some(o) if o.exit_code == Some(0) => "finished".to_string(),
        Some(o) => match o.exit_code {
            Some(code) => format!("failed (exit code {code})"),
            None => "was stopped".to_string(),
        },
        None => "ended".to_string(),
    };
    let last_line = output.and_then(|o| o.output.lines().rev().find(|l| !l.trim().is_empty())).map(|l| clip(l, 200));
    let mut body = took.map(|t| format!("Took {t}.")).unwrap_or_default();
    if let Some(line) = last_line {
        body = format!("{body} {line}").trim().to_string();
    }
    PushNotification {
        title: format!("{} {} {status} on {workstation}", if ok { "✅" } else { "❌" }, run.name),
        body,
        tag: Some(format!("run:{}", run.id)),
        url: Some(format!("#/w/{}", run.workstation_id)),
    }
}

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    }
}

struct Target {
    prefs: AlertPrefs,
    subs: Vec<PushSubscription>,
}

#[derive(Default)]
struct AlertState {
    offline_since: HashMap<String, Instant>,
    offline_notified: HashSet<String>,
    /// Threshold alerts currently "fired" (won't repeat until re-armed), keyed device|ws|kind.
    fired: HashSet<String>,
    sustained: Sustained,
    /// Recent workstation messages, per workstation, for rate limiting.
    message_times: HashMap<String, VecDeque<Instant>>,
    targets: HashMap<String, Target>,
    targets_loaded: Option<Instant>,
}

pub async fn run(hub: Arc<Hub>, push: Arc<Push>, mut events: mpsc::UnboundedReceiver<AlertEvent>) {
    let mut state = AlertState::default();
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => state.handle(&hub, &push, event),
                None => return,
            },
            _ = tick.tick() => state.check_offline(&hub, &push),
        }
    }
}

fn gb(bytes: u64) -> String {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gb >= 100.0 { format!("{gb:.0} GB") } else { format!("{gb:.1} GB") }
}

pub(crate) fn minutes(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

impl AlertState {
    fn handle(&mut self, hub: &Arc<Hub>, push: &Arc<Push>, event: AlertEvent) {
        match event {
            AlertEvent::Refresh => self.targets_loaded = None,
            AlertEvent::Broadcast(note) => self.send_to(hub, push, None, |_| true, note),
            AlertEvent::WentOffline { id } => {
                self.offline_since.entry(id).or_insert_with(Instant::now);
            }
            AlertEvent::CameOnline { id } => {
                self.offline_since.remove(&id);
                if self.offline_notified.remove(&id) {
                    let name = hub.view(&id).map(|v| v.info.name).unwrap_or_else(|| "A workstation".into());
                    let note = PushNotification {
                        title: format!("{name} is back online"),
                        body: "It's connected to the hub again.".into(),
                        tag: Some(format!("presence:{id}")),
                        url: Some(format!("#/w/{id}")),
                    };
                    self.send_to(hub, push, Some(&id), |p| p.back_online, note);
                }
            }
            AlertEvent::Stats { id, stats } => self.check_thresholds(hub, push, &id, &stats),
            AlertEvent::ProcessExited { id, devices, name, ran_secs } => {
                let ws = hub.view(&id).map(|v| v.info.name).unwrap_or_else(|| "your workstation".into());
                let note = PushNotification {
                    title: format!("{name} finished on {ws}"),
                    body: ran_secs.map_or_else(|| "The process has ended.".into(), |s| format!("It ran for {}.", minutes(s))),
                    tag: None,
                    url: Some(format!("#/w/{id}")),
                };
                self.load_targets(hub);
                for device in devices {
                    self.send_to_device(hub, push, &device, note.clone());
                }
            }
            AlertEvent::Message { id, title, body, tag } => {
                let now = Instant::now();
                let times = self.message_times.entry(id.clone()).or_default();
                while times.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
                    times.pop_front();
                }
                if times.len() >= MESSAGES_PER_MINUTE {
                    tracing::warn!(workstation = %id, "dropping a message: too many this minute");
                    return;
                }
                times.push_back(now);
                let ws = hub.view(&id).map(|v| v.info.name).unwrap_or_else(|| "A workstation".into());
                let note = PushNotification {
                    title: format!("{ws}: {}", clip(&title, MAX_NOTIFY_TITLE)),
                    body: clip(&body, MAX_NOTIFY_BODY),
                    tag: tag.map(|t| format!("msg:{id}:{}", clip(&t, 40))),
                    url: Some(format!("#/w/{id}")),
                };
                self.send_to(hub, push, Some(&id), |p| p.messages, note);
            }
            AlertEvent::ToDevices { devices, note } => {
                self.load_targets(hub);
                for device in devices {
                    self.send_to_device(hub, push, &device, note.clone());
                }
            }
            AlertEvent::Test { device_id } => {
                let note = PushNotification {
                    title: "Notifications are working".into(),
                    body: "You'll get alerts about your workstations here.".into(),
                    tag: Some("test".into()),
                    url: Some("#/".into()),
                };
                self.targets_loaded = None;
                self.load_targets(hub);
                self.send_to_device(hub, push, &device_id, note);
            }
        }
    }

    fn check_offline(&mut self, hub: &Arc<Hub>, push: &Arc<Push>) {
        let due: Vec<String> = self
            .offline_since
            .iter()
            .filter(|(id, since)| since.elapsed() >= OFFLINE_GRACE && !self.offline_notified.contains(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            let Some(view) = hub.view(&id) else {
                self.offline_since.remove(&id);
                continue;
            };
            if view.presence == Presence::Online {
                self.offline_since.remove(&id);
                continue;
            }
            self.offline_notified.insert(id.clone());
            let body = match view.presence {
                Presence::ShutDown => "It shut down or its agent was closed.".to_string(),
                _ => "It stopped responding. It may be asleep, off, or disconnected.".to_string(),
            };
            let note = PushNotification {
                title: format!("{} is offline", view.info.name),
                body,
                tag: Some(format!("presence:{id}")),
                url: Some(format!("#/w/{id}")),
            };
            self.send_to(hub, push, Some(&id), |p| p.offline, note);
        }
    }

    fn check_thresholds(&mut self, hub: &Arc<Hub>, push: &Arc<Push>, id: &str, stats: &Stats) {
        self.load_targets(hub);
        let name = hub.view(id).map(|v| v.info.name).unwrap_or_else(|| "A workstation".into());
        let devices: Vec<(String, AlertPrefs)> =
            self.targets.iter().map(|(d, t)| (d.clone(), t.prefs.clone())).collect();

        for (device, all_prefs) in devices {
            if !all_prefs.wants(id) {
                continue;
            }
            // This workstation's own rules, or this phone's defaults.
            let prefs = all_prefs.rules(id);
            // Disks
            for disk in &stats.disks {
                if disk.total_bytes == 0 {
                    continue;
                }
                let used = 100.0 * (disk.total_bytes - disk.available_bytes.min(disk.total_bytes)) as f64
                    / disk.total_bytes as f64;
                let key = format!("{device}|{id}|disk|{}", disk.mount);
                let threshold = f64::from(prefs.disk_full_percent);
                if prefs.disk_full && used >= threshold {
                    if self.fired.insert(key) {
                        let note = PushNotification {
                            title: format!("{name}: disk {} is {:.0}% full", disk.mount, used),
                            body: format!("{} free of {}.", gb(disk.available_bytes), gb(disk.total_bytes)),
                            tag: Some(format!("disk:{id}:{}", disk.mount)),
                            url: Some(format!("#/w/{id}")),
                        };
                        self.send_to_device(hub, push, &device, note);
                    }
                } else if !prefs.disk_full || used < threshold - 2.0 {
                    self.fired.remove(&key);
                }
            }
            // Battery
            if let Some(b) = &stats.battery {
                let key = format!("{device}|{id}|battery");
                let threshold = f32::from(prefs.battery_low_percent);
                if prefs.battery_low && !b.plugged_in && b.percent <= threshold {
                    if self.fired.insert(key) {
                        let note = PushNotification {
                            title: format!("{name} battery is low ({:.0}%)", b.percent),
                            body: "It isn't plugged in.".into(),
                            tag: Some(format!("battery:{id}")),
                            url: Some(format!("#/w/{id}")),
                        };
                        self.send_to_device(hub, push, &device, note);
                    }
                } else if b.plugged_in || b.percent > threshold + 5.0 || !prefs.battery_low {
                    self.fired.remove(&key);
                }
            }
            let now = Instant::now();
            let url = Some(format!("#/w/{id}"));
            // Sustained CPU
            let threshold = f32::from(prefs.high_cpu_percent);
            let fire = self.sustained.update(
                &format!("{device}|{id}|cpu"),
                now,
                prefs.high_cpu && stats.cpu_percent >= threshold,
                !prefs.high_cpu || stats.cpu_percent < threshold - 10.0,
                Duration::from_secs(u64::from(prefs.high_cpu_minutes) * 60),
            );
            if fire {
                let note = PushNotification {
                    title: format!("{name} CPU has been above {}% for {} min", prefs.high_cpu_percent, prefs.high_cpu_minutes),
                    body: format!("Right now it's at {:.0}%.", stats.cpu_percent),
                    tag: Some(format!("cpu:{id}")),
                    url: url.clone(),
                };
                self.send_explained(hub, push, &device, id, note);
            }
            // Sustained memory
            if let Some(mem) = mem_percent(stats) {
                let threshold = f64::from(prefs.high_mem_percent);
                let fire = self.sustained.update(
                    &format!("{device}|{id}|mem"),
                    now,
                    prefs.high_mem && mem >= threshold,
                    !prefs.high_mem || mem < threshold - 5.0,
                    Duration::from_secs(u64::from(prefs.high_mem_minutes) * 60),
                );
                if fire {
                    let note = PushNotification {
                        title: format!("{name} memory is {mem:.0}% full"),
                        body: format!(
                            "{} of {} in use for over {} min.",
                            gb(stats.mem_used_bytes),
                            gb(stats.mem_total_bytes),
                            prefs.high_mem_minutes
                        ),
                        tag: Some(format!("mem:{id}")),
                        url: url.clone(),
                    };
                    self.send_explained(hub, push, &device, id, note);
                }
            }
            // Sustained temperature (the hottest sensor)
            let hot = hottest(stats);
            let threshold = f32::from(prefs.high_temp_c);
            let celsius = hot.as_ref().map_or(0.0, |h| h.1);
            let fire = self.sustained.update(
                &format!("{device}|{id}|temp"),
                now,
                prefs.high_temp && hot.is_some() && celsius >= threshold,
                !prefs.high_temp || hot.is_none() || celsius < threshold - 5.0,
                Duration::from_secs(u64::from(prefs.high_temp_minutes) * 60),
            );
            if fire && let Some((sensor, c)) = hot {
                let note = PushNotification {
                    title: format!("{name} is running hot: {c:.0} °C"),
                    body: format!("{sensor} has been at {}+ °C for over {} min.", prefs.high_temp_c, prefs.high_temp_minutes),
                    tag: Some(format!("temp:{id}")),
                    url,
                };
                self.send_explained(hub, push, &device, id, note);
            }
        }
    }

    /// Re-read which phones want notifications (cached briefly; stats arrive every 2 s).
    fn load_targets(&mut self, hub: &Hub) {
        if self.targets_loaded.is_some_and(|t| t.elapsed() < PREFS_CACHE) {
            return;
        }
        let subs = match hub.store.subscriptions() {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("couldn't read push subscriptions: {e:#}");
                return;
            }
        };
        let mut targets: HashMap<String, Target> = HashMap::new();
        for sub in subs {
            let entry = targets.entry(sub.device_id.clone()).or_insert_with(|| Target {
                prefs: hub.store.prefs(&sub.device_id).unwrap_or_default(),
                subs: Vec::new(),
            });
            entry.subs.push(sub);
        }
        self.targets = targets;
        self.targets_loaded = Some(Instant::now());
    }

    /// Notify every phone whose settings want this (and haven't muted the workstation).
    fn send_to(
        &mut self,
        hub: &Arc<Hub>,
        push: &Arc<Push>,
        workstation: Option<&str>,
        wants: impl Fn(&AlertRules) -> bool,
        note: PushNotification,
    ) {
        self.load_targets(hub);
        let subs: Vec<PushSubscription> = self
            .targets
            .values()
            .filter(|t| match workstation {
                Some(w) => t.prefs.wants(w) && wants(t.prefs.rules(w)),
                None => wants(&t.prefs.defaults),
            })
            .flat_map(|t| t.subs.clone())
            .collect();
        deliver(hub.clone(), push.clone(), subs, note);
    }

    /// Send a CPU, memory or temperature alert, with Claude's read of the likely cause as its
    /// text when Claude may look (the usual text if it can't say in time).
    fn send_explained(&mut self, hub: &Arc<Hub>, push: &Arc<Push>, device: &str, workstation: &str, note: PushNotification) {
        if !hub.assistant.explains_alerts(hub, workstation) {
            return self.send_to_device(hub, push, device, note);
        }
        let subs = self.targets.get(device).map(|t| t.subs.clone()).unwrap_or_default();
        if subs.is_empty() {
            return;
        }
        let (hub, push, workstation) = (hub.clone(), push.clone(), workstation.to_string());
        tokio::spawn(async move {
            let mut note = note;
            let key = note.tag.clone().unwrap_or_else(|| note.title.clone());
            if let Some(why) = hub.assistant.explain_alert(&hub, &key, &workstation, &note.title, &note.body).await {
                note.body = clip(&why, MAX_NOTIFY_BODY);
            }
            deliver(hub, push, subs, note);
        });
    }

    fn send_to_device(&mut self, hub: &Arc<Hub>, push: &Arc<Push>, device: &str, note: PushNotification) {
        let subs = self.targets.get(device).map(|t| t.subs.clone()).unwrap_or_default();
        deliver(hub.clone(), push.clone(), subs, note);
    }
}

/// Send in the background; forget subscriptions the push service says are gone.
fn deliver(hub: Arc<Hub>, push: Arc<Push>, subs: Vec<PushSubscription>, note: PushNotification) {
    if subs.is_empty() {
        return;
    }
    tracing::info!(title = %note.title, phones = subs.len(), "sending push notification");
    tokio::spawn(async move {
        for sub in subs {
            match push.send(&sub, &note).await {
                Ok(()) => {}
                Err(SendError::Gone) => {
                    tracing::info!("push subscription expired; removing it");
                    let _ = hub.store.remove_subscription(&sub.endpoint, None);
                }
                Err(SendError::Other(e)) => tracing::warn!("push failed: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly_units() {
        assert_eq!(gb(333 * 1024 * 1024 * 1024), "333 GB");
        assert_eq!(gb(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
        assert_eq!(minutes(42), "42 s");
        assert_eq!(minutes(12 * 60 + 5), "12 min");
        assert_eq!(minutes(3 * 3600 + 120), "3 h 2 min");
    }

    #[test]
    fn sustained_fires_once_after_the_wait_and_rearms() {
        let mut s = Sustained::default();
        let t0 = Instant::now();
        let wait = Duration::from_secs(60);
        let at = |secs| t0 + Duration::from_secs(secs);
        assert!(!s.update("k", at(0), true, false, wait), "not yet");
        assert!(!s.update("k", at(30), true, false, wait));
        assert!(s.update("k", at(61), true, false, wait), "fires after a minute");
        assert!(!s.update("k", at(90), true, false, wait), "only once");
        // Dipping just under the line (not far enough to re-arm) doesn't fire again.
        assert!(!s.update("k", at(100), false, false, wait));
        assert!(!s.update("k", at(200), true, false, wait));
        // Clearly back to normal re-arms; the next episode waits again.
        assert!(!s.update("k", at(300), false, true, wait));
        assert!(!s.update("k", at(310), true, false, wait));
        assert!(s.update("k", at(371), true, false, wait));
    }

    #[test]
    fn hottest_reading_ignores_nonsense() {
        let mut stats = Stats::default();
        assert!(hottest(&stats).is_none());
        stats.temps = vec![
            wsm_protocol::TempReading { label: "CPU".into(), celsius: 71.0 },
            wsm_protocol::TempReading { label: "Bogus".into(), celsius: 255.0 },
        ];
        stats.gpus = vec![wsm_protocol::GpuStats {
            name: "RTX".into(),
            utilization_percent: Some(10.0),
            mem_used_bytes: None,
            mem_total_bytes: None,
            temperature_c: Some(83.5),
        }];
        assert_eq!(hottest(&stats), Some(("RTX".into(), 83.5)));
    }

    #[test]
    fn finished_command_reads_naturally() {
        let run = wsm_protocol::CommandRun {
            id: 3,
            workstation_id: "w".into(),
            name: "Backup".into(),
            started_ms: 0,
            finished_ms: Some(125_000),
            output: Some(wsm_protocol::CommandOutput { exit_code: Some(2), output: "copying\nno space left\n\n".into(), timed_out: false }),
            lost: false,
        };
        let note = command_finished_note("Thunderbolt", &run);
        assert_eq!(note.title, "❌ Backup failed (exit code 2) on Thunderbolt");
        assert_eq!(note.body, "Took 2 min. no space left");
    }

    #[test]
    fn long_messages_are_clipped() {
        assert_eq!(clip("  hi  ", 10), "hi");
        assert_eq!(clip("abcdefghij", 5), "abcd…");
    }
}

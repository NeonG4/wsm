//! Looking after workstations: stats history for charts, drive health and OS updates (checked
//! every few hours, with a push when something needs attention), disks filling up fast, and the
//! file tools behind them (what's using space, following a log).

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use wsm_protocol::{AgentToHub, Checkup, FileTail, FolderSizes, HubToAgent, Presence, now_ms};

use crate::alerts::AlertEvent;
use crate::api::{ApiError, require_device, require_workstation, unexpected};
use crate::state::Hub;
use crate::store::MinuteStats;

/// How often each workstation gets a checkup.
const EVERY_MS: u64 = 6 * 3600 * 1000;
const TICK: Duration = Duration::from_secs(10 * 60);
/// Checking for updates goes online and can be slow.
const SLOW: Duration = Duration::from_secs(130);
/// A disk that grows this much in a week (and at least [`GROWTH_SHARE`] of its size) is worth a push.
const GROWTH_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const GROWTH_SHARE: f64 = 0.05;
const DAY_MS: u64 = 86_400_000;

fn checkup_key(id: &str) -> String {
    format!("checkup.{id}")
}

fn cached(hub: &Hub, id: &str) -> Option<Checkup> {
    hub.store.kv_get(&checkup_key(id)).ok().flatten().and_then(|s| serde_json::from_str(&s).ok())
}

fn require_stats(hub: &Hub, id: &str) -> Result<(), ApiError> {
    if !require_workstation(hub, id)?.capabilities.stats.can_read() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Stats are turned off on this workstation"));
    }
    Ok(())
}

fn require_files(hub: &Hub, id: &str) -> Result<(), ApiError> {
    if !require_workstation(hub, id)?.capabilities.files.can_read() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Files are turned off on this workstation"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct HistoryQuery {
    #[serde(default = "day")]
    hours: u64,
    /// Minutes per point (default: about 300 points).
    #[serde(default)]
    bucket: Option<u64>,
}

fn day() -> u64 {
    24
}

#[derive(Serialize)]
pub struct HistoryAnswer {
    bucket_minutes: u64,
    points: Vec<MinuteStats>,
}

/// Minutes per point for a range: about 300 points, at least one minute, at most 2000 points.
fn bucket_for(hours: u64, asked: Option<u64>) -> u64 {
    let minutes = hours * 60;
    let wanted = asked.unwrap_or(minutes / 300).max(1);
    wanted.max(minutes.div_ceil(2000)).min(24 * 60)
}

/// `GET /api/workstations/{id}/history?hours=24`.
pub async fn history(State(hub): State<Arc<Hub>>, Path(id): Path<String>, Query(q): Query<HistoryQuery>, headers: HeaderMap) -> Result<Json<HistoryAnswer>, ApiError> {
    require_device(&hub, &headers)?;
    require_stats(&hub, &id)?;
    let hours = q.hours.clamp(1, crate::history::KEEP_DAYS * 24);
    let bucket = bucket_for(hours, q.bucket);
    let since = (now_ms() / 60_000).saturating_sub(hours * 60);
    let points = hub.store.stats_history(&id, since, bucket)?;
    Ok(Json(HistoryAnswer { bucket_minutes: bucket, points }))
}

// ---------------------------------------------------------------------------------------------
// Files: tail and sizes
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct TailQuery {
    path: String,
    #[serde(default)]
    from: Option<u64>,
}

/// `GET /api/workstations/{id}/files/tail?path=…&from=…`.
pub async fn tail(State(hub): State<Arc<Hub>>, Path(id): Path<String>, Query(q): Query<TailQuery>, headers: HeaderMap) -> Result<Json<FileTail>, ApiError> {
    require_device(&hub, &headers)?;
    require_files(&hub, &id)?;
    match hub.request(&id, |request_id| HubToAgent::TailFile { request_id, path: q.path, from: q.from }).await? {
        AgentToHub::TailResult { result: Ok(t), .. } => Ok(Json(t)),
        AgentToHub::TailResult { result: Err(e), .. } => Err(ApiError::new(StatusCode::CONFLICT, e)),
        other => Err(unexpected(other)),
    }
}

#[derive(Deserialize)]
pub struct SizesQuery {
    #[serde(default)]
    path: String,
}

/// `GET /api/workstations/{id}/files/sizes?path=…`: what's using the space.
pub async fn sizes(State(hub): State<Arc<Hub>>, Path(id): Path<String>, Query(q): Query<SizesQuery>, headers: HeaderMap) -> Result<Json<FolderSizes>, ApiError> {
    require_device(&hub, &headers)?;
    require_files(&hub, &id)?;
    match hub.request_with_timeout(&id, |request_id| HubToAgent::FolderSizes { request_id, path: q.path }, Duration::from_secs(45)).await? {
        AgentToHub::SizesResult { result: Ok(s), .. } => Ok(Json(s)),
        AgentToHub::SizesResult { result: Err(e), .. } => Err(ApiError::new(StatusCode::CONFLICT, e)),
        other => Err(unexpected(other)),
    }
}

// ---------------------------------------------------------------------------------------------
// Checkups
// ---------------------------------------------------------------------------------------------

/// A disk that filled up noticeably over the last week.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiskGrowth {
    pub mount: String,
    /// Used space now minus a week ago (negative: freed).
    pub week_bytes: i64,
    pub free_bytes: u64,
    pub total_bytes: u64,
    /// Over the line for a push.
    pub notable: bool,
}

/// Growth per disk over (up to) the last 7 days.
pub fn disk_growth(hub: &Hub, id: &str) -> Vec<DiskGrowth> {
    let today = now_ms() / DAY_MS;
    let days = hub.store.disk_days(id, today.saturating_sub(7)).unwrap_or_default();
    let mut mounts: Vec<&str> = days.iter().map(|d| d.mount.as_str()).collect();
    mounts.sort();
    mounts.dedup();
    mounts
        .into_iter()
        .filter_map(|m| {
            let of: Vec<_> = days.iter().filter(|d| d.mount == m).collect();
            let (first, last) = (of.first()?, of.last()?);
            (last.day > first.day).then(|| {
                let week_bytes = last.used_bytes as i64 - first.used_bytes as i64;
                DiskGrowth {
                    mount: m.to_string(),
                    week_bytes,
                    free_bytes: last.total_bytes.saturating_sub(last.used_bytes),
                    total_bytes: last.total_bytes,
                    notable: week_bytes > 0
                        && week_bytes as u64 >= GROWTH_BYTES.max((last.total_bytes as f64 * GROWTH_SHARE) as u64),
                }
            })
        })
        .collect()
}

#[derive(Serialize)]
pub struct CheckupAnswer {
    checkup: Option<Checkup>,
    growth: Vec<DiskGrowth>,
}

/// `GET /api/workstations/{id}/checkup`: the last checkup (and disk growth).
pub async fn get_checkup(State(hub): State<Arc<Hub>>, Path(id): Path<String>, headers: HeaderMap) -> Result<Json<CheckupAnswer>, ApiError> {
    require_device(&hub, &headers)?;
    require_stats(&hub, &id)?;
    Ok(Json(CheckupAnswer { checkup: cached(&hub, &id), growth: disk_growth(&hub, &id) }))
}

/// `POST /api/workstations/{id}/checkup`: check now.
pub async fn run_checkup(State(hub): State<Arc<Hub>>, Path(id): Path<String>, headers: HeaderMap) -> Result<Json<CheckupAnswer>, ApiError> {
    require_device(&hub, &headers)?;
    require_stats(&hub, &id)?;
    if require_workstation(&hub, &id)?.presence != Presence::Online {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "the workstation is offline"));
    }
    let checkup = check(&hub, &id).await;
    Ok(Json(CheckupAnswer { checkup: Some(checkup), growth: disk_growth(&hub, &id) }))
}

fn reason(e: crate::state::RequestError) -> String {
    ApiError::from(e).1.into_owned()
}

/// Ask a workstation about its drives and updates, keep the answer, and push about anything
/// new that needs attention.
pub async fn check(hub: &Hub, id: &str) -> Checkup {
    let (drives, updates) = tokio::join!(
        hub.request_with_timeout(id, |request_id| HubToAgent::GetDrives { request_id }, SLOW),
        hub.request_with_timeout(id, |request_id| HubToAgent::GetOsUpdates { request_id }, SLOW),
    );
    let (drives, drives_error) = match drives {
        Ok(AgentToHub::DrivesResult { result: Ok(d), .. }) => (Some(d), None),
        Ok(AgentToHub::DrivesResult { result: Err(e), .. }) | Ok(AgentToHub::Error { message: e, .. }) => (None, Some(e)),
        Ok(_) => (None, Some("unexpected answer".into())),
        Err(e) => (None, Some(reason(e))),
    };
    let (updates, updates_error) = match updates {
        Ok(AgentToHub::UpdatesResult { result: Ok(u), .. }) => (Some(u), None),
        Ok(AgentToHub::UpdatesResult { result: Err(e), .. }) | Ok(AgentToHub::Error { message: e, .. }) => (None, Some(e)),
        Ok(_) => (None, Some("unexpected answer".into())),
        Err(e) => (None, Some(reason(e))),
    };
    let checkup = Checkup { checked_ms: now_ms(), drives, drives_error, updates, updates_error };
    let before = cached(hub, id);
    for (title, body) in news(before.as_ref(), &checkup) {
        hub.alert(AlertEvent::Message { id: id.to_string(), title, body, tag: Some(format!("checkup:{id}")) });
    }
    let _ = hub.store.kv_set(&checkup_key(id), &serde_json::to_string(&checkup).unwrap_or_default());
    checkup
}

/// What's newly wrong since the last checkup: (title, body) for each push.
fn news(before: Option<&Checkup>, now: &Checkup) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let troubled = |c: Option<&Checkup>| -> Vec<String> {
        c.and_then(|c| c.drives.as_ref()).map(|d| d.iter().filter_map(|d| d.trouble()).collect()).unwrap_or_default()
    };
    let old = troubled(before);
    for t in troubled(Some(now)) {
        if !old.contains(&t) {
            out.push(("⚠️ Drive needs attention".to_string(), format!("{t}. Back up what matters on it.")));
        }
    }
    let reboot = |c: Option<&Checkup>| c.and_then(|c| c.updates.as_ref()).is_some_and(|u| u.reboot_required);
    if reboot(Some(now)) && !reboot(before) {
        out.push(("🔄 Restart needed".to_string(), "Installed updates are waiting for a restart. You can schedule one from the app.".to_string()));
    }
    out
}

fn gb(bytes: u64) -> String {
    format!("{:.0} GB", bytes as f64 / 1e9)
}

/// Push once a week per disk that's filling up fast.
fn check_growth(hub: &Hub, id: &str) {
    for g in disk_growth(hub, id).into_iter().filter(|g| g.notable) {
        let key = format!("growth-alert.{id}.{}", g.mount);
        let last: u64 = hub.store.kv_get(&key).ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0);
        if now_ms().saturating_sub(last) < 7 * DAY_MS {
            continue;
        }
        let _ = hub.store.kv_set(&key, &now_ms().to_string());
        hub.alert(AlertEvent::Message {
            id: id.to_string(),
            title: format!("💽 {} is filling up", g.mount),
            body: format!("{} more used than a week ago; {} free of {}.", gb(g.week_bytes as u64), gb(g.free_bytes), gb(g.total_bytes)),
            tag: Some(format!("growth:{id}:{}", g.mount)),
        });
    }
}

/// Every so often: give each online workstation that's due a checkup.
pub async fn run(hub: Arc<Hub>) {
    // Let workstations connect first.
    tokio::time::sleep(Duration::from_secs(120)).await;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        for w in hub.snapshot() {
            if w.presence != Presence::Online || !w.capabilities.stats.can_read() {
                continue;
            }
            let id = w.info.id;
            check_growth(&hub, &id);
            if cached(&hub, &id).is_none_or(|c| now_ms().saturating_sub(c.checked_ms) >= EVERY_MS) {
                check(&hub, &id).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_protocol::{DriveHealth, OsUpdates};

    fn checkup(healthy: bool, reboot: bool) -> Checkup {
        Checkup {
            checked_ms: 1,
            drives: Some(vec![DriveHealth {
                name: "Disk 0".into(),
                media: None,
                size_bytes: None,
                healthy: Some(healthy),
                status: if healthy { "Healthy".into() } else { "Unhealthy".into() },
                wear_percent: None,
                temperature_c: None,
                power_on_hours: None,
            }]),
            drives_error: None,
            updates: Some(OsUpdates { source: "x".into(), pending: vec![], count: 0, reboot_required: reboot, note: None }),
            updates_error: None,
        }
    }

    #[test]
    fn only_new_problems_are_pushed() {
        assert!(news(None, &checkup(true, false)).is_empty());
        let first = news(Some(&checkup(true, false)), &checkup(false, true));
        assert_eq!(first.len(), 2);
        assert!(first[0].1.contains("Disk 0 reports a problem"));
        assert!(news(Some(&checkup(false, true)), &checkup(false, true)).is_empty(), "already told");
    }

    #[test]
    fn buckets_stay_within_limits() {
        assert_eq!(bucket_for(1, None), 1);
        assert_eq!(bucket_for(24, None), 4);
        assert_eq!(bucket_for(24 * 14, None), 67);
        assert_eq!(bucket_for(24 * 14, Some(1)), 11, "no more than 2000 points");
        assert_eq!(bucket_for(24 * 7, Some(15)), 15);
    }

    #[test]
    fn disk_growth_over_the_week() {
        let hub = Hub::new(crate::HubConfig::default(), crate::Store::open_in_memory().unwrap());
        let today = now_ms() / DAY_MS;
        let gib = 1024 * 1024 * 1024u64;
        for (day, used) in [(today - 6, 100 * gib), (today - 2, 110 * gib), (today, 125 * gib)] {
            hub.store.set_disk_day("w", &crate::store::DiskDay { day, mount: "C:\\".into(), used_bytes: used, total_bytes: 500 * gib }).unwrap();
        }
        hub.store.set_disk_day("w", &crate::store::DiskDay { day: today, mount: "D:\\".into(), used_bytes: gib, total_bytes: 2 * gib }).unwrap();
        let g = disk_growth(&hub, "w");
        assert_eq!(g.len(), 1, "a disk with one day has no growth yet");
        assert_eq!((g[0].week_bytes, g[0].notable), ((25 * gib) as i64, true));
        assert_eq!(g[0].free_bytes, 375 * gib);
    }
}

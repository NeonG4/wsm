//! Plain-text routes for iOS Shortcuts and Siri, under `/api/s/…`.
//!
//! Every answer is a short sentence Siri can read out ("Locked Thunderbolt."), including
//! errors. Workstations are named the way you'd say them: "thunderbolt", "lightning bolt".
//! Callers use a Shortcuts key (or the app's token); the same switches and Face ID rules as
//! the app apply, with "allow risky actions" on the key standing in for Face ID.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use wsm_protocol::{Control, Presence, WorkstationView, now_ms};

use crate::api::{self, ApiError};
use crate::state::Hub;

/// A sentence for Siri to say.
pub struct Say(StatusCode, String);

impl IntoResponse for Say {
    fn into_response(self) -> Response {
        (self.0, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], self.1).into_response()
    }
}

impl From<ApiError> for Say {
    fn from(e: ApiError) -> Self {
        let mut text = e.1.into_owned();
        if let Some(first) = text.get(0..1) {
            text = first.to_uppercase() + &text[1..];
        }
        if !text.ends_with(['.', '!', '?']) {
            text.push('.');
        }
        Say(e.0, text)
    }
}

fn ok(text: impl Into<String>) -> Result<Say, Say> {
    Ok(Say(StatusCode::OK, text.into()))
}

/// Lowercase letters and digits only: "Lightning-Bolt.local" → "lightningboltlocal".
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Find a workstation by id, name or hostname, as typed or spoken.
pub fn find_workstation(all: &[WorkstationView], spoken: &str) -> Result<WorkstationView, String> {
    let want = squash(spoken);
    if want.is_empty() {
        return Err("Which workstation?".into());
    }
    if let Some(w) = all.iter().find(|w| w.info.id == spoken) {
        return Ok(w.clone());
    }
    let exact: Vec<_> = all.iter().filter(|w| squash(&w.info.name) == want || squash(&w.info.hostname) == want).collect();
    let candidates = if exact.is_empty() {
        all.iter().filter(|w| squash(&w.info.name).starts_with(&want) || squash(&w.info.hostname).starts_with(&want)).collect()
    } else {
        exact
    };
    match candidates.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!(
            "I don't know a workstation called {spoken}. There's {}.",
            all.iter().map(|w| w.info.name.as_str()).collect::<Vec<_>>().join(", ")
        )),
        many => Err(format!(
            "Which one: {}?",
            many.iter().map(|w| w.info.name.as_str()).collect::<Vec<_>>().join(" or ")
        )),
    }
}

fn ago(ms: u64) -> String {
    let secs = now_ms().saturating_sub(ms) / 1000;
    match secs {
        0..120 => "a minute ago".into(),
        120..3600 => format!("{} minutes ago", secs / 60),
        3600..7200 => "an hour ago".into(),
        7200..172_800 => format!("{} hours ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

/// "Thunderbolt is online. CPU 12%, memory 41%, hottest sensor 61 °C."
pub fn describe(w: &WorkstationView) -> String {
    let name = &w.info.name;
    match w.presence {
        Presence::Online => {}
        Presence::ShutDown if w.last_seen_ms > 0 => return format!("{name} is off. It shut down {}.", ago(w.last_seen_ms)),
        _ if w.last_seen_ms > 0 => return format!("{name} is offline. It was last seen {}.", ago(w.last_seen_ms)),
        _ => return format!("{name} is offline."),
    }
    let mut parts = Vec::new();
    if let Some(s) = w.stats.as_ref().filter(|_| w.capabilities.stats.can_read()) {
        parts.push(format!("CPU {:.0}%", s.cpu_percent));
        if s.mem_total_bytes > 0 {
            parts.push(format!("memory {:.0}%", 100.0 * s.mem_used_bytes as f64 / s.mem_total_bytes as f64));
        }
        let hottest = s
            .temps
            .iter()
            .map(|t| t.celsius)
            .chain(s.gpus.iter().filter_map(|g| g.temperature_c))
            .filter(|c| c.is_finite() && *c > 0.0 && *c < 150.0)
            .fold(None::<f32>, |a, c| Some(a.map_or(c, |a| a.max(c))));
        if let Some(c) = hottest {
            parts.push(format!("hottest sensor {c:.0} °C"));
        }
        if let Some(b) = &s.battery {
            parts.push(format!("battery {:.0}%{}", b.percent, if b.charging { " and charging" } else { "" }));
        }
    }
    let mut text = format!("{name} is online.");
    if !parts.is_empty() {
        let mut list = parts.join(", ");
        if let Some(first) = list.get(0..1) {
            list = first.to_uppercase() + &list[1..];
        }
        text.push_str(&format!(" {list}."));
    }
    if let Some(p) = &w.pending_power {
        let mins = p.at_ms.saturating_sub(now_ms()).div_ceil(60_000);
        text.push_str(&format!(" It will {} in {mins} minutes.", if p.restart { "restart" } else { "shut down" }));
    }
    text
}

pub async fn status_all(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Say, Say> {
    api::require_device(&hub, &headers)?;
    let all = hub.snapshot();
    if all.is_empty() {
        return ok("No workstations have connected yet.");
    }
    ok(all.iter().map(describe).collect::<Vec<_>>().join(" "))
}

pub async fn status_one(State(hub): State<Arc<Hub>>, Path(ws): Path<String>, headers: HeaderMap) -> Result<Say, Say> {
    api::require_device(&hub, &headers)?;
    if let Some((_, members)) = crate::groups::resolve(&hub, &ws) {
        return ok(members.iter().map(describe).collect::<Vec<_>>().join(" "));
    }
    let w = find_workstation(&hub.snapshot(), &ws).map_err(|e| Say(StatusCode::NOT_FOUND, e))?;
    ok(describe(&w))
}

#[derive(Deserialize, Default)]
pub struct ActionQuery {
    /// For shutdown/restart: minutes to wait.
    #[serde(default)]
    minutes: Option<u32>,
    /// For volume: 0–100.
    #[serde(default)]
    percent: Option<u8>,
}

/// The control for a spoken action name, and what to say once it's done.
fn control_for(action: &str, q: &ActionQuery, name: &str) -> Option<(Control, String)> {
    let delay = q.minutes.unwrap_or(0).min(24 * 60) * 60;
    let in_minutes = |verb: &str| match q.minutes.unwrap_or(0) {
        0 => format!("{name} is {verb} now."),
        1 => format!("{name} will {} in 1 minute.", verb.trim_end_matches("ing")),
        m => format!("{name} will {} in {m} minutes.", verb.trim_end_matches("ing")),
    };
    Some(match action {
        "lock" => (Control::Lock, format!("Locked {name}.")),
        "display_off" | "screen_off" => (Control::DisplayOff, format!("Turned {name}'s display off.")),
        "sleep" => (Control::Sleep, format!("{name} is going to sleep.")),
        "hibernate" => (Control::Hibernate, format!("{name} is hibernating.")),
        "sign_out" => (Control::SignOut, format!("Signing out of {name}.")),
        "shutdown" | "shut_down" => {
            let text = match q.minutes.unwrap_or(0) {
                0 => format!("{name} is shutting down."),
                1 => format!("{name} will shut down in 1 minute."),
                m => format!("{name} will shut down in {m} minutes."),
            };
            (Control::Shutdown { delay_secs: delay }, text)
        }
        "restart" => (Control::Restart { delay_secs: delay }, in_minutes("restarting")),
        "cancel_shutdown" | "cancel" => (Control::CancelShutdown, format!("Cancelled the shutdown or restart on {name}.")),
        "play_pause" | "play" | "pause" => (Control::MediaPlayPause, "Done.".into()),
        "next" => (Control::MediaNext, "Skipped.".into()),
        "previous" => (Control::MediaPrevious, "Went back.".into()),
        "mute" | "unmute" => (Control::ToggleMute, "Done.".into()),
        "volume_up" => (Control::VolumeUp, "Turned it up.".into()),
        "volume_down" => (Control::VolumeDown, "Turned it down.".into()),
        "volume" => {
            let p = q.percent?.min(100);
            (Control::SetVolume { percent: p }, format!("Volume on {name} set to {p}%."))
        }
        _ => return None,
    })
}

pub async fn action(
    State(hub): State<Arc<Hub>>,
    Path((ws, action)): Path<(String, String)>,
    Query(q): Query<ActionQuery>,
    headers: HeaderMap,
) -> Result<Say, Say> {
    let device = api::require_device(&hub, &headers)?;
    let action = action.to_lowercase().replace('-', "_");
    // "Lock everything", "mute the desks": a group (or all) instead of one workstation.
    if let Some((label, members)) = crate::groups::resolve(&hub, &ws) {
        return group_action(&hub, &device, &label, &members, &action, &q).await;
    }
    let w = find_workstation(&hub.snapshot(), &ws).map_err(|e| Say(StatusCode::NOT_FOUND, e))?;
    let name = w.info.name.clone();
    if action == "status" {
        return ok(describe(&w));
    }
    if action == "wake" {
        if w.presence == Presence::Online {
            return ok(format!("{name} is already on."));
        }
        api::perform_wake(&hub, &device, &w.info.id).await?;
        return ok(format!("Sent the wake signal to {name}. Give it a minute."));
    }
    if action == "volume" && q.percent.is_none() {
        return Err(Say(StatusCode::BAD_REQUEST, "Add ?percent= with a number from 0 to 100.".into()));
    }
    let Some((control, said)) = control_for(&action, &q, &name) else {
        return Err(Say(StatusCode::NOT_FOUND, format!("I don't know how to {}.", action.replace('_', " "))));
    };
    if w.presence != Presence::Online {
        return Err(Say(StatusCode::SERVICE_UNAVAILABLE, format!("{name} is offline.")));
    }
    api::perform_control(&hub, &device, &w.info.id, control).await?;
    ok(said)
}

/// `POST /api/s/{ws}/run/{command}?branch=main`: query parameters fill the command's
/// `{{parameters}}`.
/// What to say after doing `action` on several workstations: "Locked" + their names.
fn group_verb(action: &str) -> &'static str {
    match action {
        "lock" => "Locked",
        "display_off" | "screen_off" => "Turned the display off on",
        "sleep" => "Put to sleep:",
        "hibernate" => "Hibernating:",
        "sign_out" => "Signed out of",
        "shutdown" | "shut_down" => "Shutting down",
        "restart" => "Restarting",
        "cancel_shutdown" | "cancel" => "Cancelled the shutdown on",
        "volume" => "Set the volume on",
        _ => "Done on",
    }
}

async fn group_action(hub: &Hub, device: &crate::store::Device, label: &str, members: &[WorkstationView], action: &str, q: &ActionQuery) -> Result<Say, Say> {
    if members.is_empty() {
        return ok(format!("There are no workstations in {label}."));
    }
    if action == "status" {
        return ok(members.iter().map(describe).collect::<Vec<_>>().join(" "));
    }
    if action == "wake" {
        let mut woke = Vec::new();
        for w in members.iter().filter(|w| w.presence != Presence::Online && !w.info.is_primary) {
            if api::perform_wake(hub, device, &w.info.id).await.is_ok() {
                woke.push(w.info.name.clone());
            }
        }
        return ok(if woke.is_empty() { "Everything there is already on (or can't be woken).".to_string() } else { format!("Sent the wake signal to {}.", woke.join(", ")) });
    }
    let Some((control, _)) = control_for(action, q, label) else {
        return Err(Say(StatusCode::NOT_FOUND, format!("I don't know how to {}.", action.replace('_', " "))));
    };
    let outcomes = crate::groups::control_all(hub, device, members, &control).await?;
    ok(crate::groups::summarize(group_verb(action), &outcomes))
}

/// `GET /api/s/widget`: a compact summary for Home Screen widgets (Scriptable, Widgy…), as
/// JSON, or `?format=text` for one line per workstation.
pub async fn widget(State(hub): State<Arc<Hub>>, Query(q): Query<WidgetQuery>, headers: HeaderMap) -> Result<Response, Say> {
    let device = api::require_device(&hub, &headers)?;
    let all = hub.snapshot();
    let rows: Vec<serde_json::Value> = all
        .iter()
        .map(|w| {
            let s = w.stats.as_ref().filter(|_| w.capabilities.stats.can_read() && w.presence == Presence::Online);
            let hottest = s.and_then(|s| {
                s.temps.iter().map(|t| t.celsius).chain(s.gpus.iter().filter_map(|g| g.temperature_c)).filter(|c| c.is_finite() && *c > 0.0 && *c < 150.0).reduce(f32::max)
            });
            serde_json::json!({
                "id": w.info.id,
                "name": w.info.name,
                "online": w.presence == Presence::Online,
                "cpu": s.map(|s| s.cpu_percent.round()),
                "mem": s.filter(|s| s.mem_total_bytes > 0).map(|s| (100.0 * s.mem_used_bytes as f64 / s.mem_total_bytes as f64).round()),
                "temp": hottest.map(f32::round),
                "battery": s.and_then(|s| s.battery.as_ref()).map(|b| b.percent.round()),
                "charging": s.and_then(|s| s.battery.as_ref()).map(|b| b.charging),
                "last_seen_ms": w.last_seen_ms,
                "away": hub.claude.is_away(&w.info.id),
            })
        })
        .collect();
    let claude_code = crate::claude_remote::waiting_count(&hub);
    let confirmations = if device.via_key.is_none() { hub.assistant.pending_for(&device.id).len() } else { 0 };
    if q.format.as_deref() == Some("text") {
        let mut lines: Vec<String> = rows
            .iter()
            .map(|r| {
                if r["online"] != true {
                    return format!("{}: offline", r["name"].as_str().unwrap_or("?"));
                }
                let mut parts = Vec::new();
                if let Some(c) = r["cpu"].as_f64() { parts.push(format!("CPU {c:.0}%")); }
                if let Some(m) = r["mem"].as_f64() { parts.push(format!("RAM {m:.0}%")); }
                if let Some(t) = r["temp"].as_f64() { parts.push(format!("{t:.0}°C")); }
                if let Some(b) = r["battery"].as_f64() { parts.push(format!("🔋{b:.0}%")); }
                format!("{}: {}", r["name"].as_str().unwrap_or("?"), if parts.is_empty() { "online".into() } else { parts.join(" · ") })
            })
            .collect();
        if claude_code > 0 {
            lines.push(format!("Claude Code is waiting on you ({claude_code})"));
        }
        return Ok(Say(StatusCode::OK, lines.join("
")).into_response());
    }
    let online = rows.iter().filter(|r| r["online"] == true).count();
    Ok(axum::Json(serde_json::json!({
        "updated_ms": now_ms(),
        "online": online,
        "total": rows.len(),
        "waiting": { "claude_code": claude_code, "confirmations": confirmations },
        "workstations": rows,
    }))
    .into_response())
}

#[derive(Deserialize, Default)]
pub struct WidgetQuery {
    #[serde(default)]
    format: Option<String>,
}

pub async fn run_command(
    State(hub): State<Arc<Hub>>,
    Path((ws, command)): Path<(String, String)>,
    Query(args): Query<std::collections::BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Result<Say, Say> {
    let device = api::require_device(&hub, &headers)?;
    let w = find_workstation(&hub.snapshot(), &ws).map_err(|e| Say(StatusCode::NOT_FOUND, e))?;
    if w.presence != Presence::Online {
        return Err(Say(StatusCode::SERVICE_UNAVAILABLE, format!("{} is offline.", w.info.name)));
    }
    let run = api::start_command_for(&hub, &device, &w.info.id, &command, args).await?;
    ok(format!("Started {} on {}. You'll get a notification when it's done.", run.name, w.info.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_protocol::{Capabilities, Os, WorkstationInfo};

    fn ws(id: &str, name: &str, host: &str) -> WorkstationView {
        WorkstationView {
            info: WorkstationInfo {
                id: id.into(),
                name: name.into(),
                hostname: host.into(),
                os: Os::Windows,
                os_version: String::new(),
                arch: String::new(),
                agent_version: String::new(),
                is_primary: false,
                mac_addresses: vec![],
            },
            capabilities: Capabilities::default(),
            presence: Presence::Online,
            last_seen_ms: 0,
            stats: None,
            pending_power: None,
        }
    }

    #[test]
    fn finds_workstations_the_way_you_say_them() {
        let all = vec![ws("a1", "Thunderbolt", "THUNDERBOLT"), ws("b2", "Lightning-Bolt.local", "lightning-bolt")];
        assert_eq!(find_workstation(&all, "thunderbolt").unwrap().info.id, "a1");
        assert_eq!(find_workstation(&all, "Lightning Bolt").unwrap().info.id, "b2");
        assert_eq!(find_workstation(&all, "thunder").unwrap().info.id, "a1", "a unique start is enough");
        assert_eq!(find_workstation(&all, "b2").unwrap().info.id, "b2");
        assert!(find_workstation(&all, "zeus").unwrap_err().contains("Thunderbolt"));
        let twins = vec![ws("a", "Desk", "d1"), ws("b", "Desk 2", "d2")];
        assert_eq!(find_workstation(&twins, "desk").unwrap().info.id, "a", "an exact name wins over a prefix");
        assert!(find_workstation(&twins, "de").unwrap_err().starts_with("Which one"));
    }

    #[test]
    fn actions_and_what_siri_says() {
        let q = ActionQuery { minutes: Some(10), percent: None };
        let (c, said) = control_for("shutdown", &q, "Thunderbolt").unwrap();
        assert_eq!(c, Control::Shutdown { delay_secs: 600 });
        assert_eq!(said, "Thunderbolt will shut down in 10 minutes.");
        let (c, said) = control_for("restart", &ActionQuery::default(), "Thunderbolt").unwrap();
        assert_eq!(c, Control::Restart { delay_secs: 0 });
        assert_eq!(said, "Thunderbolt is restarting now.");
        let (_, said) = control_for("restart", &ActionQuery { minutes: Some(5), percent: None }, "T").unwrap();
        assert_eq!(said, "T will restart in 5 minutes.");
        assert_eq!(control_for("volume", &ActionQuery { minutes: None, percent: Some(150) }, "T").unwrap().0, Control::SetVolume { percent: 100 });
        assert!(control_for("volume", &ActionQuery::default(), "T").is_none());
        assert!(control_for("launch_missiles", &ActionQuery::default(), "T").is_none());
    }

    #[test]
    fn status_reads_naturally() {
        let mut w = ws("a", "Thunderbolt", "t");
        w.stats = Some(wsm_protocol::Stats {
            cpu_percent: 12.4,
            mem_used_bytes: 41,
            mem_total_bytes: 100,
            temps: vec![wsm_protocol::TempReading { label: "CPU".into(), celsius: 61.2 }],
            ..Default::default()
        });
        assert_eq!(describe(&w), "Thunderbolt is online. CPU 12%, memory 41%, hottest sensor 61 °C.");
        w.presence = Presence::Lost;
        assert_eq!(describe(&w), "Thunderbolt is offline.");
    }

    #[test]
    fn errors_become_sentences() {
        let Say(code, text) = ApiError::new(StatusCode::FORBIDDEN, "power controls are turned off").into();
        assert_eq!(code, StatusCode::FORBIDDEN);
        assert_eq!(text, "Power controls are turned off.");
    }
}

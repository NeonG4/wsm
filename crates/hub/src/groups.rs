//! Workstation groups ("Desks", "Servers") and doing one thing on many at once: "lock
//! everything", "mute the desks". `all` is always there. Siri understands group names too.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use wsm_protocol::{Control, ControlGroup, Presence, WorkstationView};

use crate::api::{ApiError, perform_control, require_device, require_face_id, require_phone};
use crate::state::Hub;

const KEY: &str = "groups";
pub const MAX_GROUPS: usize = 20;
const MAX_NAME: usize = 40;
/// Words that mean every workstation.
const ALL: [&str; 6] = ["all", "everything", "everyone", "allofthem", "allcomputers", "allworkstations"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub workstation_ids: Vec<String>,
}

pub fn load(hub: &Hub) -> Vec<Group> {
    hub.store.kv_get(KEY).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Lowercase letters and digits only, the way names are matched when spoken.
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn validate(groups: &mut [Group], known: &[String]) -> Result<(), String> {
    if groups.len() > MAX_GROUPS {
        return Err(format!("at most {MAX_GROUPS} groups"));
    }
    let mut names = std::collections::HashSet::new();
    for g in groups.iter_mut() {
        g.name = g.name.trim().to_string();
        let key = squash(&g.name);
        if key.is_empty() || g.name.chars().count() > MAX_NAME {
            return Err("each group needs a name (up to 40 characters)".into());
        }
        if ALL.contains(&key.as_str()) {
            return Err(format!("“{}” is taken: it already means every workstation", g.name));
        }
        if !names.insert(key) {
            return Err(format!("two groups are called “{}”", g.name));
        }
        if g.id.is_empty() || g.id.len() > 40 {
            g.id = crate::store::Store::new_id();
        }
        g.workstation_ids.retain(|id| known.contains(id));
        g.workstation_ids.sort();
        g.workstation_ids.dedup();
    }
    Ok(())
}

/// `GET /api/groups`.
pub async fn list(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Result<Json<Vec<Group>>, ApiError> {
    require_device(&hub, &headers)?;
    Ok(Json(load(&hub)))
}

/// `PUT /api/groups`: replace them all.
pub async fn save(State(hub): State<Arc<Hub>>, headers: HeaderMap, Json(mut groups): Json<Vec<Group>>) -> Result<Json<Vec<Group>>, ApiError> {
    require_phone(&hub, &headers)?;
    let known: Vec<String> = hub.snapshot().into_iter().map(|w| w.info.id).collect();
    validate(&mut groups, &known).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    hub.store.kv_set(KEY, &serde_json::to_string(&groups).unwrap_or_default())?;
    Ok(Json(groups))
}

/// The workstations a spoken or typed name stands for: "all", a group, or none.
pub fn resolve(hub: &Hub, name: &str) -> Option<(String, Vec<WorkstationView>)> {
    let key = squash(name);
    let all = hub.snapshot();
    if ALL.contains(&key.as_str()) || name == "all" {
        return Some(("every workstation".into(), all));
    }
    let g = load(hub).into_iter().find(|g| g.id == name || squash(&g.name) == key)?;
    let members = all.into_iter().filter(|w| g.workstation_ids.contains(&w.info.id)).collect();
    Some((g.name, members))
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub id: String,
    pub name: String,
    pub ok: bool,
    /// Why not: "offline", "turned off there", the agent's error.
    pub message: Option<String>,
}

/// Do one control on every workstation in a group (the online ones; the rest are reported).
pub async fn control_all(hub: &Hub, device: &crate::store::Device, members: &[WorkstationView], control: &Control) -> Result<Vec<Outcome>, ApiError> {
    if control.group() == ControlGroup::Power {
        // Ask for Face ID once, up front, not halfway through.
        require_face_id(hub, device)?;
    }
    let mut out = Vec::new();
    for w in members {
        let (ok, message) = if w.presence != Presence::Online {
            (false, Some("offline".to_string()))
        } else if !control.allowed_by(&w.capabilities) {
            (false, Some("turned off there".to_string()))
        } else {
            match perform_control(hub, device, &w.info.id, control.clone()).await {
                Ok(()) => (true, None),
                Err(e) => (false, Some(e.1.into_owned())),
            }
        };
        out.push(Outcome { id: w.info.id.clone(), name: w.info.name.clone(), ok, message });
    }
    Ok(out)
}

/// `POST /api/groups/{id}/control` (`all` for every workstation).
pub async fn control(State(hub): State<Arc<Hub>>, Path(id): Path<String>, headers: HeaderMap, Json(control): Json<Control>) -> Result<Json<Vec<Outcome>>, ApiError> {
    let device = require_device(&hub, &headers)?;
    control.validate().map_err(|m| ApiError::new(StatusCode::BAD_REQUEST, m))?;
    let (_, members) = resolve(&hub, &id).ok_or(ApiError::new(StatusCode::NOT_FOUND, "no such group"))?;
    Ok(Json(control_all(&hub, &device, &members, &control).await?))
}

/// "Locked Thunderbolt and Lightning Bolt. Desk PC is offline."
pub fn summarize(done: &str, outcomes: &[Outcome]) -> String {
    let names = |list: Vec<&str>| match list.as_slice() {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let ok: Vec<&str> = outcomes.iter().filter(|o| o.ok).map(|o| o.name.as_str()).collect();
    let mut text = if ok.is_empty() { "Nothing was done.".to_string() } else { format!("{done} {}.", names(ok)) };
    for o in outcomes.iter().filter(|o| !o.ok) {
        text.push_str(&format!(" {}: {}.", o.name, o.message.as_deref().unwrap_or("didn't work")));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_are_checked_and_tidied() {
        let known = vec!["a".to_string(), "b".to_string()];
        let mut ok = vec![Group { id: String::new(), name: " Desks ".into(), workstation_ids: vec!["b".into(), "a".into(), "a".into(), "gone".into()] }];
        validate(&mut ok, &known).unwrap();
        assert_eq!(ok[0].name, "Desks");
        assert_eq!(ok[0].workstation_ids, ["a", "b"]);
        assert!(!ok[0].id.is_empty());
        let mut taken = vec![Group { id: "x".into(), name: "Everything".into(), workstation_ids: vec![] }];
        assert!(validate(&mut taken, &known).is_err());
        let mut twins = vec![
            Group { id: "1".into(), name: "Desks".into(), workstation_ids: vec![] },
            Group { id: "2".into(), name: "desks!".into(), workstation_ids: vec![] },
        ];
        assert!(validate(&mut twins, &known).is_err());
    }

    #[test]
    fn names_and_all_resolve() {
        let hub = Hub::new(crate::HubConfig::default(), crate::Store::open_in_memory().unwrap());
        hub.connect_for_tests("a", "Thunderbolt", Default::default());
        hub.connect_for_tests("b", "Lightning Bolt", Default::default());
        hub.store.kv_set(KEY, &serde_json::to_string(&[Group { id: "g1".into(), name: "Desks".into(), workstation_ids: vec!["b".into()] }]).unwrap()).unwrap();
        assert_eq!(resolve(&hub, "everything").unwrap().1.len(), 2);
        let (name, members) = resolve(&hub, "desks").unwrap();
        assert_eq!((name.as_str(), members.len(), members[0].info.name.as_str()), ("Desks", 1, "Lightning Bolt"));
        assert!(resolve(&hub, "thunderbolt").is_none(), "a workstation isn't a group");
    }

    #[test]
    fn outcomes_read_naturally() {
        let o = |name: &str, ok: bool, m: Option<&str>| Outcome { id: name.into(), name: name.into(), ok, message: m.map(str::to_string) };
        assert_eq!(
            summarize("Locked", &[o("Thunderbolt", true, None), o("Lightning Bolt", true, None), o("Desk", false, Some("offline"))]),
            "Locked Thunderbolt and Lightning Bolt. Desk: offline."
        );
        assert_eq!(summarize("Locked", &[o("Desk", false, Some("offline"))]), "Nothing was done. Desk: offline.");
    }
}

//! Push alerts: what each phone wants to hear about, and what a notification carries.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Most workstations a phone keeps its own alert rules for.
const MAX_WORKSTATION_RULES: usize = 100;

/// What to be alerted about, for one workstation (or the defaults for the rest).
/// Every field has a default so older phones keep working.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertRules {
    /// A workstation stopped responding or shut down (after a short grace period).
    pub offline: bool,
    /// …and when it comes back.
    pub back_online: bool,
    pub disk_full: bool,
    /// Alert when any disk is at least this full (percent used).
    pub disk_full_percent: u8,
    pub battery_low: bool,
    /// Alert when on battery at or below this charge.
    pub battery_low_percent: u8,
    pub high_cpu: bool,
    pub high_cpu_percent: u8,
    /// …sustained for this many minutes.
    pub high_cpu_minutes: u8,
    pub high_mem: bool,
    /// Alert when memory use stays at or above this percent…
    pub high_mem_percent: u8,
    /// …for this many minutes.
    pub high_mem_minutes: u8,
    pub high_temp: bool,
    /// Alert when the hottest sensor (CPU, board or GPU) stays at or above this…
    pub high_temp_c: u8,
    /// …for this many minutes.
    pub high_temp_minutes: u8,
    /// Messages sent from a workstation (`wsm notify`, `wsm done`, scripts, Claude Code hooks).
    pub messages: bool,
}

/// One phone's alert settings: rules per workstation, defaults for the others, and which
/// workstations it doesn't want to hear about at all.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertPrefs {
    /// Rules for workstations without their own (also the shape older phones send).
    #[serde(flatten)]
    pub defaults: AlertRules,
    /// Workstation ids this phone doesn't want any alerts about.
    pub muted: Vec<String>,
    /// Rules for particular workstations, by id.
    pub workstations: BTreeMap<String, AlertRules>,
}

impl Default for AlertRules {
    fn default() -> Self {
        Self {
            offline: true,
            back_online: true,
            disk_full: true,
            disk_full_percent: 90,
            battery_low: true,
            battery_low_percent: 15,
            high_cpu: false,
            high_cpu_percent: 90,
            high_cpu_minutes: 5,
            high_mem: true,
            high_mem_percent: 90,
            high_mem_minutes: 2,
            high_temp: true,
            high_temp_c: 95,
            high_temp_minutes: 1,
            messages: true,
        }
    }
}

impl AlertRules {
    /// Clamp thresholds into sensible ranges (they come from phones).
    pub fn sanitized(mut self) -> Self {
        self.disk_full_percent = self.disk_full_percent.clamp(50, 99);
        self.battery_low_percent = self.battery_low_percent.clamp(5, 50);
        self.high_cpu_percent = self.high_cpu_percent.clamp(50, 100);
        self.high_cpu_minutes = self.high_cpu_minutes.clamp(1, 60);
        self.high_mem_percent = self.high_mem_percent.clamp(50, 99);
        self.high_mem_minutes = self.high_mem_minutes.clamp(1, 60);
        self.high_temp_c = self.high_temp_c.clamp(50, 110);
        self.high_temp_minutes = self.high_temp_minutes.clamp(1, 60);
        self
    }
}

impl AlertPrefs {
    /// Clamp everything into sensible ranges (it comes from phones).
    pub fn sanitized(mut self) -> Self {
        self.defaults = self.defaults.sanitized();
        self.muted.truncate(MAX_WORKSTATION_RULES);
        self.workstations = std::mem::take(&mut self.workstations)
            .into_iter()
            .filter(|(id, _)| !id.is_empty() && id.len() <= 64)
            .take(MAX_WORKSTATION_RULES)
            .map(|(id, r)| (id, r.sanitized()))
            .collect();
        self
    }

    /// Does this phone want alerts about this workstation at all?
    pub fn wants(&self, workstation_id: &str) -> bool {
        !self.muted.iter().any(|m| m == workstation_id)
    }

    /// The rules for one workstation: its own, or the defaults.
    pub fn rules(&self, workstation_id: &str) -> &AlertRules {
        self.workstations.get(workstation_id).unwrap_or(&self.defaults)
    }
}

/// The JSON payload of a push message; the phone's service worker turns it into a notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushNotification {
    pub title: String,
    pub body: String,
    /// Notifications with the same tag replace each other (e.g. "offline:<id>").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Where tapping the notification takes you inside the app, e.g. "#/w/<id>".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_prefs_fill_defaults() {
        let p: AlertPrefs = serde_json::from_str(r#"{"high_cpu":true}"#).unwrap();
        assert!(p.defaults.high_cpu && p.defaults.offline);
        assert_eq!(p.defaults.disk_full_percent, 90);
        assert!(p.workstations.is_empty());
    }

    #[test]
    fn thresholds_are_clamped() {
        let r = AlertRules { disk_full_percent: 5, high_cpu_minutes: 0, ..Default::default() }.sanitized();
        assert_eq!(r.disk_full_percent, 50);
        assert_eq!(r.high_cpu_minutes, 1);
        let mut p = AlertPrefs::default();
        p.workstations.insert("ws".into(), AlertRules { high_temp_c: 200, high_mem_percent: 10, ..Default::default() });
        let p = p.sanitized();
        assert_eq!(p.workstations["ws"].high_temp_c, 110);
        assert_eq!(p.workstations["ws"].high_mem_percent, 50);
    }

    #[test]
    fn older_phones_get_the_new_alerts() {
        let p: AlertPrefs = serde_json::from_str(r#"{"offline":false}"#).unwrap();
        assert!(p.defaults.high_mem && p.defaults.high_temp && p.defaults.messages);
        assert!(!p.defaults.offline);
    }

    #[test]
    fn each_workstation_can_have_its_own_rules() {
        let json = r#"{"offline":true,"high_temp_c":95,"muted":["c"],
            "workstations":{"laptop":{"high_temp_c":100,"offline":false}}}"#;
        let p: AlertPrefs = serde_json::from_str(json).unwrap();
        assert_eq!(p.rules("laptop").high_temp_c, 100);
        assert!(!p.rules("laptop").offline);
        assert!(p.rules("laptop").messages, "unset fields take their defaults");
        assert_eq!(p.rules("desktop").high_temp_c, 95, "others use the phone's defaults");
        assert!(!p.wants("c") && p.wants("laptop"));
        // Round-trips in the same shape (defaults flat, so older hubs still read them).
        let back: AlertPrefs = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back, p);
        assert!(serde_json::to_value(&p).unwrap().get("high_temp_c").is_some());
    }
}

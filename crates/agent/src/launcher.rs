//! Open apps from the phone.
//!
//! The phone can only launch something from the list this module builds (Start menu apps on
//! Windows, the Applications folders on macOS, `.desktop` entries on Linux). It never runs an
//! arbitrary path or command.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use wsm_protocol::LaunchableApp;

/// The app list changes rarely and takes about a second to build on Windows.
const CACHE_FOR: Duration = Duration::from_secs(10 * 60);

/// Start-menu clutter that isn't an app anyone wants to open from a phone.
const NOISE: &[&str] = &["uninstall", "readme", "read me", "release notes", "help", "documentation", "website", "license"];

pub struct Launcher {
    cache: Mutex<Option<(Instant, Vec<LaunchableApp>)>>,
}

impl Launcher {
    pub fn new() -> Self {
        Self { cache: Mutex::new(None) }
    }

    /// Blocking (about a second on Windows when the cache is cold).
    pub fn list(&self) -> Result<Vec<LaunchableApp>, String> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, apps)) = cache.as_ref()
            && at.elapsed() < CACHE_FOR
        {
            return Ok(apps.clone());
        }
        let apps = clean(imp::list()?);
        *cache = Some((Instant::now(), apps.clone()));
        Ok(apps)
    }

    /// Open the app with this id. Returns its name.
    pub fn launch(&self, id: &str) -> Result<String, String> {
        let app = self
            .list()?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or_else(|| "that app isn't in this workstation's app list".to_string())?;
        imp::launch(&app)?;
        Ok(app.name)
    }
}

/// Drop clutter and duplicates, sort by name.
fn clean(mut apps: Vec<LaunchableApp>) -> Vec<LaunchableApp> {
    apps.retain(|a| {
        let lower = a.name.to_lowercase();
        !a.name.trim().is_empty() && !NOISE.iter().any(|n| lower.contains(n))
    });
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    apps
}

#[cfg(windows)]
mod imp {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use serde::Deserialize;

    use super::*;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[derive(Deserialize)]
    struct StartApp {
        #[serde(rename = "Name")]
        name: Option<String>,
        #[serde(rename = "AppID")]
        app_id: Option<String>,
    }

    pub fn list() -> Result<Vec<LaunchableApp>, String> {
        let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
                      Get-StartApps | Select-Object Name, AppID | ConvertTo-Json -Compress";
        let out = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("couldn't list apps: {e}"))?;
        if !out.status.success() {
            return Err("couldn't list apps (Get-StartApps failed)".into());
        }
        parse(&out.stdout)
    }

    pub(super) fn parse(json: &[u8]) -> Result<Vec<LaunchableApp>, String> {
        // ConvertTo-Json emits a bare object when there's exactly one app.
        let value: serde_json::Value = serde_json::from_slice(json).map_err(|e| format!("unexpected app list: {e}"))?;
        let items: Vec<StartApp> = match value {
            serde_json::Value::Array(_) => serde_json::from_value(value),
            other => serde_json::from_value(serde_json::Value::Array(vec![other])),
        }
        .map_err(|e| format!("unexpected app list: {e}"))?;
        Ok(items
            .into_iter()
            .filter_map(|a| Some(LaunchableApp { id: a.app_id?, name: a.name? }))
            .collect())
    }

    pub fn launch(app: &LaunchableApp) -> Result<(), String> {
        // The id came from Get-StartApps, so shell:AppsFolder can resolve it.
        // explorer.exe's exit code is meaningless here; only a failure to start counts.
        Command::new("explorer.exe")
            .arg(format!(r"shell:AppsFolder\{}", app.id))
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("couldn't open {}: {e}", app.name))
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    pub fn list() -> Result<Vec<LaunchableApp>, String> {
        let mut dirs = vec![
            std::path::PathBuf::from("/Applications"),
            std::path::PathBuf::from("/Applications/Utilities"),
            std::path::PathBuf::from("/System/Applications"),
            std::path::PathBuf::from("/System/Applications/Utilities"),
        ];
        if let Some(home) = directories::BaseDirs::new() {
            dirs.push(home.home_dir().join("Applications"));
        }
        let mut apps = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "app") {
                    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    apps.push(LaunchableApp { id: path.to_string_lossy().into_owned(), name });
                }
            }
        }
        Ok(apps)
    }

    pub fn launch(app: &LaunchableApp) -> Result<(), String> {
        let status = std::process::Command::new("open").args(["-a", &app.id]).status().map_err(|e| e.to_string())?;
        status.success().then_some(()).ok_or_else(|| format!("couldn't open {}", app.name))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::*;

    pub fn list() -> Result<Vec<LaunchableApp>, String> {
        let mut dirs = vec![
            std::path::PathBuf::from("/usr/share/applications"),
            std::path::PathBuf::from("/usr/local/share/applications"),
            std::path::PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        ];
        if let Some(home) = directories::BaseDirs::new() {
            dirs.push(home.data_dir().join("applications"));
        }
        let mut apps = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.extension().is_some_and(|e| e == "desktop") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else { continue };
                if let Some(name) = desktop_name(&text) {
                    let id = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    apps.push(LaunchableApp { id, name });
                }
            }
        }
        Ok(apps)
    }

    /// The Name= of a visible application entry.
    fn desktop_name(text: &str) -> Option<String> {
        let mut in_entry = false;
        let mut name = None;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_entry = line == "[Desktop Entry]";
                continue;
            }
            if !in_entry {
                continue;
            }
            match line.split_once('=') {
                Some(("Name", v)) if name.is_none() => name = Some(v.to_string()),
                Some(("NoDisplay" | "Hidden", "true")) => return None,
                Some(("Type", t)) if t != "Application" => return None,
                _ => {}
            }
        }
        name
    }

    pub fn launch(app: &LaunchableApp) -> Result<(), String> {
        std::process::Command::new("gtk-launch")
            .arg(&app.id)
            .spawn()
            .map(|_| ())
            .map_err(|_| "gtk-launch isn't available to open apps".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> LaunchableApp {
        LaunchableApp { id: id.into(), name: name.into() }
    }

    #[test]
    fn clutter_removed_and_sorted() {
        let apps = clean(vec![
            app("2", "Zoom"),
            app("1", "Uninstall Zoom"),
            app("3", "arduino IDE"),
            app("4", "Zoom"),
            app("5", "Program Help"),
        ]);
        let names: Vec<_> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["arduino IDE", "Zoom"]);
    }

    #[test]
    fn launching_only_from_the_list() {
        let l = Launcher::new();
        *l.cache.lock().unwrap() = Some((Instant::now(), vec![app("known", "Known")]));
        assert!(l.launch(r"C:\Windows\System32\cmd.exe").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn parses_get_start_apps_json() {
        let many = br#"[{"Name":"Access","AppID":"Microsoft.Office.MSACCESS.EXE.15"},{"Name":"X","AppID":null}]"#;
        assert_eq!(imp::parse(many).unwrap(), vec![app("Microsoft.Office.MSACCESS.EXE.15", "Access")]);
        let one = br#"{"Name":"Arduino IDE","AppID":"cc.arduino.IDE2"}"#;
        assert_eq!(imp::parse(one).unwrap().len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn lists_start_menu_apps_here() {
        // Reads the Start menu only; launches nothing.
        let apps = Launcher::new().list().unwrap();
        assert!(apps.len() > 5, "found {}", apps.len());
    }
}

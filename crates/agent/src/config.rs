//! Agent configuration, stored as TOML in the OS config directory:
//! - Windows: `%APPDATA%\wsm\Workstation Manager\config\config.toml`
//! - macOS:   `~/Library/Application Support/dev.wsm.Workstation-Manager/config.toml`
//! - Linux:   `~/.config/workstationmanager/config.toml`

use std::path::PathBuf;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use wsm_protocol::{Capabilities, DEFAULT_HUB_PORT};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Hosts the hub in-process.
    Primary,
    /// Connects to a hub running elsewhere.
    Secondary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Stable workstation id, generated on first run.
    pub id: String,
    /// Display name shown on the phone.
    pub name: String,
    pub role: Role,
    /// WebSocket URL of the hub. The primary uses localhost.
    pub hub_url: String,
    /// Agent token from joining the hub (secondary only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default)]
    pub capabilities: Capabilities,
    /// Hub settings, used only on the primary.
    #[serde(default)]
    pub hub: HubSettings,
    /// Commands phones may run by name (only these).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<wsm_protocol::SavedCommand>,
    /// The workstation mesh (direct links between workstations, and from phones).
    #[serde(default)]
    pub mesh: MeshSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MeshSettings {
    /// Take part in the mesh (on by default; the hub link keeps working either way).
    pub enabled: bool,
    /// Where peers and phones reach this workstation, e.g. `https://desk.tail1234.ts.net`.
    /// Detected from Tailscale when it publishes the mesh port.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Local port the mesh listens on when this workstation doesn't host the hub (the hub's
    /// port otherwise). Default 7420.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

impl Default for MeshSettings {
    fn default() -> Self {
        Self { enabled: true, endpoint: None, port: None }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HubSettings {
    /// HTTPS address phones use to reach the hub, e.g. `https://desk.tail1234.ts.net`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// Where the PWA is hosted, e.g. `https://workstations.pages.dev`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pwa_url: Option<String>,
    /// The watchdog Worker that alerts phones if this hub goes quiet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<wsm_hub::watchdog::WatchdogConfig>,
    /// Claude (the assistant), answered by Claude Code on this computer: on when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant: Option<wsm_hub::assistant::AssistantConfig>,
}

impl AgentConfig {
    fn new_default() -> Self {
        let name = sysinfo::System::host_name().unwrap_or_else(|_| "My Workstation".into());
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            role: Role::Primary,
            hub_url: format!("ws://127.0.0.1:{DEFAULT_HUB_PORT}/ws/agent"),
            token: None,
            capabilities: Capabilities::default(),
            hub: HubSettings::default(),
            commands: Vec::new(),
            mesh: MeshSettings::default(),
        }
    }

    fn dirs() -> anyhow::Result<directories::ProjectDirs> {
        directories::ProjectDirs::from("dev", "wsm", "Workstation Manager")
            .context("could not determine a config directory for this OS")
    }

    pub fn path() -> anyhow::Result<PathBuf> {
        Ok(Self::dirs()?.config_dir().join("config.toml"))
    }

    /// Where the hub keeps its database (paired phones, pairing codes).
    pub fn data_dir() -> anyhow::Result<PathBuf> {
        Ok(Self::dirs()?.data_dir().to_path_buf())
    }

    /// Load the config, creating it with defaults on first run.
    pub fn load_or_create() -> anyhow::Result<Self> {
        let path = Self::path()?;
        if path.exists() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            return toml::from_str(&text).with_context(|| format!("parsing {}", path.display()));
        }
        let config = Self::new_default();
        config.save()?;
        Ok(config)
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, toml::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_roundtrip_keeps_capabilities() {
        let mut c = AgentConfig::new_default();
        c.capabilities.terminal.write = true;
        c.capabilities.files = wsm_protocol::Access { read: true, write: true, ai_read: true, ai_write: false };
        c.hub.pwa_url = Some("https://example.pages.dev".into());
        let back: AgentConfig = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert_eq!(back.id, c.id);
        assert_eq!(back.capabilities, c.capabilities);
        assert_eq!(back.hub.pwa_url, c.hub.pwa_url);
    }

    #[test]
    fn missing_capabilities_section_uses_safe_defaults() {
        let c: AgentConfig = toml::from_str(
            r#"id = "x"
name = "n"
role = "secondary"
hub_url = "wss://hub/ws/agent""#,
        )
        .unwrap();
        assert!(!c.capabilities.terminal.any());
    }
}

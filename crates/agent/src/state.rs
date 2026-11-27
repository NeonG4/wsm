//! State shared by the hub connection, the local settings page and the tray.
//!
//! The settings page changes toggles and the name here; the connection watches for those
//! changes and tells the hub immediately, so the phone updates live.

use std::sync::Mutex;

use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use wsm_hub::assistant::AssistantConfig;
use wsm_hub::watchdog::WatchdogConfig;
use wsm_protocol::{AgentToHub, Capabilities, Os, Stats, WorkstationInfo};

use crate::config::{AgentConfig, Role};

pub const MAX_NAME_LEN: usize = 64;

pub struct AgentState {
    config: Mutex<AgentConfig>,
    caps: watch::Sender<Capabilities>,
    info: watch::Sender<WorkstationInfo>,
    watchdog: watch::Sender<Option<WatchdogConfig>>,
    assistant: watch::Sender<Option<AssistantConfig>>,
    /// Cancelled to shut the agent down (tray Quit, Ctrl-C).
    pub shutdown: CancellationToken,
    /// Per-run secret the local settings page must present.
    pub settings_token: String,
    /// Messages for the hub that don't answer a request (notifications, finished background
    /// commands). Queued while disconnected and sent once the connection is back.
    outbox: mpsc::UnboundedSender<AgentToHub>,
    outbox_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<AgentToHub>>,
    /// Claude Code hooks waiting for the phone (away mode).
    pub claude: crate::claude_remote::ClaudeRemote,
    /// Latest stats sample (`None` while stats are off).
    stats: watch::Sender<Option<Stats>>,
    /// This workstation's side of the mesh, once started.
    pub mesh: std::sync::OnceLock<std::sync::Arc<crate::mesh::MeshRuntime>>,
    /// The hub running in this process (primary only), once it's up.
    pub hub: std::sync::Arc<std::sync::OnceLock<std::sync::Weak<wsm_hub::Hub>>>,
}

pub fn workstation_info(config: &AgentConfig) -> WorkstationInfo {
    WorkstationInfo {
        id: config.id.clone(),
        name: config.name.clone(),
        hostname: sysinfo::System::host_name().unwrap_or_default(),
        os: Os::current(),
        os_version: sysinfo::System::long_os_version().unwrap_or_default(),
        arch: std::env::consts::ARCH.to_string(),
        agent_version: env!("CARGO_PKG_VERSION").to_string(),
        is_primary: config.role == Role::Primary,
        mac_addresses: mac_addresses(),
    }
}

/// MACs of real network adapters that have an IPv4 address (for Wake-on-LAN).
fn mac_addresses() -> Vec<String> {
    const VIRTUAL: &[&str] = &["virtual", "vethernet", "vmware", "vbox", "tailscale", "loopback", "docker", "wsl", "hyper-v", "bluetooth"];
    let Ok(networks) = sysinfo::Networks::new_with_refreshed_list() else { return Vec::new() };
    let mut macs: Vec<String> = networks
        .iter()
        .filter(|(name, data)| {
            let name = name.to_string_lossy().to_lowercase();
            !data.mac_address().is_unspecified()
                && !VIRTUAL.iter().any(|v| name.contains(v))
                && data.ip_networks().iter().any(|n| n.addr.is_ipv4() && !n.addr.is_loopback())
        })
        .map(|(_, data)| data.mac_address().to_string())
        .collect();
    macs.sort();
    macs.dedup();
    macs
}

impl AgentState {
    pub fn new(config: AgentConfig) -> Self {
        let caps = watch::Sender::new(config.capabilities.clone());
        let info = watch::Sender::new(workstation_info(&config));
        let watchdog = watch::Sender::new(config.hub.watchdog.clone());
        let assistant = watch::Sender::new(config.hub.assistant.clone());
        let (outbox, outbox_rx) = mpsc::unbounded_channel();
        Self {
            config: Mutex::new(config),
            caps,
            info,
            watchdog,
            assistant,
            shutdown: CancellationToken::new(),
            settings_token: uuid::Uuid::new_v4().simple().to_string(),
            outbox,
            outbox_rx: tokio::sync::Mutex::new(outbox_rx),
            claude: Default::default(),
            stats: watch::Sender::new(None),
            mesh: std::sync::OnceLock::new(),
            hub: Default::default(),
        }
    }

    pub fn stats(&self) -> watch::Receiver<Option<Stats>> {
        self.stats.subscribe()
    }

    pub fn set_stats(&self, stats: Option<Stats>) {
        self.stats.send_if_modified(|s| {
            let changed = stats.is_some() || s.is_some();
            *s = stats;
            changed
        });
    }

    /// Send something to the hub when connected (queued until then).
    pub fn to_hub(&self, msg: AgentToHub) {
        let _ = self.outbox.send(msg);
    }

    /// The connection takes this for as long as it's up.
    pub async fn hub_outbox(&self) -> tokio::sync::MutexGuard<'_, mpsc::UnboundedReceiver<AgentToHub>> {
        self.outbox_rx.lock().await
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, AgentConfig> {
        self.config.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn config(&self) -> AgentConfig {
        self.lock().clone()
    }

    pub fn capabilities(&self) -> watch::Receiver<Capabilities> {
        self.caps.subscribe()
    }

    pub fn info(&self) -> watch::Receiver<WorkstationInfo> {
        self.info.subscribe()
    }

    pub fn watchdog(&self) -> watch::Receiver<Option<WatchdogConfig>> {
        self.watchdog.subscribe()
    }

    pub fn assistant(&self) -> watch::Receiver<Option<AssistantConfig>> {
        self.assistant.subscribe()
    }

    /// Apply a change to the config, save it, and broadcast what changed.
    pub fn update(&self, change: impl FnOnce(&mut AgentConfig)) -> anyhow::Result<AgentConfig> {
        let updated = {
            let mut config = self.lock();
            let mut next = config.clone();
            change(&mut next);
            next.save()?;
            *config = next.clone();
            next
        };
        self.caps.send_if_modified(|c| {
            let changed = *c != updated.capabilities;
            *c = updated.capabilities.clone();
            changed
        });
        let info = workstation_info(&updated);
        self.info.send_if_modified(|i| {
            let changed = *i != info;
            *i = info;
            changed
        });
        let watchdog = updated.hub.watchdog.clone();
        self.watchdog.send_if_modified(|w| {
            let changed = *w != watchdog;
            *w = watchdog;
            changed
        });
        let assistant = updated.hub.assistant.clone();
        self.assistant.send_if_modified(|a| {
            let changed = *a != assistant;
            *a = assistant;
            changed
        });
        Ok(updated)
    }

    pub fn set_capabilities(&self, capabilities: Capabilities) -> anyhow::Result<()> {
        let capabilities = capabilities.normalize();
        let summary = wsm_protocol::FEATURES
            .iter()
            .map(|f| {
                let a = capabilities.get(f.key).copied().unwrap_or_default();
                let flag = |on: bool, c: char| if on { c } else { '-' };
                format!(
                    "{}={}{}{}{}",
                    f.key,
                    flag(a.read, 'r'),
                    flag(a.write, 'w'),
                    flag(a.ai_read, 'R'),
                    flag(a.ai_write, 'W')
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let hud = capabilities.hud.can_write();
        self.update(|c| c.capabilities = capabilities)?;
        tracing::info!("phone access changed: {summary}");
        crate::hud::set_allowed(hud);
        Ok(())
    }

    pub fn set_name(&self, name: &str) -> anyhow::Result<()> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "the name can't be empty");
        anyhow::ensure!(name.chars().count() <= MAX_NAME_LEN, "the name is too long (max {MAX_NAME_LEN})");
        self.update(|c| c.name = name.to_string())?;
        tracing::info!(%name, "workstation renamed");
        Ok(())
    }
}

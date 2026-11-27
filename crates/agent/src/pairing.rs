//! Pairing phones with the hub: `wsm pair`, `wsm devices`, `wsm revoke`, and the same
//! actions on the local settings page.
//!
//! These write straight to the hub database in this user's data directory, so the CLI works
//! whether or not the agent is running, and only this OS user can mint pairing codes.

use std::time::Duration;

use qrcode::QrCode;
use qrcode::render::{svg, unicode::Dense1x2};
use serde::Serialize;
use wsm_hub::{DB_FILE, Store};
use wsm_protocol::now_ms;

use crate::config::{AgentConfig, Role};
use crate::tailscale;

pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);
const DEV_PWA_URL: &str = "http://localhost:5173";

pub struct PairOptions {
    pub local: bool,
    pub pwa_url: Option<String>,
    pub hub_url: Option<String>,
}

/// Everything needed to show a pairing code to the user.
#[derive(Serialize)]
pub struct PairInfo {
    pub code: String,
    /// Link that opens the app with the hub address and code filled in.
    pub link: Option<String>,
    pub hub_url: Option<String>,
    pub expires_in_secs: u64,
}

impl PairInfo {
    pub fn qr_svg(&self) -> Option<String> {
        let link = self.link.as_ref()?;
        let qr = QrCode::new(link.as_bytes()).ok()?;
        Some(
            qr.render::<svg::Color>()
                .min_dimensions(220, 220)
                .dark_color(svg::Color("#000000"))
                .light_color(svg::Color("#ffffff"))
                .build(),
        )
    }
}

pub fn open_store() -> anyhow::Result<Store> {
    Store::open(&AgentConfig::data_dir()?.join(DB_FILE))
}

pub fn clean_url(url: &str) -> anyhow::Result<String> {
    let url = url.trim().trim_end_matches('/');
    anyhow::ensure!(
        url.starts_with("https://") || url.starts_with("http://localhost"),
        "'{url}' must start with https:// (iOS requires HTTPS for home-screen apps)"
    );
    Ok(url.to_string())
}

/// Percent-encode a URL for use as a query-string value.
fn encode_component(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn pair_link(pwa_url: &str, hub_url: Option<&str>, code: &str) -> String {
    match hub_url {
        Some(hub) => format!("{pwa_url}/#/pair?hub={}&code={code}", encode_component(hub)),
        None => format!("{pwa_url}/#/pair?code={code}"),
    }
}

/// Fill in the hub's tailnet address from Tailscale if it isn't known yet.
/// Returns true if the config changed and should be saved.
pub fn ensure_hub_url(config: &mut AgentConfig) -> anyhow::Result<bool> {
    if config.hub.public_url.is_some() {
        return Ok(false);
    }
    let ts = tailscale::status().ok_or_else(|| {
        anyhow::anyhow!(
            "couldn't find a running Tailscale. Start it, or pass --hub-url https://<machine>.<tailnet>.ts.net"
        )
    })?;
    if !ts.certs_enabled {
        tracing::warn!("HTTPS certificates aren't enabled for your tailnet; enable them under DNS in the Tailscale admin console");
    }
    config.hub.public_url = Some(ts.https_url);
    Ok(true)
}

/// Create a one-time code for this hub.
pub fn create_code(config: &AgentConfig, local: bool) -> anyhow::Result<PairInfo> {
    anyhow::ensure!(
        config.role == Role::Primary,
        "phones pair with the primary workstation (the one hosting the hub)"
    );
    let code = open_store()?.create_pairing_code(CODE_TTL)?;
    let link = if local {
        Some(pair_link(DEV_PWA_URL, None, &code))
    } else {
        config.hub.pwa_url.as_deref().map(|pwa| pair_link(pwa, config.hub.public_url.as_deref(), &code))
    };
    Ok(PairInfo {
        code,
        link,
        hub_url: if local { None } else { config.hub.public_url.clone() },
        expires_in_secs: CODE_TTL.as_secs(),
    })
}

/// `wsm pair`
pub fn pair(mut config: AgentConfig, opts: PairOptions) -> anyhow::Result<()> {
    let mut changed = false;
    if let Some(url) = &opts.pwa_url {
        config.hub.pwa_url = Some(clean_url(url)?);
        changed = true;
    }
    if let Some(url) = &opts.hub_url {
        config.hub.public_url = Some(clean_url(url)?);
        changed = true;
    }
    if !opts.local && ensure_hub_url(&mut config)? {
        println!("Detected hub address from Tailscale: {}", config.hub.public_url.as_deref().unwrap_or(""));
        changed = true;
    }
    if changed {
        config.save()?;
    }

    let info = create_code(&config, opts.local)?;
    println!();
    if let Some(link) = &info.link {
        let qr = QrCode::new(link.as_bytes())?;
        // Inverted so it reads correctly on a dark terminal background.
        let art = qr.render::<Dense1x2>().dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).build();
        println!("{art}");
        println!("Scan with your iPhone camera, or open:\n  {link}\n");
    } else {
        println!("No app address saved yet, so there's no QR code. Open the app and enter:");
        if let Some(hub) = &info.hub_url {
            println!("  Hub address:  {hub}");
        }
        println!("(Save the app's address with: wsm pair --pwa-url https://...)\n");
    }
    if let Some(hub) = &info.hub_url {
        println!("Hub address:  {}", hub.trim_start_matches("https://"));
    }
    println!("Pairing code: {}   (valid for {} minutes, works once)", info.code, CODE_TTL.as_secs() / 60);
    if !opts.local {
        println!("Your phone needs Tailscale switched on to reach the hub.");
    }
    println!("Tip: the tray icon's \"Pair a phone…\" shows this on a page instead.");
    Ok(())
}

fn ago(ms: u64) -> String {
    let secs = now_ms().saturating_sub(ms) / 1000;
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

pub fn list_devices() -> anyhow::Result<()> {
    let devices = open_store()?.list_devices()?;
    if devices.is_empty() {
        println!("No phones paired yet. Run `wsm pair` to add one.");
        return Ok(());
    }
    println!("{:<18} {:<24} {:<12} LAST SEEN", "ID", "NAME", "PAIRED");
    for d in devices {
        let seen = d.last_seen_ms.map(ago).unwrap_or_else(|| "never".into());
        println!("{:<18} {:<24} {:<12} {seen}", d.id, d.name, ago(d.created_ms));
    }
    Ok(())
}

pub fn revoke(id: &str) -> anyhow::Result<()> {
    let device = open_store()?.revoke_device(id)?;
    println!("Unpaired '{}' ({}). It will be disconnected within 30 seconds.", device.name, device.id);
    Ok(())
}

/// "thunderbolt.tail1.ts.net" / "https://thunderbolt.tail1.ts.net/" → "wss://thunderbolt.tail1.ts.net/ws/agent"
pub fn agent_ws_url(hub: &str) -> anyhow::Result<String> {
    let host = hub
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("wss://")
        .trim_end_matches('/')
        .trim_end_matches("/ws/agent");
    anyhow::ensure!(
        !host.is_empty() && !host.contains("://") && !host.contains(char::is_whitespace),
        "'{hub}' doesn't look like a hub address (e.g. thunderbolt.tail1234.ts.net)"
    );
    Ok(format!("wss://{host}/ws/agent"))
}

/// A join token for a new secondary, plus the command to run on it.
pub struct JoinInfo {
    pub name: String,
    pub command: String,
}

/// Create a join token on the primary (needs the hub's tailnet address for the command).
pub fn create_join(config: &mut AgentConfig, name: &str) -> anyhow::Result<(JoinInfo, bool)> {
    anyhow::ensure!(config.role == Role::Primary, "workstations are added on the primary (the one hosting the hub)");
    let changed = ensure_hub_url(config)?;
    let hub = config.hub.public_url.as_deref().unwrap_or_default().trim_start_matches("https://").to_string();
    let (record, token) = open_store()?.create_agent_token(name)?;
    Ok((JoinInfo { name: record.name, command: format!("wsm join {hub} {token}") }, changed))
}

/// `wsm add-workstation`
pub fn add_workstation(mut config: AgentConfig, name: &str) -> anyhow::Result<()> {
    let (join, changed) = create_join(&mut config, name)?;
    if changed {
        config.save()?;
    }
    println!("On {}, with Tailscale on, run:\n\n  {}\n", join.name, join.command);
    println!("(From the source folder: cargo run --release -p wsm-agent -- join …)");
    println!("Then start it with `wsm`. Remove it later from the settings page or `wsm workstations`.");
    Ok(())
}

/// `wsm join` (on a secondary)
pub fn join(mut config: AgentConfig, hub: &str, token: &str) -> anyhow::Result<()> {
    let token = token.trim();
    anyhow::ensure!(token.starts_with("wsma_"), "that isn't a workstation join token (they start with wsma_)");
    config.role = Role::Secondary;
    config.hub_url = agent_ws_url(hub)?;
    config.token = Some(token.to_string());
    config.save()?;
    println!("This workstation will connect to {} as a secondary.", config.hub_url);
    println!("Start it with `wsm` (or `cargo run --release -p wsm-agent`). Tailscale must be on.");
    Ok(())
}

/// `wsm workstations` (on the primary): list or remove joined workstations.
pub fn workstations(remove: Option<&str>) -> anyhow::Result<()> {
    let store = open_store()?;
    if let Some(id) = remove {
        anyhow::ensure!(store.revoke_agent_token(id)?, "no joined workstation has id {id}");
        println!("Removed. It can't reconnect unless it joins again.");
        return Ok(());
    }
    let tokens = store.agent_tokens()?;
    if tokens.is_empty() {
        println!("No secondary workstations yet. Add one with `wsm add-workstation <name>`.");
    }
    for t in tokens {
        println!("{:<14} {:<24} added {}", t.id, t.name, ago(t.created_ms));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_addresses_become_agent_urls() {
        let want = "wss://thunderbolt.tail1.ts.net/ws/agent";
        for input in ["thunderbolt.tail1.ts.net", "https://thunderbolt.tail1.ts.net/", "wss://thunderbolt.tail1.ts.net/ws/agent"] {
            assert_eq!(agent_ws_url(input).unwrap(), want, "{input}");
        }
        assert!(agent_ws_url("http://x y").is_err());
        assert!(agent_ws_url("").is_err());
    }

    #[test]
    fn link_encodes_hub_url() {
        assert_eq!(
            pair_link("https://app.pages.dev", Some("https://desk.tail1.ts.net"), "ABCD-EFGH"),
            "https://app.pages.dev/#/pair?hub=https%3A%2F%2Fdesk.tail1.ts.net&code=ABCD-EFGH"
        );
    }

    #[test]
    fn urls_must_be_https() {
        assert!(clean_url("http://example.com").is_err());
        assert_eq!(clean_url(" https://x.ts.net/ ").unwrap(), "https://x.ts.net");
        assert!(clean_url("http://localhost:5173").is_ok());
    }

    #[test]
    fn qr_svg_only_with_link() {
        let mut info = PairInfo { code: "X".into(), link: None, hub_url: None, expires_in_secs: 1 };
        assert!(info.qr_svg().is_none());
        info.link = Some("https://a.dev/#/pair?code=X".into());
        assert!(info.qr_svg().unwrap().contains("<svg"));
    }
}

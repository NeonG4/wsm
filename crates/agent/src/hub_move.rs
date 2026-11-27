//! Moving the hub to another computer (say, an always-on Raspberry Pi), and running the agent
//! as a background service on Linux machines without a desktop.
//!
//! `wsm hub export <folder>` copies the hub's database (paired phones, joined workstations,
//! schedules, queue, history, Shortcuts keys) and its settings; `wsm hub import <folder>` on the
//! new computer makes it the primary with all of that. Phones keep their pairing: they only
//! need the new address (app Settings → Hub address).

use std::path::Path;

use anyhow::Context;

use crate::config::{AgentConfig, HubSettings, Role};

const SETTINGS_FILE: &str = "hub-settings.toml";

/// Settings that move with the hub (not its address, which belongs to the computer).
#[derive(serde::Serialize, serde::Deserialize)]
struct Moved {
    hub: HubSettings,
}

fn copy_dir(from: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

pub fn export(config: &AgentConfig, folder: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(config.role == Role::Primary, "only the primary (the computer hosting the hub) has a hub to export");
    std::fs::create_dir_all(folder)?;
    let db = folder.join(wsm_hub::DB_FILE);
    crate::pairing::open_store()?.backup_to(&db)?;
    let mut hub = config.hub.clone();
    hub.public_url = None;
    std::fs::write(folder.join(SETTINGS_FILE), toml::to_string_pretty(&Moved { hub })?)?;
    let updates = wsm_hub::updates::dir(&AgentConfig::data_dir()?);
    if updates.is_dir() {
        copy_dir(&updates, &folder.join("updates"))?;
    }
    println!("Exported the hub to {}.", folder.display());
    println!("It holds your phones' pairings and Shortcuts keys: keep it private, and delete it once moved.");
    println!("\nOn the new computer (with wsm installed and Tailscale on), stop wsm and run:\n  wsm hub import <folder>");
    Ok(())
}

pub fn import(mut config: AgentConfig, folder: &Path, agent_running: bool) -> anyhow::Result<()> {
    anyhow::ensure!(!agent_running, "stop wsm on this computer first (the hub's database can't be replaced while it runs)");
    let db = folder.join(wsm_hub::DB_FILE);
    anyhow::ensure!(db.is_file(), "{} has no {}; make it with `wsm hub export`", folder.display(), wsm_hub::DB_FILE);
    let moved: Moved = toml::from_str(&std::fs::read_to_string(folder.join(SETTINGS_FILE)).context("reading the exported settings")?)?;

    let data = AgentConfig::data_dir()?;
    std::fs::create_dir_all(&data)?;
    let target = data.join(wsm_hub::DB_FILE);
    if target.exists() {
        let keep = data.join("hub.db.before-import");
        let _ = std::fs::remove_file(&keep);
        std::fs::rename(&target, &keep)?;
        println!("Kept this computer's old hub database as {}.", keep.display());
    }
    for leftover in ["hub.db-wal", "hub.db-shm"] {
        let _ = std::fs::remove_file(data.join(leftover));
    }
    std::fs::copy(&db, &target)?;
    if folder.join("updates").is_dir() {
        copy_dir(&folder.join("updates"), &wsm_hub::updates::dir(&data))?;
    }
    // Whoever connects here as the primary claims that role; the old primary can rejoin as a
    // secondary under its own id.
    crate::pairing::open_store()?.kv_set("primary_id", "")?;

    config.role = Role::Primary;
    config.hub_url = format!("ws://127.0.0.1:{}/ws/agent", wsm_protocol::DEFAULT_HUB_PORT);
    config.token = None;
    config.hub = HubSettings { public_url: None, ..moved.hub };
    config.save()?;

    println!("This computer now hosts the hub. Next:");
    println!("  1. tailscale serve --bg {}        publish it on your tailnet", wsm_protocol::DEFAULT_HUB_PORT);
    println!("  2. wsm                               start it (or `wsm service install` on Linux)");
    println!("  3. wsm add-workstation \"<old primary's name>\", then run the join command it prints there");
    println!("  4. On each phone: Settings → Hub address → this computer's https://… tailnet address");
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Linux service
// ---------------------------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn unit_path() -> anyhow::Result<std::path::PathBuf> {
    Ok(directories::BaseDirs::new().context("no home folder")?.config_dir().join("systemd/user/wsm.service"))
}

#[cfg(target_os = "linux")]
fn systemctl(args: &[&str]) -> anyhow::Result<()> {
    let status = std::process::Command::new("systemctl").arg("--user").args(args).status().context("running systemctl")?;
    anyhow::ensure!(status.success(), "systemctl --user {} failed", args.join(" "));
    Ok(())
}

/// `wsm service install`: run the agent (headless) as a systemd user service.
#[cfg(target_os = "linux")]
pub fn service(action: &str) -> anyhow::Result<()> {
    let path = unit_path()?;
    match action {
        "install" => {
            let exe = std::env::current_exe()?;
            let unit = format!(
                "[Unit]\nDescription=Workstation Manager agent\nAfter=network-online.target\nWants=network-online.target\n\n\
                 [Service]\nExecStart=\"{}\" run --no-tray\nRestart=always\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
                exe.display()
            );
            std::fs::create_dir_all(path.parent().expect("has a parent"))?;
            std::fs::write(&path, unit)?;
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", "--now", "wsm.service"])?;
            println!("wsm runs as a service now (and restarts if it stops). Logs: journalctl --user -u wsm -f");
            println!("To keep it running when you're logged out (and after a reboot), run once:\n  sudo loginctl enable-linger $USER");
        }
        "remove" => {
            let _ = systemctl(&["disable", "--now", "wsm.service"]);
            let _ = std::fs::remove_file(&path);
            let _ = systemctl(&["daemon-reload"]);
            println!("The wsm service is removed.");
        }
        _ => {
            let _ = std::process::Command::new("systemctl").args(["--user", "status", "wsm.service", "--no-pager"]).status();
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn service(_action: &str) -> anyhow::Result<()> {
    anyhow::bail!("`wsm service` is for Linux. Here, turn on \"Start at sign-in\" on the settings page instead.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moved_settings_round_trip_without_the_address() {
        let hub = HubSettings { public_url: None, pwa_url: Some("https://app.example".into()), ..Default::default() };
        let text = toml::to_string_pretty(&Moved { hub }).unwrap();
        let back: Moved = toml::from_str(&text).unwrap();
        assert_eq!(back.hub.pwa_url.as_deref(), Some("https://app.example"));
        assert!(back.hub.public_url.is_none());
    }
}

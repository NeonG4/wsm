//! Ask the local Tailscale client for this machine's tailnet HTTPS address.

use std::process::Command;

pub struct Status {
    /// `https://<machine>.<tailnet>.ts.net`
    pub https_url: String,
    /// HTTPS certificates are enabled for the tailnet (needed by `tailscale serve`).
    pub certs_enabled: bool,
}

/// Places the CLI lives when it isn't on PATH.
const CANDIDATES: &[&str] = &[
    "tailscale",
    r"C:\Program Files\Tailscale\tailscale.exe",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
];

/// Run the Tailscale CLI with `args`, trying each known location.
fn run(args: &[&str]) -> Option<std::process::Output> {
    CANDIDATES.iter().find_map(|bin| {
        let mut cmd = Command::new(bin);
        cmd.args(args);
        #[cfg(windows)]
        {
            // Don't flash a console window when called from the tray app.
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.output().ok()
    })
}

fn status_json() -> Option<serde_json::Value> {
    let out = run(&["status", "--json"])?;
    out.status.success().then(|| serde_json::from_slice(&out.stdout).ok()).flatten()
}

/// Is `tailscale serve` proxying the tailnet's HTTPS to this local port?
/// `None` if Tailscale can't be asked.
pub fn serve_published(port: u16) -> Option<bool> {
    let out = run(&["serve", "status", "--json"])?;
    if !out.status.success() {
        return None;
    }
    let target = format!("127.0.0.1:{port}");
    let localhost = format!("localhost:{port}");
    let text = String::from_utf8_lossy(&out.stdout);
    Some(text.contains(&target) || text.contains(&localhost))
}

/// Publish this local port to the tailnet over HTTPS (`tailscale serve --bg <port>`).
pub fn publish(port: u16) -> anyhow::Result<()> {
    let port = port.to_string();
    let out = run(&["serve", "--bg", &port]).ok_or_else(|| anyhow::anyhow!("Tailscale isn't installed"))?;
    anyhow::ensure!(
        out.status.success(),
        "tailscale serve failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

/// `https://` addresses of the other machines on the tailnet that are online (for finding
/// mesh members). Empty if Tailscale can't be asked.
pub fn online_peers() -> Vec<String> {
    let Some(json) = status_json() else { return Vec::new() };
    let Some(peers) = json["Peer"].as_object() else { return Vec::new() };
    peers
        .values()
        .filter(|p| p["Online"].as_bool() == Some(true))
        // Phones and tablets never run an agent.
        .filter(|p| !matches!(p["OS"].as_str(), Some("iOS" | "android")))
        .filter_map(|p| p["DNSName"].as_str())
        .map(|d| d.trim_end_matches('.'))
        .filter(|d| !d.is_empty())
        .map(|d| format!("https://{d}"))
        .collect()
}

/// `None` if Tailscale isn't installed, isn't running, or has no MagicDNS name.
pub fn status() -> Option<Status> {
    let json = status_json()?;
    if json["BackendState"] != "Running" {
        return None;
    }
    let dns = json["Self"]["DNSName"].as_str()?.trim_end_matches('.');
    if dns.is_empty() {
        return None;
    }
    let certs_enabled = json["CertDomains"].as_array().is_some_and(|d| !d.is_empty());
    Some(Status { https_url: format!("https://{dns}"), certs_enabled })
}

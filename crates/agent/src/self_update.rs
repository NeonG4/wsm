//! Installing a newer agent from the hub, then restarting into it.
//!
//! The manifest must be signed with the update key built into this agent (`update-key.txt`),
//! name a newer version, and list a build for this platform whose SHA-256 matches what's
//! downloaded. Development builds (running from cargo's `target` folder) never replace
//! themselves: update those with cargo.

use std::path::{Path, PathBuf};
use std::time::Duration;

use wsm_protocol::update::{is_newer, platform};

/// The public key updates must be signed with (base64), or nothing: then updates are off.
/// Make one with `wsm updates keygen`.
const UPDATE_KEY: &str = include_str!("../update-key.txt");

/// Set on the restarted agent: wait for this one to finish shutting down first.
pub const WAIT_ENV: &str = "WSM_RESTARTED";

pub fn update_key() -> Option<&'static str> {
    UPDATE_KEY.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'))
}

/// Is this a build cargo made, running from its `target` folder?
fn is_dev_build(exe: &Path) -> bool {
    let parts: Vec<String> = exe.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect();
    parts.windows(2).any(|w| w[0] == "target" && (w[1] == "debug" || w[1] == "release"))
        || parts.windows(3).any(|w| w[0] == "target" && (w[2] == "debug" || w[2] == "release"))
}

/// `ws://host:port/ws/agent` → `http://host:port`.
fn http_base(hub_url: &str) -> Result<String, String> {
    let rest = hub_url
        .strip_prefix("wss://")
        .map(|r| format!("https://{r}"))
        .or_else(|| hub_url.strip_prefix("ws://").map(|r| format!("http://{r}")))
        .ok_or("the hub's address isn't a WebSocket URL")?;
    Ok(rest.trim_end_matches("/ws/agent").trim_end_matches('/').to_string())
}

/// Check, download and put the new build in place. Returns the version installed; the caller
/// restarts.
pub async fn install(manifest: &str, signature: &str, hub_url: &str, token: Option<&str>) -> Result<String, String> {
    let key = update_key().ok_or("this agent was built without an update key, so it can't check updates (see `wsm updates keygen`)")?;
    let m = wsm_hub::updates::verify(key, manifest, signature)?;
    let current = env!("CARGO_PKG_VERSION");
    if !is_newer(&m.version, current) {
        return Err(format!("{} isn't newer than this agent ({current})", m.version));
    }
    let file = m.files.get(&platform()).ok_or_else(|| format!("version {} has no build for {}", m.version, platform()))?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if is_dev_build(&exe) {
        return Err("this agent is a development build (it runs from cargo's target folder); update it with cargo".into());
    }
    let url = format!("{}/api/agent/updates/{}/{}", http_base(hub_url)?, m.version, file.file);
    let client = reqwest::Client::builder().timeout(Duration::from_secs(240)).build().map_err(|e| e.to_string())?;
    let mut req = client.get(&url);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await.map_err(|e| format!("couldn't download the update: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("the hub answered {} for the download", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| format!("the download broke off: {e}"))?;
    if bytes.len() as u64 != file.size || wsm_hub::updates::sha256_hex(&bytes) != file.sha256 {
        return Err("the download doesn't match the signed manifest".into());
    }
    let version = m.version.clone();
    tokio::task::spawn_blocking(move || replace(&exe, &bytes)).await.map_err(|e| e.to_string())??;
    crate::activity::log(&format!("installed update {version}"));
    Ok(version)
}

fn old_path(exe: &Path) -> PathBuf {
    exe.with_extension("old")
}

/// Swap the running executable for the new one. A running exe can be renamed (also on
/// Windows), so: write `wsm.new`, move `wsm` to `wsm.old`, move `wsm.new` to `wsm`.
fn replace(exe: &Path, bytes: &[u8]) -> Result<(), String> {
    let new = exe.with_extension("new");
    std::fs::write(&new, bytes).map_err(|e| format!("couldn't write the update: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    let old = old_path(exe);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|e| format!("couldn't move the old agent aside: {e}"))?;
    if let Err(e) = std::fs::rename(&new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(format!("couldn't put the update in place: {e}"));
    }
    Ok(())
}

/// Start the new agent (it waits for this one to exit), then shut this one down.
pub fn restart(state: &crate::state::AgentState) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        args.push("run".into());
    }
    if args[0] == "run" && !args.iter().any(|a| a == "--background") {
        // No console to log to any more: log to agent.log.
        args.push("--background".into());
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(&args).env(WAIT_ENV, std::process::id().to_string());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0000_0008 | 0x0000_0200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    }
    match cmd.spawn() {
        Ok(_) => {
            tracing::info!("restarting into the update");
            state.shutdown.cancel();
        }
        Err(e) => tracing::error!("installed an update but couldn't start it: {e} (restart wsm yourself)"),
    }
}

/// In a restarted agent: wait (briefly) for the previous one to let go, and tidy up after it.
pub fn after_restart(already_running: impl Fn() -> bool) {
    if std::env::var_os(WAIT_ENV).is_none() {
        return;
    }
    for _ in 0..60 {
        if !already_running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(old_path(&exe));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_builds_are_recognised() {
        assert!(is_dev_build(Path::new(r"C:\src\wsm\target\debug\wsm.exe")));
        assert!(is_dev_build(Path::new("/home/me/wsm/target/release/wsm")));
        assert!(is_dev_build(Path::new("/home/me/wsm/target/x86_64-unknown-linux-gnu/release/wsm")));
        assert!(!is_dev_build(Path::new(r"C:\Users\me\AppData\Local\wsm\wsm.exe")));
        assert!(!is_dev_build(Path::new("/usr/local/bin/wsm")));
    }

    #[test]
    fn hub_addresses_become_http() {
        assert_eq!(http_base("ws://127.0.0.1:7420/ws/agent").unwrap(), "http://127.0.0.1:7420");
        assert_eq!(http_base("wss://hub.tail1.ts.net/ws/agent").unwrap(), "https://hub.tail1.ts.net");
        assert!(http_base("http://x").is_err());
    }

    #[test]
    fn swaps_the_executable() {
        let dir = std::env::temp_dir().join(format!("wsm-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("wsm.exe");
        std::fs::write(&exe, b"old").unwrap();
        replace(&exe, b"new").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(old_path(&exe)).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

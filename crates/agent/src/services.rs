//! System services and Docker containers: list, start, stop, restart.
//!
//! Names are passed to `net` / `systemctl` / `launchctl` / `docker` as separate arguments, never
//! through a shell, and only ids present in a fresh listing are accepted. Controlling system
//! services usually needs administrator rights; failures come back as readable errors.

use std::process::Command;

use serde::Deserialize;
use wsm_protocol::{ServiceAction, ServiceInfo, ServiceKind};

fn quiet(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = quiet(program).args(args).output().map_err(|e| format!("couldn't run {program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let msg = String::from_utf8_lossy(if out.stderr.is_empty() { &out.stdout } else { &out.stderr }).trim().to_string();
        Err(if msg.is_empty() { format!("{program} failed") } else { msg })
    }
}

/// Everything: Docker containers first, then system services.
pub fn list() -> Result<Vec<ServiceInfo>, String> {
    let mut all = docker_list().unwrap_or_default();
    match system_list() {
        Ok(s) => all.extend(s),
        Err(e) if all.is_empty() => return Err(e),
        Err(e) => tracing::warn!("couldn't list system services: {e}"),
    }
    Ok(all)
}

pub fn act(kind: ServiceKind, id: &str, action: ServiceAction) -> Result<(), String> {
    // Only act on something that exists right now (also rules out odd input).
    let known = match kind {
        ServiceKind::Docker => docker_list()?,
        ServiceKind::System => system_list()?,
    };
    let item = known.iter().find(|s| s.id == id).ok_or("no such service or container")?;
    let verb = match action {
        ServiceAction::Start => "start",
        ServiceAction::Stop => "stop",
        ServiceAction::Restart => "restart",
    };
    match kind {
        ServiceKind::Docker => run("docker", &[verb, &item.id]).map(|_| ()),
        ServiceKind::System => system_act(&item.id, action),
    }
}

// --- Docker -------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DockerRow {
    #[serde(rename = "ID")]
    id: String,
    names: String,
    image: String,
    state: String,
    status: String,
}

fn parse_docker(text: &str) -> Vec<ServiceInfo> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<DockerRow>(l).ok())
        .map(|r| ServiceInfo {
            kind: ServiceKind::Docker,
            running: r.state == "running",
            id: r.id,
            name: r.names,
            state: r.state,
            detail: Some(format!("{} · {}", r.image, r.status)),
        })
        .collect()
}

fn docker_list() -> Result<Vec<ServiceInfo>, String> {
    crate::terminal::find_program("docker").ok_or("Docker isn't installed")?;
    run("docker", &["ps", "-a", "--format", "{{json .}}"]).map(|t| parse_docker(&t))
}

// --- System services ----------------------------------------------------------------------

#[cfg(windows)]
fn system_list() -> Result<Vec<ServiceInfo>, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Row {
        name: String,
        display_name: Option<String>,
        status: String,
        start_type: Option<String>,
    }
    let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Get-Service | \
                  Select-Object Name, DisplayName, @{n='Status';e={$_.Status.ToString()}}, \
                  @{n='StartType';e={$_.StartType.ToString()}} | ConvertTo-Json -Compress";
    let text = run("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", script])?;
    let rows: Vec<Row> = serde_json::from_str(&text).map_err(|e| format!("unexpected service list: {e}"))?;
    Ok(rows
        .into_iter()
        .map(|r| ServiceInfo {
            kind: ServiceKind::System,
            running: r.status == "Running",
            state: r.status.to_lowercase(),
            name: r.display_name.filter(|d| !d.is_empty()).unwrap_or_else(|| r.name.clone()),
            detail: r.start_type.map(|t| format!("{} · starts {}", r.name, t.to_lowercase())),
            id: r.name,
        })
        .collect())
}

#[cfg(windows)]
fn system_act(name: &str, action: ServiceAction) -> Result<(), String> {
    // `net` waits for the service to finish starting/stopping.
    let net = |verb: &str| run("net.exe", &[verb, name]).map(|_| ());
    let explain = |e: String| {
        if e.contains("Access is denied") || e.contains("System error 5") {
            "Windows needs administrator rights to control that service (run the agent as administrator).".to_string()
        } else {
            e
        }
    };
    match action {
        ServiceAction::Start => net("start").map_err(explain),
        ServiceAction::Stop => net("stop").map_err(explain),
        ServiceAction::Restart => {
            net("stop").map_err(explain)?;
            net("start").map_err(explain)
        }
    }
}

#[cfg(target_os = "linux")]
fn system_list() -> Result<Vec<ServiceInfo>, String> {
    let text = run("systemctl", &["list-units", "--type=service", "--all", "--no-legend", "--plain", "--no-pager"])?;
    Ok(text
        .lines()
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let (unit, _load, active, sub) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
            let description = parts.collect::<Vec<_>>().join(" ");
            Some(ServiceInfo {
                kind: ServiceKind::System,
                id: unit.to_string(),
                name: unit.trim_end_matches(".service").to_string(),
                state: sub.to_string(),
                running: active == "active",
                detail: (!description.is_empty()).then_some(description),
            })
        })
        .collect())
}

#[cfg(target_os = "linux")]
fn system_act(unit: &str, action: ServiceAction) -> Result<(), String> {
    let verb = match action {
        ServiceAction::Start => "start",
        ServiceAction::Stop => "stop",
        ServiceAction::Restart => "restart",
    };
    run("systemctl", &[verb, unit]).map(|_| ()).map_err(|e| {
        if e.contains("Access denied") || e.contains("authentication") {
            "systemd needs root to control that service (run the agent as root or use polkit).".into()
        } else {
            e
        }
    })
}

#[cfg(target_os = "macos")]
fn system_list() -> Result<Vec<ServiceInfo>, String> {
    let text = run("launchctl", &["list"])?;
    Ok(text
        .lines()
        .skip(1)
        .filter_map(|l| {
            let mut parts = l.split('\t');
            let (pid, status, label) = (parts.next()?, parts.next()?, parts.next()?);
            Some(ServiceInfo {
                kind: ServiceKind::System,
                id: label.to_string(),
                name: label.to_string(),
                running: pid.trim() != "-",
                state: if pid.trim() != "-" { "running".into() } else { format!("stopped (last exit {status})") },
                detail: None,
            })
        })
        .collect())
}

#[cfg(target_os = "macos")]
fn system_act(label: &str, action: ServiceAction) -> Result<(), String> {
    match action {
        ServiceAction::Start => run("launchctl", &["start", label]).map(|_| ()),
        ServiceAction::Stop => run("launchctl", &["stop", label]).map(|_| ()),
        ServiceAction::Restart => {
            run("launchctl", &["stop", label])?;
            run("launchctl", &["start", label]).map(|_| ())
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn system_list() -> Result<Vec<ServiceInfo>, String> {
    Err("services aren't supported on this OS".into())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn system_act(_: &str, _: ServiceAction) -> Result<(), String> {
    Err("services aren't supported on this OS".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docker_ps_json_lines() {
        let text = r#"{"ID":"abc123","Names":"web","Image":"nginx:latest","State":"running","Status":"Up 2 hours"}
{"ID":"def456","Names":"db","Image":"postgres:16","State":"exited","Status":"Exited (0) 1 day ago"}
garbage"#;
        let rows = parse_docker(text);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].running && !rows[1].running);
        assert_eq!(rows[1].detail.as_deref(), Some("postgres:16 · Exited (0) 1 day ago"));
    }

    #[test]
    fn unknown_ids_are_refused() {
        assert!(act(ServiceKind::System, "definitely-not-a-service-xyz", ServiceAction::Start).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn lists_windows_services_here() {
        // Read-only: lists services, changes nothing.
        let s = system_list().unwrap();
        assert!(s.len() > 20, "{}", s.len());
        assert!(s.iter().any(|x| x.running));
    }
}

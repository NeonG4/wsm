//! `wsm notify` and `wsm done`: send a push notification to your phones from a terminal or a
//! script, through the agent running on this computer (its local settings server).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Command, ExitStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde_json::json;

use crate::config::AgentConfig;
use crate::settings::{SETTINGS_PORT, TOKEN_FILE};

const TIMEOUT: Duration = Duration::from_secs(5);

/// Hand a message to the running agent, which forwards it to the hub and on to your phones.
pub fn send(title: &str, body: &str, tag: Option<&str>) -> anyhow::Result<()> {
    let payload = json!({ "title": title, "body": body, "tag": tag }).to_string();
    post("/api/notify", &payload, TIMEOUT).map(|_| ())
}

/// POST JSON to the running agent's local API (with its per-run token). Returns the body.
pub fn post(path: &str, payload: &str, timeout: Duration) -> anyhow::Result<String> {
    request("POST", path, payload, timeout)
}

/// Any request to the running agent's local API. Returns the body of a 2xx answer.
pub fn request(method: &str, path: &str, payload: &str, timeout: Duration) -> anyhow::Result<String> {
    let token = std::fs::read_to_string(AgentConfig::data_dir()?.join(TOKEN_FILE))
        .map_err(|_| anyhow::anyhow!("the agent isn't running on this computer (start it with `wsm`)"))?;
    let addr = SocketAddr::from(([127, 0, 0, 1], SETTINGS_PORT));
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|_| anyhow::anyhow!("the agent isn't running on this computer (start it with `wsm`)"))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{SETTINGS_PORT}\r\nX-WSM-Token: {}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        token.trim(),
        payload.len()
    );
    stream.write_all(request.as_bytes()).context("talking to the agent")?;
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let status = response.split_whitespace().nth(1).unwrap_or("");
    if status.starts_with('2') {
        return Ok(response.split("\r\n\r\n").nth(1).unwrap_or("").to_string());
    }
    if status == "404" {
        bail!("the agent running on this computer is older than this `wsm`; restart it");
    }
    // The agent answers errors as {"error": "..."}.
    let detail = response
        .split("\r\n\r\n")
        .nth(1)
        .and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok())
        .and_then(|v| v["error"].as_str().map(str::to_string))
        .unwrap_or_else(|| format!("the agent answered {}", if status.is_empty() { "nothing" } else { status }));
    bail!(detail)
}

/// `wsm notify`: a one-off message.
pub fn notify(message: &str, title: Option<&str>) -> anyhow::Result<()> {
    match title {
        Some(t) => send(t, message, None),
        None => send(message, "", None),
    }
}

/// `wsm done -- <command>`: run it right here, then tell the phones how it went.
/// Returns the command's exit code so `wsm done` can pass it on.
pub fn done(label: Option<String>, command: &[String]) -> anyhow::Result<i32> {
    let (code, title, body) = run_and_describe(label, command)?;
    match send(&title, &body, None) {
        Ok(()) => eprintln!("wsm: told your phone: {title}"),
        Err(e) => eprintln!("wsm: couldn't notify your phone: {e:#}"),
    }
    Ok(code)
}

/// Run the command and put how it went into words: (exit code, title, body).
fn run_and_describe(label: Option<String>, command: &[String]) -> anyhow::Result<(i32, String, String)> {
    let Some((program, args)) = command.split_first() else { bail!("give a command to run, e.g. wsm done -- npm run build") };
    let label = label.unwrap_or_else(|| short_label(command));

    // Ctrl+C reaches the command too (same console); we stay alive to report that it stopped.
    let interrupted = Arc::new(AtomicBool::new(false));
    let _guard = catch_ctrl_c(interrupted.clone())?;

    let started = Instant::now();
    let status = spawn(program, args)?;
    let took = started.elapsed();
    let code = status.code();

    let (title, body) = if interrupted.load(Ordering::SeqCst) {
        (format!("⏹ {label} was stopped"), format!("Stopped after {}.", human(took)))
    } else if status.success() {
        (format!("✅ {label} finished"), format!("Took {}.", human(took)))
    } else {
        let why = code.map_or_else(|| "It was killed".to_string(), |c| format!("Exit code {c}"));
        (format!("❌ {label} failed"), format!("{why} after {}.", human(took)))
    };
    Ok((code.unwrap_or(1), title, body))
}

fn spawn(program: &str, args: &[String]) -> anyhow::Result<ExitStatus> {
    match Command::new(program).args(args).status() {
        Ok(status) => Ok(status),
        // `npm`, `yarn`, `pnpm`… are .cmd scripts on Windows, which Command doesn't look for.
        #[cfg(windows)]
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !program.contains('.') => {
            for ext in ["cmd", "bat"] {
                if let Ok(status) = Command::new(format!("{program}.{ext}")).args(args).status() {
                    return Ok(status);
                }
            }
            Err(e).with_context(|| format!("couldn't find `{program}`"))
        }
        Err(e) => Err(e).with_context(|| format!("couldn't run `{program}`")),
    }
}

/// Keep Ctrl+C from killing us (the command still gets it). The handler isn't inherited by
/// the command, unlike "ignore", so the command can still be stopped normally.
fn catch_ctrl_c(flag: Arc<AtomicBool>) -> anyhow::Result<tokio::runtime::Runtime> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    let _enter = rt.enter();
    #[cfg(windows)]
    let mut signal = tokio::signal::windows::ctrl_c()?;
    #[cfg(unix)]
    let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    rt.spawn(async move {
        while signal.recv().await.is_some() {
            flag.store(true, Ordering::SeqCst);
        }
    });
    Ok(rt)
}

/// "npm run build", shortened if it's long.
fn short_label(command: &[String]) -> String {
    let joined = command.join(" ");
    if joined.chars().count() <= 60 { joined } else { format!("{}…", joined.chars().take(59).collect::<String>()) }
}

fn human(d: Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0 => format!("{:.1} s", d.as_secs_f32()),
        1..60 => format!("{secs} s"),
        60..3600 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_durations() {
        assert_eq!(short_label(&["npm".into(), "run".into(), "build".into()]), "npm run build");
        assert_eq!(short_label(&["x".repeat(80)]).chars().count(), 60);
        assert_eq!(human(Duration::from_secs(192)), "3 min 12 s");
        assert_eq!(human(Duration::from_secs(3 * 3600 + 120)), "3 h 2 min");
        assert_eq!(human(Duration::from_millis(400)), "0.4 s");
    }

    #[test]
    fn reports_the_exit_code() {
        #[cfg(windows)]
        let (fail, ok) = (["cmd".to_string(), "/C".into(), "exit 3".into()], ["cmd".to_string(), "/C".into(), "exit 0".into()]);
        #[cfg(unix)]
        let (fail, ok) = (["sh".to_string(), "-c".into(), "exit 3".into()], ["sh".to_string(), "-c".into(), "exit 0".into()]);
        let (code, title, body) = run_and_describe(Some("Build".into()), &fail).unwrap();
        assert_eq!(code, 3);
        assert_eq!(title, "❌ Build failed");
        assert!(body.starts_with("Exit code 3 after"), "{body}");
        let (code, title, _) = run_and_describe(None, &ok).unwrap();
        assert_eq!(code, 0);
        assert!(title.starts_with("✅ ") && title.ends_with(" finished"), "{title}");
    }

    #[test]
    fn missing_programs_are_an_error() {
        assert!(run_and_describe(None, &["surely-not-a-real-program-xyz".to_string()]).is_err());
        assert!(run_and_describe(None, &[]).is_err());
    }
}

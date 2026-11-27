//! Interactive terminal sessions for the phone: a real PTY (ConPTY on Windows) running the
//! shell chosen in settings, with output streamed to the hub as binary frames.
//!
//! Sessions belong to one hub connection: if the connection drops they're all closed, so
//! nothing keeps running unattended. Starts and ends go to the activity log.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use wsm_protocol::messages::SessionId;
use wsm_protocol::{AgentToHub, Shell, term};

use crate::activity;

const MAX_SESSIONS: usize = 4;
const READ_CHUNK: usize = 16 * 1024;

struct Session {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    started: Instant,
    requested_by: String,
}

pub struct Terminals {
    sessions: HashMap<SessionId, Session>,
    /// Everything for the hub (binary output and JSON notices) goes through one channel, so
    /// a session's "exited" notice can't overtake its last output.
    out: mpsc::Sender<Message>,
}

fn json(msg: &AgentToHub) -> Message {
    Message::Text(serde_json::to_string(msg).expect("protocol messages serialize").into())
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { rows: rows.clamp(2, 500), cols: cols.clamp(10, 500), pixel_width: 0, pixel_height: 0 }
}

impl Terminals {
    pub fn new(out: mpsc::Sender<Message>) -> Self {
        Self { sessions: HashMap::new(), out }
    }

    pub fn open(
        &mut self,
        session: SessionId,
        cols: u16,
        rows: u16,
        shell: Shell,
        requested_by: Option<String>,
    ) -> Result<(), String> {
        if self.sessions.contains_key(&session) {
            return Err("session already open".into());
        }
        if self.sessions.len() >= MAX_SESSIONS {
            return Err(format!("too many terminals open (max {MAX_SESSIONS})"));
        }
        let requested_by = requested_by.unwrap_or_else(|| "unknown phone".into());

        let pair = native_pty_system().openpty(size(cols, rows)).map_err(|e| format!("can't create a terminal: {e}"))?;
        let (cmd, label) = shell_command(shell)?;
        let mut child = pair.slave.spawn_command(cmd).map_err(|e| format!("can't start {label}: {e}"))?;
        drop(pair.slave); // the child holds its own handle
        let killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;

        // Output pump: PTY → hub.
        let out = self.out.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; READ_CHUNK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let frame = Message::Binary(term::encode(session, &buf[..n]).into());
                        if out.blocking_send(frame).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        // Exit watcher: report the exit code once the shell ends.
        let out = self.out.clone();
        std::thread::spawn(move || {
            let code = child.wait().ok().map(|s| s.exit_code() as i32);
            // Let the last output get ahead of the exit notice.
            std::thread::sleep(Duration::from_millis(150));
            let _ = out.blocking_send(json(&AgentToHub::TermExited { session, code }));
        });

        activity::log(&format!("opened terminal {session} ({label}) for {requested_by}"));
        tracing::info!(session, shell = %label, by = %requested_by, "terminal opened");
        self.sessions.insert(
            session,
            Session { master: pair.master, writer, killer, started: Instant::now(), requested_by },
        );
        let _ = self.out.try_send(json(&AgentToHub::TermOpened { session }));
        Ok(())
    }

    pub fn input(&mut self, session: SessionId, data: &[u8]) {
        if let Some(s) = self.sessions.get_mut(&session)
            && s.writer.write_all(data).and_then(|_| s.writer.flush()).is_err()
        {
            tracing::debug!(session, "terminal input failed (shell exited?)");
        }
    }

    pub fn resize(&mut self, session: SessionId, cols: u16, rows: u16) {
        if let Some(s) = self.sessions.get(&session) {
            let _ = s.master.resize(size(cols, rows));
        }
    }

    pub fn close(&mut self, session: SessionId) {
        if let Some(mut s) = self.sessions.remove(&session) {
            let _ = s.killer.kill();
            let mins = s.started.elapsed().as_secs() / 60;
            activity::log(&format!("closed terminal {session} for {} after {mins} min", s.requested_by));
            tracing::info!(session, "terminal closed");
        }
    }

    /// Close everything, telling the hub why (e.g. the feature was just turned off).
    pub fn close_all(&mut self, reason: &str) {
        let ids: Vec<_> = self.sessions.keys().copied().collect();
        for session in ids {
            self.close(session);
            let _ = self.out.try_send(json(&AgentToHub::TermFailed { session, message: reason.into() }));
        }
    }
}

impl Drop for Terminals {
    fn drop(&mut self) {
        let ids: Vec<_> = self.sessions.keys().copied().collect();
        for session in ids {
            self.close(session);
        }
    }
}

/// The command for a shell choice, plus a label for logs.
fn shell_command(shell: Shell) -> Result<(CommandBuilder, String), String> {
    let (program, args): (String, &[&str]) = match shell {
        Shell::System => system_shell(),
        Shell::Zsh => ("zsh".into(), &["-l"]),
        Shell::Bash => ("bash".into(), &["-l"]),
        Shell::Fish => ("fish".into(), &["-l"]),
        Shell::Sh => ("sh".into(), &["-l"]),
        Shell::Pwsh => ("pwsh".into(), &["-NoLogo"]),
        Shell::Powershell => ("powershell.exe".into(), &["-NoLogo"]),
        Shell::Cmd => ("cmd.exe".into(), &[]),
    };
    let resolved = find_program(&program).ok_or_else(|| format!("{program} isn't installed on this workstation"))?;
    let mut cmd = CommandBuilder::new(&resolved);
    for a in args {
        cmd.arg(a);
    }
    if let Some(home) = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()) {
        cmd.cwd(home);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    Ok((cmd, program))
}

fn system_shell() -> (String, &'static [&'static str]) {
    if cfg!(windows) {
        // Prefer PowerShell 7 when it's installed.
        if find_program("pwsh").is_some() {
            ("pwsh".into(), &["-NoLogo"])
        } else {
            ("powershell.exe".into(), &["-NoLogo"])
        }
    } else {
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
        (shell, &["-l"])
    }
}

/// Find an executable on PATH (or accept an existing absolute path).
pub fn find_program(name: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(name);
    if direct.is_absolute() {
        return direct.is_file().then_some(direct);
    }
    let exts: &[&str] = if cfg!(windows) { &["", ".exe", ".cmd", ".bat"] } else { &[""] };
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| {
        exts.iter().map(|ext| dir.join(format!("{name}{ext}"))).find(|p| p.is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_shell_exists_here() {
        assert!(shell_command(Shell::System).is_ok());
    }

    #[test]
    fn missing_shell_is_a_clear_error() {
        assert!(find_program("definitely-not-a-shell-xyz").is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn echo_round_trip() {
        let (tx, mut rx) = mpsc::channel(256);
        let mut terms = Terminals::new(tx);
        terms.open(7, 80, 24, Shell::System, Some("test".into())).unwrap();
        let cmd: &[u8] = if cfg!(windows) { b"echo wsm-ok-42\r" } else { b"echo wsm-ok-42\n" };
        // Unix PTYs don't ask anything first; ConPTY does (handled below).
        let mut sent = !cfg!(windows);
        if sent {
            terms.input(7, cmd);
        }

        let mut seen = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        // Once for the echoed command line, once for its output.
        while seen.matches("wsm-ok-42").count() < 2 {
            let msg = match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(msg)) => msg,
                other => panic!("no echo in time ({other:?}); terminal output so far: {seen:?}"),
            };
            if let Message::Binary(b) = msg {
                let (session, payload) = term::decode(&b).unwrap();
                assert_eq!(session, 7);
                let chunk = String::from_utf8_lossy(payload);
                // ConPTY asks for the cursor position before starting the shell; a real
                // terminal (xterm.js on the phone) answers automatically, so answer here too.
                if chunk.contains("\x1b[6n") {
                    terms.input(7, b"\x1b[1;1R");
                    if !sent {
                        terms.input(7, cmd);
                        sent = true;
                    }
                }
                seen.push_str(&chunk);
            }
        }
        terms.close(7);
    }
}

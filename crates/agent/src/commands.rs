//! Saved commands: named commands defined on this workstation's settings page that phones can
//! run by name. Phones can't send their own command text; only what's saved here runs.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use wsm_protocol::{CommandOutput, SavedCommand};

/// Commands run "in the background" from the phone are stopped after a day.
pub const BACKGROUND_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
pub const TIMEOUT: Duration = Duration::from_secs(120);
/// Keep the end of the output (that's where results and errors are).
const MAX_OUTPUT: usize = 8 * 1024;
pub const MAX_COMMANDS: usize = 50;

/// Check a list of saved commands from the settings page.
pub fn validate(commands: &[SavedCommand]) -> Result<(), String> {
    if commands.len() > MAX_COMMANDS {
        return Err(format!("at most {MAX_COMMANDS} commands"));
    }
    let mut names = std::collections::HashSet::new();
    for c in commands {
        let name = c.name.trim();
        if name.is_empty() || c.command.trim().is_empty() {
            return Err("each command needs a name and a command".into());
        }
        if name.chars().count() > 60 || c.command.len() > 2000 {
            return Err(format!("'{name}' is too long"));
        }
        if !names.insert(name.to_lowercase()) {
            return Err(format!("two commands are named '{name}'"));
        }
        if c.params().len() > wsm_protocol::MAX_PARAMS {
            return Err(format!("'{name}' asks for too many values (at most {})", wsm_protocol::MAX_PARAMS));
        }
    }
    Ok(())
}

fn shell(command: &str) -> Command {
    if cfg!(windows) {
        let program = if crate::terminal::find_program("pwsh").is_some() { "pwsh" } else { "powershell.exe" };
        let mut cmd = Command::new(program);
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd
    } else {
        let mut cmd = Command::new("sh");
        cmd.args(["-lc", command]);
        cmd
    }
}

fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= MAX_OUTPUT {
        return text.into_owned();
    }
    let mut start = text.len() - MAX_OUTPUT;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

/// Run a saved command, waiting up to `timeout`. Blocking.
pub fn run(command: &SavedCommand, timeout: Duration) -> Result<CommandOutput, String> {
    let mut child = shell(&command.command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't start '{}': {e}", command.name))?;
    let mut stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    let out_reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stdout.read_to_end(&mut b);
        b
    });
    let err_reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stderr.read_to_end(&mut b);
        b
    });

    let started = Instant::now();
    let (status, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (Some(status), false),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                break (child.wait().ok(), true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let mut output = out_reader.join().unwrap_or_default();
    output.extend(err_reader.join().unwrap_or_default());
    Ok(CommandOutput { exit_code: status.and_then(|s| s.code()), output: tail(&output), timed_out })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(name: &str, command: &str) -> SavedCommand {
        SavedCommand { name: name.into(), command: command.into() }
    }

    #[test]
    fn validation() {
        assert!(validate(&[cmd("a", "echo 1"), cmd("b", "echo 2")]).is_ok());
        assert!(validate(&[cmd("a", "echo 1"), cmd("A", "echo 2")]).is_err(), "duplicate names");
        assert!(validate(&[cmd(" ", "echo")]).is_err());
    }

    #[test]
    fn runs_and_captures_output() {
        let out = run(&cmd("hello", "echo wsm-cmd-ok"), Duration::from_secs(30)).unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert!(out.output.contains("wsm-cmd-ok"), "{:?}", out.output);
        assert!(!out.timed_out);
    }

    #[test]
    fn times_out() {
        let slow = if cfg!(windows) { "Start-Sleep -Seconds 30" } else { "sleep 30" };
        let out = run(&cmd("slow", slow), Duration::from_millis(1500)).unwrap();
        assert!(out.timed_out);
    }

    #[test]
    fn output_keeps_the_end() {
        let long = "x".repeat(MAX_OUTPUT + 100) + "END";
        let t = tail(long.as_bytes());
        assert!(t.starts_with('…') && t.ends_with("END"));
    }
}

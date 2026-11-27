//! Start the agent when the user signs in.
//!
//! - Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
//! - macOS: `~/Library/LaunchAgents/dev.wsm.agent.plist`
//! - Linux: `~/.config/autostart/wsm.desktop`
//!
//! The entry runs `wsm run --background`, which hides the console and logs to a file.

use std::path::PathBuf;

const NAME: &str = "Workstation Manager";

fn exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("can't find this program's path: {e}"))
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

    fn reg(args: &[&str]) -> std::io::Result<std::process::Output> {
        Command::new("reg.exe").args(args).creation_flags(0x0800_0000).output()
    }

    pub fn enabled() -> bool {
        reg(&["query", KEY, "/v", NAME]).is_ok_and(|o| o.status.success())
    }

    pub fn set(on: bool) -> Result<(), String> {
        let out = if on {
            let value = format!("\"{}\" run --background", exe()?.display());
            reg(&["add", KEY, "/v", NAME, "/t", "REG_SZ", "/d", &value, "/f"])
        } else {
            if !enabled() {
                return Ok(());
            }
            reg(&["delete", KEY, "/v", NAME, "/f"])
        }
        .map_err(|e| e.to_string())?;
        out.status.success().then_some(()).ok_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    fn plist() -> Option<PathBuf> {
        Some(directories::BaseDirs::new()?.home_dir().join("Library/LaunchAgents/dev.wsm.agent.plist"))
    }

    pub fn enabled() -> bool {
        plist().is_some_and(|p| p.exists())
    }

    pub fn set(on: bool) -> Result<(), String> {
        let path = plist().ok_or("no home folder")?;
        if !on {
            let _ = std::fs::remove_file(&path);
            return Ok(());
        }
        let exe = exe()?.display().to_string().replace('&', "&amp;").replace('<', "&lt;");
        let body = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>dev.wsm.agent</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>run</string><string>--background</string></array>
  <key>RunAtLoad</key><true/>
</dict></plist>
"#
        );
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, body).map_err(|e| e.to_string())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::*;

    fn entry() -> Option<PathBuf> {
        Some(directories::BaseDirs::new()?.config_dir().join("autostart/wsm.desktop"))
    }

    pub fn enabled() -> bool {
        entry().is_some_and(|p| p.exists())
    }

    pub fn set(on: bool) -> Result<(), String> {
        let path = entry().ok_or("no config folder")?;
        if !on {
            let _ = std::fs::remove_file(&path);
            return Ok(());
        }
        let body = format!(
            "[Desktop Entry]\nType=Application\nName={NAME}\nExec=\"{}\" run --background\nX-GNOME-Autostart-enabled=true\n",
            exe()?.display()
        );
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, body).map_err(|e| e.to_string())
    }
}

pub use imp::{enabled, set};

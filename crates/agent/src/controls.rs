//! Carry out power and quick controls on this OS.
//!
//! Windows schedules shutdowns natively (`shutdown /t`, cancelled with `shutdown /a`);
//! macOS and Linux use a cancellable timer here. Immediate power actions run a moment after
//! we reply, so the phone gets its answer before the machine goes down.

use std::process::Command;
use std::time::Duration;

use wsm_protocol::Control;

/// Delay before an immediate power action, so the reply reaches the phone first.
const GRACE: Duration = Duration::from_millis(1500);

pub struct Controls {
    /// Timer for a scheduled shutdown/restart on macOS/Linux. Dropping the sender cancels it.
    #[cfg_attr(windows, allow(dead_code))]
    pending: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl Controls {
    pub fn new() -> Self {
        Self { pending: std::sync::Mutex::new(None) }
    }

    /// Blocking. Validates again here: the agent never trusts the hub's checks alone.
    pub fn run(&self, control: &Control) -> Result<(), String> {
        control.validate()?;
        imp::run(self, control)
    }

    #[cfg_attr(windows, allow(dead_code))]
    fn schedule(&self, delay: Duration, action: fn() -> Result<(), String>) {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        // Replacing an earlier schedule drops its sender, which cancels it.
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        std::thread::spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(delay)
                && let Err(e) = action()
            {
                tracing::error!("scheduled power action failed: {e}");
            }
        });
    }

    #[cfg_attr(windows, allow(dead_code))]
    fn cancel(&self) -> bool {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).take().is_some()
    }
}

/// Run a program and turn a non-zero exit into a readable error.
fn run_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("couldn't run {program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(if out.stderr.is_empty() { &out.stdout } else { &out.stderr })
        .trim()
        .to_string();
    Err(if detail.is_empty() { format!("{program} failed") } else { format!("{program} failed: {detail}") })
}

/// Run something after the grace period, on its own thread.
fn later(action: impl FnOnce() -> Result<(), String> + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(GRACE);
        if let Err(e) = action() {
            tracing::error!("power action failed: {e}");
        }
    });
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::System::Power::SetSuspendState;
    use windows_sys::Win32::System::Shutdown::LockWorkStation;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        KEYEVENTF_KEYUP, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_VOLUME_DOWN,
        VK_VOLUME_MUTE, VK_VOLUME_UP, keybd_event,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_SYSTEMMODAL, MB_TOPMOST, MessageBoxW,
        PostMessageW, SC_MONITORPOWER, WM_SYSCOMMAND,
    };

    const NOTICE: &str = "Requested from your phone (Workstation Manager).";

    /// The `shutdown.exe` arguments for controls that use it. Separate so it can be tested.
    pub fn shutdown_args(control: &Control) -> Option<Vec<String>> {
        let timed = |flag: &str, delay: u32| {
            // Immediate ones still get /t 1 so our reply goes out first.
            vec![flag.into(), "/t".into(), delay.max(1).to_string(), "/c".into(), NOTICE.into()]
        };
        Some(match control {
            Control::Shutdown { delay_secs } => timed("/s", *delay_secs),
            Control::Restart { delay_secs } => timed("/r", *delay_secs),
            Control::CancelShutdown => vec!["/a".into()],
            Control::Hibernate => vec!["/h".into()],
            Control::SignOut => vec!["/l".into()],
            _ => return None,
        })
    }

    fn tap(vk: u16) -> Result<(), String> {
        // SAFETY: keybd_event only queues synthetic key input; the values are valid virtual keys.
        unsafe {
            keybd_event(vk as u8, 0, 0, 0);
            keybd_event(vk as u8, 0, KEYEVENTF_KEYUP, 0);
        }
        Ok(())
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn run(_controls: &Controls, control: &Control) -> Result<(), String> {
        if let Some(args) = shutdown_args(control) {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            return match control {
                // Hibernate and sign out take no delay; run them after replying.
                Control::Hibernate | Control::SignOut => {
                    let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
                    later(move || {
                        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
                        run_cmd("shutdown.exe", &refs)
                    });
                    Ok(())
                }
                Control::CancelShutdown => run_cmd("shutdown.exe", &args)
                    .map_err(|_| "there's no scheduled shutdown or restart to cancel".to_string()),
                _ => run_cmd("shutdown.exe", &args),
            };
        }
        match control {
            Control::Sleep => {
                // SAFETY: plain Win32 call with no pointers.
                later(|| if unsafe { SetSuspendState(false, false, false) } { Ok(()) } else { Err("Windows refused to sleep".into()) });
                Ok(())
            }
            // SAFETY: plain Win32 call with no arguments.
            Control::Lock => (unsafe { LockWorkStation() } != 0).then_some(()).ok_or_else(|| "couldn't lock the screen".into()),
            Control::VolumeUp => tap(VK_VOLUME_UP),
            Control::VolumeDown => tap(VK_VOLUME_DOWN),
            Control::ToggleMute => tap(VK_VOLUME_MUTE),
            Control::MediaPlayPause => tap(VK_MEDIA_PLAY_PAUSE),
            Control::MediaNext => tap(VK_MEDIA_NEXT_TRACK),
            Control::MediaPrevious => tap(VK_MEDIA_PREV_TRACK),
            Control::SetVolume { percent } => crate::media::set_volume(*percent),
            Control::MediaSeek { secs } => crate::media::seek(*secs),
            Control::DisplayOff => {
                // SAFETY: broadcast a standard system command; 2 = monitor off.
                unsafe { PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER as usize, 2) };
                Ok(())
            }
            Control::OpenUrl { url } => open::that_detached(url.trim()).map_err(|e| format!("couldn't open the link: {e}")),
            Control::ShowMessage { title, body } => {
                let title = if title.trim().is_empty() { "Message from your phone".to_string() } else { title.clone() };
                let (title, body) = (wide(&title), wide(body));
                // The box waits for OK, so give it its own thread.
                std::thread::spawn(move || {
                    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the call.
                    unsafe {
                        MessageBoxW(
                            std::ptr::null_mut(),
                            body.as_ptr(),
                            title.as_ptr(),
                            MB_OK | MB_ICONINFORMATION | MB_SYSTEMMODAL | MB_SETFOREGROUND | MB_TOPMOST,
                        )
                    };
                });
                Ok(())
            }
            _ => Err("not supported on Windows".into()),
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    fn osascript(script: &str) -> Result<(), String> {
        run_cmd("osascript", &["-e", script])
    }
    fn shut_down() -> Result<(), String> {
        osascript("tell application \"System Events\" to shut down")
    }
    fn restart() -> Result<(), String> {
        osascript("tell application \"System Events\" to restart")
    }

    pub fn run(controls: &Controls, control: &Control) -> Result<(), String> {
        match control {
            Control::Shutdown { delay_secs: 0 } => {
                later(shut_down);
                Ok(())
            }
            Control::Restart { delay_secs: 0 } => {
                later(restart);
                Ok(())
            }
            Control::Shutdown { delay_secs } => {
                controls.schedule(Duration::from_secs((*delay_secs).into()), shut_down);
                Ok(())
            }
            Control::Restart { delay_secs } => {
                controls.schedule(Duration::from_secs((*delay_secs).into()), restart);
                Ok(())
            }
            Control::CancelShutdown => {
                controls.cancel().then_some(()).ok_or_else(|| "there's no scheduled shutdown or restart to cancel".into())
            }
            Control::Sleep => {
                later(|| run_cmd("pmset", &["sleepnow"]));
                Ok(())
            }
            Control::Hibernate => Err("macOS doesn't offer hibernate on demand; use Sleep".into()),
            Control::SignOut => {
                later(|| osascript("tell application \"System Events\" to log out"));
                Ok(())
            }
            // Locks when "require password after sleep" is on (the macOS default).
            Control::Lock | Control::DisplayOff => run_cmd("pmset", &["displaysleepnow"]),
            Control::VolumeUp => osascript("set volume output volume ((output volume of (get volume settings)) + 6)"),
            Control::VolumeDown => osascript("set volume output volume ((output volume of (get volume settings)) - 6)"),
            Control::ToggleMute => osascript("set volume output muted (not (output muted of (get volume settings)))"),
            Control::MediaPlayPause => osascript("tell application \"Music\" to playpause"),
            Control::MediaNext => osascript("tell application \"Music\" to next track"),
            Control::MediaPrevious => osascript("tell application \"Music\" to previous track"),
            Control::SetVolume { percent } => crate::media::set_volume(*percent),
            Control::MediaSeek { secs } => crate::media::seek(*secs),
            Control::OpenUrl { url } => open::that_detached(url.trim()).map_err(|e| format!("couldn't open the link: {e}")),
            Control::ShowMessage { title, body } => {
                let title = if title.trim().is_empty() { "Message from your phone".to_string() } else { title.clone() };
                let body = body.clone();
                // Passed as arguments, never spliced into the script.
                std::thread::spawn(move || {
                    let _ = run_cmd(
                        "osascript",
                        &[
                            "-e", "on run argv",
                            "-e", "display dialog (item 2 of argv) with title (item 1 of argv) buttons {\"OK\"} default button 1",
                            "-e", "end run",
                            &title, &body,
                        ],
                    );
                });
                Ok(())
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::*;

    fn poweroff() -> Result<(), String> {
        run_cmd("systemctl", &["poweroff"])
    }
    fn reboot() -> Result<(), String> {
        run_cmd("systemctl", &["reboot"])
    }

    pub fn run(controls: &Controls, control: &Control) -> Result<(), String> {
        match control {
            Control::Shutdown { delay_secs: 0 } => {
                later(poweroff);
                Ok(())
            }
            Control::Restart { delay_secs: 0 } => {
                later(reboot);
                Ok(())
            }
            Control::Shutdown { delay_secs } => {
                controls.schedule(Duration::from_secs((*delay_secs).into()), poweroff);
                Ok(())
            }
            Control::Restart { delay_secs } => {
                controls.schedule(Duration::from_secs((*delay_secs).into()), reboot);
                Ok(())
            }
            Control::CancelShutdown => {
                controls.cancel().then_some(()).ok_or_else(|| "there's no scheduled shutdown or restart to cancel".into())
            }
            Control::Sleep => {
                later(|| run_cmd("systemctl", &["suspend"]));
                Ok(())
            }
            Control::Hibernate => {
                later(|| run_cmd("systemctl", &["hibernate"]));
                Ok(())
            }
            Control::SignOut => {
                let session = std::env::var("XDG_SESSION_ID").map_err(|_| "can't tell which session to end".to_string())?;
                later(move || run_cmd("loginctl", &["terminate-session", &session]));
                Ok(())
            }
            Control::Lock => run_cmd("loginctl", &["lock-session"]),
            Control::VolumeUp => run_cmd("pactl", &["set-sink-volume", "@DEFAULT_SINK@", "+5%"]),
            Control::VolumeDown => run_cmd("pactl", &["set-sink-volume", "@DEFAULT_SINK@", "-5%"]),
            Control::ToggleMute => run_cmd("pactl", &["set-sink-mute", "@DEFAULT_SINK@", "toggle"]),
            Control::MediaPlayPause => run_cmd("playerctl", &["play-pause"]),
            Control::MediaNext => run_cmd("playerctl", &["next"]),
            Control::MediaPrevious => run_cmd("playerctl", &["previous"]),
            Control::SetVolume { percent } => crate::media::set_volume(*percent),
            Control::MediaSeek { secs } => crate::media::seek(*secs),
            Control::DisplayOff => run_cmd("xset", &["dpms", "force", "off"]),
            Control::OpenUrl { url } => open::that_detached(url.trim()).map_err(|e| format!("couldn't open the link: {e}")),
            Control::ShowMessage { title, body } => {
                let title = if title.trim().is_empty() { "Message from your phone" } else { title.as_str() };
                run_cmd("notify-send", &["--urgency=critical", title, body])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_controls_never_run() {
        let c = Controls::new();
        assert!(c.run(&Control::OpenUrl { url: "file:///etc/passwd".into() }).is_err());
        assert!(c.run(&Control::ShowMessage { title: String::new(), body: " ".into() }).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_shutdown_arguments() {
        use imp::shutdown_args;
        let args = shutdown_args(&Control::Shutdown { delay_secs: 300 }).unwrap();
        assert_eq!(&args[..3], ["/s", "/t", "300"]);
        let now = shutdown_args(&Control::Restart { delay_secs: 0 }).unwrap();
        assert_eq!(&now[..3], ["/r", "/t", "1"]);
        assert_eq!(shutdown_args(&Control::CancelShutdown).unwrap(), ["/a"]);
        assert!(shutdown_args(&Control::Lock).is_none());
    }

    #[test]
    fn schedule_can_be_cancelled() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RAN: AtomicBool = AtomicBool::new(false);
        let c = Controls::new();
        c.schedule(Duration::from_millis(200), || {
            RAN.store(true, Ordering::SeqCst);
            Ok(())
        });
        assert!(c.cancel());
        assert!(!c.cancel(), "nothing left to cancel");
        std::thread::sleep(Duration::from_millis(400));
        assert!(!RAN.load(Ordering::SeqCst));
    }
}

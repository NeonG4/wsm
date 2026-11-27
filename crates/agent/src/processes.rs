//! Process list and "end process" for the phone.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind, Users};
use wsm_protocol::{ProcessInfo, ProcessKind};

/// Longest command line sent to the phone.
const MAX_COMMAND_LEN: usize = 300;
/// CPU usage is measured between two refreshes. If the last one is older than this, take a
/// fresh pair of samples so the numbers reflect "right now" rather than a long average.
const STALE_AFTER: Duration = Duration::from_secs(5);
const SAMPLE_GAP: Duration = Duration::from_millis(300);

pub struct ProcessTable {
    sys: System,
    users: Users,
    last_refresh: Option<Instant>,
    cpu_count: f32,
}

impl ProcessTable {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            sys: System::new()?,
            users: Users::new_with_refreshed_list()?,
            last_refresh: None,
            cpu_count: std::thread::available_parallelism().map_or(1, |n| n.get()) as f32,
        })
    }

    fn refresh(&mut self, which: ProcessesToUpdate<'_>) {
        let kind = ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_cmd(UpdateKind::OnlyIfNotSet)
            .with_user(UpdateKind::OnlyIfNotSet)
            .with_exe(UpdateKind::OnlyIfNotSet);
        // Linux tells GUI apps apart by their environment.
        #[cfg(target_os = "linux")]
        let kind = kind.with_environ(UpdateKind::OnlyIfNotSet);
        self.sys.refresh_processes_specifics(which, true, kind);
    }

    /// Blocking: may sleep briefly to measure CPU.
    pub fn list(&mut self) -> Vec<ProcessInfo> {
        if self.last_refresh.is_none_or(|t| t.elapsed() > STALE_AFTER) {
            self.refresh(ProcessesToUpdate::All);
            std::thread::sleep(SAMPLE_GAP);
        }
        self.refresh(ProcessesToUpdate::All);
        self.last_refresh = Some(Instant::now());

        let my_uid = self.sys.process(Pid::from_u32(std::process::id())).and_then(|p| p.user_id()).cloned();
        #[cfg(windows)]
        let windowed = windowed_pids();
        #[cfg(not(windows))]
        let windowed = HashSet::new();

        let mut list: Vec<ProcessInfo> = self
            .sys
            .processes()
            .values()
            .map(|p| {
                let mine = my_uid.is_some() && p.user_id() == my_uid.as_ref();
                let kind = match (mine, looks_like_app(p, &windowed)) {
                    (false, _) => ProcessKind::System,
                    (true, true) => ProcessKind::App,
                    (true, false) => ProcessKind::Background,
                };
                let command = p
                    .cmd()
                    .iter()
                    .map(|a| a.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" ");
                ProcessInfo {
                    pid: p.pid().as_u32(),
                    name: p.name().to_string_lossy().into_owned(),
                    cpu_percent: (p.cpu_usage() / self.cpu_count).clamp(0.0, 100.0),
                    mem_bytes: p.memory(),
                    user: p
                        .user_id()
                        .and_then(|uid| self.users.get_user_by_id(uid))
                        .map(|u| u.name().to_string()),
                    command: (!command.is_empty()).then(|| truncate(&command, MAX_COMMAND_LEN)),
                    kind,
                }
            })
            .collect();
        promote_app_helpers(&mut list);
        list
    }

    /// Politely ask the process to exit (SIGTERM), falling back to a hard kill.
    /// Returns the process name on success.
    pub fn kill(&mut self, pid: u32) -> Result<String, String> {
        if pid == std::process::id() {
            return Err("that's the Workstation Manager agent itself".into());
        }
        let pid = Pid::from_u32(pid);
        self.refresh(ProcessesToUpdate::Some(&[pid]));
        let process = self.sys.process(pid).ok_or("no such process (it may have already exited)")?;
        let name = process.name().to_string_lossy().into_owned();
        // `kill_with` returns None where the signal doesn't exist (Windows has no SIGTERM).
        let ended = match process.kill_with(Signal::Term) {
            Some(true) => true,
            _ => process.kill(),
        };
        if ended {
            Ok(name)
        } else {
            Err(format!("couldn't end {name}; it may need administrator rights"))
        }
    }
}

/// Only the process that owns an app's window is detected as the app, but browsers and
/// Electron apps run dozens of helpers under the same executable name. Count those as part of
/// the app too, so the phone shows the app's real CPU and memory (as Task Manager does).
fn promote_app_helpers(list: &mut [ProcessInfo]) {
    let app_names: HashSet<String> =
        list.iter().filter(|p| p.kind == ProcessKind::App).map(|p| p.name.clone()).collect();
    for p in list.iter_mut() {
        if p.kind == ProcessKind::Background && app_names.contains(&p.name) {
            p.kind = ProcessKind::App;
        }
    }
}

/// Is this something the user would call an app? Only asked for the user's own processes.
#[allow(unused_variables)]
fn looks_like_app(p: &Process, windowed: &HashSet<u32>) -> bool {
    #[cfg(windows)]
    {
        // Windows plumbing that owns windows but isn't what anyone means by an app: the UWP
        // frame host (the real app is listed separately) and the touch keyboard / emoji panel.
        const NOT_APPS: &[&str] = &["ApplicationFrameHost.exe", "TextInputHost.exe"];
        windowed.contains(&p.pid().as_u32()) && !NOT_APPS.contains(&p.name().to_string_lossy().as_ref())
    }
    #[cfg(target_os = "macos")]
    {
        // `/Applications/Safari.app/Contents/MacOS/Safari` is an app; helpers live in a bundle
        // nested inside another one (`Chrome.app/.../Helpers/Chrome Helper.app/...`).
        let Some(exe) = p.exe().map(|e| e.to_string_lossy().into_owned()) else { return false };
        exe.contains(".app/Contents/MacOS/") && exe.matches(".app/").count() == 1
    }
    #[cfg(target_os = "linux")]
    {
        // Heuristic: started inside a graphical session, isn't a shell or session plumbing,
        // and isn't a child of another copy of itself (browser renderers and the like).
        const NOT_APPS: &[&str] = &[
            "bash", "zsh", "fish", "sh", "dash", "tmux", "screen", "ssh-agent", "dbus-daemon",
            "dbus-broker", "pipewire", "pipewire-pulse", "wireplumber", "pulseaudio", "systemd",
            "gnome-shell", "plasmashell", "kwin_wayland", "kwin_x11", "Xwayland", "xdg-desktop-portal",
        ];
        let gui = p.environ().iter().any(|e| {
            let e = e.to_string_lossy();
            e.starts_with("DISPLAY=") || e.starts_with("WAYLAND_DISPLAY=")
        });
        let name = p.name().to_string_lossy();
        gui && !NOT_APPS.contains(&name.as_ref()) && !name.starts_with("gsd-") && !name.ends_with("-daemon")
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// PIDs that own a visible, top-level, non-tool, non-cloaked window: roughly what Alt-Tab shows.
#[cfg(windows)]
fn windowed_pids() -> HashSet<u32> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW, GetWindowTextLengthW,
        GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW,
    };

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: `lparam` is the `&mut HashSet` passed to EnumWindows below, which outlives
        // the (synchronous) enumeration; `hwnd` comes straight from EnumWindows.
        unsafe {
            let pids = &mut *(lparam as *mut HashSet<u32>);
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            // A window the app itself cloaked (DWM_CLOAKED_APP = 1) is hidden, e.g. a suspended
            // Store app. Shell-cloaked windows (other virtual desktops) are real apps, so keep them.
            const DWM_CLOAKED_APP: u32 = 1;
            let mut cloaked = 0u32;
            let cloak_query = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                &mut cloaked as *mut u32 as *mut core::ffi::c_void,
                size_of::<u32>() as u32,
            );
            let is_cloaked = cloak_query == 0 && cloaked & DWM_CLOAKED_APP != 0;
            if IsWindowVisible(hwnd) != 0
                && !is_cloaked
                && GetWindow(hwnd, GW_OWNER).is_null()
                && GetWindowTextLengthW(hwnd) > 0
                && ex_style & WS_EX_TOOLWINDOW == 0
            {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, &mut pid);
                pids.insert(pid);
            }
        }
        1 // keep enumerating
    }

    let mut pids = HashSet::new();
    // SAFETY: see `collect`.
    unsafe { EnumWindows(Some(collect), &mut pids as *mut HashSet<u32> as LPARAM) };
    pids
}

/// Most processes watched at once ("notify me when it ends").
const MAX_WATCHES: usize = 32;
static WATCHES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Watch `pid` on a background thread. `report` first gets `Ok(name)` (or why it can't be
/// watched), then `exited(name, ran_secs)` once the process is gone. Stops early if
/// `still_wanted` turns false (the hub connection closed).
pub fn watch(
    pid: u32,
    report: impl FnOnce(Result<String, String>) + Send + 'static,
    exited: impl FnOnce(String, Option<u64>) + Send + 'static,
    still_wanted: impl Fn() -> bool + Send + 'static,
) {
    use std::sync::atomic::Ordering;
    if WATCHES.fetch_add(1, Ordering::SeqCst) >= MAX_WATCHES {
        WATCHES.fetch_sub(1, Ordering::SeqCst);
        return report(Err(format!("already watching {MAX_WATCHES} processes")));
    }
    std::thread::spawn(move || {
        let pid = Pid::from_u32(pid);
        let lookup = |sys: &mut System| {
            sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
            sys.process(pid).map(|p| (p.name().to_string_lossy().into_owned(), p.start_time()))
        };
        let mut sys = match System::new() {
            Ok(s) => s,
            Err(e) => {
                WATCHES.fetch_sub(1, Ordering::SeqCst);
                return report(Err(format!("can't read processes: {e}")));
            }
        };
        let Some((name, started)) = lookup(&mut sys) else {
            WATCHES.fetch_sub(1, Ordering::SeqCst);
            return report(Err("no such process (it may have already exited)".into()));
        };
        report(Ok(name.clone()));
        loop {
            std::thread::sleep(Duration::from_secs(2));
            if !still_wanted() {
                WATCHES.fetch_sub(1, Ordering::SeqCst);
                return;
            }
            // Gone, or the PID now belongs to a different (newer) process.
            match lookup(&mut sys) {
                Some((_, start)) if start == started => continue,
                _ => break,
            }
        }
        WATCHES.fetch_sub(1, Ordering::SeqCst);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let ran = (started > 0).then(|| now.saturating_sub(started));
        exited(name, ran);
    });
}

fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_this_process() {
        let mut table = ProcessTable::new().unwrap();
        let me = std::process::id();
        let list = table.list();
        let row = list.iter().find(|p| p.pid == me).expect("own process listed");
        assert!(row.mem_bytes > 0);
        assert!((0.0..=100.0).contains(&row.cpu_percent));
    }

    #[test]
    fn own_process_is_not_system() {
        let mut table = ProcessTable::new().unwrap();
        let me = std::process::id();
        let list = table.list();
        let row = list.iter().find(|p| p.pid == me).unwrap();
        assert_ne!(row.kind, ProcessKind::System);
    }

    #[test]
    fn refuses_to_kill_itself_and_unknown_pids() {
        let mut table = ProcessTable::new().unwrap();
        assert!(table.kill(std::process::id()).is_err());
        assert!(table.kill(u32::MAX - 7).is_err());
    }

    #[test]
    fn helpers_join_their_app_but_system_processes_stay_put() {
        let p = |pid, name: &str, kind| ProcessInfo {
            pid,
            name: name.into(),
            cpu_percent: 0.0,
            mem_bytes: 0,
            user: None,
            command: None,
            kind,
        };
        let mut list = vec![
            p(1, "msedge.exe", ProcessKind::App),
            p(2, "msedge.exe", ProcessKind::Background),
            p(3, "msedge.exe", ProcessKind::System),
            p(4, "python.exe", ProcessKind::Background),
        ];
        promote_app_helpers(&mut list);
        let kinds: Vec<_> = list.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [ProcessKind::App, ProcessKind::App, ProcessKind::System, ProcessKind::Background]
        );
    }

    #[test]
    fn watch_reports_exit() {
        use std::sync::mpsc;
        let mut child = std::process::Command::new(if cfg!(windows) { "ping.exe" } else { "sleep" })
            .args(if cfg!(windows) { &["-n", "3", "127.0.0.1"][..] } else { &["2"][..] })
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let tx2 = tx.clone();
        watch(
            child.id(),
            move |r| tx.send(format!("start:{}", r.is_ok())).unwrap(),
            move |name, _| tx2.send(format!("exit:{name}")).unwrap(),
            || true,
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "start:true");
        let _ = child.wait();
        let exit = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(exit.starts_with("exit:"), "{exit}");
    }

    #[test]
    fn watch_unknown_pid_fails_fast() {
        let (tx, rx) = std::sync::mpsc::channel();
        watch(u32::MAX - 3, move |r| tx.send(r.is_err()).unwrap(), |_, _| {}, || true);
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
    }

    #[test]
    fn truncates_on_char_boundary() {
        assert_eq!(truncate("héllo", 2), "hé…");
        assert_eq!(truncate("hi", 5), "hi");
    }
}

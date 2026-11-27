//! What's playing and how loud, plus setting the volume and seeking.
//!
//! - Windows: the system media session (what the volume flyout shows: Spotify, browsers, …)
//!   and the default output device's volume.
//! - macOS: Music or Spotify through AppleScript, and the system output volume.
//! - Linux: `playerctl` (MPRIS) and `pactl`.

use wsm_protocol::MediaInfo;

/// Blocking (tens of ms; a subprocess or two on macOS/Linux).
pub fn info() -> Result<MediaInfo, String> {
    imp::info()
}

pub fn set_volume(percent: u8) -> Result<(), String> {
    imp::set_volume(percent.min(100))
}

pub fn seek(secs: u32) -> Result<(), String> {
    imp::seek(secs)
}

/// "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify" → "Spotify", "chrome.exe" → "Chrome".
#[cfg_attr(not(windows), allow(dead_code))]
fn app_name(id: &str) -> String {
    let tail = id.rsplit('!').next().unwrap_or(id);
    let tail = tail.rsplit(['\\', '/']).next().unwrap_or(tail);
    let name = tail.strip_suffix(".exe").or_else(|| tail.strip_suffix(".EXE")).unwrap_or(tail);
    let name = match name.to_ascii_lowercase().as_str() {
        "msedge" => "Microsoft Edge".to_string(),
        "chrome" => "Chrome".to_string(),
        "firefox" => "Firefox".to_string(),
        "vlc" => "VLC".to_string(),
        _ => name.to_string(),
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => name,
    }
}

#[cfg(windows)]
mod imp {
    use windows::Foundation::TimeSpan;
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use wsm_protocol::MediaInfo;

    const TICKS_PER_SEC: i64 = 10_000_000;

    fn session() -> Option<Session> {
        Manager::RequestAsync().ok()?.join().ok()?.GetCurrentSession().ok()
    }

    fn endpoint() -> Result<IAudioEndpointVolume, String> {
        // SAFETY: standard COM activation of the default output device's volume control. COM is
        // initialized for this (pool) thread first; doing so again later is harmless.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.message())?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|_| "no sound output device".to_string())?;
            device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).map_err(|e| e.message())
        }
    }

    fn secs(t: TimeSpan) -> u32 {
        (t.Duration / TICKS_PER_SEC).clamp(0, i64::from(u32::MAX)) as u32
    }

    pub fn info() -> Result<MediaInfo, String> {
        let mut info = MediaInfo::default();
        if let Ok(volume) = endpoint() {
            // SAFETY: plain getters on a live COM interface.
            unsafe {
                info.volume = volume.GetMasterVolumeLevelScalar().ok().map(|v| (v * 100.0).round().clamp(0.0, 100.0) as u8);
                info.muted = volume.GetMute().ok().map(|m| m.as_bool());
            }
        }
        if let Some(session) = session() {
            if let Some(props) = session.TryGetMediaPropertiesAsync().ok().and_then(|op| op.join().ok()) {
                let text = |s: windows::core::Result<windows::core::HSTRING>| {
                    s.ok().map(|s| s.to_string()).filter(|s| !s.trim().is_empty())
                };
                info.title = text(props.Title());
                info.artist = text(props.Artist());
            }
            info.app = session.SourceAppUserModelId().ok().map(|id| super::app_name(&id.to_string()));
            info.playing = session
                .GetPlaybackInfo()
                .and_then(|p| p.PlaybackStatus())
                .is_ok_and(|s| s == Status::Playing);
            if let Ok(timeline) = session.GetTimelineProperties() {
                let end = timeline.EndTime().map(secs).unwrap_or(0);
                if end > 0 {
                    info.duration_secs = Some(end);
                    info.position_secs = timeline.Position().ok().map(secs);
                }
            }
        }
        Ok(info)
    }

    pub fn set_volume(percent: u8) -> Result<(), String> {
        let volume = endpoint()?;
        // SAFETY: plain setter; a null event context is allowed.
        unsafe { volume.SetMasterVolumeLevelScalar(f32::from(percent) / 100.0, std::ptr::null()) }
            .map_err(|e| e.message())
    }

    pub fn seek(secs: u32) -> Result<(), String> {
        let session = session().ok_or("nothing is playing")?;
        let moved = session
            .TryChangePlaybackPositionAsync(i64::from(secs) * TICKS_PER_SEC)
            .and_then(|op| op.join())
            .map_err(|e| e.message())?;
        if moved { Ok(()) } else { Err("that app doesn't allow seeking".into()) }
    }
}

/// Run a helper program and return its trimmed stdout if it succeeded.
#[cfg(not(windows))]
fn out(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(not(windows))]
fn some(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

#[cfg(target_os = "macos")]
mod imp {
    use wsm_protocol::MediaInfo;

    use super::{out, some};

    /// title, artist, state, position, duration — one per line — from whichever app is running.
    const NOW_PLAYING: &str = r#"
on describe(appName)
    using terms from application "Music"
        tell application appName
            if player state is stopped then return ""
            return (name of current track) & linefeed & (artist of current track) & linefeed & (player state as string) & linefeed & (player position as string) & linefeed & appName
        end tell
    end using terms from
end describe
if application "Spotify" is running then
    set r to describe("Spotify")
    if r is not "" then return r
end if
if application "Music" is running then return describe("Music")
return ""
"#;

    pub fn info() -> Result<MediaInfo, String> {
        let mut info = MediaInfo::default();
        if let Some(v) = out("osascript", &["-e", "output volume of (get volume settings)"]) {
            info.volume = v.parse::<f32>().ok().map(|v| v.round().clamp(0.0, 100.0) as u8);
        }
        if let Some(m) = out("osascript", &["-e", "output muted of (get volume settings)"]) {
            info.muted = Some(m == "true");
        }
        if let Some(now) = out("osascript", &["-e", NOW_PLAYING]) {
            let mut lines = now.lines();
            info.title = lines.next().and_then(some);
            info.artist = lines.next().and_then(some);
            info.playing = lines.next().is_some_and(|s| s.trim() == "playing");
            info.position_secs = lines.next().and_then(|p| p.trim().replace(',', ".").parse::<f32>().ok()).map(|p| p as u32);
            info.app = lines.next().and_then(some);
        }
        Ok(info)
    }

    pub fn set_volume(percent: u8) -> Result<(), String> {
        out("osascript", &["-e", &format!("set volume output volume {percent}")])
            .map(|_| ())
            .ok_or_else(|| "couldn't set the volume".to_string())
    }

    pub fn seek(secs: u32) -> Result<(), String> {
        let script = format!(
            "if application \"Spotify\" is running then\ntell application \"Spotify\" to set player position to {secs}\nelse if application \"Music\" is running then\ntell application \"Music\" to set player position to {secs}\nend if"
        );
        out("osascript", &["-e", &script]).map(|_| ()).ok_or_else(|| "couldn't seek".to_string())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use wsm_protocol::MediaInfo;

    use super::{out, some};

    pub fn info() -> Result<MediaInfo, String> {
        let mut info = MediaInfo::default();
        if let Some(v) = out("pactl", &["get-sink-volume", "@DEFAULT_SINK@"]) {
            // "Volume: front-left: 42130 /  64% / -11.50 dB, …"
            info.volume = v
                .split('/')
                .find_map(|part| part.trim().strip_suffix('%')?.trim().parse::<u32>().ok())
                .map(|v| v.min(100) as u8);
        }
        if let Some(m) = out("pactl", &["get-sink-mute", "@DEFAULT_SINK@"]) {
            info.muted = Some(m.contains("yes"));
        }
        let format = "{{title}}\n{{artist}}\n{{playerName}}\n{{status}}\n{{position}}\n{{mpris:length}}";
        if let Some(now) = out("playerctl", &["metadata", "--format", format]) {
            let mut lines = now.lines();
            info.title = lines.next().and_then(some);
            info.artist = lines.next().and_then(some);
            info.app = lines.next().and_then(some);
            info.playing = lines.next().is_some_and(|s| s.trim() == "Playing");
            let micros = |s: Option<&str>| s.and_then(|s| s.trim().parse::<u64>().ok()).map(|us| (us / 1_000_000) as u32);
            info.position_secs = micros(lines.next());
            info.duration_secs = micros(lines.next()).filter(|d| *d > 0);
        }
        Ok(info)
    }

    pub fn set_volume(percent: u8) -> Result<(), String> {
        out("pactl", &["set-sink-volume", "@DEFAULT_SINK@", &format!("{percent}%")])
            .map(|_| ())
            .ok_or_else(|| "couldn't set the volume (is pactl installed?)".to_string())
    }

    pub fn seek(secs: u32) -> Result<(), String> {
        out("playerctl", &["position", &secs.to_string()])
            .map(|_| ())
            .ok_or_else(|| "couldn't seek (is playerctl installed, and is something playing?)".to_string())
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use wsm_protocol::MediaInfo;

    pub fn info() -> Result<MediaInfo, String> {
        Err("media isn't supported on this system".into())
    }
    pub fn set_volume(_: u8) -> Result<(), String> {
        Err("media isn't supported on this system".into())
    }
    pub fn seek(_: u32) -> Result<(), String> {
        Err("media isn't supported on this system".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_names_read_nicely() {
        assert_eq!(app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(app_name("chrome.exe"), "Chrome");
        assert_eq!(app_name("MSEdge"), "Microsoft Edge");
        assert_eq!(app_name(r"C:\Apps\foobar2000.exe"), "Foobar2000");
    }

    /// Shows what this machine reports: `cargo test -p wsm-agent now_playing -- --ignored --nocapture`
    #[test]
    #[ignore = "diagnostic; prints what's playing"]
    fn now_playing() {
        println!("{:#?}", info());
    }
}

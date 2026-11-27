//! How long since the user last touched the keyboard or mouse, for the "when is it in use"
//! timeline. `None` where the OS won't say (Linux without a desktop helper).

#[cfg(windows)]
pub fn idle_secs() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: `info` is a properly sized LASTINPUTINFO we own.
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return None;
    }
    // SAFETY: no arguments. Both counters wrap every ~49 days, so subtract with wrapping.
    let now = unsafe { GetTickCount() };
    Some(u64::from(now.wrapping_sub(info.dwTime)) / 1000)
}

/// `ioreg` is a process launch, so ask at most every 30 seconds and count up in between.
#[cfg(target_os = "macos")]
pub fn idle_secs() -> Option<u64> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<(Instant, Option<u64>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, value)) = *last
        && at.elapsed() < Duration::from_secs(30)
    {
        return value.map(|v| v + at.elapsed().as_secs());
    }
    let value = std::process::Command::new("ioreg")
        .args(["-c", "IOHIDSystem", "-d", "4"])
        .output()
        .ok()
        .and_then(|o| parse_ioreg(&String::from_utf8_lossy(&o.stdout)));
    *last = Some((Instant::now(), value));
    value
}

#[cfg(any(target_os = "macos", test))]
fn parse_ioreg(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.contains("\"HIDIdleTime\""))?;
    let nanos: u64 = line.rsplit('=').next()?.trim().parse().ok()?;
    Some(nanos / 1_000_000_000)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn idle_secs() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_ioreg_idle_time() {
        let text = "    | |   \"HIDIdleTime\" = 125000000000\n    | |   \"Other\" = 1\n";
        assert_eq!(super::parse_ioreg(text), Some(125));
        assert_eq!(super::parse_ioreg("nothing"), None);
    }

    #[test]
    fn answers_on_this_machine() {
        if cfg!(windows) {
            assert!(super::idle_secs().is_some());
        }
    }
}

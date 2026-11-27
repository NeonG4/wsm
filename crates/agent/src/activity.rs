//! Local activity log: what phones did on this workstation (terminals, controls, ended
//! processes). Plain text in the data directory, one line per event, newest last.

use std::io::Write;

use crate::config::AgentConfig;

pub const ACTIVITY_FILE: &str = "activity.log";

/// Append a line to the activity log. Failures are ignored: logging must never block an action.
pub fn log(line: &str) {
    let Ok(dir) = AgentConfig::data_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let entry = format!("{} {line}\n", utc_now());
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(ACTIVITY_FILE))
        .and_then(|mut f| f.write_all(entry.as_bytes()));
}

/// The newest `max` entries, newest first.
pub fn recent(max: usize) -> Vec<String> {
    let Ok(dir) = AgentConfig::data_dir() else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(dir.join(ACTIVITY_FILE)) else { return Vec::new() };
    text.lines().rev().filter(|l| !l.trim().is_empty()).take(max).map(str::to_string).collect()
}

/// Current UTC time as `YYYY-MM-DD HH:MM:SSZ` without pulling in a date library.
pub fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    format_utc(secs)
}

fn format_utc(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_formatting() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00Z");
        assert_eq!(format_utc(1_794_638_757), "2026-11-14 06:45:57Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00:00Z");
    }
}

//! Drive health (SMART / Storage Spaces) and pending OS updates. Everything here asks the OS's
//! own tools and reports what they say; without admin rights some details are missing.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use wsm_protocol::health::MAX_UPDATE_TITLES;
use wsm_protocol::{DriveHealth, OsUpdates};

/// Checking for updates goes online and can be slow.
const UPDATES_TIMEOUT: Duration = Duration::from_secs(100);
const DRIVES_TIMEOUT: Duration = Duration::from_secs(30);

/// Run a program and return its stdout, giving up after `timeout`. Exit codes are the caller's
/// business (some tools use them for "updates available").
fn run(program: &str, args: &[&str], timeout: Duration) -> Result<(Option<i32>, String), String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|e| format!("couldn't run {program}: {e}"))?;
    let mut out = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok((status.code(), reader.join().unwrap_or_default()));
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            return Err(format!("{program} took too long"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A JSON value that may be one object or a list of them (PowerShell's ConvertTo-Json).
fn as_list(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a,
        Value::Null => Vec::new(),
        other => vec![other],
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}

// ---------------------------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------------------------

#[cfg(windows)]
const DRIVES_PS: &str = r#"$ErrorActionPreference='SilentlyContinue'
Get-PhysicalDisk | ForEach-Object { $r = $_ | Get-StorageReliabilityCounter
[pscustomobject]@{ name=$_.FriendlyName; media=[string]$_.MediaType; bus=[string]$_.BusType; size=[int64]$_.Size; health=[string]$_.HealthStatus;
status=(($_.OperationalStatus | ForEach-Object { [string]$_ }) -join ', '); wear=$r.Wear; temp=$r.Temperature; hours=$r.PowerOnHours } } | ConvertTo-Json -Compress"#;

#[cfg(windows)]
const UPDATES_PS: &str = r#"$reboot = (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired') -or (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending')
$titles = @(); $note = $null
try { $r = (New-Object -ComObject Microsoft.Update.Session).CreateUpdateSearcher().Search("IsInstalled=0 and IsHidden=0 and Type='Software'"); foreach ($u in $r.Updates) { $titles += [string]$u.Title } }
catch { $note = "Couldn't check for new updates: " + $_.Exception.Message }
[pscustomobject]@{ reboot = [bool]$reboot; titles = $titles; note = $note } | ConvertTo-Json -Compress"#;

#[cfg(windows)]
fn powershell(script: &str, timeout: Duration) -> Result<Value, String> {
    let (_, out) = run("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", script], timeout)?;
    if out.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(out.trim()).map_err(|_| "Windows gave an answer that couldn't be read".to_string())
}

#[cfg(windows)]
pub fn drives() -> Result<Vec<DriveHealth>, String> {
    Ok(parse_windows_drives(powershell(DRIVES_PS, DRIVES_TIMEOUT)?))
}

#[cfg(any(windows, test))]
fn parse_windows_drives(v: Value) -> Vec<DriveHealth> {
    as_list(v)
        .into_iter()
        .map(|d| {
            let health = d["health"].as_str().unwrap_or("").to_string();
            let media = match (d["bus"].as_str(), d["media"].as_str()) {
                (Some("NVMe"), _) => Some("NVMe".to_string()),
                (_, Some(m)) if !m.is_empty() && m != "Unspecified" => Some(m.to_string()),
                _ => None,
            };
            let status = d["status"].as_str().filter(|s| !s.is_empty() && *s != "OK");
            DriveHealth {
                name: d["name"].as_str().unwrap_or("Drive").trim().to_string(),
                media,
                size_bytes: d["size"].as_u64().filter(|s| *s > 0),
                healthy: match health.as_str() {
                    "Healthy" => Some(true),
                    "Warning" | "Unhealthy" => Some(false),
                    _ => None,
                },
                status: match status {
                    Some(s) => format!("{health} ({s})"),
                    None if health.is_empty() => "Unknown".into(),
                    None => health.clone(),
                },
                wear_percent: num(&d["wear"]).map(|w| w as f32),
                temperature_c: num(&d["temp"]).filter(|t| *t > 0.0).map(|t| t as f32),
                power_on_hours: num(&d["hours"]).filter(|h| *h > 0.0).map(|h| h as u64),
            }
        })
        .collect()
}

#[cfg(windows)]
pub fn os_updates() -> Result<OsUpdates, String> {
    let v = powershell(UPDATES_PS, UPDATES_TIMEOUT)?;
    let titles: Vec<String> = as_list(v["titles"].clone()).iter().filter_map(|t| t.as_str().map(str::to_string)).collect();
    Ok(OsUpdates {
        source: "Windows Update".into(),
        count: titles.len(),
        pending: titles.into_iter().take(MAX_UPDATE_TITLES).collect(),
        reboot_required: v["reboot"].as_bool().unwrap_or(false),
        note: v["note"].as_str().map(str::to_string),
    })
}

// ---------------------------------------------------------------------------------------------
// macOS
// ---------------------------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub fn drives() -> Result<Vec<DriveHealth>, String> {
    let (_, out) = run("system_profiler", &["SPNVMeDataType", "SPSerialATADataType", "-json"], DRIVES_TIMEOUT)?;
    let v: Value = serde_json::from_str(&out).map_err(|_| "system_profiler gave an answer that couldn't be read".to_string())?;
    Ok(parse_mac_drives(&v))
}

#[cfg(any(target_os = "macos", test))]
fn parse_mac_drives(v: &Value) -> Vec<DriveHealth> {
    fn walk(v: &Value, media: &str, out: &mut Vec<DriveHealth>) {
        match v {
            Value::Object(o) => {
                if let Some(smart) = o.get("smart_status").and_then(Value::as_str) {
                    out.push(DriveHealth {
                        name: o.get("device_model").or(o.get("_name")).and_then(Value::as_str).unwrap_or("Drive").trim().to_string(),
                        media: Some(media.to_string()),
                        size_bytes: o.get("size_in_bytes").and_then(Value::as_u64),
                        healthy: match smart {
                            "Verified" => Some(true),
                            "Failing" => Some(false),
                            _ => None,
                        },
                        status: smart.to_string(),
                        wear_percent: None,
                        temperature_c: None,
                        power_on_hours: None,
                    });
                    return;
                }
                for (k, child) in o {
                    let media = match k.as_str() {
                        "SPNVMeDataType" => "NVMe",
                        "SPSerialATADataType" => "SATA",
                        _ => media,
                    };
                    walk(child, media, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, media, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, "SSD", &mut out);
    out
}

#[cfg(target_os = "macos")]
pub fn os_updates() -> Result<OsUpdates, String> {
    let (_, out) = run("softwareupdate", &["-l"], UPDATES_TIMEOUT)?;
    let titles: Vec<String> = out
        .lines()
        .filter_map(|l| l.trim().strip_prefix("* Label:").map(|t| t.trim().to_string()))
        .collect();
    Ok(OsUpdates {
        source: "Software Update".into(),
        count: titles.len(),
        pending: titles.into_iter().take(MAX_UPDATE_TITLES).collect(),
        reboot_required: false,
        note: None,
    })
}

// ---------------------------------------------------------------------------------------------
// Linux
// ---------------------------------------------------------------------------------------------

#[cfg(not(any(windows, target_os = "macos")))]
pub fn drives() -> Result<Vec<DriveHealth>, String> {
    let (_, out) = run("lsblk", &["-J", "-b", "-d", "-o", "NAME,MODEL,SIZE,ROTA,TYPE"], DRIVES_TIMEOUT)?;
    let v: Value = serde_json::from_str(&out).map_err(|_| "lsblk gave an answer that couldn't be read".to_string())?;
    let mut list = Vec::new();
    for d in v["blockdevices"].as_array().into_iter().flatten().filter(|d| d["type"] == "disk") {
        let name = d["name"].as_str().unwrap_or_default().to_string();
        let model = d["model"].as_str().map(str::trim).filter(|m| !m.is_empty()).unwrap_or(&name).to_string();
        let rota = d["rota"].as_bool().or_else(|| d["rota"].as_str().map(|s| s == "1")).unwrap_or(false);
        let media = if name.starts_with("nvme") { "NVMe" } else if rota { "HDD" } else { "SSD" };
        let smart = run("smartctl", &["-j", "-H", "-A", &format!("/dev/{name}")], Duration::from_secs(15))
            .ok()
            .and_then(|(_, o)| serde_json::from_str::<Value>(&o).ok())
            .filter(|s| s.get("smart_status").is_some());
        list.push(parse_smartctl(model, media, num(&d["size"]).map(|s| s as u64), smart.as_ref()));
    }
    Ok(list)
}

#[cfg(any(not(any(windows, target_os = "macos")), test))]
fn parse_smartctl(name: String, media: &str, size_bytes: Option<u64>, smart: Option<&Value>) -> DriveHealth {
    let Some(s) = smart else {
        return DriveHealth {
            name,
            media: Some(media.into()),
            size_bytes,
            healthy: None,
            status: "Unknown (needs smartctl with permission to read the drive)".into(),
            wear_percent: None,
            temperature_c: None,
            power_on_hours: None,
        };
    };
    let passed = s["smart_status"]["passed"].as_bool();
    DriveHealth {
        name,
        media: Some(media.into()),
        size_bytes,
        healthy: passed,
        status: match passed {
            Some(true) => "PASSED".into(),
            Some(false) => "FAILING".into(),
            None => "Unknown".into(),
        },
        wear_percent: num(&s["nvme_smart_health_information_log"]["percentage_used"]).map(|w| w as f32),
        temperature_c: num(&s["temperature"]["current"]).map(|t| t as f32),
        power_on_hours: s["power_on_time"]["hours"].as_u64(),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn os_updates() -> Result<OsUpdates, String> {
    let reboot_required = std::path::Path::new("/var/run/reboot-required").exists();
    if let Ok((_, out)) = run("apt", &["list", "--upgradable"], UPDATES_TIMEOUT) {
        let titles: Vec<String> = out.lines().filter(|l| l.contains('/') && !l.starts_with("Listing")).filter_map(|l| l.split('/').next().map(str::to_string)).collect();
        return Ok(OsUpdates {
            source: "apt".into(),
            count: titles.len(),
            pending: titles.into_iter().take(MAX_UPDATE_TITLES).collect(),
            reboot_required,
            note: Some("From the last package list refresh (apt update).".into()),
        });
    }
    if let Ok((code, out)) = run("dnf", &["-q", "check-update"], UPDATES_TIMEOUT) {
        let titles: Vec<String> = if code == Some(100) {
            out.lines().filter(|l| !l.trim().is_empty() && !l.starts_with(' ')).filter_map(|l| l.split_whitespace().next().map(str::to_string)).collect()
        } else {
            Vec::new()
        };
        let reboot = reboot_required || run("needs-restarting", &["-r"], Duration::from_secs(30)).is_ok_and(|(c, _)| c == Some(1));
        return Ok(OsUpdates { source: "dnf".into(), count: titles.len(), pending: titles.into_iter().take(MAX_UPDATE_TITLES).collect(), reboot_required: reboot, note: None });
    }
    Err("no supported package manager found (apt or dnf)".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_windows_drives() {
        let one = json!({"name": "Samsung SSD 990 PRO", "media": "SSD", "bus": "NVMe", "size": 2000398934016u64, "health": "Healthy", "status": "OK", "wear": 3, "temp": 41, "hours": 812});
        let d = &parse_windows_drives(one)[0];
        assert_eq!((d.media.as_deref(), d.healthy, d.status.as_str()), (Some("NVMe"), Some(true), "Healthy"));
        assert_eq!((d.wear_percent, d.temperature_c, d.power_on_hours), (Some(3.0), Some(41.0), Some(812)));
        let list = parse_windows_drives(json!([
            {"name": "Old HDD", "media": "HDD", "bus": "SATA", "size": 1, "health": "Warning", "status": "Degraded", "wear": null, "temp": 0, "hours": null},
            {"name": "USB", "media": "Unspecified", "bus": "USB", "size": 0, "health": "", "status": "", "wear": null, "temp": null, "hours": null}
        ]));
        assert_eq!((list[0].healthy, list[0].status.as_str(), list[0].temperature_c), (Some(false), "Warning (Degraded)", None));
        assert_eq!((list[1].media.clone(), list[1].healthy, list[1].status.as_str(), list[1].size_bytes), (None, None, "Unknown", None));
    }

    #[test]
    fn reads_mac_drives() {
        let v = json!({"SPNVMeDataType": [{"_name": "Apple SSD Controller", "_items": [{"_name": "APPLE SSD AP1024Z", "device_model": "APPLE SSD AP1024Z", "size_in_bytes": 1000555581440u64, "smart_status": "Verified"}]}]});
        let d = parse_mac_drives(&v);
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].name.as_str(), d[0].media.as_deref(), d[0].healthy), ("APPLE SSD AP1024Z", Some("NVMe"), Some(true)));
    }

    #[test]
    fn reads_smartctl() {
        let s = json!({"smart_status": {"passed": true}, "nvme_smart_health_information_log": {"percentage_used": 7}, "temperature": {"current": 38}, "power_on_time": {"hours": 5000}});
        let d = parse_smartctl("WD SN850".into(), "NVMe", Some(1), Some(&s));
        assert_eq!((d.healthy, d.wear_percent, d.temperature_c, d.power_on_hours), (Some(true), Some(7.0), Some(38.0), Some(5000)));
        assert!(parse_smartctl("x".into(), "HDD", None, None).status.starts_with("Unknown"));
    }

    #[test]
    #[ignore = "asks this computer's OS (slow; goes online for updates)"]
    fn live_checkup() {
        println!("{:#?}", drives());
        println!("{:#?}", os_updates());
    }
}

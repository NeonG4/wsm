//! Agent self-update. The hub keeps signed builds; workstations download the one for their
//! platform from it. A build is only installed if its manifest is signed with the update key
//! compiled into the agent, it's newer than the running agent, and its SHA-256 matches, so a
//! compromised hub can't push code of its own.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A published version: one file per platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    /// Platform (see [`platform`]) → its build.
    pub files: BTreeMap<String, UpdateFile>,
    pub published_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateFile {
    /// File name in the hub's update folder.
    pub file: String,
    /// Lowercase hex.
    pub sha256: String,
    pub size: u64,
}

/// This build's platform: `windows-x86_64`, `macos-aarch64`, `linux-x86_64`…
pub fn platform() -> String {
    platform_of(std::env::consts::OS, std::env::consts::ARCH)
}

pub fn platform_of(os: &str, arch: &str) -> String {
    format!("{os}-{arch}")
}

/// Every platform builds are made for.
pub const PLATFORMS: [&str; 5] = ["windows-x86_64", "macos-aarch64", "macos-x86_64", "linux-x86_64", "linux-aarch64"];

/// The numeric parts of "1.2.3" (anything after `-` or `+` ignored).
fn parts(v: &str) -> Option<Vec<u64>> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    core.split('.').map(|p| p.parse().ok()).collect()
}

/// Is `candidate` a later version than `current`?
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parts(candidate), parts(current)) {
        (Some(mut a), Some(mut b)) => {
            let n = a.len().max(b.len());
            a.resize(n, 0);
            b.resize(n, 0);
            a > b
        }
        _ => false,
    }
}

/// A version string worth accepting: digits and dots, like "0.2.0".
pub fn valid_version(v: &str) -> bool {
    !v.is_empty() && v.len() <= 32 && parts(v).is_some_and(|p| (1..=4).contains(&p.len()))
}

/// What a workstation would get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub workstation_id: String,
    pub current: String,
    /// The newest published version with a build for this workstation, if newer.
    pub available: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("garbage", "0.1.0"));
        assert!(valid_version("0.2.0") && !valid_version("../x") && !valid_version("1.2.3.4.5"));
    }

    #[test]
    fn platform_names() {
        assert_eq!(platform_of("windows", "x86_64"), "windows-x86_64");
        assert!(PLATFORMS.contains(&platform().as_str()) || cfg!(not(any(windows, target_os = "macos", target_os = "linux"))));
    }
}

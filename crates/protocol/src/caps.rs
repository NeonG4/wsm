//! Per-workstation feature permissions.
//!
//! These are set **locally on each workstation** (settings page) and enforced by the agent.
//! The hub and phone only mirror them to decide what to show.
//!
//! Every feature has up to four switches: what the **phone** may read and change, and what
//! **Claude** (the hub's assistant) may read and change. Claude never gets more than the phone.

use serde::{Deserialize, Deserializer, Serialize};

use crate::Os;

/// Who may read and who may change one feature.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Access {
    /// The phone may look (list, view, download, get).
    pub read: bool,
    /// The phone may act (kill, run, upload, set, press).
    pub write: bool,
    /// Claude may look. Only counts while `read` is on.
    pub ai_read: bool,
    /// Claude may act. Only counts while `write` is on.
    pub ai_write: bool,
}

impl Access {
    pub const OFF: Access = Access { read: false, write: false, ai_read: false, ai_write: false };
    pub const READ: Access = Access { read: true, write: false, ai_read: false, ai_write: false };

    /// A legacy on/off toggle: on meant everything for the phone, nothing for Claude.
    pub const fn legacy(on: bool) -> Self {
        Access { read: on, write: on, ai_read: false, ai_write: false }
    }

    pub const fn can_read(&self) -> bool {
        self.read
    }
    pub const fn can_write(&self) -> bool {
        self.write
    }
    /// Is any part of this feature available to the phone?
    pub const fn any(&self) -> bool {
        self.read || self.write
    }
    pub const fn ai_can_read(&self) -> bool {
        self.read && self.ai_read
    }
    pub const fn ai_can_write(&self) -> bool {
        self.write && self.ai_write
    }
    pub const fn ai_any(&self) -> bool {
        self.ai_can_read() || self.ai_can_write()
    }

    /// Clear switches that don't apply to this kind of feature, and Claude switches whose
    /// phone switch is off.
    fn normalize(&mut self, kind: AccessKind) {
        match kind {
            AccessKind::Read => self.write = false,
            AccessKind::Write | AccessKind::WriteNoAi | AccessKind::WriteAiFollows => self.read = false,
            AccessKind::Both => {}
        }
        if kind == AccessKind::WriteNoAi {
            self.ai_write = false;
        }
        if kind == AccessKind::WriteAiFollows {
            self.ai_write = self.write;
        }
        self.ai_read &= self.read;
        self.ai_write &= self.write;
    }
}

/// Accepts a legacy `true`/`false` toggle as well as the full object.
impl<'de> Deserialize<'de> for Access {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Legacy(bool),
            Full {
                #[serde(default)]
                read: bool,
                #[serde(default)]
                write: bool,
                #[serde(default)]
                ai_read: bool,
                #[serde(default)]
                ai_write: bool,
            },
        }
        Ok(match Wire::deserialize(d)? {
            Wire::Legacy(on) => Access::legacy(on),
            Wire::Full { read, write, ai_read, ai_write } => Access { read, write, ai_read, ai_write },
        })
    }
}

/// Which switches make sense for a feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessKind {
    /// Looking only (stats, screen).
    Read,
    /// Acting only (power, input).
    Write,
    /// Both looking and acting (files: browse / upload).
    Both,
    /// Acting only, and never for Claude (the terminal).
    WriteNoAi,
    /// Acting only, and Claude always may while the phone may (Claude's HUD: it's there for
    /// Claude to use, not a permission to hold back).
    WriteAiFollows,
}

/// Describes one feature for the settings page.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct FeatureInfo {
    pub key: &'static str,
    pub title: &'static str,
    pub kind: AccessKind,
    /// What "read" allows (empty when it doesn't apply).
    pub read: &'static str,
    /// What "write" allows (empty when it doesn't apply).
    pub write: &'static str,
}

const fn feature(
    key: &'static str,
    title: &'static str,
    kind: AccessKind,
    read: &'static str,
    write: &'static str,
) -> FeatureInfo {
    FeatureInfo { key, title, kind, read, write }
}

/// Every feature, in settings-page order.
pub const FEATURES: &[FeatureInfo] = &[
    feature("stats", "Stats", AccessKind::Read, "CPU, memory, disks, GPU, network, temperatures and battery.", ""),
    feature("processes", "Processes", AccessKind::Both, "See running apps and processes.", "End processes."),
    feature("screen", "Screen", AccessKind::Read, "See the screen (snapshots and a live view).", ""),
    feature("camera", "Camera", AccessKind::Read, "See the webcam (snapshots and a live view). The camera light comes on.", ""),
    feature("location", "Location", AccessKind::Read, "Where this workstation is (location service, or approximate from its IP).", ""),
    feature("media", "Media", AccessKind::Both, "See what's playing and the volume level.", "Play, pause, skip, change the volume, mute."),
    feature("quick_controls", "Quick controls", AccessKind::Write, "", "Lock, turn the display off, open a link, show a message."),
    feature("input", "Mouse & keyboard", AccessKind::Write, "", "Move the pointer, click, scroll and type."),
    feature("hud", "Claude's HUD", AccessKind::WriteAiFollows, "", "A see-through overlay on this screen: Claude's notepad, plan and whiteboard stay up, and it lights up while Claude works here (its pointer, status, activity and markers). Claude always uses it while it's on; switching it off (here or from the phone's View tab) never stops Claude working. Messages show on it. Clicks go through it, and Claude's screenshots leave it out. Windows only for now."),
    feature("power", "Power", AccessKind::Write, "", "Shut down, restart, sleep, hibernate, sign out."),
    feature("launch_apps", "Apps", AccessKind::Both, "See the app list.", "Open apps."),
    feature("commands", "Quick commands", AccessKind::Both, "See the commands saved below.", "Run them (and only them)."),
    feature("services", "Services", AccessKind::Both, "See system services and Docker containers.", "Start, stop and restart them."),
    feature("files", "Files", AccessKind::Both, "Browse and download inside your home folder.", "Upload into your home folder."),
    feature("clipboard", "Clipboard", AccessKind::Both, "Get the clipboard text.", "Set the clipboard text."),
    feature("claude_code", "Claude Code activity", AccessKind::Read, "See when Claude Code sessions here start and finish working (their folder and the start of each reply), to queue things for when they're done. Needs Claude Code connected below.", ""),
    feature("claude_remote", "Claude Code remote", AccessKind::WriteNoAi, "", "In away mode, answer Claude Code's permission prompts and tell it what to do next from the phone. Never available to Claude."),
    feature("updates", "Agent updates", AccessKind::WriteNoAi, "", "Install signed Workstation Manager updates from the phone. Never available to Claude."),
    feature("terminal", "Terminal", AccessKind::WriteNoAi, "", "A full interactive shell: complete control of your account. Never available to Claude."),
];

/// What the phone (and Claude) may do on this workstation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "CapabilitiesWire")]
pub struct Capabilities {
    pub stats: Access,
    /// Read: list. Write: kill.
    pub processes: Access,
    /// Write only, never Claude.
    pub terminal: Access,
    /// Shell spawned for terminal sessions.
    pub shell: Shell,
    /// Shut down, restart, sleep, hibernate, sign out.
    pub power: Access,
    /// Lock, display off, open a link, show a message.
    pub quick_controls: Access,
    /// Remote mouse and keyboard.
    pub input: Access,
    /// Write: Claude's HUD overlay on the screen.
    pub hud: Access,
    /// Read: now playing and volume. Write: transport, volume, mute.
    pub media: Access,
    pub screen: Access,
    pub camera: Access,
    /// Read: app list. Write: open apps.
    pub launch_apps: Access,
    pub location: Access,
    /// Read: list saved commands. Write: run them.
    pub commands: Access,
    /// Read: list. Write: start / stop / restart.
    pub services: Access,
    /// Read: browse and download. Write: upload.
    pub files: Access,
    /// Read: get. Write: set.
    pub clipboard: Access,
    /// Read: when Claude Code sessions start and finish working (from its hooks).
    pub claude_code: Access,
    /// Write: answer Claude Code's prompts and reply to it (away mode). Never Claude.
    pub claude_remote: Access,
    /// Write: install agent updates. Never Claude.
    pub updates: Access,
    /// Claude's risky actions here (power, ending processes, services, saved commands, saving
    /// files) wait for the user's OK. Off: Claude just does them (within its switches).
    pub confirm_risky: bool,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            stats: Access::READ,
            processes: Access::READ,
            terminal: Access::OFF,
            shell: Shell::default_for(Os::current()),
            power: Access::OFF,
            quick_controls: Access::OFF,
            input: Access::OFF,
            hud: Access::OFF,
            media: Access::OFF,
            screen: Access::OFF,
            camera: Access::OFF,
            launch_apps: Access::OFF,
            location: Access::OFF,
            commands: Access::OFF,
            services: Access::OFF,
            files: Access::OFF,
            clipboard: Access::OFF,
            claude_code: Access::OFF,
            claude_remote: Access::OFF,
            updates: Access::OFF,
            confirm_risky: true,
        }
    }
}

impl Capabilities {
    /// The switches for one feature by its key in [`FEATURES`].
    pub fn get(&self, key: &str) -> Option<&Access> {
        Some(match key {
            "stats" => &self.stats,
            "processes" => &self.processes,
            "terminal" => &self.terminal,
            "power" => &self.power,
            "quick_controls" => &self.quick_controls,
            "input" => &self.input,
            "hud" => &self.hud,
            "media" => &self.media,
            "screen" => &self.screen,
            "camera" => &self.camera,
            "launch_apps" => &self.launch_apps,
            "location" => &self.location,
            "commands" => &self.commands,
            "services" => &self.services,
            "files" => &self.files,
            "clipboard" => &self.clipboard,
            "claude_code" => &self.claude_code,
            "claude_remote" => &self.claude_remote,
            "updates" => &self.updates,
            _ => return None,
        })
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Access> {
        Some(match key {
            "stats" => &mut self.stats,
            "processes" => &mut self.processes,
            "terminal" => &mut self.terminal,
            "power" => &mut self.power,
            "quick_controls" => &mut self.quick_controls,
            "input" => &mut self.input,
            "hud" => &mut self.hud,
            "media" => &mut self.media,
            "screen" => &mut self.screen,
            "camera" => &mut self.camera,
            "launch_apps" => &mut self.launch_apps,
            "location" => &mut self.location,
            "commands" => &mut self.commands,
            "services" => &mut self.services,
            "files" => &mut self.files,
            "clipboard" => &mut self.clipboard,
            "claude_code" => &mut self.claude_code,
            "claude_remote" => &mut self.claude_remote,
            "updates" => &mut self.updates,
            _ => return None,
        })
    }

    /// Clear switches that don't apply. Deserializing always does this.
    pub fn normalize(mut self) -> Self {
        for f in FEATURES {
            if let Some(a) = self.get_mut(f.key) {
                a.normalize(f.kind);
            }
        }
        self
    }

    /// What Claude may do, as plain read/write switches: the agent checks requests Claude makes
    /// against this instead of the phone's switches.
    pub fn for_ai(&self) -> Capabilities {
        let mut c = self.clone();
        for f in FEATURES {
            if let Some(a) = c.get_mut(f.key) {
                let (read, write) = (a.ai_can_read(), a.ai_can_write());
                *a = Access { read, write, ai_read: read, ai_write: write };
            }
        }
        // Never, whatever the switches say.
        c.terminal = Access::OFF;
        c.claude_remote = Access::OFF;
        c.updates = Access::OFF;
        c
    }

    /// Is anything at all available to Claude here?
    pub fn ai_any(&self) -> bool {
        FEATURES.iter().any(|f| self.get(f.key).is_some_and(Access::ai_any))
    }
}

/// On-the-wire / on-disk shape, accepting older agents' and configs' plain toggles.
#[derive(Default, Deserialize)]
#[serde(default)]
struct CapabilitiesWire {
    stats: Option<Access>,
    processes: Option<Access>,
    /// Legacy: kill used to be its own toggle.
    kill_process: Option<bool>,
    terminal: Option<Access>,
    shell: Option<Shell>,
    power: Option<Access>,
    quick_controls: Option<Access>,
    input: Option<Access>,
    hud: Option<Access>,
    media: Option<Access>,
    screen: Option<Access>,
    camera: Option<Access>,
    launch_apps: Option<Access>,
    location: Option<Access>,
    commands: Option<Access>,
    services: Option<Access>,
    files: Option<Access>,
    clipboard: Option<Access>,
    claude_code: Option<Access>,
    claude_remote: Option<Access>,
    updates: Option<Access>,
    confirm_risky: Option<bool>,
}

impl From<CapabilitiesWire> for Capabilities {
    fn from(w: CapabilitiesWire) -> Self {
        let d = Capabilities::default();
        let mut processes = w.processes.unwrap_or(d.processes);
        if let Some(kill) = w.kill_process {
            // Legacy configs: `processes: true` meant "list"; kill was separate.
            processes.write = processes.read && kill;
        }
        let quick_controls = w.quick_controls.unwrap_or(d.quick_controls);
        // Media keys and volume used to be quick controls.
        let media = w.media.unwrap_or(if quick_controls.write { Access::legacy(true) } else { d.media });
        Capabilities {
            stats: w.stats.unwrap_or(d.stats),
            processes,
            terminal: w.terminal.unwrap_or(d.terminal),
            shell: w.shell.unwrap_or(d.shell),
            power: w.power.unwrap_or(d.power),
            quick_controls,
            input: w.input.unwrap_or(d.input),
            hud: w.hud.unwrap_or(d.hud),
            media,
            screen: w.screen.unwrap_or(d.screen),
            camera: w.camera.unwrap_or(d.camera),
            launch_apps: w.launch_apps.unwrap_or(d.launch_apps),
            location: w.location.unwrap_or(d.location),
            commands: w.commands.unwrap_or(d.commands),
            services: w.services.unwrap_or(d.services),
            files: w.files.unwrap_or(d.files),
            clipboard: w.clipboard.unwrap_or(d.clipboard),
            claude_code: w.claude_code.unwrap_or(d.claude_code),
            claude_remote: w.claude_remote.unwrap_or(d.claude_remote),
            updates: w.updates.unwrap_or(d.updates),
            confirm_risky: w.confirm_risky.unwrap_or(d.confirm_risky),
        }
        .normalize()
    }
}

/// Shells the agent knows how to launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shell {
    /// The user's login shell (`$SHELL` on Unix, PowerShell on Windows).
    System,
    Zsh,
    Bash,
    Fish,
    Sh,
    /// PowerShell 7+ (`pwsh`).
    Pwsh,
    /// Windows PowerShell 5.1 (`powershell.exe`).
    Powershell,
    Cmd,
}

impl Shell {
    pub const fn default_for(os: Os) -> Self {
        match os {
            Os::Macos => Shell::Zsh,
            _ => Shell::System,
        }
    }

    /// Shells that make sense to offer on a given OS.
    pub fn options_for(os: Os) -> &'static [Shell] {
        match os {
            Os::Windows => &[Shell::System, Shell::Pwsh, Shell::Powershell, Shell::Cmd, Shell::Bash],
            Os::Macos => &[Shell::System, Shell::Zsh, Shell::Bash, Shell::Fish, Shell::Sh, Shell::Pwsh],
            Os::Linux | Os::Other => {
                &[Shell::System, Shell::Bash, Shell::Zsh, Shell::Fish, Shell::Sh, Shell::Pwsh]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risky_things_off_by_default() {
        let c = Capabilities::default();
        assert!(!c.terminal.any());
        assert!(c.processes.can_read() && !c.processes.can_write());
        assert!(!c.power.any() && !c.quick_controls.any() && !c.input.any() && !c.hud.any());
        assert!(!c.screen.any() && !c.camera.any());
        assert!(!c.ai_any());
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let c: Capabilities = serde_json::from_str(r#"{"terminal":true}"#).unwrap();
        assert!(c.terminal.can_write());
        assert!(c.stats.can_read());
    }

    #[test]
    fn legacy_toggles_upgrade() {
        let json = r#"{"stats":true,"processes":true,"kill_process":true,"terminal":false,"shell":"pwsh",
            "power":true,"quick_controls":true,"screen":true,"camera":false,"launch_apps":true,
            "location":false,"commands":true,"services":false,"files":true,"clipboard":true}"#;
        let c: Capabilities = serde_json::from_str(json).unwrap();
        assert_eq!(c.processes, Access::legacy(true));
        assert_eq!(c.files, Access::legacy(true));
        assert_eq!(c.shell, Shell::Pwsh);
        // Read-only features drop the write half of a legacy `true`...
        assert_eq!(c.screen, Access::READ);
        assert!(c.stats.can_read() && !c.stats.can_write());
        // ...and write-only features the read half.
        assert!(c.power.can_write() && !c.power.can_read());
        // Media keys used to be part of quick controls.
        assert!(c.media.can_write() && c.media.can_read());
        assert!(!c.ai_any());
    }

    #[test]
    fn legacy_kill_needs_processes() {
        let c: Capabilities = serde_json::from_str(r#"{"processes":false,"kill_process":true}"#).unwrap();
        assert!(!c.processes.any());
        let c: Capabilities = serde_json::from_str(r#"{"processes":true,"kill_process":false}"#).unwrap();
        assert!(c.processes.can_read() && !c.processes.can_write());
    }

    #[test]
    fn claude_never_exceeds_the_phone() {
        let json = r#"{"files":{"read":false,"write":true,"ai_read":true,"ai_write":true},
            "terminal":{"write":true,"ai_write":true},
            "screen":{"read":true,"write":true,"ai_read":true,"ai_write":true}}"#;
        let c: Capabilities = serde_json::from_str(json).unwrap();
        assert!(!c.files.ai_can_read() && !c.files.ai_read, "phone can't read, so Claude can't");
        assert!(c.files.ai_can_write());
        assert!(c.terminal.can_write() && !c.terminal.ai_can_write(), "never Claude in the terminal");
        assert!(c.screen.ai_can_read() && !c.screen.can_write());
    }

    #[test]
    fn claude_view_of_the_switches() {
        let c = Capabilities {
            files: Access { read: true, write: true, ai_read: true, ai_write: false },
            terminal: Access { read: false, write: true, ai_read: false, ai_write: false },
            ..Capabilities::default()
        };
        let ai = c.for_ai();
        assert!(ai.files.can_read() && !ai.files.can_write());
        assert!(!ai.stats.can_read(), "the phone's stats switch isn't Claude's");
        assert!(!ai.terminal.any());
        let all = Capabilities {
            claude_remote: Access { read: false, write: true, ai_read: false, ai_write: true },
            updates: Access { read: false, write: true, ai_read: false, ai_write: true },
            ..Capabilities::default()
        }
        .normalize();
        assert!(all.claude_remote.can_write() && !all.claude_remote.ai_can_write(), "never Claude");
        assert!(!all.for_ai().updates.any());
    }

    #[test]
    fn round_trips() {
        let c = Capabilities {
            files: Access { read: true, write: true, ai_read: true, ai_write: false },
            ..Capabilities::default()
        };
        let back: Capabilities = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn claude_uses_the_hud_whenever_it_is_on() {
        let c = Capabilities { hud: Access { read: false, write: true, ai_read: false, ai_write: false }, ..Capabilities::default() }.normalize();
        assert!(c.hud.ai_can_write() && c.for_ai().hud.can_write());
        let off = Capabilities { hud: Access { read: false, write: false, ai_read: false, ai_write: true }, ..Capabilities::default() }.normalize();
        assert!(!off.hud.ai_can_write());
        let wire: Capabilities = serde_json::from_str(r#"{"hud":{"write":true}}"#).unwrap();
        assert!(wire.hud.ai_can_write(), "old configs get it too");
    }

    #[test]
    fn every_feature_has_a_field() {
        let c = Capabilities::default();
        for f in FEATURES {
            assert!(c.get(f.key).is_some(), "{}", f.key);
        }
        assert_eq!(FEATURES.len(), 19);
    }

    #[test]
    fn default_shell_is_offered_on_every_os() {
        for os in [Os::Windows, Os::Macos, Os::Linux] {
            assert!(Shell::options_for(os).contains(&Shell::default_for(os)));
        }
    }
}

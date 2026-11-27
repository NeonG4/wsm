//! JSON control messages exchanged over WebSockets.

use serde::{Deserialize, Serialize};

use crate::{Capabilities, Control, PendingPower, ProcessInfo, Stats, WorkstationInfo};

/// What to capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureSource {
    Screen,
    Camera,
}

/// An app the phone may open: only ids from this list can be launched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchableApp {
    pub id: String,
    pub name: String,
}

/// A command saved on the workstation that phones may run (by name only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCommand {
    pub name: String,
    pub command: String,
}

/// Longest value for one `{{parameter}}` of a saved command.
pub const MAX_PARAM_LEN: usize = 200;
/// Most parameters a saved command can have.
pub const MAX_PARAMS: usize = 5;

impl SavedCommand {
    /// The `{{name}}` placeholders in the command, in order, without repeats. Names are letters,
    /// digits and `_`, starting with a letter.
    pub fn params(&self) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        let mut rest = self.command.as_str();
        while let Some(start) = rest.find("{{") {
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else { break };
            let name = after[..end].trim();
            let ok = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && name.len() <= 30
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if ok && !found.iter().any(|f| f == name) {
                found.push(name.to_string());
            }
            rest = &after[end + 2..];
        }
        found
    }

    /// The command with every `{{name}}` replaced by its value, quoted for the shell. Values may
    /// only use letters, digits, spaces and `. _ - / : @ + , =`, so nothing in them can break out
    /// of the quotes on any shell.
    pub fn fill(&self, values: &std::collections::BTreeMap<String, String>) -> Result<String, String> {
        let mut out = self.command.clone();
        for name in self.params() {
            let value = values.get(&name).map(|v| v.trim()).unwrap_or("");
            check_param_value(&name, value)?;
            let quoted = format!("'{value}'");
            out = out.replace(&format!("{{{{{name}}}}}"), &quoted).replace(&format!("{{{{ {name} }}}}"), &quoted);
        }
        Ok(out)
    }
}

/// Is this a safe value for a command parameter?
pub fn check_param_value(name: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("give a value for {name}"));
    }
    if value.chars().count() > MAX_PARAM_LEN {
        return Err(format!("the value for {name} is too long"));
    }
    if let Some(bad) = value.chars().find(|c| !(c.is_ascii_alphanumeric() || " ._-/:@+,=".contains(*c))) {
        return Err(format!("“{bad}” can't be used in {name} (letters, digits, spaces and . _ - / : @ + , = only)"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOutput {
    pub exit_code: Option<i32>,
    /// stdout then stderr, trimmed to the last few KB.
    pub output: String,
    pub timed_out: bool,
}

/// Longest title / body accepted for a message from a workstation (`wsm notify`, `wsm done`).
pub const MAX_NOTIFY_TITLE: usize = 120;
pub const MAX_NOTIFY_BODY: usize = 500;

/// A saved command started from a phone with "run in the background, tell me when it's done".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRun {
    pub id: u64,
    pub workstation_id: String,
    pub name: String,
    pub started_ms: u64,
    /// `None` while it's still running.
    pub finished_ms: Option<u64>,
    pub output: Option<CommandOutput>,
    /// Set if the workstation went away before the command finished.
    #[serde(default)]
    pub lost: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceKind {
    /// Windows service, systemd unit, or launchd job.
    System,
    Docker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceInfo {
    pub kind: ServiceKind,
    /// What actions use: service name or container id.
    pub id: String,
    pub name: String,
    /// "running", "stopped", "exited", … as the OS/Docker reports it.
    pub state: String,
    pub running: bool,
    /// Extra detail: Docker image, start type, description.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
}

/// Largest file moved between phone and workstation in one go.
pub const MAX_FILE_BYTES: u64 = 25 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_ms: Option<u64>,
}

/// A folder's contents. Paths are relative to the user's home folder, with `/` separators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirListing {
    pub path: String,
    pub entries: Vec<FileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileData {
    pub name: String,
    pub data_base64: String,
}

/// Where a workstation is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
    /// Radius in meters the true position is likely within.
    pub accuracy_m: Option<f64>,
    /// "os" (the system location service) or "ip" (approximate, from the public IP address).
    pub source: String,
    /// Place name when known (IP lookups give a city).
    pub place: Option<String>,
    pub timestamp_ms: u64,
}

/// A captured JPEG. Base64 inside JSON on the agent link; the phone gets raw JPEG bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapturedImage {
    pub jpeg_base64: String,
    pub width: u32,
    pub height: u32,
}

/// A close-up of the screen around the mouse pointer (the Remote tab's "where is it" view).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorShot {
    pub image: CapturedImage,
    /// Where the pointer is in the picture, as fractions (0..1) of its width and height.
    pub x: f32,
    pub y: f32,
}

/// Closest and widest views around the pointer: half the captured square's side, in screen pixels.
pub const CURSOR_RADIUS: std::ops::RangeInclusive<u32> = 40..=1000;

/// Correlates a request with its response.
pub type RequestId = u64;
/// Identifies one terminal session; also the prefix of binary terminal frames.
pub type SessionId = u32;

/// Agent → hub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentToHub {
    /// First message after connecting.
    Hello {
        protocol_version: u32,
        /// Agent token issued at join time. `None` for the primary's own agent on localhost.
        token: Option<String>,
        info: WorkstationInfo,
        capabilities: Capabilities,
        /// Set by agents that take part in the mesh: the hub answers with `MeshGrant`.
        /// Older hubs ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mesh: Option<crate::mesh::MeshHello>,
    },
    /// Liveness ping, every few seconds.
    Heartbeat,
    Stats { stats: Stats },
    /// The user flipped a toggle on the workstation.
    CapabilitiesChanged { capabilities: Capabilities },
    /// The user renamed the workstation.
    InfoChanged { info: WorkstationInfo },
    ProcessList { request_id: RequestId, processes: Vec<ProcessInfo> },
    KillResult { request_id: RequestId, result: Result<(), String> },
    ControlResult { request_id: RequestId, result: Result<(), String> },
    CaptureResult { request_id: RequestId, result: Result<CapturedImage, String> },
    CursorResult { request_id: RequestId, result: Result<CursorShot, String> },
    HudResult { request_id: RequestId, result: Result<crate::hud::HudState, String> },
    AppList { request_id: RequestId, result: Result<Vec<LaunchableApp>, String> },
    LocationResult { request_id: RequestId, result: Result<Location, String> },
    CommandList {
        request_id: RequestId,
        commands: Vec<String>,
        /// Commands that take values: name → their `{{parameters}}`.
        #[serde(default)]
        params: std::collections::BTreeMap<String, Vec<String>>,
    },
    /// Newest activity-log entries first.
    ActivityResult { request_id: RequestId, lines: Vec<String> },
    DirResult { request_id: RequestId, result: Result<DirListing, String> },
    FileResult { request_id: RequestId, result: Result<FileData, String> },
    /// The name the upload was saved as.
    WriteResult { request_id: RequestId, result: Result<String, String> },
    /// Clipboard text (`None` if it holds no text).
    ClipboardResult { request_id: RequestId, result: Result<Option<String>, String> },
    CommandResult { request_id: RequestId, result: Result<CommandOutput, String> },
    ServiceList { request_id: RequestId, result: Result<Vec<ServiceInfo>, String> },
    ServiceResult { request_id: RequestId, result: Result<(), String> },
    /// The app's name, or why it couldn't be opened.
    LaunchResult { request_id: RequestId, result: Result<String, String> },
    /// Answer to `WatchProcess`: the process name, or why it can't be watched.
    WatchResult { request_id: RequestId, result: Result<String, String> },
    /// A watched process has ended.
    ProcessExited { pid: u32, name: String, ran_secs: Option<u64> },
    TermOpened { session: SessionId },
    TermExited { session: SessionId, code: Option<i32> },
    /// A terminal session couldn't start or was cut off (feature turned off, shell missing…).
    TermFailed { session: SessionId, message: String },
    /// Clean shutdown (user quit, OS shutting down), so the phone can show "shut down" instead of "lost".
    GoingOffline,
    /// Claude Code started or finished working on a prompt here (from its hooks).
    ClaudeActivity {
        session_id: String,
        cwd: String,
        state: crate::ClaudeState,
        #[serde(default)]
        last_message: Option<String>,
    },
    /// A message for the phones from this workstation (`wsm notify`, `wsm done`).
    Notify {
        title: String,
        body: String,
        #[serde(default)]
        tag: Option<String>,
    },
    MediaResult { request_id: RequestId, result: Result<crate::MediaInfo, String> },
    /// A Claude Code hook is holding Claude Code until the phone answers (away mode).
    ClaudeAsk { ask: crate::ClaudeAsk },
    /// A held hook stopped waiting (answered in the terminal, timed out, away mode off).
    ClaudeAskEnded { id: String },
    /// Away mode turned on or off (also sent after connecting).
    ClaudeAway { away: bool },
    TailResult { request_id: RequestId, result: Result<crate::FileTail, String> },
    SizesResult { request_id: RequestId, result: Result<crate::FolderSizes, String> },
    DrivesResult { request_id: RequestId, result: Result<Vec<crate::DriveHealth>, String> },
    UpdatesResult { request_id: RequestId, result: Result<crate::OsUpdates, String> },
    /// Answer to `InstallUpdate`: the version now installed (the agent restarts right after).
    InstallResult { request_id: RequestId, result: Result<String, String> },
    /// A background run of a saved command (see `HubToAgent::RunCommand::background_run`) ended.
    CommandFinished { run_id: u64, output: CommandOutput },
    /// A request was refused or failed.
    Error { request_id: Option<RequestId>, message: String },
}

/// Hub → agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubToAgent {
    /// Hello accepted.
    Welcome,
    /// Hello refused (bad token, incompatible version). The hub closes the socket afterwards.
    Rejected { reason: String },
    /// This workstation's mesh certificate and who else is in the mesh (only sent to agents that
    /// asked with `Hello::mesh`, so older agents never see it).
    MeshGrant { grant: crate::mesh::MeshGrant },
    /// Mesh members or unpaired phones changed.
    MeshPeers {
        peers: Vec<crate::mesh::PeerAddr>,
        #[serde(default)]
        revoked: Vec<String>,
    },
    ListProcesses { request_id: RequestId },
    KillProcess { request_id: RequestId, pid: u32 },
    /// The screen around the mouse pointer. Needs the screen's read switch.
    CaptureCursor {
        request_id: RequestId,
        /// Half the side of the square to capture, in screen pixels (see `CURSOR_RADIUS`).
        radius: u32,
        /// Scale down to at most this width.
        max_width: u32,
        #[serde(default)]
        requested_by: Option<String>,
    },
    Capture {
        request_id: RequestId,
        source: CaptureSource,
        /// Scale down to at most this width (phones don't need 4K).
        max_width: u32,
        #[serde(default)]
        requested_by: Option<String>,
        /// Leave Claude's HUD out of the picture (Claude's own screenshots).
        #[serde(default)]
        hide_hud: bool,
    },
    ListApps { request_id: RequestId },
    ListCommands { request_id: RequestId },
    GetActivity { request_id: RequestId },
    ListDir { request_id: RequestId, path: String },
    ReadFile {
        request_id: RequestId,
        path: String,
        #[serde(default)]
        requested_by: Option<String>,
    },
    WriteFile {
        request_id: RequestId,
        dir: String,
        name: String,
        data_base64: String,
        #[serde(default)]
        requested_by: Option<String>,
    },
    /// What's playing and the volume.
    GetMedia { request_id: RequestId },
    /// A request Claude (the hub's assistant) makes: the agent checks it against the
    /// workstation's **Claude** switches instead of the phone's.
    Assisted { inner: Box<HubToAgent> },
    /// Draw on Claude's HUD (or read it). Needs the HUD's write switch.
    Hud { request_id: RequestId, op: crate::hud::HudOp, requested_by: String },
    /// Mouse and keyboard events to inject, in order. No answer is sent.
    Input {
        events: Vec<crate::InputEvent>,
        #[serde(default)]
        requested_by: Option<String>,
    },
    GetClipboard { request_id: RequestId },
    SetClipboard { request_id: RequestId, text: String },
    RunCommand {
        request_id: RequestId,
        name: String,
        #[serde(default)]
        requested_by: Option<String>,
        /// Set: answer right away (empty output) and send `CommandFinished` with this id later,
        /// with no 2-minute limit.
        #[serde(default)]
        background_run: Option<u64>,
        /// Values for the command's `{{parameters}}`.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        args: std::collections::BTreeMap<String, String>,
    },
    ListServices { request_id: RequestId },
    ServiceAction {
        request_id: RequestId,
        kind: ServiceKind,
        id: String,
        action: ServiceAction,
        #[serde(default)]
        requested_by: Option<String>,
    },
    GetLocation {
        request_id: RequestId,
        #[serde(default)]
        requested_by: Option<String>,
    },
    LaunchApp {
        request_id: RequestId,
        id: String,
        #[serde(default)]
        requested_by: Option<String>,
    },
    /// Tell the hub when this process ends (for "notify me when it finishes").
    WatchProcess { request_id: RequestId, pid: u32 },
    Control {
        request_id: RequestId,
        control: Control,
        /// Name of the phone that asked, for the workstation's log.
        #[serde(default)]
        requested_by: Option<String>,
    },
    TermOpen {
        session: SessionId,
        cols: u16,
        rows: u16,
        /// Name of the phone that asked, for the workstation's audit log.
        #[serde(default)]
        requested_by: Option<String>,
    },
    TermResize { session: SessionId, cols: u16, rows: u16 },
    /// The phone's answer to a held Claude Code hook.
    ClaudeAnswer { id: String, answer: crate::ClaudeAnswer, requested_by: String },
    /// A message for a Claude Code session, handed over the next time it stops.
    ClaudeMessage { session_id: String, text: String, requested_by: String },
    SetClaudeAway { away: bool, requested_by: String },
    /// The end of a text file inside the home folder, or what was added after `from`.
    TailFile { request_id: RequestId, path: String, #[serde(default)] from: Option<u64> },
    /// What takes up the space in a folder inside the home folder.
    FolderSizes { request_id: RequestId, path: String },
    GetDrives { request_id: RequestId },
    GetOsUpdates { request_id: RequestId },
    /// Install a newer agent: `manifest` is the signed manifest's exact JSON text.
    InstallUpdate { request_id: RequestId, manifest: String, signature: String, requested_by: String },
    TermClose { session: SessionId },
}

/// Connection state of a workstation, as seen by the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    Online,
    /// The agent said goodbye (`GoingOffline`).
    ShutDown,
    /// Heartbeats stopped or the socket dropped unexpectedly.
    Lost,
}

/// Everything the phone needs to render one workstation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkstationView {
    pub info: WorkstationInfo,
    pub capabilities: Capabilities,
    pub presence: Presence,
    /// Unix ms of the last message from the agent.
    pub last_seen_ms: u64,
    /// Most recent stats sample, if stats are enabled.
    pub stats: Option<Stats>,
    /// A shutdown/restart scheduled from a phone that hasn't happened yet.
    #[serde(default)]
    pub pending_power: Option<PendingPower>,
}

/// Hub → phone, over `/ws/phone`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
// Serialized straight away and never held in bulk, so the size difference costs nothing.
#[allow(clippy::large_enum_variant)]
pub enum HubToPhone {
    /// Full state, sent on connect.
    Snapshot { workstations: Vec<WorkstationView> },
    /// A workstation's info, capabilities or presence changed.
    Workstation { workstation: WorkstationView },
    /// High-frequency stats update.
    Stats { id: String, stats: Stats },
    Removed { id: String },
}

/// Phone → hub, over `/ws/phone`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PhoneToHub {
    /// Must be the first message. Browsers can't set headers on WebSockets, and a token in
    /// the URL could end up in logs, so it travels in the first message instead.
    Auth { token: String },
}

/// Phone → hub on `/ws/term/{workstation id}`. Keystrokes travel as binary frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TermClient {
    /// Must be the first message: authenticate and give the initial terminal size. `resume`
    /// reattaches to a session this phone left running (a new one starts if it's gone).
    Start {
        token: String,
        cols: u16,
        rows: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<SessionId>,
    },
    Resize { cols: u16, rows: u16 },
    /// End the session (closing the socket only detaches: the shell keeps running).
    Close,
}

/// Hub → phone on `/ws/term/...` (text frames). Terminal output travels as binary frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TermServer {
    /// The session is ready. `resumed`: it's one that was left running, and its recent output
    /// follows (the phone should clear its screen first).
    Opened { session: SessionId, resumed: bool },
    Exited { code: Option<i32> },
    Error { message: String },
}

/// WebSocket close code the hub uses when a phone's token is missing, invalid, or revoked.
/// The phone should forget its token and show the pairing screen.
pub const CLOSE_UNAUTHORIZED: u16 = 4401;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Os, PROTOCOL_VERSION};

    fn info() -> WorkstationInfo {
        WorkstationInfo {
            id: "ws-1".into(),
            name: "Desk PC".into(),
            hostname: "desk".into(),
            os: Os::Windows,
            os_version: "Windows 11".into(),
            arch: "x86_64".into(),
            agent_version: "0.1.0".into(),
            is_primary: true,
            mac_addresses: vec![],
        }
    }

    fn roundtrip<T>(v: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de>,
    {
        serde_json::from_str(&serde_json::to_string(v).unwrap()).unwrap()
    }

    #[test]
    fn agent_messages_roundtrip() {
        let msgs = [
            AgentToHub::Hello {
                protocol_version: PROTOCOL_VERSION,
                token: None,
                info: info(),
                capabilities: Capabilities::default(),
                mesh: None,
            },
            AgentToHub::Heartbeat,
            AgentToHub::KillResult { request_id: 7, result: Err("denied".into()) },
            AgentToHub::GoingOffline,
            AgentToHub::Notify { title: "Build finished".into(), body: "Took 3 min.".into(), tag: None },
            AgentToHub::CommandFinished {
                run_id: 4,
                output: CommandOutput { exit_code: Some(0), output: "ok".into(), timed_out: false },
            },
        ];
        for m in msgs {
            assert_eq!(roundtrip(&m), m);
        }
    }

    #[test]
    fn command_parameters_are_found_and_filled_safely() {
        let c = SavedCommand { name: "Deploy".into(), command: "git checkout {{branch}} && deploy {{ env }} {{branch}} ${HOME} {x}".into() };
        assert_eq!(c.params(), ["branch", "env"]);
        let mut v = std::collections::BTreeMap::new();
        v.insert("branch".to_string(), "feature/login-2".to_string());
        assert_eq!(c.fill(&v).unwrap_err(), "give a value for env");
        v.insert("env".to_string(), "prod".to_string());
        assert_eq!(c.fill(&v).unwrap(), "git checkout 'feature/login-2' && deploy 'prod' 'feature/login-2' ${HOME} {x}");
        for bad in ["a;b", "$(x)", "a'b", "a\"b", "`x`", "a|b", "a\nb", r"a\b", "%PATH%"] {
            v.insert("env".to_string(), bad.to_string());
            assert!(c.fill(&v).is_err(), "{bad}");
        }
        let plain = SavedCommand { name: "x".into(), command: "echo hi".into() };
        assert!(plain.params().is_empty());
        assert_eq!(plain.fill(&Default::default()).unwrap(), "echo hi");
    }

    #[test]
    fn hello_from_an_older_agent_still_parses() {
        let mut v = serde_json::to_value(AgentToHub::Hello {
            protocol_version: PROTOCOL_VERSION,
            token: None,
            info: info(),
            capabilities: Capabilities::default(),
            mesh: None,
        })
        .unwrap();
        assert!(v.get("mesh").is_none());
        v["mesh"] = serde_json::json!({"node_key": "k", "endpoint": "https://a"});
        let AgentToHub::Hello { mesh, .. } = serde_json::from_value(v).unwrap() else { panic!() };
        assert_eq!(mesh.unwrap().endpoint.as_deref(), Some("https://a"));
    }

    #[test]
    fn term_open_without_requester_still_parses() {
        let m: HubToAgent =
            serde_json::from_str(r#"{"type":"term_open","session":1,"cols":80,"rows":24}"#).unwrap();
        assert_eq!(m, HubToAgent::TermOpen { session: 1, cols: 80, rows: 24, requested_by: None });
    }

    #[test]
    fn term_client_shape() {
        let m: TermClient =
            serde_json::from_str(r#"{"type":"start","token":"t","cols":100,"rows":30}"#).unwrap();
        assert_eq!(m, TermClient::Start { token: "t".into(), cols: 100, rows: 30, resume: None });
    }

    #[test]
    fn tagged_json_shape() {
        let json = serde_json::to_value(HubToAgent::KillProcess { request_id: 1, pid: 42 }).unwrap();
        assert_eq!(json, serde_json::json!({"type": "kill_process", "request_id": 1, "pid": 42}));
    }

    #[test]
    fn phone_snapshot_roundtrip() {
        let m = HubToPhone::Snapshot {
            workstations: vec![WorkstationView {
                info: info(),
                capabilities: Capabilities::default(),
                presence: Presence::Lost,
                last_seen_ms: 1,
                stats: None,
                pending_power: None,
            }],
        };
        assert_eq!(roundtrip(&m), m);
    }
}

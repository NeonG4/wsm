// Mirrors crates/protocol (hub → phone side). Keep in sync with the Rust types.

export type Os = 'windows' | 'macos' | 'linux' | 'other';
export type Shell = 'system' | 'zsh' | 'bash' | 'fish' | 'sh' | 'pwsh' | 'powershell' | 'cmd';
export type Presence = 'online' | 'shut_down' | 'lost';

/** Who may read and who may change one feature. Claude's switches only count while the phone's are on. */
export interface Access {
  read: boolean;
  write: boolean;
  ai_read: boolean;
  ai_write: boolean;
}

export interface Capabilities {
  stats: Access;
  /** Read: list. Write: end processes. */
  processes: Access;
  /** Write only. */
  terminal: Access;
  shell: Shell;
  /** Shut down, restart, sleep, hibernate, sign out. */
  power: Access;
  /** Lock, display off, open a link, show a message. */
  quick_controls: Access;
  /** Remote mouse and keyboard. */
  input: Access;
  /** Claude's HUD overlay on the screen. Optional: older agents don't send it. */
  hud?: Access;
  /** Read: now playing and volume. Write: transport, volume, mute. */
  media: Access;
  screen: Access;
  camera: Access;
  /** Read: app list. Write: open apps. */
  launch_apps: Access;
  location: Access;
  /** Read: list. Write: run. */
  commands: Access;
  services: Access;
  /** Read: browse and download. Write: upload. */
  files: Access;
  /** Read: get. Write: set. */
  clipboard: Access;
  /** Read: when Claude Code sessions start and finish working. */
  claude_code: Access;
  /** Write: answer Claude Code's prompts and reply to it in away mode. Never Claude. */
  claude_remote?: Access;
  /** Write: install agent updates. Never Claude. */
  updates?: Access;
  /** Claude's risky actions here wait for the user's OK (off: it just does them). */
  confirm_risky: boolean;
}

/** Is any part of this feature available to the phone? */
export const any = (a: Access | undefined) => !!a && (a.read || a.write);

export interface FileEntry {
  name: string;
  is_dir: boolean;
  size: number;
  modified_ms: number | null;
}

export interface DirListing {
  /** Relative to the home folder, '/'-separated; '' is home itself. */
  path: string;
  entries: FileEntry[];
}

export interface CommandOutput {
  exit_code: number | null;
  output: string;
  timed_out: boolean;
}

/** A saved command started "in the background"; the phone gets a push when it ends. */
export interface CommandRun {
  id: number;
  workstation_id: string;
  name: string;
  started_ms: number;
  finished_ms: number | null;
  output: CommandOutput | null;
  lost: boolean;
}

export interface ServiceInfo {
  kind: 'system' | 'docker';
  id: string;
  name: string;
  state: string;
  running: boolean;
  detail: string | null;
}

export interface Location {
  latitude: number;
  longitude: number;
  accuracy_m: number | null;
  /** "os" = system location service, "ip" = approximate from the internet address. */
  source: string;
  place: string | null;
  timestamp_ms: number;
}

export interface LaunchableApp {
  id: string;
  name: string;
}

export interface WorkstationInfo {
  id: string;
  name: string;
  hostname: string;
  os: Os;
  os_version: string;
  arch: string;
  agent_version: string;
  is_primary: boolean;
  /** Network adapter MACs, for Wake-on-LAN. */
  mac_addresses?: string[];
}

export interface DiskStats {
  mount: string;
  total_bytes: number;
  available_bytes: number;
}

export interface BatteryStats {
  percent: number;
  charging: boolean;
  plugged_in: boolean;
  time_remaining_secs: number | null;
}

export interface Stats {
  timestamp_ms: number;
  cpu_percent: number;
  cpu_per_core: number[];
  mem_used_bytes: number;
  mem_total_bytes: number;
  swap_used_bytes: number;
  swap_total_bytes: number;
  uptime_secs: number;
  load_avg: [number, number, number] | null;
  disks: DiskStats[];
  battery: BatteryStats | null;
  net?: NetStats | null;
  gpus?: GpuStats[];
  temps?: TempReading[];
  /** Seconds since the last keyboard or mouse input. */
  idle_secs?: number | null;
}

export interface NetStats {
  rx_bytes_per_sec: number;
  tx_bytes_per_sec: number;
}

export interface GpuStats {
  name: string;
  utilization_percent: number | null;
  mem_used_bytes: number | null;
  mem_total_bytes: number | null;
  temperature_c: number | null;
}

export interface TempReading {
  label: string;
  celsius: number;
}

/** app: has a window / is an .app bundle; background: the user's own; system: other accounts. */
export type ProcessKind = 'app' | 'background' | 'system';

export interface ProcessInfo {
  pid: number;
  name: string;
  /** Share of the whole machine's CPU, 0–100. */
  cpu_percent: number;
  mem_bytes: number;
  user: string | null;
  command: string | null;
  kind: ProcessKind;
}

export interface WorkstationView {
  info: WorkstationInfo;
  capabilities: Capabilities;
  presence: Presence;
  last_seen_ms: number;
  stats: Stats | null;
  pending_power: PendingPower | null;
}

export interface PendingPower {
  restart: boolean;
  at_ms: number;
}

export type Control =
  | { action: 'shutdown'; delay_secs: number }
  | { action: 'restart'; delay_secs: number }
  | { action: 'cancel_shutdown' }
  | { action: 'sleep' }
  | { action: 'hibernate' }
  | { action: 'sign_out' }
  | { action: 'lock' }
  | { action: 'volume_up' }
  | { action: 'volume_down' }
  | { action: 'toggle_mute' }
  | { action: 'media_play_pause' }
  | { action: 'media_next' }
  | { action: 'media_previous' }
  | { action: 'set_volume'; percent: number }
  | { action: 'media_seek'; secs: number }
  | { action: 'display_off' }
  | { action: 'open_url'; url: string }
  | { action: 'show_message'; title: string; body: string };

export type MouseButton = 'left' | 'right' | 'middle';
export type Modifier = 'ctrl' | 'alt' | 'shift' | 'meta';

/** One mouse or keyboard action, streamed over `/ws/input/{id}`. */
export type InputEvent =
  | { type: 'move_rel'; dx: number; dy: number }
  /** Fractions (0..1) of the captured screen's width and height. */
  | { type: 'move_abs'; x: number; y: number }
  | { type: 'button'; button: MouseButton; action: 'down' | 'up' | 'click' | 'double' }
  /** Notches: positive dy scrolls down. */
  | { type: 'scroll'; dx: number; dy: number }
  /** Pinch: positive zooms in (Ctrl+wheel, or ⌘+/− on a Mac). */
  | { type: 'zoom'; steps: number }
  | { type: 'text'; text: string }
  /** A named key ("enter", "tab", "f5"…) or a single character; "" taps just the modifiers. */
  | { type: 'key'; key: string; modifiers: Modifier[] };

export type InputServer = { type: 'ready' } | { type: 'error'; message: string };

export interface MediaInfo {
  title: string | null;
  artist: string | null;
  app: string | null;
  playing: boolean;
  position_secs: number | null;
  duration_secs: number | null;
  /** 0–100. */
  volume: number | null;
  muted: boolean | null;
}

export type ScheduledAction = { type: 'control'; control: Control } | { type: 'run_command'; name: string } | { type: 'wake' };

export type When =
  | { type: 'once'; at_ms: number }
  /** days: 0 = Monday … 6 = Sunday; minute_of_day: 0–1439; tz: IANA zone. */
  | { type: 'weekly'; days: number[]; minute_of_day: number; tz: string };

export type NotifyWhen = 'never' | 'on_failure' | 'always';

export interface Schedule {
  id: string;
  workstation_id: string;
  label: string;
  action: ScheduledAction;
  when: When;
  notify: NotifyWhen;
  enabled: boolean;
  created_by: string;
  created_by_name: string;
  created_ms: number;
  next_run_ms: number | null;
  last_run_ms: number | null;
  last_ok: boolean | null;
  last_result: string | null;
}

export interface NewSchedule {
  workstation_id: string;
  label?: string;
  action: ScheduledAction;
  when: When;
  notify: NotifyWhen;
}

/** A Shortcuts key as listed in Settings (the key itself is only shown once). */
export interface ApiKey {
  id: string;
  name: string;
  allow_risky: boolean;
  created_ms: number;
  last_used_ms: number | null;
}

export type HubToPhone =
  | { type: 'snapshot'; workstations: WorkstationView[] }
  | { type: 'workstation'; workstation: WorkstationView }
  | { type: 'stats'; id: string; stats: Stats }
  | { type: 'removed'; id: string };

export interface Health {
  ok: boolean;
  version: string;
  protocol_version: number;
}

export type PhoneToHub = { type: 'auth'; token: string };

/** Close code the hub uses when the token is missing, invalid, or revoked. */
export const CLOSE_UNAUTHORIZED = 4401;

export interface Device {
  id: string;
  name: string;
  created_ms: number;
  last_seen_ms: number | null;
}

export interface PairResponse {
  token: string;
  device: Device;
}

/** Phone → hub on /ws/term/{id} (text frames; keystrokes are binary). */
export type TermClient =
  | { type: 'start'; token: string; cols: number; rows: number; resume?: number }
  | { type: 'resize'; cols: number; rows: number }
  | { type: 'close' };

/** Hub → phone on /ws/term/{id} (text frames; output is binary). */
export type TermServer =
  | { type: 'opened'; session: number; resumed: boolean }
  | { type: 'exited'; code: number | null }
  | { type: 'error'; message: string };

/** Per-phone alert settings (mirrors crates/protocol/src/alerts.rs). */
/** What to be alerted about for one workstation. */
export interface AlertRules {
  offline: boolean;
  back_online: boolean;
  disk_full: boolean;
  disk_full_percent: number;
  battery_low: boolean;
  battery_low_percent: number;
  high_cpu: boolean;
  high_cpu_percent: number;
  high_cpu_minutes: number;
  high_mem: boolean;
  high_mem_percent: number;
  high_mem_minutes: number;
  high_temp: boolean;
  high_temp_c: number;
  high_temp_minutes: number;
  /** Messages sent from a workstation (`wsm notify`, `wsm done`). */
  messages: boolean;
}

/** One phone's alert settings: the standard rules, plus each workstation's own. */
export interface AlertPrefs extends AlertRules {
  /** Workstations this phone gets no alerts about. */
  muted: string[];
  /** Rules for particular workstations (by id); others use the standard ones above. */
  workstations?: Record<string, AlertRules>;
}

/** The rule fields of a prefs object (without `muted` / `workstations`). */
export function standardRules(p: AlertPrefs): AlertRules {
  const { muted: _m, workstations: _w, ...rules } = p;
  return rules;
}

// --- The queue -------------------------------------------------------------------------------

export type Trigger =
  | { type: 'at'; at_ms: number }
  | { type: 'process_exit'; pid: number; name: string }
  | { type: 'claude_done'; folder: string };

export type QueueAction =
  | { type: 'notify'; text: string }
  | { type: 'open_app'; app_id: string; name: string }
  | { type: 'run_command'; name: string }
  | { type: 'control'; control: Control };

export interface NewQueueItem {
  workstation_id: string;
  trigger: Trigger;
  actions: QueueAction[];
  repeat: boolean;
}

export interface QueueItem extends NewQueueItem {
  id: string;
  label: string;
  created_by: string;
  created_by_name: string;
  created_ms: number;
  by_claude: boolean;
  done: boolean;
  fired_count: number;
  last_fired_ms: number | null;
  last_ok: boolean | null;
  last_result: string | null;
}

export interface ClaudeSession {
  session_id: string;
  cwd: string;
  state: 'working' | 'done';
  updated_ms: number;
  last_message: string | null;
}

// --- Claude: confirmations and background agents ----------------------------------------------

/** A risky action Claude asked to do, waiting for the user's OK. */
export interface PendingAction {
  id: string;
  description: string;
  age_secs: number;
}

export interface AgentRun {
  id: string;
  title: string;
  task: string;
  created_by: string;
  created_by_name: string;
  started_ms: number;
  finished_ms: number | null;
  status: 'running' | 'done' | 'failed' | 'cancelled';
  steps: { at_ms: number; text: string }[];
  draft: string;
  result: string | null;
  actions: string[];
  /** What Muse wrote to the user from its outbox, oldest first. */
  messages?: { at_ms: number; title: string; body: string }[];
}

// --- Claude Code remote (away mode) ---

export type AskKind = 'permission' | 'reply';

export interface ClaudeAsk {
  id: string;
  kind: AskKind;
  session_id: string;
  cwd: string;
  tool: string | null;
  detail: string;
  created_ms: number;
  workstation_id: string;
}

export type ClaudeAnswer =
  | { type: 'allow' }
  | { type: 'deny'; message: string }
  | { type: 'reply'; text: string }
  | { type: 'release' };

export interface ClaudeOverview {
  workstations: {
    id: string;
    name: string;
    online: boolean;
    away: boolean;
    remote: boolean;
    sessions: ClaudeSession[];
  }[];
  asks: ClaudeAsk[];
}

// --- History and checkups ---

export interface MinuteStats {
  minute: number;
  cpu_avg: number;
  cpu_max: number;
  mem_avg: number | null;
  temp_max: number | null;
  gpu_avg: number | null;
  rx_avg: number | null;
  tx_avg: number | null;
  /** Share of the bucket someone was using it, 0–1. */
  active: number | null;
}

export interface HistoryAnswer {
  bucket_minutes: number;
  points: MinuteStats[];
}

export interface DriveHealth {
  name: string;
  media: string | null;
  size_bytes: number | null;
  healthy: boolean | null;
  status: string;
  wear_percent: number | null;
  temperature_c: number | null;
  power_on_hours: number | null;
}

export interface OsUpdates {
  source: string;
  pending: string[];
  count: number;
  reboot_required: boolean;
  note: string | null;
}

export interface Checkup {
  checked_ms: number;
  drives: DriveHealth[] | null;
  drives_error: string | null;
  updates: OsUpdates | null;
  updates_error: string | null;
}

export interface DiskGrowth {
  mount: string;
  week_bytes: number;
  free_bytes: number;
  total_bytes: number;
  notable: boolean;
}

export interface CheckupAnswer {
  checkup: Checkup | null;
  growth: DiskGrowth[];
}

export interface FileTail {
  path: string;
  offset: number;
  size: number;
  text: string;
  reset: boolean;
}

export interface FolderSizes {
  path: string;
  entries: { name: string; is_dir: boolean; bytes: number }[];
  total_bytes: number;
  partial: boolean;
}

// --- Agent updates ---

export interface UpdateStatus {
  workstation_id: string;
  current: string;
  available: string | null;
}

export interface UpdatesOverview {
  latest: string | null;
  workstations: UpdateStatus[];
}

// --- Groups and network checks ---

export interface Group {
  id: string;
  name: string;
  workstation_ids: string[];
}

export interface GroupOutcome {
  id: string;
  name: string;
  ok: boolean;
  message: string | null;
}

export type CheckKind = 'http' | 'tcp' | 'ping';

export interface NetCheck {
  id: string;
  name: string;
  kind: CheckKind;
  target: string;
  interval_secs: number;
  created_ms: number;
  status: {
    up: boolean | null;
    last_ms: number | null;
    latency_ms: number | null;
    detail: string | null;
    since_ms: number | null;
  };
}

export interface CommandInfo {
  name: string;
  params: string[];
}

// --- Mesh (crates/protocol/src/mesh.rs) ------------------------------------------------------
// The phone talks to workstations directly over /ws/mesh/phone; they route to each other.

/** JSON text plus a signature over it (by the mesh key). */
export interface Signed {
  body: string;
  sig: string;
}

export interface PeerAddr {
  id: string;
  name: string;
  endpoint: string;
}

/** `GET /api/mesh` on the hub. */
export interface PhoneMeshInfo {
  mesh_key: string;
  ticket: Signed;
  members: PeerAddr[];
}

export interface MeshMember {
  id: string;
  name: string;
  endpoint?: string | null;
  online: boolean;
  hops?: number | null;
}

/** Claude's HUD on a workstation, as far as the phone cares. */
export interface HudState {
  /** On that screen (it is whenever it's switched on and allowed). */
  visible: boolean;
  /** Claude is working there right now (lit up). */
  working?: boolean;
  /** Turned off from the phone. */
  off: boolean;
  status: string;
  by: string;
}

export type MeshRequest =
  | { type: 'agent'; request: { type: string; request_id?: number; [k: string]: unknown } }
  | { type: 'view' }
  | { type: 'ping' };

export type MeshErrorCode = 'offline' | 'timeout' | 'refused' | 'face_id' | 'bad_request';

export type MeshReply =
  | { type: 'agent'; answer: { type: string; [k: string]: unknown } }
  | { type: 'view'; workstation: WorkstationView }
  | { type: 'pong' }
  | { type: 'error'; code: MeshErrorCode; message: string };

export type PhoneToMesh =
  | { type: 'auth'; ticket: Signed }
  | { type: 'request'; id: number; dst: string; msg_id: string; request: MeshRequest }
  | { type: 'ticket'; ticket: Signed };

export type MeshToPhone =
  | { type: 'welcome'; node: string; members: MeshMember[] }
  | { type: 'members'; members: MeshMember[] }
  | { type: 'workstation'; workstation: WorkstationView }
  | { type: 'stats'; id: string; stats: Stats }
  | { type: 'reply'; id: number; reply: MeshReply };

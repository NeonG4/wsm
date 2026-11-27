//! Persistent hub data in SQLite: paired phones and one-time pairing codes.
//!
//! The database lives in the primary's user data directory, so only that OS user can
//! create pairing codes (the `wsm pair` CLI writes to it directly). Secrets are stored
//! only as SHA-256 hashes.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context;
use base64::Engine;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use wsm_protocol::{AlertPrefs, Schedule, now_ms};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS devices (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    token_hash   BLOB NOT NULL UNIQUE,
    created_ms   INTEGER NOT NULL,
    last_seen_ms INTEGER
);
CREATE TABLE IF NOT EXISTS pairing_codes (
    code_hash  BLOB PRIMARY KEY,
    expires_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS push_subscriptions (
    endpoint   TEXT PRIMARY KEY,
    device_id  TEXT NOT NULL,
    p256dh     TEXT NOT NULL,
    auth       TEXT NOT NULL,
    created_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS device_prefs (
    device_id TEXT PRIMARY KEY,
    prefs     TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS passkeys (
    device_id     TEXT PRIMARY KEY,
    credential_id BLOB NOT NULL,
    public_key    BLOB NOT NULL,
    sign_count    INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS workstations (
    id           TEXT PRIMARY KEY,
    info         TEXT NOT NULL,
    capabilities TEXT NOT NULL,
    last_seen_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS agent_tokens (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    token_hash BLOB NOT NULL UNIQUE,
    created_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS api_keys (
    id           TEXT PRIMARY KEY,
    device_id    TEXT NOT NULL,
    name         TEXT NOT NULL,
    token_hash   BLOB NOT NULL UNIQUE,
    allow_risky  INTEGER NOT NULL,
    created_ms   INTEGER NOT NULL,
    last_used_ms INTEGER
);
CREATE TABLE IF NOT EXISTS schedules (
    id             TEXT PRIMARY KEY,
    workstation_id TEXT NOT NULL,
    created_by     TEXT NOT NULL,
    data           TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS hub_kv (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS stats_history (
    workstation_id TEXT NOT NULL,
    minute         INTEGER NOT NULL,
    cpu_avg        REAL NOT NULL,
    cpu_max        REAL NOT NULL,
    mem_avg        REAL,
    temp_max       REAL,
    gpu_avg        REAL,
    rx_avg         REAL,
    tx_avg         REAL,
    PRIMARY KEY (workstation_id, minute)
);
CREATE TABLE IF NOT EXISTS disk_daily (
    workstation_id TEXT NOT NULL,
    day            INTEGER NOT NULL,
    mount          TEXT NOT NULL,
    used_bytes     INTEGER NOT NULL,
    total_bytes    INTEGER NOT NULL,
    PRIMARY KEY (workstation_id, day, mount)
);
";

/// One minute of a workstation's stats (averages, and peaks where they matter).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MinuteStats {
    /// Unix minute (ms / 60 000).
    pub minute: u64,
    pub cpu_avg: f32,
    pub cpu_max: f32,
    /// Memory in use, % of total.
    pub mem_avg: Option<f32>,
    pub temp_max: Option<f32>,
    pub gpu_avg: Option<f32>,
    /// Network bytes per second.
    pub rx_avg: Option<f64>,
    pub tx_avg: Option<f64>,
    /// Share of the minute (0–1) someone was at the keyboard or mouse; `None` if unknown.
    pub active: Option<f32>,
}

/// One disk's use on one day (the last reading of that day).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiskDay {
    pub day: u64,
    pub mount: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
}

/// A phone's Web Push subscription.
#[derive(Debug, Clone, PartialEq)]
pub struct PushSubscription {
    pub device_id: String,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// Unambiguous characters (no 0/O, 1/I): 32 symbols, so 8 characters = 40 bits.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_LEN: usize = 8;
const MAX_DEVICE_NAME: usize = 64;

/// A paired phone.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub created_ms: u64,
    pub last_seen_ms: Option<u64>,
    /// Set when the caller used one of this phone's Shortcuts keys instead of the app's token.
    #[serde(skip)]
    pub via_key: Option<KeyAccess>,
}

/// How a Shortcuts key may be used.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyAccess {
    pub id: String,
    pub name: String,
    /// May it do what would otherwise need Face ID (power, run commands, files…)?
    pub allow_risky: bool,
}

/// A Shortcuts key as listed to its phone (never the key itself).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ApiKey {
    pub id: String,
    pub name: String,
    pub allow_risky: bool,
    pub created_ms: u64,
    pub last_used_ms: Option<u64>,
}

/// Most Shortcuts keys per phone.
pub const MAX_API_KEYS: usize = 10;

pub struct Store {
    conn: Mutex<Connection>,
}

fn hash(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("OS random number generator unavailable");
    buf
}

/// Uppercase and strip separators, so "abcd-efgh" and "ABCD EFGH" both work.
pub fn normalize_code(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

fn new_code() -> String {
    // 256 is a multiple of 32, so `% 32` has no bias.
    random_bytes::<CODE_LEN>()
        .iter()
        .map(|b| CODE_ALPHABET[(*b as usize) % CODE_ALPHABET.len()] as char)
        .collect()
}

fn device_from_row(row: &rusqlite::Row) -> rusqlite::Result<Device> {
    Ok(Device {
        id: row.get(0)?,
        name: row.get(1)?,
        created_ms: row.get::<_, i64>(2)? as u64,
        last_seen_ms: row.get::<_, Option<i64>>(3)?.map(|v| v as u64),
        via_key: None,
    })
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        // WAL lets the `wsm pair` CLI write while the hub is running.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Self> {
        conn.execute_batch(SCHEMA)?;
        // Added after the first release: the workstation id a join token is bound to.
        let _ = conn.execute("ALTER TABLE agent_tokens ADD COLUMN workstation_id TEXT", []);
        // Added later: share of each minute someone was using the workstation.
        let _ = conn.execute("ALTER TABLE stats_history ADD COLUMN active REAL", []);
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Create a one-time pairing code. Returns it formatted for display ("ABCD-EFGH").
    pub fn create_pairing_code(&self, ttl: Duration) -> anyhow::Result<String> {
        let code = new_code();
        let now = now_ms() as i64;
        let conn = self.conn();
        conn.execute("DELETE FROM pairing_codes WHERE expires_ms < ?1", [now])?;
        conn.execute(
            "INSERT INTO pairing_codes (code_hash, expires_ms) VALUES (?1, ?2)",
            params![hash(&code), now + ttl.as_millis() as i64],
        )?;
        Ok(format!("{}-{}", &code[..4], &code[4..]))
    }

    /// Exchange a valid, unexpired code for a new device and its token. The code is used up.
    pub fn redeem_pairing_code(
        &self,
        code: &str,
        device_name: &str,
    ) -> anyhow::Result<Option<(Device, String)>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let used = tx.execute(
            "DELETE FROM pairing_codes WHERE code_hash = ?1 AND expires_ms >= ?2",
            params![hash(&normalize_code(code)), now_ms() as i64],
        )?;
        if used == 0 {
            return Ok(None);
        }

        let token = format!(
            "wsmd_{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes::<32>())
        );
        let name: String = device_name.trim().chars().take(MAX_DEVICE_NAME).collect();
        let device = Device {
            id: random_bytes::<8>().iter().map(|b| format!("{b:02x}")).collect(),
            name: if name.is_empty() { "Phone".into() } else { name },
            created_ms: now_ms(),
            last_seen_ms: None,
            via_key: None,
        };
        tx.execute(
            "INSERT INTO devices (id, name, token_hash, created_ms) VALUES (?1, ?2, ?3, ?4)",
            params![device.id, device.name, hash(&token), device.created_ms as i64],
        )?;
        tx.commit()?;
        Ok(Some((device, token)))
    }

    /// Invalidate every outstanding code (used when someone is guessing).
    pub fn clear_pairing_codes(&self) -> anyhow::Result<usize> {
        Ok(self.conn().execute("DELETE FROM pairing_codes", [])?)
    }

    /// Make a Shortcuts key for a phone. Returns the listing and the key itself (shown once).
    pub fn create_api_key(&self, device_id: &str, name: &str, allow_risky: bool) -> anyhow::Result<(ApiKey, String)> {
        let conn = self.conn();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM api_keys WHERE device_id = ?1", [device_id], |r| r.get(0))?;
        anyhow::ensure!((count as usize) < MAX_API_KEYS, "this phone already has {MAX_API_KEYS} Shortcuts keys");
        let token = format!("wsmk_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes::<32>()));
        let name: String = name.trim().chars().take(MAX_DEVICE_NAME).collect();
        let key = ApiKey {
            id: Self::new_id(),
            name: if name.is_empty() { "Shortcuts".into() } else { name },
            allow_risky,
            created_ms: now_ms(),
            last_used_ms: None,
        };
        conn.execute(
            "INSERT INTO api_keys (id, device_id, name, token_hash, allow_risky, created_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![key.id, device_id, key.name, hash(&token), allow_risky, key.created_ms as i64],
        )?;
        Ok((key, token))
    }

    pub fn api_keys(&self, device_id: &str) -> anyhow::Result<Vec<ApiKey>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, allow_risky, created_ms, last_used_ms FROM api_keys WHERE device_id = ?1 ORDER BY created_ms",
        )?;
        let keys = stmt
            .query_map([device_id], |r| {
                Ok(ApiKey {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    allow_risky: r.get(2)?,
                    created_ms: r.get::<_, i64>(3)? as u64,
                    last_used_ms: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(keys)
    }

    /// Revoke one of a phone's keys. False if it isn't that phone's.
    pub fn revoke_api_key(&self, device_id: &str, key_id: &str) -> anyhow::Result<bool> {
        Ok(self.conn().execute("DELETE FROM api_keys WHERE id = ?1 AND device_id = ?2", [key_id, device_id])? > 0)
    }

    /// The phone a Shortcuts key belongs to (with `via_key` set), and record that it was used.
    pub fn authenticate_key(&self, token: &str) -> anyhow::Result<Option<Device>> {
        let conn = self.conn();
        let h = hash(token);
        let found = conn
            .query_row(
                "SELECT d.id, d.name, d.created_ms, d.last_seen_ms, k.id, k.name, k.allow_risky
                 FROM api_keys k JOIN devices d ON d.id = k.device_id WHERE k.token_hash = ?1",
                [&h],
                |r| {
                    let mut device = device_from_row(r)?;
                    device.via_key = Some(KeyAccess { id: r.get(4)?, name: r.get(5)?, allow_risky: r.get(6)? });
                    Ok(device)
                },
            )
            .optional()?;
        if found.is_some() {
            conn.execute("UPDATE api_keys SET last_used_ms = ?1 WHERE token_hash = ?2", params![now_ms() as i64, h])?;
        }
        Ok(found)
    }

    pub fn schedules(&self) -> anyhow::Result<Vec<Schedule>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT data FROM schedules")?;
        let rows: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let mut list: Vec<Schedule> = rows.iter().filter_map(|d| serde_json::from_str(d).ok()).collect();
        list.sort_by_key(|s| s.created_ms);
        Ok(list)
    }

    pub fn schedule(&self, id: &str) -> anyhow::Result<Option<Schedule>> {
        let data: Option<String> = self
            .conn()
            .query_row("SELECT data FROM schedules WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        Ok(data.and_then(|d| serde_json::from_str(&d).ok()))
    }

    pub fn save_schedule(&self, s: &Schedule) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO schedules (id, workstation_id, created_by, data) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            params![s.id, s.workstation_id, s.created_by, serde_json::to_string(s)?],
        )?;
        Ok(())
    }

    /// Change a schedule in place. `None` if it no longer exists.
    pub fn update_schedule(&self, id: &str, change: impl FnOnce(&mut Schedule)) -> anyhow::Result<Option<Schedule>> {
        let Some(mut s) = self.schedule(id)? else { return Ok(None) };
        change(&mut s);
        self.save_schedule(&s)?;
        Ok(Some(s))
    }

    pub fn delete_schedule(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.conn().execute("DELETE FROM schedules WHERE id = ?1", [id])? > 0)
    }

    /// A short random id for new records.
    pub fn new_id() -> String {
        random_bytes::<8>().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Look up the device a token belongs to, and record that it was seen.
    pub fn authenticate(&self, token: &str) -> anyhow::Result<Option<Device>> {
        let conn = self.conn();
        let h = hash(token);
        let device = conn
            .query_row(
                "SELECT id, name, created_ms, last_seen_ms FROM devices WHERE token_hash = ?1",
                [&h],
                device_from_row,
            )
            .optional()?;
        if device.is_some() {
            conn.execute(
                "UPDATE devices SET last_seen_ms = ?1 WHERE token_hash = ?2",
                params![now_ms() as i64, h],
            )?;
        }
        Ok(device)
    }

    pub fn device_exists(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .query_row("SELECT 1 FROM devices WHERE id = ?1", [id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn list_devices(&self) -> anyhow::Result<Vec<Device>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, created_ms, last_seen_ms FROM devices ORDER BY created_ms",
        )?;
        let devices = stmt.query_map([], device_from_row)?.collect::<Result<_, _>>()?;
        Ok(devices)
    }

    /// Remove a device by id or unique id prefix. Its token stops working immediately.
    pub fn revoke_device(&self, id_or_prefix: &str) -> anyhow::Result<Device> {
        let id_or_prefix = id_or_prefix.trim();
        anyhow::ensure!(!id_or_prefix.is_empty(), "no device id given");
        let matches: Vec<Device> =
            self.list_devices()?.into_iter().filter(|d| d.id.starts_with(id_or_prefix)).collect();
        match matches.as_slice() {
            [device] => {
                let conn = self.conn();
                conn.execute("DELETE FROM devices WHERE id = ?1", [&device.id])?;
                conn.execute("DELETE FROM push_subscriptions WHERE device_id = ?1", [&device.id])?;
                conn.execute("DELETE FROM device_prefs WHERE device_id = ?1", [&device.id])?;
                conn.execute("DELETE FROM passkeys WHERE device_id = ?1", [&device.id])?;
                // Its schedules would otherwise keep running with nobody to tell.
                conn.execute("DELETE FROM schedules WHERE created_by = ?1", [&device.id])?;
                conn.execute("DELETE FROM api_keys WHERE device_id = ?1", [&device.id])?;
                Ok(device.clone())
            }
            [] => anyhow::bail!("no paired device matches '{id_or_prefix}'"),
            _ => anyhow::bail!("'{id_or_prefix}' matches {} devices; use more characters", matches.len()),
        }
    }
}

/// A secondary workstation allowed to connect to this hub.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgentToken {
    pub id: String,
    /// What it was created for, e.g. "Lightning Bolt".
    pub name: String,
    pub created_ms: u64,
}

/// A phone's Face ID passkey.
#[derive(Debug, Clone, PartialEq)]
pub struct Passkey {
    pub credential_id: Vec<u8>,
    pub public_key: Vec<u8>,
    pub sign_count: u32,
}

impl Store {
    /// Let a new secondary workstation join. Returns its record and the secret token.
    pub fn create_agent_token(&self, name: &str) -> anyhow::Result<(AgentToken, String)> {
        let token = format!(
            "wsma_{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes::<32>())
        );
        let name: String = name.trim().chars().take(MAX_DEVICE_NAME).collect();
        let record = AgentToken {
            id: random_bytes::<6>().iter().map(|b| format!("{b:02x}")).collect(),
            name: if name.is_empty() { "Workstation".into() } else { name },
            created_ms: now_ms(),
        };
        self.conn().execute(
            "INSERT INTO agent_tokens (id, name, token_hash, created_ms) VALUES (?1, ?2, ?3, ?4)",
            params![record.id, record.name, hash(&token), record.created_ms as i64],
        )?;
        Ok((record, token))
    }

    /// The id of the join token, if valid.
    pub fn agent_token_id(&self, token: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT id FROM agent_tokens WHERE token_hash = ?1", [hash(token)], |r| r.get(0))
            .optional()?)
    }

    pub fn agent_token_valid(&self, token: &str) -> anyhow::Result<bool> {
        Ok(self.agent_token_id(token)?.is_some())
    }

    /// Tie a join token to the workstation id it connects as. The first connection binds it;
    /// afterwards only that id is accepted, and no two tokens can claim the same id.
    pub fn bind_agent_token(&self, token_id: &str, workstation_id: &str) -> anyhow::Result<Result<(), String>> {
        let conn = self.conn();
        let bound: Option<Option<String>> = conn
            .query_row("SELECT workstation_id FROM agent_tokens WHERE id = ?1", [token_id], |r| r.get(0))
            .optional()?;
        match bound {
            None => Ok(Err("join token was removed".into())),
            Some(Some(id)) if id == workstation_id => Ok(Ok(())),
            Some(Some(_)) => Ok(Err("this join token belongs to a different workstation".into())),
            Some(None) => {
                let taken: Option<String> = conn
                    .query_row(
                        "SELECT id FROM agent_tokens WHERE workstation_id = ?1 AND id != ?2",
                        params![workstation_id, token_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if taken.is_some() {
                    return Ok(Err("another workstation already uses that id".into()));
                }
                conn.execute(
                    "UPDATE agent_tokens SET workstation_id = ?2 WHERE id = ?1",
                    params![token_id, workstation_id],
                )?;
                Ok(Ok(()))
            }
        }
    }

    pub fn agent_tokens(&self) -> anyhow::Result<Vec<AgentToken>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id, name, created_ms FROM agent_tokens ORDER BY created_ms")?;
        let rows = stmt
            .query_map([], |r| Ok(AgentToken { id: r.get(0)?, name: r.get(1)?, created_ms: r.get::<_, i64>(2)? as u64 }))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Stop a secondary workstation from connecting (takes effect at its next connect).
    pub fn revoke_agent_token(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.conn().execute("DELETE FROM agent_tokens WHERE id = ?1", [id])? > 0)
    }

    pub fn passkey(&self, device_id: &str) -> anyhow::Result<Option<Passkey>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT credential_id, public_key, sign_count FROM passkeys WHERE device_id = ?1",
                [device_id],
                |r| Ok(Passkey { credential_id: r.get(0)?, public_key: r.get(1)?, sign_count: r.get::<_, i64>(2)? as u32 }),
            )
            .optional()?)
    }

    pub fn set_passkey(&self, device_id: &str, key: &Passkey) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO passkeys (device_id, credential_id, public_key, sign_count) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(device_id) DO UPDATE SET credential_id = ?2, public_key = ?3, sign_count = ?4",
            params![device_id, key.credential_id, key.public_key, i64::from(key.sign_count)],
        )?;
        Ok(())
    }

    pub fn set_sign_count(&self, device_id: &str, count: u32) -> anyhow::Result<()> {
        self.conn().execute("UPDATE passkeys SET sign_count = ?2 WHERE device_id = ?1", params![device_id, i64::from(count)])?;
        Ok(())
    }

    pub fn delete_passkey(&self, device_id: &str) -> anyhow::Result<()> {
        self.conn().execute("DELETE FROM passkeys WHERE device_id = ?1", [device_id])?;
        Ok(())
    }

    /// Remember a workstation so it's still listed (and wakeable) after the hub restarts.
    pub fn save_workstation(&self, view: &wsm_protocol::WorkstationView) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO workstations (id, info, capabilities, last_seen_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET info = ?2, capabilities = ?3, last_seen_ms = ?4",
            params![
                view.info.id,
                serde_json::to_string(&view.info)?,
                serde_json::to_string(&view.capabilities)?,
                view.last_seen_ms as i64
            ],
        )?;
        Ok(())
    }

    pub fn known_workstations(&self) -> anyhow::Result<Vec<wsm_protocol::WorkstationView>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT info, capabilities, last_seen_ms FROM workstations")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?
            .filter_map(Result::ok)
            .filter_map(|(info, caps, seen)| {
                Some(wsm_protocol::WorkstationView {
                    info: serde_json::from_str(&info).ok()?,
                    capabilities: serde_json::from_str(&caps).unwrap_or_default(),
                    presence: wsm_protocol::Presence::ShutDown,
                    last_seen_ms: seen as u64,
                    stats: None,
                    pending_power: None,
                })
            })
            .collect();
        Ok(rows)
    }

    pub fn add_minute_stats(&self, workstation_id: &str, m: &MinuteStats) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO stats_history
             (workstation_id, minute, cpu_avg, cpu_max, mem_avg, temp_max, gpu_avg, rx_avg, tx_avg, active)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![workstation_id, m.minute as i64, m.cpu_avg, m.cpu_max, m.mem_avg, m.temp_max, m.gpu_avg, m.rx_avg, m.tx_avg, m.active],
        )?;
        Ok(())
    }

    /// History from `since_minute` on, in buckets of `bucket` minutes (averages of averages,
    /// highest peaks), oldest first.
    pub fn stats_history(&self, workstation_id: &str, since_minute: u64, bucket: u64) -> anyhow::Result<Vec<MinuteStats>> {
        let bucket = bucket.max(1) as i64;
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT (minute / ?3) * ?3 AS b, AVG(cpu_avg), MAX(cpu_max), AVG(mem_avg), MAX(temp_max), AVG(gpu_avg), AVG(rx_avg), AVG(tx_avg), AVG(active)
             FROM stats_history WHERE workstation_id = ?1 AND minute >= ?2 GROUP BY b ORDER BY b",
        )?;
        let rows = stmt.query_map(params![workstation_id, since_minute as i64, bucket], |r| {
            Ok(MinuteStats {
                minute: r.get::<_, i64>(0)? as u64,
                cpu_avg: r.get::<_, f64>(1)? as f32,
                cpu_max: r.get::<_, f64>(2)? as f32,
                mem_avg: r.get::<_, Option<f64>>(3)?.map(|v| v as f32),
                temp_max: r.get::<_, Option<f64>>(4)?.map(|v| v as f32),
                gpu_avg: r.get::<_, Option<f64>>(5)?.map(|v| v as f32),
                rx_avg: r.get(6)?,
                tx_avg: r.get(7)?,
                active: r.get::<_, Option<f64>>(8)?.map(|v| v as f32),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn forget_stats_before(&self, minute: u64) -> anyhow::Result<usize> {
        let conn = self.conn();
        // Disk use is kept for as long (in days).
        conn.execute("DELETE FROM disk_daily WHERE day < ?1", params![(minute / (24 * 60)) as i64])?;
        Ok(conn.execute("DELETE FROM stats_history WHERE minute < ?1", params![minute as i64])?)
    }

    pub fn set_disk_day(&self, workstation_id: &str, d: &DiskDay) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO disk_daily (workstation_id, day, mount, used_bytes, total_bytes) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![workstation_id, d.day as i64, d.mount, d.used_bytes as i64, d.total_bytes as i64],
        )?;
        Ok(())
    }

    /// Disk use per day from `since_day` on, oldest first.
    pub fn disk_days(&self, workstation_id: &str, since_day: u64) -> anyhow::Result<Vec<DiskDay>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT day, mount, used_bytes, total_bytes FROM disk_daily WHERE workstation_id = ?1 AND day >= ?2 ORDER BY day, mount",
        )?;
        let rows = stmt.query_map(params![workstation_id, since_day as i64], |r| {
            Ok(DiskDay { day: r.get::<_, i64>(0)? as u64, mount: r.get(1)?, used_bytes: r.get::<_, i64>(2)? as u64, total_bytes: r.get::<_, i64>(3)? as u64 })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// A consistent copy of the whole database (safe while the hub is running).
    pub fn backup_to(&self, path: &Path) -> anyhow::Result<()> {
        anyhow::ensure!(!path.exists(), "{} already exists", path.display());
        self.conn().execute("VACUUM INTO ?1", [path.to_string_lossy()])?;
        Ok(())
    }

    pub fn kv_get(&self, key: &str) -> anyhow::Result<Option<String>> {
        Ok(self.conn().query_row("SELECT value FROM hub_kv WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn kv_set(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO hub_kv (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn kv_delete(&self, key: &str) -> anyhow::Result<()> {
        self.conn().execute("DELETE FROM hub_kv WHERE key = ?1", [key])?;
        Ok(())
    }

    /// Save (or move to this device) a push subscription.
    pub fn add_subscription(&self, sub: &PushSubscription) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO push_subscriptions (endpoint, device_id, p256dh, auth, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(endpoint) DO UPDATE SET device_id = ?2, p256dh = ?3, auth = ?4",
            params![sub.endpoint, sub.device_id, sub.p256dh, sub.auth, now_ms() as i64],
        )?;
        Ok(())
    }

    /// Remove a subscription, optionally only if it belongs to `device_id`.
    pub fn remove_subscription(&self, endpoint: &str, device_id: Option<&str>) -> anyhow::Result<()> {
        match device_id {
            Some(d) => self.conn().execute(
                "DELETE FROM push_subscriptions WHERE endpoint = ?1 AND device_id = ?2",
                params![endpoint, d],
            )?,
            None => self.conn().execute("DELETE FROM push_subscriptions WHERE endpoint = ?1", [endpoint])?,
        };
        Ok(())
    }

    pub fn subscriptions(&self) -> anyhow::Result<Vec<PushSubscription>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT device_id, endpoint, p256dh, auth FROM push_subscriptions")?;
        let subs = stmt
            .query_map([], |r| {
                Ok(PushSubscription { device_id: r.get(0)?, endpoint: r.get(1)?, p256dh: r.get(2)?, auth: r.get(3)? })
            })?
            .collect::<Result<_, _>>()?;
        Ok(subs)
    }

    pub fn prefs(&self, device_id: &str) -> anyhow::Result<AlertPrefs> {
        let raw: Option<String> = self
            .conn()
            .query_row("SELECT prefs FROM device_prefs WHERE device_id = ?1", [device_id], |r| r.get(0))
            .optional()?;
        Ok(raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default())
    }

    pub fn set_prefs(&self, device_id: &str, prefs: &AlertPrefs) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO device_prefs (device_id, prefs) VALUES (?1, ?2) ON CONFLICT(device_id) DO UPDATE SET prefs = ?2",
            params![device_id, serde_json::to_string(prefs)?],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(600);

    #[test]
    fn shortcuts_keys_act_as_their_phone_until_revoked() {
        let store = Store::open_in_memory().unwrap();
        let code = store.create_pairing_code(TTL).unwrap();
        let (device, app_token) = store.redeem_pairing_code(&code, "iPhone").unwrap().unwrap();
        let (key, token) = store.create_api_key(&device.id, "Siri", false).unwrap();
        assert!(token.starts_with("wsmk_"));
        let caller = store.authenticate_key(&token).unwrap().unwrap();
        assert_eq!(caller.id, device.id);
        assert_eq!(caller.via_key.as_ref().map(|k| (k.name.as_str(), k.allow_risky)), Some(("Siri", false)));
        // Keys and app tokens don't stand in for each other.
        assert!(store.authenticate(&token).unwrap().is_none());
        assert!(store.authenticate_key(&app_token).unwrap().is_none());
        assert!(store.api_keys(&device.id).unwrap()[0].last_used_ms.is_some());
        assert!(!store.revoke_api_key("someone-else", &key.id).unwrap());
        assert!(store.revoke_api_key(&device.id, &key.id).unwrap());
        assert!(store.authenticate_key(&token).unwrap().is_none());
        // Unpairing the phone takes its keys with it.
        let (_, token2) = store.create_api_key(&device.id, "Siri", true).unwrap();
        store.revoke_device(&device.id).unwrap();
        assert!(store.authenticate_key(&token2).unwrap().is_none());
    }

    #[test]
    fn schedules_are_saved_updated_and_go_with_their_phone() {
        use wsm_protocol::{Control, NotifyWhen, ScheduledAction, When};
        let store = Store::open_in_memory().unwrap();
        let code = store.create_pairing_code(TTL).unwrap();
        let (device, _) = store.redeem_pairing_code(&code, "Phone").unwrap().unwrap();
        let s = Schedule {
            id: Store::new_id(),
            workstation_id: "ws".into(),
            label: "Lock".into(),
            action: ScheduledAction::Control { control: Control::Lock },
            when: When::Once { at_ms: 10 },
            notify: NotifyWhen::Always,
            enabled: true,
            created_by: device.id.clone(),
            created_by_name: device.name.clone(),
            created_ms: 1,
            next_run_ms: Some(10),
            last_run_ms: None,
            last_ok: None,
            last_result: None,
        };
        store.save_schedule(&s).unwrap();
        assert_eq!(store.schedules().unwrap(), vec![s.clone()]);
        let updated = store.update_schedule(&s.id, |x| x.enabled = false).unwrap().unwrap();
        assert!(!updated.enabled);
        assert!(store.update_schedule("nope", |_| {}).unwrap().is_none());
        store.revoke_device(&device.id).unwrap();
        assert!(store.schedules().unwrap().is_empty(), "removed with the phone that made it");
    }

    #[test]
    fn code_format() {
        let code = Store::open_in_memory().unwrap().create_pairing_code(TTL).unwrap();
        assert_eq!(code.len(), 9);
        assert_eq!(&code[4..5], "-");
        assert!(normalize_code(&code).bytes().all(|b| CODE_ALPHABET.contains(&b)));
    }

    #[test]
    fn pair_then_authenticate() {
        let store = Store::open_in_memory().unwrap();
        let code = store.create_pairing_code(TTL).unwrap();
        // Lowercase with a space instead of a dash still works.
        let typed = code.to_lowercase().replace('-', " ");
        let (device, token) = store.redeem_pairing_code(&typed, "  My iPhone ").unwrap().unwrap();
        assert_eq!(device.name, "My iPhone");
        assert!(token.starts_with("wsmd_"));

        let authed = store.authenticate(&token).unwrap().unwrap();
        assert_eq!(authed.id, device.id);
        assert!(store.authenticate("wsmd_wrong").unwrap().is_none());
    }

    #[test]
    fn code_is_single_use() {
        let store = Store::open_in_memory().unwrap();
        let code = store.create_pairing_code(TTL).unwrap();
        assert!(store.redeem_pairing_code(&code, "a").unwrap().is_some());
        assert!(store.redeem_pairing_code(&code, "b").unwrap().is_none());
    }

    #[test]
    fn expired_code_rejected() {
        let store = Store::open_in_memory().unwrap();
        let code = store.create_pairing_code(Duration::ZERO).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert!(store.redeem_pairing_code(&code, "a").unwrap().is_none());
    }

    #[test]
    fn clearing_codes_invalidates_them() {
        let store = Store::open_in_memory().unwrap();
        let code = store.create_pairing_code(TTL).unwrap();
        assert_eq!(store.clear_pairing_codes().unwrap(), 1);
        assert!(store.redeem_pairing_code(&code, "a").unwrap().is_none());
    }

    #[test]
    fn subscriptions_prefs_and_kv() {
        let store = Store::open_in_memory().unwrap();
        let (device, _) = store.redeem_pairing_code(&store.create_pairing_code(TTL).unwrap(), "a").unwrap().unwrap();
        let sub = PushSubscription {
            device_id: device.id.clone(),
            endpoint: "https://push.example/1".into(),
            p256dh: "k".into(),
            auth: "a".into(),
        };
        store.add_subscription(&sub).unwrap();
        store.add_subscription(&sub).unwrap(); // idempotent
        assert_eq!(store.subscriptions().unwrap(), vec![sub.clone()]);

        assert!(store.prefs(&device.id).unwrap().defaults.offline, "defaults when unset");
        let prefs = AlertPrefs { defaults: wsm_protocol::AlertRules { high_cpu: true, ..Default::default() }, ..Default::default() };
        store.set_prefs(&device.id, &prefs).unwrap();
        assert_eq!(store.prefs(&device.id).unwrap(), prefs);

        assert_eq!(store.kv_get("x").unwrap(), None);
        store.kv_set("x", "1").unwrap();
        store.kv_set("x", "2").unwrap();
        assert_eq!(store.kv_get("x").unwrap().as_deref(), Some("2"));

        // Unpairing removes the phone's subscriptions and settings.
        store.revoke_device(&device.id).unwrap();
        assert!(store.subscriptions().unwrap().is_empty());
        assert!(!store.prefs(&device.id).unwrap().defaults.high_cpu);
    }

    #[test]
    fn agent_tokens_work_until_revoked() {
        let store = Store::open_in_memory().unwrap();
        let (record, token) = store.create_agent_token(" Lightning Bolt ").unwrap();
        assert_eq!(record.name, "Lightning Bolt");
        assert!(token.starts_with("wsma_"));
        assert!(store.agent_token_valid(&token).unwrap());
        assert!(!store.agent_token_valid("wsma_wrong").unwrap());
        assert_eq!(store.agent_tokens().unwrap().len(), 1);
        assert!(store.revoke_agent_token(&record.id).unwrap());
        assert!(!store.agent_token_valid(&token).unwrap());
    }

    #[test]
    fn join_tokens_bind_to_one_workstation() {
        let store = Store::open_in_memory().unwrap();
        let (a, _) = store.create_agent_token("A").unwrap();
        let (b, _) = store.create_agent_token("B").unwrap();
        assert_eq!(store.bind_agent_token(&a.id, "ws-a").unwrap(), Ok(()));
        assert_eq!(store.bind_agent_token(&a.id, "ws-a").unwrap(), Ok(()), "same id again is fine");
        assert!(store.bind_agent_token(&a.id, "ws-other").unwrap().is_err(), "token can't switch ids");
        assert!(store.bind_agent_token(&b.id, "ws-a").unwrap().is_err(), "another token can't take ws-a");
        assert_eq!(store.bind_agent_token(&b.id, "ws-b").unwrap(), Ok(()));
    }

    #[test]
    fn revoke_by_prefix_kills_token() {
        let store = Store::open_in_memory().unwrap();
        let (device, token) = store
            .redeem_pairing_code(&store.create_pairing_code(TTL).unwrap(), "a")
            .unwrap()
            .unwrap();
        assert!(store.revoke_device("zzzz").is_err());
        assert_eq!(store.revoke_device(&device.id[..6]).unwrap().id, device.id);
        assert!(store.authenticate(&token).unwrap().is_none());
        assert!(!store.device_exists(&device.id).unwrap());
    }
}

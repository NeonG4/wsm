//! Muse: an autonomous Claude Code agent with a workshop folder of its own (`~/muse` on the
//! primary workstation). The Muse button in the app starts a session: Claude Code wakes up in
//! the folder with its file, shell and web tools, picks something to think about or make
//! (an inbox note from the user, a thread from last time, an idea, or pure curiosity), does it,
//! and writes down what it did for next time. The hub commits the folder after every session.
//!
//! The folder is created (and missing pieces filled in) on first use; files that already exist
//! are never overwritten, so Muse can rewrite its own CLAUDE.md if it wants to.
//!
//! A session that doesn't finish (cut off by the deadline or a usage limit, stopped, or the hub
//! restarted) stays open: the next press picks up the same Claude Code conversation where it
//! left off, under the same session number, up to `MAX_ATTEMPTS` tries.
//!
//! Muse can write to the user: a file in `outbox/` becomes a notification on their phones (and a
//! message on the session's page) within seconds, then moves to `outbox/sent/`.

mod site;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wsm_protocol::{PushNotification, now_ms};

use crate::assistant::{self, AssistantConfig, ProgressTx, Run};
use wsm_protocol::hud::{MAX_CARD_TEXT, PlanStep, StepStatus};
use crate::state::Hub;

/// How long a session may run (CLAUDE.md tells Muse it has about 40 minutes).
pub const DEADLINE: Duration = Duration::from_secs(45 * 60);
/// The run's `project` name, so the app can tell Muse sessions apart.
pub const NAME: &str = "Muse";
pub const MAX_NUDGE: usize = 500;
const SESSIONS_KEY: &str = "muse.sessions";
/// The session that hasn't finished yet, if any (an `Open`).
const OPEN_KEY: &str = "muse.open";
/// Tries at one session before it's closed and the next press starts a new one.
pub const MAX_ATTEMPTS: u32 = 3;
/// A try that ends sooner than this (say, straight into a usage limit) doesn't count.
const REAL_ATTEMPT: Duration = Duration::from_secs(3 * 60);
/// How often the outbox is checked while Muse works.
const OUTBOX_EVERY: Duration = Duration::from_secs(10);
/// Notifications per try: more messages still reach the session's page, without a buzz.
pub const MAX_PUSHES: usize = 3;
/// The longest message kept from the outbox (characters).
pub const MAX_MESSAGE: usize = 4000;

/// A session that started and hasn't finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Open {
    number: u64,
    /// Its Claude Code session id, for `--resume`.
    session: String,
    /// Tries that have started (one is working, or was cut off).
    attempts: u32,
    /// How the last try ended, when the hub saw it end.
    #[serde(default)]
    ended: Option<String>,
}

fn load_open(hub: &Hub) -> Option<Open> {
    hub.store.kv_get(OPEN_KEY).ok().flatten().and_then(|s| serde_json::from_str(&s).ok())
}

fn save_open(hub: &Hub, open: Option<&Open>) {
    let saved = match open {
        Some(o) => hub.store.kv_set(OPEN_KEY, &serde_json::to_string(o).unwrap_or_default()),
        None => hub.store.kv_delete(OPEN_KEY),
    };
    if let Err(e) = saved {
        tracing::warn!("couldn't save Muse's open session: {e:#}");
    }
}

/// The workshop: `muse` in the home folder of whoever runs the hub.
pub fn folder() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(PathBuf::from(home).join("muse"))
}

/// What the workshop starts with (path, contents). Folders come from the paths.
const TEMPLATE: &[(&str, &str)] = &[
    ("README.md", include_str!("../muse/README.md")),
    (
        "inbox/README.md",
        "# Inbox\n\nDrop notes for Muse here (any .md or .txt file). Muse reads them first next session and moves \
each handled one to `done/`.\n",
    ),
    ("inbox/done/.gitkeep", ""),
    (
        "outbox/README.md",
        "# Outbox\n\nMuse's messages to the user. Each .md or .txt file here (not this one) becomes a notification on \
their phones within seconds: the first `# Heading` is its title, the rest its text. Sent ones move to `sent/`.\n",
    ),
    ("outbox/sent/.gitkeep", ""),
    (
        "memory/state.md",
        "# State\n\nNo sessions yet. Everything is open.\n\n## Active threads\n\n(none)\n\n## Next\n\n- Look around, \
check what tools this computer has, and pick a first thing to make.\n",
    ),
    ("memory/lessons.md", "# Lessons\n\nThings learned about working well here.\n"),
    ("memory/sessions.md", "# Sessions\n\n| # | When | Focus | Outcome |\n|---|---|---|---|\n"),
    ("journal/.gitkeep", ""),
    ("ideas/BACKLOG.md", "# Idea backlog\n\nNewest first. One line of why for each.\n"),
    ("projects/.gitkeep", ""),
    ("designs/.gitkeep", ""),
    ("notes/.gitkeep", ""),
    ("sandbox/.gitkeep", ""),
    ("gallery/README.md", "# Gallery\n\nMuse's best finished work.\n"),
    (
        ".gitignore",
        "node_modules/\ntarget/\n.venv/\nvenv/\n__pycache__/\n*.pyc\ndist/\nbuild/\n.DS_Store\nThumbs.db\n",
    ),
];

/// Every file a new workshop starts with: CLAUDE.md (from prompts/), then `TEMPLATE`.
fn template() -> Vec<(&'static str, String)> {
    let claude = format!("{}\n", crate::prompts::MUSE_CLAUDE_MD.text());
    std::iter::once(("CLAUDE.md", claude)).chain(TEMPLATE.iter().map(|(p, c)| (*p, c.to_string()))).collect()
}

/// Create the workshop, or fill in what's missing. Never overwrites a file.
pub async fn scaffold(dir: &Path) -> Result<(), String> {
    for (path, contents) in template() {
        let file = dir.join(path);
        if file.exists() {
            continue;
        }
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("couldn't create {}: {e}", parent.display()))?;
        }
        std::fs::write(&file, contents).map_err(|e| format!("couldn't write {}: {e}", file.display()))?;
    }
    // The website is its own repo, published by the hub: never part of the workshop's commits.
    let ignore = dir.join(".gitignore");
    let rules = std::fs::read_to_string(&ignore).unwrap_or_default();
    let line = format!("/{}/", site::DIR);
    if !rules.lines().any(|l| l.trim() == line) {
        let sep = if rules.is_empty() || rules.ends_with('\n') { "" } else { "\n" };
        std::fs::write(&ignore, format!("{rules}{sep}{line}\n")).map_err(|e| format!("couldn't update .gitignore: {e}"))?;
    }
    if !dir.join(".git").exists() {
        crate::coding::git(dir, &["init", "-q"]).await.map_err(|e| format!("git init failed: {e}"))?;
        commit(dir, "Muse's workshop").await?;
    }
    Ok(())
}

/// Commit everything in the workshop as Muse. Returns the short hash, or None if nothing changed.
async fn commit(dir: &Path, message: &str) -> Result<Option<String>, String> {
    use crate::coding::git;
    git(dir, &["add", "-A"]).await?;
    if git(dir, &["status", "--porcelain"]).await?.trim().is_empty() {
        return Ok(None);
    }
    git(dir, &["-c", "user.name=Muse", "-c", "user.email=muse@localhost", "commit", "-q", "-m", message]).await?;
    Ok(Some(git(dir, &["rev-parse", "--short", "HEAD"]).await?.trim().to_string()))
}

/// Claude Code's arguments for a try: a new conversation, or picking up `session` (`resume`).
/// Sessions are kept (no `--no-session-persistence`) so a cut-off one can be resumed.
fn args(cfg: &AssistantConfig, session: &str, resume: bool) -> Vec<String> {
    let mut tools = vec!["Read", "Edit", "Write", "MultiEdit", "Glob", "Grep", "Bash", "TodoWrite", "NotebookEdit"];
    if cfg.web {
        tools.extend(["WebSearch", "WebFetch"]);
    }
    let mut a: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--model",
        &cfg.agent_model,
        "--effort",
        "high",
        // Exactly these tools, nothing asks: a permission prompt would wait forever.
        "--permission-mode",
        "dontAsk",
        "--strict-mcp-config",
        // Not the user's Claude Code hooks (away mode, "Claude finished" queue items).
        "--settings",
        r#"{"disableAllHooks":true}"#,
        "--disable-slash-commands",
        "--no-chrome",
    ]
    .map(String::from)
    .to_vec();
    a.extend([
        "--allowedTools".into(),
        tools.join(","),
        "--disallowedTools".into(),
        // Also `git -C <dir> …`, which would slip past those (the hub publishes the website).
        "Bash(git commit:*),Bash(git push:*),Bash(git reset:*),Bash(git rebase:*),Bash(git -C:*),Bash(git remote:*)".into(),
        "--append-system-prompt".into(),
        crate::prompts::MUSE_SYSTEM.text(),
        if resume { "--resume" } else { "--session-id" }.into(),
        session.into(),
    ]);
    a
}

/// A message from Muse's outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub at_ms: u64,
    pub title: String,
    pub body: String,
}

/// A message file's title (its first `# Heading`, else its first line, else its name) and text.
fn parse_message(name: &str, text: &str) -> (String, String) {
    let text = text.trim();
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let (title, body) = match first.trim().strip_prefix("# ") {
        Some(h) => (h.trim().to_string(), rest.trim().to_string()),
        None if text.chars().count() <= 80 && !text.contains('\n') && !text.is_empty() => (text.to_string(), String::new()),
        None => {
            let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
            (stem.replace(['-', '_'], " ").trim().to_string(), text.to_string())
        }
    };
    let title = if title.is_empty() { "A note".to_string() } else { clip(&title, 80) };
    (title, clip(&body, MAX_MESSAGE))
}

/// Send what's waiting in the outbox: each message to the session's page and (up to
/// `MAX_PUSHES` per try) every phone, then into `outbox/sent/`. While Muse works (`settle`),
/// a file changed in the last couple of seconds waits for the next look.
fn deliver_outbox(hub: &Arc<Hub>, dir: &Path, run_id: &str, settle: bool, pushed: &mut usize) {
    let outbox = dir.join("outbox");
    let Ok(entries) = std::fs::read_dir(&outbox) else { return };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            p.is_file()
                && !name.eq_ignore_ascii_case("README.md")
                && matches!(p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("md" | "txt"))
        })
        .collect();
    files.sort();
    let sent = outbox.join("sent");
    for path in files {
        let fresh = || std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if settle && fresh().is_some_and(|age| age < Duration::from_secs(2)) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("note.md").to_string();
        // Moved first, so a message is never sent twice.
        if std::fs::create_dir_all(&sent).is_err() {
            return;
        }
        let stamp = jiff::Zoned::now().strftime("%Y-%m-%d-%H%M%S").to_string();
        let target = (1..100)
            .map(|n| sent.join(if n == 1 { format!("{stamp}-{name}") } else { format!("{stamp}-{n}-{name}") }))
            .find(|p| !p.exists());
        let Some(target) = target else { continue };
        if let Err(e) = std::fs::rename(&path, &target) {
            tracing::warn!("couldn't move {} to the sent folder: {e}", path.display());
            continue;
        }
        let (title, body) = parse_message(&name, &String::from_utf8_lossy(&bytes));
        tracing::info!(%title, "Muse wrote to the user");
        let message = Message { at_ms: now_ms(), title, body };
        hub.agents.add_message(hub, run_id, message.clone());
        if *pushed < MAX_PUSHES {
            *pushed += 1;
            let text = if message.body.is_empty() { String::new() } else { crate::agents::first_sentence(&message.body) };
            hub.alert(crate::alerts::AlertEvent::Broadcast(PushNotification {
                title: format!("✦ Muse: {}", message.title),
                body: text,
                tag: Some(format!("muse:{run_id}:{}", message.at_ms)),
                url: Some(format!("#/agent/{run_id}")),
            }));
        }
    }
}

/// Run one try of Claude Code in the workshop, sending outbox messages as they appear.
async fn work(hub: &Arc<Hub>, cfg: &AssistantConfig, run: Run, dir: &Path, run_id: &str, progress: &ProgressTx) -> Result<Value, assistant::AskError> {
    let mut pushed = 0;
    let claude = assistant::run_claude_in(hub, cfg, run, dir, DEADLINE, Some(progress));
    tokio::pin!(claude);
    let mut tick = tokio::time::interval(OUTBOX_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let out = loop {
        tokio::select! {
            out = &mut claude => break out,
            // The first tick is at once: anything left from a try that was stopped goes out too.
            _ = tick.tick() => deliver_outbox(hub, dir, run_id, true, &mut pushed),
        }
    };
    deliver_outbox(hub, dir, run_id, false, &mut pushed);
    out
}

/// Muse's little card on the HUD of the computer it works on (the primary), when Claude's HUD
/// is allowed there: what Muse says it's doing, in its own words, and its goals for the session
/// (its TodoWrite list). Not the commands it runs. Sent at most every couple of seconds.
#[derive(Default)]
pub struct HudCard {
    /// Muse's latest finished bit of narration, tidied up.
    said: String,
    /// What it's writing now (streamed), not finished yet.
    draft: String,
    goals: Vec<PlanStep>,
    sent: Option<((String, Vec<PlanStep>), std::time::Instant)>,
}

const CARD_KEY: &str = "muse";

impl HudCard {
    /// A step from Muse's run.
    pub fn feed(&mut self, hub: &Arc<Hub>, p: &assistant::Progress) {
        use assistant::Progress;
        match p {
            Progress::Delta { text } => {
                self.draft.push_str(text);
                // Long enough to say something: no need to wait for the end of it.
                if self.draft.len() > 4000 {
                    self.settle();
                }
                return;
            }
            // A new message, or it moved on to a tool: what it wrote is finished.
            Progress::Reset | Progress::Status { .. } => self.settle(),
            Progress::Goals { goals } => {
                self.settle();
                self.goals = goals.clone();
            }
            Progress::Answer(_) | Progress::Error { .. } => return,
        }
        self.send(hub, false);
    }

    /// Nothing new for a moment: show what it wrote so far, and anything held back.
    pub fn quiet(&mut self, hub: &Arc<Hub>) {
        self.settle();
        self.send(hub, false);
    }

    fn settle(&mut self) {
        let said = summary(&std::mem::take(&mut self.draft));
        if !said.is_empty() {
            self.said = said;
        }
    }

    /// The card's text: Muse's words, else the goal it's on, else that it's starting.
    fn text(&self) -> String {
        if !self.said.is_empty() {
            return self.said.clone();
        }
        match self.goals.iter().find(|g| g.status == StepStatus::Doing) {
            Some(g) => g.text.clone(),
            None => "Getting started".into(),
        }
    }

    fn send(&mut self, hub: &Arc<Hub>, done: bool) {
        let now = (self.text(), self.goals.clone());
        if !done && self.sent.as_ref().is_some_and(|(s, at)| *s == now || at.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.sent = Some((now.clone(), std::time::Instant::now()));
        send_card(hub, now.0, now.1, done);
    }

    pub fn finished(mut self, hub: &Arc<Hub>, out: &Result<(String, Vec<String>), String>) {
        self.said = match out {
            Ok((report, _)) => format!("Done: {}", clip(&summary(report), MAX_CARD_TEXT - 6)),
            Err(e) => format!("Stopped: {}", clip(&summary(e), MAX_CARD_TEXT - 9)),
        };
        self.send(hub, true);
    }
}

/// A sentence or two of what Muse wrote, as plain text for the card.
fn summary(text: &str) -> String {
    // Headings are labels, not something said.
    let prose = text.lines().filter(|l| !l.trim_start().starts_with('#')).collect::<Vec<_>>().join(" ");
    let plain: String = prose.chars().filter(|c| !matches!(c, '*' | '`' | '#' | '>')).collect();
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain = plain.trim_start_matches(['-', ' ']);
    // Up to two sentences, stopping once there's enough to read.
    let mut out = String::new();
    for (i, sentence) in plain.split_inclusive(". ").enumerate() {
        if i >= 2 || (out.chars().count() >= 90 && i >= 1) {
            break;
        }
        out.push_str(sentence);
    }
    clip(&out, MAX_CARD_TEXT)
}

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}

fn send_card(hub: &Arc<Hub>, text: String, goals: Vec<PlanStep>, done: bool) {
    // Muse works on the hub's computer: the primary.
    let Some(w) = hub.snapshot().into_iter().find(|w| w.info.is_primary && w.capabilities.hud.ai_can_write()) else { return };
    let hub = hub.clone();
    tokio::spawn(async move {
        let op = wsm_protocol::hud::HudOp::Card { key: CARD_KEY.into(), title: NAME.into(), text, done, goals };
        let msg = |request_id| wsm_protocol::HubToAgent::Assisted {
            inner: Box::new(wsm_protocol::HubToAgent::Hud { request_id, op, requested_by: NAME.into() }),
        };
        if let Err(e) = hub.request_with_timeout(&w.info.id, msg, Duration::from_secs(10)).await {
            tracing::debug!("Muse's HUD card not delivered: {e:?}");
        }
    });
}

fn status(p: &ProgressTx, text: String) {
    let _ = p.send(assistant::Progress::Status { text });
}

/// How a try begins.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Start {
    /// A new session (`closed`: an earlier one that was given up on after `MAX_ATTEMPTS`).
    New { closed: Option<u64> },
    /// Picking up the cut-off conversation.
    Resume { why: String },
    /// Continuing the session from its files: its conversation couldn't be picked up.
    Lost { why: String },
}

/// What a try is told first.
fn opening(number: u64, attempt: u32, when: &str, place: &str, start: &Start, nudge: &str) -> String {
    use crate::prompts::*;
    let (number, attempt, max) = (number.to_string(), attempt.to_string(), MAX_ATTEMPTS.to_string());
    let mut parts = vec![match start {
        Start::New { .. } => MUSE_START_NEW.fill(&[("number", &number), ("when", when), ("place", place)]),
        _ => MUSE_START_CONTINUED.fill(&[("number", &number), ("attempt", &attempt), ("max_attempts", &max), ("when", when), ("place", place)]),
    }];
    match start {
        Start::New { closed: Some(n) } => parts.push(MUSE_START_CLOSED.fill(&[("closed", &n.to_string()), ("max_attempts", &max)])),
        Start::New { closed: None } => {}
        Start::Resume { why } => parts.push(MUSE_START_RESUME.fill(&[("why", why), ("number", &number)])),
        Start::Lost { why } => parts.push(MUSE_START_LOST.fill(&[("why", why), ("number", &number)])),
    }
    let nudge = nudge.trim();
    match (nudge.is_empty(), start) {
        (true, Start::New { .. }) => parts.push(MUSE_START_NO_NUDGE.text()),
        (true, _) => {}
        (false, Start::New { .. }) => parts.push(MUSE_START_NUDGE.fill(&[("nudge", nudge)])),
        (false, _) => parts.push(MUSE_START_NUDGE_ADDED.fill(&[("nudge", nudge)])),
    }
    parts.join("\n").trim_end().to_string()
}

/// Why a try didn't finish, in a few words for the next one.
fn why_it_stopped(report: &str) -> String {
    let r = report.to_lowercase();
    if r.contains("took too long") {
        "it ran out of time".into()
    } else if r.contains("limit") {
        "a usage limit".into()
    } else {
        clip(report, 160)
    }
}

fn is_lost_conversation(out: &Result<Value, assistant::AskError>) -> bool {
    matches!(out, Ok(v) if v["is_error"] == Value::Bool(true)
        && v["result"].as_str().is_some_and(|r| r.to_lowercase().contains("no conversation found")))
}

/// One Muse try: a new session, or the unfinished one picked up where it stopped (`fresh`
/// starts a new one anyway). Returns its report and what was done.
pub(crate) async fn run(hub: &Arc<Hub>, run_id: &str, nudge: &str, fresh: bool, progress: &ProgressTx) -> Result<(String, Vec<String>), String> {
    let dir = folder().ok_or("no home folder to keep Muse's workshop in")?;
    run_in(hub, &dir, run_id, nudge, fresh, progress).await
}

async fn run_in(hub: &Arc<Hub>, dir: &Path, run_id: &str, nudge: &str, fresh: bool, progress: &ProgressTx) -> Result<(String, Vec<String>), String> {
    let cfg = hub.assistant_config().ok_or_else(|| assistant::AskError::NotSetUp.message())?;
    let dir = dir.to_path_buf();
    status(progress, format!("Opening the workshop at {}", dir.display()));
    scaffold(&dir).await?;

    let stopped = "it was stopped, or the hub restarted, before it finished".to_string();
    let (mut open, mut start) = match load_open(hub) {
        Some(o) if !fresh && o.attempts < MAX_ATTEMPTS => {
            let why = o.ended.clone().unwrap_or(stopped);
            (Open { attempts: o.attempts + 1, ended: None, ..o }, Start::Resume { why })
        }
        before => {
            let number = hub.store.kv_get(SESSIONS_KEY).ok().flatten().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0) + 1;
            let _ = hub.store.kv_set(SESSIONS_KEY, &number.to_string());
            let closed = before.filter(|_| !fresh).map(|o| o.number);
            (Open { number, session: assistant::new_uuid(), attempts: 1, ended: None }, Start::New { closed })
        }
    };
    // Saved before it starts: a try that never reports back (stopped, hub restart) stays open.
    save_open(hub, Some(&open));
    let number = open.number;
    let now = jiff::Timestamp::now().to_zoned(crate::scheduler::zone(&crate::scheduler::hub_zone_name()));
    let when = now.strftime("%A %-d %B %Y, %H:%M").to_string();
    let place = format!("{}, the user's {} computer", hub.config.hub_name, std::env::consts::OS);
    if matches!(start, Start::Resume { .. }) {
        status(progress, format!("Picking up session #{number} where it stopped"));
    }

    let website = site::prepare(hub, &dir).await;
    let began = std::time::Instant::now();
    let make = |open: &Open, start: &Start| Run {
        args: args(&cfg, &open.session, matches!(start, Start::Resume { .. })),
        prompt: match &website {
            Some(w) => format!("{}\n\n{w}", opening(number, open.attempts, &when, &place, start, nudge)),
            None => opening(number, open.attempts, &when, &place, start, nudge),
        },
        session: open.session.clone(),
        token: String::new(),
    };
    let mut out = work(hub, &cfg, make(&open, &start), &dir, run_id, progress).await;
    if let Start::Resume { why } = &start
        && is_lost_conversation(&out)
    {
        tracing::info!("couldn't pick up Muse session #{number}'s conversation; carrying on from its files");
        start = Start::Lost { why: why.clone() };
        open.session = assistant::new_uuid();
        save_open(hub, Some(&open));
        out = work(hub, &cfg, make(&open, &start), &dir, run_id, progress).await;
    }

    // Whatever happened, keep what it made.
    let (report, failed) = match out {
        Ok(v) => {
            let report = v["result"].as_str().unwrap_or("").trim().to_string();
            if v["is_error"] == Value::Bool(true) || v["subtype"].as_str().is_some_and(|s| s != "success") {
                let why = if report.is_empty() { v["subtype"].as_str().unwrap_or("unknown error").to_string() } else { report };
                (format!("Claude Code stopped: {}", assistant::clip(&why, 300)), true)
            } else if report.is_empty() {
                ("Finished, with nothing to report.".to_string(), false)
            } else {
                (report, false)
            }
        }
        Err(e) => (e.message(), true),
    };
    let attempt = open.attempts;
    if failed {
        // Left open for the next press. A try that barely started (say, straight into a usage
        // limit) doesn't count, though the first always does: it began the session.
        if began.elapsed() < REAL_ATTEMPT {
            open.attempts = open.attempts.saturating_sub(1).max(1);
        }
        open.ended = Some(why_it_stopped(&report));
        save_open(hub, Some(&open));
    } else {
        save_open(hub, None);
    }
    status(progress, "Saving the session".into());
    let title = format!(
        "Muse session #{number}{}{}",
        if attempt > 1 { format!(", try {attempt}") } else { String::new() },
        if failed { " (stopped)" } else { "" }
    );
    let message = format!("{title}\n\n{}", assistant::clip(&report, 1500));
    let mut actions = Vec::new();
    let saved = match commit(&dir, &message).await {
        Ok(Some(hash)) => {
            actions.push(format!("Committed {hash} in {}", dir.display()));
            format!("Saved as commit {hash}.")
        }
        Ok(None) => "Nothing in the workshop changed.".into(),
        Err(e) => format!("Couldn't commit the workshop: {e}"),
    };
    // The website goes out only after a session that finished (a cut-off one may be mid-edit).
    let mut saved = saved;
    if !failed {
        status(progress, "Publishing the website".into());
        match site::publish(hub, &dir, &message).await {
            Some(site::Outcome::Published { hash, files }) => {
                actions.push(format!("Published {hash} to the website ({} file{})", files.len(), if files.len() == 1 { "" } else { "s" }));
                saved.push_str(&format!(" Website updated ({hash})."));
            }
            Some(site::Outcome::Held(why)) => saved.push_str(&format!(" Website update held: {why}.")),
            Some(site::Outcome::Failed(why)) => saved.push_str(&format!(" Website didn't publish: {why}.")),
            Some(site::Outcome::Unchanged) | None => {}
        }
    }
    if failed {
        let next = if open.attempts < MAX_ATTEMPTS {
            "Press Muse again to pick up where it stopped."
        } else {
            "That was its last try; the next press starts a new session."
        };
        return Err(format!("{report}\n\n{saved} {next}"));
    }
    Ok((format!("{report}\n\n{saved}"), actions))
}

/// The unfinished session the next press would pick up, if any.
pub fn unfinished(hub: &Hub) -> Option<u64> {
    load_open(hub).filter(|o| o.attempts < MAX_ATTEMPTS).map(|o| o.number)
}

#[derive(Serialize)]
pub struct MuseInfo {
    pub folder: Option<String>,
    pub sessions: u64,
    /// The session working now, if any.
    pub running: Option<String>,
    /// A session that was cut off: the next press picks it up (unless asked to start afresh).
    pub unfinished: Option<u64>,
}

pub fn info(hub: &Hub) -> MuseInfo {
    let running = hub.agents.running_muse(hub);
    MuseInfo {
        folder: folder().map(|p| p.display().to_string()),
        sessions: hub.store.kv_get(SESSIONS_KEY).ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0),
        unfinished: if running.is_some() { None } else { unfinished(hub) },
        running,
    }
}

/// Muse as the primary workstation's own tray window shows it.
pub struct MuseHere {
    /// Claude is set up, so Muse can start.
    pub available: bool,
    /// A session is working now.
    pub running: bool,
    /// The cut-off session the button would pick up.
    pub unfinished: Option<u64>,
}

pub fn muse_here(hub: &Hub) -> MuseHere {
    let running = hub.agents.running_muse(hub).is_some();
    MuseHere {
        available: hub.assistant_config().is_some(),
        running,
        unfinished: if running { None } else { unfinished(hub) },
    }
}

/// The Muse button in the primary workstation's tray window: someone at this computer started
/// it, as the phone app's button would. Needs a tokio runtime.
pub fn start_muse_here(hub: &Arc<Hub>) -> Result<(), String> {
    if hub.assistant_config().is_none() {
        return Err(crate::assistant::AskError::NotSetUp.message());
    }
    crate::agents::Agents::start_muse(hub, &crate::talk::here(), "", false).map(|_| ())
}

/// The longest mail the tray window sends.
pub const MAX_MAIL: usize = 20_000;

/// Mail for Muse from the tray window: a note in the workshop's inbox, which Muse reads first
/// next session. Returns the file's name.
pub fn mail_muse(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Write something for Muse first".into());
    }
    if text.chars().count() > MAX_MAIL {
        return Err(format!("Keep it under {MAX_MAIL} characters"));
    }
    let inbox = folder().ok_or("couldn't find your home folder")?.join("inbox");
    std::fs::create_dir_all(&inbox).map_err(|e| format!("couldn't create {}: {e}", inbox.display()))?;
    let now = jiff::Zoned::now();
    let stem = format!("mail-{}", now.strftime("%Y-%m-%d-%H%M%S"));
    let body = format!("# Mail\n\nSent {} from this computer.\n\n{text}\n", now.strftime("%A %-d %B %Y, %H:%M"));
    for n in 1..100 {
        let name = if n == 1 { format!("{stem}.md") } else { format!("{stem}-{n}.md") };
        let path = inbox.join(&name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(body.as_bytes()).map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
                return Ok(name);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("couldn't write {}: {e}", path.display())),
        }
    }
    Err("Muse's inbox has too much mail from this second".into())
}

/// What Muse has written to the user (its outbox's `sent/` folder), newest first: for the Muse
/// window on this computer.
pub fn letters(limit: usize) -> Vec<Message> {
    folder().map(|f| letters_in(&f.join("outbox").join("sent"), limit)).unwrap_or_default()
}

fn letters_in(sent: &Path, limit: usize) -> Vec<Message> {
    let Ok(entries) = std::fs::read_dir(sent) else { return Vec::new() };
    let mut files: Vec<(u64, String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if !(lower.ends_with(".md") || lower.ends_with(".txt")) || !e.file_type().ok()?.is_file() {
                return None;
            }
            // When Muse wrote it (moving it to sent/ keeps that time).
            let at_ms = e.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
            Some((at_ms, name, e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    files
        .into_iter()
        .take(limit)
        .filter_map(|(at_ms, name, path)| {
            let text = std::fs::read(&path).ok()?;
            let text = String::from_utf8_lossy(&text[..text.len().min(64 * 1024)]);
            // Sent files are named "<stamp>-<name>"; the title falls back to the original name.
            let original = name.splitn(5, '-').nth(4).filter(|n| !n.is_empty()).unwrap_or(&name);
            let (title, body) = parse_message(original, &text);
            Some(Message { at_ms, title, body })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_says_what_muse_says_not_its_commands() {
        assert_eq!(
            summary("## Plan

I've read the inbox. **Now** I'm building a tide-clock in `sandbox/tides`, because the last one was static. Then tests."),
            "I've read the inbox. Now I'm building a tide-clock in sandbox/tides, because the last one was static. "
                .trim_end()
        );
        assert_eq!(summary("  "), "");
        assert!(summary(&"word ".repeat(200)).chars().count() <= MAX_CARD_TEXT);

        let mut card = HudCard::default();
        assert_eq!(card.text(), "Getting started");
        card.goals = vec![PlanStep { text: "Build the tide-clock".into(), status: StepStatus::Doing }];
        assert_eq!(card.text(), "Build the tide-clock");
        card.draft = "Sketching the tide curve first.".into();
        card.settle();
        assert_eq!(card.text(), "Sketching the tide curve first.");
        // An empty message doesn't wipe what it last said.
        card.settle();
        assert_eq!(card.text(), "Sketching the tide curve first.");
    }

    #[test]
    fn the_window_lists_what_muse_sent_newest_first() {
        let dir = std::env::temp_dir().join(format!("wsm-letters-{}", crate::store::Store::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(letters_in(&dir.join("missing"), 10).is_empty());
        let write = |name: &str, text: &str, secs_ago: u64| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            let when = std::time::SystemTime::now() - Duration::from_secs(secs_ago);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(when).unwrap();
        };
        write("2026-11-20-101500-old.md", "# Older

First.", 600);
        write("2026-11-21-101500-can-you-make-one-dial.md", "Is one dial enough, or two?
The second covers winter.", 60);
        write(".gitkeep", "", 1);
        write("notes.json", "{}", 1);
        let got = letters_in(&dir, 10);
        assert_eq!(got.iter().map(|m| m.title.as_str()).collect::<Vec<_>>(), ["can you make one dial", "Older"]);
        assert_eq!(got[0].body, "Is one dial enough, or two?
The second covers winter.");
        assert!(got[0].at_ms > got[1].at_ms);
        assert_eq!(letters_in(&dir, 1).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outbox_messages_have_a_title_and_text() {
        assert_eq!(
            parse_message("q.md", "# Which wall?\n\nThe shop needs a photo of a real wall. Could you send one?\n"),
            ("Which wall?".into(), "The shop needs a photo of a real wall. Could you send one?".into())
        );
        assert_eq!(parse_message("ping.txt", "The sundial page is done."), ("The sundial page is done.".into(), String::new()));
        assert_eq!(
            parse_message("wall-finder_ready.md", "First line.\nSecond line."),
            ("wall finder ready".into(), "First line.\nSecond line.".into())
        );
        assert_eq!(parse_message("x.md", ""), ("x".into(), String::new()));
        assert!(parse_message("x.md", &format!("# t\n{}", "a".repeat(9000))).1.chars().count() <= MAX_MESSAGE);
    }

    #[test]
    fn each_kind_of_start_says_what_happened() {
        let p = |s: &Start, nudge: &str| opening(25, 2, "Wednesday", "Thunderbolt", s, nudge);
        let new = p(&Start::New { closed: None }, "");
        assert!(new.starts_with("Muse session #25. It's Wednesday on Thunderbolt."));
        assert!(new.ends_with("No nudge this time: the session is yours. Begin with the ritual in CLAUDE.md."));
        assert!(p(&Start::New { closed: Some(24) }, "").contains("Session #24 was cut off 3 times and has been closed"));
        let resumed = p(&Start::Resume { why: "it ran out of time".into() }, "try the wall");
        assert!(resumed.starts_with("Muse session #25, continued (try 2 of 3)."));
        assert!(resumed.contains("cut off (it ran out of time). This conversation is where you left off"));
        assert!(resumed.ends_with("The user added a nudge (a direction, not a strict task):\ntry the wall"));
        assert!(!resumed.contains("No nudge"));
        assert!(p(&Start::Lost { why: "a usage limit".into() }, "").contains("couldn't be picked up, so you're starting from the files"));
        assert_eq!(why_it_stopped("Claude Code stopped: Claude AI usage limit reached|1764100000"), "a usage limit");
        assert_eq!(why_it_stopped("It took too long"), "it ran out of time");
    }

    type Calls = Arc<std::sync::Mutex<Vec<Run>>>;

    /// A hub whose "Claude Code" answers each try from `script` (and may write files in the workshop).
    type Try = Box<dyn FnOnce(&Path) -> Value + Send>;

    fn hub_with(dir: &Path, script: Vec<Try>) -> (Arc<Hub>, Calls) {
        let config = crate::HubConfig {
            assistant: Some(tokio::sync::watch::channel(Some(AssistantConfig::default())).1),
            ..Default::default()
        };
        let hub = Arc::new(Hub::new(config, crate::Store::open_in_memory().unwrap()));
        let calls: Calls = Arc::default();
        let (log, dir, script) = (calls.clone(), dir.to_path_buf(), Arc::new(std::sync::Mutex::new(script.into_iter())));
        let fake: assistant::FakeClaude = Box::new(move |_, run| {
            log.lock().unwrap().push(run);
            let step = script.lock().unwrap().next().expect("no more tries scripted");
            let out = step(&dir);
            Box::pin(async move { out })
        });
        let _ = hub.assistant.fake.set(fake);
        (hub, calls)
    }

    fn ok(text: &str) -> Value {
        serde_json::json!({"type": "result", "subtype": "success", "is_error": false, "result": text})
    }
    fn failed(text: &str) -> Value {
        serde_json::json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": text})
    }
    fn flag<'a>(run: &'a Run, name: &str) -> Option<&'a str> {
        run.args.iter().position(|a| a == name).map(|i| run.args[i + 1].as_str())
    }

    async fn last_commit(dir: &Path) -> Result<String, String> {
        crate::coding::git(dir, &["log", "-1", "--format=%s"]).await
    }

    #[tokio::test]
    async fn a_cut_off_session_is_picked_up_where_it_stopped() {
        let dir = std::env::temp_dir().join(format!("wsm-muse-{}", crate::store::Store::new_id()));
        let (hub, calls) = hub_with(
            &dir,
            vec![
                // Try 1: writes to the user, then hits a usage limit.
                Box::new(|d: &Path| {
                    std::fs::write(d.join("outbox/found.md"), "# Found a bug\n\nThe wall card's knot ring is 2° off.").unwrap();
                    std::fs::write(d.join("notes/half.md"), "half done").unwrap();
                    failed("Claude AI usage limit reached")
                }),
                // Try 2: the conversation is gone, so it carries on from the files (try 3 of the run).
                Box::new(|_: &Path| failed("No conversation found with session ID: abc")),
                Box::new(|d: &Path| {
                    std::fs::write(d.join("notes/half.md"), "all done").unwrap();
                    ok("Finished the knot fix.")
                }),
                // A new session.
                Box::new(|_: &Path| ok("Made a thing.")),
            ],
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        let err = run_in(&hub, &dir, "r1", "", false, &tx).await.unwrap_err();
        assert!(err.contains("usage limit") && err.ends_with("Press Muse again to pick up where it stopped."), "{err}");
        let open = load_open(&hub).unwrap();
        assert_eq!((open.number, open.attempts, open.ended.as_deref()), (1, 1, Some("a usage limit")));
        assert_eq!(unfinished(&hub), Some(1));
        {
            let c = calls.lock().unwrap();
            assert_eq!(flag(&c[0], "--session-id"), Some(open.session.as_str()));
            assert!(!c[0].args.contains(&"--no-session-persistence".to_string()), "kept so it can be resumed");
        }
        // The message went out and was filed; the half-done work was committed anyway.
        assert!(!dir.join("outbox/found.md").exists());
        let sent: Vec<String> = std::fs::read_dir(dir.join("outbox/sent")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(sent.iter().any(|n| n.ends_with("-found.md")), "{sent:?}");
        assert_eq!(last_commit(&dir).await.unwrap().trim(), "Muse session #1 (stopped)");

        run_in(&hub, &dir, "r2", "and the label", false, &tx).await.unwrap();
        {
            let c = calls.lock().unwrap();
            assert_eq!(flag(&c[1], "--resume"), Some(open.session.as_str()), "picks up the same conversation");
            assert!(c[1].prompt.starts_with("Muse session #1, continued (try 2 of 3)."), "{}", c[1].prompt);
            assert!(c[1].prompt.contains("cut off (a usage limit)") && c[1].prompt.contains("and the label"));
            let fresh = flag(&c[2], "--session-id").unwrap();
            assert_ne!(fresh, open.session);
            assert!(c[2].prompt.contains("couldn't be picked up"));
        }
        assert_eq!(load_open(&hub), None, "finished, so nothing to pick up");
        assert_eq!(unfinished(&hub), None);
        assert_eq!(last_commit(&dir).await.unwrap().trim(), "Muse session #1, try 2");
        assert_eq!(hub.store.kv_get(SESSIONS_KEY).unwrap().as_deref(), Some("1"), "still one session");

        // Given up on after its last try: the next press starts session #2 and says so.
        save_open(&hub, Some(&Open { number: 1, session: "s".into(), attempts: MAX_ATTEMPTS, ended: None }));
        assert_eq!(unfinished(&hub), None);
        run_in(&hub, &dir, "r3", "", false, &tx).await.unwrap();
        let c = calls.lock().unwrap();
        assert!(c[3].prompt.starts_with("Muse session #2.") && c[3].prompt.contains("Session #1 was cut off 3 times"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fresh_starts_a_new_session_and_the_outbox_waits_for_finished_files() {
        let dir = std::env::temp_dir().join(format!("wsm-muse-{}", crate::store::Store::new_id()));
        let (hub, calls) = hub_with(&dir, vec![Box::new(|_: &Path| ok("New."))]);
        save_open(&hub, Some(&Open { number: 7, session: "s7".into(), attempts: 1, ended: None }));
        hub.store.kv_set(SESSIONS_KEY, "7").unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        run_in(&hub, &dir, "r", "", true, &tx).await.unwrap();
        let c = calls.lock().unwrap();
        assert!(c[0].prompt.starts_with("Muse session #8.") && !c[0].prompt.contains("closed"), "{}", c[0].prompt);
        assert!(flag(&c[0], "--resume").is_none());
        drop(c);

        // While Muse works, a file written a moment ago waits; README stays put.
        std::fs::write(dir.join("outbox/now.md"), "# Hi").unwrap();
        let mut pushed = 0;
        deliver_outbox(&hub, &dir, "r", true, &mut pushed);
        assert!(dir.join("outbox/now.md").exists() && pushed == 0);
        for i in 0..5 {
            std::fs::write(dir.join(format!("outbox/m{i}.md")), format!("# M{i}")).unwrap();
        }
        deliver_outbox(&hub, &dir, "r", false, &mut pushed);
        assert_eq!(pushed, MAX_PUSHES, "only the first few buzz the phone");
        assert!(dir.join("outbox/README.md").exists());
        assert_eq!(std::fs::read_dir(dir.join("outbox")).unwrap().flatten().filter(|e| e.path().is_file()).count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn scaffold_builds_the_workshop_and_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("wsm-muse-{}", crate::store::Store::new_id()));
        scaffold(&dir).await.unwrap();
        for (path, _) in template() {
            assert!(dir.join(path).exists(), "{path} missing");
        }
        assert!(dir.join(".git").exists());
        assert!(crate::coding::git(&dir, &["status", "--porcelain"]).await.unwrap().trim().is_empty(), "first commit has everything");

        std::fs::write(dir.join("memory/state.md"), "mine").unwrap();
        std::fs::remove_file(dir.join("ideas/BACKLOG.md")).unwrap();
        scaffold(&dir).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("memory/state.md")).unwrap(), "mine");
        assert!(dir.join("ideas/BACKLOG.md").exists(), "missing pieces come back");

        assert!(commit(&dir, "x").await.unwrap().is_some());
        assert!(commit(&dir, "y").await.unwrap().is_none(), "nothing to commit");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

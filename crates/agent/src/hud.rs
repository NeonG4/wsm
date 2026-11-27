//! Claude's HUD: what's on it, and handing changes to the overlay window.
//!
//! The state lives here (so Claude can read its notes back, and a new window can be filled in);
//! the window itself is drawn by `hud_window` on the tray's event loop, which registers a
//! [`Sink`] at start-up. Without one (no tray, or an OS the overlay doesn't support yet) every
//! request is refused with a reason.
//!
//! The HUD is on screen whenever it's allowed here and not switched off from the phone: quiet
//! when nobody is using it, lit up (frame, status, feed, pointer) while Claude works, and back
//! to quiet a little while after Claude's last request. Its notepad, plan and whiteboard are
//! kept (also across restarts) until Claude or the user clears them. Messages sent to the screen
//! from the phone or Claude show on it too, as a card, instead of a system dialog.

use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use wsm_protocol::hud::{HudOp, HudState, MAX_MARKS, MAX_NOTEPAD, MAX_SHAPES, NoteMode, PointerAction};

use crate::activity;

/// Back to the quiet look this long after Claude's last request.
const IDLE_HIDE: Duration = Duration::from_secs(150);
/// Close the window (freeing the web view) this long after it was hidden.
const CLOSE_AFTER: Duration = Duration::from_secs(600);

/// What the window is told.
#[derive(Debug, Clone)]
pub enum WindowMsg {
    /// Show the window if needed, then draw this (JSON for the page's `hud.update`).
    Draw(String),
    /// Hide the window.
    Hide,
    /// Close it and free the web view.
    Close,
    /// Open this workstation's settings page in its own HUD window (or bring it up and go to
    /// this link). Not tied to the overlay: it opens whether or not Claude's HUD is on.
    #[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
    Settings(String),
    /// You clicked into the notepad (true) or finished writing (false): the window takes the
    /// keyboard only meanwhile.
    #[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
    Typing(bool),
}

/// Hands messages to the window's event loop. Returns false once the loop is gone.
pub type Sink = Box<dyn Fn(WindowMsg) -> bool + Send>;

/// How long a message card stays up: long enough to read it.
fn message_secs(body: &str) -> u64 {
    (10 + body.split_whitespace().count() as u64 / 3).min(60)
}

struct Message {
    id: u32,
    title: String,
    body: String,
    from: String,
    until: Instant,
}

struct Card {
    key: String,
    title: String,
    text: String,
    done: bool,
    goals: Vec<wsm_protocol::hud::PlanStep>,
    /// When a finished card goes (or a forgotten one: no news for a long while).
    until: Instant,
}

/// A working card with no news for this long goes (its agent died without saying so).
const CARD_SILENT: Duration = Duration::from_secs(20 * 60);
/// A finished card stays this long.
const CARD_DONE: Duration = Duration::from_secs(25);

struct Inner {
    state: HudState,
    cards: Vec<Card>,
    /// Claude is working with the HUD (shown unless it's turned off).
    active: bool,
    messages: Vec<Message>,
    next_message: u32,
    /// Marker id → when it fades.
    expires: Vec<(u32, Option<Instant>)>,
    next_mark: u32,
    last_request: Option<Instant>,
    hidden_since: Option<Instant>,
    window_open: bool,
    watcher: bool,
    /// Who last used it, for the activity log (one line per session).
    logged: Option<(String, Instant)>,
}

static HUD: LazyLock<Mutex<Inner>> = LazyLock::new(|| {
    Mutex::new(Inner {
        state: saved_content(),
        cards: Vec::new(),
        active: false,
        messages: Vec::new(),
        next_message: 1,
        expires: Vec::new(),
        next_mark: 1,
        last_request: None,
        hidden_since: None,
        window_open: false,
        watcher: false,
        logged: None,
    })
});
static SINK: LazyLock<Mutex<Option<Sink>>> = LazyLock::new(Mutex::default);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Called by the window code once its event loop runs.
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn set_sink(sink: Sink) {
    *lock(&SINK) = Some(sink);
}

fn send(msg: WindowMsg) -> bool {
    let mut sink = lock(&SINK);
    match sink.as_ref() {
        Some(f) if f(msg) => true,
        Some(_) => {
            *sink = None;
            false
        }
        None => false,
    }
}

/// Show the settings page (`url`, already authorized) in the HUD's settings window. False when
/// there's no HUD window code here (not Windows, or no tray): open it in the browser instead.
pub fn open_settings(url: &str) -> bool {
    cfg!(all(windows, feature = "tray")) && send(WindowMsg::Settings(url.to_string()))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Why the HUD can't be drawn here, if it can't.
pub fn unavailable() -> Option<&'static str> {
    if !cfg!(windows) {
        return Some("Claude's HUD only works on Windows so far");
    }
    if lock(&SINK).is_none() {
        return Some("Claude's HUD needs the tray app (the agent runs without its tray icon here)");
    }
    None
}

// ------------------------------------------------------------------------------------------------
// Preferences: kept in `hud.json` next to the agent's other data, set on the settings page and by
// dragging panels around.
// ------------------------------------------------------------------------------------------------

/// Where the glowing frame goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameMode {
    /// Around every screen.
    #[default]
    All,
    /// Around the main screen only.
    Primary,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HudPrefs {
    pub frame: FrameMode,
    /// Where the user left each panel: its top-left corner as fractions of the whole desktop.
    pub panels: BTreeMap<String, (f32, f32)>,
    /// Bumped by "Reset panel positions", so an open HUD puts them back too.
    pub reset: u32,
    /// Turned off from the phone.
    pub off: bool,
}

static PREFS: LazyLock<Mutex<Option<HudPrefs>>> = LazyLock::new(Mutex::default);

fn prefs_path() -> Option<std::path::PathBuf> {
    crate::config::AgentConfig::data_dir().ok().map(|d| d.join("hud.json"))
}

pub fn prefs() -> HudPrefs {
    let mut p = lock(&PREFS);
    p.get_or_insert_with(|| {
        prefs_path().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    })
    .clone()
}

fn update_prefs(change: impl FnOnce(&mut HudPrefs)) {
    let mut next = prefs();
    change(&mut next);
    if let Some(path) = prefs_path()
        && let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&next).expect("serializes"))
    {
        tracing::warn!("couldn't save the HUD settings: {e}");
    }
    *lock(&PREFS) = Some(next);
}

/// Redraw an open HUD (after the settings changed).
fn redraw() {
    if let Some(payload) = current_payload() {
        send(WindowMsg::Draw(payload));
    }
}

pub fn set_frame(frame: FrameMode) {
    update_prefs(|p| p.frame = frame);
    redraw();
}

/// The page reports where the user dragged the panels.
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn save_panels(panels: BTreeMap<String, (f32, f32)>) {
    let panels = panels.into_iter().filter(|(k, (x, y))| k.len() < 20 && x.is_finite() && y.is_finite()).take(8).collect();
    update_prefs(|p| p.panels = panels);
}

pub fn reset_panels() {
    update_prefs(|p| {
        p.panels.clear();
        p.reset = p.reset.wrapping_add(1);
    });
    redraw();
}

/// The HUD switch on this workstation's settings page allows it.
static ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The HUD switch changed (or the agent started): show or take down the HUD.
pub fn set_allowed(on: bool) {
    if ALLOWED.swap(on, Ordering::AcqRel) == on && on == lock(&HUD).window_open {
        return;
    }
    if unavailable().is_some() {
        return;
    }
    let mut hud = lock(&HUD);
    hud.sync(None);
    ensure_watcher(hud);
}

fn content_path() -> Option<std::path::PathBuf> {
    crate::config::AgentConfig::data_dir().ok().map(|d| d.join("hud-state.json"))
}

/// The notepad, plan and whiteboard as they were before the agent restarted.
fn saved_content() -> HudState {
    let saved: Option<HudState> = content_path().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|s| serde_json::from_str(&s).ok());
    let saved = saved.unwrap_or_default();
    HudState { notepad: saved.notepad, plan: saved.plan, board: saved.board, ..HudState::default() }
}

fn save_content(s: &HudState) {
    let keep = HudState { notepad: s.notepad.clone(), plan: s.plan.clone(), board: s.board.clone(), ..HudState::default() };
    if let Some(path) = content_path()
        && let Err(e) = std::fs::write(&path, serde_json::to_string(&keep).expect("serializes"))
    {
        tracing::debug!("couldn't save the HUD's notes: {e}");
    }
}

/// The user closed a panel on the HUD: clear what's in it.
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn clear_panel(panel: &str) {
    let mut hud = lock(&HUD);
    match panel {
        "plan" => hud.state.plan.clear(),
        "notepad" => hud.state.notepad.clear(),
        "board" => hud.state.board.clear(),
        card => {
            let key = card.strip_prefix("card-").unwrap_or(card);
            hud.cards.retain(|c| c.key != key);
        }
    }
    save_content(&hud.state);
    hud.sync(None);
}

/// What's on the plan, notepad and whiteboard now (to put back later with `restore_content`).
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn content() -> HudState {
    let hud = lock(&HUD);
    HudState { notepad: hud.state.notepad.clone(), plan: hud.state.plan.clone(), board: hud.state.board.clone(), ..HudState::default() }
}

/// Put the plan, notepad and whiteboard back as `content` returned them (after the demo).
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn restore_content(saved: HudState) {
    let mut hud = lock(&HUD);
    hud.state.notepad = saved.notepad;
    hud.state.plan = saved.plan;
    hud.state.board = saved.board;
    save_content(&hud.state);
    hud.sync(None);
}

/// You wrote on the notepad (clicked into it, typed, clicked away). Claude reads it with the rest.
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn write_notepad(text: &str) {
    let text = text.replace("\r\n", "\n");
    let extra = text.chars().count().saturating_sub(wsm_protocol::hud::MAX_NOTEPAD);
    let mut hud = lock(&HUD);
    hud.state.notepad = text.chars().skip(extra).collect();
    save_content(&hud.state);
    hud.sync(None);
}

/// The notepad is being written on (or not): let the window take the keyboard meanwhile.
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn typing(on: bool) {
    send(WindowMsg::Typing(on));
}

/// Unix ms of the last injected (phone or Claude) mouse or keyboard input.
static INJECTED_MS: AtomicU64 = AtomicU64::new(0);

/// Called right before injected input plays: the HUD's panels must not catch it.
pub fn before_injected_input() {
    INJECTED_MS.store(now_ms(), Ordering::Release);
    #[cfg(all(windows, feature = "tray"))]
    crate::hud_window::click_through_now();
}

/// Was input injected within the last `ms` milliseconds?
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn injected_within(ms: u64) -> bool {
    now_ms().saturating_sub(INJECTED_MS.load(Ordering::Acquire)) < ms
}

/// Run a screen capture with the HUD left out of the picture (Claude's own screenshots).
pub fn without_hud<T>(capture: impl FnOnce() -> T) -> T {
    #[cfg(all(windows, feature = "tray"))]
    return crate::hud_window::without_hud(capture);
    #[cfg(not(all(windows, feature = "tray")))]
    capture()
}

/// One-off animation for the page, next to the state.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    Pointer { x: f32, y: f32, action: PointerAction, to: Option<(f32, f32)> },
    Activity { text: String },
}

#[derive(Serialize)]
struct MessageView<'a> {
    id: u32,
    title: &'a str,
    body: &'a str,
    from: &'a str,
    /// Seconds until it goes.
    left: f32,
}

#[derive(Serialize)]
struct CardView<'a> {
    key: &'a str,
    title: &'a str,
    text: &'a str,
    done: bool,
    goals: &'a [wsm_protocol::hud::PlanStep],
}

#[derive(Serialize)]
struct Payload<'a> {
    state: &'a HudState,
    cards: Vec<CardView<'a>>,
    /// Seconds left per marker id (absent = stays).
    fades: Vec<(u32, f32)>,
    messages: Vec<MessageView<'a>>,
    event: Option<Event>,
}

impl Inner {
    /// Drop faded markers and messages. True if anything went.
    fn drop_expired(&mut self) -> bool {
        let now = Instant::now();
        let gone: Vec<u32> = self.expires.iter().filter(|(_, at)| at.is_some_and(|t| t <= now)).map(|(id, _)| *id).collect();
        if !gone.is_empty() {
            self.state.marks.retain(|m| !gone.contains(&m.id));
            self.expires.retain(|(id, _)| !gone.contains(id));
        }
        let before = self.messages.len() + self.cards.len();
        self.messages.retain(|m| m.until > now);
        self.cards.retain(|c| c.until > now);
        !gone.is_empty() || self.messages.len() + self.cards.len() != before
    }

    fn payload(&self, event: Option<Event>) -> String {
        let now = Instant::now();
        let fades = self
            .expires
            .iter()
            .filter_map(|(id, at)| at.map(|t| (*id, t.saturating_duration_since(now).as_secs_f32())))
            .collect();
        let messages = self
            .messages
            .iter()
            .map(|m| MessageView { id: m.id, title: &m.title, body: &m.body, from: &m.from, left: m.until.saturating_duration_since(now).as_secs_f32() })
            .collect();
        let cards = if self.state.off {
            Vec::new()
        } else {
            self.cards.iter().map(|c| CardView { key: &c.key, title: &c.title, text: &c.text, done: c.done, goals: &c.goals }).collect()
        };
        serde_json::to_string(&Payload { state: &self.state, cards, fades, messages, event }).expect("serializes")
    }

    /// Does anything need the window right now?
    fn needs_window(&self) -> bool {
        self.state.visible || !self.messages.is_empty() || (!self.state.off && !self.cards.is_empty())
    }

    /// Show what should show (or hide the window). False if the window's loop is gone.
    fn sync(&mut self, event: Option<Event>) -> bool {
        self.state.off = prefs().off;
        self.state.visible = ALLOWED.load(Ordering::Acquire) && !self.state.off;
        self.state.working = self.active && self.state.visible;
        if self.needs_window() {
            self.window_open = true;
            self.hidden_since = None;
            send(WindowMsg::Draw(self.payload(event)))
        } else {
            self.hidden_since.get_or_insert_with(Instant::now);
            send(WindowMsg::Hide)
        }
    }

    fn apply(&mut self, op: HudOp) -> Option<Event> {
        let s = &mut self.state;
        match op {
            HudOp::Show { status } => {
                if !status.trim().is_empty() {
                    s.status = status.trim().to_string();
                }
            }
            HudOp::Hide | HudOp::Read | HudOp::SetEnabled { .. } | HudOp::Card { .. } => {}
            HudOp::Reset => {
                s.notepad.clear();
                s.plan.clear();
                s.board.clear();
                s.marks.clear();
                self.expires.clear();
            }
            HudOp::Notepad { mode, text } => match mode {
                NoteMode::Replace => s.notepad = text,
                NoteMode::Clear => s.notepad.clear(),
                NoteMode::Append => {
                    if !s.notepad.is_empty() && !s.notepad.ends_with('\n') {
                        s.notepad.push('\n');
                    }
                    s.notepad.push_str(&text);
                    // Keep the newest text when it overflows.
                    let extra = s.notepad.chars().count().saturating_sub(MAX_NOTEPAD);
                    if extra > 0 {
                        s.notepad = s.notepad.chars().skip(extra).collect();
                    }
                }
            },
            HudOp::Plan { steps } => s.plan = steps,
            HudOp::Board { clear, shapes } => {
                if clear {
                    s.board.clear();
                }
                s.board.extend(shapes);
                let extra = s.board.len().saturating_sub(MAX_SHAPES);
                s.board.drain(..extra);
            }
            HudOp::Mark { mut mark } => {
                mark.id = self.next_mark;
                self.next_mark += 1;
                let fade = (mark.seconds > 0).then(|| Instant::now() + Duration::from_secs(mark.seconds.into()));
                self.expires.push((mark.id, fade));
                s.marks.push(mark);
                // Oldest go first.
                while s.marks.len() > MAX_MARKS {
                    let old = s.marks.remove(0);
                    self.expires.retain(|(id, _)| *id != old.id);
                }
            }
            HudOp::ClearMarks { id } => {
                if id == 0 {
                    s.marks.clear();
                    self.expires.clear();
                } else {
                    s.marks.retain(|m| m.id != id);
                    self.expires.retain(|(i, _)| *i != id);
                }
            }
            HudOp::Pointer { x, y, action, to } => return Some(Event::Pointer { x, y, action, to }),
            HudOp::Activity { text } => return Some(Event::Activity { text }),
        }
        None
    }
}

/// Apply one request from the hub (already checked against the HUD switch; `SetEnabled` only
/// from the phone).
pub fn handle(op: HudOp, by: &str) -> Result<HudState, String> {
    op.validate()?;
    if let Some(why) = unavailable() {
        return Err(why.into());
    }
    let mut hud = lock(&HUD);
    hud.drop_expired();
    match op {
        HudOp::Read => {
            hud.state.off = prefs().off;
            return Ok(hud.state.clone());
        }
        HudOp::SetEnabled { on } => {
            update_prefs(|p| p.off = !on);
            let word = if on { "on" } else { "off" };
            tracing::info!(%by, "Claude's HUD turned {word}");
            activity::log(&format!("Claude's HUD turned {word} (requested by {by})"));
            // Turned back on mid-session: what Claude has been doing shows again.
            let delivered = hud.sync(None);
            ensure_watcher(hud);
            let state = lock(&HUD).state.clone();
            return if delivered { Ok(state) } else { Err("Claude's HUD window isn't running".into()) };
        }
        HudOp::Card { key, title, text, done, goals } => {
            let until = Instant::now() + if done { CARD_DONE } else { CARD_SILENT };
            let card = Card { key, title: title.trim().to_string(), text: text.trim().to_string(), done, goals, until };
            match hud.cards.iter_mut().find(|c| c.key == card.key) {
                Some(c) => *c = card,
                None => {
                    if hud.cards.len() >= 4 {
                        hud.cards.remove(0);
                    }
                    hud.cards.push(card);
                }
            }
            let delivered = hud.sync(None);
            ensure_watcher(hud);
            let state = lock(&HUD).state.clone();
            return if delivered { Ok(state) } else { Err("Claude's HUD window isn't running".into()) };
        }
        _ => {}
    }
    let hide = matches!(op, HudOp::Hide);
    let keep = matches!(op, HudOp::Notepad { .. } | HudOp::Plan { .. } | HudOp::Board { .. } | HudOp::Reset);
    let event = hud.apply(op);
    if keep {
        save_content(&hud.state);
    }
    hud.state.by = by.to_string();
    hud.state.updated_ms = now_ms();
    hud.last_request = Some(Instant::now());
    hud.active = !hide;

    if !hide && !prefs().off && hud.logged.as_ref().is_none_or(|(who, at)| who != by || at.elapsed() > IDLE_HIDE) {
        tracing::info!(%by, "Claude's HUD in use");
        activity::log(&format!("Claude's HUD shown on the screen (by {by})"));
    }
    hud.logged = Some((by.to_string(), Instant::now()));

    if !hud.sync(event) {
        return Err("Claude's HUD window isn't running".into());
    }
    ensure_watcher(hud);
    Ok(lock(&HUD).state.clone())
}

/// Show a message on the screen as a HUD card. Errors when the HUD can't show it (not
/// available here, or turned off), so the caller can use the system dialog instead.
pub fn message(title: &str, body: &str, by: &str) -> Result<(), String> {
    if let Some(why) = unavailable() {
        return Err(why.into());
    }
    if prefs().off {
        return Err("Claude's HUD is turned off".into());
    }
    let mut hud = lock(&HUD);
    hud.drop_expired();
    let id = hud.next_message;
    hud.next_message += 1;
    let until = Instant::now() + Duration::from_secs(message_secs(body));
    hud.messages.push(Message { id, title: title.trim().to_string(), body: body.trim().to_string(), from: by.to_string(), until });
    // A handful at most; the oldest go first.
    while hud.messages.len() > 4 {
        hud.messages.remove(0);
    }
    if !hud.sync(None) {
        hud.messages.retain(|m| m.id != id);
        return Err("Claude's HUD window isn't running".into());
    }
    ensure_watcher(hud);
    Ok(())
}

/// Someone clicked a message card away.
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn dismiss_message(id: u32) {
    let mut hud = lock(&HUD);
    let before = hud.messages.len();
    hud.messages.retain(|m| m.id != id);
    if hud.messages.len() != before {
        hud.sync(None);
    }
}

fn ensure_watcher(mut hud: std::sync::MutexGuard<'_, Inner>) {
    if !hud.watcher {
        hud.watcher = true;
        drop(hud);
        start_watcher();
    }
}

/// Hides an idle HUD, fades markers and messages, and closes a long-hidden window.
fn start_watcher() {
    let spawned = std::thread::Builder::new().name("wsm-hud".into()).spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let mut hud = lock(&HUD);
            let mut changed = hud.drop_expired();
            if hud.active && hud.last_request.is_none_or(|t| t.elapsed() > IDLE_HIDE) {
                tracing::info!("Claude's HUD back to its quiet look: no requests for a while");
                hud.active = false;
                changed = true;
            }
            if changed && hud.window_open {
                hud.sync(None);
            } else if !hud.needs_window() && hud.window_open && hud.hidden_since.is_some_and(|t| t.elapsed() > CLOSE_AFTER) {
                hud.window_open = false;
                send(WindowMsg::Close);
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("couldn't start the HUD watcher: {e}");
        lock(&HUD).watcher = false;
    }
}

/// The current picture, for a freshly opened window.
#[cfg_attr(not(all(windows, feature = "tray")), allow(dead_code))]
pub fn current_payload() -> Option<String> {
    let mut hud = lock(&HUD);
    hud.drop_expired();
    hud.needs_window().then(|| hud.payload(None))
}

#[cfg(test)]
mod tests {
    use wsm_protocol::hud::{HudColor, HudMark, MarkShape, PlanStep, StepStatus};

    use super::*;

    fn inner() -> Inner {
        Inner {
            state: HudState::default(),
            cards: vec![],
            active: false,
            messages: vec![],
            next_message: 1,
            expires: vec![],
            next_mark: 1,
            last_request: None,
            hidden_since: None,
            window_open: false,
            watcher: false,
            logged: None,
        }
    }

    #[test]
    fn notepad_and_plan() {
        let mut h = inner();
        h.apply(HudOp::Notepad { mode: NoteMode::Replace, text: "one".into() });
        h.apply(HudOp::Notepad { mode: NoteMode::Append, text: "two".into() });
        assert_eq!(h.state.notepad, "one\ntwo");
        h.apply(HudOp::Plan { steps: vec![PlanStep { text: "open".into(), status: StepStatus::Doing }] });
        assert_eq!(h.state.plan.len(), 1);
        h.apply(HudOp::Reset);
        assert!(h.state.notepad.is_empty() && h.state.plan.is_empty());
    }

    #[test]
    fn marks_get_ids_and_fade() {
        let mut h = inner();
        let mark = |seconds| HudMark { id: 0, shape: MarkShape::Ring, x: 0.5, y: 0.5, w: 0.0, h: 0.0, text: String::new(), color: HudColor::Cyan, seconds };
        h.apply(HudOp::Mark { mark: mark(0) });
        h.apply(HudOp::Mark { mark: mark(5) });
        assert_eq!(h.state.marks.iter().map(|m| m.id).collect::<Vec<_>>(), vec![1, 2]);
        h.expires[1].1 = Some(Instant::now() - Duration::from_secs(1));
        h.drop_expired();
        assert_eq!(h.state.marks.len(), 1);
        for _ in 0..MAX_MARKS + 3 {
            h.apply(HudOp::Mark { mark: mark(0) });
        }
        assert_eq!(h.state.marks.len(), MAX_MARKS);
        assert_eq!(h.expires.len(), MAX_MARKS);
        h.apply(HudOp::ClearMarks { id: 0 });
        assert!(h.state.marks.is_empty());
    }
}

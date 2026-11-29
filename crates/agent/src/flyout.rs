//! The small window the tray icon opens (Windows): which workstation this is, media controls,
//! and buttons that open the agent's other windows (settings, phone pairing) or Muse's window.
//! It opens by the tray like a system flyout (or where you last dragged it by its header) and
//! stays up while you use other windows, until you click the tray icon again, close it, press
//! Esc, or pick something that opens another window.
//!
//! Muse's window (`MuseBox`) opens beside it: begin a Muse session, or mail Muse a note it reads
//! first next session. It stays up too, until you close it.
//!
//! The Talk window (`TalkBox`) opens beside it as well: a voice chat with Claude, shown as a
//! floating Siri-like orb on a transparent window. It listens (`listen.rs`), the tray asks Claude
//! on the hub, and the reply is spoken in Claude's own voice (or the system's).

use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine;
use serde::Serialize;
use tao::dpi::{PhysicalPosition, PhysicalSize};
use tao::event::WindowEvent;
use tao::event_loop::EventLoopWindowTarget;
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Theme, Window, WindowBuilder, WindowId};
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};
use wry::{WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

/// The tray window's size in logical pixels.
const WIDTH: f64 = 300.0;
const HEIGHT: f64 = 404.0;
/// Muse's window.
const MUSE_SIZE: (f64, f64) = (340.0, 580.0);
/// The Talk window: a floating orb, with room for a caption and its controls under it.
const TALK_SIZE: (f64, f64) = (320.0, 430.0);
/// Between a window and the screen edge, or between the two windows (logical pixels).
const GAP: f64 = 10.0;

/// What the tray window shows.
#[derive(Serialize)]
pub struct Info {
    pub name: String,
    pub hub: bool,
    pub version: &'static str,
    /// Claude's HUD is allowed on this screen.
    pub hud: bool,
    /// Muse, on the hub when Claude is set up.
    pub muse: Option<MuseView>,
    /// Talking with Claude: on the hub, when Claude is set up.
    pub talk: bool,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq)]
pub struct MuseView {
    pub running: bool,
    /// The cut-off session the button picks up.
    pub unfinished: Option<u64>,
}

/// The tray window is up (its media readout keeps refreshing meanwhile).
static SHOWN: AtomicBool = AtomicBool::new(false);
/// Muse's window is up (its "thinking" state keeps refreshing meanwhile).
static MUSE_SHOWN: AtomicBool = AtomicBool::new(false);
/// The Talk window is up.
static TALK_SHOWN: AtomicBool = AtomicBool::new(false);

pub fn is_shown() -> bool {
    SHOWN.load(Ordering::Acquire)
}

pub fn muse_shown() -> bool {
    MUSE_SHOWN.load(Ordering::Acquire)
}

struct Open {
    window: Window,
    webview: WebView,
    _context: WebContext,
}

impl Open {
    /// Run `window.<page>.<call>(arg)` in the page.
    fn call(&self, page: &str, call: &str, arg: impl Serialize) {
        let arg = serde_json::to_string(&arg).expect("serializes");
        let _ = self.webview.evaluate_script(&format!("window.{page} && {page}.{call}({arg})"));
    }

    /// A line under the buttons (red when `bad`).
    fn note(&self, page: &str, text: &str, bad: bool) {
        let text = serde_json::to_string(text).expect("serializes");
        let _ = self.webview.evaluate_script(&format!("window.{page} && {page}.note({text}, {bad})"));
    }

    fn on_screen(&self) -> bool {
        // SAFETY: our own window.
        unsafe { !MonitorFromWindow(self.window.hwnd() as _, MONITOR_DEFAULTTONULL).is_null() }
    }

    fn present(&self) {
        // Drawing again (it stops while hidden).
        let _ = self.webview.set_visible(true);
        self.window.set_visible(true);
        self.window.set_focus();
        let _ = self.webview.focus();
        self.lift();
    }

    /// Above Claude's HUD, which comes to the top as it draws.
    fn lift(&self) {
        // SAFETY: our own window.
        unsafe { SetWindowPos(self.window.hwnd() as _, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
    }

    /// Where it is on the desktop (physical pixels): left, top, width, height.
    fn rect(&self) -> Option<(i32, i32, i32, i32)> {
        let at = self.window.outer_position().ok()?;
        let size = self.window.outer_size();
        Some((at.x, at.y, size.width as i32, size.height as i32))
    }
}

/// One of our small windows: built on first show, hidden (not destroyed) when closed.
#[derive(Default)]
struct Pane {
    open: Option<Open>,
    shown: bool,
}

impl Pane {
    fn shown(&self) -> Option<&Open> {
        self.open.as_ref().filter(|_| self.shown)
    }

    fn hide(&mut self, flag: &AtomicBool) {
        if let Some(o) = self.shown() {
            o.window.set_visible(false);
            // Hiding the window alone leaves the page drawing (its pulsing dots and music bars)
            // out of sight; this pauses it.
            let _ = o.webview.set_visible(false);
            self.shown = false;
            flag.store(false, Ordering::Release);
        }
    }

    /// Alt+F4 just hides it.
    fn window_event(&mut self, id: WindowId, event: &WindowEvent, flag: &AtomicBool) {
        let Some(o) = &self.open else { return };
        if o.window.id() != id {
            return;
        }
        match event {
            WindowEvent::CloseRequested => self.hide(flag),
            WindowEvent::Destroyed => {
                self.open = None;
                self.shown = false;
                flag.store(false, Ordering::Release);
            }
            _ => {}
        }
    }
}

#[derive(Default)]
pub struct Flyout {
    pane: Pane,
    /// You dragged it somewhere: it opens there from now on.
    dragged: bool,
}

impl Flyout {
    /// The tray icon was clicked at `at` (physical desktop pixels): show the tray window by it, or
    /// close it if it's up. `on_pick` gets what a button asks for ("settings", "pair", "muse"…).
    pub fn toggle<T: 'static>(
        &mut self,
        target: &EventLoopWindowTarget<T>,
        at: (f64, f64),
        info: &Info,
        on_pick: impl Fn(String) + 'static,
    ) {
        if self.pane.shown {
            return self.hide();
        }
        if self.pane.open.is_none() {
            match build(target, "Workstation Manager", page(include_str!("flyout.html")), false, on_pick) {
                Ok(o) => self.pane.open = Some(o),
                Err(e) => return tracing::warn!("couldn't open the tray window: {e:#}"),
            }
        }
        let o = self.pane.open.as_ref().expect("just opened");
        // Where you dragged it, unless that's no longer on any screen.
        if !(self.dragged && o.on_screen()) {
            place(target, &o.window, at);
        }
        o.call("flyout", "show", info);
        o.present();
        self.pane.shown = true;
        SHOWN.store(true, Ordering::Release);
    }

    /// You pressed on the header: move the window with the mouse.
    pub fn drag(&mut self) {
        if let Some(o) = self.pane.shown() {
            self.dragged = true;
            if let Err(e) = o.window.drag_window() {
                tracing::debug!("couldn't drag the tray window: {e}");
            }
        }
    }

    /// Back to its spot by the tray next time.
    pub fn home(&mut self) {
        self.dragged = false;
    }

    /// What's playing (a `MediaInfo`).
    pub fn media(&self, info: &wsm_protocol::MediaInfo) {
        if let Some(o) = &self.pane.open {
            o.call("flyout", "media", info);
        }
    }

    pub fn muse(&self, muse: Option<MuseView>) {
        if let Some(o) = &self.pane.open {
            o.call("flyout", "muse", muse);
        }
    }

    /// A line under the buttons (red when `bad`), gone after a few seconds.
    pub fn note(&self, text: &str, bad: bool) {
        if let Some(o) = &self.pane.open {
            o.note("flyout", text, bad);
        }
    }

    pub fn hide(&mut self) {
        self.pane.hide(&SHOWN);
    }

    /// Keep it above Claude's HUD, which comes to the top as it draws.
    pub fn lift(&self) {
        if let Some(o) = self.pane.shown() {
            o.lift();
        }
    }

    pub fn window_event(&mut self, id: WindowId, event: &WindowEvent) {
        self.pane.window_event(id, event, &SHOWN);
    }
}

/// Muse's window: begin a session, read what Muse wrote to you, or mail Muse a note.
#[derive(Default)]
pub struct MuseBox {
    pane: Pane,
}

impl MuseBox {
    /// Open it beside the tray window, or bring it forward if it's up. `on_pick` gets what it
    /// asks for ("start", "mail:<text>", "close", "drag").
    pub fn show<T: 'static>(
        &mut self,
        target: &EventLoopWindowTarget<T>,
        beside: &Flyout,
        muse: MuseView,
        on_pick: impl Fn(String) + 'static,
    ) {
        if self.pane.open.is_none() {
            let html = page(include_str!("muse_box.html")).replace("{{MAX_MAIL}}", &wsm_hub::MUSE_MAX_MAIL.to_string());
            match build(target, "Muse", html, false, on_pick) {
                Ok(o) => self.pane.open = Some(o),
                Err(e) => return tracing::warn!("couldn't open Muse's window: {e:#}"),
            }
        }
        let o = self.pane.open.as_ref().expect("just opened");
        // Already up and on a screen: leave it where it is (you may have moved it).
        if !(self.pane.shown && o.on_screen()) {
            place_beside(target, &o.window, beside.pane.shown().and_then(Open::rect), MUSE_SIZE);
        }
        o.call("museBox", "show", muse);
        o.present();
        self.pane.shown = true;
        MUSE_SHOWN.store(true, Ordering::Release);
    }

    pub fn drag(&self) {
        if let Some(o) = self.pane.shown()
            && let Err(e) = o.window.drag_window()
        {
            tracing::debug!("couldn't drag Muse's window: {e}");
        }
    }

    pub fn muse(&self, muse: Option<MuseView>) {
        if let Some(o) = &self.pane.open {
            o.call("museBox", "muse", muse);
        }
    }

    /// A line under the buttons (red when `bad`).
    pub fn note(&self, text: &str, bad: bool) {
        if let Some(o) = &self.pane.open {
            o.note("museBox", text, bad);
        }
    }

    /// What Muse has written to you, newest first.
    pub fn letters(&self, letters: &[wsm_hub::MuseMessage]) {
        if let Some(o) = &self.pane.open {
            o.call("museBox", "letters", letters);
        }
    }

    /// The mail went: clear the box.
    pub fn mailed(&self) {
        if let Some(o) = &self.pane.open {
            o.call("museBox", "mailed", ());
        }
    }

    pub fn hide(&mut self) {
        self.pane.hide(&MUSE_SHOWN);
    }

    pub fn lift(&self) {
        if let Some(o) = self.pane.shown() {
            o.lift();
        }
    }

    pub fn window_event(&mut self, id: WindowId, event: &WindowEvent) {
        self.pane.window_event(id, event, &MUSE_SHOWN);
    }
}

/// The Talk window: a voice chat with Claude.
#[derive(Default)]
pub struct TalkBox {
    pane: Pane,
}

impl TalkBox {
    /// Open it beside the tray window (it starts listening), or bring it forward if it's up.
    /// `on_pick` gets what the page asks for ("listen", "stop", "ask:{…}", "confirm:<id>",
    /// "cancel:<id>", "open:<settings page>", "voices:…", "close", "drag").
    pub fn show<T: 'static>(
        &mut self,
        target: &EventLoopWindowTarget<T>,
        beside: &Flyout,
        setup: serde_json::Value,
        on_pick: impl Fn(String) + 'static,
    ) {
        if self.pane.open.is_none() {
            match build(target, "Talk to Claude", page(include_str!("talk.html")), true, on_pick) {
                Ok(o) => self.pane.open = Some(o),
                Err(e) => return tracing::warn!("couldn't open the Talk window: {e:#}"),
            }
        }
        let o = self.pane.open.as_ref().expect("just opened");
        if !(self.pane.shown && o.on_screen()) {
            place_beside(target, &o.window, beside.pane.shown().and_then(Open::rect), TALK_SIZE);
        }
        o.call("talk", "show", setup);
        o.present();
        self.pane.shown = true;
        TALK_SHOWN.store(true, Ordering::Release);
    }

    pub fn drag(&self) {
        if let Some(o) = self.pane.shown()
            && let Err(e) = o.window.drag_window()
        {
            tracing::debug!("couldn't drag the Talk window: {e}");
        }
    }

    /// From the voice helper: what the microphone heard, and how Claude's voice is going.
    pub fn heard(&self, heard: &serde_json::Value) {
        if let Some(o) = self.pane.shown() {
            o.call("talk", "heard", heard);
        }
    }

    /// How Claude's answer is coming along, and the answer (a `wsm_hub::Progress` as JSON).
    pub fn progress(&self, progress: &serde_json::Value) {
        if let Some(o) = &self.pane.open {
            o.call("talk", "progress", progress);
        }
    }

    /// Stop listening and talking, and hide.
    pub fn hide(&mut self) {
        crate::listen::stop();
        crate::listen::hush();
        if let Some(o) = self.pane.shown() {
            o.call("talk", "away", ());
        }
        self.pane.hide(&TALK_SHOWN);
    }

    pub fn lift(&self) {
        if let Some(o) = self.pane.shown() {
            o.lift();
        }
    }

    pub fn window_event(&mut self, id: WindowId, event: &WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) && self.pane.open.as_ref().is_some_and(|o| o.window.id() == id) {
            return self.hide();
        }
        self.pane.window_event(id, event, &TALK_SHOWN);
    }
}

fn page(html: &str) -> String {
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    html.replace("{{ORBITRON}}", &b64(crate::settings::FONT_DISPLAY)).replace("{{MONO}}", &b64(crate::settings::FONT_MONO))
}

/// A small frameless window of ours with the page in it; the page posts what you pick to `on_pick`.
/// A `transparent` one has no panel, frame or shadow: only what the page draws shows.
fn build<T: 'static>(
    target: &EventLoopWindowTarget<T>,
    title: &str,
    html: String,
    transparent: bool,
    on_pick: impl Fn(String) + 'static,
) -> anyhow::Result<Open> {
    let window = WindowBuilder::new()
        .with_title(title)
        .with_theme(Some(Theme::Dark))
        .with_decorations(false)
        .with_undecorated_shadow(!transparent)
        .with_transparent(transparent)
        .with_resizable(false)
        .with_always_on_top(true)
        .with_skip_taskbar(true)
        .with_visible(false)
        .with_window_icon(crate::tray::window_icon())
        .build(target)?;
    if !transparent {
        crate::hud_window::dress(window.hwnd());
    }

    let dir = crate::config::AgentConfig::data_dir()?.join("flyout-webview");
    let mut context = WebContext::new(Some(dir));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_html(html)
        .with_transparent(transparent)
        .with_background_color(if transparent { (0, 0, 0, 0) } else { (4, 6, 12, 255) })
        .with_devtools(false)
        .with_hotkeys_zoom(false)
        .with_default_context_menus(false)
        .with_browser_accelerator_keys(false)
        // The page is ours and never goes anywhere else.
        .with_navigation_handler(|url| !(url.starts_with("http") || url.starts_with("file")))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |req| on_pick(req.body().clone()))
        .build(&window)?;
    Ok(Open { window, webview, _context: context })
}

/// The work area of the screen at `point` (physical pixels), and that screen's scale.
fn screen_at<T>(target: &EventLoopWindowTarget<T>, point: POINT) -> (Option<RECT>, f64) {
    let empty = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, rcMonitor: empty, rcWork: empty, dwFlags: 0 };
    // SAFETY: plain queries; `info` is sized as the call expects.
    let ok = unsafe { GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info) } != 0;
    let scale = target
        .available_monitors()
        .find(|m| {
            let (at, size) = (m.position(), m.size());
            point.x >= at.x && point.x < at.x + size.width as i32 && point.y >= at.y && point.y < at.y + size.height as i32
        })
        .or_else(|| target.primary_monitor())
        .map_or(1.0, |m| m.scale_factor());
    (ok.then_some(info.rcWork), scale)
}

fn clamp(v: i32, lo: i32, hi: i32) -> i32 {
    v.max(lo).min(hi.max(lo))
}

/// By the tray icon: above it on a bottom taskbar, below it on a top one, beside it on a side
/// one; always inside the screen's work area.
fn place<T>(target: &EventLoopWindowTarget<T>, window: &Window, (px, py): (f64, f64)) {
    let point = POINT { x: px as i32, y: py as i32 };
    let (work, scale) = screen_at(target, point);
    let (w, h) = ((WIDTH * scale) as i32, (HEIGHT * scale) as i32);
    let gap = (GAP * scale) as i32;
    window.set_inner_size(PhysicalSize::new(w as u32, h as u32));
    let work = work.unwrap_or(RECT { left: point.x - w, top: point.y - h, right: point.x + w, bottom: point.y + h });
    let x = clamp(point.x - w / 2, work.left + gap, work.right - w - gap);
    let y = clamp(point.y - h - gap, work.top + gap, work.bottom - h - gap);
    window.set_outer_position(PhysicalPosition::new(x, y));
}

/// Beside the tray window with their bottoms lined up: to its left, or its right if there's no
/// room. Centered on the primary screen if the tray window isn't up. `size` is logical pixels.
fn place_beside<T>(
    target: &EventLoopWindowTarget<T>,
    window: &Window,
    beside: Option<(i32, i32, i32, i32)>,
    (width, height): (f64, f64),
) {
    let anchor = match beside {
        Some((x, y, w, h)) => POINT { x: x + w / 2, y: y + h / 2 },
        None => target.primary_monitor().map_or(POINT { x: 400, y: 400 }, |m| {
            let (at, size) = (m.position(), m.size());
            POINT { x: at.x + size.width as i32 / 2, y: at.y + size.height as i32 / 2 }
        }),
    };
    let (work, scale) = screen_at(target, anchor);
    let (w, h) = ((width * scale) as i32, (height * scale) as i32);
    let gap = (GAP * scale) as i32;
    window.set_inner_size(PhysicalSize::new(w as u32, h as u32));
    let work = work.unwrap_or(RECT { left: anchor.x - 2 * w, top: anchor.y - 2 * h, right: anchor.x + 2 * w, bottom: anchor.y + 2 * h });
    let (x, y) = match beside {
        Some((fx, fy, fw, fh)) => {
            let left = fx - w - gap;
            (if left >= work.left + gap { left } else { fx + fw + gap }, fy + fh - h)
        }
        None => (anchor.x - w / 2, anchor.y - h / 2),
    };
    let x = clamp(x, work.left + gap, work.right - w - gap);
    let y = clamp(y, work.top + gap, work.bottom - h - gap);
    window.set_outer_position(PhysicalPosition::new(x, y));
}

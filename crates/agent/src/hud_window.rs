//! The window that shows Claude's HUD (Windows): one borderless, see-through web view over the
//! whole desktop (every monitor), always on top. It never takes focus, and clicks go through to
//! the apps underneath, except on the HUD's panels while *you* point at them: then you can drag
//! them around. Injected input (Claude's or a phone's) always goes through.
//! It lives on the tray's event loop; `hud` hands it what to draw. The settings window opens
//! on the same loop, dressed to match, and floats above the HUD while you use it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use serde::Deserialize;
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::WindowEvent;
use tao::event_loop::EventLoopWindowTarget;
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Theme, Window, WindowBuilder, WindowId};
use windows_sys::Win32::Foundation::{LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, IsIconic, SW_SHOWNOACTIVATE, GetSystemMetrics, GetWindowLongPtrW, HWND_NOTOPMOST,
    HWND_TOPMOST, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetForegroundWindow, SetWindowPos, SetWindowTextW, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WS_EX_NOACTIVATE,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use wry::{WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

use crate::hud::WindowMsg;

/// The HUD window while it's showing (0 when hidden or closed).
static SHOWN: AtomicIsize = AtomicIsize::new(0);
/// The settings window while it's open (0 when closed).
static SETTINGS: AtomicIsize = AtomicIsize::new(0);
/// One screenshot at a time toggles the window's capture setting.
static CAPTURE: Mutex<()> = Mutex::new(());
/// Panels on screen, in physical desktop pixels, and whether one is being dragged.
static PANELS: Mutex<(Vec<RECT>, bool)> = Mutex::new((Vec::new(), false));
/// The window takes clicks right now (the user is pointing at a panel).
static GRABBABLE: AtomicBool = AtomicBool::new(false);
/// After injected input, panels stay click-through this long.
const INJECTED_QUIET_MS: u64 = 1500;

/// Run `capture` with the HUD left out of the picture (Claude's own screenshots). The settings
/// window is left out too: Claude never sees pairing codes or its own permission switches.
pub fn without_hud<T>(capture: impl FnOnce() -> T) -> T {
    let _one = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    let windows: Vec<isize> = [SHOWN.load(Ordering::Acquire), SETTINGS.load(Ordering::Acquire)]
        .into_iter()
        .filter(|&h| h != 0)
        .collect();
    // SAFETY: our own windows' handles; a stale one just makes the call fail.
    let hidden: Vec<isize> = windows
        .into_iter()
        .filter(|&h| unsafe { SetWindowDisplayAffinity(h as _, WDA_EXCLUDEFROMCAPTURE) } != 0)
        .collect();
    if hidden.is_empty() {
        return capture();
    }
    // Let the compositor draw a frame without them.
    std::thread::sleep(Duration::from_millis(70));
    let out = capture();
    for h in hidden {
        // SAFETY: as above.
        unsafe { SetWindowDisplayAffinity(h as _, WDA_NONE) };
    }
    out
}

/// Let clicks through the whole window (or not).
fn set_click_through(hwnd: isize, through: bool) {
    GRABBABLE.store(!through, Ordering::Release);
    // SAFETY: our own window; changing its extended style from another thread is fine.
    unsafe {
        let style = GetWindowLongPtrW(hwnd as _, GWL_EXSTYLE);
        let next = if through { style | WS_EX_TRANSPARENT as isize } else { style & !(WS_EX_TRANSPARENT as isize) };
        if next != style {
            SetWindowLongPtrW(hwnd as _, GWL_EXSTYLE, next);
        }
    }
}

/// Injected input is about to play: make sure it can't land on a panel.
pub fn click_through_now() {
    let hwnd = SHOWN.load(Ordering::Acquire);
    if hwnd != 0 && GRABBABLE.load(Ordering::Acquire) {
        set_click_through(hwnd, true);
    }
}

/// Watch the pointer while the HUD shows: over a panel (and not just moved by Claude or a
/// phone), the window takes clicks so the panel can be dragged; anywhere else, it doesn't.
fn watch_pointer() {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("wsm-hud-pointer".into()).spawn(|| {
        loop {
            std::thread::sleep(Duration::from_millis(25));
            let hwnd = SHOWN.load(Ordering::Acquire);
            if hwnd == 0 {
                GRABBABLE.store(false, Ordering::Release);
                continue;
            }
            let mut p = POINT { x: 0, y: 0 };
            // SAFETY: writes one POINT.
            if unsafe { GetCursorPos(&mut p) } == 0 {
                continue;
            }
            let want = {
                let (rects, dragging) = &*PANELS.lock().unwrap_or_else(|e| e.into_inner());
                let over = rects.iter().any(|r| p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom);
                *dragging || (over && !crate::hud::injected_within(INJECTED_QUIET_MS))
            };
            if want != GRABBABLE.load(Ordering::Acquire) {
                set_click_through(hwnd, !want);
            }
        }
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

/// The whole desktop (every monitor) in physical pixels: x, y, width, height.
fn desktop() -> (i32, i32, i32, i32) {
    // SAFETY: plain metric queries.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

/// Every monitor, in physical desktop pixels.
fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn each(_: HMONITOR, _: HDC, rect: *mut RECT, data: LPARAM) -> i32 {
        // SAFETY: `data` is the Vec passed below, alive for the whole call; `rect` is valid.
        unsafe {
            let list = &mut *(data as *mut Vec<RECT>);
            list.push(*rect);
        }
        1
    }
    let mut list: Vec<RECT> = Vec::new();
    // SAFETY: the callback only runs during this call.
    unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &mut list as *mut _ as LPARAM) };
    list
}

/// Where the screens are and how to dress the HUD, for the page. Positions are fractions of the
/// whole desktop.
fn layout() -> String {
    let (x, y, w, h) = desktop();
    let frac = |r: &RECT| {
        let fx = |v: i32| f64::from(v - x) / f64::from(w);
        let fy = |v: i32| f64::from(v - y) / f64::from(h);
        serde_json::json!({ "x": fx(r.left), "y": fy(r.top), "w": fx(r.right) - fx(r.left), "h": fy(r.bottom) - fy(r.top) })
    };
    let screens = monitors();
    // The primary monitor's top-left is always (0, 0).
    let primary = screens.iter().find(|r| r.left == 0 && r.top == 0).or(screens.first()).map(frac);
    let prefs = crate::hud::prefs();
    serde_json::json!({
        "primary": primary,
        "screens": screens.iter().map(frac).collect::<Vec<_>>(),
        "frame": prefs.frame,
        "panels": prefs.panels,
        "reset": prefs.reset,
    })
    .to_string()
}

fn page() -> String {
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    include_str!("hud.html")
        .replace("{{ORBITRON}}", &b64(crate::settings::FONT_DISPLAY))
        .replace("{{MONO}}", &b64(crate::settings::FONT_MONO))
}

/// What the page tells us.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum FromPage {
    Ready,
    /// The panels' boxes in CSS pixels of the page, and the page's pixel ratio.
    Rects { rects: Vec<[f64; 4]>, dpr: f64, dragging: bool },
    /// The user moved panels: their top-left corners as fractions of the desktop.
    Moved { panels: BTreeMap<String, (f32, f32)> },
    /// The user clicked a message card away.
    Dismiss { id: u32 },
    /// The user closed a panel (clearing it).
    Clear { panel: String },
    /// The user clicked into the notepad to write (true), or finished (false).
    Edit { on: bool },
    /// What the user wrote on the notepad.
    Note { text: String },
}

fn from_page(body: &str, on_ready: &dyn Fn()) {
    match serde_json::from_str::<FromPage>(body) {
        Ok(FromPage::Ready) => on_ready(),
        Ok(FromPage::Rects { rects, dpr, dragging }) => {
            let (x, y, _, _) = desktop();
            let dpr = if dpr.is_finite() && dpr > 0.1 { dpr } else { 1.0 };
            let rects = rects
                .iter()
                .take(16)
                .map(|[l, t, w, h]| RECT {
                    left: x + (l * dpr) as i32,
                    top: y + (t * dpr) as i32,
                    right: x + ((l + w) * dpr) as i32,
                    bottom: y + ((t + h) * dpr) as i32,
                })
                .collect();
            *PANELS.lock().unwrap_or_else(|e| e.into_inner()) = (rects, dragging);
        }
        Ok(FromPage::Moved { panels }) => crate::hud::save_panels(panels),
        Ok(FromPage::Dismiss { id }) => crate::hud::dismiss_message(id),
        Ok(FromPage::Clear { panel }) => crate::hud::clear_panel(&panel),
        Ok(FromPage::Edit { on }) => crate::hud::typing(on),
        Ok(FromPage::Note { text }) => crate::hud::write_notepad(&text),
        Err(e) => tracing::debug!("odd message from the HUD page: {e}"),
    }
}

struct Open {
    window: Window,
    webview: WebView,
    _context: WebContext,
    ready: bool,
    /// The latest picture, drawn once the page has loaded.
    pending: Option<String>,
}

/// Claude's HUD window, created when first needed, and the settings window that opens on it.
#[derive(Default)]
pub struct Overlay {
    open: Option<Open>,
    settings: Option<SettingsWindow>,
    /// The window you were in before clicking into the notepad (0 = none), to go back to.
    typed_from: isize,
}

impl Overlay {
    /// Handle a message from `hud` on the event loop's thread. `on_ready` is called (from the
    /// page) once a new window has loaded.
    pub fn handle<T: 'static>(
        &mut self,
        target: &EventLoopWindowTarget<T>,
        msg: WindowMsg,
        on_ready: impl Fn() + 'static,
    ) {
        match msg {
            WindowMsg::Draw(payload) => {
                if self.open.is_none() {
                    match open(target, on_ready) {
                        Ok(o) => self.open = Some(o),
                        Err(e) => return tracing::warn!("couldn't open Claude's HUD: {e:#}"),
                    }
                }
                let o = self.open.as_mut().expect("just opened");
                show(&o.window);
                // Coming to the top mustn't cover the settings window you're using.
                if let Some(s) = &self.settings
                    && in_front(s.window.hwnd())
                {
                    lift(s.window.hwnd());
                }
                if o.ready {
                    draw(o, &payload);
                } else {
                    o.pending = Some(payload);
                }
            }
            WindowMsg::Hide => {
                if let Some(o) = &self.open {
                    SHOWN.store(0, Ordering::Release);
                    PANELS.lock().unwrap_or_else(|e| e.into_inner()).0.clear();
                    let hwnd = o.window.hwnd();
                    set_click_through(hwnd, true);
                    let _ = o.webview.evaluate_script("window.hud && hud.hide()");
                    // Let the page fade out first.
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(400));
                        if SHOWN.load(Ordering::Acquire) == 0 {
                            // SAFETY: our own window; ShowWindow is fine from another thread.
                            unsafe { ShowWindow(hwnd as _, SW_HIDE) };
                        }
                    });
                }
            }
            WindowMsg::Close => {
                SHOWN.store(0, Ordering::Release);
                if self.open.take().is_some() {
                    tracing::info!("closed Claude's HUD window");
                }
            }
            WindowMsg::Typing(on) => {
                let Some(o) = &self.open else { return };
                let hwnd = o.window.hwnd();
                // SAFETY: our own window, and handles the system gives us.
                unsafe {
                    let style = GetWindowLongPtrW(hwnd as _, GWL_EXSTYLE);
                    let no_activate = WS_EX_NOACTIVATE as isize;
                    if on {
                        let fg = GetForegroundWindow() as isize;
                        self.typed_from = if fg == hwnd { self.typed_from } else { fg };
                        SetWindowLongPtrW(hwnd as _, GWL_EXSTYLE, style & !no_activate);
                        SetForegroundWindow(hwnd as _);
                    } else {
                        SetWindowLongPtrW(hwnd as _, GWL_EXSTYLE, style | no_activate);
                        // Finished with Esc (still in front): back to where you were.
                        if GetForegroundWindow() as isize == hwnd && self.typed_from != 0 {
                            SetForegroundWindow(self.typed_from as _);
                        }
                        self.typed_from = 0;
                    }
                }
                if on {
                    o.window.set_focus();
                    let _ = o.webview.focus();
                    let _ = o.webview.evaluate_script("window.hud && hud.focusNote()");
                }
            }
            WindowMsg::Settings(url) => match &mut self.settings {
                Some(s) => s.go(&url),
                None => match SettingsWindow::open(target, &url) {
                    Ok(s) => self.settings = Some(s),
                    Err(e) => {
                        tracing::warn!("couldn't open the settings window ({e:#}); using the browser");
                        if let Err(e) = open::that_detached(&url) {
                            tracing::warn!("couldn't open the browser ({e}); open {url} yourself");
                        }
                    }
                },
            },
        }
    }

    /// Something happened to one of the windows (the settings window's title bar, mostly).
    pub fn window_event(&mut self, id: WindowId, event: &WindowEvent) {
        let Some(s) = &mut self.settings else { return };
        if s.window.id() != id {
            return;
        }
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => {
                SETTINGS.store(0, Ordering::Release);
                self.settings = None;
            }
            _ => {}
        }
    }

    /// The page finished loading: draw what's waiting.
    pub fn ready(&mut self) {
        if let Some(o) = &mut self.open {
            o.ready = true;
            let payload = o.pending.take().or_else(crate::hud::current_payload);
            if let Some(p) = payload {
                draw(o, &p);
            }
        }
    }
}

fn draw(o: &Open, payload: &str) {
    let js = format!("window.hud && hud.update({payload}, {})", layout());
    if let Err(e) = o.webview.evaluate_script(&js) {
        tracing::warn!("couldn't draw Claude's HUD: {e}");
    }
}

/// Cover the whole desktop and come to the top, without taking focus.
fn show(window: &Window) {
    let (x, y, w, h) = desktop();
    let hwnd = window.hwnd();
    // SAFETY: our own window.
    unsafe {
        // Something minimized it (screen-control tools do): back to covering the desktop.
        if IsIconic(hwnd as _) != 0 {
            ShowWindow(hwnd as _, SW_SHOWNOACTIVATE);
        }
        SetWindowPos(hwnd as _, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
    SHOWN.store(hwnd, Ordering::Release);
    watch_pointer();
}

fn open<T: 'static>(target: &EventLoopWindowTarget<T>, on_ready: impl Fn() + 'static) -> anyhow::Result<Open> {
    let (x, y, w, h) = desktop();
    let window = WindowBuilder::new()
        .with_title("Claude's HUD")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_visible(false)
        .with_focused(false)
        .with_focusable(false)
        .with_skip_taskbar(true)
        .with_undecorated_shadow(false)
        .with_position(PhysicalPosition::new(x, y))
        .with_inner_size(PhysicalSize::new(w as u32, h as u32))
        .build(target)?;
    window.set_ignore_cursor_events(true)?;

    let dir = crate::config::AgentConfig::data_dir()?.join("hud-webview");
    let mut context = WebContext::new(Some(dir));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_transparent(true)
        .with_html(page())
        .with_focused(false)
        .with_devtools(false)
        .with_hotkeys_zoom(false)
        .with_clipboard(false)
        .with_default_context_menus(false)
        .with_browser_accelerator_keys(false)
        // The page is ours and never goes anywhere else.
        .with_navigation_handler(|url| !(url.starts_with("http") || url.starts_with("file")))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |req| from_page(req.body(), &on_ready))
        .build(&window)?;
    tracing::info!("opened Claude's HUD window");
    Ok(Open { window, webview, _context: context, ready: false, pending: None })
}

/// The settings page in a window of its own, dressed like the HUD (dark caption, neon edge).
/// While you're using it, it floats above the HUD's panels; switch to another app and it steps
/// back like any window.
struct SettingsWindow {
    window: Window,
    webview: WebView,
    _context: WebContext,
    /// The link it last loaded.
    url: String,
}

/// Is this window the one in front (the one you're using)? Keyboard focus can't say: it sits
/// in the web view inside the window.
fn in_front(hwnd: isize) -> bool {
    // SAFETY: no arguments.
    unsafe { GetForegroundWindow() as isize == hwnd }
}

/// Above everything, the HUD included.
fn lift(hwnd: isize) {
    // SAFETY: our own window.
    unsafe { SetWindowPos(hwnd as _, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
}

/// Back among ordinary windows, just under the one you switched to.
fn settle(hwnd: isize) {
    // SAFETY: our own window, and a handle the system just gave us.
    unsafe {
        let fg = GetForegroundWindow();
        let fg_on_top = !fg.is_null() && GetWindowLongPtrW(fg, GWL_EXSTYLE) & WS_EX_TOPMOST as isize != 0;
        // Going below an ordinary window drops "always on top" without jumping above it.
        let after = if fg.is_null() || fg as isize == hwnd || fg_on_top { HWND_NOTOPMOST } else { fg };
        SetWindowPos(hwnd as _, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// While the settings window is open: above the HUD when you're in it, an ordinary window when
/// you're not. Stops once it closes.
fn follow_foreground(hwnd: isize) {
    let _ = std::thread::Builder::new().name("wsm-settings-front".into()).spawn(move || {
        let mut front = None;
        while SETTINGS.load(Ordering::Acquire) == hwnd {
            let now = in_front(hwnd);
            if front != Some(now) {
                if now { lift(hwnd) } else { settle(hwnd) }
                front = Some(now);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    });
}

/// A page of the settings server (anything else opens in the browser).
fn is_settings_page(url: &str) -> bool {
    let port = crate::settings::SETTINGS_PORT;
    url.starts_with(&format!("http://127.0.0.1:{port}/")) || url.starts_with(&format!("http://localhost:{port}/"))
}

/// A link out of the settings page (the phone app, claude.com): your browser takes it.
fn open_outside(url: &str) {
    if (url.starts_with("https://") || url.starts_with("http://"))
        && let Err(e) = open::that_detached(url)
    {
        tracing::warn!("couldn't open {url} in the browser: {e}");
    }
}

impl SettingsWindow {
    fn open<T: 'static>(target: &EventLoopWindowTarget<T>, url: &str) -> anyhow::Result<Self> {
        let (w, mut h) = (780.0_f64, 920.0_f64);
        let mut builder = WindowBuilder::new()
            .with_title("Workstation settings")
            .with_theme(Some(Theme::Dark))
            .with_min_inner_size(LogicalSize::new(420.0, 360.0))
            .with_window_icon(crate::tray::window_icon())
            .with_visible(false);
        // Centered on the primary screen, and never taller than it.
        if let Some(m) = target.primary_monitor() {
            let scale = m.scale_factor();
            let (size, at) = (m.size(), m.position());
            h = h.min(f64::from(size.height) / scale - 100.0).max(360.0);
            let x = at.x + ((f64::from(size.width) - w * scale) / 2.0) as i32;
            let y = at.y + ((f64::from(size.height) - h * scale) / 2.0 - 20.0 * scale).max(0.0) as i32;
            builder = builder.with_position(PhysicalPosition::new(x, y));
        }
        let window = builder.with_inner_size(LogicalSize::new(w, h)).build(target)?;
        let hwnd = window.hwnd();
        dress(hwnd);

        let dir = crate::config::AgentConfig::data_dir()?.join("settings-webview");
        let mut context = WebContext::new(Some(dir));
        let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_url(url)
            .with_background_color((4, 6, 12, 255))
            .with_devtools(false)
            .with_navigation_handler(|to| {
                if is_settings_page(&to) {
                    return true;
                }
                open_outside(&to);
                false
            })
            .with_new_window_req_handler(|to, _| {
                open_outside(&to);
                wry::NewWindowResponse::Deny
            })
            // The page names itself after the workstation; so does the window.
            .with_document_title_changed_handler(move |title| set_title(hwnd, &title))
            .build(&window)?;

        window.set_visible(true);
        window.set_focus();
        SETTINGS.store(hwnd, Ordering::Release);
        let s = SettingsWindow { window, webview, _context: context, url: url.to_string() };
        lift(hwnd);
        follow_foreground(hwnd);
        tracing::info!("opened the settings window");
        Ok(s)
    }

    /// Bring it back up; a different link (phone pairing) reloads the page with it.
    fn go(&mut self, url: &str) {
        if url != self.url {
            let to = serde_json::to_string(url).expect("a string serializes");
            // Only the #fragment differs, which alone wouldn't reload the page.
            if let Err(e) = self.webview.evaluate_script(&format!("location.replace({to}); location.reload()")) {
                tracing::warn!("couldn't reload the settings window: {e}");
            }
            self.url = url.to_string();
        }
        self.window.set_minimized(false);
        self.window.set_visible(true);
        self.window.set_focus();
        lift(self.window.hwnd());
    }
}

/// Dark caption, light title, neon cyan edge (Windows 11; older Windows keeps its own frame).
pub(crate) fn dress(hwnd: isize) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
    };
    let rgb = |r: u32, g: u32, b: u32| r | (g << 8) | (b << 16);
    let set = |attribute: DWMWINDOWATTRIBUTE, value: u32| {
        // SAFETY: our own window; the value is a 4-byte BOOL or COLORREF, as these attributes take.
        unsafe { DwmSetWindowAttribute(hwnd as _, attribute as u32, &value as *const u32 as _, 4) };
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
    set(DWMWA_CAPTION_COLOR, rgb(0x04, 0x06, 0x0c));
    set(DWMWA_TEXT_COLOR, rgb(0xe4, 0xf4, 0xff));
    set(DWMWA_BORDER_COLOR, rgb(0x38, 0xe8, 0xff));
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND as u32);
}

fn set_title(hwnd: isize, title: &str) {
    let title = if title.trim().is_empty() { "Workstation settings" } else { title };
    let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    // SAFETY: our own window; `wide` is NUL-terminated and outlives the call.
    unsafe { SetWindowTextW(hwnd as _, wide.as_ptr()) };
}

/// A scripted session through `hud::handle`, the way Claude would drive it. Blocking.
/// `hold` keeps it up (to try dragging the panels) before it hides. Afterwards the plan, notepad
/// and whiteboard go back to what they were, and its Muse card comes down: none of it is real.
/// One at a time (pressing Preview again while it plays does nothing).
pub fn demo_script(by: &str, capture_check: Option<&std::path::Path>, hold: Duration) {
    static PLAYING: AtomicBool = AtomicBool::new(false);
    if PLAYING.swap(true, Ordering::AcqRel) {
        tracing::info!("HUD demo already playing");
        return;
    }
    let before = crate::hud::content();
    play_demo(by, capture_check, hold);
    crate::hud::restore_content(before);
    crate::hud::clear_panel(&format!("card-{DEMO_CARD}"));
    PLAYING.store(false, Ordering::Release);
}

/// The demo's Muse card: its own key, so it never stands in for (or takes down) the real one.
const DEMO_CARD: &str = "demo-muse";

fn play_demo(by: &str, capture_check: Option<&std::path::Path>, hold: Duration) {
    use wsm_protocol::hud::*;
    let run = |op: HudOp| {
        if let Err(e) = crate::hud::handle(op, by) {
            tracing::warn!("HUD demo: {e}");
        }
    };
    let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
    let step = |text: &str, status| PlanStep { text: text.into(), status };
    let plan = |s: [StepStatus; 4]| HudOp::Plan {
        steps: vec![
            step("Find the Settings app", s[0]),
            step("Open Display settings", s[1]),
            step("Turn on Night light", s[2]),
            step("Check it took effect", s[3]),
        ],
    };
    let p = |x, y| BoardPoint { x, y };
    let pointer = |x, y, action, to| HudOp::Pointer { x, y, action, to };
    let activity = |t: &str| HudOp::Activity { text: t.into() };
    let mark = |shape, x, y, w, h, text: &str, color, seconds| HudOp::Mark { mark: HudMark { id: 0, shape, x, y, w, h, text: text.into(), color, seconds } };
    use StepStatus::*;

    run(HudOp::Show { status: "Demo: getting my bearings".into() });
    run(plan([Doing, Todo, Todo, Todo]));
    wait(1500);
    run(HudOp::Notepad { mode: NoteMode::Replace, text: "# Task\nTurn on Night light\n- Settings lives in Start\n- Night light: System → Display".into() });
    run(pointer(0.5, 0.97, PointerAction::Move, None));
    wait(1200);
    run(mark(MarkShape::Ring, 0.5, 0.97, 0.0, 0.0, "Start button", HudColor::Cyan, 6));
    run(pointer(0.5, 0.97, PointerAction::Click, None));
    run(HudOp::Show { status: "Clicking Start".into() });
    wait(900);
    run(activity("Typing 8 characters"));
    wait(700);
    run(activity("Pressing Enter"));
    wait(900);
    run(plan([Done, Doing, Todo, Todo]));
    run(HudOp::Board {
        clear: true,
        shapes: vec![
            BoardShape::Rect { at: p(40.0, 230.0), w: 220.0, h: 120.0, label: "Start".into(), color: HudColor::Cyan },
            BoardShape::Arrow { from: p(270.0, 290.0), to: p(380.0, 290.0), color: HudColor::Violet },
            BoardShape::Rect { at: p(390.0, 230.0), w: 220.0, h: 120.0, label: "Settings".into(), color: HudColor::Cyan },
            BoardShape::Arrow { from: p(620.0, 290.0), to: p(730.0, 290.0), color: HudColor::Violet },
            BoardShape::Ellipse { at: p(860.0, 290.0), w: 230.0, h: 140.0, label: "Display".into(), color: HudColor::Green },
            BoardShape::Text { at: p(40.0, 60.0), text: "Route to Night light".into(), size: 40.0, color: HudColor::White },
            BoardShape::Path { points: vec![p(420.0, 420.0), p(470.0, 470.0), p(530.0, 440.0), p(600.0, 500.0)], color: HudColor::Amber },
        ],
    });
    wait(1500);
    {
        use wsm_protocol::hud::{PlanStep, StepStatus};
        let goal = |text: &str, status| PlanStep { text: text.into(), status };
        run(HudOp::Card {
            key: DEMO_CARD.into(),
            title: "Muse".into(),
            text: "The poster generator works; now I'm tuning the palette so the gradients read as dusk instead of mud.".into(),
            done: false,
            goals: vec![
                goal("Read the inbox and last session's notes", StepStatus::Done),
                goal("Build a generative poster in sandbox/poster", StepStatus::Doing),
                goal("Write the journal entry", StepStatus::Todo),
            ],
        });
    }
    if let Err(e) = crate::hud::message("Dinner's ready", "Come downstairs when you get a chance. Pasta tonight!", "iPhone") {
        tracing::warn!("HUD demo message: {e}");
    }
    run(mark(MarkShape::Box, 0.3, 0.3, 0.25, 0.18, "Search results", HudColor::Violet, 8));
    run(pointer(0.34, 0.36, PointerAction::DoubleClick, None));
    run(HudOp::Show { status: "Opening Settings".into() });
    wait(1200);
    run(activity("Opening an app"));
    wait(800);
    run(mark(MarkShape::Arrow, 0.62, 0.55, 0.0, 0.0, "Night light toggle", HudColor::Amber, 8));
    run(pointer(0.62, 0.55, PointerAction::Scroll, Some((0.62, 1.0))));
    run(HudOp::Notepad { mode: NoteMode::Append, text: "[x] Settings open\n[ ] Toggle Night light".into() });
    wait(2000);
    run(pointer(0.40, 0.70, PointerAction::Drag, Some((0.55, 0.62))));
    run(HudOp::Show { status: "Dragging the strength slider".into() });
    run(plan([Done, Done, Doing, Todo]));
    wait(1800);
    if let Some(dir) = capture_check {
        let save = |name: &str, img: Result<wsm_protocol::CapturedImage, String>| match img {
            Ok(img) => {
                let bytes = base64::engine::general_purpose::STANDARD.decode(img.jpeg_base64).unwrap_or_default();
                let path = dir.join(name);
                match std::fs::write(&path, bytes) {
                    Ok(()) => println!("saved {}", path.display()),
                    Err(e) => eprintln!("couldn't save {}: {e}", path.display()),
                }
            }
            Err(e) => eprintln!("capture failed: {e}"),
        };
        save("with-hud.jpg", crate::capture::screen(3840));
        save("without-hud.jpg", without_hud(|| crate::capture::screen(3840)));
    }
    run(mark(MarkShape::Label, 0.5, 0.5, 0.0, 0.0, "Night light is on ✓", HudColor::Green, 5));
    run(plan([Done, Done, Done, Done]));
    run(HudOp::Show { status: "Done. Try dragging and flicking the panels".into() });
    wait(2500);
    // Finished: back to the quiet look; the notes stay.
    run(HudOp::Hide);
    if let Some(dir) = capture_check {
        wait(1200);
        if let Ok(img) = crate::capture::screen(3840) {
            let bytes = base64::engine::general_purpose::STANDARD.decode(img.jpeg_base64).unwrap_or_default();
            let _ = std::fs::write(dir.join("quiet.jpg"), bytes);
        }
    }
    // Keep it up (Show again now and then, so the idle timer doesn't hide it).
    let until = std::time::Instant::now() + hold.max(Duration::from_secs(4));
    while std::time::Instant::now() < until {
        wait(1000);
        if hold > Duration::from_secs(4) {
            run(HudOp::Show { status: String::new() });
        }
    }
    run(HudOp::Hide);
}

/// `wsm hud-demo`: play the scripted session on this screen, on its own event loop.
pub fn demo(capture_check: Option<std::path::PathBuf>, hold_secs: u64) -> anyhow::Result<()> {
    use tao::event::Event;
    use tao::event_loop::{ControlFlow, EventLoopBuilder};

    enum Ev {
        Hud(WindowMsg),
        Ready,
        Done,
    }
    let event_loop = EventLoopBuilder::<Ev>::with_user_event().build();
    let proxy = Mutex::new(event_loop.create_proxy());
    crate::hud::set_sink(Box::new(move |msg| proxy.lock().unwrap_or_else(|e| e.into_inner()).send_event(Ev::Hud(msg)).is_ok()));
    crate::hud::set_allowed(true);

    let done = event_loop.create_proxy();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(800));
        demo_script("Claude · demo", capture_check.as_deref(), Duration::from_secs(hold_secs));
        // The standalone demo takes its HUD down again.
        crate::hud::set_allowed(false);
        std::thread::sleep(Duration::from_millis(900));
        let _ = done.send_event(Ev::Done);
    });

    let ready = event_loop.create_proxy();
    let mut overlay = Overlay::default();
    event_loop.run(move |event, target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(Ev::Hud(msg)) => {
                let ready = ready.clone();
                overlay.handle(target, msg, move || {
                    let _ = ready.send_event(Ev::Ready);
                });
            }
            Event::UserEvent(Ev::Ready) => overlay.ready(),
            Event::UserEvent(Ev::Done) => {
                overlay.handle(target, WindowMsg::Close, || {});
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    })
}

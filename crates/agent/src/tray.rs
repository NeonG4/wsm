//! System tray (Windows, Linux) / menu bar (macOS) icon.
//!
//! The tray needs an OS event loop on the main thread, so in tray mode the main thread runs
//! that loop and the agent itself runs on the tokio runtime's worker threads.

use std::future::Future;
use std::sync::Arc;

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::settings;
use crate::state::AgentState;

enum UserEvent {
    Menu(MenuEvent),
    #[allow(dead_code)] // only read on Windows
    Tray(TrayIconEvent),
    Renamed(String),
    /// The agent finished (Quit, Ctrl-C, or a fatal error).
    AgentStopped(Option<String>),
    /// Something for Claude's HUD window.
    #[allow(dead_code)] // only sent on Windows
    Hud(crate::hud::WindowMsg),
    /// The HUD page finished loading.
    #[allow(dead_code)]
    HudReady,
    /// A button in the tray window ("settings", "pair", "muse", "media:…", "volume:N", "quit", "close").
    #[allow(dead_code)] // only sent on Windows
    Flyout(String),
    /// What's playing, for the tray window.
    #[allow(dead_code)]
    FlyoutMedia(wsm_protocol::MediaInfo),
    /// A line for the tray window (red when true).
    #[allow(dead_code)]
    FlyoutNote(String, bool),
    /// A button in Muse's window ("start", "mail:<text>", "close", "drag").
    #[allow(dead_code)]
    MuseBox(String),
    /// Time to refresh Muse's state in the open windows.
    #[allow(dead_code)]
    MuseTick,
    /// From the Talk window's page ("listen", "stop", "ask:{…}", "confirm:<id>", …).
    #[allow(dead_code)]
    Talk(String),
    /// From the voice helper (what the microphone heard, how Claude's voice is going), for the
    /// Talk window.
    #[allow(dead_code)]
    TalkHeard(serde_json::Value),
    /// Claude's answer coming along (a `wsm_hub::Progress` as JSON), for the Talk window.
    #[allow(dead_code)]
    TalkProgress(serde_json::Value),
}

struct Items {
    title: MenuItem,
    settings: MenuItem,
    pair: MenuItem,
    quit: MenuItem,
}

fn title(name: &str) -> String {
    format!("Workstation Manager · {name}")
}

/// On the HUD where there's one (its own window on Windows), else in the browser.
fn open_settings(state: &AgentState, pair: bool) {
    let url = settings::url(&state.settings_token, pair);
    if crate::hud::open_settings(&url) {
        return;
    }
    if let Err(e) = open::that_detached(&url) {
        tracing::warn!("couldn't open the browser ({e}); open {url} yourself");
    }
}

fn quit(state: &AgentState, items: Option<&Items>) {
    tracing::info!("quit from the tray");
    if let Some(items) = items {
        items.quit.set_enabled(false);
        items.quit.set_text("Quitting…");
    }
    state.shutdown.cancel();
}

/// Muse for the tray window: only on the hub, with Claude set up.
#[cfg(windows)]
/// How many of Muse's messages its window lists.
#[cfg(windows)]
const MUSE_LETTERS: usize = 30;

fn muse_view(state: &AgentState) -> Option<crate::flyout::MuseView> {
    let hub = state.hub.get()?.upgrade()?;
    let here = wsm_hub::muse_here(&hub);
    here.available.then_some(crate::flyout::MuseView { running: here.running, unfinished: here.unfinished })
}

/// The voice Claude talks in, as picked in the Talk window (kept in talk.json).
#[cfg(windows)]
fn talk_voice() -> Option<String> {
    let path = crate::config::AgentConfig::data_dir().ok()?.join("talk.json");
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    v["voice"].as_str().map(str::to_string)
}

#[cfg(windows)]
fn save_talk_voice(voice: &str) {
    if voice.is_empty() || voice.len() > 32 || !voice.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return;
    }
    if let Ok(dir) = crate::config::AgentConfig::data_dir() {
        let _ = std::fs::write(dir.join("talk.json"), serde_json::json!({ "voice": voice }).to_string());
    }
}

/// Talking with Claude: on the hub, with Claude set up.
#[cfg(windows)]
fn talk_available(state: &AgentState) -> bool {
    state.hub.get().and_then(std::sync::Weak::upgrade).is_some_and(|hub| wsm_hub::talk_available(&hub))
}

/// What the Talk window's page asked for: listen, stop, ask Claude, confirm or cancel what Claude
/// holds for an OK, or open a Windows settings page that lets it listen.
#[cfg(windows)]
fn talk_action(
    state: &AgentState,
    what: &str,
    rt: &tokio::runtime::Handle,
    proxy: &tao::event_loop::EventLoopProxy<UserEvent>,
) {
    use std::sync::{Arc, Mutex};
    let to_page = |proxy: &tao::event_loop::EventLoopProxy<UserEvent>, v: serde_json::Value| {
        let _ = proxy.send_event(UserEvent::TalkProgress(v));
    };
    {
        let proxy = Mutex::new(proxy.clone());
        crate::listen::set_relay(Arc::new(move |v| {
            let _ = proxy.lock().unwrap_or_else(|e| e.into_inner()).send_event(UserEvent::TalkHeard(v));
        }));
    }
    match what {
        "listen" => crate::listen::listen(),
        "stop" => crate::listen::stop(),
        "hush" => crate::listen::hush(),
        _ if what.starts_with("speak:") => {
            if let Ok(s) = serde_json::from_str::<wsm_protocol::listen::Speak>(&what[6..]) {
                crate::listen::speak(&s);
            }
        }
        _ if what.starts_with("voice:") => save_talk_voice(&what[6..]),
        _ if what.starts_with("voices:") => tracing::info!("Talk window system voices: {}", &what[7..]),
        _ if what.starts_with("open:") => {
            // Only the Windows settings pages that let it listen.
            let page = &what[5..];
            if ["ms-settings:privacy-speech", "ms-settings:privacy-microphone", "ms-settings:speech"].contains(&page)
                && let Err(e) = open::that_detached(page)
            {
                tracing::warn!("couldn't open {page}: {e}");
            }
        }
        _ => {
            let Some(hub) = state.hub.get().and_then(std::sync::Weak::upgrade) else {
                let msg = "Talking with Claude runs on the hub, which isn't up here.";
                return to_page(proxy, serde_json::json!({"type": "error", "status": 0, "message": msg}));
            };
            let proxy = proxy.clone();
            if let Some(ask) = what.strip_prefix("ask:") {
                #[derive(serde::Deserialize)]
                struct Ask {
                    text: String,
                    conversation_id: Option<String>,
                    #[serde(default)]
                    new: bool,
                }
                let Ok(ask) = serde_json::from_str::<Ask>(ask) else { return };
                rt.spawn(async move {
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<wsm_hub::Progress>();
                    let relay = {
                        let proxy = proxy.clone();
                        tokio::spawn(async move {
                            while let Some(p) = rx.recv().await {
                                if let Ok(v) = serde_json::to_value(&p) {
                                    let _ = proxy.send_event(UserEvent::TalkProgress(v));
                                }
                            }
                        })
                    };
                    let out = wsm_hub::talk_here(hub, ask.text, ask.conversation_id, ask.new, tx).await;
                    let _ = relay.await;
                    let last = match out {
                        Ok(answer) => wsm_hub::Progress::Answer(answer),
                        Err(message) => wsm_hub::Progress::Error { status: 0, message },
                    };
                    if let Ok(v) = serde_json::to_value(&last) {
                        let _ = proxy.send_event(UserEvent::TalkProgress(v));
                    }
                });
            } else if let Some(id) = what.strip_prefix("confirm:") {
                let id = id.to_string();
                rt.spawn(async move {
                    let (ok, text) = match wsm_hub::confirm_here(hub, id.clone()).await {
                        Ok(text) => (true, text),
                        Err(text) => (false, text),
                    };
                    let _ = proxy.send_event(UserEvent::TalkProgress(
                        serde_json::json!({"type": "confirmed", "id": id, "ok": ok, "text": text}),
                    ));
                });
            } else if let Some(id) = what.strip_prefix("cancel:") {
                wsm_hub::cancel_here(&hub, id);
                to_page(&proxy, serde_json::json!({"type": "cancelled", "id": id}));
            }
        }
    }
}

/// Keep the tray window's "now playing" and Muse's state fresh while either window is open
/// (one poller at a time).
#[cfg(windows)]
fn poll_media(proxy: tao::event_loop::EventLoopProxy<UserEvent>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("wsm-flyout-media".into()).spawn(move || {
        while crate::flyout::is_shown() || crate::flyout::muse_shown() {
            if crate::flyout::is_shown()
                && let Ok(info) = crate::media::info()
                && proxy.send_event(UserEvent::FlyoutMedia(info)).is_err()
            {
                break;
            }
            if proxy.send_event(UserEvent::MuseTick).is_err() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1000));
        }
        RUNNING.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

/// A media button or the volume slider in the tray window, off the event loop's thread.
#[cfg(windows)]
fn media_action(what: &str, proxy: tao::event_loop::EventLoopProxy<UserEvent>) {
    use wsm_protocol::Control;
    let action: Box<dyn FnOnce() -> Result<(), String> + Send> = if let Some(v) = what.strip_prefix("volume:") {
        let Ok(percent) = v.parse::<u8>() else { return };
        Box::new(move || crate::media::set_volume(percent))
    } else {
        let control = match what {
            "media:play_pause" => Control::MediaPlayPause,
            "media:next" => Control::MediaNext,
            "media:previous" => Control::MediaPrevious,
            "media:mute" => Control::ToggleMute,
            _ => return,
        };
        Box::new(move || crate::controls::Controls::new().run(&control))
    };
    std::thread::spawn(move || {
        if let Err(e) = action() {
            let _ = proxy.send_event(UserEvent::FlyoutNote(e, true));
            return;
        }
        // Let the app catch up, then show where things stand.
        std::thread::sleep(std::time::Duration::from_millis(250));
        if let Ok(info) = crate::media::info() {
            let _ = proxy.send_event(UserEvent::FlyoutMedia(info));
        }
    });
}

/// Run the tray on this (main) thread until the agent stops. Never returns.
pub fn run<F>(state: Arc<AgentState>, rt: tokio::runtime::Runtime, agent: F) -> !
where
    F: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    // Agent on tokio; tell the event loop when it's done.
    let proxy = event_loop.create_proxy();
    rt.spawn(async move {
        let error = agent.await.err().map(|e| format!("{e:#}"));
        let _ = proxy.send_event(UserEvent::AgentStopped(error));
    });

    // Keep the menu title in sync with renames from the settings page.
    let proxy = event_loop.create_proxy();
    let mut info = state.info();
    rt.spawn(async move {
        while info.changed().await.is_ok() {
            let name = info.borrow_and_update().name.clone();
            if proxy.send_event(UserEvent::Renamed(name)).is_err() {
                break;
            }
        }
    });

    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    }));
    let proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::Tray(e));
    }));

    // Claude's HUD draws on this loop too.
    #[cfg(windows)]
    let mut overlay = crate::hud_window::Overlay::default();
    #[cfg(windows)]
    {
        let proxy = std::sync::Mutex::new(event_loop.create_proxy());
        crate::hud::set_sink(Box::new(move |msg| {
            proxy.lock().unwrap_or_else(|e| e.into_inner()).send_event(UserEvent::Hud(msg)).is_ok()
        }));
    }
    #[cfg(windows)]
    let hud_proxy = event_loop.create_proxy();
    // The HUD is up whenever its switch allows it.
    #[cfg(windows)]
    crate::hud::set_allowed(state.config().capabilities.hud.can_write());

    // Clicking the tray icon opens the tray window, which opens the rest.
    #[cfg(windows)]
    let mut flyout = crate::flyout::Flyout::default();
    #[cfg(windows)]
    let mut muse_box = crate::flyout::MuseBox::default();
    // What the Muse window last showed of Muse's messages, so it only redraws on a change.
    #[cfg(windows)]
    let mut letters_shown: Vec<wsm_hub::MuseMessage> = Vec::new();
    #[cfg(windows)]
    let mut talk_box = crate::flyout::TalkBox::default();
    #[cfg(windows)]
    let flyout_proxy = event_loop.create_proxy();

    let mut tray: Option<(TrayIcon, Items)> = None;
    // The runtime must outlive the event loop, which never returns; keep it in the closure.
    let _rt = rt;
    #[cfg(windows)]
    let rt_handle = _rt.handle().clone();

    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            // macOS requires creating the icon once the loop is running.
            Event::NewEvents(StartCause::Init) => match build(&state) {
                Ok(t) => tray = Some(t),
                Err(e) => tracing::warn!("couldn't create the tray icon ({e:#}); running without it"),
            },
            Event::UserEvent(UserEvent::Menu(e)) => {
                let Some((_, items)) = &tray else { return };
                if e.id() == items.settings.id() {
                    open_settings(&state, false);
                } else if e.id() == items.pair.id() {
                    open_settings(&state, true);
                } else if e.id() == items.quit.id() {
                    quit(&state, Some(items));
                }
            }
            // Windows convention: left-click opens the app (the tray window), right-click shows the menu.
            #[cfg(windows)]
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                position,
                ..
            })) => {
                let config = state.config();
                let info = crate::flyout::Info {
                    name: state.info().borrow().name.clone(),
                    hub: config.role == crate::config::Role::Primary,
                    version: env!("CARGO_PKG_VERSION"),
                    hud: config.capabilities.hud.can_write() && !crate::hud::prefs().off,
                    muse: muse_view(&state),
                    talk: talk_available(&state),
                };
                let pick = flyout_proxy.clone();
                flyout.toggle(_target, (position.x, position.y), &info, move |what| {
                    let _ = pick.send_event(UserEvent::Flyout(what));
                });
                if crate::flyout::is_shown() {
                    poll_media(flyout_proxy.clone());
                }
            }
            #[cfg(windows)]
            Event::UserEvent(UserEvent::Flyout(what)) => match what.as_str() {
                "settings" | "pair" => {
                    flyout.hide();
                    open_settings(&state, what == "pair");
                }
                "quit" => {
                    flyout.hide();
                    quit(&state, tray.as_ref().map(|(_, items)| items));
                }
                "close" => flyout.hide(),
                "drag" => flyout.drag(),
                "home" => flyout.home(),
                // Muse's own window: begin a session, or mail it.
                "muse" => match muse_view(&state) {
                    Some(view) => {
                        let pick = flyout_proxy.clone();
                        muse_box.show(_target, &flyout, view, move |what| {
                            let _ = pick.send_event(UserEvent::MuseBox(what));
                        });
                        letters_shown = wsm_hub::muse_letters(MUSE_LETTERS);
                        muse_box.letters(&letters_shown);
                        poll_media(flyout_proxy.clone());
                    }
                    None => flyout.note("Muse runs on the hub, with Claude set up", true),
                },
                // A voice chat with Claude.
                "talk" => {
                    if talk_available(&state) {
                        let pick = flyout_proxy.clone();
                        let setup = serde_json::json!({ "neural": crate::listen::has_voice(), "voice": talk_voice() });
                        talk_box.show(_target, &flyout, setup, move |what| {
                            let _ = pick.send_event(UserEvent::Talk(what));
                        });
                    } else {
                        flyout.note("Talking runs on the hub, with Claude set up", true);
                    }
                }
                media => media_action(media, flyout_proxy.clone()),
            },
            #[cfg(windows)]
            Event::UserEvent(UserEvent::MuseBox(what)) => match what.as_str() {
                "close" => muse_box.hide(),
                "drag" => muse_box.drag(),
                "start" => {
                    let started = match state.hub.get().and_then(std::sync::Weak::upgrade) {
                        Some(hub) => {
                            // Muse runs on the hub's tokio runtime.
                            let _in_runtime = rt_handle.enter();
                            wsm_hub::start_muse_here(&hub)
                        }
                        None => Err("Muse runs on the hub, which isn't up here".into()),
                    };
                    match started {
                        Ok(()) => {
                            tracing::info!("Muse started from the tray window");
                            muse_box.note("Muse is thinking. Its card shows on the HUD.", false);
                        }
                        Err(e) => muse_box.note(&e, true),
                    }
                    let view = muse_view(&state);
                    flyout.muse(view);
                    muse_box.muse(view);
                }
                other => {
                    if let Some(text) = other.strip_prefix("mail:") {
                        match wsm_hub::mail_muse(text) {
                            Ok(file) => {
                                tracing::info!("mailed Muse from the tray window ({file})");
                                muse_box.mailed();
                                let when = if muse_view(&state).is_some_and(|m| m.running) {
                                    "after this session"
                                } else {
                                    "first thing next session"
                                };
                                muse_box.note(&format!("Sent. Muse reads it {when}."), false);
                            }
                            Err(e) => muse_box.note(&e, true),
                        }
                    }
                }
            },
            #[cfg(windows)]
            Event::UserEvent(UserEvent::Talk(what)) => match what.as_str() {
                "close" => talk_box.hide(),
                "drag" => talk_box.drag(),
                other => talk_action(&state, other, &rt_handle, &flyout_proxy),
            },
            #[cfg(windows)]
            Event::UserEvent(UserEvent::TalkHeard(heard)) => talk_box.heard(&heard),
            #[cfg(windows)]
            Event::UserEvent(UserEvent::TalkProgress(progress)) => talk_box.progress(&progress),
            #[cfg(windows)]
            Event::UserEvent(UserEvent::MuseTick) => {
                let view = muse_view(&state);
                flyout.muse(view);
                muse_box.muse(view);
                if crate::flyout::muse_shown() {
                    let letters = wsm_hub::muse_letters(MUSE_LETTERS);
                    if letters != letters_shown {
                        muse_box.letters(&letters);
                        letters_shown = letters;
                    }
                }
            }
            #[cfg(windows)]
            Event::UserEvent(UserEvent::FlyoutMedia(info)) => flyout.media(&info),
            #[cfg(windows)]
            Event::UserEvent(UserEvent::FlyoutNote(text, bad)) => flyout.note(&text, bad),
            Event::UserEvent(UserEvent::Renamed(name)) => {
                if let Some((icon, items)) = &tray {
                    items.title.set_text(title(&name));
                    let _ = icon.set_tooltip(Some(title(&name)));
                }
            }
            #[cfg(windows)]
            Event::UserEvent(UserEvent::Hud(msg)) => {
                let proxy = hud_proxy.clone();
                overlay.handle(_target, msg, move || {
                    let _ = proxy.send_event(UserEvent::HudReady);
                });
                flyout.lift();
                muse_box.lift();
                talk_box.lift();
            }
            #[cfg(windows)]
            Event::UserEvent(UserEvent::HudReady) => overlay.ready(),
            #[cfg(windows)]
            Event::WindowEvent { window_id, event, .. } => {
                overlay.window_event(window_id, &event);
                flyout.window_event(window_id, &event);
                muse_box.window_event(window_id, &event);
                talk_box.window_event(window_id, &event);
            }
            Event::UserEvent(UserEvent::AgentStopped(error)) => {
                #[cfg(windows)]
                overlay.handle(_target, crate::hud::WindowMsg::Close, || {});
                tray.take(); // remove the icon before exiting
                *control_flow = match error {
                    Some(e) => {
                        tracing::error!("{e}");
                        ControlFlow::ExitWithCode(1)
                    }
                    None => ControlFlow::Exit,
                };
            }
            _ => {}
        }
    })
}

fn build(state: &AgentState) -> anyhow::Result<(TrayIcon, Items)> {
    let name = state.info().borrow().name.clone();
    let items = Items {
        title: MenuItem::new(title(&name), false, None),
        settings: MenuItem::new("Open settings…", true, None),
        pair: MenuItem::new("Pair a phone…", true, None),
        quit: MenuItem::new("Quit Workstation Manager", true, None),
    };
    let menu = Menu::new();
    menu.append_items(&[
        &items.title,
        &PredefinedMenuItem::separator(),
        &items.settings,
        &items.pair,
        &PredefinedMenuItem::separator(),
        &items.quit,
    ])?;

    let builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(title(&name))
        .with_icon(icon()?);
    #[cfg(windows)]
    let builder = builder.with_menu_on_left_click(false);
    Ok((builder.build()?, items))
}

const ICON_SIZE: usize = 32;

fn icon() -> anyhow::Result<Icon> {
    Ok(Icon::from_rgba(icon_rgba(), ICON_SIZE as u32, ICON_SIZE as u32)?)
}

/// The same icon for the agent's own windows (settings).
#[cfg(windows)]
pub(crate) fn window_icon() -> Option<tao::window::Icon> {
    tao::window::Icon::from_rgba(icon_rgba(), ICON_SIZE as u32, ICON_SIZE as u32).ok()
}

/// A 32×32 icon drawn in code, matching the app's neon theme: a chamfered cyan→violet monitor
/// with readout bars and a green "online" dot, glowing on a dark tile. RGBA pixels.
fn icon_rgba() -> Vec<u8> {
    const N: usize = ICON_SIZE;
    type Rgb = [f32; 3];
    const CYAN: Rgb = [56.0, 232.0, 255.0];
    const VIOLET: Rgb = [176.0, 124.0, 255.0];
    const GREEN: Rgb = [44.0, 245.0, 160.0];
    fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
    }
    /// Inside a rectangle with its corners cut off at 45° (`c` = how far the cut reaches).
    fn oct(x: f32, y: f32, (x0, y0, x1, y1): (f32, f32, f32, f32), c: f32) -> bool {
        (x0..=x1).contains(&x)
            && (y0..=y1).contains(&y)
            && (x - x0) + (y - y0) >= c
            && (x1 - x) + (y - y0) >= c
            && (x - x0) + (y1 - y) >= c
            && (x1 - x) + (y1 - y) >= c
    }

    let mut px = vec![0u8; N * N * 4];
    let r = 6.0f32;
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // Rounded tile; outside it stays transparent.
            let (cx, cy) = (fx.clamp(r, N as f32 - r), fy.clamp(r, N as f32 - r));
            if (fx - cx).hypot(fy - cy) > r {
                continue;
            }
            let neon = mix(CYAN, VIOLET, (fx - 5.0) / 22.0);
            let mut c = mix([12.0, 26.0, 51.0], [4.0, 6.0, 12.0], fy / N as f32);

            let outer = oct(fx, fy, (5.0, 6.0, 27.0, 22.0), 4.0);
            let inner = oct(fx, fy, (7.0, 8.0, 25.0, 20.0), 3.0);
            let halo_out = oct(fx, fy, (4.0, 5.0, 28.0, 23.0), 4.5) && !outer;
            let halo_in = inner && !oct(fx, fy, (8.0, 9.0, 24.0, 19.0), 2.5);
            if outer && !inner {
                c = neon;
            } else if halo_out || halo_in {
                c = mix(c, CYAN, 0.28);
            }
            // Stand and base.
            let stand = (15..=16).contains(&x) && (22..=24).contains(&y);
            let base = (11..=20).contains(&x) && (25..=26).contains(&y);
            if stand || base {
                c = neon;
            }
            // Readout bars, bottoms on row 18.
            let bar = [(9..=10, 15), (12..=13, 12), (15..=16, 14)]
                .iter()
                .any(|(xs, top)| xs.contains(&x) && (*top..=18).contains(&y));
            if bar {
                c = CYAN;
            }
            // Online dot, with a soft glow.
            let d2 = (fx - 21.5).powi(2) + (fy - 12.5).powi(2);
            if d2 <= 5.0 {
                c = GREEN;
            } else if d2 <= 10.0 {
                c = mix(c, GREEN, 0.35);
            }
            px[(y * N + x) * 4..][..4].copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, 0xff]);
        }
    }
    px
}

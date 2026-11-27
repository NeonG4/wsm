//! Remote mouse and keyboard: inject the phone's pointer moves, clicks, scrolls and keys.
//!
//! One thread owns the OS input handle and plays events in the order they arrive. A button the
//! phone left held down (it lost signal mid-drag) is let go after a few idle seconds.
//!
//! Limits: on Windows, input can't reach elevated (UAC) prompts or the lock screen; on macOS
//! the agent needs the Accessibility permission (System Settings → Privacy & Security).

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use wsm_protocol::{ButtonAction, InputEvent, Modifier, MouseButton};

use crate::activity;

/// Buttons still held after this long without any input are released.
const RELEASE_AFTER: Duration = Duration::from_secs(5);
/// A gap this long starts a new "session" in the activity log.
const SESSION_GAP: Duration = Duration::from_secs(60);

struct Job {
    events: Vec<InputEvent>,
    by: String,
}

static QUEUE: LazyLock<Mutex<Option<mpsc::Sender<Job>>>> = LazyLock::new(Mutex::default);

/// Queue events for injection. Returns straight away.
pub fn inject(events: Vec<InputEvent>, by: String) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let job = Job { events, by };
    let job = match queue.as_ref() {
        Some(tx) => match tx.send(job) {
            Ok(()) => return,
            Err(mpsc::SendError(job)) => job, // the thread died; start a new one
        },
        None => job,
    };
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(job);
    *queue = Some(tx);
    std::thread::Builder::new()
        .name("wsm-input".into())
        .spawn(move || worker(rx))
        .map_err(|e| tracing::error!("couldn't start the input thread: {e}"))
        .ok();
}

fn worker(rx: mpsc::Receiver<Job>) {
    let mut enigo = match Enigo::new(&Settings::default()) {
        Ok(e) => e,
        Err(e) => {
            tracing::error!("mouse and keyboard control isn't available: {e}");
            return; // dropping `rx` makes the next `inject` try again
        }
    };
    let mut held: Vec<Button> = Vec::new();
    let mut last_session: Option<(String, Instant)> = None;
    loop {
        let job = match rx.recv_timeout(RELEASE_AFTER) {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                for button in held.drain(..) {
                    let _ = enigo.button(button, Direction::Release);
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if last_session.as_ref().is_none_or(|(by, at)| *by != job.by || at.elapsed() > SESSION_GAP) {
            tracing::info!(by = %job.by, "mouse and keyboard used from a phone");
            activity::log(&format!("mouse and keyboard used (requested by {})", job.by));
        }
        last_session = Some((job.by, Instant::now()));
        // Injected clicks must never land on the HUD's panels.
        crate::hud::before_injected_input();
        for event in &job.events {
            if let Err(e) = play(&mut enigo, event, &mut held) {
                tracing::debug!("input event failed: {e}");
            }
        }
    }
}

fn button(b: MouseButton) -> Button {
    match b {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
    }
}

fn modifier(m: Modifier) -> Key {
    match m {
        Modifier::Ctrl => Key::Control,
        Modifier::Alt => Key::Alt,
        Modifier::Shift => Key::Shift,
        Modifier::Meta => Key::Meta,
    }
}

/// A key by its protocol name (see `wsm_protocol::input::NAMED_KEYS`) or single character.
fn key(name: &str) -> Option<Key> {
    Some(match name {
        "enter" => Key::Return,
        "tab" => Key::Tab,
        "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "delete" => Key::Delete,
        "space" => Key::Space,
        "up" => Key::UpArrow,
        "down" => Key::DownArrow,
        "left" => Key::LeftArrow,
        "right" => Key::RightArrow,
        "home" => Key::Home,
        "end" => Key::End,
        "page_up" => Key::PageUp,
        "page_down" => Key::PageDown,
        "caps_lock" => Key::CapsLock,
        #[cfg(not(target_os = "macos"))]
        "insert" => Key::Insert,
        #[cfg(not(target_os = "macos"))]
        "print_screen" => Key::PrintScr,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        other => {
            let mut chars = other.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            // With modifiers, "C" and "c" mean the same key.
            Key::Unicode(c.to_ascii_lowercase())
        }
    })
}

fn play(enigo: &mut Enigo, event: &InputEvent, held: &mut Vec<Button>) -> Result<(), String> {
    event.validate()?;
    let err = |e: enigo::InputError| e.to_string();
    match event {
        InputEvent::MoveRel { dx, dy } => enigo.move_mouse(*dx, *dy, Coordinate::Rel).map_err(err),
        InputEvent::MoveAbs { x, y } => move_abs(enigo, *x, *y),
        InputEvent::Button { button: b, action } => {
            let b = button(*b);
            match action {
                ButtonAction::Down => {
                    if !held.contains(&b) {
                        held.push(b);
                    }
                    enigo.button(b, Direction::Press).map_err(err)
                }
                ButtonAction::Up => {
                    held.retain(|h| *h != b);
                    enigo.button(b, Direction::Release).map_err(err)
                }
                ButtonAction::Click => enigo.button(b, Direction::Click).map_err(err),
                ButtonAction::Double => {
                    enigo.button(b, Direction::Click).map_err(err)?;
                    enigo.button(b, Direction::Click).map_err(err)
                }
            }
        }
        InputEvent::Scroll { dx, dy } => {
            if *dy != 0 {
                enigo.scroll(*dy, Axis::Vertical).map_err(err)?;
            }
            if *dx != 0 {
                enigo.scroll(*dx, Axis::Horizontal).map_err(err)?;
            }
            Ok(())
        }
        InputEvent::Zoom { steps } => zoom(enigo, *steps),
        InputEvent::Text { text } => enigo.text(text).map_err(err),
        InputEvent::Key { key: name, modifiers } => {
            let main = if name.is_empty() { None } else { Some(key(name).ok_or("unknown key")?) };
            let mods: Vec<Key> = modifiers.iter().copied().map(modifier).collect();
            let mut pressed = Vec::new();
            let mut result = Ok(());
            for m in &mods {
                match enigo.key(*m, Direction::Press) {
                    Ok(()) => pressed.push(*m),
                    Err(e) => {
                        result = Err(err(e));
                        break;
                    }
                }
            }
            if result.is_ok()
                && let Some(main) = main
            {
                result = enigo.key(main, Direction::Click).map_err(err);
            }
            // Always let go of whatever went down, even if the key itself failed.
            for m in pressed.into_iter().rev() {
                let _ = enigo.key(m, Direction::Release);
            }
            result
        }
    }
}

/// Zoom like a trackpad pinch would, in the app under the pointer.
fn zoom(enigo: &mut Enigo, steps: i32) -> Result<(), String> {
    let err = |e: enigo::InputError| e.to_string();
    if cfg!(target_os = "macos") {
        // Apps zoom with ⌘= / ⌘−; Ctrl+scroll is the system-wide accessibility zoom there.
        let key = Key::Unicode(if steps > 0 { '=' } else { '-' });
        enigo.key(Key::Meta, Direction::Press).map_err(err)?;
        let mut result = Ok(());
        for _ in 0..steps.abs() {
            result = enigo.key(key, Direction::Click).map_err(err);
            if result.is_err() {
                break;
            }
        }
        let _ = enigo.key(Key::Meta, Direction::Release);
        result
    } else {
        enigo.key(Key::Control, Direction::Press).map_err(err)?;
        // Wheel up (negative) zooms in.
        let result = enigo.scroll(-steps, Axis::Vertical).map_err(err);
        let _ = enigo.key(Key::Control, Direction::Release);
        result
    }
}

/// Move to a fraction of the whole desktop: the same area the screen capture shows.
#[cfg(windows)]
fn move_abs(_enigo: &mut Enigo, x: f32, y: f32) -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
        SendInput,
    };
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                // 0..65535 spans the whole virtual desktop (all monitors) with VIRTUALDESK.
                dx: (x * 65535.0).round() as i32,
                dy: (y * 65535.0).round() as i32,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: one fully initialized INPUT of the size we pass.
    let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
    if sent == 1 { Ok(()) } else { Err("the pointer couldn't be moved".into()) }
}

#[cfg(not(windows))]
fn move_abs(enigo: &mut Enigo, x: f32, y: f32) -> Result<(), String> {
    let (w, h) = enigo.main_display().map_err(|e| e.to_string())?;
    let px = (x * (w - 1).max(0) as f32).round() as i32;
    let py = (y * (h - 1).max(0) as f32).round() as i32;
    enigo.move_mouse(px, py, Coordinate::Abs).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_named_key_maps() {
        for name in wsm_protocol::input::NAMED_KEYS {
            if cfg!(target_os = "macos") && matches!(*name, "insert" | "print_screen") {
                continue;
            }
            assert!(key(name).is_some(), "{name}");
        }
        assert_eq!(key("C"), Some(Key::Unicode('c')));
        assert_eq!(key("/"), Some(Key::Unicode('/')));
        assert_eq!(key("nope"), None);
        assert_eq!(key(""), None);
    }

    /// Moves the real pointer one pixel and back: `cargo test -p wsm-agent nudge -- --ignored`
    #[test]
    #[ignore = "touches the real pointer"]
    fn nudge_pointer() {
        let mut enigo = Enigo::new(&Settings::default()).expect("input is available");
        let mut held = Vec::new();
        play(&mut enigo, &InputEvent::MoveRel { dx: 1, dy: 1 }, &mut held).unwrap();
        play(&mut enigo, &InputEvent::MoveRel { dx: -1, dy: -1 }, &mut held).unwrap();
        assert!(play(&mut enigo, &InputEvent::Key { key: "nope".into(), modifiers: vec![] }, &mut held).is_err());
    }
}

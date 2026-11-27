//! Remote mouse and keyboard, and what's playing.
//!
//! The phone opens `/ws/input/{workstation}` and streams small batches of [`InputEvent`]s; the
//! hub relays them to the agent without waiting for an answer, so the pointer feels live.

use serde::{Deserialize, Serialize};

/// Most events accepted in one batch (the phone sends a batch every few tens of ms).
pub const MAX_INPUT_BATCH: usize = 64;
/// Longest text typed in one event.
pub const MAX_INPUT_TEXT: usize = 2000;
/// Largest pointer jump (pixels) or scroll (notches) accepted in one event.
const MAX_MOVE: i32 = 4000;
const MAX_SCROLL: i32 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonAction {
    Down,
    Up,
    Click,
    Double,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    /// Windows key / Command.
    Meta,
}

/// Keys with a name. Anything else is a single character (`"a"`, `"/"`).
pub const NAMED_KEYS: &[&str] = &[
    "enter", "tab", "escape", "backspace", "delete", "space", "up", "down", "left", "right", "home", "end",
    "page_up", "page_down", "insert", "print_screen", "caps_lock", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8",
    "f9", "f10", "f11", "f12",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    /// Move the pointer by this many pixels (trackpad).
    MoveRel { dx: i32, dy: i32 },
    /// Move the pointer to a spot on the captured screen: fractions (0..1) of its width and
    /// height, matching the picture the View tab shows.
    MoveAbs { x: f32, y: f32 },
    Button { button: MouseButton, action: ButtonAction },
    /// Scroll by notches: positive `dy` scrolls down, positive `dx` right.
    Scroll { dx: i32, dy: i32 },
    /// Zoom in (positive) or out (negative) by this many steps, like pinching a trackpad:
    /// Ctrl + scroll wheel on Windows and Linux, ⌘ + / ⌘ − on macOS.
    Zoom { steps: i32 },
    /// Type this text as-is.
    Text { text: String },
    /// Press one key, optionally with modifiers held (Ctrl+C, Alt+Tab, Win+D).
    /// `key` is a name from [`NAMED_KEYS`] or a single character; empty means "just the
    /// modifiers" (tap the Windows key).
    Key {
        key: String,
        #[serde(default)]
        modifiers: Vec<Modifier>,
    },
}

impl InputEvent {
    /// Reject nonsense before anything is injected. Both the hub and the agent check this.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            InputEvent::MoveRel { dx, dy } if dx.abs() > MAX_MOVE || dy.abs() > MAX_MOVE => {
                Err("that pointer move is too large".into())
            }
            InputEvent::MoveAbs { x, y }
                if !(x.is_finite() && y.is_finite() && (0.0..=1.0).contains(x) && (0.0..=1.0).contains(y)) =>
            {
                Err("that pointer position is off the screen".into())
            }
            InputEvent::Scroll { dx, dy } if dx.abs() > MAX_SCROLL || dy.abs() > MAX_SCROLL => {
                Err("that scroll is too large".into())
            }
            InputEvent::Zoom { steps } if *steps == 0 || steps.abs() > 20 => Err("that zoom is out of range".into()),
            InputEvent::Text { text } if text.is_empty() || text.len() > MAX_INPUT_TEXT => {
                Err("the text is empty or too long".into())
            }
            InputEvent::Key { key, modifiers } => {
                let single_char = key.chars().count() == 1 && !key.chars().any(char::is_control);
                if modifiers.len() > 4 {
                    Err("too many modifier keys".into())
                } else if key.is_empty() && modifiers.is_empty() {
                    Err("no key given".into())
                } else if key.is_empty() || single_char || NAMED_KEYS.contains(&key.as_str()) {
                    Ok(())
                } else {
                    Err(format!("unknown key '{key}'"))
                }
            }
            _ => Ok(()),
        }
    }
}

/// Check a whole batch.
pub fn validate_batch(events: &[InputEvent]) -> Result<(), String> {
    if events.len() > MAX_INPUT_BATCH {
        return Err("too many input events at once".into());
    }
    events.iter().try_for_each(InputEvent::validate)
}

/// Phone → hub on `/ws/input/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputClient {
    /// First message: who's asking.
    Start { token: String },
    Events { events: Vec<InputEvent> },
}

/// Hub → phone on `/ws/input/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputServer {
    Ready,
    Error { message: String },
}

/// What's playing on a workstation, and how loud.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub title: Option<String>,
    pub artist: Option<String>,
    /// The app that's playing (as the OS names it).
    pub app: Option<String>,
    pub playing: bool,
    pub position_secs: Option<u32>,
    pub duration_secs: Option<u32>,
    /// Output volume, 0–100.
    pub volume: Option<u8>,
    pub muted: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shape() {
        let e: InputEvent = serde_json::from_str(r#"{"type":"key","key":"tab","modifiers":["alt"]}"#).unwrap();
        assert_eq!(e, InputEvent::Key { key: "tab".into(), modifiers: vec![Modifier::Alt] });
        let e: InputEvent = serde_json::from_str(r#"{"type":"button","button":"left","action":"click"}"#).unwrap();
        assert_eq!(e, InputEvent::Button { button: MouseButton::Left, action: ButtonAction::Click });
        let c: InputClient = serde_json::from_str(r#"{"type":"events","events":[{"type":"move_rel","dx":3,"dy":-2}]}"#).unwrap();
        assert_eq!(c, InputClient::Events { events: vec![InputEvent::MoveRel { dx: 3, dy: -2 }] });
    }

    #[test]
    fn validation() {
        let key = |k: &str, m: Vec<Modifier>| InputEvent::Key { key: k.into(), modifiers: m };
        assert!(key("a", vec![]).validate().is_ok());
        assert!(key("f5", vec![]).validate().is_ok());
        assert!(key("", vec![Modifier::Meta]).validate().is_ok(), "tap the Windows key");
        assert!(key("", vec![]).validate().is_err());
        assert!(key("launch_missiles", vec![]).validate().is_err());
        assert!(key("\n", vec![]).validate().is_err());
        assert!(InputEvent::MoveAbs { x: 0.5, y: 1.0 }.validate().is_ok());
        assert!(InputEvent::MoveAbs { x: 1.5, y: 0.0 }.validate().is_err());
        assert!(InputEvent::MoveAbs { x: f32::NAN, y: 0.0 }.validate().is_err());
        assert!(InputEvent::MoveRel { dx: 99_999, dy: 0 }.validate().is_err());
        assert!(InputEvent::Text { text: String::new() }.validate().is_err());
        assert!(InputEvent::Zoom { steps: 2 }.validate().is_ok());
        assert!(InputEvent::Zoom { steps: 0 }.validate().is_err());
        assert!(InputEvent::Zoom { steps: -50 }.validate().is_err());
        assert!(InputEvent::Text { text: "héllo".into() }.validate().is_ok());
        let many = vec![InputEvent::Scroll { dx: 0, dy: 1 }; MAX_INPUT_BATCH + 1];
        assert!(validate_batch(&many).is_err());
    }
}

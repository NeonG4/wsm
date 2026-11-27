//! Claude's HUD: a see-through overlay the agent draws on top of the workstation's screen while
//! Claude drives it. It shows Claude's pointer, a status bar, a notepad, a plan (checklist), a
//! whiteboard and markers pinned to spots on the screen. Claude can read its notes back, so the
//! HUD doubles as its scratch space during a long job.
//!
//! The overlay never takes clicks or focus: everything goes through to the apps underneath.
//! Claude's own screenshots leave it out, so it never hides what Claude is looking for.
//!
//! Positions on the screen are fractions (0–1) of the captured screen, the same space as
//! [`crate::InputEvent::MoveAbs`]. Whiteboard positions are in a [`BOARD_W`]×[`BOARD_H`] grid.

use serde::{Deserialize, Serialize};

/// The whiteboard's grid.
pub const BOARD_W: f32 = 1000.0;
pub const BOARD_H: f32 = 600.0;

pub const MAX_STATUS: usize = 200;
pub const MAX_NOTEPAD: usize = 8000;
pub const MAX_PLAN_STEPS: usize = 20;
pub const MAX_STEP: usize = 200;
pub const MAX_SHAPES: usize = 300;
pub const MAX_PATH_POINTS: usize = 400;
pub const MAX_SHAPE_TEXT: usize = 300;
pub const MAX_MARKS: usize = 24;
pub const MAX_MARK_TEXT: usize = 200;
pub const MAX_ACTIVITY: usize = 120;
pub const MAX_CARD_KEY: usize = 32;
pub const MAX_CARD_TITLE: usize = 60;
pub const MAX_CARD_TEXT: usize = 300;
/// Longest a marker stays up (seconds); 0 means until cleared.
pub const MAX_MARK_SECS: u32 = 3600;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudColor {
    #[default]
    Cyan,
    Violet,
    Green,
    Amber,
    Red,
    White,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteMode {
    Replace,
    Append,
    Clear,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    #[default]
    Todo,
    Doing,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    #[serde(default)]
    pub status: StepStatus,
}

/// A point on the whiteboard grid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BoardPoint {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BoardShape {
    Text {
        at: BoardPoint,
        text: String,
        /// Font size in grid units (8–80).
        #[serde(default = "default_text_size")]
        size: f32,
        #[serde(default)]
        color: HudColor,
    },
    Line {
        from: BoardPoint,
        to: BoardPoint,
        #[serde(default)]
        color: HudColor,
    },
    Arrow {
        from: BoardPoint,
        to: BoardPoint,
        #[serde(default)]
        color: HudColor,
    },
    /// `at` is the top-left corner.
    Rect {
        at: BoardPoint,
        w: f32,
        h: f32,
        #[serde(default)]
        label: String,
        #[serde(default)]
        color: HudColor,
    },
    /// `at` is the center; `w`/`h` the full width and height.
    Ellipse {
        at: BoardPoint,
        w: f32,
        h: f32,
        #[serde(default)]
        label: String,
        #[serde(default)]
        color: HudColor,
    },
    /// A freehand stroke through these points.
    Path {
        points: Vec<BoardPoint>,
        #[serde(default)]
        color: HudColor,
    },
}

fn default_text_size() -> f32 {
    22.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkShape {
    /// A pulsing ring around a spot.
    Ring,
    /// A box around an area.
    Box,
    /// An arrow pointing at a spot.
    Arrow,
    /// Just a callout label.
    Label,
}

/// A marker pinned to a spot on the screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HudMark {
    /// Set by the agent.
    #[serde(default)]
    pub id: u32,
    pub shape: MarkShape,
    /// Center (ring, arrow, label) or top-left corner (box), as screen fractions.
    pub x: f32,
    pub y: f32,
    /// For boxes: size as screen fractions.
    #[serde(default)]
    pub w: f32,
    #[serde(default)]
    pub h: f32,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub color: HudColor,
    /// Fade after this many seconds; 0 = stay until cleared.
    #[serde(default)]
    pub seconds: u32,
}

/// What Claude's pointer just did, for the HUD's ghost cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerAction {
    Move,
    Click,
    DoubleClick,
    RightClick,
    MiddleClick,
    Drag,
    Scroll,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HudOp {
    /// Show the HUD (if hidden) with this status line ("" keeps the current one).
    Show { status: String },
    /// Claude is done: the HUD goes back to its quiet look (it stays on screen, notes and all).
    Hide,
    /// Clear everything: notepad, plan, whiteboard, markers.
    Reset,
    Notepad { mode: NoteMode, #[serde(default)] text: String },
    /// Replace the plan.
    Plan { steps: Vec<PlanStep> },
    /// Draw on the whiteboard (after clearing it, if `clear`).
    Board { #[serde(default)] clear: bool, #[serde(default)] shapes: Vec<BoardShape> },
    Mark { mark: HudMark },
    /// Remove one marker, or all of them (`id` = 0).
    ClearMarks { #[serde(default)] id: u32 },
    /// Claude's pointer moved or clicked here (`to` for drags), as screen fractions.
    Pointer { x: f32, y: f32, action: PointerAction, #[serde(default)] to: Option<(f32, f32)> },
    /// Something Claude just did on this computer (typing, opening an app), for the HUD's
    /// activity feed. Not kept.
    Activity { text: String },
    /// A small card for a background agent working on this computer (Muse): what it's doing
    /// now, in a sentence or two, and its goals for the session. Shows on its own, without
    /// Claude's frame and status bar. `done` shows the last word for a little while, then it goes.
    Card {
        key: String,
        title: String,
        text: String,
        #[serde(default)]
        done: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        goals: Vec<PlanStep>,
    },
    /// Turn the HUD on or off on this computer (from the phone; never Claude). Off hides it and
    /// keeps it hidden, and messages use the system dialog, until it's turned on again.
    SetEnabled { on: bool },
    /// Just read the state back.
    Read,
}

/// Everything on the HUD.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HudState {
    /// On screen (it is whenever it's switched on and allowed here).
    pub visible: bool,
    /// Claude is working with it right now (the lit-up look).
    #[serde(default)]
    pub working: bool,
    pub status: String,
    /// Who's driving ("Claude", "Claude (agent: …)").
    pub by: String,
    pub notepad: String,
    pub plan: Vec<PlanStep>,
    pub board: Vec<BoardShape>,
    pub marks: Vec<HudMark>,
    /// Unix ms of the last change.
    pub updated_ms: u64,
    /// Turned off from the phone: nothing shows until it's turned back on.
    #[serde(default)]
    pub off: bool,
}

fn fraction(v: f32) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

fn on_board(p: &BoardPoint) -> bool {
    p.x.is_finite() && p.y.is_finite() && (0.0..=BOARD_W).contains(&p.x) && (0.0..=BOARD_H).contains(&p.y)
}

fn size_ok(w: f32, h: f32) -> bool {
    w.is_finite() && h.is_finite() && (0.0..=BOARD_W).contains(&w) && (0.0..=BOARD_H).contains(&h)
}

fn text_ok(text: &str, max: usize) -> bool {
    text.chars().count() <= max
}

impl BoardShape {
    pub fn validate(&self) -> Result<(), String> {
        let bad = |what: &str| Err(format!("whiteboard {what} is off the board or too big"));
        match self {
            BoardShape::Text { at, text, size, .. } => {
                if !on_board(at) {
                    return bad("text");
                }
                if text.trim().is_empty() || !text_ok(text, MAX_SHAPE_TEXT) {
                    return Err(format!("whiteboard text must be 1–{MAX_SHAPE_TEXT} characters"));
                }
                if !(size.is_finite() && (8.0..=80.0).contains(size)) {
                    return Err("text size must be 8–80".into());
                }
                Ok(())
            }
            BoardShape::Line { from, to, .. } | BoardShape::Arrow { from, to, .. } => {
                if on_board(from) && on_board(to) { Ok(()) } else { bad("line") }
            }
            BoardShape::Rect { at, w, h, label, .. } | BoardShape::Ellipse { at, w, h, label, .. } => {
                if !on_board(at) || !size_ok(*w, *h) {
                    return bad("shape");
                }
                if !text_ok(label, MAX_SHAPE_TEXT) {
                    return Err("that label is too long".into());
                }
                Ok(())
            }
            BoardShape::Path { points, .. } => {
                if points.len() < 2 || points.len() > MAX_PATH_POINTS {
                    return Err(format!("a stroke needs 2–{MAX_PATH_POINTS} points"));
                }
                if points.iter().all(on_board) { Ok(()) } else { bad("stroke") }
            }
        }
    }
}

impl HudMark {
    pub fn validate(&self) -> Result<(), String> {
        if !fraction(self.x) || !fraction(self.y) {
            return Err("that marker is off the screen".into());
        }
        if self.shape == MarkShape::Box && !(fraction(self.w) && fraction(self.h) && self.w > 0.0 && self.h > 0.0) {
            return Err("a box needs a width and height on the screen".into());
        }
        if !text_ok(&self.text, MAX_MARK_TEXT) {
            return Err(format!("keep marker text under {MAX_MARK_TEXT} characters"));
        }
        if self.shape == MarkShape::Label && self.text.trim().is_empty() {
            return Err("a label needs text".into());
        }
        if self.seconds > MAX_MARK_SECS {
            return Err(format!("markers last at most {MAX_MARK_SECS} seconds"));
        }
        Ok(())
    }
}

impl HudOp {
    /// Ops only the phone may send (Claude can't turn its HUD back on).
    pub fn phone_only(&self) -> bool {
        matches!(self, HudOp::SetEnabled { .. })
    }

    /// Reject nonsense before anything is drawn. Both the hub and the agent check this.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            HudOp::Show { status } if !text_ok(status, MAX_STATUS) => Err(format!("keep the status under {MAX_STATUS} characters")),
            HudOp::Notepad { mode: NoteMode::Replace | NoteMode::Append, text } if !text_ok(text, MAX_NOTEPAD) => {
                Err(format!("the notepad holds {MAX_NOTEPAD} characters"))
            }
            HudOp::Plan { steps } => {
                if steps.len() > MAX_PLAN_STEPS {
                    return Err(format!("a plan has at most {MAX_PLAN_STEPS} steps"));
                }
                if steps.iter().any(|s| s.text.trim().is_empty() || !text_ok(&s.text, MAX_STEP)) {
                    return Err(format!("each step needs 1–{MAX_STEP} characters"));
                }
                Ok(())
            }
            HudOp::Board { shapes, .. } => {
                if shapes.len() > MAX_SHAPES {
                    return Err(format!("at most {MAX_SHAPES} shapes at once"));
                }
                shapes.iter().try_for_each(BoardShape::validate)
            }
            HudOp::Mark { mark } => mark.validate(),
            HudOp::Card { key, title, text, goals, .. } => {
                let key_ok = !key.is_empty() && key.len() <= MAX_CARD_KEY && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
                if !key_ok {
                    Err("a card key is 1–32 letters, digits, - or _".into())
                } else if title.trim().is_empty() || !text_ok(title, MAX_CARD_TITLE) || !text_ok(text, MAX_CARD_TEXT) {
                    Err("that card's title or text is empty or too long".into())
                } else if goals.len() > MAX_PLAN_STEPS || goals.iter().any(|s| s.text.trim().is_empty() || !text_ok(&s.text, MAX_STEP)) {
                    Err(format!("a card has at most {MAX_PLAN_STEPS} goals of 1–{MAX_STEP} characters"))
                } else {
                    Ok(())
                }
            }
            HudOp::Activity { text } if text.trim().is_empty() || !text_ok(text, MAX_ACTIVITY) => {
                Err(format!("activity text must be 1–{MAX_ACTIVITY} characters"))
            }
            HudOp::Pointer { x, y, to, .. } => {
                let ok = fraction(*x) && fraction(*y) && to.is_none_or(|(a, b)| fraction(a) && fraction(b));
                if ok { Ok(()) } else { Err("that pointer position is off the screen".into()) }
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shape() {
        let op: HudOp = serde_json::from_str(r#"{"op":"notepad","mode":"append","text":"hi"}"#).unwrap();
        assert_eq!(op, HudOp::Notepad { mode: NoteMode::Append, text: "hi".into() });
        let op: HudOp = serde_json::from_str(
            r#"{"op":"board","shapes":[{"kind":"arrow","from":{"x":1,"y":2},"to":{"x":300,"y":200},"color":"amber"}]}"#,
        )
        .unwrap();
        assert!(op.validate().is_ok());
        let op: HudOp = serde_json::from_str(r#"{"op":"mark","mark":{"shape":"ring","x":0.5,"y":0.5}}"#).unwrap();
        assert!(op.validate().is_ok());
    }

    #[test]
    fn validation() {
        let mark = |shape, x, w| HudOp::Mark { mark: HudMark { id: 0, shape, x, y: 0.2, w, h: w, text: "here".into(), color: HudColor::Red, seconds: 5 } };
        assert!(mark(MarkShape::Ring, 0.4, 0.0).validate().is_ok());
        assert!(mark(MarkShape::Ring, 1.4, 0.0).validate().is_err());
        assert!(mark(MarkShape::Box, 0.4, 0.0).validate().is_err(), "a box needs a size");
        assert!(mark(MarkShape::Box, 0.4, 0.1).validate().is_ok());
        let p = |x, y| BoardPoint { x, y };
        let shape = |s| HudOp::Board { clear: false, shapes: vec![s] };
        assert!(shape(BoardShape::Line { from: p(0.0, 0.0), to: p(1000.0, 600.0), color: HudColor::Cyan }).validate().is_ok());
        assert!(shape(BoardShape::Line { from: p(0.0, 0.0), to: p(1001.0, 0.0), color: HudColor::Cyan }).validate().is_err());
        assert!(shape(BoardShape::Path { points: vec![p(1.0, 1.0)], color: HudColor::Cyan }).validate().is_err());
        assert!(shape(BoardShape::Text { at: p(5.0, 5.0), text: " ".into(), size: 20.0, color: HudColor::Cyan }).validate().is_err());
        assert!(HudOp::Plan { steps: vec![PlanStep { text: "".into(), status: StepStatus::Todo }] }.validate().is_err());
        assert!(HudOp::Notepad { mode: NoteMode::Replace, text: "x".repeat(MAX_NOTEPAD + 1) }.validate().is_err());
        assert!(HudOp::Notepad { mode: NoteMode::Clear, text: String::new() }.validate().is_ok());
        assert!(HudOp::Pointer { x: 0.5, y: 0.5, action: PointerAction::Drag, to: Some((0.6, f32::NAN)) }.validate().is_err());
        let card = |key: &str, title: &str| HudOp::Card { key: key.into(), title: title.into(), text: "thinking".into(), done: false, goals: vec![] };
        assert!(card("muse", "Muse").validate().is_ok());
        let goal = |text: &str| PlanStep { text: text.into(), status: StepStatus::Doing };
        let with = |goals: Vec<PlanStep>| HudOp::Card { key: "muse".into(), title: "Muse".into(), text: "x".into(), done: false, goals };
        assert!(with(vec![goal("Read the inbox")]).validate().is_ok());
        assert!(with(vec![goal(" ")]).validate().is_err());
        assert!(with((0..=MAX_PLAN_STEPS).map(|_| goal("a")).collect()).validate().is_err());
        assert!(card("mu se", "Muse").validate().is_err());
        assert!(card("muse", " ").validate().is_err());
        assert!(HudOp::SetEnabled { on: false }.phone_only() && !card("muse", "Muse").phone_only());
    }
}

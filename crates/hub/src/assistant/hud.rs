//! Claude's mouse, and its HUD on the workstation's screen (notepad, plan, whiteboard, markers).
//!
//! Screen positions are pixels in Claude's latest screenshot of that workstation; they're turned
//! into fractions of the screen (what the agent and the HUD use) with that screenshot's size.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use wsm_protocol::hud::{
    BOARD_H, BOARD_W, BoardPoint, BoardShape, HudColor, HudMark, HudOp, HudState, MarkShape, NoteMode, PlanStep,
    PointerAction, StepStatus,
};
use wsm_protocol::{AgentToHub, ButtonAction, HubToAgent, InputEvent, MouseButton, WorkstationView};

use super::{Ctx, QUICK, ToolOut, json_text, n, one_of, s};
use crate::state::ToAgent;

pub(super) const TOOL_NAMES: &[&str] = &["mouse", "hud_status", "hud_notepad", "hud_plan", "hud_whiteboard", "hud_mark", "hud_clear", "hud_read"];

const COLORS: &[&str] = &["cyan", "violet", "green", "amber", "red", "white"];

/// Size of Claude's latest screenshot per workstation id.
static SHOTS: LazyLock<Mutex<HashMap<String, (u32, u32)>>> = LazyLock::new(Mutex::default);

pub(super) fn remember_screenshot(workstation_id: &str, width: u32, height: u32) {
    SHOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(workstation_id.to_string(), (width.max(1), height.max(1)));
}

fn shot(w: &WorkstationView) -> Result<(u32, u32), String> {
    SHOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&w.info.id)
        .copied()
        .ok_or_else(|| format!("take a screenshot of {} first: positions are pixels in your latest screenshot", w.info.name))
}

/// A pixel in the latest screenshot → a fraction of the screen.
fn to_screen(w: &WorkstationView, x: &Value, y: &Value) -> Result<(f32, f32), String> {
    let (sw, sh) = shot(w)?;
    let (x, y) = (x.as_f64().ok_or("x must be a number")?, y.as_f64().ok_or("y must be a number")?);
    if !(0.0..=f64::from(sw)).contains(&x) || !(0.0..=f64::from(sh)).contains(&y) {
        return Err(format!("({x}, {y}) is outside the {sw}×{sh} screenshot"));
    }
    let fx = ((x + 0.5) / f64::from(sw)).clamp(0.0, 1.0) as f32;
    let fy = ((y + 0.5) / f64::from(sh)).clamp(0.0, 1.0) as f32;
    Ok((fx, fy))
}

/// A size in screenshot pixels → fractions.
fn to_screen_size(w: &WorkstationView, width: &Value, height: &Value) -> Result<(f32, f32), String> {
    let (sw, sh) = shot(w)?;
    let (a, b) = (width.as_f64().unwrap_or(0.0), height.as_f64().unwrap_or(0.0));
    Ok(((a / f64::from(sw)).clamp(0.0, 1.0) as f32, (b / f64::from(sh)).clamp(0.0, 1.0) as f32))
}

fn color(v: &Value) -> HudColor {
    serde_json::from_value(v.clone()).unwrap_or_default()
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

// ------------------------------------------------------------------------------------------------
// Tool schemas
// ------------------------------------------------------------------------------------------------

pub(super) const MOUSE: &str = "Use the workstation's mouse: move, click, double-click, right-click, middle-click, drag or scroll at a spot. x and y are pixels in your latest screenshot of that workstation (take one first, and again after acting to see the result). If Claude's HUD is allowed there, a person watching sees your pointer glide there and each click ripple.";

pub(super) fn mouse_props() -> Vec<(&'static str, Value)> {
    vec![
        ("action", one_of(&["move", "click", "double_click", "right_click", "middle_click", "drag", "scroll"], "What to do.")),
        ("x", n("Pixel x in your latest screenshot.")),
        ("y", n("Pixel y in your latest screenshot.")),
        ("to_x", n("For drag: where to let go (pixel x). Otherwise 0.")),
        ("to_y", n("For drag: where to let go (pixel y). Otherwise 0.")),
        ("scroll", n("For scroll: notches, positive = down, negative = up (1–30). Otherwise 0.")),
    ]
}

pub(super) const STATUS: &str = "Set the status line on Claude's HUD (\"Opening Display settings\"); this lights the HUD up to show you're working. With done=true, you're finished: it goes back to its quiet look, keeping your notepad, plan and whiteboard on screen. The HUD is a see-through overlay that's always on that computer's screen for whoever is there: it never takes clicks and your screenshots leave it out. It also goes quiet by itself a few minutes after your last request.";

pub(super) fn status_props() -> Vec<(&'static str, Value)> {
    vec![
        ("status", s("Under 200 characters; \"\" keeps the current one.")),
        ("done", json!({"type": "boolean", "description": "You're finished: back to the quiet look (notes stay)."})),
    ]
}

pub(super) const NOTEPAD: &str = "Write on the HUD's notepad: your scratch space while you work (what you found, values to remember, what's left). People watching see it, and you can read it back with hud_read. Lines starting with # are headings, - bullets, [ ] / [x] checkboxes.";

pub(super) fn notepad_props() -> Vec<(&'static str, Value)> {
    vec![
        ("mode", one_of(&["append", "replace", "clear"], "Add lines at the end, replace everything, or clear it.")),
        ("text", s("The text (\"\" for clear). The notepad holds 8000 characters; when appending past that, the oldest text goes.")),
    ]
}

pub(super) const PLAN: &str = "Set the plan on the HUD: your steps for the job, each todo, doing, done or failed. Send the whole list each time (it replaces the old one); mark the current step doing.";

pub(super) fn plan_props() -> Vec<(&'static str, Value)> {
    vec![(
        "steps",
        json!({
            "type": "array",
            "description": "1–20 steps, in order.",
            "items": {
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "The step, under 200 characters."},
                    "status": {"type": "string", "enum": ["todo", "doing", "done", "failed"]},
                },
                "required": ["text", "status"],
                "additionalProperties": false,
            },
        }),
    )]
}

pub(super) const WHITEBOARD: &str = "Draw on the HUD's whiteboard, a 1000×600 grid (x right, y down): sketch a layout, a flow, a diagram of what you found. Shapes are added to what's there unless clear is true.";

pub(super) fn whiteboard_props() -> Vec<(&'static str, Value)> {
    vec![
        ("clear", json!({"type": "boolean", "description": "Wipe the board first."})),
        (
            "shapes",
            json!({
                "type": "array",
                "description": "Up to 300 shapes.",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": {"type": "string", "enum": ["text", "line", "arrow", "rect", "ellipse", "path"]},
                        "x": {"type": "number", "description": "text: left; line/arrow: start; rect: left; ellipse: center x."},
                        "y": {"type": "number", "description": "text: top; line/arrow: start; rect: top; ellipse: center y."},
                        "x2": {"type": "number", "description": "line/arrow: end x."},
                        "y2": {"type": "number", "description": "line/arrow: end y."},
                        "w": {"type": "number", "description": "rect/ellipse: width."},
                        "h": {"type": "number", "description": "rect/ellipse: height."},
                        "text": {"type": "string", "description": "text: the words; rect/ellipse: an optional label inside."},
                        "size": {"type": "number", "description": "text: font size 8–80 (default 28)."},
                        "points": {"type": "array", "items": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}, "description": "path: [[x, y], …] (2–400 points)."},
                        "color": {"type": "string", "enum": COLORS},
                    },
                    "required": ["kind"],
                    "additionalProperties": false,
                },
            }),
        ),
    ]
}

pub(super) const MARK: &str = "Pin a marker on the workstation's screen for people watching: a pulsing ring around a spot, a box around an area, an arrow pointing at a spot, or a text label. Positions are pixels in your latest screenshot. Your own screenshots don't show markers.";

pub(super) fn mark_props() -> Vec<(&'static str, Value)> {
    vec![
        ("shape", one_of(&["ring", "box", "arrow", "label"], "What to draw.")),
        ("x", n("Pixel x: the spot (ring, arrow, label) or the box's left edge.")),
        ("y", n("Pixel y: the spot, or the box's top edge.")),
        ("width", n("For box: width in pixels. Otherwise 0.")),
        ("height", n("For box: height in pixels. Otherwise 0.")),
        ("text", s("A short caption (required for label, else optional, \"\" for none).")),
        ("color", one_of(COLORS, "Its color.")),
        ("seconds", n("Fade after this many seconds (1–3600), or 0 to keep it until hud_clear.")),
    ]
}

pub(super) const CLEAR: &str = "Clear part of the HUD: the markers, notepad, plan, whiteboard, or everything.";

pub(super) fn clear_props() -> Vec<(&'static str, Value)> {
    vec![("what", one_of(&["marks", "notepad", "plan", "whiteboard", "everything"], "What to clear."))]
}

pub(super) const READ: &str = "Read the HUD back: your notepad, plan, whiteboard shapes and markers, and whether it's showing.";

/// How Claude should use its HUD, for the briefing (only when some workstation allows it).
pub(super) fn guidance(workstations: &[String], in_agent: bool) -> String {
    let mut g = format!(
        "Claude's HUD is always on the screen of {}: a see-through overlay for whoever is at that computer (your own \
screenshots leave it out, and it never takes clicks). It shows your notepad, plan and whiteboard, and lights up while you \
work. Use it heavily whenever you do anything on one of those computers, even small tasks:\n\
- Start with hud_status (a short status; this lights it up). For anything with more than one step, set hud_plan right \
away and keep it current (the step you're on doing, finished ones done). Update the status as you go.\n\
- Draw a diagram with hud_whiteboard by default: the route through an app, a layout, what you found and how it \
connects. Skip diagrams only if the user said not to (for example they're away from the computer, or asked for no \
diagrams); check your notes for that too.\n\
- Put findings, values and what's left in hud_notepad, and always when the user asks for notes; draw whenever they ask \
for a drawing. Point at things on screen with hud_mark.\n\
- The user can write on the notepad too (they click into it and type). Before replacing or clearing it, hud_read it \
first so you don't wipe out their notes; when they mention their notes, that's where they are.\n\
- Starting a new task, clear what's left from an old one (hud_clear). When you're finished, hud_status done=true: it \
goes quiet and your notes stay up for the user.\n\
- Every tool you use on that computer (looking and acting: the mouse, typing, keys, apps, links, files) shows on its \
activity feed by itself.\n\
- If it's switched off from the phone, just work without it.\n",
        workstations.join(", ")
    );
    if !in_agent {
        g.push_str("- When you hand work on one of those computers to an agent, tell it in the task whether the user wants diagrams.\n");
    }
    g
}

/// What the HUD's activity feed says when Claude does something to a computer (other than the
/// mouse, which has its own animation). `None` for looking-only tools.
pub(super) fn activity_text(name: &str, input: &Value) -> Option<String> {
    let str_of = |k: &str| input[k].as_str().unwrap_or("").trim().to_string();
    Some(match name {
        // Never echo what's typed: it may be going into a password box.
        "type_text" => format!("Typing {} characters", str_of("text").chars().count()),
        "press_keys" => {
            let mods: Vec<String> = input["modifiers"]
                .as_array()
                .map(|m| m.iter().filter_map(|v| v.as_str()).map(|s| s[..1].to_uppercase() + &s[1..]).collect())
                .unwrap_or_default();
            let key = str_of("key");
            let key = if key.chars().count() == 1 { key.to_uppercase() } else { key.replace('_', " ") };
            let combo: Vec<String> = mods.into_iter().chain((!key.is_empty()).then_some(key)).collect();
            format!("Pressing {}", combo.join("+"))
        }
        "open_app" => "Opening an app".into(),
        "open_url" => {
            let url = str_of("url");
            let host = url.split("://").nth(1).unwrap_or(&url).split(['/', '?', '#']).next().unwrap_or("").to_string();
            format!("Opening {}", if host.is_empty() { "a link".into() } else { host })
        }
        "show_message" => "Showing a message".into(),
        "set_clipboard" => "Setting the clipboard".into(),
        "media" => format!("Media: {}", str_of("action").replace('_', " ")),
        "set_volume" => format!("Volume to {}%", input["percent"].as_i64().unwrap_or(0).clamp(0, 100)),
        "run_saved_command" => format!("Running “{}”", str_of("name")),
        "end_process" => "Ending a process".into(),
        "service_action" => match str_of("action").as_str() {
            "start" => "Starting a service".into(),
            "stop" => "Stopping a service".into(),
            _ => "Restarting a service".into(),
        },
        "write_text_file" => "Saving a file".into(),
        _ => return None,
    })
}

// ------------------------------------------------------------------------------------------------
// Calls
// ------------------------------------------------------------------------------------------------

/// Is Claude's HUD allowed on this workstation?
fn hud_allowed(w: &WorkstationView) -> bool {
    w.capabilities.hud.ai_can_write()
}

async fn hud(ctx: &Ctx, w: &WorkstationView, op: HudOp) -> Result<HudState, String> {
    op.validate()?;
    match ctx.agent(w, |request_id| HubToAgent::Hud { request_id, op, requested_by: ctx.by.clone() }, QUICK).await? {
        AgentToHub::HudResult { result, .. } => result,
        _ => Err("unexpected answer".into()),
    }
}

/// Update the HUD on the side (Claude's pointer, a status), if it's allowed; failures don't matter.
pub(super) fn hud_quietly(ctx: &Ctx, w: &WorkstationView, op: HudOp) {
    if !hud_allowed(w) || op.validate().is_err() {
        return;
    }
    let (hub, id, by) = (ctx.hub.clone(), w.info.id.clone(), ctx.by.clone());
    tokio::spawn(async move {
        let msg = |request_id| HubToAgent::Assisted { inner: Box::new(HubToAgent::Hud { request_id, op, requested_by: by }) };
        if let Err(e) = hub.request_with_timeout(&id, msg, QUICK).await {
            tracing::debug!("HUD update not delivered: {e:?}");
        }
    });
}

/// Input events without an entry in the question's list of actions.
async fn send_input(ctx: &Ctx, w: &WorkstationView, events: Vec<InputEvent>) -> Result<(), String> {
    wsm_protocol::input::validate_batch(&events)?;
    let msg = HubToAgent::Assisted { inner: Box::new(HubToAgent::Input { events, requested_by: Some(ctx.by.clone()) }) };
    ctx.hub.send_to_agent(&w.info.id, ToAgent::Json(msg)).await.map_err(|_| format!("{} is offline", w.info.name))
}

fn summary(st: &HudState) -> String {
    let done = st.plan.iter().filter(|s| s.status == StepStatus::Done).count();
    format!(
        "HUD {}: status “{}”, plan {done}/{} done, notepad {} characters, whiteboard {} shapes, {} markers.",
        if st.off {
            "switched off from the phone (keep working without it; your notes are still kept)"
        } else if st.working {
            "lit up"
        } else if st.visible {
            "quiet (on screen)"
        } else {
            "not on screen"
        },
        st.status,
        st.plan.len(),
        st.notepad.chars().count(),
        st.board.len(),
        st.marks.len()
    )
}

pub(super) async fn call(ctx: &Ctx, name: &str, input: &Value, w: &WorkstationView) -> Result<ToolOut, String> {
    let ws = &w.info.name;
    let str_of = |k: &str| input[k].as_str().unwrap_or("").trim().to_string();
    match name {
        "mouse" => mouse(ctx, input, w).await,
        "hud_status" => {
            let done = input["done"].as_bool().unwrap_or(false) || input["hide"].as_bool().unwrap_or(false);
            let op = if done { HudOp::Hide } else { HudOp::Show { status: str_of("status") } };
            let st = hud(ctx, w, op).await?;
            if done {
                ctx.did(format!("Finished on {ws}'s HUD"));
            }
            Ok(ToolOut::Text(summary(&st)))
        }
        "hud_notepad" => {
            let mode = match str_of("mode").as_str() {
                "replace" => NoteMode::Replace,
                "clear" => NoteMode::Clear,
                _ => NoteMode::Append,
            };
            let text = input["text"].as_str().unwrap_or("").to_string();
            Ok(ToolOut::Text(summary(&hud(ctx, w, HudOp::Notepad { mode, text }).await?)))
        }
        "hud_plan" => {
            let steps = input["steps"]
                .as_array()
                .ok_or("steps must be a list")?
                .iter()
                .map(|s| PlanStep {
                    text: s["text"].as_str().unwrap_or("").trim().to_string(),
                    status: serde_json::from_value(s["status"].clone()).unwrap_or_default(),
                })
                .collect();
            Ok(ToolOut::Text(summary(&hud(ctx, w, HudOp::Plan { steps }).await?)))
        }
        "hud_whiteboard" => {
            let shapes = input["shapes"].as_array().map(|a| a.iter().map(board_shape).collect::<Result<Vec<_>, _>>()).transpose()?.unwrap_or_default();
            let clear = input["clear"].as_bool().unwrap_or(false);
            Ok(ToolOut::Text(summary(&hud(ctx, w, HudOp::Board { clear, shapes }).await?)))
        }
        "hud_mark" => {
            let shape = match str_of("shape").as_str() {
                "box" => MarkShape::Box,
                "arrow" => MarkShape::Arrow,
                "label" => MarkShape::Label,
                _ => MarkShape::Ring,
            };
            let (x, y) = to_screen(w, &input["x"], &input["y"])?;
            let (mw, mh) = if shape == MarkShape::Box { to_screen_size(w, &input["width"], &input["height"])? } else { (0.0, 0.0) };
            let seconds = u32::try_from(input["seconds"].as_i64().unwrap_or(0).clamp(0, 3600)).unwrap_or(0);
            let mark = HudMark { id: 0, shape, x, y, w: mw, h: mh, text: str_of("text"), color: color(&input["color"]), seconds };
            let st = hud(ctx, w, HudOp::Mark { mark }).await?;
            let id = st.marks.last().map(|m| m.id).unwrap_or(0);
            Ok(ToolOut::Text(format!("Marker {id} is up. {}", summary(&st))))
        }
        "hud_clear" => {
            let op = match str_of("what").as_str() {
                "marks" => HudOp::ClearMarks { id: 0 },
                "notepad" => HudOp::Notepad { mode: NoteMode::Clear, text: String::new() },
                "plan" => HudOp::Plan { steps: vec![] },
                "whiteboard" => HudOp::Board { clear: true, shapes: vec![] },
                _ => HudOp::Reset,
            };
            Ok(ToolOut::Text(summary(&hud(ctx, w, op).await?)))
        }
        "hud_read" => {
            let st = hud(ctx, w, HudOp::Read).await?;
            // Markers back in screenshot pixels, when we know the screenshot's size.
            let size = shot(w).ok();
            let marks: Vec<Value> = st
                .marks
                .iter()
                .map(|m| {
                    let px = |f: f32, d: u32| (f64::from(f) * f64::from(d)).round();
                    match size {
                        Some((sw, sh)) => json!({"id": m.id, "shape": m.shape, "x": px(m.x, sw), "y": px(m.y, sh), "width": px(m.w, sw), "height": px(m.h, sh), "text": m.text}),
                        None => json!({"id": m.id, "shape": m.shape, "text": m.text}),
                    }
                })
                .collect();
            Ok(ToolOut::Text(json_text(&json!({
                "on_screen": st.visible,
                "lit_up": st.working,
                "switched_off": st.off,
                "status": st.status,
                "notepad": st.notepad,
                "plan": st.plan,
                "whiteboard": st.board,
                "markers": marks,
            }))))
        }
        other => Err(format!("unknown tool {other}")),
    }
}

fn board_shape(v: &Value) -> Result<BoardShape, String> {
    let p = |x: &str, y: &str| BoardPoint { x: num(&v[x]) as f32, y: num(&v[y]) as f32 };
    let color = color(&v["color"]);
    let text = v["text"].as_str().unwrap_or("").to_string();
    let (w, h) = (num(&v["w"]) as f32, num(&v["h"]) as f32);
    let shape = match v["kind"].as_str().unwrap_or("") {
        "text" => BoardShape::Text { at: p("x", "y"), text, size: v["size"].as_f64().map_or(28.0, |s| s as f32), color },
        "line" => BoardShape::Line { from: p("x", "y"), to: p("x2", "y2"), color },
        "arrow" => BoardShape::Arrow { from: p("x", "y"), to: p("x2", "y2"), color },
        "rect" => BoardShape::Rect { at: p("x", "y"), w, h, label: text, color },
        "ellipse" => BoardShape::Ellipse { at: p("x", "y"), w, h, label: text, color },
        "path" => BoardShape::Path {
            points: v["points"]
                .as_array()
                .ok_or("a path needs points")?
                .iter()
                .map(|pt| BoardPoint { x: num(&pt[0]) as f32, y: num(&pt[1]) as f32 })
                .collect(),
            color,
        },
        other => return Err(format!("unknown shape kind '{other}'")),
    };
    shape.validate().map_err(|e| format!("{e} (the board is {BOARD_W}×{BOARD_H})"))?;
    Ok(shape)
}

async fn mouse(ctx: &Ctx, input: &Value, w: &WorkstationView) -> Result<ToolOut, String> {
    let ws = &w.info.name;
    let action = input["action"].as_str().unwrap_or("");
    let (x, y) = to_screen(w, &input["x"], &input["y"])?;
    let at = format!("({}, {})", num(&input["x"]).round(), num(&input["y"]).round());
    let click = |button, action| InputEvent::Button { button, action };
    let mut to = None;
    let (pointer, what) = match action {
        "move" => {
            send_input(ctx, w, vec![InputEvent::MoveAbs { x, y }]).await?;
            (PointerAction::Move, format!("Moved the pointer to {at}"))
        }
        "click" | "double_click" | "right_click" | "middle_click" => {
            let (event, pointer, verb) = match action {
                "click" => (click(MouseButton::Left, ButtonAction::Click), PointerAction::Click, "Clicked"),
                "double_click" => (click(MouseButton::Left, ButtonAction::Double), PointerAction::DoubleClick, "Double-clicked"),
                "right_click" => (click(MouseButton::Right, ButtonAction::Click), PointerAction::RightClick, "Right-clicked"),
                _ => (click(MouseButton::Middle, ButtonAction::Click), PointerAction::MiddleClick, "Middle-clicked"),
            };
            send_input(ctx, w, vec![InputEvent::MoveAbs { x, y }, event]).await?;
            (pointer, format!("{verb} at {at}"))
        }
        "drag" => {
            let (tx, ty) = to_screen(w, &input["to_x"], &input["to_y"])?;
            // Apps want time between press, moves and release, or they don't see a drag.
            send_input(ctx, w, vec![InputEvent::MoveAbs { x, y }, click(MouseButton::Left, ButtonAction::Down)]).await?;
            tokio::time::sleep(Duration::from_millis(80)).await;
            const STEPS: u16 = 12;
            for i in 1..=STEPS {
                let t = f32::from(i) / f32::from(STEPS);
                send_input(ctx, w, vec![InputEvent::MoveAbs { x: x + (tx - x) * t, y: y + (ty - y) * t }]).await?;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
            send_input(ctx, w, vec![click(MouseButton::Left, ButtonAction::Up)]).await?;
            to = Some((tx, ty));
            (PointerAction::Drag, format!("Dragged from {at} to ({}, {})", num(&input["to_x"]).round(), num(&input["to_y"]).round()))
        }
        "scroll" => {
            let notches = input["scroll"].as_i64().unwrap_or(0).clamp(-30, 30) as i32;
            if notches == 0 {
                return Err("say how far to scroll (1–30 notches, negative = up)".into());
            }
            send_input(ctx, w, vec![InputEvent::MoveAbs { x, y }, InputEvent::Scroll { dx: 0, dy: notches }]).await?;
            // The HUD only needs to know which way.
            to = Some((x, if notches < 0 { 0.0 } else { 1.0 }));
            (PointerAction::Scroll, format!("Scrolled {} {} at {at}", notches.abs(), if notches < 0 { "up" } else { "down" }))
        }
        other => return Err(format!("unknown mouse action '{other}'")),
    };
    ctx.did(format!("{what} on {ws}"));
    hud_quietly(ctx, w, HudOp::Pointer { x, y, action: pointer, to });
    Ok(ToolOut::Text(format!("{what}. Take a screenshot to see the result.")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_lines() {
        assert_eq!(activity_text("press_keys", &json!({"key": "s", "modifiers": ["ctrl", "shift"]})).unwrap(), "Pressing Ctrl+Shift+S");
        assert_eq!(activity_text("press_keys", &json!({"key": "page_down", "modifiers": []})).unwrap(), "Pressing page down");
        assert_eq!(activity_text("type_text", &json!({"text": "hunter2"})).unwrap(), "Typing 7 characters");
        assert_eq!(activity_text("open_url", &json!({"url": "https://example.com/a?b"})).unwrap(), "Opening example.com");
        assert_eq!(activity_text("service_action", &json!({"action": "stop"})).unwrap(), "Stopping a service");
        assert_eq!(activity_text("service_action", &json!({"action": "restart"})).unwrap(), "Restarting a service");
        assert!(activity_text("screenshot", &json!({})).is_none());
    }

    #[test]
    fn whiteboard_shapes_from_tool_input() {
        let s = board_shape(&json!({"kind": "arrow", "x": 10, "y": 20, "x2": 300, "y2": 200, "color": "amber"})).unwrap();
        assert_eq!(s, BoardShape::Arrow { from: BoardPoint { x: 10.0, y: 20.0 }, to: BoardPoint { x: 300.0, y: 200.0 }, color: HudColor::Amber });
        let s = board_shape(&json!({"kind": "text", "x": 5, "y": 5, "text": "hi"})).unwrap();
        assert!(matches!(s, BoardShape::Text { size, .. } if size == 28.0));
        let s = board_shape(&json!({"kind": "path", "points": [[0, 0], [50, 60]]})).unwrap();
        assert!(matches!(s, BoardShape::Path { ref points, .. } if points.len() == 2));
        assert!(board_shape(&json!({"kind": "rect", "x": 900, "y": 10, "w": 2000, "h": 10})).is_err());
        assert!(board_shape(&json!({"kind": "blob"})).is_err());
    }
}

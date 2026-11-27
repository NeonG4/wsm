//! Claude Code → the hub: `wsm claude-hook` runs as a Claude Code hook (UserPromptSubmit, Stop
//! and PermissionRequest) and tells the agent a session started or finished working, so the
//! queue can wait for it ("notify me when Claude is done").
//!
//! In **away mode** (see `claude_remote`) the Stop and PermissionRequest hooks also wait for the
//! phone: "allow this command?", "anything else?". Otherwise they never get in Claude Code's
//! way: they're quick, print nothing, and always exit successfully.
//!
//! `install` / `uninstall` add or remove the hooks in `~/.claude/settings.json`, leaving
//! everything else there as it was.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use serde_json::{Value, json};

/// Recognizes our hook entries (whatever path the exe had).
const MARK: &str = "claude-hook";
const EVENTS: [&str; 3] = ["UserPromptSubmit", "Stop", "PermissionRequest"];
/// Seconds Claude Code gives each hook: holding for the phone needs the most it allows.
fn timeout_for(event: &str) -> u64 {
    if event == "UserPromptSubmit" { 10 } else { 600 }
}
/// How long the hook itself waits for the agent's answer (the agent gives up first).
const ASK_TIMEOUT: Duration = Duration::from_secs(wsm_protocol::claude::ASK_WAIT_SECS + 30);
const MAX_INPUT: u64 = 1024 * 1024;
const MAX_MESSAGE: usize = 300;
/// How much of the end of a transcript to read for the last reply.
const TRANSCRIPT_TAIL: u64 = 256 * 1024;

/// Read the hook's input and pass it on. Never fails (Claude Code shouldn't notice).
pub fn run() {
    let mut input = String::new();
    let _ = std::io::stdin().take(MAX_INPUT).read_to_string(&mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
    if v["hook_event_name"] == "PermissionRequest" {
        if let Some(out) = ask_agent(&v, "permission").and_then(|a| permission_output(&a)) {
            println!("{out}");
        }
        return;
    }
    let Some(event) = event_from(&input) else { return };
    if let Ok(log) = std::env::var("WSM_HOOK_LOG") {
        // For checking the hook runs at all.
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .and_then(|mut f| std::io::Write::write_all(&mut f, format!("{event}\n").as_bytes()));
    }
    let _ = crate::notify::post("/api/claude-event", &event.to_string(), Duration::from_secs(2));
    if v["hook_event_name"] == "Stop"
        && let Some(out) = ask_agent(&v, "reply").and_then(|a| stop_output(&a))
    {
        println!("{out}");
    }
}

/// Ask the agent what to do (it may wait for the phone). `None`: carry on as usual.
fn ask_agent(v: &Value, kind: &str) -> Option<Value> {
    let body = json!({
        "kind": kind,
        "session_id": v["session_id"],
        "cwd": v["cwd"],
        "tool_name": v["tool_name"],
        "tool_input": v["tool_input"],
        "last_message": v["last_assistant_message"].as_str().map(str::to_string)
            .or_else(|| v["transcript_path"].as_str().and_then(last_reply)),
    });
    let answer = crate::notify::post("/api/claude-ask", &body.to_string(), ASK_TIMEOUT).ok()?;
    let answer: Value = serde_json::from_str(&answer).ok()?;
    let a = answer.get("answer")?;
    (!a.is_null()).then(|| a.clone())
}

/// What a PermissionRequest hook prints for the phone's answer.
fn permission_output(answer: &Value) -> Option<String> {
    let decision = match answer["type"].as_str()? {
        "allow" => json!({"behavior": "allow"}),
        "deny" => {
            let why = answer["message"].as_str().unwrap_or("").trim();
            let message = if why.is_empty() { "The user said no from their phone.".to_string() } else { format!("The user said no from their phone: {why}") };
            json!({"behavior": "deny", "message": message})
        }
        _ => return None,
    };
    Some(json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": decision}}).to_string())
}

/// What a Stop hook prints to keep Claude going with the phone's reply.
fn stop_output(answer: &Value) -> Option<String> {
    let text = answer["text"].as_str().filter(|_| answer["type"] == "reply")?.trim();
    (!text.is_empty()).then(|| {
        json!({"decision": "block", "reason": format!("The user replied from their phone (Workstation Manager): {text}")}).to_string()
    })
}

/// What the agent needs from a hook's input: the session, its folder, started or done, and
/// for "done" the start of Claude's reply.
fn event_from(input: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(input).ok()?;
    let state = match v["hook_event_name"].as_str()? {
        "UserPromptSubmit" => "working",
        "Stop" => "done",
        _ => return None,
    };
    let last_message = if state == "done" {
        v["last_assistant_message"]
            .as_str()
            .map(str::to_string)
            .or_else(|| v["transcript_path"].as_str().and_then(last_reply))
            .map(|m| m.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_MESSAGE).collect::<String>())
    } else {
        None
    };
    Some(json!({
        "session_id": v["session_id"].as_str().unwrap_or(""),
        "cwd": v["cwd"].as_str().unwrap_or(""),
        "state": state,
        "last_message": last_message,
    }))
}

/// The text of the last assistant message in a transcript (JSON lines).
fn last_reply(path: &str) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TRANSCRIPT_TAIL))).ok()?;
    let mut tail = String::new();
    f.take(TRANSCRIPT_TAIL).read_to_string(&mut tail).ok()?;
    tail.lines().rev().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find_map(|v| {
        if v["type"] != "assistant" {
            return None;
        }
        let text: Vec<&str> = v["message"]["content"]
            .as_array()?
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect();
        (!text.is_empty()).then(|| text.join(" "))
    })
}

fn settings_path() -> anyhow::Result<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).context("no home folder")?;
    Ok(PathBuf::from(home).join(".claude").join("settings.json"))
}

/// The hook command: this exe, by a path every shell Claude Code might use reads the same way.
fn hook_command() -> anyhow::Result<String> {
    let exe = std::env::current_exe()?.to_string_lossy().replace('\\', "/");
    Ok(format!("\"{exe}\" {MARK}"))
}

fn is_ours(entry: &Value) -> bool {
    entry["hooks"].as_array().is_some_and(|hs| hs.iter().any(|h| h["command"].as_str().is_some_and(|c| c.contains(MARK) && c.contains("wsm"))))
}

fn read_settings() -> anyhow::Result<(PathBuf, Value)> {
    let path = settings_path()?;
    let v = match std::fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => json!({}),
        Ok(text) => serde_json::from_str(&text).with_context(|| format!("{} isn't valid JSON; fix it first", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(v.is_object(), "{} isn't a JSON object", path.display());
    Ok((path, v))
}

fn write_settings(path: &PathBuf, v: &Value) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.wsm-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)? + "\n")?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Take our entries out of the settings; returns whether there were any.
fn strip(v: &mut Value) -> bool {
    let mut found = false;
    if let Some(hooks) = v.get_mut("hooks").and_then(Value::as_object_mut) {
        for event in EVENTS {
            if let Some(list) = hooks.get_mut(event).and_then(Value::as_array_mut) {
                let before = list.len();
                list.retain(|e| !is_ours(e));
                found |= list.len() != before;
                if list.is_empty() {
                    hooks.remove(event);
                }
            }
        }
        if hooks.is_empty() {
            v.as_object_mut().map(|o| o.remove("hooks"));
        }
    }
    found
}

/// Whether the hooks are set up (all of them, pointing at this exe).
pub fn installed() -> bool {
    let (Ok((_, v)), Ok(cmd)) = (read_settings(), hook_command()) else { return false };
    EVENTS.iter().all(|e| {
        v["hooks"][e].as_array().is_some_and(|l| l.iter().any(|entry| entry["hooks"].as_array().is_some_and(|hs| hs.iter().any(|h| h["command"] == cmd.as_str()))))
    })
}

pub fn install() -> anyhow::Result<PathBuf> {
    let (path, mut v) = read_settings()?;
    strip(&mut v); // replaces an older entry (e.g. the exe moved)
    let cmd = hook_command()?;
    let hooks = v.as_object_mut().expect("checked").entry("hooks").or_insert_with(|| json!({}));
    anyhow::ensure!(hooks.is_object(), "\"hooks\" in {} isn't an object", path.display());
    for event in EVENTS {
        let list = hooks.as_object_mut().expect("checked").entry(event).or_insert_with(|| json!([]));
        anyhow::ensure!(list.is_array(), "\"hooks.{event}\" in {} isn't a list", path.display());
        list.as_array_mut().expect("checked").push(json!({"hooks": [{"type": "command", "command": cmd, "timeout": timeout_for(event)}]}));
    }
    write_settings(&path, &v)?;
    Ok(path)
}

pub fn uninstall() -> anyhow::Result<bool> {
    let (path, mut v) = read_settings()?;
    let found = strip(&mut v);
    if found {
        write_settings(&path, &v)?;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_input_becomes_an_event() {
        let start = event_from(r#"{"hook_event_name":"UserPromptSubmit","session_id":"s1","cwd":"C:\\src\\app","prompt":"hi"}"#).unwrap();
        assert_eq!(start, json!({"session_id": "s1", "cwd": "C:\\src\\app", "state": "working", "last_message": null}));
        let done = event_from(r#"{"hook_event_name":"Stop","session_id":"s1","cwd":"/x","last_assistant_message":"All\n\ntests   pass."}"#).unwrap();
        assert_eq!(done["state"], "done");
        assert_eq!(done["last_message"], "All tests pass.");
        assert!(event_from(r#"{"hook_event_name":"PreToolUse"}"#).is_none());
        assert!(event_from("not json").is_none());
    }

    #[test]
    fn answers_become_hook_output() {
        let allow = permission_output(&json!({"type": "allow"})).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&allow).unwrap(), json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "allow"}}}));
        let deny: Value = serde_json::from_str(&permission_output(&json!({"type": "deny", "message": "use pnpm"})).unwrap()).unwrap();
        assert_eq!(deny["hookSpecificOutput"]["decision"]["behavior"], "deny");
        assert!(deny["hookSpecificOutput"]["decision"]["message"].as_str().unwrap().ends_with("use pnpm"));
        assert!(permission_output(&json!({"type": "release"})).is_none());
        let stop: Value = serde_json::from_str(&stop_output(&json!({"type": "reply", "text": "now the docs"})).unwrap()).unwrap();
        assert_eq!(stop["decision"], "block");
        assert!(stop["reason"].as_str().unwrap().ends_with("now the docs"));
        assert!(stop_output(&json!({"type": "allow"})).is_none());
    }

    #[test]
    fn the_last_reply_comes_from_the_transcript() {
        let dir = std::env::temp_dir().join(format!("wsm-hook-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let lines = [
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "old"}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Bash"}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Done, all green."}]}}),
            json!({"type": "user", "message": {"content": "thanks"}}),
        ];
        std::fs::write(&path, lines.iter().map(|l| l.to_string() + "\n").collect::<String>()).unwrap();
        let input = json!({"hook_event_name": "Stop", "session_id": "s", "cwd": "/x", "transcript_path": path.to_string_lossy()}).to_string();
        assert_eq!(event_from(&input).unwrap()["last_message"], "Done, all green.");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn our_entries_come_out_cleanly_and_others_stay() {
        let mut v = json!({
            "model": "opus",
            "hooks": {
                "Stop": [
                    {"hooks": [{"type": "command", "command": "\"C:/x/wsm.exe\" claude-hook"}]},
                    {"hooks": [{"type": "command", "command": "say done"}]}
                ],
                "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "\"C:/x/wsm.exe\" claude-hook"}]}]
            }
        });
        assert!(strip(&mut v));
        assert_eq!(v, json!({"model": "opus", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]}}));
        assert!(!strip(&mut v));
    }
}

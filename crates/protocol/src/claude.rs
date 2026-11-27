//! Claude Code remote: answering its permission prompts and replying to it from the phone.
//!
//! `wsm claude-hook` runs as Claude Code's `PermissionRequest` and `Stop` hooks. While **away
//! mode** is on for the workstation, the hook holds Claude Code and asks the phone instead
//! ("Allow Bash: npm test?", "Claude finished; anything else?"). With away mode off the hooks
//! return straight away, and Claude Code asks in its terminal as usual.

use serde::{Deserialize, Serialize};

/// Longest tool detail / reply excerpt shown on the phone.
pub const MAX_ASK_DETAIL: usize = 600;
/// Longest reply the phone can send Claude Code.
pub const MAX_REPLY: usize = 2000;
/// How long a held hook waits for the phone before letting Claude Code carry on as usual.
/// Below the hooks' 600-second timeout, so Claude Code never kills the hook.
pub const ASK_WAIT_SECS: u64 = 540;
/// Messages kept for a session until its next stop.
pub const MAX_QUEUED_MESSAGES: usize = 5;

/// What a held Claude Code hook is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    /// Claude Code wants to use a tool: allow or deny.
    Permission,
    /// Claude finished a reply: tell it what to do next, or let it stop.
    Reply,
}

/// A Claude Code hook waiting for the phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeAsk {
    /// Made up by the agent; unique on that workstation.
    pub id: String,
    pub kind: AskKind,
    pub session_id: String,
    /// The session's folder.
    pub cwd: String,
    /// Permission: the tool ("Bash", "Edit", "WebFetch"…).
    #[serde(default)]
    pub tool: Option<String>,
    /// Permission: what the tool would do (the command, the file…). Reply: the start of
    /// Claude's last message.
    #[serde(default)]
    pub detail: String,
    pub created_ms: u64,
    /// Filled in by the hub.
    #[serde(default)]
    pub workstation_id: String,
}

/// The phone's answer to a [`ClaudeAsk`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClaudeAnswer {
    /// Permission: let it run the tool.
    Allow,
    /// Permission: don't, and tell Claude why.
    Deny {
        #[serde(default)]
        message: String,
    },
    /// Reply: carry on with this instruction.
    Reply { text: String },
    /// Leave it: the prompt shows in the terminal, or Claude stops as usual.
    Release,
}

impl ClaudeAnswer {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            ClaudeAnswer::Reply { text } if text.trim().is_empty() => Err("the reply is empty".into()),
            ClaudeAnswer::Reply { text } | ClaudeAnswer::Deny { message: text } if text.chars().count() > MAX_REPLY => {
                Err(format!("keep it under {MAX_REPLY} characters"))
            }
            _ => Ok(()),
        }
    }
}

/// Text for a tool's input, as the phone shows it: the command for Bash, the path for file
/// tools, the URL for web tools, or the input itself, shortened.
pub fn describe_tool_input(tool: &str, input: &serde_json::Value) -> String {
    let pick = |keys: &[&str]| keys.iter().find_map(|k| input.get(*k).and_then(|v| v.as_str()).map(str::to_string));
    let text = match tool {
        "Bash" | "PowerShell" | "Monitor" => pick(&["command"]),
        "Edit" | "Write" | "Read" | "MultiEdit" | "NotebookEdit" => pick(&["file_path", "notebook_path"]),
        "WebFetch" => pick(&["url"]),
        "WebSearch" => pick(&["query"]),
        _ => None,
    }
    .unwrap_or_else(|| if input.is_null() { String::new() } else { input.to_string() });
    clip(&text, MAX_ASK_DETAIL)
}

/// Collapse whitespace and cut to `max` characters (with "…").
pub fn clip(text: &str, max: usize) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= max { t } else { format!("{}…", t.chars().take(max.saturating_sub(1)).collect::<String>()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn answers_round_trip_and_validate() {
        for a in [
            ClaudeAnswer::Allow,
            ClaudeAnswer::Deny { message: "not now".into() },
            ClaudeAnswer::Reply { text: "run the tests too".into() },
            ClaudeAnswer::Release,
        ] {
            let back: ClaudeAnswer = serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
            assert_eq!(back, a);
            assert!(a.validate().is_ok());
        }
        let deny: ClaudeAnswer = serde_json::from_str(r#"{"type":"deny"}"#).unwrap();
        assert_eq!(deny, ClaudeAnswer::Deny { message: String::new() });
        assert!(ClaudeAnswer::Reply { text: "  ".into() }.validate().is_err());
        assert!(ClaudeAnswer::Reply { text: "x".repeat(MAX_REPLY + 1) }.validate().is_err());
    }

    #[test]
    fn tool_inputs_read_well() {
        assert_eq!(describe_tool_input("Bash", &json!({"command": "npm   test", "description": "x"})), "npm test");
        assert_eq!(describe_tool_input("Edit", &json!({"file_path": "/src/a.rs", "old_string": "x"})), "/src/a.rs");
        assert_eq!(describe_tool_input("mcp__x__y", &json!({"a": 1})), r#"{"a":1}"#);
        assert_eq!(describe_tool_input("Bash", &json!({"command": "y".repeat(2000)})).chars().count(), MAX_ASK_DETAIL);
    }
}

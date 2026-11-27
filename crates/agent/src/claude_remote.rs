//! Claude Code remote (away mode): Claude Code's hooks wait here for the phone.
//!
//! `wsm claude-hook` posts to the local API (`/api/claude-ask`) and waits for the answer. While
//! away mode is off, or the "Claude Code remote" switch is, the answer is "nothing" straight
//! away and Claude Code behaves as usual. Messages the phone sends to a session are handed over
//! the next time that session stops, whether or not away mode is on.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::oneshot;
use wsm_protocol::claude::{ASK_WAIT_SECS, MAX_ASK_DETAIL, MAX_QUEUED_MESSAGES, MAX_REPLY, clip};
use wsm_protocol::{AgentToHub, AskKind, ClaudeAnswer, ClaudeAsk, now_ms};

use crate::state::AgentState;

#[derive(Default)]
pub struct ClaudeRemote {
    away: Mutex<bool>,
    /// Held hooks: the question, and where its answer goes.
    waiting: Mutex<HashMap<String, (ClaudeAsk, oneshot::Sender<ClaudeAnswer>)>>,
    /// Messages for sessions, handed over when each next stops.
    queued: Mutex<HashMap<String, Vec<String>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a hook asks, from `wsm claude-hook`.
pub struct HookAsk {
    pub kind: AskKind,
    pub session_id: String,
    pub cwd: String,
    pub tool: Option<String>,
    pub detail: String,
}

/// Takes the question back out (and tells the hub) however the wait ends, including when
/// the hook gives up and the request is dropped.
struct Pending<'a> {
    state: &'a AgentState,
    id: String,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if lock(&self.state.claude.waiting).remove(&self.id).is_some() {
            self.state.to_hub(AgentToHub::ClaudeAskEnded { id: self.id.clone() });
        }
    }
}

impl ClaudeRemote {
    pub fn away(&self) -> bool {
        *lock(&self.away)
    }

    /// Questions still waiting (sent again after reconnecting to the hub).
    pub fn waiting(&self) -> Vec<ClaudeAsk> {
        lock(&self.waiting).values().map(|(a, _)| a.clone()).collect()
    }

    /// Hand a message to a session at its next stop.
    pub fn queue_message(&self, session_id: &str, text: &str) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() || text.chars().count() > MAX_REPLY {
            return Err("that message is empty or too long".into());
        }
        // A session that's waiting for a reply right now gets it straight away.
        let waiting_id = lock(&self.waiting)
            .iter()
            .find(|(_, (a, _))| a.session_id == session_id && a.kind == AskKind::Reply)
            .map(|(id, _)| id.clone());
        if let Some(id) = waiting_id {
            self.answer(&id, ClaudeAnswer::Reply { text: text.to_string() });
            return Ok(());
        }
        let mut queued = lock(&self.queued);
        let list = queued.entry(session_id.to_string()).or_default();
        if list.len() >= MAX_QUEUED_MESSAGES {
            return Err("that session already has messages waiting".into());
        }
        list.push(text.to_string());
        Ok(())
    }

    /// Deliver an answer to a held hook. Returns whether one was waiting.
    pub fn answer(&self, id: &str, answer: ClaudeAnswer) -> bool {
        match lock(&self.waiting).remove(id) {
            Some((_, tx)) => tx.send(answer).is_ok(),
            None => false,
        }
    }

    /// Turn away mode on or off. Off lets every held hook go (Claude Code asks in its terminal).
    pub fn set_away(&self, state: &AgentState, away: bool) {
        *lock(&self.away) = away;
        if !away {
            let held: Vec<_> = lock(&self.waiting).drain().collect();
            for (id, (_, tx)) in held {
                let _ = tx.send(ClaudeAnswer::Release);
                state.to_hub(AgentToHub::ClaudeAskEnded { id });
            }
        }
        state.to_hub(AgentToHub::ClaudeAway { away });
    }
}

/// Answer a hook: right away (nothing to do, or a queued message), or once the phone answers.
pub async fn ask(state: &AgentState, hook: HookAsk) -> Option<ClaudeAnswer> {
    let remote = &state.claude;
    if hook.kind == AskKind::Reply
        && let Some(messages) = lock(&remote.queued).remove(&hook.session_id)
    {
        return Some(ClaudeAnswer::Reply { text: messages.join("\n\n") });
    }
    if !remote.away() || !state.config().capabilities.claude_remote.can_write() {
        return None;
    }
    let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
    let ask = ClaudeAsk {
        id: id.clone(),
        kind: hook.kind,
        session_id: clip(&hook.session_id, 100),
        cwd: clip(&hook.cwd, 500),
        tool: hook.tool.map(|t| clip(&t, 80)),
        detail: clip(&hook.detail, MAX_ASK_DETAIL),
        created_ms: now_ms(),
        workstation_id: String::new(),
    };
    let (tx, rx) = oneshot::channel();
    lock(&remote.waiting).insert(id.clone(), (ask.clone(), tx));
    let _pending = Pending { state, id };
    state.to_hub(AgentToHub::ClaudeAsk { ask });
    match tokio::time::timeout(Duration::from_secs(ASK_WAIT_SECS), rx).await {
        Ok(Ok(answer)) => Some(answer),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_wait_for_the_next_stop_and_answers_reach_their_hook() {
        let r = ClaudeRemote::default();
        r.queue_message("s1", "also update the README").unwrap();
        assert!(r.queue_message("s1", "  ").is_err());
        assert_eq!(lock(&r.queued)["s1"], ["also update the README"]);

        let (tx, mut rx) = oneshot::channel();
        let ask = ClaudeAsk {
            id: "a".into(),
            kind: AskKind::Reply,
            session_id: "s2".into(),
            cwd: String::new(),
            tool: None,
            detail: String::new(),
            created_ms: 0,
            workstation_id: String::new(),
        };
        lock(&r.waiting).insert("a".into(), (ask, tx));
        // A message for a session that's waiting goes straight to it.
        r.queue_message("s2", "keep going").unwrap();
        assert_eq!(rx.try_recv().unwrap(), ClaudeAnswer::Reply { text: "keep going".into() });
        assert!(!r.answer("a", ClaudeAnswer::Allow), "already answered");
    }
}

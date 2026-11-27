//! Talking with Claude out loud at the primary workstation itself. The tray window's Talk button
//! opens a window that listens (Windows speech recognition, in the agent), asks Claude here the way
//! Siri does, and reads the reply aloud; then it listens again, so you can sit and chat.
//!
//! The person talking is at this computer in person, so they may confirm Claude's risky actions
//! by voice or with the window's buttons, where the phone would need Face ID.

use std::sync::Arc;

use crate::assistant::{Answer, AskRequest, ProgressTx};
use crate::state::Hub;
use crate::store::Device;

/// The caller for things started at the hub's own computer (Talk, the Muse button).
pub const HERE_ID: &str = "this-computer";

/// Someone at the hub's own computer.
pub fn here() -> Device {
    Device { id: HERE_ID.into(), name: "This computer".into(), created_ms: 0, last_seen_ms: None, via_key: None }
}

/// Whether Claude can be talked to here (it's set up on the hub).
pub fn talk_available(hub: &Hub) -> bool {
    hub.assistant_config().is_some()
}

/// What was said, to Claude; the reply comes back as an `Answer` (`progress` gets the live view
/// meanwhile). `conversation_id` continues a conversation; `new_conversation` starts afresh.
pub async fn talk_here(
    hub: Arc<Hub>,
    text: String,
    conversation_id: Option<String>,
    new_conversation: bool,
    progress: ProgressTx,
) -> Result<Answer, String> {
    let req = AskRequest { text, conversation_id, new_conversation, tz: None, voice: true };
    hub.assistant.ask(&hub, &here(), req, Some(progress)).await.map_err(|e| e.message())
}

/// The user clicked Confirm on an action Claude held for their OK. Returns what happened.
pub async fn confirm_here(hub: Arc<Hub>, id: String) -> Result<String, String> {
    match hub.assistant.confirm(&hub, &here(), &id).await {
        Ok(answer) => Ok(answer.reply),
        Err(crate::assistant::ConfirmError::NotFound) => Err("That's no longer waiting (it may have expired).".into()),
        Err(crate::assistant::ConfirmError::Failed(e)) => Err(format!("That didn't work: {e}")),
    }
}

/// The user clicked Cancel on a held action.
pub fn cancel_here(hub: &Hub, id: &str) -> bool {
    hub.assistant.cancel(&here(), id)
}

//! The Talk window's voice helper: what the agent's speech helper (`wsm-listen`, or the fallback
//! `wsm listen-helper`) reports, one JSON line per message: what the microphone heard (`Heard`),
//! and how Claude's spoken reply is going (`Voice`, `wsm-listen` only). The agent writes `listen`,
//! `stop`, `speak <Speak as JSON>` and `hush` lines to the helper.

use serde::{Deserialize, Serialize};

/// What the microphone heard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Heard {
    /// Getting ready (downloading or loading the speech model): a line for the window.
    Preparing { text: String },
    /// The microphone is open.
    Listening,
    /// How loud the microphone is right now, 0–1 (for the animation).
    Level { level: f32 },
    /// What you're saying so far.
    Hearing { text: String },
    /// What you said, once you paused.
    Said { text: String },
    /// Nothing was said in time.
    Silence,
    /// It couldn't listen; `settings` is the Windows settings page that fixes it, if one does.
    Failed { message: String, settings: Option<String> },
}

impl Heard {
    pub fn failed(message: impl Into<String>, settings: Option<&str>) -> Self {
        Heard::Failed { message: message.into(), settings: settings.map(str::to_string) }
    }
}

/// Something for Claude to say out loud.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Speak {
    /// Names this reply in the `Voice` messages about it.
    pub id: u64,
    pub text: String,
    /// A Kokoro voice, like "af_heart".
    #[serde(default)]
    pub voice: Option<String>,
}

/// How a spoken reply is going.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Voice {
    /// Getting the voice ready (downloading or loading it).
    VoicePreparing { text: String },
    /// The reply started playing.
    VoiceStart { id: u64 },
    /// How loud the reply is right now, 0–1 (for the animation).
    VoiceLevel { level: f32 },
    /// The reply finished playing (not sent when it was hushed).
    VoiceEnd { id: u64 },
    /// It couldn't be spoken; the window falls back to the system voice.
    VoiceFailed { id: u64, message: String },
}

//! What Claude is told. Every system prompt and standing instruction is a Markdown file in the
//! repo's `prompts/` folder (see its README), with `{{placeholders}}` the hub fills in.
//!
//! Release builds carry the files compiled in. Debug builds read the folder each time a prompt is
//! used (falling back to the compiled-in copy), so an edit takes effect on the next run, no rebuild.

/// One prompt file.
#[derive(Debug, Clone, Copy)]
pub struct Prompt {
    /// Its path inside `prompts/`.
    pub path: &'static str,
    /// The placeholders the hub fills in.
    pub vars: &'static [&'static str],
    built_in: &'static str,
}

macro_rules! prompts {
    ($($(#[$doc:meta])* $name:ident = $path:literal [$($var:literal),*];)*) => {
        $(
            $(#[$doc])*
            pub const $name: Prompt = Prompt {
                path: $path,
                vars: &[$($var),*],
                built_in: include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../prompts/", $path)),
            };
        )*
        #[cfg(test)]
        const ALL: &[Prompt] = &[$($name),*];
    };
}

prompts! {
    /// The assistant (Ask Claude, Siri, Talk, agents, alerts): its system prompt.
    ASSISTANT_SYSTEM = "assistant/system.md" ["hub_name"];
    /// How to reply, by where the question came from (part of each message's context).
    MODE_SIRI = "assistant/mode-siri.md" [];
    MODE_APP = "assistant/mode-app.md" [];
    MODE_VOICE = "assistant/mode-voice.md" [];
    MODE_ALERT = "assistant/mode-alert.md" [];
    MODE_AGENT = "assistant/mode-agent.md" [];
    /// A background agent's task, after its context.
    AGENT_TASK = "assistant/agent-task.md" ["title", "task"];
    /// How to use Claude's HUD, when it's on somewhere.
    HUD = "assistant/hud.md" ["workstations"];
    /// The HUD line for Claude when it can hand work to agents.
    HUD_HANDOFF = "assistant/hud-handoff.md" [];
    /// Looking into an alert that just fired.
    ALERT = "alert/investigate.md" ["title", "body", "workstation"];
    /// The coding agent's system prompt.
    CODING_SYSTEM = "coding/system.md" ["name", "deploy", "push", "not_done"];
    /// The settings page's Test button: is Claude Code set up and signed in?
    CHECK_SYSTEM = "check/system.md" [];
    CHECK_PROMPT = "check/prompt.md" [];
    /// Muse: added to Claude Code's system prompt (its workshop's CLAUDE.md does the rest).
    MUSE_SYSTEM = "muse/system.md" [];
    /// The CLAUDE.md a new workshop starts with (Muse reads the workshop's own copy).
    MUSE_CLAUDE_MD = "muse/CLAUDE.md" [];
    /// The start of each Muse session's prompt.
    MUSE_START_NEW = "muse/start/new.md" ["number", "when", "place"];
    MUSE_START_CONTINUED = "muse/start/continued.md" ["number", "attempt", "max_attempts", "when", "place"];
    MUSE_START_CLOSED = "muse/start/closed.md" ["closed", "max_attempts"];
    MUSE_START_RESUME = "muse/start/resume.md" ["why", "number"];
    MUSE_START_LOST = "muse/start/lost.md" ["why", "number"];
    MUSE_START_NO_NUDGE = "muse/start/no-nudge.md" [];
    MUSE_START_NUDGE = "muse/start/nudge.md" ["nudge"];
    MUSE_START_NUDGE_ADDED = "muse/start/nudge-added.md" ["nudge"];
    /// What Muse is told about its website.
    MUSE_WEBSITE = "muse/website.md" ["dir", "remote"];
    MUSE_WEBSITE_BEHIND = "muse/website-behind.md" ["dir", "error"];
    MUSE_WEBSITE_HELD = "muse/website-held.md" ["why"];
}

impl Prompt {
    /// The text, with Windows line endings and the final newline taken off.
    pub fn text(self) -> String {
        #[cfg(debug_assertions)]
        if let Ok(t) = std::fs::read_to_string(dir().join(self.path)) {
            return tidy(&t);
        }
        tidy(self.built_in)
    }

    /// The compiled-in text, as tidy as `text`.
    pub fn built_in(self) -> String {
        tidy(self.built_in)
    }

    /// The text with its placeholders filled in.
    pub fn fill(self, vars: &[(&str, &str)]) -> String {
        fill(&self.text(), vars)
    }
}

/// Where the prompt files are in the repo.
#[cfg(debug_assertions)]
fn dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("prompts")
}

fn tidy(t: &str) -> String {
    t.replace("\r\n", "\n").trim_end().to_string()
}

/// Replace each `{{name}}` with its value, in one pass (so a value's own braces stay as they are).
/// Unknown placeholders are left as written.
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let found = after
            .find("}}")
            .and_then(|j| vars.iter().find(|(k, _)| *k == after[..j].trim()).map(|(_, v)| (*v, &after[j + 2..])));
        match found {
            Some((value, tail)) => {
                out.push_str(value);
                rest = tail;
            }
            None => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(t: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = t;
        while let Some(i) = rest.find("{{") {
            let after = &rest[i + 2..];
            let Some(j) = after.find("}}") else { break };
            out.push(after[..j].trim().to_string());
            rest = &after[j + 2..];
        }
        out
    }

    #[test]
    fn every_placeholder_in_a_prompt_gets_filled() {
        for p in ALL {
            let text = p.text();
            assert!(!text.trim().is_empty(), "{} is empty", p.path);
            assert!(!text.contains('\r'), "{} keeps Windows line endings", p.path);
            for name in placeholders(&text) {
                assert!(p.vars.contains(&name.as_str()), "{} uses {{{{{name}}}}}, which the hub doesn't fill", p.path);
            }
        }
    }

    #[test]
    fn filling_is_one_pass() {
        assert_eq!(fill("Hi {{name}}, {{ name }}!", &[("name", "Ada")]), "Hi Ada, Ada!");
        assert_eq!(fill("{{a}} and {{b}}", &[("a", "{{b}}"), ("b", "B")]), "{{b}} and B");
        assert_eq!(fill("{{unknown}} {{", &[]), "{{unknown}} {{");
    }
}

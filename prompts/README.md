# Prompts

Everything Workstation Manager tells Claude lives here, one prompt per Markdown file. Edit a file to
change what Claude is told.

- **Debug builds** (`cargo run`, `target\debug\wsm.exe`) read this folder every time a prompt is
  used, so an edit takes effect on the next question or session: no rebuild, no restart.
- **Release builds** carry the files compiled in: rebuild after editing.

`{{name}}` is a placeholder the hub fills in. Each file can use only the placeholders listed
below (`cargo test -p wsm-hub prompts` checks). Everything else in a file, including headings and
blank lines, goes to Claude as written; the final newline is dropped. This README isn't sent.

| File | What it is | Placeholders |
|---|---|---|
| `assistant/system.md` | System prompt for Claude as your assistant: Ask Claude, Siri, Talk, background agents and alert checks | `hub_name` |
| `assistant/mode-siri.md` | How to reply when asked through Siri (part of each message's context) | |
| `assistant/mode-app.md` | … asked in the phone app | |
| `assistant/mode-voice.md` | … talking in the Talk window | |
| `assistant/mode-alert.md` | … looking into an alert | |
| `assistant/mode-agent.md` | … working as a background agent | |
| `assistant/agent-task.md` | A background agent's task, after its context | `title`, `task` |
| `assistant/hud.md` | How to use Claude's HUD, when it's on for a workstation | `workstations` |
| `assistant/hud-handoff.md` | Extra HUD line when Claude can hand work to agents | |
| `alert/investigate.md` | Find out why an alert fired; the reply becomes the notification | `title`, `body`, `workstation` |
| `coding/system.md` | System prompt for coding agents working on your projects | `name`, `deploy`, `push`, `not_done` |
| `check/system.md` | The settings page's Test button: the system prompt for the connectivity check | |
| `check/prompt.md` | … and what it asks | |
| `muse/system.md` | Added to Muse's Claude Code system prompt | |
| `muse/CLAUDE.md` | The CLAUDE.md a **new** workshop starts with (see below) | |
| `muse/start/new.md` | First line of a new Muse session's prompt | `number`, `when`, `place` |
| `muse/start/continued.md` | … of a cut-off session being picked up | `number`, `attempt`, `max_attempts`, `when`, `place` |
| `muse/start/closed.md` | Said when a session was cut off too often and closed | `closed`, `max_attempts` |
| `muse/start/resume.md` | Picking up a cut-off session's conversation | `why`, `number` |
| `muse/start/lost.md` | Picking up a cut-off session whose conversation is gone | `why`, `number` |
| `muse/start/no-nudge.md` | When you started Muse without a nudge | |
| `muse/start/nudge.md` | Your nudge for a new session | `nudge` |
| `muse/start/nudge-added.md` | A nudge added when carrying on a session | `nudge` |
| `muse/website.md` | What Muse is told about its website | `dir`, `remote` |
| `muse/website-behind.md` | Added when the hub couldn't update `site/` from the live repo | `dir`, `error` |
| `muse/website-held.md` | Added when the hub held the last website update back | `why` |

**Muse's CLAUDE.md:** Muse reads the copy in its workshop (`~/muse/CLAUDE.md`), which is its own
and which you can edit directly. `muse/CLAUDE.md` here is only the starting point for a workshop
that doesn't have one yet; editing it doesn't change an existing workshop.

Not here: the descriptions of Claude's tools (what each tool does and its inputs), which live with
the tools in `crates/hub/src/assistant.rs` and `crates/hub/src/assistant/hud.rs`.

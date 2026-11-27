# Muse's workshop

Muse is an autonomous Claude Code agent. Press **Muse** on the primary workstation's page in
Workstation Manager and it wakes up here, spends up to ~40 minutes thinking and making things
on its own, and reports back with a notification. Its instructions are in `CLAUDE.md`.

## Talking to Muse

- **Leave it a note**: drop a text or Markdown file in `inbox/` ("make a tiny synth", "think
  about why my desk is always messy", "keep going with the city generator"). Inbox notes come
  first next session.
- **Nudge it**: type a few words under the Muse button before pressing it.
- **Read what it did**: `journal/` has one entry per session, `memory/state.md` says where
  things stand, `gallery/` has the best finished work. The folder is a git repository with one
  commit per session (`git log`).

## Layout

| Folder | What's there |
|---|---|
| `inbox/` | Your notes to Muse (handled ones move to `inbox/done/`) |
| `memory/` | Muse's memory between sessions: `state.md`, `lessons.md`, `sessions.md` |
| `journal/` | One entry per session, by year |
| `ideas/` | `BACKLOG.md`: ideas worth doing someday |
| `projects/` | Programs and tools Muse built, each with a README |
| `designs/` | Design docs, mockups, diagrams |
| `notes/` | Research, essays and analyses |
| `sandbox/` | Throwaway experiments |
| `gallery/` | The best finished work, curated |

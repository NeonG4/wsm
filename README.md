# Workstation Manager

See and control your Mac, Linux and Windows workstations from your iPhone, from anywhere.

- **`crates/agent`** (`wsm`): runs on every workstation, with a tray icon and a local settings page. On the primary workstation it also hosts the hub.
- **`crates/hub`**: tracks agents and serves the phone API. Published to your tailnet with `tailscale serve --bg 7420`.
- **`crates/protocol`**: shared wire types. `web/src/lib/protocol.ts` mirrors them.
- **`web/`**: the iPhone PWA (Svelte + TypeScript), deployed to Cloudflare (`npm run deploy`).
- **`workers/watchdog/`**: a Cloudflare Worker that pushes "hub unreachable" to your phones if the hub stops checking in.

## Features

Every feature that can change or reveal something is switched on the workstation's own settings page, separately for **read** and **write**, for the phone and for Claude (the hub's assistant). Most are **off by default**, and Claude never gets more than the phone:

| Area | What the phone can do |
|---|---|
| Stats | CPU, memory, disks, GPU, network, temperatures, battery |
| Processes | Apps / Background / All, grouped like Task Manager; end processes; "notify me when it ends" |
| Terminal | Full interactive shell (PTY / ConPTY) |
| Controls | Lock, display off, open a link, show a message; shut down / restart (with timers) / sleep / hibernate / sign out |
| Remote | Trackpad (move, click, right-click, scroll, drag), live keyboard with modifier keys and shortcuts, tap-to-click on the screen view; what's playing, play / pause / skip / seek, volume slider |
| Apps | Open anything from the Start menu / Applications folder |
| Quick commands | Run commands saved on the workstation (only those) |
| Services | System services and Docker containers: start / stop / restart |
| Files & clipboard | Browse, download and upload inside the home folder; get or set clipboard text |
| Screen & camera | Snapshots and a live view |
| Location | Windows location service, or approximate from the IP |
| Alerts | Web Push: offline / back online, disk full, battery low, sustained CPU / memory / temperature, process finished, background command finished, messages from `wsm notify` / `wsm done`, hub down (watchdog) |
| Wake-on-LAN | Wake an offline secondary workstation |
| Schedules | Lock, sleep, shut down, restart, run a saved command or wake, once or every week; a push if it fails |
| Queue | When a time comes, a process ends, or Claude Code finishes a reply: notify the phone, open an app, run a saved command, or a control. Once, or every time (Claude Code) |
| Siri & Shortcuts | Shortcuts keys and plain-text routes (`/api/s/…`) Siri can read out: "Lock Thunderbolt", status, run a command |
| Claude | "Hey Siri, ask Thunderbolt…": Claude with the workstations as tools, limited to each workstation's Claude columns |
| Agents | Claude starts background agents for bigger jobs (up to 20 min, same tools and switches): live on the home screen (`#/agent/<id>`), a notification with the report |
| Stats history | Per-minute averages kept 14 days on the hub: charts on the Stats tab (6 h to 14 days, tap a moment to ask Claude about it), a week of "on / in use / off" by quarter-hour, and Claude reads them (`stats_history`) |
| Health | Drive health (SMART / Storage Spaces: status, wear, temperature), pending OS updates and "restart needed" (Windows Update, Software Update, apt, dnf), disks that filled up fast this week. Checked every 6 hours, a push when something new needs attention |
| Claude Code remote | Away mode: Claude Code's permission prompts ("Allow Bash: npm test?") and "finished, anything else?" go to the phone; reply and it keeps working. Message a session for its next stop |
| Files extras | Sizes (what's using the space, biggest first) and a log viewer that follows a file as it grows |
| Groups | "Desks", "Servers": filter the home screen, lock / mute / sleep / shut down a whole group or everything; Siri understands group names and "everything" |
| Network checks | The hub watches your own services (web page, TCP port, ping) and pushes when one goes down or comes back |
| Agent updates | Signed builds kept on the hub; install one on a workstation from the phone |

Phones pair with a one-time code (`wsm pair` or the tray's "Pair a phone…"). Each phone can also require **Face ID** for risky actions; the hub verifies the passkey itself. Everything phones do is written to the workstation's activity log.

## "Tell me when it's done"

On any workstation with the agent running:

```bash
wsm done -- npm run build          # runs it here, then pushes ✅/❌ with how long it took
wsm notify "Backup finished"       # a one-off message from a script
```

`wsm done` passes the command's exit code through, so it works in scripts.

**Claude Code**: turn on "Connect Claude Code" on the workstation's settings page (or run
`wsm claude-hooks`; `--remove` undoes it). It adds `UserPromptSubmit` and `Stop` hooks to
`~/.claude/settings.json` that run `wsm claude-hook`, so the hub knows when each session starts
and finishes working (its folder and the start of Claude's reply). With the **Claude Code
activity** switch on, the phone's **Queue** tab shows the sessions and can wait for one: "when
Claude finishes in workstation-manager, notify me" (once or every time), or "when pwsh.exe ends,
open Clock". Ask Claude can queue things too (`add_to_queue`); risky actions wait for your OK.

**Risky actions ask first**: power, ending processes, services, saved commands and saving files
wait for your OK. Siri asks "Should I …? Say yes or no." (the "Ask" shortcut keeps listening, so
just answer; answering by voice needs "Allow risky actions" on its Shortcuts key), and the app
shows Confirm / Cancel on the home screen and on the Ask page. Turn asking off per workstation
with "Ask before Claude does risky things here" on its settings page.

From the phone, Quick commands can also run **in the background**: no 2-minute limit, and a
notification when they end. A saved command can ask for values: write `{{branch}}` in it and the
phone asks for `branch` before running. Values may only use letters, digits, spaces and
`. _ - / : @ + , =`, and are quoted, so nothing typed on the phone can change what the command does
beyond that value. Siri passes them as query parameters: `POST /api/s/thunderbolt/run/Deploy?branch=main`.

## Claude Code away mode

With **Connect Claude Code** and the **Claude Code remote** switch on, turn away mode on from the
phone (Claude Code page) or with `wsm away on`. Then:

- When Claude Code wants permission for a tool, the hook holds it and the phone gets a notification:
  **Allow** (Face ID), **Deny** (with a note for Claude), or **Ask in the terminal**.
- When Claude finishes a reply, the phone can tell it what to do next; Claude keeps working with
  your message. **Let it stop** ends it there.
- Unanswered prompts give up after 9 minutes and Claude Code asks in its terminal as usual.
  `wsm away off` (or the switch) lets every held prompt go at once.

Messages to a session ("Message this session") wait for its next stop, with or without away mode.
Away mode is off after the agent restarts. Connected Claude Code before this version? Switch
**Connect Claude Code** off and on again to add the `PermissionRequest` hook.

## Siri, Shortcuts and Claude

- **Shortcuts keys** are made in the app (Settings → Siri & Shortcuts). A key acts as that phone; Face ID-protected
  actions need "allow risky actions" on the key. Siri needs Tailscale on (VPN On Demand).
- **Plain-text routes**: `GET /api/s/status`, `GET /api/s/{workstation}`, `POST /api/s/{workstation}/{action}`
  (lock, display_off, sleep, hibernate, sign_out, shutdown, restart, cancel_shutdown, play_pause, next, previous, mute,
  volume_up, volume_down, `volume?percent=30`, wake; shutdown/restart take `?minutes=10`) and
  `POST /api/s/{workstation}/run/{command}`. A group name, or `all` / `everything`, works in place of a
  workstation: "Lock everything", "mute desks".
- **Widgets**: `GET /api/s/widget` answers JSON for Home Screen widgets (Scriptable, Widgy…): each workstation's
  online state, CPU, memory, hottest sensor, battery and away mode, and how many prompts are waiting. `?format=text`
  gives one line per workstation.
- **Claude**: install [Claude Code](https://claude.com/claude-code) on the primary, sign in, and turn Claude on on its settings page (Assistant). `POST /api/assistant`
  with `{"text": "…"}` (add `?format=text` for a plain-text answer). Without a `conversation_id`, each caller's (the app's, or each Shortcuts key's) latest conversation continues for 15 minutes, so Siri follow-ups have context; "start over" begins a new one. The hub runs `claude -p` (your Claude account, no API key) with its shell/file tools off and the workstation tools
  served to it over MCP at `/mcp` (a per-question token, loopback only); tools come from each workstation's Claude
  columns, and the agent checks those switches again for every request. Each question carries a briefing of every
  workstation's current state and Claude's notes (`remember`/`forget`, listed in the app under Ask Claude → Memory);
  web search is optional.

## Agent updates

1. Once, on the hub's computer: `wsm updates keygen --out ~/wsm-update.key`. Keep the private key safe
   (and out of the repository); put the printed public key in `crates/agent/update-key.txt` and build
   the agents. Only agents built with that key accept updates, and only updates signed with it.
2. Build a release: push a tag like `v0.2.0` (the **Release** workflow builds every platform), or
   build locally. Bump `version` in the workspace `Cargo.toml` first.
3. On the hub's computer: `wsm updates publish --version 0.2.0 --key ~/wsm-update.key wsm-*`
   (`gh release download v0.2.0` fetches the builds).
4. On each workstation's settings page, switch on **Agent updates**. The phone then shows
   **Update to 0.2.0** on the workstation's Stats tab (Health). The agent checks the signature, the
   version and the SHA-256, swaps itself and restarts.

Agents running from cargo's `target` folder never replace themselves; update those with cargo.

## An always-on hub (Raspberry Pi)

The hub can live on any always-on Linux box, which also lets you wake the old primary with
Wake-on-LAN. Put Tailscale and a headless `wsm` on it (`wsm-linux-aarch64` from a release), then:

```bash
# on the current primary
wsm hub export ~/hub-move            # phones, workstations, schedules, queue, history, keys
# copy the folder to the Pi, then on the Pi
wsm hub import ~/hub-move
tailscale serve --bg 7420
wsm service install                  # systemd user service; then: sudo loginctl enable-linger $USER
wsm add-workstation "Thunderbolt"    # run the join command it prints on the old primary
```

On each phone: Settings → **Hub address** → the Pi's `https://…ts.net` address. Phones stay
paired. Delete the export folder afterwards: it holds the pairings.

## Develop

Everything Claude is told (system prompts for the assistant, agents, alerts, Muse and the
connectivity check) is in [`prompts/`](prompts/README.md), one Markdown file each. Debug builds
pick up edits there without a rebuild.

```bash
cargo build --workspace
cargo test --workspace
cargo run -p wsm-agent              # primary agent + hub on http://127.0.0.1:7421 (settings) and :7420 (hub)
cargo run -p wsm-agent -- --help    # pair, devices, revoke, settings, watchdog, info
```

```bash
cd web && npm install && npm run dev    # proxies /api and /ws to the local hub
```

CI (`.github/workflows/ci.yml`) builds and tests on Windows, macOS and Linux.

### Talk's voice (Windows)

The tray window's **Talk to Claude** opens a floating, Siri-like orb. It hears you with Whisper
(distil-whisper large-v3, on the GPU) and answers in a natural voice with Kokoro (82M, ONNX
Runtime on the CPU), both in `wsm-listen.exe`, which the agent runs when it sits next to `wsm.exe`.
Without it, Talk falls back to Windows' own recognizer and system voice, which are far worse. To
build it on the GPU, use a Developer Command Prompt (MSVC) with the CUDA toolkit installed:

```bat
set CL=/Zc:preprocessor
set _CL_=/MD
cargo build -p wsm-listen --features cuda
```

(`CL=/Zc:preprocessor` is for CUDA 13's headers with MSVC; `_CL_=/MD` builds candle's static
CUDA kernels against the same C runtime as ONNX Runtime and Rust.) The models (~1.9 GB) are
downloaded on first use into the agent's data folder (`models\`); `wsm-listen --models <folder>
--prepare` fetches them ahead of time. Tests on real audio:
`WSM_SPEECH_WAV=… WSM_MODELS=… cargo test -p wsm-listen --features cuda transcribes -- --ignored --nocapture`
and `WSM_MODELS=… WSM_SAY_WAV=out.wav cargo test -p wsm-listen --features cuda kokoro_speaks -- --ignored --nocapture`.

## License

MIT. See [LICENSE](LICENSE).

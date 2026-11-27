//! `wsm`: the Workstation Manager agent. Runs on every workstation.

mod activity;
mod autostart;
mod claude_hook;
mod claude_remote;
mod commands;
mod capture;
mod config;
mod controls;
mod files;
mod gpu;
mod idle;
mod input;
mod launcher;
mod location;
mod media;
mod mesh;
mod notify;
mod connection;
mod pairing;
mod processes;
mod health;
mod hud;
#[cfg(all(windows, feature = "tray"))]
mod flyout;
#[cfg(all(windows, feature = "tray"))]
mod listen;
#[cfg(all(windows, feature = "tray"))]
mod hud_window;
mod hub_move;
mod self_update;
mod services;
mod settings;
mod state;
mod stats;
mod tailscale;
mod terminal;
#[cfg(feature = "tray")]
mod tray;

use std::sync::Arc;

use clap::{Parser, Subcommand};
use config::{AgentConfig, Role};
use connection::AgentSession;
use state::AgentState;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "wsm", version, about = "Workstation Manager agent")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the agent (the default). The primary also hosts the hub.
    Run {
        /// Don't show a tray / menu-bar icon (for servers and headless machines).
        #[arg(long)]
        no_tray: bool,
        /// Started at sign-in: hide the console window and log to a file.
        #[arg(long)]
        background: bool,
    },
    /// Open this workstation's settings page (its own window on Windows, else the browser; the agent must be running).
    Settings,
    /// Play a short demo of Claude's HUD on this screen (Windows). With --capture-check DIR,
    /// also save screenshots with and without the HUD there.
    HudDemo {
        #[arg(long)]
        capture_check: Option<std::path::PathBuf>,
        /// Keep it up this many seconds at the end (to try dragging the panels).
        #[arg(long, default_value_t = 4)]
        hold: u64,
    },
    /// Print what this workstation reports about itself.
    Info,
    /// Print the path of the config file.
    ConfigPath,
    /// Create a one-time code (and QR code) to pair a phone. Run on the primary.
    Pair {
        /// Pair with the local dev server (http://localhost:5173) instead of the hosted app.
        #[arg(long)]
        local: bool,
        /// Save where the phone app is hosted, e.g. https://workstations.pages.dev
        #[arg(long, value_name = "URL")]
        pwa_url: Option<String>,
        /// Save this hub's HTTPS address on your tailnet (detected from Tailscale if omitted).
        #[arg(long, value_name = "URL")]
        hub_url: Option<String>,
    },
    /// List paired phones.
    Devices,
    /// Unpair a phone by its id (or the first few characters of it).
    Revoke { id: String },
    /// On the primary: let another computer join this hub as a secondary workstation.
    AddWorkstation {
        /// A name to recognize it by, e.g. "Lightning Bolt".
        name: String,
    },
    /// On a secondary: connect this computer to a hub (use the command `add-workstation` prints).
    Join {
        /// The hub's tailnet address, e.g. thunderbolt.tail1234.ts.net
        hub: String,
        /// The join token (starts with wsma_).
        token: String,
    },
    /// On the primary: list joined workstations, or remove one.
    Workstations {
        /// Remove the workstation with this id.
        #[arg(long, value_name = "ID")]
        remove: Option<String>,
    },
    /// Run a command here, then send your phone a notification when it's done.
    ///
    /// Example: wsm done -- npm run build
    #[command(trailing_var_arg = true)]
    Done {
        /// What to call it in the notification (defaults to the command itself).
        #[arg(long, short)]
        label: Option<String>,
        /// The command and its arguments (put them after `--`).
        #[arg(required = true, allow_hyphen_values = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Send your phones a notification, e.g. from a script or a Claude Code hook.
    ///
    /// Example: wsm notify "Backup finished"
    Notify {
        /// The message.
        message: String,
        /// A title, with the message underneath.
        #[arg(long, short)]
        title: Option<String>,
    },
    /// Connect Claude Code: its hooks tell the hub when a session starts and finishes working
    /// (for "notify me when Claude is done" in the phone's queue).
    ClaudeHooks {
        /// Remove the hooks instead.
        #[arg(long)]
        remove: bool,
    },
    /// Claude Code away mode: hold Claude Code's permission prompts and "what next?" for your
    /// phone. With no argument, says whether it's on.
    Away {
        /// on or off
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Agent updates the phone can install: make a signing key, or publish builds on the hub.
    Updates {
        #[command(subcommand)]
        action: UpdatesCommand,
    },
    /// Move the hub to another computer: export it here, import it there.
    Hub {
        #[command(subcommand)]
        action: HubCommand,
    },
    /// The workstation mesh: direct links between workstations and from phones.
    Mesh {
        #[command(subcommand)]
        action: MeshCommand,
    },
    /// Linux: run the agent as a background service (systemd), e.g. on an always-on hub.
    Service {
        #[arg(value_parser = ["install", "remove", "status"])]
        action: String,
    },
    /// Run by Claude Code as a hook (reads the hook's JSON from stdin). Not for typing yourself.
    #[command(hide = true)]
    ClaudeHook,
    /// Speech recognition for the Talk window, run by the agent (Windows). Not for typing yourself.
    #[command(hide = true)]
    ListenHelper,
    /// Set up (or turn off) the watchdog that alerts phones when this hub goes down.
    Watchdog {
        /// The watchdog Worker's address, e.g. https://wsm-watchdog.example.workers.dev
        #[arg(long, value_name = "URL", requires = "secret")]
        url: Option<String>,
        /// The secret shared with the Worker (its HEARTBEAT_SECRET).
        #[arg(long)]
        secret: Option<String>,
        /// Stop sending heartbeats.
        #[arg(long, conflicts_with_all = ["url", "secret"])]
        off: bool,
    },
}

#[derive(Subcommand)]
enum MeshCommand {
    /// Links, routes and members as this workstation sees them.
    Status,
    /// Let other workstations and phones dial this one over the tailnet (`tailscale serve`).
    Publish,
}

#[derive(Subcommand)]
enum HubCommand {
    /// On the current primary: copy the hub (phones, workstations, schedules, history) into a folder.
    Export { folder: std::path::PathBuf },
    /// On the new computer (wsm stopped): become the primary with the exported hub.
    Import { folder: std::path::PathBuf },
}

#[derive(Subcommand)]
enum UpdatesCommand {
    /// Make a signing key pair. Keep the private key safe; build the public key into agents.
    Keygen {
        /// Where to save the private key.
        #[arg(long, value_name = "FILE")]
        out: std::path::PathBuf,
    },
    /// On the hub's computer: sign builds and offer them to workstations.
    ///
    /// Example: wsm updates publish --version 0.2.0 --key ~/wsm-update.key wsm-windows-x86_64.exe linux-aarch64=./wsm
    Publish {
        #[arg(long)]
        version: String,
        /// The private key from `wsm updates keygen`.
        #[arg(long, value_name = "FILE")]
        key: std::path::PathBuf,
        /// Builds: `platform=path`, or a path whose name contains the platform
        /// (windows-x86_64, macos-aarch64, macos-x86_64, linux-x86_64, linux-aarch64).
        #[arg(required = true)]
        builds: Vec<String>,
    },
    /// Show the newest published version.
    List,
}

fn updates_command(action: UpdatesCommand) -> anyhow::Result<()> {
    use wsm_protocol::update::PLATFORMS;
    match action {
        UpdatesCommand::Keygen { out } => {
            anyhow::ensure!(!out.exists(), "{} already exists; pick another file", out.display());
            let (private, public) = wsm_hub::updates::generate_key();
            std::fs::write(&out, format!("{private}
"))?;
            println!("Private key saved to {} (keep it safe and out of the repository).", out.display());
            println!("
Public key:
  {public}
");
            println!("Put the public key in crates/agent/update-key.txt and rebuild the agents;");
            println!("from then on they install only updates signed with this key.");
        }
        UpdatesCommand::Publish { version, key, builds } => {
            let private = std::fs::read_to_string(&key).map_err(|e| anyhow::anyhow!("reading {}: {e}", key.display()))?;
            let builds = builds
                .iter()
                .map(|b| match b.split_once('=') {
                    Some((p, path)) if PLATFORMS.contains(&p) => Ok((p.to_string(), std::path::PathBuf::from(path))),
                    _ => PLATFORMS
                        .iter()
                        .find(|p| std::path::Path::new(b).file_name().is_some_and(|n| n.to_string_lossy().contains(*p)))
                        .map(|p| (p.to_string(), std::path::PathBuf::from(b)))
                        .ok_or_else(|| anyhow::anyhow!("which platform is {b}? Write it as platform=path")),
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            let m = wsm_hub::updates::publish(&AgentConfig::data_dir()?, &version, private.trim(), &builds)?;
            println!("Published {} for {}.", m.version, m.files.keys().cloned().collect::<Vec<_>>().join(", "));
            println!("Install it from the phone: a workstation's Stats tab → Agent, or Settings → Updates.");
        }
        UpdatesCommand::List => match wsm_hub::updates::latest(&AgentConfig::data_dir()?) {
            Some((m, _, _)) => println!("{}: {}", m.version, m.files.keys().cloned().collect::<Vec<_>>().join(", ")),
            None => println!("Nothing published yet. See `wsm updates publish --help`."),
        },
    }
    Ok(())
}

fn init_logging(background: bool) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    if background {
        // No console: write to agent.log in the data directory.
        let file = AgentConfig::data_dir().ok().and_then(|dir| {
            std::fs::create_dir_all(&dir).ok()?;
            std::fs::OpenOptions::new().create(true).append(true).open(dir.join("agent.log")).ok()
        });
        if let Some(file) = file {
            tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(std::sync::Mutex::new(file)).init();
            return;
        }
    }
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

fn main() -> anyhow::Result<()> {
    // TLS (wss:// to a remote hub, HTTPS lookups) uses rustls with the `ring` crypto provider.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let command = Cli::parse().command.unwrap_or(Command::Run { no_tray: false, background: false });
    // The speech helper's output is its answers: no logging there.
    if !matches!(command, Command::ListenHelper) {
        init_logging(matches!(command, Command::Run { background: true, .. }));
    }

    match command {
        Command::Run { no_tray, background } => {
            #[cfg(windows)]
            if background {
                // Detach from the console window Windows opens for us at sign-in.
                // SAFETY: plain Win32 call with no arguments.
                unsafe { windows_sys::Win32::System::Console::FreeConsole() };
            }
            #[cfg(not(windows))]
            let _ = background;
            run(AgentConfig::load_or_create()?, no_tray)
        }
        Command::HudDemo { capture_check, hold } => {
            #[cfg(all(windows, feature = "tray"))]
            return hud_window::demo(capture_check, hold);
            #[cfg(not(all(windows, feature = "tray")))]
            {
                let _ = (capture_check, hold);
                anyhow::bail!("Claude's HUD only works on Windows (with the tray) so far");
            }
        }
        Command::Settings => {
            let url = settings::running_url(false)?;
            // The running agent shows it on the HUD where it can; the browser otherwise.
            #[cfg(windows)]
            {
                use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
                // Let the agent bring its window to the front.
                // SAFETY: no pointers involved.
                unsafe { AllowSetForegroundWindow(ASFW_ANY) };
            }
            if notify::post("/api/open-window", "{}", std::time::Duration::from_secs(3)).is_ok() {
                return Ok(());
            }
            if open::that_detached(&url).is_err() {
                println!("Open this in your browser:\n  {url}");
            }
            Ok(())
        }
        Command::ConfigPath => {
            println!("{}", AgentConfig::path()?.display());
            Ok(())
        }
        Command::Info => {
            let config = AgentConfig::load_or_create()?;
            println!("{}", serde_json::to_string_pretty(&state::workstation_info(&config))?);
            println!("capabilities: {}", serde_json::to_string(&config.capabilities)?);
            Ok(())
        }
        Command::Pair { local, pwa_url, hub_url } => pairing::pair(
            AgentConfig::load_or_create()?,
            pairing::PairOptions { local, pwa_url, hub_url },
        ),
        Command::Done { label, command } => std::process::exit(notify::done(label, &command)?),
        Command::Notify { message, title } => {
            notify::notify(&message, title.as_deref())?;
            println!("Sent.");
            Ok(())
        }
        Command::ClaudeHook => {
            claude_hook::run();
            Ok(())
        }
        Command::ListenHelper => {
            #[cfg(all(windows, feature = "tray"))]
            listen::helper();
            Ok(())
        }
        Command::ClaudeHooks { remove: false } => {
            let path = claude_hook::install()?;
            println!("Claude Code is connected ({}). Turn on \"Claude Code activity\" on the settings page to use it.", path.display());
            Ok(())
        }
        Command::ClaudeHooks { remove: true } => {
            println!("{}", if claude_hook::uninstall()? { "Claude Code hooks removed." } else { "There were no hooks to remove." });
            Ok(())
        }
        Command::Away { state } => {
            let timeout = std::time::Duration::from_secs(5);
            let body = match state.as_deref() {
                Some(on) => notify::request("PUT", "/api/claude-away", &serde_json::json!({ "away": on == "on" }).to_string(), timeout)?,
                None => notify::request("GET", "/api/claude-away", "", timeout)?,
            };
            let away = serde_json::from_str::<serde_json::Value>(&body)?["away"].as_bool().unwrap_or(false);
            println!("{}", if away {
                "Away mode is on: Claude Code's permission prompts and \"what next?\" go to your phone."
            } else {
                "Away mode is off: Claude Code asks in its terminal as usual."
            });
            Ok(())
        }
        Command::Updates { action } => updates_command(action),
        Command::Hub { action: HubCommand::Export { folder } } => hub_move::export(&AgentConfig::load_or_create()?, &folder),
        Command::Hub { action: HubCommand::Import { folder } } => hub_move::import(AgentConfig::load_or_create()?, &folder, already_running()),
        Command::Service { action } => hub_move::service(&action),
        Command::Mesh { action: MeshCommand::Status } => {
            let body = notify::request("GET", "/api/mesh", "", std::time::Duration::from_secs(5))?;
            let v: serde_json::Value = serde_json::from_str(&body)?;
            println!("{}", serde_json::to_string_pretty(&v)?);
            Ok(())
        }
        Command::Mesh { action: MeshCommand::Publish } => {
            let config = AgentConfig::load_or_create()?;
            let port = mesh::port(&config);
            tailscale::publish(port)?;
            println!("Port {port} is published on your tailnet. Restart the agent so it tells the mesh where it is.");
            Ok(())
        }
        Command::Devices => pairing::list_devices(),
        Command::Revoke { id } => pairing::revoke(&id),
        Command::AddWorkstation { name } => pairing::add_workstation(AgentConfig::load_or_create()?, &name),
        Command::Join { hub, token } => pairing::join(AgentConfig::load_or_create()?, &hub, &token),
        Command::Workstations { remove } => pairing::workstations(remove.as_deref()),
        Command::Watchdog { url, secret, off } => {
            let mut config = AgentConfig::load_or_create()?;
            if off {
                config.hub.watchdog = None;
                println!("Watchdog heartbeats turned off.");
            } else if let (Some(url), Some(secret)) = (url, secret) {
                config.hub.watchdog = Some(wsm_hub::watchdog::WatchdogConfig { url: pairing::clean_url(&url)?, secret });
                println!("Watchdog set. Heartbeats start within a minute of the agent (re)starting.");
            } else {
                match &config.hub.watchdog {
                    Some(w) => println!("Watchdog: {}", w.url),
                    None => println!("No watchdog set. Use: wsm watchdog --url <URL> --secret <SECRET>"),
                }
                return Ok(());
            }
            config.save()
        }
    }
}

/// Is another agent already serving this computer's settings page?
fn already_running() -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], settings::SETTINGS_PORT));
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300)).is_ok()
}

#[cfg_attr(not(feature = "tray"), allow(unused_variables))]
fn run(config: AgentConfig, no_tray: bool) -> anyhow::Result<()> {
    // Restarted after an update: let the old agent finish shutting down first.
    self_update::after_restart(already_running);
    if already_running() {
        println!("Workstation Manager is already running on this computer.");
        println!("  wsm settings              open its settings page");
        println!("  wsm done -- <command>     run a command, then notify your phone");
        println!("  wsm notify \"<message>\"    send your phone a message");
        println!("  wsm --help                everything else");
        return Ok(());
    }
    tracing::info!(name = %config.name, role = ?config.role, "starting agent");
    let state = Arc::new(AgentState::new(config));
    let rt = tokio::runtime::Runtime::new()?;

    {
        let state = state.clone();
        rt.spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                tracing::info!("shutting down");
                state.shutdown.cancel();
            }
        });
    }

    let agent = agent_main(state.clone());

    #[cfg(feature = "tray")]
    if !no_tray {
        tray::run(state, rt, agent);
    }

    rt.block_on(agent)
}

/// Everything the agent does, until it's asked to shut down.
async fn agent_main(state: Arc<AgentState>) -> anyhow::Result<()> {
    {
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(e) = settings::serve(state).await {
                tracing::warn!("settings page unavailable: {e:#}");
            }
        });
    }

    let config = state.config();
    let toolbox = Arc::new(connection::Toolbox::new());
    tokio::spawn(connection::sample_stats(state.clone()));

    // The mesh: an extra way in (phones, other workstations) next to the hub link.
    let mesh_routes = if config.mesh.enabled {
        match mesh::MeshRuntime::start(state.clone(), toolbox.clone()).await {
            Ok(rt) => {
                let _ = state.mesh.set(rt.clone());
                tokio::spawn(rt.clone().discover());
                if config.role == Role::Secondary {
                    tokio::spawn(rt.clone().serve(mesh::port(&config)));
                }
                Some(rt.router())
            }
            Err(e) => {
                tracing::warn!("mesh unavailable: {e:#}");
                None
            }
        }
    } else {
        None
    };

    match config.role {
        Role::Primary => {
            // The in-process agent proves itself with a secret that never leaves memory.
            let token = uuid::Uuid::new_v4().simple().to_string();
            let hub_stop = CancellationToken::new();
            let mut hub = tokio::spawn(wsm_hub::run_with(
                wsm_hub::HubConfig {
                    local_agent_token: Some(token.clone()),
                    data_dir: Some(AgentConfig::data_dir()?),
                    push_subject: config.hub.pwa_url.clone(),
                    watchdog: Some(state.watchdog()),
                    assistant: Some(state.assistant()),
                    hub_name: config.name.clone(),
                    handle: Some(state.hub.clone()),
                    ..Default::default()
                },
                mesh_routes.unwrap_or_default(),
                hub_stop.clone().cancelled_owned(),
            ));

            let agent = connection::run(
                AgentSession { hub_url: config.hub_url.clone(), token: Some(token), state: state.clone() },
                toolbox,
            );

            tokio::select! {
                // The hub died on its own, e.g. the port is already in use.
                result = &mut hub => {
                    state.shutdown.cancel();
                    return result?;
                }
                () = agent => {}
            }
            hub_stop.cancel();
            hub.await??;
        }
        Role::Secondary => {
            let _ = mesh_routes;
            connection::run(
                AgentSession { hub_url: config.hub_url.clone(), token: config.token.clone(), state: state.clone() },
                toolbox,
            )
            .await;
        }
    }
    Ok(())
}

mod backend;
mod config;
mod cursor;
mod desktop2d;
mod dialogs;
mod handlers;
mod input;
mod ipc;
mod layout;
mod panel_size;
mod panel_store;
mod protocols;
mod render;
mod rostrum;
mod scene;
mod scene_store;
mod session;
mod splat;
mod state;
mod visibility;
mod xwayland;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

use crate::state::WayrState;

#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
enum BackendKind {
    /// Nested inside another compositor if WAYLAND_DISPLAY is set, else standalone.
    Auto,
    /// Window inside a host Wayland compositor, locally or over waypipe (development).
    Nested,
    /// Standalone on a GPU and monitor, from a text console (logind/seatd session).
    Drm,
}

#[derive(Debug, Parser)]
#[command(version, about = "wAyR: a 3D spatial Wayland compositor")]
struct Cli {
    #[arg(long, value_enum, default_value = "auto")]
    backend: BackendKind,

    /// Standalone: the GPU device, e.g. /dev/dri/card1 (default: the one driving a monitor).
    #[arg(long)]
    drm_device: Option<std::path::PathBuf>,

    /// Standalone: the connector, e.g. HDMI-A-1 (default: the first connected one).
    #[arg(long)]
    drm_connector: Option<String>,

    /// Standalone: the mode, WxH or WxH@Hz (default: the monitor's preferred one).
    #[arg(long)]
    drm_mode: Option<String>,

    /// Start in 3D space (default) or the flat 2D desktop.
    #[arg(long, value_enum, default_value = "3d")]
    view: scene::ViewMode,

    /// Shell command to launch as a client once the compositor is up (e.g. `foot`).
    #[arg(long)]
    spawn: Option<String>,

    /// Config file (default: $XDG_CONFIG_HOME/wayr/config.toml). Reloaded on change.
    #[arg(long)]
    config: Option<std::path::PathBuf>,

    /// Run as the login session (set by `wayr-session`): export the environment to
    /// systemd/D-Bus and start wayr-session.target.
    #[arg(long)]
    session: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Send a request to the running wAyR (WAYR_SOCKET, else the socket for
    /// WAYLAND_DISPLAY) and print the JSON reply: windows, rostrums, focus <app_id | r i>,
    /// rostrum <n>, bind <n>, layout [cycle|free|tile|row] [n], view [toggle|2d|3d],
    /// exec <command...>, reload, reset, quit, version, or a raw JSON request.
    Msg {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        args: Vec<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(Command::Msg { args }) = &cli.command {
        return ipc::client(args);
    }
    init_logging();

    let mut event_loop: EventLoop<WayrState> = EventLoop::try_new()?;
    let display: Display<WayrState> = Display::new()?;

    let config_path = cli.config.clone().or_else(config::Config::path);
    let config = match &config_path {
        Some(path) => config::Config::load(path).unwrap_or_else(|err| {
            tracing::error!("config: {err}; using the defaults");
            config::Config::default()
        }),
        None => config::Config::default(),
    };

    let kind = match cli.backend {
        BackendKind::Auto if std::env::var_os("WAYLAND_DISPLAY").is_some() => BackendKind::Nested,
        BackendKind::Auto => BackendKind::Drm,
        other => other,
    };
    let mut state = match kind {
        BackendKind::Drm => {
            let choice = backend::drm::DrmChoice {
                device: cli
                    .drm_device
                    .clone()
                    .or_else(|| config.file.drm.device.clone().map(Into::into)),
                connector: cli
                    .drm_connector
                    .clone()
                    .or_else(|| config.file.drm.connector.clone()),
                mode: cli
                    .drm_mode
                    .clone()
                    .or_else(|| config.file.drm.mode.clone()),
            };
            backend::drm::init(&mut event_loop, display, config, choice)?
        }
        _ => backend::nested::init(&mut event_loop, display, config)?,
    };
    state.config_path = config_path.clone();
    if let Some(path) = config_path {
        state.watch_config(&event_loop.handle(), path);
    }
    // The scene file (rostrums, saved panels, placement) before any window opens.
    state.init_scene();
    state.watch_scenes(&event_loop.handle());
    state.start_ipc(&event_loop.handle());
    state.start_splats(&event_loop.handle());
    watch_signals(&event_loop.handle())?;

    state.apply_output_scale();
    state.view = cli.view;
    tracing::info!(socket = ?state.socket_name, view = ?state.view, "listening");

    state.start_xwayland();
    if cli.session {
        state.start_session();
    }
    state.run_startup();
    if let Some(cmd) = &cli.spawn {
        state.spawn(cmd);
    }

    event_loop.run(None, &mut state, |state| {
        state.space.refresh();
        state.popups.cleanup();
        state.refresh_foreign_toplevels();
        state.refresh_image_copy();
        state.refresh_workspaces();
        state.sync_panel_store();
        state.backend.flush();
        if let Err(err) = state.display_handle.flush_clients() {
            tracing::warn!(?err, "flush_clients failed");
        }
    })?;

    state.save_scene(true);
    xwayland::QUITTING.store(true, std::sync::atomic::Ordering::Relaxed);
    if cli.session {
        state.stop_session();
    }
    state.stop_ipc();
    tracing::info!("exiting");
    Ok(())
}

/// SIGTERM, SIGINT and SIGHUP log and stop the loop, so wAyR exits normally (saved
/// panels are written on the way out). SIGKILL can't be caught. The handler only writes
/// to a pipe the event loop reads: no signal is blocked, so clients we spawn inherit
/// normal signal handling.
fn watch_signals(
    handle: &smithay::reexports::calloop::LoopHandle<'static, WayrState>,
) -> Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    use smithay::reexports::calloop::{Interest, Mode, PostAction, generic::Generic};
    use std::io::Read;

    // One pipe per signal: the handler writes a fixed byte, not the signal number.
    for (sig, name) in [(SIGTERM, "SIGTERM"), (SIGINT, "SIGINT"), (SIGHUP, "SIGHUP")] {
        let (read, write) = std::os::unix::net::UnixStream::pair()?;
        read.set_nonblocking(true)?;
        write.set_nonblocking(true)?;
        signal_hook::low_level::pipe::register(sig, write)?;
        handle
            .insert_source(
                Generic::new(read, Interest::READ, Mode::Level),
                move |_, read, state| {
                    let mut buf = [0u8; 16];
                    // SAFETY: we only read from the stream; the source keeps it alive.
                    while let Ok(1..) = unsafe { read.get_mut() }.read(&mut buf) {}
                    tracing::info!(signal = name, "received signal: quitting");
                    state.loop_signal.stop();
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| anyhow::anyhow!("signal source: {e}"))?;
    }
    Ok(())
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

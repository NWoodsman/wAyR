mod backend;
mod config;
mod cursor;
mod desktop2d;
mod handlers;
mod input;
mod layout;
mod protocols;
mod render;
mod rostrum;
mod scene;
mod state;
mod visibility;

use anyhow::Result;
use clap::{Parser, ValueEnum};
use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

use crate::state::WayrState;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum BackendKind {
    /// Window inside a host Wayland compositor, locally or over waypipe (development).
    Nested,
}

#[derive(Debug, Parser)]
#[command(version, about = "wAyR: a 3D spatial Wayland compositor")]
struct Cli {
    #[arg(long, value_enum, default_value = "nested")]
    backend: BackendKind,

    /// Start in 3D space (default) or the flat 2D desktop.
    #[arg(long, value_enum, default_value = "3d")]
    view: scene::ViewMode,

    /// Shell command to launch as a client once the compositor is up (e.g. `foot`).
    #[arg(long)]
    spawn: Option<String>,

    /// Config file (default: $XDG_CONFIG_HOME/wayr/config.toml). Reloaded on change.
    #[arg(long)]
    config: Option<std::path::PathBuf>,
}

fn main() -> Result<()> {
    init_logging();
    let cli = Cli::parse();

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

    let mut state = match cli.backend {
        BackendKind::Nested => backend::nested::init(&mut event_loop, display, config)?,
    };
    if let Some(path) = config_path {
        state.watch_config(&event_loop.handle(), path);
    }

    state.view = cli.view;
    tracing::info!(socket = ?state.socket_name, view = ?state.view, "listening");

    if let Some(cmd) = &cli.spawn {
        state.spawn(cmd);
    }

    event_loop.run(None, &mut state, |state| {
        state.space.refresh();
        state.popups.cleanup();
        state.refresh_foreign_toplevels();
        state.refresh_workspaces();
        state.backend.flush();
        if let Err(err) = state.display_handle.flush_clients() {
            tracing::warn!(?err, "flush_clients failed");
        }
    })?;

    Ok(())
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

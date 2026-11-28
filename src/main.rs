mod backend;
mod cursor;
mod handlers;
mod input;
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
}

fn main() -> Result<()> {
    init_logging();
    let cli = Cli::parse();

    let mut event_loop: EventLoop<WayrState> = EventLoop::try_new()?;
    let display: Display<WayrState> = Display::new()?;

    let mut state = match cli.backend {
        BackendKind::Nested => backend::nested::init(&mut event_loop, display)?,
    };

    state.view = cli.view;
    tracing::info!(socket = ?state.socket_name, view = ?state.view, "listening");

    if let Some(cmd) = &cli.spawn {
        spawn(&state, cmd);
    }

    event_loop.run(None, &mut state, |state| {
        state.space.refresh();
        state.popups.cleanup();
        state.backend.flush();
        if let Err(err) = state.display_handle.flush_clients() {
            tracing::warn!(?err, "flush_clients failed");
        }
    })?;

    Ok(())
}

fn spawn(state: &WayrState, cmd: &str) {
    // Run through the shell so quoting and arguments behave as on a command line.
    match std::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .env("WAYLAND_DISPLAY", &state.socket_name)
        .spawn()
    {
        Ok(_) => tracing::info!(cmd, "spawned client"),
        Err(err) => tracing::error!(cmd, ?err, "failed to spawn client"),
    }
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

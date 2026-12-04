//! X11 apps through xwayland-satellite (plan §9.2): it runs Xwayland and acts as its
//! window manager, turning X11 windows into ordinary Wayland toplevels of ours. wAyR
//! needs no X window manager of its own.
//!
//! At startup wAyR picks a free display number, starts `xwayland-satellite :N` as a
//! client, and passes `DISPLAY=:N` to every program it launches. `[xwayland] enable`
//! defaults to on when the binary is found. Programs started from elsewhere need
//! `DISPLAY` set by hand (the session wrapper will export it, M14).

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use crate::state::WayrState;

/// Set when wAyR is exiting: satellite losing its connection then is expected.
pub static QUITTING: AtomicBool = AtomicBool::new(false);

/// Highest display number tried.
const MAX_DISPLAY: u32 = 32;

impl WayrState {
    /// Start xwayland-satellite if enabled and installed.
    pub fn start_xwayland(&mut self) {
        let cfg = self.config.file.xwayland.clone();
        if cfg.enable == Some(false) {
            return;
        }
        let Some(binary) = find_in_path(&cfg.path) else {
            if cfg.enable == Some(true) {
                tracing::error!(path = cfg.path, "[xwayland]: xwayland-satellite not found");
            } else {
                tracing::info!("xwayland-satellite not found; X11 apps won't run");
            }
            return;
        };
        let Some(n) = free_display() else {
            tracing::error!("no free X display number; X11 apps won't run");
            return;
        };
        let x_display = format!(":{n}");
        let child = std::process::Command::new(&binary)
            .arg(&x_display)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env_remove("DISPLAY")
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(err) => {
                tracing::error!(?err, ?binary, "failed to start xwayland-satellite");
                return;
            }
        };
        tracing::info!(x_display, pid = child.id(), "xwayland-satellite started");
        let reaper = std::thread::Builder::new()
            .name("xwayland-satellite".into())
            .spawn(move || match child.wait() {
                Ok(_) if QUITTING.load(Ordering::Relaxed) => {}
                Ok(status) => {
                    tracing::warn!(%status, "xwayland-satellite exited; X11 apps are gone")
                }
                Err(err) => tracing::warn!(?err, "waiting for xwayland-satellite failed"),
            });
        if let Err(err) = reaper {
            tracing::warn!(?err, "no reaper thread for xwayland-satellite");
        }
        self.x_display = Some(x_display);
    }
}

/// `name` itself if it contains a slash, else the first match on `PATH`.
fn find_in_path(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return is_executable(&p).then_some(p);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The lowest display number with neither a socket nor a lock file.
fn free_display() -> Option<u32> {
    (0..=MAX_DISPLAY).find(|n| {
        !Path::new(&format!("/tmp/.X11-unix/X{n}")).exists()
            && !Path::new(&format!("/tmp/.X{n}-lock")).exists()
    })
}

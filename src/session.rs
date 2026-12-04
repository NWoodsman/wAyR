//! `wayr --session` (plan §9.4), used by `wayr-session`: once the compositor is up, its
//! environment goes to systemd and D-Bus activation (`dbus-update-activation-
//! environment --systemd`), and `wayr-session.target` (which binds
//! `graphical-session.target`) starts, so portals and user services find this session.
//! On exit the target stops and the variables are unset again. Missing tools are
//! skipped with a log line.

use std::process::Command;

use crate::state::WayrState;

/// Variables handed to the user manager and D-Bus activation.
const EXPORTED: &[&str] = &[
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "WAYR_SOCKET",
];

impl WayrState {
    /// Export the session environment and start `wayr-session.target` (in the
    /// background: these talk to the user manager and may take a moment).
    pub fn start_session(&self) {
        let mut env: Vec<(String, String)> = vec![(
            "WAYLAND_DISPLAY".into(),
            self.socket_name.to_string_lossy().into_owned(),
        )];
        if let Some(display) = &self.x_display {
            env.push(("DISPLAY".into(), display.clone()));
        }
        if let Some(socket) = &self.ipc_socket {
            env.push(("WAYR_SOCKET".into(), socket.to_string_lossy().into_owned()));
        }
        let res = std::thread::Builder::new()
            .name("session-start".into())
            .spawn(move || {
                let mut update = Command::new("dbus-update-activation-environment");
                update
                    .arg("--systemd")
                    .args(EXPORTED)
                    .envs(env.iter().cloned());
                if !env.iter().any(|(k, _)| k == "DISPLAY") {
                    update.env_remove("DISPLAY");
                }
                run("export the session environment", &mut update);
                run(
                    "start wayr-session.target",
                    Command::new("systemctl").args(["--user", "start", "wayr-session.target"]),
                );
            });
        if let Err(err) = res {
            tracing::warn!(?err, "session start thread failed");
        }
    }

    /// Stop the target and unset what we exported (on exit; waits briefly).
    pub fn stop_session(&self) {
        run(
            "stop wayr-session.target",
            Command::new("systemctl").args(["--user", "stop", "wayr-session.target"]),
        );
        run(
            "unset the session environment",
            Command::new("systemctl")
                .args(["--user", "unset-environment"])
                .args(EXPORTED),
        );
    }
}

fn run(what: &str, command: &mut Command) {
    match command.status() {
        Ok(status) if status.success() => tracing::info!("session: {what}"),
        Ok(status) => tracing::warn!(%status, "session: couldn't {what}"),
        Err(err) => tracing::warn!(?err, "session: couldn't {what}"),
    }
}

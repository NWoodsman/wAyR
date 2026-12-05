//! IPC (plan §9.4): a Unix socket for scripts, status bars and key daemons, and the
//! `wayr msg` client.
//!
//! The socket is `$XDG_RUNTIME_DIR/wayr-<WAYLAND_DISPLAY>.sock`; programs wAyR launches
//! get it as `WAYR_SOCKET`. A client writes one JSON request per line and reads one JSON
//! reply per line: `{"ok": true, ...}` or `{"ok": false, "error": "..."}`.
//!
//! | Request | Effect / reply |
//! |---|---|
//! | `{"cmd":"version"}` | `{"version": "0.1.0"}` |
//! | `{"cmd":"windows"}` | every window: `id` [rostrum, index], `app_id`, `title`, `focused`, `fullscreen` |
//! | `{"cmd":"rostrums"}` | every rostrum: `number`, `bound`, `layout`, `current` |
//! | `{"cmd":"focus","id":[r,i]}` or `{"cmd":"focus","app_id":"..."}` | activate the window (fly there, or show it in 2D) |
//! | `{"cmd":"rostrum","number":N}` | fly to rostrum N |
//! | `{"cmd":"bind","number":N}` | bind rostrum N to the current view |
//! | `{"cmd":"layout","value":"cycle"\|"free"\|"tile"\|"row"}` (optional `"number"`) | set the current (or given) rostrum's layout |
//! | `{"cmd":"view","value":"toggle"\|"2d"\|"3d"}` | switch between 3D and 2D |
//! | `{"cmd":"power","value":"on"\|"off"\|"toggle"}` | turn the display on or off (DPMS on DRM); replies `{"on": bool}` |
//! | `{"cmd":"exec","command":"..."}` | run a command as a client |
//! | `{"cmd":"reload"}` | reload the config file |
//! | `{"cmd":"reset"}` | reset workspace (Ctrl+Shift+R) |
//! | `{"cmd":"quit"}` | quit wAyR |

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    time::Duration,
};

use serde_json::{Value, json};
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic};

use crate::{
    config::Action,
    scene::{ViewMode, layout::LayoutKind},
    state::WayrState,
};

/// A client gets this long to send its request line.
const READ_TIMEOUT: Duration = Duration::from_millis(500);

/// Where the socket for this Wayland display lives.
pub fn socket_path(wayland_display: &std::ffi::OsStr) -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let mut name = std::ffi::OsString::from("wayr-");
    name.push(wayland_display);
    name.push(".sock");
    Some(PathBuf::from(runtime).join(name))
}

impl WayrState {
    /// Listen on the IPC socket (replacing a stale one from a crashed wAyR).
    pub fn start_ipc(&mut self, handle: &LoopHandle<'static, WayrState>) {
        let Some(path) = socket_path(&self.socket_name) else {
            tracing::warn!("no XDG_RUNTIME_DIR; IPC disabled");
            return;
        };
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(err) => {
                tracing::warn!(?err, ?path, "IPC socket unavailable");
                return;
            }
        };
        if let Err(err) = listener.set_nonblocking(true) {
            tracing::warn!(?err, "IPC socket: nonblocking failed");
            return;
        }
        let res = handle.insert_source(
            Generic::new(listener, Interest::READ, Mode::Level),
            |_, listener, state| {
                while let Ok((stream, _)) = listener.accept() {
                    state.serve_ipc(stream);
                }
                Ok(PostAction::Continue)
            },
        );
        if let Err(err) = res {
            tracing::warn!(?err, "IPC source not registered");
            return;
        }
        tracing::info!(?path, "IPC listening");
        self.ipc_socket = Some(path);
    }

    /// Remove the socket file (on exit).
    pub fn stop_ipc(&mut self) {
        if let Some(path) = self.ipc_socket.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// One connection: each request line gets a reply line, until the client is done.
    fn serve_ipc(&mut self, stream: UnixStream) {
        // Blocking with a short timeout: requests are one small line each.
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let reply = match serde_json::from_str::<Value>(&line) {
                Ok(request) => self.ipc_request(&request),
                Err(err) => Err(format!("bad JSON: {err}")),
            };
            let reply = match reply {
                Ok(Value::Object(mut map)) => {
                    map.insert("ok".into(), Value::Bool(true));
                    Value::Object(map)
                }
                Ok(other) => json!({ "ok": true, "result": other }),
                Err(error) => json!({ "ok": false, "error": error }),
            };
            if writeln!(writer, "{reply}").is_err() {
                break;
            }
        }
    }

    fn ipc_request(&mut self, request: &Value) -> Result<Value, String> {
        let cmd = request
            .get("cmd")
            .and_then(Value::as_str)
            .ok_or("missing \"cmd\"")?;
        let number = || -> Result<usize, String> {
            let n = request
                .get("number")
                .and_then(Value::as_u64)
                .ok_or("missing \"number\" (1–10)")? as usize;
            if (1..=10).contains(&n) {
                Ok(n - 1)
            } else {
                Err(format!("rostrum {n} is not 1–10"))
            }
        };
        match cmd {
            "version" => Ok(json!({ "version": env!("CARGO_PKG_VERSION") })),
            "windows" => Ok(json!({ "windows": self.ipc_windows() })),
            "rostrums" => Ok(json!({ "rostrums": self.ipc_rostrums() })),
            "focus" => {
                let window = self.ipc_find_window(request)?;
                self.activate_window(&window, "ipc");
                Ok(json!({}))
            }
            "rostrum" => {
                self.run_action(Action::RostrumGo, Some(number()?));
                Ok(json!({}))
            }
            "bind" => {
                self.run_action(Action::RostrumBind, Some(number()?));
                Ok(json!({}))
            }
            "layout" => {
                let slot = match request.get("number") {
                    Some(_) => number()?,
                    None => self.rostrums.current,
                };
                let value = request
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("cycle");
                let kind = if value == "cycle" {
                    self.rostrums.cycle_layout(slot)
                } else {
                    let kind = LayoutKind::from_name(value).ok_or_else(|| {
                        format!("unknown layout {value:?} (free, tile, row, cycle)")
                    })?;
                    self.rostrums.set_layout(slot, kind);
                    kind
                };
                self.scene_dirty = true;
                Ok(json!({ "layout": kind.name() }))
            }
            "view" => {
                let value = request
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("toggle");
                let want_2d = match value {
                    "toggle" => self.view == ViewMode::Space3D,
                    "2d" => true,
                    "3d" => false,
                    other => return Err(format!("unknown view {other:?} (toggle, 2d, 3d)")),
                };
                if want_2d != (self.view == ViewMode::Desktop2D) {
                    self.toggle_2d();
                }
                Ok(json!({}))
            }
            "power" => {
                let value = request
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("toggle");
                let on = match value {
                    "toggle" => self.output_power.off,
                    "on" => true,
                    "off" => false,
                    other => return Err(format!("unknown power {other:?} (on, off, toggle)")),
                };
                self.set_output_power(on);
                Ok(json!({ "on": on }))
            }
            "exec" => {
                let command = request
                    .get("command")
                    .and_then(Value::as_str)
                    .ok_or("missing \"command\"")?;
                self.spawn(command);
                Ok(json!({}))
            }
            "reload" => {
                let path = self.config_path.clone().ok_or("no config file")?;
                self.reload_config(&path);
                Ok(json!({}))
            }
            "reset" => {
                self.run_action(Action::ResetWorkspace, None);
                Ok(json!({}))
            }
            "quit" => {
                tracing::info!("quit requested over IPC");
                self.loop_signal.stop();
                Ok(json!({}))
            }
            other => Err(format!("unknown cmd {other:?}")),
        }
    }

    fn ipc_windows(&self) -> Vec<Value> {
        self.panels
            .iter()
            .map(|w| {
                let (title, app_id) = crate::protocols::image_copy::toplevel_strings(w);
                let (rostrum, index) = self.window_id(w);
                json!({
                    "id": [rostrum, index],
                    "app_id": app_id,
                    "title": title,
                    "focused": self.focused.as_ref() == Some(w),
                    "fullscreen": self.fullscreen.as_ref() == Some(w),
                })
            })
            .collect()
    }

    fn ipc_rostrums(&self) -> Vec<Value> {
        (0..crate::rostrum::SLOTS)
            .map(|slot| {
                json!({
                    "number": crate::rostrum::slot_name(slot),
                    "bound": self.rostrums.is_bound(slot),
                    "layout": self.rostrums.layout(slot).name(),
                    "current": self.rostrums.current == slot,
                })
            })
            .collect()
    }

    fn ipc_find_window(&self, request: &Value) -> Result<smithay::desktop::Window, String> {
        if let Some(id) = request.get("id").and_then(Value::as_array) {
            let want = (
                id.first().and_then(Value::as_u64).ok_or("bad id")? as usize,
                id.get(1).and_then(Value::as_u64).ok_or("bad id")? as usize,
            );
            return self
                .panels
                .iter()
                .find(|w| self.window_id(w) == want)
                .cloned()
                .ok_or_else(|| format!("no window {want:?}"));
        }
        if let Some(app_id) = request.get("app_id").and_then(Value::as_str) {
            return self
                .panels
                .iter()
                .find(|w| crate::protocols::image_copy::toplevel_strings(w).1 == app_id)
                .cloned()
                .ok_or_else(|| format!("no window with app_id {app_id:?}"));
        }
        Err("give \"id\": [rostrum, index] or \"app_id\"".into())
    }
}

/// `wayr msg ...`: send one request, print the reply (JSON). The exit status is 1 when
/// the reply says `"ok": false`.
pub fn client(args: &[String]) -> anyhow::Result<()> {
    let request = request_from_args(args).map_err(anyhow::Error::msg)?;
    let path = match std::env::var_os("WAYR_SOCKET") {
        Some(p) => PathBuf::from(p),
        None => {
            let display = std::env::var_os("WAYLAND_DISPLAY")
                .ok_or_else(|| anyhow::anyhow!("set WAYR_SOCKET or WAYLAND_DISPLAY"))?;
            socket_path(&display).ok_or_else(|| anyhow::anyhow!("no XDG_RUNTIME_DIR"))?
        }
    };
    let mut stream =
        UnixStream::connect(&path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    writeln!(stream, "{request}")?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let reply: Value = serde_json::from_str(&line)?;
    println!("{}", serde_json::to_string_pretty(&reply)?);
    if reply.get("ok") != Some(&Value::Bool(true)) {
        std::process::exit(1);
    }
    Ok(())
}

/// `windows` → {"cmd":"windows"}; `rostrum 3`; `layout row [N]`; `focus foot` (app id)
/// or `focus 2 1` (id); `view 2d`; `exec foot -e htop`; or a raw JSON request.
fn request_from_args(args: &[String]) -> Result<Value, String> {
    let (cmd, rest) = args
        .split_first()
        .ok_or("usage: wayr msg <cmd> [args] (or raw JSON)")?;
    if cmd.starts_with('{') {
        return serde_json::from_str(&args.join(" ")).map_err(|e| e.to_string());
    }
    let num = |s: &String| s.parse::<u64>().map_err(|_| format!("not a number: {s}"));
    Ok(match (cmd.as_str(), rest) {
        ("rostrum" | "bind", [n]) => json!({ "cmd": cmd, "number": num(n)? }),
        ("layout", []) => json!({ "cmd": "layout", "value": "cycle" }),
        ("layout", [v]) => json!({ "cmd": "layout", "value": v }),
        ("layout", [v, n]) => json!({ "cmd": "layout", "value": v, "number": num(n)? }),
        ("view", []) => json!({ "cmd": "view", "value": "toggle" }),
        ("view", [v]) => json!({ "cmd": "view", "value": v }),
        ("power", []) => json!({ "cmd": "power", "value": "toggle" }),
        ("power", [v]) => json!({ "cmd": "power", "value": v }),
        ("focus", [r, i]) => json!({ "cmd": "focus", "id": [num(r)?, num(i)?] }),
        ("focus", [app_id]) => json!({ "cmd": "focus", "app_id": app_id }),
        ("exec", words) if !words.is_empty() => {
            json!({ "cmd": "exec", "command": words.join(" ") })
        }
        (_, []) => json!({ "cmd": cmd }),
        _ => return Err(format!("bad arguments for {cmd:?}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn requests_from_args() {
        assert_eq!(
            request_from_args(&args("windows")).unwrap(),
            json!({"cmd": "windows"})
        );
        assert_eq!(
            request_from_args(&args("rostrum 3")).unwrap(),
            json!({"cmd": "rostrum", "number": 3})
        );
        assert_eq!(
            request_from_args(&args("focus 2 1")).unwrap(),
            json!({"cmd": "focus", "id": [2, 1]})
        );
        assert_eq!(
            request_from_args(&args("exec foot -e htop")).unwrap(),
            json!({"cmd": "exec", "command": "foot -e htop"})
        );
        assert_eq!(
            request_from_args(&args(r#"{"cmd":"view","value":"2d"}"#)).unwrap(),
            json!({"cmd": "view", "value": "2d"})
        );
        assert!(request_from_args(&args("rostrum x")).is_err());
    }
}

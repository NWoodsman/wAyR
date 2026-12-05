//! wlr-foreign-toplevel-management v3: the window list for taskbars (Waybar's
//! `wlr/taskbar`). Every panel is announced with its title, app id and activated state.
//! `activate` focuses the window and flies to its rostrum (in 2D: shows it instead);
//! `close` asks it to close. Maximize/minimize/fullscreen requests are ignored: every
//! window is already usable-area sized.

// Window hashes by pointer identity, so its interior mutability is harmless as a key.
#![allow(clippy::mutable_key_type)]

use std::collections::HashMap;

use smithay::{
    desktop::Window,
    reexports::{
        wayland_protocols_wlr::foreign_toplevel::v1::server::{
            zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
            zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::ClientId,
        },
    },
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

use crate::{scene::ViewMode, state::WayrState};

const VERSION: u32 = 3;

/// What was last sent for a window, to send only changes.
#[derive(Debug, Clone, PartialEq, Default)]
struct Info {
    title: String,
    app_id: String,
    activated: bool,
}

#[derive(Default)]
pub struct ForeignToplevelState {
    managers: Vec<ZwlrForeignToplevelManagerV1>,
    handles: HashMap<Window, Vec<ZwlrForeignToplevelHandleV1>>,
    sent: HashMap<Window, Info>,
}

impl ForeignToplevelState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<WayrState, ZwlrForeignToplevelManagerV1, _>(VERSION, ());
        Self::default()
    }
}

impl WayrState {
    /// Announce new windows, send title/app id/activation changes, retire closed windows.
    /// Cheap when nothing changed; called once per event loop iteration.
    pub fn refresh_foreign_toplevels(&mut self) {
        let dh = self.display_handle.clone();
        let windows: Vec<Window> = self.panels.clone();
        for window in &windows {
            let info = self.toplevel_info(window);
            let known = self.foreign_toplevels.sent.contains_key(window);
            if !known {
                for manager in self.foreign_toplevels.managers.clone() {
                    self.announce(&dh, &manager, window, &info);
                }
                self.foreign_toplevels.sent.insert(window.clone(), info);
            } else if self.foreign_toplevels.sent.get(window) != Some(&info) {
                for handle in self
                    .foreign_toplevels
                    .handles
                    .get(window)
                    .into_iter()
                    .flatten()
                {
                    send_info(handle, &info);
                }
                self.foreign_toplevels.sent.insert(window.clone(), info);
            }
        }
        // Closed windows.
        let gone: Vec<Window> = self
            .foreign_toplevels
            .sent
            .keys()
            .filter(|w| !windows.contains(w))
            .cloned()
            .collect();
        for window in gone {
            self.foreign_toplevels.sent.remove(&window);
            for handle in self
                .foreign_toplevels
                .handles
                .remove(&window)
                .unwrap_or_default()
            {
                handle.closed();
            }
        }
    }

    fn toplevel_info(&self, window: &Window) -> Info {
        let (title, app_id) = window
            .toplevel()
            .map(|t| {
                with_states(t.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .map(|d| {
                            let d = d.lock().unwrap();
                            (
                                d.title.clone().unwrap_or_default(),
                                d.app_id.clone().unwrap_or_default(),
                            )
                        })
                        .unwrap_or_default()
                })
            })
            .unwrap_or_default();
        Info {
            title,
            app_id,
            activated: self.focused.as_ref() == Some(window),
        }
    }

    /// Create a handle for `window` on one client's manager and send its state.
    fn announce(
        &mut self,
        dh: &DisplayHandle,
        manager: &ZwlrForeignToplevelManagerV1,
        window: &Window,
        info: &Info,
    ) {
        let Some(client) = manager.client() else {
            return;
        };
        let Ok(handle) = client.create_resource::<ZwlrForeignToplevelHandleV1, _, WayrState>(
            dh,
            manager.version(),
            window.clone(),
        ) else {
            return;
        };
        manager.toplevel(&handle);
        if let Some(output) = self.space.outputs().next() {
            for wl_output in output.client_outputs(&client) {
                handle.output_enter(&wl_output);
            }
        }
        send_info(&handle, info);
        self.foreign_toplevels
            .handles
            .entry(window.clone())
            .or_default()
            .push(handle);
    }

    /// Bring the window up (taskbar click, xdg-activation): focus it and fly to its
    /// rostrum, or show it instead in 2D.
    pub fn activate_window(&mut self, window: &Window, by: &str) {
        if !self.panels.contains(window) {
            return;
        }
        tracing::info!(id = ?self.window_id(window), by, "window activated");
        self.focus_window(Some(window));
        if self.view == ViewMode::Desktop2D {
            self.leave_fullscreen_unless(window);
            self.desktop_window = Some(window.clone());
            self.scene_dirty = true;
            return;
        }
        let slot = self.rostrum_of(window);
        let from = crate::rostrum::Pose::of(&self.camera);
        if self.rostrums.fly(slot, from) {
            self.held_keys.clear();
            self.scene_dirty = true;
        }
    }
}

fn send_info(handle: &ZwlrForeignToplevelHandleV1, info: &Info) {
    handle.title(info.title.clone());
    handle.app_id(info.app_id.clone());
    let mut states = Vec::new();
    if info.activated {
        states.extend_from_slice(
            &(zwlr_foreign_toplevel_handle_v1::State::Activated as u32).to_ne_bytes(),
        );
    }
    handle.state(states);
    handle.done();
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for WayrState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::state::client_is_trusted(&client)
    }

    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        // Windows not yet in `sent` are announced to every manager by the next refresh.
        let known: Vec<(Window, Info)> = state
            .foreign_toplevels
            .sent
            .iter()
            .map(|(w, i)| (w.clone(), i.clone()))
            .collect();
        for (window, info) in known {
            state.announce(dh, &manager, &window, &info);
        }
        state.foreign_toplevels.managers.push(manager);
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for WayrState {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            state.foreign_toplevels.managers.retain(|m| m != manager);
            manager.finished();
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, manager: &ZwlrForeignToplevelManagerV1, _: &()) {
        state.foreign_toplevels.managers.retain(|m| m != manager);
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, Window> for WayrState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _handle: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        window: &Window,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Request;
        match request {
            Request::Activate { .. } => state.activate_window(window, "taskbar"),
            Request::Close => {
                if let Some(toplevel) = window.toplevel() {
                    toplevel.send_close();
                }
            }
            // Panels are always usable-area sized; nothing to maximize or minimize.
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _: ClientId,
        handle: &ZwlrForeignToplevelHandleV1,
        window: &Window,
    ) {
        if let Some(handles) = state.foreign_toplevels.handles.get_mut(window) {
            handles.retain(|h| h != handle);
        }
    }
}

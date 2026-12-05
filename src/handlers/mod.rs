//! Smithay protocol handlers for `WayrState`.

mod activation;
mod compositor;
mod layer_shell;
pub mod scale;
pub mod session_lock;
mod xdg_shell;

use std::os::fd::OwnedFd;

use smithay::{
    backend::allocator::dmabuf::Dmabuf,
    delegate_cursor_shape, delegate_data_device, delegate_dmabuf, delegate_output, delegate_seat,
    input::{Seat, SeatHandler, SeatState, pointer::CursorImageStatus},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::{
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        output::OutputHandler,
        selection::{
            SelectionHandler,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                set_data_device_focus,
            },
        },
        tablet_manager::TabletSeatHandler,
    },
};

use crate::state::WayrState;

// --- Seat -------------------------------------------------------------------

impl SeatHandler for WayrState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client.clone());
        smithay::wayland::selection::primary_selection::set_primary_focus(dh, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        // Drawn by us (crate::cursor). Space3D will force Hidden (M2).
        self.cursor.status = image;
    }
}
delegate_seat!(WayrState);

// Required by wp_cursor_shape_v1 (tablet tools can also carry cursor shapes).
impl TabletSeatHandler for WayrState {}
delegate_cursor_shape!(WayrState);

// --- Selection / data device -------------------------------------------------

impl SelectionHandler for WayrState {
    type SelectionUserData = ();
}

impl DataDeviceHandler for WayrState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for WayrState {}
impl ServerDndGrabHandler for WayrState {
    fn send(&mut self, _mime_type: String, _fd: OwnedFd, _seat: Seat<Self>) {}
}
delegate_data_device!(WayrState);

impl smithay::wayland::selection::primary_selection::PrimarySelectionHandler for WayrState {
    fn primary_selection_state(
        &self,
    ) -> &smithay::wayland::selection::primary_selection::PrimarySelectionState {
        &self.primary_selection_state
    }
}
smithay::delegate_primary_selection!(WayrState);

impl smithay::wayland::selection::ext_data_control::DataControlHandler for WayrState {
    fn data_control_state(
        &self,
    ) -> &smithay::wayland::selection::ext_data_control::DataControlState {
        &self.ext_data_control_state
    }
}
smithay::delegate_ext_data_control!(WayrState);

impl smithay::wayland::selection::wlr_data_control::DataControlHandler for WayrState {
    fn data_control_state(
        &self,
    ) -> &smithay::wayland::selection::wlr_data_control::DataControlState {
        &self.wlr_data_control_state
    }
}
smithay::delegate_data_control!(WayrState);

// --- Output -------------------------------------------------------------------

impl OutputHandler for WayrState {}
delegate_output!(WayrState);

// --- Dmabuf -------------------------------------------------------------------

impl DmabufHandler for WayrState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        if self.backend.import_dmabuf(&dmabuf) {
            let _ = notifier.successful::<WayrState>();
        } else {
            notifier.failed();
        }
    }
}
delegate_dmabuf!(WayrState);

/// Idle inhibit (Waybar's idle_inhibitor, video players): while any surface inhibits, the
/// nested backend asks the host not to idle. (On DRM, M8 will feed this into our own idle.)
impl smithay::wayland::idle_inhibit::IdleInhibitHandler for WayrState {
    fn inhibit(
        &mut self,
        surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        self.idle_inhibitors.push(surface);
        self.sync_idle_inhibit();
    }

    fn uninhibit(
        &mut self,
        surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        self.idle_inhibitors.retain(|s| s != &surface);
        self.sync_idle_inhibit();
    }
}
smithay::delegate_idle_inhibit!(WayrState);

/// keyboard-shortcuts-inhibit: granted at once; see `classify_key` for its effect and the
/// Super+Escape escape hatch.
impl smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitHandler for WayrState {
    fn keyboard_shortcuts_inhibit_state(
        &mut self,
    ) -> &mut smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState {
        &mut self.shortcuts_inhibit_state
    }

    fn new_inhibitor(
        &mut self,
        inhibitor: smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitor,
    ) {
        tracing::info!("keyboard shortcuts inhibited by a client (Super+Escape toggles)");
        inhibitor.activate();
    }
}
smithay::delegate_keyboard_shortcuts_inhibit!(WayrState);

/// ext-idle-notify: idle timers for swayidle/hypridle, fed by `note_activity` (input) and
/// paused while an idle inhibitor is active.
impl smithay::wayland::idle_notify::IdleNotifierHandler for WayrState {
    fn idle_notifier_state(
        &mut self,
    ) -> &mut smithay::wayland::idle_notify::IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}
smithay::delegate_idle_notify!(WayrState);

impl WayrState {
    fn sync_idle_inhibit(&mut self) {
        use smithay::reexports::wayland_server::Resource;
        self.idle_inhibitors.retain(|s| s.is_alive());
        let inhibit = !self.idle_inhibitors.is_empty();
        tracing::info!(inhibit, "idle inhibit");
        self.idle_notifier_state.set_is_inhibited(inhibit);
        self.backend.set_idle_inhibit(inhibit);
    }
}

// --- Text input / input method -------------------------------------------------------

/// text-input-v3 + input-method-v2: an input method (fcitx5, IBus through its Wayland
/// frontend) composes text for the focused client. Its candidate popup is tracked like
/// an xdg popup, so it floats on the panel in 3D and draws over the window in 2D.
/// smithay moves text-input focus with keyboard focus and routes keys through the input
/// method's keyboard grab.
impl smithay::wayland::input_method::InputMethodHandler for WayrState {
    fn new_popup(&mut self, surface: smithay::wayland::input_method::PopupSurface) {
        if let Err(err) = self
            .popups
            .track_popup(smithay::desktop::PopupKind::from(surface))
        {
            tracing::warn!(?err, "input method popup not tracked");
        }
        self.scene_dirty = true;
    }

    fn dismiss_popup(&mut self, surface: smithay::wayland::input_method::PopupSurface) {
        if let Some(parent) = surface.get_parent().map(|p| p.surface.clone()) {
            let _ = smithay::desktop::PopupManager::dismiss_popup(
                &parent,
                &smithay::desktop::PopupKind::from(surface),
            );
        }
        self.scene_dirty = true;
    }

    fn popup_repositioned(&mut self, _surface: smithay::wayland::input_method::PopupSurface) {
        self.scene_dirty = true;
    }

    fn parent_geometry(
        &self,
        parent: &WlSurface,
    ) -> smithay::utils::Rectangle<i32, smithay::utils::Logical> {
        self.panels
            .iter()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == parent))
            .map(|w| w.geometry())
            .unwrap_or_default()
    }
}
smithay::delegate_input_method_manager!(WayrState);
smithay::delegate_text_input_manager!(WayrState);

/// xdg-toplevel-icon: icons are accepted (smithay keeps them in the surface's cached
/// state) for a future 3D window switcher; nothing draws them yet.
impl smithay::wayland::xdg_toplevel_icon::XdgToplevelIconHandler for WayrState {}
smithay::delegate_xdg_toplevel_icon!(WayrState);

/// linux-drm-syncobj-v1 (explicit sync): the global exists only on DRM with `[drm]
/// explicit_sync`; acquire points become commit blockers (`handlers::compositor`).
impl smithay::wayland::drm_syncobj::DrmSyncobjHandler for WayrState {
    fn drm_syncobj_state(&mut self) -> Option<&mut smithay::wayland::drm_syncobj::DrmSyncobjState> {
        self.syncobj_state.as_mut()
    }
}
smithay::delegate_drm_syncobj!(WayrState);

/// security-context-v1: a sandbox (Flatpak) opens a listening socket for its app; clients
/// that connect through it are marked sandboxed and don't see privileged globals
/// (`client_is_trusted`). The socket is closed when the sandbox closes `close_fd`.
impl smithay::wayland::security_context::SecurityContextHandler for WayrState {
    fn context_created(
        &mut self,
        source: smithay::wayland::security_context::SecurityContextListenerSource,
        context: smithay::wayland::security_context::SecurityContext,
    ) {
        tracing::info!(
            engine = ?context.sandbox_engine,
            app_id = ?context.app_id,
            "security context created"
        );
        let result = self
            .loop_handle
            .insert_source(source, move |stream, _, state| {
                let data = crate::state::ClientState {
                    security_context: Some(context.clone()),
                    ..Default::default()
                };
                if let Err(err) = state
                    .display_handle
                    .insert_client(stream, std::sync::Arc::new(data))
                {
                    tracing::warn!(?err, "failed to insert a sandboxed client");
                }
            });
        if let Err(err) = result {
            tracing::warn!(?err, "failed to listen on a security context socket");
        }
    }
}
smithay::delegate_security_context!(WayrState);

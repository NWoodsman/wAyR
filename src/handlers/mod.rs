//! Smithay protocol handlers for `WayrState`.

mod compositor;
mod layer_shell;
pub mod scale;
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
        set_data_device_focus(dh, seat, client);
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

impl WayrState {
    fn sync_idle_inhibit(&mut self) {
        use smithay::reexports::wayland_server::Resource;
        self.idle_inhibitors.retain(|s| s.is_alive());
        let inhibit = !self.idle_inhibitors.is_empty();
        tracing::info!(inhibit, "idle inhibit");
        self.backend.set_idle_inhibit(inhibit);
    }
}

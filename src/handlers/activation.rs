//! xdg-activation: a client asks for one of its windows (or another app's, through a
//! token it was handed) to come up. Granted requests behave like a taskbar click: focus,
//! then fly to the window's rostrum, or show it in 2D.
//!
//! Focus-stealing prevention: a token is only valid if it was made from a recent input
//! event (its serial is no older than the keyboard's last focus change) on our seat by
//! the client that has keyboard focus, and it expires after `TOKEN_TTL`.

use std::time::Duration;

use smithay::{
    input::Seat,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::xdg_activation::{
        XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
    },
};

use crate::state::WayrState;

/// Tokens older than this are ignored (an app that took long to start lost its claim).
const TOKEN_TTL: Duration = Duration::from_secs(10);

impl XdgActivationHandler for WayrState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        let Some((serial, seat)) = &data.serial else {
            tracing::debug!(app_id = ?data.app_id, "activation token without a serial: refused");
            return false;
        };
        let Some(seat) = Seat::<WayrState>::from_resource(seat) else {
            return false;
        };
        if seat != self.seat {
            return false;
        }
        let Some(keyboard) = seat.get_keyboard() else {
            return false;
        };
        let recent = keyboard
            .last_enter()
            .is_none_or(|enter| serial.is_no_older_than(&enter));
        let focused_client = keyboard
            .current_focus()
            .and_then(|s| s.client())
            .map(|c| c.id());
        let valid = recent && data.client_id.is_some() && data.client_id == focused_client;
        tracing::debug!(app_id = ?data.app_id, valid, "activation token");
        valid
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if token_data.timestamp.elapsed() > TOKEN_TTL {
            tracing::debug!("activation token expired");
        } else if let Some(window) = self
            .panels
            .iter()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &surface))
            .cloned()
        {
            self.activate_window(&window, "xdg-activation");
        }
        self.activation_state.remove_token(&token);
    }
}
smithay::delegate_xdg_activation!(WayrState);

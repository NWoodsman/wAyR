//! wlr-output-power-management v1: lets swayidle (through `wlopm`) or `wayr msg power`
//! turn the display off when idle. On DRM, "off" clears the CRTC (DPMS off) and stops
//! rendering; the next frame turns it back on. The nested backend only reports the mode.
//!
//! Any keyboard or pointer input turns the output back on, so the screen never stays
//! dark while someone is using it, even if the idle daemon has no resume command.

use smithay::reexports::{
    wayland_protocols_wlr::output_power_management::v1::server::{
        zwlr_output_power_manager_v1::{self, ZwlrOutputPowerManagerV1},
        zwlr_output_power_v1::{self, Mode, ZwlrOutputPowerV1},
    },
    wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
        backend::ClientId,
    },
};

use crate::state::WayrState;

const VERSION: u32 = 1;

#[derive(Default)]
pub struct OutputPowerState {
    /// Power controls for our output; each gets `mode` events.
    controls: Vec<ZwlrOutputPowerV1>,
    /// The output is off (DPMS off on DRM).
    pub off: bool,
}

impl OutputPowerState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<WayrState, ZwlrOutputPowerManagerV1, _>(VERSION, ());
        Self::default()
    }

    fn mode(&self) -> Mode {
        if self.off { Mode::Off } else { Mode::On }
    }
}

impl WayrState {
    /// Turn the output on or off (from the protocol, IPC or input). No-op if unchanged.
    pub fn set_output_power(&mut self, on: bool) {
        if self.output_power.off == !on {
            return;
        }
        self.output_power.off = !on;
        tracing::info!(on, "output power");
        let mode = self.output_power.mode();
        self.output_power.controls.retain(|c| c.is_alive());
        for control in &self.output_power.controls {
            control.mode(mode);
        }
        self.backend.set_output_power(on);
        if on {
            self.scene_dirty = true;
        }
    }
}

impl GlobalDispatch<ZwlrOutputPowerManagerV1, ()> for WayrState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::state::client_is_trusted(&client)
    }

    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrOutputPowerManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrOutputPowerManagerV1, ()> for WayrState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrOutputPowerManagerV1,
        request: zwlr_output_power_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_power_manager_v1::Request::GetOutputPower { id, output } => {
                let control = data_init.init(id, ());
                // One output: any other wl_output is a stale one.
                let ours = state
                    .space
                    .outputs()
                    .next()
                    .is_some_and(|o| o.owns(&output));
                if ours {
                    control.mode(state.output_power.mode());
                    state.output_power.controls.push(control);
                } else {
                    control.failed();
                }
            }
            zwlr_output_power_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, ()> for WayrState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputPowerV1,
        request: zwlr_output_power_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_power_v1::Request::SetMode { mode } => match mode {
                WEnum::Value(Mode::On) => state.set_output_power(true),
                WEnum::Value(Mode::Off) => state.set_output_power(false),
                _ => resource.post_error(
                    zwlr_output_power_v1::Error::InvalidMode,
                    "unknown power mode",
                ),
            },
            zwlr_output_power_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZwlrOutputPowerV1, _data: &()) {
        state.output_power.controls.retain(|c| c != resource);
    }
}

//! wlr-layer-shell (plan §2.6, M6): Waybar, launchers, notifications.
//!
//! - **3D:** the overlay, top and bottom layers are a HUD drawn over the scene at their 2D
//!   place (Waybar defaults to the bottom layer); the background layer only shows in 2D.
//!   Exclusive zones don't change the 3D view.
//! - **2D:** all layers draw as on a normal desktop and exclusive zones shrink the usable
//!   area. Windows are always sized to the usable area, so a zone change reconfigures them.
//! - A layer with exclusive keyboard interactivity (a launcher) takes the keyboard while it
//!   is mapped, in every state.

use smithay::{
    delegate_layer_shell,
    desktop::{LayerSurface, WindowSurfaceType, layer_map_for_output},
    output::Output,
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    utils::SERIAL_COUNTER,
    wayland::{
        compositor::with_states,
        shell::wlr_layer::{
            KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData,
            WlrLayerShellHandler, WlrLayerShellState,
        },
    },
};

use crate::state::WayrState;

impl WlrLayerShellHandler for WayrState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let output = output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| self.space.outputs().next().cloned());
        let Some(output) = output else {
            surface.send_close();
            return;
        };
        tracing::info!(namespace, "new layer surface");
        let layer = LayerSurface::new(surface, namespace);
        if let Err(err) = layer_map_for_output(&output).map_layer(&layer) {
            tracing::warn!(?err, "failed to map layer surface");
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            let mut map = layer_map_for_output(&output);
            let layer = map
                .layers()
                .find(|l| l.layer_surface() == &surface)
                .cloned();
            if let Some(layer) = layer {
                map.unmap_layer(&layer);
            }
        }
        if self
            .keyboard_layer
            .as_ref()
            .is_some_and(|l| l.layer_surface() == &surface)
        {
            self.release_keyboard_layer();
        }
        self.layers_changed();
    }
}
delegate_layer_shell!(WayrState);

impl WayrState {
    /// Layer commit: initial configure, re-arrange, and keyboard grabs.
    pub fn layer_commit(&mut self, surface: &WlSurface) {
        let Some(output) = self.space.outputs().find(|o| {
            layer_map_for_output(o)
                .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .is_some()
        }) else {
            return;
        };
        let output = output.clone();
        let layer = {
            let mut map = layer_map_for_output(&output);
            map.arrange();
            map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .cloned()
        };
        let Some(layer) = layer else {
            return;
        };
        let initial_configure_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<LayerSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
                .unwrap_or(true)
        });
        if !initial_configure_sent {
            layer.layer_surface().send_configure();
        }

        let wants_keyboard =
            layer.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive;
        let has_buffer = layer.bbox().size.w > 0;
        if wants_keyboard && has_buffer && self.keyboard_layer.as_ref() != Some(&layer) {
            tracing::info!(namespace = layer.namespace(), "layer takes the keyboard");
            self.keyboard_layer = Some(layer.clone());
            self.held_keys.clear();
            if self.may_change_focus()
                && let Some(keyboard) = self.seat.get_keyboard()
            {
                let serial = SERIAL_COUNTER.next_serial();
                keyboard.set_focus(self, Some(layer.wl_surface().clone()), serial);
            }
        } else if !wants_keyboard && self.keyboard_layer.as_ref() == Some(&layer) {
            self.release_keyboard_layer();
        }
        self.layers_changed();
    }

    /// Give the keyboard back to the focused window.
    fn release_keyboard_layer(&mut self) {
        self.keyboard_layer = None;
        let surface = self
            .focused
            .as_ref()
            .and_then(|w| w.toplevel())
            .map(|t| t.wl_surface().clone());
        if self.may_change_focus()
            && let Some(keyboard) = self.seat.get_keyboard()
        {
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.set_focus(self, surface, serial);
        }
    }

    /// Exclusive zones may have changed: move and resize windows to the new usable area.
    pub fn layers_changed(&mut self) {
        self.scene_dirty = true;
        let area = self.usable_area();
        if area == self.last_usable_area {
            return;
        }
        tracing::info!(?area, "usable area changed");
        self.last_usable_area = area;
        self.reconfigure_windows();
    }
}

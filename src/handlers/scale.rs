//! Output scale (`[output] scale`): wp_fractional_scale_v1 + wp_viewporter, and telling
//! every surface the scale it should draw at.

use smithay::{
    delegate_fractional_scale, delegate_viewporter,
    desktop::layer_map_for_output,
    output::Scale,
    reexports::wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    utils::Transform,
    wayland::{
        compositor::{TraversalAction, send_surface_state, with_surface_tree_downward},
        fractional_scale::{
            FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale,
        },
        viewporter::ViewporterState,
    },
};

use crate::state::WayrState;

pub fn init_globals(dh: &DisplayHandle) {
    FractionalScaleManagerState::new::<WayrState>(dh);
    ViewporterState::new::<WayrState>(dh);
}

impl FractionalScaleHandler for WayrState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        notify_scale(&surface, self.config.output_scale);
    }
}
delegate_fractional_scale!(WayrState);
delegate_viewporter!(WayrState);

/// Preferred scale for `surface` and its subsurfaces: fractional where supported, else the
/// next integer as `preferred_buffer_scale`. Both only send on change.
pub fn notify_scale(surface: &WlSurface, scale: f64) {
    let integer = scale.ceil() as i32;
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |surface, states, _| {
            send_surface_state(surface, states, integer, Transform::Normal);
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
        },
        |_, _, _| true,
    );
}

impl WayrState {
    /// Put `[output] scale` on the output: its logical size (and so the usable area and
    /// every window) shrinks by it, and clients are told to draw at it.
    pub fn apply_output_scale(&mut self) {
        let scale = self.config.output_scale;
        let Some(output) = self.space.outputs().next().cloned() else {
            return;
        };
        output.change_current_state(None, None, Some(Scale::Fractional(scale)), None);
        layer_map_for_output(&output).arrange();
        tracing::info!(scale, area = ?self.output_area(), "output scale");
        let surfaces: Vec<WlSurface> = self
            .space
            .elements()
            .filter_map(|w| w.toplevel().map(|t| t.wl_surface().clone()))
            .chain(
                layer_map_for_output(&output)
                    .layers()
                    .map(|l| l.wl_surface().clone()),
            )
            .collect();
        for surface in &surfaces {
            notify_scale(surface, scale);
        }
        // Keep the pointer on the (now smaller or larger) logical output.
        if let Some(area) = self.output_area() {
            let (w, h) = (area.size.w as f64, area.size.h as f64);
            let p = self.screen_pointer;
            if p.x >= w || p.y >= h {
                self.screen_pointer = (w / 2.0, h / 2.0).into();
            }
        }
        self.layers_changed();
        self.scene_dirty = true;
    }
}

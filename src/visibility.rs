//! Hidden-window throttling (plan §2.3.1): panels outside the view frustum stop getting frame
//! callbacks, are configured `suspended`, and leave the output. A watchdog callback about
//! once a second keeps clients that wait on a callback from stalling.

use smithay::{
    desktop::{Space, Window, space::SpaceElement},
    output::Output,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
};

use crate::{scene::ViewMode, state::WayrState};

/// Widen the side planes by this NDC fraction so panels resume just before they appear.
const FRUSTUM_MARGIN: f32 = 0.15;
/// Hidden surfaces still get one frame callback this often.
pub const WATCHDOG_MS: u32 = 1000;

impl WayrState {
    /// Recompute which panels are hidden and apply the transitions. Cheap; called every
    /// render tick.
    pub fn update_visibility(&mut self) {
        let Some(output) = self.space.outputs().next().cloned() else {
            return;
        };
        let mut hidden: Vec<Window> = match self.view {
            // Only the 2D window is shown (all of them with `--view 2d` and none chosen).
            ViewMode::Desktop2D => match &self.desktop_window {
                Some(_) => {
                    let shown = self.shown_2d();
                    self.panels
                        .iter()
                        .filter(|w| !shown.contains(w))
                        .cloned()
                        .collect()
                }
                None => Vec::new(),
            },
            ViewMode::Space3D => {
                let view_proj = self.camera.view_projection(self.aspect());
                self.panel_geometry()
                    .into_iter()
                    .filter(|(_, g)| !g.in_frustum(view_proj, FRUSTUM_MARGIN))
                    .map(|(w, _)| w)
                    .collect()
            }
        };

        // Windows being captured keep drawing, wherever the camera is.
        let captured = self.image_copy.captured_windows();
        hidden.retain(|w| !captured.contains(w));

        self.hidden
            .retain(|w| w.toplevel().is_some_and(|t| t.alive()));
        for window in &hidden {
            // Re-sent each tick: Space::refresh re-enters a window whose bbox changed.
            // `Output::leave` only sends when the surface had entered.
            window.output_leave(&output);
            if self.hidden.insert(window.clone()) {
                tracing::debug!(title = title(window), "panel hidden");
                set_suspended(window, true);
            }
        }
        let shown: Vec<Window> = self
            .hidden
            .iter()
            .filter(|w| !hidden.contains(w))
            .cloned()
            .collect();
        for window in shown {
            self.hidden.remove(&window);
            tracing::debug!(title = title(&window), "panel shown");
            set_suspended(&window, false);
            enter_output(&self.space, &window, &output);
            self.scene_dirty = true;
        }
    }

    /// Whether this frame's callbacks should include hidden surfaces (the watchdog).
    pub fn watchdog_due(&mut self, now_ms: u32) -> bool {
        if now_ms.wrapping_sub(self.last_watchdog_ms) >= WATCHDOG_MS {
            self.last_watchdog_ms = now_ms;
            true
        } else {
            false
        }
    }
}

fn set_suspended(window: &Window, suspended: bool) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    toplevel.with_pending_state(|state| {
        if suspended {
            state.states.set(xdg_toplevel::State::Suspended);
        } else {
            state.states.unset(xdg_toplevel::State::Suspended);
        }
    });
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure();
    }
}

/// Undo `output_leave` with the overlap Space would compute.
fn enter_output(space: &Space<Window>, window: &Window, output: &Output) {
    let (Some(bbox), Some(output_geo)) =
        (space.element_bbox(window), space.output_geometry(output))
    else {
        return;
    };
    if let Some(mut overlap) = output_geo.intersection(bbox) {
        overlap.loc -= bbox.loc;
        window.output_enter(output, overlap);
    }
}

fn title(window: &Window) -> String {
    window
        .toplevel()
        .and_then(|t| {
            smithay::wayland::compositor::with_states(t.wl_surface(), |states| {
                states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .and_then(|d| d.lock().unwrap().title.clone())
            })
        })
        .unwrap_or_default()
}

//! Desktop2D (plan §2.3): `Alt+F` flies the camera until the focused panel exactly fills
//! the view, then hands over to plain 2D: only that window is rendered (scanout-ready on
//! DRM in M8), it gets ordinary desktop input, and every other panel is hidden. `Alt+F`
//! again (or a double click in the hot corner) switches back at the same framing and flies
//! back to where the camera was.

use glam::{EulerRot, Vec3};
use smithay::desktop::Window;

use crate::{
    rostrum::Pose,
    scene::{InputMode, ViewMode},
    state::WayrState,
};

/// What to restore when leaving 2D.
#[derive(Debug, Clone, Copy)]
pub struct Return2d {
    pub pose: Pose,
    pub mode: InputMode,
}

impl WayrState {
    pub fn toggle_2d(&mut self) {
        match self.view {
            ViewMode::Desktop2D => self.exit_2d(),
            ViewMode::Space3D if self.pending_2d.is_none() && self.pending_fill.is_none() => {
                self.enter_2d()
            }
            ViewMode::Space3D => {}
        }
    }

    /// Start the fly-in toward the focused panel; `finish_enter_2d` runs on arrival.
    fn enter_2d(&mut self) {
        let Some(window) = self.focused.clone() else {
            tracing::info!("no focused window for 2D");
            return;
        };
        // A dialog's family is shown together: frame the root.
        let window = self.root_window(&window);
        // Not screen-sized: resize to the screen first; `tick` calls back when it has.
        if self.begin_fill_2d(&window) {
            return;
        }
        self.enter_2d_with(window);
    }

    pub fn enter_2d_with(&mut self, window: Window) {
        let Some(to) = self.framing_pose(&window) else {
            return;
        };
        let from = Pose::of(&self.camera);
        tracing::debug!(?from, ?to, mid_flight = self.rostrums.flying(), "2D fly-in");
        self.return_2d = Some(Return2d {
            pose: from,
            mode: self.input_mode,
        });
        self.held_keys.clear();
        self.pending_2d = Some(window);
        self.rostrums.fly_to(from, to);
        self.scene_dirty = true;
        tracing::info!("entering 2D");
    }

    /// Called by `tick` when the fly-in lands.
    pub fn finish_enter_2d(&mut self) {
        let Some(window) = self.pending_2d.take() else {
            return;
        };
        if !self.panels.contains(&window) {
            self.return_2d = None;
            return; // closed on the way in
        }
        self.view = ViewMode::Desktop2D;
        self.desktop_window = Some(window);
        // Plain desktop input: free host pointer, all keys to the window.
        self.set_pointer_lock(false);
        self.backend.set_shortcuts_inhibit(true);
        self.scene_dirty = true;
        tracing::info!("2D");
    }

    pub fn exit_2d(&mut self) {
        if self.view != ViewMode::Desktop2D {
            return;
        }
        // Fullscreen only exists in 2D.
        if let Some(window) = self.fullscreen.take() {
            self.fullscreen_entered_2d = false;
            self.apply_window_size(&window);
        }
        self.view = ViewMode::Space3D;
        self.desktop_window = None;
        // A window shown at the screen size gets its own size back in 3D.
        self.end_fill_2d();
        self.scene_dirty = true;
        // The camera still frames the window exactly, so the first 3D frame matches.
        if let Some(ret) = self.return_2d.take() {
            self.rostrums.fly_to(Pose::of(&self.camera), ret.pose);
            self.input_mode = ret.mode;
        }
        self.apply_input_mode();
        tracing::info!("3D");
    }

    /// The camera pose at which `window` lands exactly where 2D draws it: its geometry at
    /// its place in the Space (centered in the usable area, see `panel_size`).
    fn framing_pose(&self, window: &Window) -> Option<Pose> {
        let geoms = self.panel_geometry();
        let (_, g) = geoms.iter().find(|(w, _)| w == window)?;
        let output = self.output_area()?;
        let origin = self.space.element_location(window)?;
        // Aim at where the panel ends up, not where a size or reflow tween shows it now.
        let ppm = self.panel_ppm()?;
        let target_pose = self.targets.get(window).copied().unwrap_or(g.pose);
        // The screen center in window-local pixels (the window geometry's origin is drawn
        // at `origin`). The view axis must pass through that point of the panel.
        let geo = window.geometry();
        let axis = (
            geo.loc.x as f32 + (output.loc.x as f32 + output.size.w as f32 / 2.0) - origin.x as f32,
            geo.loc.y as f32 + (output.loc.y as f32 + output.size.h as f32 / 2.0) - origin.y as f32,
        );
        let panel_center = (
            g.origin_px.0 as f32 + g.size_px.0 as f32 / 2.0,
            g.origin_px.1 as f32 + g.size_px.1 as f32 / 2.0,
        );
        let offset = Vec3::new(
            (axis.0 - panel_center.0) / ppm,
            -(axis.1 - panel_center.1) / ppm,
            0.0,
        );
        let rotation = target_pose.rotation;
        let center = target_pose.position + rotation * offset;
        // The whole output's height spans the vertical field of view at 1:1 pixels.
        let half_height = output.size.h as f32 / ppm / 2.0;
        let distance = half_height / (self.camera.fov_y / 2.0).tan();
        let (yaw, pitch, _) = rotation.to_euler(EulerRot::YXZ);
        Some(Pose {
            position: center + rotation * Vec3::Z * distance,
            yaw,
            pitch,
        })
    }

    /// `xdg_toplevel.set_fullscreen` / `unset_fullscreen`. Fullscreen is 2D over the whole
    /// output with the HUD hidden (direct scanout on DRM when the hardware allows). It is
    /// entered at once, without a fly-in: the window changes size anyway.
    pub fn set_fullscreen(&mut self, window: &Window, on: bool) {
        if !self.panels.contains(window) {
            return;
        }
        if !on {
            if self.fullscreen.as_ref() != Some(window) {
                return;
            }
            tracing::info!(id = ?self.window_id(window), "leaving fullscreen");
            self.fullscreen = None;
            self.apply_window_size(window);
            if std::mem::take(&mut self.fullscreen_entered_2d)
                && self.desktop_window.as_ref() == Some(window)
            {
                self.exit_2d();
            }
            self.scene_dirty = true;
            return;
        }
        if self.fullscreen.as_ref() == Some(window) {
            return;
        }
        tracing::info!(id = ?self.window_id(window), "fullscreen");
        self.leave_fullscreen_unless(window);
        self.fullscreen = Some(window.clone());
        self.end_fill_2d();
        self.apply_window_size(window);
        self.focus_window(Some(window));
        match self.view {
            ViewMode::Desktop2D => {
                self.desktop_window = Some(window.clone());
            }
            ViewMode::Space3D => {
                self.fullscreen_entered_2d = true;
                self.pending_fill = None;
                self.return_2d = Some(Return2d {
                    pose: Pose::of(&self.camera),
                    mode: self.input_mode,
                });
                self.pending_2d = Some(window.clone());
                self.finish_enter_2d();
            }
        }
        self.scene_dirty = true;
    }

    /// Another window is about to be shown in 2D: the fullscreen one (if different)
    /// goes back to its normal size.
    pub fn leave_fullscreen_unless(&mut self, window: &Window) {
        if let Some(fs) = self.fullscreen.clone()
            && fs != *window
        {
            self.fullscreen = None;
            self.apply_window_size(&fs);
        }
    }
}

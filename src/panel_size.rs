//! Per-window panel size: `Ctrl+wheel` grows or shrinks a panel's width, `Ctrl+Shift+wheel`
//! its height (Navigate only; in Insert and 2D the wheel belongs to the app). This module
//! also dispatches the other Navigate wheel combo, `Shift+Alt+wheel` (push/pull, see
//! `layout::push_panel`).
//!
//! The size is the window's real pixel size (the app reflows), stored as a factor of
//! the usable area so it follows output-scale and exclusive-zone changes. Pixel density
//! is the same for every panel, so a wider window is a physically wider panel.
//!
//! 2D (plan §2.3): a window that fits the usable area keeps its size and is centered.
//! A bigger one is first resized to the usable area (`enter_2d` waits for the client to
//! commit it), and gets its size back when 2D ends.

// Window hashes by pointer identity, so its interior mutability is harmless as a key.
#![allow(clippy::mutable_key_type)]

use std::time::{Duration, Instant};

use smithay::{
    backend::input::AxisSource,
    desktop::Window,
    input::pointer::AxisFrame,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::{scene::InputMode, state::WayrState};

/// Factor change per wheel notch.
pub const STEP: f32 = 0.1;
pub const MIN_FACTOR: f32 = 0.2;
pub const MAX_FACTOR: f32 = 3.0;
/// Axis units per notch when the source has no discrete steps (touchpads): the usual
/// value of one wheel click.
const CONTINUOUS_PER_NOTCH: f64 = 15.0;
/// Enter 2D anyway if a client never commits the full-screen size.
const FILL_TIMEOUT: Duration = Duration::from_secs(1);

/// What a wheel combo does in Navigate.
#[derive(Debug, Clone, Copy, PartialEq)]
enum WheelAction {
    /// Ctrl: panel width.
    Width,
    /// Ctrl+Shift: panel height.
    Height,
    /// Shift+Alt: push/pull a free panel along the view, or a tile/row rostrum's radius.
    Depth,
}

/// Size `factor` × `area`, at least 1 px.
pub fn scaled(area: Size<i32, Logical>, factor: (f32, f32)) -> Size<i32, Logical> {
    Size::from((
        ((area.w as f32 * factor.0).round() as i32).max(1),
        ((area.h as f32 * factor.1).round() as i32).max(1),
    ))
}

/// The factor after `notches` steps, snapped to whole tenths (so 1.0 compares exactly)
/// and clamped.
pub fn stepped(factor: f32, notches: i32) -> f32 {
    let tenths = (factor / STEP).round() as i32 + notches;
    (tenths as f32 / 10.0).clamp(MIN_FACTOR, MAX_FACTOR)
}

/// Where a window of `size` sits in 2D: centered in `area`, or at its corner if bigger.
pub fn centered(area: Rectangle<i32, Logical>, size: Size<i32, Logical>) -> Point<i32, Logical> {
    Point::from((
        area.loc.x + ((area.size.w - size.w) / 2).max(0),
        area.loc.y + ((area.size.h - size.h) / 2).max(0),
    ))
}

impl WayrState {
    /// The window's size factor (1, 1 = the usable area).
    pub fn panel_factor(&self, window: &Window) -> (f32, f32) {
        self.panel_factors
            .get(window)
            .copied()
            .unwrap_or((1.0, 1.0))
    }

    /// The size the window is configured to: its factor of the usable area, or the whole
    /// usable area while it's shown full-screen in 2D.
    pub fn window_size(
        &self,
        window: &Window,
        area: Rectangle<i32, Logical>,
    ) -> Size<i32, Logical> {
        if self.fill_2d.as_ref() == Some(window) {
            return area.size;
        }
        scaled(area.size, self.panel_factor(window))
    }

    /// Where the window is sized and placed: the whole output when fullscreen, else the
    /// usable area.
    pub fn window_area(&self, window: &Window) -> Option<Rectangle<i32, Logical>> {
        if self.fullscreen.as_ref() == Some(window) {
            self.output_area()
        } else {
            self.usable_area()
        }
    }

    /// Whether the window is already the usable area's size (shown as-is in 2D).
    pub fn is_screen_size(&self, window: &Window) -> bool {
        let (w, h) = self.panel_factor(window);
        (w - 1.0).abs() <= 1e-4 && (h - 1.0).abs() <= 1e-4
    }

    /// Configure the window to `window_size` and place it for 2D. Call after any change
    /// of its factor, the usable area, or `fill_2d`.
    pub fn apply_window_size(&mut self, window: &Window) {
        // Dialogs choose their own size (see `dialogs`).
        if self.parent_window(window).is_some() {
            if let Some(toplevel) = window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.size = None;
                    for s in [
                        xdg_toplevel::State::Maximized,
                        xdg_toplevel::State::Fullscreen,
                        xdg_toplevel::State::TiledLeft,
                        xdg_toplevel::State::TiledRight,
                        xdg_toplevel::State::TiledTop,
                        xdg_toplevel::State::TiledBottom,
                    ] {
                        state.states.unset(s);
                    }
                });
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
            }
            tracing::debug!("dialog keeps its own size");
            // Unknown until its first commit: map it anyway (re-centered on commit).
            let size = window.geometry().size;
            self.place_window(window, Size::from((size.w.max(1), size.h.max(1))));
            return;
        }
        let fullscreen = self.fullscreen.as_ref() == Some(window);
        let Some(area) = self.window_area(window) else {
            return;
        };
        let size = if fullscreen {
            area.size
        } else {
            self.window_size(window, area)
        };
        if let Some(toplevel) = window.toplevel() {
            let full = size == area.size && !fullscreen;
            // Maximized at the usable area; any other size is "tiled" on every side.
            // Either way clients draw no shadows or resize margins outside the window and
            // take the exact size (foot doesn't round to whole cells), so the panel and
            // its border hug the visible window.
            toplevel.with_pending_state(|state| {
                state.size = Some(size);
                let (max, tiled) = match (fullscreen, full) {
                    (true, _) => (false, false),
                    (false, true) => (true, false),
                    (false, false) => (false, true),
                };
                for (s, on) in [
                    (xdg_toplevel::State::Fullscreen, fullscreen),
                    (xdg_toplevel::State::Maximized, max),
                    (xdg_toplevel::State::TiledLeft, tiled),
                    (xdg_toplevel::State::TiledRight, tiled),
                    (xdg_toplevel::State::TiledTop, tiled),
                    (xdg_toplevel::State::TiledBottom, tiled),
                ] {
                    if on {
                        state.states.set(s);
                    } else {
                        state.states.unset(s);
                    }
                }
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }
        self.place_window(window, size);
    }

    /// Map the window where 2D shows it, for `size` (the committed size once known).
    pub fn place_window(&mut self, window: &Window, size: Size<i32, Logical>) {
        let Some(area) = self.window_area(window) else {
            return;
        };
        let loc = centered(area, size);
        if self.space.element_location(window) != Some(loc) {
            self.space.map_element(window.clone(), loc, false);
        }
    }

    /// Re-center a window whose committed size differs from what we asked (clients may
    /// round to their cell size, or ignore us).
    pub fn window_committed(&mut self, window: &Window) {
        let size = window.geometry().size;
        if size.w > 0 && size.h > 0 {
            self.place_window(window, size);
        }
    }

    /// The wheel in Navigate: `Ctrl(+Shift)` resizes, `Shift+Alt` pushes/pulls. Returns
    /// whether the event was used. Scrolling up grows (or pulls the panel closer).
    pub fn navigate_wheel(&mut self, frame: &AxisFrame) -> bool {
        if self.input_mode != InputMode::Navigate {
            return false;
        }
        let Some(mods) = self.seat.get_keyboard().map(|k| k.modifier_state()) else {
            return false;
        };
        let action = match (mods.ctrl, mods.shift, mods.alt, mods.logo) {
            (true, false, false, false) => WheelAction::Width,
            (true, true, false, false) => WheelAction::Height,
            (false, true, true, false) => WheelAction::Depth,
            _ => return false,
        };
        // Some hosts turn Shift+wheel into horizontal scrolling: take whichever axis moved.
        let pick = |h: f64, v: f64| if v != 0.0 { v } else { h };
        let delta = match frame.v120 {
            Some((h, v)) => pick(h as f64, v as f64) / 120.0,
            None => {
                if frame.source == Some(AxisSource::Finger) && (frame.stop.0 || frame.stop.1) {
                    self.wheel_accum = 0.0;
                }
                pick(frame.axis.0, frame.axis.1) / CONTINUOUS_PER_NOTCH
            }
        };
        self.wheel_accum += delta;
        let notches = self.wheel_accum.trunc();
        self.wheel_accum -= notches;
        if notches == 0.0 {
            return true;
        }
        // Scrolling up (negative) grows.
        let notches = -(notches as i32);

        // The panel under the reticle, else the focused one.
        let geoms = self.panel_geometry();
        let target = self
            .pointer_locked
            .then(|| self.aimed_panel(&geoms))
            .flatten()
            .or_else(|| self.focused.clone());
        let Some(window) = target else {
            return true;
        };
        match action {
            WheelAction::Depth => self.push_panel(&window, -notches),
            WheelAction::Width | WheelAction::Height => {
                self.resize_panel(&window, action == WheelAction::Height, notches)
            }
        }
        true
    }

    /// Step a panel's width (or height) factor by `notches`.
    fn resize_panel(&mut self, window: &Window, height: bool, notches: i32) {
        let window = window.clone();
        let (mut w, mut h) = self.panel_factor(&window);
        if height {
            h = stepped(h, notches);
        } else {
            w = stepped(w, notches);
        }
        if (w, h) == self.panel_factor(&window) {
            return;
        }
        tracing::debug!(id = ?self.window_id(&window), w, h, "panel size");
        if (w, h) == (1.0, 1.0) {
            self.panel_factors.remove(&window);
        } else {
            self.panel_factors.insert(window.clone(), (w, h));
        }
        self.apply_window_size(&window);
        self.scene_dirty = true;
    }

    /// Start showing a window that isn't screen-sized at the usable area before flying
    /// into 2D (its panel eases to the new size during the flight).
    /// Returns true if `enter_2d` must wait (`fill_ready` finishes it).
    pub fn begin_fill_2d(&mut self, window: &Window) -> bool {
        if self.is_screen_size(window) || self.fill_2d.as_ref() == Some(window) {
            return false;
        }
        self.fill_2d = Some(window.clone());
        self.pending_fill = Some((window.clone(), Instant::now()));
        self.apply_window_size(window);
        tracing::debug!("resizing to the screen before 2D");
        true
    }

    /// Called every tick: the window waiting for its full-screen size, once it has it in
    /// the layout (or the wait timed out), so the fly-in can start.
    pub fn fill_ready(&mut self) -> Option<Window> {
        let (window, since) = self.pending_fill.clone()?;
        if !self.panels.contains(&window) {
            self.pending_fill = None;
            self.fill_2d = None;
            return None;
        }
        let area = self.usable_area()?;
        let laid_out = self
            .layout_cache
            .iter()
            .any(|(w, g)| w == &window && g.size_px == (area.size.w, area.size.h));
        if laid_out || since.elapsed() > FILL_TIMEOUT {
            if !laid_out {
                tracing::warn!("window didn't take the screen size; entering 2D anyway");
            }
            self.pending_fill = None;
            return Some(window);
        }
        None
    }

    /// Show `window` in 2D (already in 2D: no fly-in): it takes the whole usable area,
    /// and the window shown before it gets its own size back.
    pub fn show_in_2d(&mut self, window: &Window) {
        self.leave_fullscreen_unless(window);
        if self.fill_2d.as_ref() != Some(window) {
            self.end_fill_2d();
            if !self.is_screen_size(window) && self.fullscreen.as_ref() != Some(window) {
                self.fill_2d = Some(window.clone());
                self.apply_window_size(window);
            }
        }
        self.desktop_window = Some(window.clone());
        self.scene_dirty = true;
    }

    /// Leaving 2D: give a window shown full-screen its own size back.
    pub fn end_fill_2d(&mut self) {
        if let Some(window) = self.fill_2d.take() {
            self.apply_window_size(&window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_snap_and_clamp() {
        assert_eq!(stepped(1.0, 1), 1.1);
        assert_eq!(stepped(1.0, -3), 0.7);
        assert_eq!(stepped(1.03, 0), 1.0);
        assert_eq!(stepped(0.3, -5), MIN_FACTOR);
        assert_eq!(stepped(2.9, 4), MAX_FACTOR);
    }

    #[test]
    fn scaled_rounds_and_stays_positive() {
        let area = Size::from((1920, 1050));
        assert_eq!(scaled(area, (1.0, 1.0)), area);
        assert_eq!(scaled(area, (1.5, 0.5)), Size::from((2880, 525)));
        assert_eq!(scaled(Size::from((0, 0)), (0.2, 0.2)), Size::from((1, 1)));
    }

    #[test]
    fn small_windows_center_big_ones_anchor() {
        let area = Rectangle::new((0, 30).into(), (1920, 1050).into());
        assert_eq!(centered(area, (960, 525).into()), Point::from((480, 292)));
        assert_eq!(centered(area, (2400, 525).into()), Point::from((0, 292)));
        assert_eq!(centered(area, area.size), Point::from((0, 30)));
    }
}

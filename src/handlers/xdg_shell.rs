use smithay::{
    delegate_xdg_shell,
    desktop::{
        PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy, Space,
        Window, find_popup_root_surface, get_popup_toplevel_coords,
    },
    input::{Seat, pointer::Focus},
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::protocol::{wl_seat, wl_surface::WlSurface},
    },
    utils::{Logical, Rectangle, Serial},
    wayland::{
        compositor::with_states,
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            XdgToplevelSurfaceData,
        },
    },
};

use crate::state::WayrState;

impl XdgShellHandler for WayrState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        // Plan §2.3: a panel is always the usable output size so the 3D↔2D handoff
        // needs no resize. The initial configure is sent on the first commit.
        let size = self.usable_area().map(|r| r.size);
        surface.with_pending_state(|state| {
            state.size = size;
            state.states.set(xdg_toplevel::State::Maximized);
        });

        tracing::debug!(?size, "new toplevel");
        let window = Window::new_wayland_window(surface);
        let origin = self.usable_area().map(|r| r.loc).unwrap_or_default();
        self.space.map_element(window.clone(), origin, true);
        self.panels.push(window.clone());
        // New windows join the current rostrum (the last one bound or flown to).
        self.window_rostrum
            .insert(window.clone(), self.rostrums.current);
        tracing::info!(id = ?self.window_id(&window), "window mapped (rostrum, index)");
        self.scene_dirty = true;
        self.focus_window(Some(&window));
        // A window opened from 2D (a new terminal) is shown in its place; a dialog joins
        // its parent once it names it (`parent_changed`).
        if self.desktop_window.is_some() {
            self.leave_fullscreen_unless(&window);
            self.desktop_window = Some(window);
        }
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        let Some(window) = self.window_for_toplevel(&surface) else {
            return;
        };
        self.scene_dirty = true;
        // A dialog keeps its own size; a window that stops being one gets a panel's.
        self.apply_window_size(&window);
        // In 2D, a dialog is shown over its family instead of in place of it.
        if self.desktop_window.as_ref() == Some(&window) {
            let root = self.root_window(&window);
            if root != window {
                self.desktop_window = Some(root);
            }
        }
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
    ) {
        if let Some(window) = self.window_for_toplevel(&surface) {
            self.set_fullscreen(&window, true);
        } else if surface.is_initial_configure_sent() {
            // Not one of our panels: the protocol still wants a configure in reply.
            surface.send_configure();
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.window_for_toplevel(&surface) {
            self.set_fullscreen(&window, false);
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if self
            .fullscreen
            .as_ref()
            .and_then(|w| w.toplevel())
            .is_some_and(|t| t == &surface)
        {
            self.fullscreen = None;
        }
        self.panels
            .retain(|w| w.toplevel().is_some_and(|t| t != &surface));
        self.window_rostrum
            .retain(|w, _| w.toplevel().is_some_and(|t| t != &surface));
        self.scene_dirty = true;
        self.modal.retain(|t| t != &surface);
        // A closed dialog hands focus (and 2D) back to its parent.
        let parent = surface.parent().and_then(|p| {
            self.panels
                .iter()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &p))
                .cloned()
        });
        let was_shown = self
            .desktop_window
            .as_ref()
            .and_then(|w| w.toplevel())
            .is_some_and(|t| t == &surface);
        if was_shown {
            match &parent {
                Some(p) => self.desktop_window = Some(self.root_window(p)),
                None => self.exit_2d(),
            }
        }
        if let Some(parent) = parent {
            self.focus_window(Some(&parent));
            return;
        }
        let was_focused = self
            .focused
            .as_ref()
            .and_then(|w| w.toplevel())
            .is_some_and(|t| t == &surface);
        if was_focused {
            let next = self
                .space
                .elements()
                .rev()
                .find(|w| w.toplevel().is_some_and(|t| t != &surface))
                .cloned();
            self.focus_window(next.as_ref());
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            tracing::warn!(?err, "failed to track popup");
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    /// Menus: keyboard to the popup, click outside dismisses (smithay popup grabs).
    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return;
        };
        if !self.may_change_focus() {
            surface.send_popup_done();
            return;
        }
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) else {
            return;
        };
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial)
                    || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial)
                    || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }
}
delegate_xdg_shell!(WayrState);

impl WayrState {
    /// The panel of an xdg toplevel.
    pub fn window_for_toplevel(&self, surface: &ToplevelSurface) -> Option<Window> {
        self.panels
            .iter()
            .find(|w| w.toplevel().is_some_and(|t| t == surface))
            .cloned()
    }

    /// The whole output in global coordinates: the 3D view and the host pointer's space.
    pub fn output_area(&self) -> Option<Rectangle<i32, Logical>> {
        let output = self.space.outputs().next()?;
        self.space.output_geometry(output)
    }

    /// The output minus exclusive zones (Waybar): a window's default size, and where 2D
    /// shows windows (`panel_size` sizes and centers them in it).
    pub fn usable_area(&self) -> Option<Rectangle<i32, Logical>> {
        let output = self.space.outputs().next()?;
        let geo = self.space.output_geometry(output)?;
        let mut zone = smithay::desktop::layer_map_for_output(output).non_exclusive_zone();
        zone.loc += geo.loc;
        Some(zone)
    }

    /// Resize and re-place every toplevel for the current usable area (output resize,
    /// exclusive zone change), keeping each window's size factor.
    pub fn reconfigure_windows(&mut self) {
        let Some(area) = self.usable_area() else {
            return;
        };
        tracing::debug!(?area, "reconfiguring windows");
        // Bottom to top, so re-mapping keeps the stacking order.
        let windows: Vec<Window> = self.space.elements().cloned().collect();
        for window in &windows {
            self.space.unmap_elem(window);
        }
        for window in &windows {
            self.apply_window_size(window);
        }
    }

    /// Raise a window, give it keyboard focus, and mark it activated (others deactivated).
    /// In 3D this is the panel with the orange border.
    pub fn focus_window(&mut self, window: Option<&Window>) {
        // A modal dialog takes the keyboard whenever its parent would.
        let target = window.map(|w| self.focus_target(w));
        let window = target.as_ref();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        self.focused = window.cloned();
        self.scene_dirty = true;
        if window.is_none() && self.input_mode == crate::scene::InputMode::Insert {
            self.set_input_mode(crate::scene::InputMode::Navigate);
        }
        if let Some(window) = window {
            self.space.raise_element(window, true);
        }
        for w in self.space.elements() {
            let active = Some(w) == window;
            w.set_activated(active);
            if let Some(t) = w.toplevel()
                && t.is_initial_configure_sent()
            {
                t.send_pending_configure();
            }
        }
        let surface = window
            .and_then(|w| w.toplevel())
            .map(|t| t.wl_surface().clone());
        if self.may_change_focus()
            && let Some(keyboard) = self.seat.get_keyboard()
        {
            keyboard.set_focus(self, surface, serial);
        }
    }

    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
            return;
        };
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
        else {
            return;
        };
        let Some(output_geo) = self.usable_area() else {
            return;
        };
        let window_geo = self.space.element_geometry(window).unwrap_or_default();

        // Target rectangle in the popup parent's coordinate space.
        let mut target = output_geo;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        target.loc -= window_geo.loc;

        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

/// Send initial configures for toplevels and popups on their first commit.
pub fn handle_commit(popups: &mut PopupManager, space: &Space<Window>, surface: &WlSurface) {
    if let Some(window) = space
        .elements()
        .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
    {
        let initial_configure_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
                .unwrap_or(true)
        });
        if !initial_configure_sent && let Some(t) = window.toplevel() {
            t.send_configure();
        }
    }

    popups.commit(surface);
    if let Some(PopupKind::Xdg(popup)) = popups.find_popup(surface)
        && !popup.is_initial_configure_sent()
    {
        // NOTE: initial configure can't fail for a freshly committed popup.
        popup.send_configure().expect("initial popup configure");
    }
}

// --- xdg-decoration -----------------------------------------------------------------

/// Always server-side: the panel border is the decoration, so clients drop their CSD
/// title bars and shadows (which would float in 3D as part of the panel).
impl smithay::wayland::shell::xdg::decoration::XdgDecorationHandler for WayrState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        set_server_side(&toplevel);
    }

    fn request_mode(
        &mut self,
        toplevel: ToplevelSurface,
        _mode: smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
    ) {
        set_server_side(&toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        set_server_side(&toplevel);
    }
}
smithay::delegate_xdg_decoration!(WayrState);

fn set_server_side(toplevel: &ToplevelSurface) {
    use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
    toplevel.with_pending_state(|state| state.decoration_mode = Some(Mode::ServerSide));
    // Before the initial configure, the first commit sends it with this mode.
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure();
    }
}

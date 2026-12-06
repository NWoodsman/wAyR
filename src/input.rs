//! Input routing.
//!
//! - Desktop2D: plain desktop input to the window under the pointer.
//! - Space3D / Navigate: WASD/arrows + QE move, mouse looks (host pointer locked), left
//!   click focuses the aimed panel, `I` enters Insert, `Escape` releases the pointer lock,
//!   `Ctrl+N` flies to rostrum N, `Ctrl+Shift+N` binds it to the current view, `Ctrl+L`
//!   cycles the current rostrum's layout, `Alt+\` opens a terminal, `Alt+Backspace`
//!   closes the panel under the reticle (the nearest hit).
//!   Clients receive nothing.
//! - Host shortcuts are inhibited whenever wayr has control (Insert, or Navigate after a
//!   click); Escape in Navigate returns pointer and keyboard to the host.
//! - Space3D / Insert: keyboard goes to the focused panel; the host pointer is free and is
//!   projected onto the focused panel. `Alt+I`, a double click in the top-left hot corner,
//!   or a double click off the focused panel returns to Navigate.
//!
//! Key releases reach a client only if the matching press did, so switching modes never
//! leaves a key stuck down in a client.
//!
//! Backends translate their native events into these calls (nested host backend today,
//! libinput in M8).

use glam::{Vec2, Vec3};
use smithay::{
    backend::input::{ButtonState, KeyState},
    desktop::{PopupManager, WindowSurfaceType, utils::under_from_surface_tree},
    input::{
        keyboard::{FilterResult, Keycode, Keysym, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent},
    },
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{
    config::{Action, Bindings, Mods},
    scene::{InputMode, ViewMode},
    state::WayrState,
};

/// Movement keys are evdev codes (a position on the keyboard, whatever the layout) and
/// command keys are keysyms; both come from the config's `[bindings]`.
/// Modifier state as reported by a host compositor (nested backend).
#[derive(Debug, Clone, Copy, Default)]
pub struct HostModifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
}

const BTN_LEFT: u32 = 0x110;
/// Insert-mode escape zone: top-left square of the output, in logical px.
pub const HOT_CORNER_PX: f64 = 32.0;
/// Max interval between the two clicks of a double click.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

#[derive(Debug)]
enum KeyAction {
    Forward,
    Intercept,
    /// A bound action; rostrum actions carry the slot (0 = rostrum 1, 9 = rostrum 10).
    Run(Action, Option<usize>),
    SwitchVt(i32),
    Quit,
}

impl WayrState {
    /// Use the host's keymap for our seat (clients get the user's layout).
    pub fn set_keymap(&mut self, keymap: String) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        match keyboard.set_keymap_from_string(self, keymap) {
            Ok(()) => tracing::info!("keymap updated from host"),
            Err(err) => tracing::warn!(?err, "host keymap rejected; keeping the default"),
        }
    }

    /// Reconcile our modifier keys with the host's reported modifier state: synthesize a
    /// press for a modifier the host says is held but whose key never reached us, and its
    /// release when the host drops it.
    pub fn sync_host_modifiers(&mut self, mods: HostModifiers) {
        // (active, synthesized code, codes that count as "really held")
        let table = [
            (mods.shift, 42, [42, 54]),
            (mods.ctrl, 29, [29, 97]),
            (mods.alt, 56, [56, 100]),
            (mods.logo, 125, [125, 126]),
        ];
        for (active, code, real) in table {
            let held = real.iter().any(|c| self.host_held_keys.contains(c));
            let synthetic = self.synthetic_modifiers.contains(&code);
            let time = self.elapsed_ms();
            if active && !held && !synthetic {
                tracing::debug!(code, "synthesizing modifier press reported by host");
                self.synthetic_modifiers.insert(code);
                self.handle_key(Keycode::new(code + 8), KeyState::Pressed, time);
            } else if !active && synthetic {
                self.synthetic_modifiers.remove(&code);
                self.handle_key(Keycode::new(code + 8), KeyState::Released, time);
            }
        }
    }

    pub fn handle_key(&mut self, keycode: Keycode, key_state: KeyState, time: u32) {
        self.note_activity();
        let serial = SERIAL_COUNTER.next_serial();
        let raw = keycode.raw() - 8;
        if key_state == KeyState::Pressed {
            self.host_held_keys.insert(raw);
        } else {
            self.host_held_keys.remove(&raw);
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let code = keycode.raw() - 8; // xkb -> evdev
        let pressed = key_state == KeyState::Pressed;

        let mut action = KeyAction::Intercept;
        keyboard.input::<(), _>(
            self,
            keycode,
            key_state,
            serial,
            time,
            |state, modifiers, keysym| {
                // Layout's Latin symbol if it has one (so `I` works on non-Latin layouts).
                let sym = keysym.raw_latin_sym_or_raw_current_sym();
                // Always ours: Ctrl+Alt+Fn switches VTs (the keymap turns them into
                // XF86Switch_VT_n), Ctrl+Alt+BackSpace quits.
                if pressed {
                    let modified = keysym.modified_sym().raw();
                    if (0x1008_FE01..=0x1008_FE0C).contains(&modified) {
                        action = KeyAction::SwitchVt((modified - 0x1008_FE00) as i32);
                        return FilterResult::Intercept(());
                    }
                }
                // Locked: every other key goes to the lock surface; no shortcuts, and no
                // quitting back to a logged-in console.
                if state.lock.is_locked() {
                    action = KeyAction::Forward;
                    return FilterResult::Forward;
                }
                if pressed && modifiers.ctrl && modifiers.alt && sym == Some(Keysym::BackSpace) {
                    action = KeyAction::Quit;
                    return FilterResult::Intercept(());
                }
                action = state.classify_key(code, sym, pressed, modifiers);
                tracing::debug!(
                    code,
                    pressed,
                    alt = modifiers.alt,
                    ctrl = modifiers.ctrl,
                    shift = modifiers.shift,
                    mode = ?state.input_mode,
                    action = ?action,
                    "key"
                );
                match action {
                    KeyAction::Forward => FilterResult::Forward,
                    _ => FilterResult::Intercept(()),
                }
            },
        );

        match action {
            KeyAction::Run(action, slot) => self.run_action(action, slot),
            KeyAction::SwitchVt(vt) => {
                self.held_keys.clear();
                self.backend.change_vt(vt);
            }
            KeyAction::Quit => {
                tracing::info!("Ctrl+Alt+BackSpace: quitting");
                self.loop_signal.stop();
            }
            KeyAction::Forward | KeyAction::Intercept => {}
        }
    }

    pub fn run_action(&mut self, action: Action, slot: Option<usize>) {
        match action {
            Action::EnterInsert => {
                if self.focused.is_some() {
                    self.set_input_mode(InputMode::Insert);
                }
            }
            Action::LeaveInsert => self.set_input_mode(InputMode::Navigate),
            Action::ReleasePointer => {
                self.pointer_lock_wanted = false;
                self.set_pointer_lock(false);
                self.sync_host_grab();
                self.scene_dirty = true;
            }
            Action::RostrumBind => {
                let pose = crate::rostrum::Pose::of(&self.camera);
                self.rostrums.bind(slot.unwrap_or(0), pose);
                self.scene_dirty = true; // its windows (if any) move with it
            }
            Action::RostrumGo => {
                let from = crate::rostrum::Pose::of(&self.camera);
                if self.view == ViewMode::Desktop2D {
                    self.exit_2d();
                }
                if self.rostrums.fly(slot.unwrap_or(0), from) {
                    self.held_keys.clear();
                    self.scene_dirty = true;
                }
            }
            Action::LayoutCycle => self.cycle_layout(),
            Action::Terminal => self.spawn_terminal(),
            Action::Launcher => self.spawn_launcher(),
            Action::CloseAimed => self.close_aimed(),
            Action::ResetWorkspace => self.reset_workspace(),
            Action::Toggle2D => self.toggle_2d(),
            Action::FocusNext => self.cycle_focus(1),
            Action::FocusPrev => self.cycle_focus(-1),
            Action::Exec(cmd) => self.spawn(&cmd),
        }
    }

    fn classify_key(
        &mut self,
        code: u32,
        sym: Option<Keysym>,
        pressed: bool,
        modifiers: &ModifiersState,
    ) -> KeyAction {
        if !pressed {
            self.held_keys.remove(&code);
            // Modifier releases always go through: the focused client got our modifier
            // state on focus (e.g. Alt still held from Alt+Enter when rofi maps), and
            // only a forwarded key carries the update. Swallowing the release left rofi
            // with Alt stuck, so Return/Escape arrived as Alt+Return/Alt+Escape.
            let modifier = sym.is_some_and(|s| s.is_modifier_key());
            return if self.forwarded_keys.remove(&code) || modifier {
                KeyAction::Forward
            } else {
                KeyAction::Intercept
            };
        }

        // A launcher holding the keyboard gets every key.
        if self.keyboard_layer.is_some() {
            self.forwarded_keys.insert(code);
            return KeyAction::Forward;
        }
        // keyboard-shortcuts-inhibit (VMs, remote desktops): in Insert and 2D the focused
        // window gets every key, our bindings included, except Super+Escape, which
        // toggles the inhibitor.
        let typing = !(self.view == ViewMode::Space3D && self.input_mode == InputMode::Navigate);
        if typing && let Some(inhibitor) = self.focused_inhibitor() {
            let escape =
                modifiers.logo && !modifiers.ctrl && !modifiers.alt && sym == Some(Keysym::Escape);
            if escape {
                if inhibitor.is_active() {
                    tracing::info!("Super+Escape: shortcuts inhibitor paused");
                    inhibitor.inactivate();
                } else {
                    tracing::info!("Super+Escape: shortcuts inhibitor resumed");
                    inhibitor.activate();
                }
                return KeyAction::Intercept;
            }
            if inhibitor.is_active() {
                self.forwarded_keys.insert(code);
                return KeyAction::Forward;
            }
        }
        let bindings = &self.config.bindings;
        let table = match (self.view, self.input_mode) {
            (ViewMode::Desktop2D, _) => &bindings.desktop2d,
            (ViewMode::Space3D, InputMode::Insert) => &bindings.insert,
            (ViewMode::Space3D, InputMode::Navigate) => &bindings.navigate,
        };
        let bound = Bindings::lookup(table, code, sym, Mods::from(modifiers));
        let navigate = self.view == ViewMode::Space3D && self.input_mode == InputMode::Navigate;
        let action = match bound {
            Some((action, slot)) => KeyAction::Run(action, slot),
            // Navigate swallows everything; held movement keys drive the camera.
            None if navigate => {
                if bindings.movement.contains(code) {
                    self.held_keys.insert(code);
                }
                KeyAction::Intercept
            }
            None => KeyAction::Forward,
        };
        if matches!(action, KeyAction::Forward) {
            self.forwarded_keys.insert(code);
        }
        action
    }

    /// Alt+Backspace: ask the panel under the reticle to close (the client may confirm).
    /// Keyboard-only focus (`focus-next` / `focus-prev`). In 3D: the next panel on the
    /// current rostrum, in index order, gets the focus and the camera turns to face it.
    /// In 2D: the next window (any rostrum) is shown instead. Dialogs are skipped; their
    /// parent brings them along.
    fn cycle_focus(&mut self, step: isize) {
        let in_2d = self.view == ViewMode::Desktop2D;
        let candidates: Vec<smithay::desktop::Window> = self
            .panels
            .iter()
            .filter(|w| self.parent_window(w).is_none())
            .filter(|w| in_2d || self.rostrum_of(w) == self.rostrums.current)
            .cloned()
            .collect();
        if candidates.is_empty() {
            return;
        }
        let current = if in_2d {
            self.desktop_window.clone()
        } else {
            self.focused.clone()
        }
        .map(|w| self.root_window(&w));
        let next = match current.and_then(|c| candidates.iter().position(|w| *w == c)) {
            Some(i) => (i as isize + step).rem_euclid(candidates.len() as isize) as usize,
            None if step > 0 => 0,
            None => candidates.len() - 1,
        };
        let window = candidates[next].clone();
        tracing::info!(id = ?self.window_id(&window), "focus cycled");
        if in_2d {
            self.activate_window(&window, "focus-cycle");
            return;
        }
        self.focus_window(Some(&self.focus_target(&window)));
        let geoms = self.panel_geometry();
        if let Some((_, geom)) = geoms.iter().find(|(w, _)| *w == window) {
            let from = crate::rostrum::Pose::of(&self.camera);
            let d = geom.pose.position - self.camera.position;
            if d.length_squared() > 1e-6 {
                let d = d.normalize();
                let to = crate::rostrum::Pose {
                    position: self.camera.position,
                    yaw: (-d.x).atan2(-d.z),
                    pitch: d.y.clamp(-1.0, 1.0).asin(),
                };
                tracing::debug!(
                    ?from,
                    ?to,
                    mid_flight = self.rostrums.flying(),
                    "focus turn"
                );
                self.rostrums.fly_to(from, to);
                self.held_keys.clear();
            }
        }
        self.scene_dirty = true;
    }

    fn close_aimed(&mut self) {
        let geoms = self.panel_geometry();
        let Some(window) = self.aimed_panel(&geoms) else {
            return;
        };
        tracing::info!(id = ?self.window_id(&window), "closing aimed window");
        if let Some(toplevel) = window.toplevel() {
            toplevel.send_close();
        }
    }

    /// Ask the backend to lock (or free) the host pointer. Lock is confirmed asynchronously
    /// (`pointer_locked`); unlocking takes effect immediately.
    pub fn set_pointer_lock(&mut self, lock: bool) {
        self.backend.set_pointer_lock(lock);
        if !lock || self.backend.pointer_lock_is_immediate() {
            self.pointer_locked = lock;
        }
    }

    /// While wayr has control, every key reaches us instead of the host's shortcuts: in
    /// Insert, and in Navigate once a click captured the pointer. Escape in Navigate is the
    /// one way to hand control back to the host (pointer and shortcuts together).
    pub fn sync_host_grab(&mut self) {
        let grab = match self.input_mode {
            InputMode::Insert => true,
            InputMode::Navigate => self.pointer_lock_wanted,
        };
        self.backend.set_shortcuts_inhibit(grab);
    }

    pub fn set_input_mode(&mut self, mode: InputMode) {
        if self.input_mode == mode {
            return;
        }
        tracing::info!(?mode, "input mode");
        self.input_mode = mode;
        self.apply_input_mode();
    }

    /// Pointer lock, shortcut inhibit and client pointer focus for the current mode.
    pub fn apply_input_mode(&mut self) {
        let mode = self.input_mode;
        self.held_keys.clear();
        self.scene_dirty = true;
        self.last_empty_click = None;
        match mode {
            InputMode::Insert => {
                // Free the host pointer; it now points at the focused panel.
                self.set_pointer_lock(false);
            }
            InputMode::Navigate => {
                self.dismiss_focused_popups();
                self.pointer_lock_wanted = true;
                self.set_pointer_lock(true);
                // Clients lose the pointer while navigating.
                if let Some(pointer) = self.seat.get_pointer() {
                    let serial = SERIAL_COUNTER.next_serial();
                    let location = pointer.current_location();
                    pointer.motion(
                        self,
                        None,
                        &MotionEvent {
                            location,
                            serial,
                            time: self.elapsed_ms(),
                        },
                    );
                    pointer.frame(self);
                }
            }
        }
        self.sync_host_grab();
    }

    /// Apply held movement keys. Returns true if the camera moved.
    pub fn tick(&mut self) -> bool {
        let now = std::time::Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().min(0.1);
        self.last_tick = now;
        if self.view != ViewMode::Space3D {
            return false;
        }
        if let Some(window) = self.fill_ready() {
            self.enter_2d_with(window);
        }
        let m = &self.config.bindings.movement;
        let any = |keys: &[u32]| keys.iter().any(|k| self.held_keys.contains(k)) as i32;
        let axis = |pos: &[u32], neg: &[u32]| (any(pos) - any(neg)) as f32;
        let local = Vec3::new(
            axis(&m.right, &m.left),
            axis(&m.up, &m.down),
            axis(&m.forward, &m.back),
        );
        // A flight owns the camera until it lands. Moving cancels a rostrum flight, but
        // not the fly-in to 2D.
        if self.rostrums.flying() {
            if local == Vec3::ZERO || self.pending_2d.is_some() {
                if let Some(pose) = self.rostrums.step(self.flight_secs()) {
                    tracing::trace!(?pose, "flight step");
                    self.camera.position = pose.position;
                    self.camera.yaw = pose.yaw;
                    self.camera.pitch = pose.pitch;
                    self.scene_dirty = true;
                }
                if !self.rostrums.flying() {
                    self.finish_enter_2d();
                }
                return true;
            }
            self.rostrums.cancel_flight();
        }
        if local == Vec3::ZERO || self.input_mode != InputMode::Navigate {
            return false;
        }
        let cam = &self.config.file.camera;
        let fast = any(&m.fast) != 0;
        let speed = cam.move_speed * if fast { cam.fast_multiplier } else { 1.0 };
        self.camera.walk(local, speed * dt);
        self.scene_dirty = true;
        true
    }

    /// Relative pointer motion (host pointer locked).
    pub fn handle_relative_motion(&mut self, dx: f64, dy: f64) {
        self.note_activity();
        if self.lock.is_locked() {
            return;
        }
        if self.view == ViewMode::Space3D
            && self.input_mode == InputMode::Navigate
            && self.pointer_locked
        {
            let sensitivity = self.config.file.camera.look_sensitivity.to_radians();
            self.camera.look(dx as f32, dy as f32, sensitivity);
            self.scene_dirty = true;
        }
    }

    /// Absolute host pointer position, in output coordinates.
    pub fn handle_pointer_motion(&mut self, pos: Point<f64, Logical>, time: u32) {
        self.note_activity();
        self.screen_pointer = pos;
        if self.lock.is_locked() {
            self.lock_pointer_motion(pos, time);
            self.scene_dirty = true; // our cursor moved
            return;
        }
        match (self.view, self.input_mode) {
            (ViewMode::Desktop2D, _) => self.pointer_motion_2d(pos, time),
            (ViewMode::Space3D, InputMode::Insert) => {
                self.pointer_motion_insert(pos, time);
                self.scene_dirty = true; // our cursor moved
            }
            (ViewMode::Space3D, InputMode::Navigate) => {
                if !self.pointer_locked {
                    self.scene_dirty = true; // our cursor moved
                }
            }
        }
    }

    fn pointer_motion_2d(&mut self, pos: Point<f64, Logical>, time: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let under = self.surface_under(pos);
        if under.is_none() {
            // Off any client: clients only reset the cursor on their own surfaces.
            self.cursor.status = CursorImageStatus::default_named();
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: pos,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    /// Project the screen point onto the focused panel and move the client pointer there.
    fn pointer_motion_insert(&mut self, screen: Point<f64, Logical>, time: u32) {
        // The HUD (Waybar, launchers) sits over the scene at its 2D place.
        use smithay::wayland::shell::wlr_layer::Layer;
        if let Some(hit) =
            self.layer_surface_under(screen, &[Layer::Overlay, Layer::Top, Layer::Bottom])
        {
            self.insert_pointer_on_panel = true; // clicks go to it
            if let Some(pointer) = self.seat.get_pointer() {
                let serial = SERIAL_COUNTER.next_serial();
                pointer.motion(
                    self,
                    Some(hit),
                    &MotionEvent {
                        location: screen,
                        serial,
                        time,
                    },
                );
                pointer.frame(self);
            }
            return;
        }
        let Some(focused) = self.focused.clone() else {
            return;
        };
        let Some(area) = self.output_area() else {
            return;
        };
        let ndc = Vec2::new(
            (screen.x / area.size.w as f64 * 2.0 - 1.0) as f32,
            (1.0 - screen.y / area.size.h as f64 * 2.0) as f32,
        );
        let ray = self.camera.ray_through(ndc, self.aspect());
        let geoms = self.panel_geometry();
        let Some((_, panel)) = geoms.iter().find(|(w, _)| *w == focused) else {
            return;
        };

        // Popups float in front of the panel: the nearest popup hit wins, then the panel.
        // All coordinates are window-local (toplevel surface origin = (0, 0)), which serves
        // as the pointer's global space while in Insert.
        let popups = self.popup_geometry(&focused, panel);
        let popup_hit = popups
            .iter()
            .filter_map(|p| p.geom.hit(&ray).map(|(t, uv)| (t, p, uv)))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let target = match popup_hit {
            Some((_, p, uv)) => {
                let point: Point<f64, Logical> = p.geom.surface_point(uv).into();
                let under = under_from_surface_tree(
                    p.popup.wl_surface(),
                    point,
                    p.surface_origin,
                    WindowSurfaceType::ALL,
                );
                Some((point, under))
            }
            None => panel.hit(&ray).map(|(_, uv)| {
                let point: Point<f64, Logical> = panel.surface_point(uv).into();
                let under = focused.surface_under(
                    point,
                    WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
                );
                (point, under)
            }),
        };

        self.insert_pointer_on_panel = target.is_some();
        let (location, under) = match target {
            Some((point, under)) => (point, under.map(|(s, o)| (s, o.to_f64()))),
            None => (Point::from((-1.0, -1.0)), None),
        };
        if under.is_none() {
            self.cursor.status = CursorImageStatus::default_named();
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    pub fn handle_pointer_button(&mut self, button: u32, button_state: ButtonState, time: u32) {
        self.note_activity();
        if self.lock.is_locked() {
            self.forward_button(button, button_state, time);
            return;
        }
        match (self.view, self.input_mode) {
            (ViewMode::Space3D, InputMode::Navigate) => {
                if button == BTN_LEFT && button_state == ButtonState::Released {
                    self.end_drag();
                    return;
                }
                if button != BTN_LEFT || button_state != ButtonState::Pressed {
                    return;
                }
                let ctrl = self
                    .seat
                    .get_keyboard()
                    .is_some_and(|k| k.modifier_state().ctrl);
                if !self.pointer_locked {
                    // First click (re)captures the pointer and the keyboard.
                    self.pointer_lock_wanted = true;
                    self.set_pointer_lock(true);
                    self.sync_host_grab();
                } else if !(ctrl && self.start_drag()) {
                    let geoms = self.panel_geometry();
                    if let Some(window) = self.aimed_panel(&geoms) {
                        self.focus_window(Some(&window));
                    }
                }
                self.scene_dirty = true;
            }
            (ViewMode::Space3D, InputMode::Insert) => {
                // The hot corner always belongs to wAyR, even when the panel fills the view.
                if self.insert_pointer_on_panel && !self.in_hot_corner() {
                    self.last_empty_click = None;
                    self.forward_button(button, button_state, time);
                } else if button == BTN_LEFT && button_state == ButtonState::Pressed {
                    // Hot corner or off the panel: swallow; a double click leaves Insert.
                    let now = std::time::Instant::now();
                    match self.last_empty_click {
                        Some(prev) if now - prev <= DOUBLE_CLICK => {
                            self.last_empty_click = None;
                            self.set_input_mode(InputMode::Navigate);
                        }
                        _ => self.last_empty_click = Some(now),
                    }
                }
                self.scene_dirty = true;
            }
            (ViewMode::Desktop2D, _) if self.in_hot_corner() => {
                // As in Insert: the hot corner is ours; a double click there leaves 2D.
                if button == BTN_LEFT && button_state == ButtonState::Pressed {
                    let now = std::time::Instant::now();
                    match self.last_empty_click {
                        Some(prev) if now - prev <= DOUBLE_CLICK => {
                            self.last_empty_click = None;
                            self.exit_2d();
                        }
                        _ => self.last_empty_click = Some(now),
                    }
                }
            }
            (ViewMode::Desktop2D, _) => {
                if button_state == ButtonState::Pressed
                    && let Some(pointer) = self.seat.get_pointer()
                    && !pointer.is_grabbed()
                {
                    let pos = pointer.current_location();
                    let window = self.space.element_under(pos).map(|(w, _)| w.clone());
                    if let Some(window) = window {
                        self.focus_window(Some(&window));
                    }
                }
                self.forward_button(button, button_state, time);
            }
        }
    }

    /// Close the focused window's menus/popups and end any popup grab.
    fn dismiss_focused_popups(&mut self) {
        let Some(surface) = self
            .focused
            .as_ref()
            .and_then(|w| w.toplevel())
            .map(|t| t.wl_surface().clone())
        else {
            return;
        };
        let popups: Vec<_> = PopupManager::popups_for_surface(&surface).collect();
        for (popup, _) in popups.iter().rev() {
            let _ = PopupManager::dismiss_popup(&surface, popup);
        }
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(pointer) = self.seat.get_pointer() {
            pointer.unset_grab(self, serial, self.elapsed_ms());
        }
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.unset_grab(self);
        }
    }

    pub fn in_hot_corner(&self) -> bool {
        self.screen_pointer.x < HOT_CORNER_PX && self.screen_pointer.y < HOT_CORNER_PX
    }

    fn forward_button(&mut self, button: u32, button_state: ButtonState, time: u32) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state: button_state,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    pub fn handle_pointer_axis(&mut self, frame: AxisFrame) {
        self.note_activity();
        if self.view == ViewMode::Space3D
            && self.input_mode == InputMode::Navigate
            && !self.lock.is_locked()
        {
            self.navigate_wheel(&frame);
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        pointer.axis(self, frame);
        pointer.frame(self);
    }
}

impl WayrState {
    /// Any user input: resets ext-idle-notify timers (swayidle, hypridle).
    fn note_activity(&mut self) {
        self.idle_notifier_state.notify_activity(&self.seat);
        // Input wakes a display that was turned off for idleness.
        self.set_output_power(true);
    }
}

impl WayrState {
    /// How long a camera flight lasts: instant with `[camera] reduced_motion`.
    pub fn flight_secs(&self) -> f32 {
        if self.config.file.camera.reduced_motion {
            0.0
        } else {
            crate::rostrum::FLIGHT_SECS
        }
    }

    /// The keyboard-shortcuts inhibitor of the surface with keyboard focus, if any.
    fn focused_inhibitor(
        &self,
    ) -> Option<smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitor> {
        use smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat;
        let focus = self.seat.get_keyboard()?.current_focus()?;
        self.seat.keyboard_shortcuts_inhibitor_for_surface(&focus)
    }
}

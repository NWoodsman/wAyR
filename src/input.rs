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
    scene::{InputMode, MOVE_SPEED, ViewMode},
    state::WayrState,
};

/// Movement keys are evdev codes: a position on the keyboard, whatever the layout.
/// Command keys (Insert, Escape) are matched by keysym, like compositor bindings.
mod key {
    pub const Q: u32 = 16;
    pub const W: u32 = 17;
    pub const E: u32 = 18;
    pub const A: u32 = 30;
    pub const S: u32 = 31;
    pub const D: u32 = 32;
    pub const LEFT_SHIFT: u32 = 42;
    pub const RIGHT_SHIFT: u32 = 54;
    pub const UP: u32 = 103;
    pub const LEFT: u32 = 105;
    pub const RIGHT: u32 = 106;
    pub const DOWN: u32 = 108;
    pub const MOVEMENT: [u32; 12] = [
        W,
        A,
        S,
        D,
        UP,
        LEFT,
        DOWN,
        RIGHT,
        Q,
        E,
        LEFT_SHIFT,
        RIGHT_SHIFT,
    ];
}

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
    EnterInsert,
    LeaveInsert,
    ReleaseLock,
    /// Slot index (0 = rostrum 1, 9 = rostrum 10).
    BindRostrum(usize),
    FlyRostrum(usize),
    CycleLayout,
    SpawnTerminal,
    CloseAimed,
    Toggle2D,
    SpawnLauncher,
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
            KeyAction::EnterInsert => self.set_input_mode(InputMode::Insert),
            KeyAction::LeaveInsert => self.set_input_mode(InputMode::Navigate),
            KeyAction::ReleaseLock => {
                self.pointer_lock_wanted = false;
                self.set_pointer_lock(false);
                self.sync_host_grab();
                self.scene_dirty = true;
            }
            KeyAction::BindRostrum(slot) => {
                let pose = crate::rostrum::Pose::of(&self.camera);
                self.rostrums.bind(slot, pose);
                self.scene_dirty = true; // its windows (if any) move with it
            }
            KeyAction::FlyRostrum(slot) => {
                let from = crate::rostrum::Pose::of(&self.camera);
                if self.rostrums.fly(slot, from) {
                    self.held_keys.clear();
                    self.scene_dirty = true;
                }
            }
            KeyAction::CycleLayout => self.cycle_layout(),
            KeyAction::SpawnTerminal => self.spawn_terminal(),
            KeyAction::CloseAimed => self.close_aimed(),
            KeyAction::Toggle2D => self.toggle_2d(),
            KeyAction::SpawnLauncher => self.spawn_launcher(),
            KeyAction::Forward | KeyAction::Intercept => {}
        }
    }

    fn classify_key(
        &mut self,
        code: u32,
        sym: Option<Keysym>,
        pressed: bool,
        modifiers: &ModifiersState,
    ) -> KeyAction {
        let alt = modifiers.alt;
        let is_i = matches!(sym, Some(Keysym::i | Keysym::I));
        if !pressed {
            self.held_keys.remove(&code);
            return if self.forwarded_keys.remove(&code) {
                KeyAction::Forward
            } else {
                KeyAction::Intercept
            };
        }

        let is_f = matches!(sym, Some(Keysym::f | Keysym::F));
        let action = match (self.view, self.input_mode) {
            // A launcher holding the keyboard gets every key.
            _ if self.keyboard_layer.is_some() => KeyAction::Forward,
            _ if alt && is_f => KeyAction::Toggle2D,
            (ViewMode::Desktop2D, _) => KeyAction::Forward,
            (ViewMode::Space3D, InputMode::Insert) => {
                if is_i && alt {
                    KeyAction::LeaveInsert
                } else {
                    KeyAction::Forward
                }
            }
            (ViewMode::Space3D, InputMode::Navigate) => match code {
                _ if is_i && self.focused.is_some() => KeyAction::EnterInsert,
                _ if sym == Some(Keysym::Escape) => KeyAction::ReleaseLock,
                _ if modifiers.ctrl && matches!(sym, Some(Keysym::l | Keysym::L)) => {
                    KeyAction::CycleLayout
                }
                _ if alt && sym == Some(Keysym::backslash) => KeyAction::SpawnTerminal,
                _ if alt && sym == Some(Keysym::BackSpace) => KeyAction::CloseAimed,
                _ if alt && sym == Some(Keysym::Return) => KeyAction::SpawnLauncher,
                // Digits by position, so Shift (which turns 1 into !) doesn't matter.
                c if modifiers.ctrl && crate::rostrum::slot_for_key(c).is_some() => {
                    let slot = crate::rostrum::slot_for_key(c).unwrap_or(0);
                    if modifiers.shift {
                        KeyAction::BindRostrum(slot)
                    } else {
                        KeyAction::FlyRostrum(slot)
                    }
                }
                c if key::MOVEMENT.contains(&c) => {
                    self.held_keys.insert(c);
                    KeyAction::Intercept
                }
                _ => KeyAction::Intercept,
            },
        };
        if matches!(action, KeyAction::Forward) {
            self.forwarded_keys.insert(code);
        }
        action
    }

    /// Alt+Backspace: ask the panel under the reticle to close (the client may confirm).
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
        if !lock {
            self.pointer_locked = false;
        }
    }

    /// While wayr has control, every key reaches us instead of the host's shortcuts: in
    /// Insert, and in Navigate once a click captured the pointer. Escape in Navigate is the
    /// one way to hand control back to the host (pointer and shortcuts together).
    fn sync_host_grab(&mut self) {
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
        let held = |k| self.held_keys.contains(&k);
        let any = |ks: [u32; 2]| ks.iter().any(|&k| held(k)) as i32;
        let axis = |pos, neg| (any(pos) - any(neg)) as f32;
        let local = Vec3::new(
            axis([key::D, key::RIGHT], [key::A, key::LEFT]),
            axis([key::E, key::E], [key::Q, key::Q]),
            axis([key::W, key::UP], [key::S, key::DOWN]),
        );
        // A flight owns the camera until it lands. Moving cancels a rostrum flight, but
        // not the fly-in to 2D.
        if self.rostrums.flying() {
            if local == Vec3::ZERO || self.pending_2d.is_some() {
                if let Some(pose) = self.rostrums.step() {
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
        let fast = held(key::LEFT_SHIFT) || held(key::RIGHT_SHIFT);
        let speed = MOVE_SPEED * if fast { 3.0 } else { 1.0 };
        self.camera.walk(local, speed * dt);
        self.scene_dirty = true;
        true
    }

    /// Relative pointer motion (host pointer locked).
    pub fn handle_relative_motion(&mut self, dx: f64, dy: f64) {
        if self.view == ViewMode::Space3D
            && self.input_mode == InputMode::Navigate
            && self.pointer_locked
        {
            self.camera.look(dx as f32, dy as f32);
            self.scene_dirty = true;
        }
    }

    /// Absolute host pointer position, in output coordinates.
    pub fn handle_pointer_motion(&mut self, pos: Point<f64, Logical>, time: u32) {
        self.screen_pointer = pos;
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
        match (self.view, self.input_mode) {
            (ViewMode::Space3D, InputMode::Navigate) => {
                if button != BTN_LEFT || button_state != ButtonState::Pressed {
                    return;
                }
                if !self.pointer_locked {
                    // First click (re)captures the pointer and the keyboard.
                    self.pointer_lock_wanted = true;
                    self.set_pointer_lock(true);
                    self.sync_host_grab();
                } else {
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
        if self.view == ViewMode::Space3D && self.input_mode == InputMode::Navigate {
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        pointer.axis(self, frame);
        pointer.frame(self);
    }
}

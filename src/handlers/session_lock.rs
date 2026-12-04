//! ext-session-lock (swaylock, hyprlock, gtklock).
//!
//! While locked, the frame is only the locker's surface, flat and full-screen (black
//! until it draws): no 3D pass, no windows, no HUD, and no frame callbacks for them. All
//! keyboard and pointer input goes to the lock surface, and wAyR's own shortcuts are off
//! (except VT switching, which needs a login on the other console anyway). Ctrl+Alt+
//! BackSpace doesn't quit while locked, since that would drop back to a logged-in TTY.
//!
//! **Fail closed:** if the locker dies without unlocking, the session stays locked and
//! black. Running a new locker (`swaylock` from another TTY or SSH session with
//! `WAYLAND_DISPLAY` set) takes over and can unlock.
//!
//! The lock is confirmed to the locker (`locked` event) only after the first frame that
//! no longer shows the session has been rendered.

use smithay::{
    input::pointer::MotionEvent,
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    utils::{Logical, Point, SERIAL_COUNTER, Size},
    wayland::session_lock::{
        LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
    },
};

use crate::state::WayrState;

// One instance (in `WayrState`), so the size difference between variants is moot.
#[allow(clippy::large_enum_variant)]
#[derive(Default)]
pub enum LockState {
    #[default]
    Unlocked,
    Locked {
        /// Waiting for a blank frame before telling the locker the session is locked.
        pending: Option<SessionLocker>,
        /// The locker's surface for our output (none yet, or the locker died).
        surface: Option<LockSurface>,
    },
}

impl LockState {
    pub fn is_locked(&self) -> bool {
        matches!(self, LockState::Locked { .. })
    }

    /// The lock surface to show, while locked.
    pub fn surface(&self) -> Option<&LockSurface> {
        match self {
            LockState::Locked {
                surface: Some(s), ..
            } if s.alive() => Some(s),
            _ => None,
        }
    }
}

impl SessionLockHandler for WayrState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        tracing::info!("session lock requested");
        let was_locked = self.lock.is_locked();
        // A new locker replaces a dead (or live) one; keep showing black until it draws.
        self.lock = LockState::Locked {
            pending: Some(confirmation),
            surface: None,
        };
        if !was_locked {
            // Nothing in the session keeps the keyboard or pointer.
            let serial = SERIAL_COUNTER.next_serial();
            if let Some(keyboard) = self.seat.get_keyboard() {
                keyboard.set_focus(self, None, serial);
            }
            let pos = self.screen_pointer;
            self.lock_pointer_motion(pos, self.elapsed_ms());
            // Out of mouselook: the pointer is a plain cursor for the locker.
            self.held_keys.clear();
            self.drag = None;
            self.pointer_lock_wanted = false;
            self.set_pointer_lock(false);
            self.backend.set_shortcuts_inhibit(true);
        }
        self.scene_dirty = true;
    }

    fn unlock(&mut self) {
        tracing::info!("session unlocked");
        self.lock = LockState::Unlocked;
        self.scene_dirty = true;
        // Back to the window that had focus. Insert resumes; Navigate leaves the pointer
        // free until a click captures it (as after Escape).
        let focused = self.focused.clone();
        self.focus_window(focused.as_ref());
        if self.input_mode == crate::scene::InputMode::Insert {
            self.apply_input_mode();
        } else {
            self.sync_host_grab();
        }
    }

    fn new_surface(&mut self, surface: LockSurface, _output: WlOutput) {
        // One output for now: the surface covers all of it.
        let size = self.output_area().map(|r| r.size).unwrap_or_default();
        let LockState::Locked { surface: slot, .. } = &mut self.lock else {
            return;
        };
        surface.with_pending_state(|state| {
            state.size = Some(Size::from((size.w.max(1) as u32, size.h.max(1) as u32)));
        });
        surface.send_configure();
        let wl_surface = surface.wl_surface().clone();
        *slot = Some(surface);
        self.focus_lock_surface(&wl_surface);
        self.scene_dirty = true;
    }
}
smithay::delegate_session_lock!(WayrState);

impl WayrState {
    /// Keyboard (and pointer) to the lock surface.
    fn focus_lock_surface(&mut self, surface: &WlSurface) {
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Some(surface.clone()), serial);
        }
        let pos = self.screen_pointer;
        self.lock_pointer_motion(pos, self.elapsed_ms());
    }

    /// Pointer motion while locked: to the lock surface, which covers the output.
    pub fn lock_pointer_motion(&mut self, pos: Point<f64, Logical>, time: u32) {
        let origin = self.output_area().map(|r| r.loc).unwrap_or_default();
        let under = self
            .lock
            .surface()
            .map(|s| (s.wl_surface().clone(), origin.to_f64()));
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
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

    /// Whether ordinary keyboard focus changes (windows, layers, popups) may happen.
    pub fn may_change_focus(&self) -> bool {
        !self.lock.is_locked()
    }

    /// Per frame while locked: follow output size changes, keep the lock surface focused.
    pub fn sync_lock_surface(&mut self) {
        let Some(surface) = self.lock.surface().cloned() else {
            return;
        };
        if let Some(area) = self.output_area() {
            let want = Size::from((area.size.w.max(1) as u32, area.size.h.max(1) as u32));
            if surface.with_pending_state(|s| s.size) != Some(want) {
                surface.with_pending_state(|s| s.size = Some(want));
                surface.send_configure();
            }
        }
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .is_some_and(|f| &f == surface.wl_surface());
        if !focused {
            self.focus_lock_surface(&surface.wl_surface().clone());
        }
    }

    /// A frame without the session's contents has been rendered: tell the locker.
    pub fn confirm_lock(&mut self) {
        if let LockState::Locked { pending, .. } = &mut self.lock
            && let Some(locker) = pending.take()
        {
            locker.lock();
            tracing::info!("session locked");
        }
    }
}

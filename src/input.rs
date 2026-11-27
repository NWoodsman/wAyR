//! Input routing. M0: plain 2D desktop input (this becomes the Desktop2D path).
//! The Space3D path (WASD + mouselook, aim, click-to-2D) is added in M2.
//!
//! Backends translate their native events into these calls: the nested host backend
//! today, a libinput adapter in M8.

use smithay::{
    backend::input::{ButtonState, KeyState},
    input::{
        keyboard::{FilterResult, Keycode},
        pointer::{AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent},
    },
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{scene::ViewMode, state::WayrState};

impl WayrState {
    pub fn handle_key(&mut self, keycode: Keycode, key_state: KeyState, time: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        keyboard.input::<(), _>(
            self,
            keycode,
            key_state,
            serial,
            time,
            |_state, _modifiers, _keysym| {
                // Compositor hotkeys (rostrums, 2D toggle, layouts) hook in here.
                FilterResult::Forward
            },
        );
    }

    /// Absolute pointer position in global logical coordinates.
    pub fn handle_pointer_motion(&mut self, pos: Point<f64, Logical>, time: u32) {
        if self.view == ViewMode::Space3D {
            return; // M2: mouselook + aim instead.
        }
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

    pub fn handle_pointer_button(&mut self, button: u32, button_state: ButtonState, time: u32) {
        if self.view == ViewMode::Space3D {
            return; // M2: click on the aimed panel enters 2D (M5).
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();

        if button_state == ButtonState::Pressed && !pointer.is_grabbed() {
            let pos = pointer.current_location();
            let window = self.space.element_under(pos).map(|(w, _)| w.clone());
            if let Some(window) = window {
                self.focus_window(Some(&window));
            }
        }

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
        if self.view == ViewMode::Space3D {
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        pointer.axis(self, frame);
        pointer.frame(self);
    }
}

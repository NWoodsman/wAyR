//! Dialogs and other child toplevels (`xdg_toplevel.set_parent`, `xdg-dialog-v1`),
//! plan §9.2: a file chooser or "save changes?" belongs to its parent window.
//!
//! - In 3D a child isn't part of its rostrum's layout: it floats centered in front of
//!   its parent panel at the same pixel density, `DIALOG_LIFT_M` nearer per level, and
//!   moves with it.
//! - In 2D the shown window is the root of its family: the parent stays and its children
//!   are drawn (and take input) over it, each centered in the usable area.
//! - A modal child (`xdg-dialog-v1`) takes the keyboard whenever its parent would.

// Window hashes by pointer identity, so its interior mutability is harmless as a key.
#![allow(clippy::mutable_key_type)]

use smithay::{desktop::Window, wayland::shell::xdg::ToplevelSurface};

use crate::state::WayrState;

/// How far in front of its parent a child panel floats, per level (meters).
pub const DIALOG_LIFT_M: f32 = 0.05;

impl WayrState {
    /// The panel this window is a child of, if any.
    pub fn parent_window(&self, window: &Window) -> Option<Window> {
        let parent = window.toplevel()?.parent()?;
        self.panels
            .iter()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &parent))
            .filter(|p| *p != window)
            .cloned()
    }

    /// The top of the window's family (itself if it has no parent panel).
    pub fn root_window(&self, window: &Window) -> Window {
        let mut current = window.clone();
        // Bounded: a client could make a parent cycle.
        for _ in 0..16 {
            match self.parent_window(&current) {
                Some(p) => current = p,
                None => break,
            }
        }
        current
    }

    /// How many parents up the root is.
    pub fn dialog_depth(&self, window: &Window) -> usize {
        let mut depth = 0;
        let mut current = window.clone();
        while let Some(p) = self.parent_window(&current) {
            depth += 1;
            current = p;
            if depth >= 16 {
                break;
            }
        }
        depth
    }

    /// Every descendant of `window`, oldest first (later ones draw on top).
    pub fn descendants(&self, window: &Window) -> Vec<Window> {
        self.panels
            .iter()
            .filter(|w| *w != window && self.dialog_depth(w) > 0 && &self.root_window(w) == window)
            .cloned()
            .collect()
    }

    /// The windows 2D shows, front to back: the family of the shown window (its newest
    /// dialog first), or every window when none is chosen (`--view 2d`).
    pub fn shown_2d(&self) -> Vec<Window> {
        match &self.desktop_window {
            Some(root) => {
                let mut family = self.descendants(root);
                family.reverse();
                family.push(root.clone());
                family
            }
            None => self.space.elements().rev().cloned().collect(),
        }
    }

    /// Where keyboard focus for `window` goes: its newest modal descendant, if any.
    pub fn focus_target(&self, window: &Window) -> Window {
        let modal = self
            .descendants(window)
            .into_iter()
            .rev()
            .find(|w| w.toplevel().is_some_and(|t| self.modal.contains(t)));
        modal.unwrap_or_else(|| window.clone())
    }
}

impl smithay::wayland::shell::xdg::dialog::XdgDialogHandler for WayrState {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        if is_modal {
            self.modal.push(toplevel);
        } else {
            self.modal.retain(|t| t != &toplevel);
        }
    }
}
smithay::delegate_xdg_dialog!(WayrState);

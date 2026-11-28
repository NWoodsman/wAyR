pub mod nested;

use smithay::backend::{allocator::dmabuf::Dmabuf, renderer::ImportDma};

/// Backend-specific data owned by the compositor state.
/// The udev/DRM backend joins as a second variant in M8.
pub enum Backend {
    Nested(Box<nested::NestedData>),
}

impl Backend {
    /// Validate a client dmabuf by importing it into the renderer.
    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        match self {
            Backend::Nested(data) => data.renderer().import_dmabuf(dmabuf, None).is_ok(),
        }
    }

    /// Lock the host pointer for mouselook (relative motion), or release it.
    pub fn set_pointer_lock(&mut self, lock: bool) {
        match self {
            Backend::Nested(data) => data.set_pointer_lock(lock),
        }
    }

    /// Ask the host to pass its own keyboard shortcuts through to us (Insert mode).
    pub fn set_shortcuts_inhibit(&mut self, inhibit: bool) {
        match self {
            Backend::Nested(data) => data.set_shortcuts_inhibit(inhibit),
        }
    }

    /// A client asked to keep the system awake (video, presentations).
    pub fn set_idle_inhibit(&mut self, inhibit: bool) {
        match self {
            Backend::Nested(data) => data.set_idle_inhibit(inhibit),
        }
    }

    /// Flush outgoing requests to the host/display (called once per event-loop iteration).
    pub fn flush(&self) {
        match self {
            Backend::Nested(data) => data.flush(),
        }
    }
}

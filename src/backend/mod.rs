pub mod drm;
pub mod frame;
pub mod nested;

use smithay::backend::{allocator::dmabuf::Dmabuf, renderer::ImportDma};

/// Backend-specific data owned by the compositor state.
pub enum Backend {
    /// A window inside another Wayland compositor (development, waypipe).
    Nested(Box<nested::NestedData>),
    /// Standalone on a GPU and monitor, from a text console.
    Drm(Box<drm::DrmData>),
}

impl Backend {
    /// Validate a client dmabuf by importing it into the renderer.
    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        match self {
            Backend::Nested(data) => data.renderer().import_dmabuf(dmabuf, None).is_ok(),
            Backend::Drm(data) => data.renderer().import_dmabuf(dmabuf, None).is_ok(),
        }
    }

    /// Lock the pointer for mouselook (relative motion), or release it.
    pub fn set_pointer_lock(&mut self, lock: bool) {
        match self {
            Backend::Nested(data) => data.set_pointer_lock(lock),
            // We own the input devices: motion is relative already.
            Backend::Drm(_) => {}
        }
    }

    /// Whether a pointer lock takes effect at once (no host to confirm it).
    pub fn pointer_lock_is_immediate(&self) -> bool {
        matches!(self, Backend::Drm(_))
    }

    /// Ask the host to pass its own keyboard shortcuts through to us.
    pub fn set_shortcuts_inhibit(&mut self, inhibit: bool) {
        match self {
            Backend::Nested(data) => data.set_shortcuts_inhibit(inhibit),
            Backend::Drm(_) => {}
        }
    }

    /// A client asked to keep the system awake (video, presentations).
    pub fn set_idle_inhibit(&mut self, inhibit: bool) {
        match self {
            Backend::Nested(data) => data.set_idle_inhibit(inhibit),
            // No screen blanking of our own yet.
            Backend::Drm(_) => {}
        }
    }

    /// `[input.touchpad]` / `[input.mouse]` changed: reconfigure the devices we own.
    pub fn apply_input_config(&mut self, input: &crate::config::InputConfig) {
        match self {
            // The host configures its own devices.
            Backend::Nested(_) => {}
            Backend::Drm(data) => data.apply_input_config(input),
        }
    }

    /// dev_t of the render node, for capture dmabufs.
    pub fn render_dev(&self) -> u64 {
        match self {
            Backend::Nested(data) => data.render_dev,
            Backend::Drm(data) => data.render_dev,
        }
    }

    /// Ctrl+Alt+Fn: switch virtual terminals (standalone only).
    pub fn change_vt(&mut self, vt: i32) {
        if let Backend::Drm(data) = self {
            data.change_vt(vt);
        }
    }

    /// Display power (wlr-output-power-management). DRM: DPMS off / back on. Nested: the
    /// host window keeps showing the last frame.
    pub fn set_output_power(&mut self, on: bool) {
        if let Backend::Drm(data) = self {
            data.set_output_power(on);
        }
    }

    /// Flush outgoing requests to the host/display (called once per event-loop iteration).
    pub fn flush(&self) {
        match self {
            Backend::Nested(data) => data.flush(),
            Backend::Drm(_) => {}
        }
    }
}

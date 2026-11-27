pub mod winit;

use smithay::backend::{allocator::dmabuf::Dmabuf, renderer::ImportDma};

/// Backend-specific data owned by the compositor state.
/// The udev/DRM backend joins as a second variant in M8.
pub enum Backend {
    Winit(winit::WinitData),
}

impl Backend {
    /// Validate a client dmabuf by importing it into the renderer.
    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        match self {
            Backend::Winit(data) => data.backend.renderer().import_dmabuf(dmabuf, None).is_ok(),
        }
    }
}

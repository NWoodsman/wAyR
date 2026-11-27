//! Compositor-drawn pointer cursor.
//!
//! The cursor is always rendered by wAyR. That's required on the DRM backend, and on the
//! nested backend it keeps behavior identical (the host cursor is hidden). Sources:
//! - `CursorImageStatus::Surface`: a client-provided cursor surface (`wl_pointer.set_cursor`).
//! - `CursorImageStatus::Named`: an xcursor theme icon (`wp_cursor_shape_v1`, or our default).
//!   Theme from `XCURSOR_THEME`/`XCURSOR_SIZE`, with a built-in arrow if nothing loads.

use std::{collections::HashMap, time::Duration};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            ImportAll, ImportMem, Renderer,
            element::{
                Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                render_elements,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
        },
    },
    desktop::utils::send_frames_surface_tree,
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    output::Output,
    reexports::wayland_server::Resource,
    utils::{Logical, Physical, Point, Transform},
    wayland::compositor::with_states,
};

render_elements! {
    pub CursorRenderElement<R> where R: ImportAll + ImportMem;
    Surface = WaylandSurfaceRenderElement<R>,
    Memory = MemoryRenderBufferRenderElement<R>,
}

struct NamedCursor {
    buffer: MemoryRenderBuffer,
    hotspot: Point<i32, Logical>,
}

pub struct Cursor {
    pub status: CursorImageStatus,
    theme: xcursor::CursorTheme,
    size: u32,
    cache: HashMap<CursorIcon, Option<NamedCursor>>,
    fallback: NamedCursor,
}

impl Cursor {
    pub fn new() -> Self {
        let theme_name = std::env::var("XCURSOR_THEME").unwrap_or_else(|_| "default".into());
        let size = std::env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(24);
        tracing::info!(theme = theme_name, size, "cursor theme");
        Self {
            status: CursorImageStatus::default_named(),
            theme: xcursor::CursorTheme::load(&theme_name),
            size,
            cache: HashMap::new(),
            fallback: builtin_arrow(),
        }
    }

    /// Render elements for the cursor at `location` (output-local logical coordinates).
    pub fn render_elements<R>(
        &mut self,
        renderer: &mut R,
        location: Point<f64, Logical>,
        scale: f64,
    ) -> Vec<CursorRenderElement<R>>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Send + Clone + 'static,
    {
        match self.status.clone() {
            CursorImageStatus::Hidden => Vec::new(),
            CursorImageStatus::Surface(surface) => {
                if !surface.is_alive() {
                    self.status = CursorImageStatus::default_named();
                    return self.render_elements(renderer, location, scale);
                }
                let hotspot = with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|d| d.lock().unwrap().hotspot)
                        .unwrap_or_default()
                });
                let pos = (location - hotspot.to_f64()).to_physical_precise_round(scale);
                render_elements_from_surface_tree(renderer, &surface, pos, scale, 1.0, Kind::Cursor)
            }
            CursorImageStatus::Named(icon) => {
                let named = self.named(icon);
                let pos: Point<f64, Physical> =
                    (location - named.hotspot.to_f64()).to_physical(scale);
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    pos,
                    &named.buffer,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                ) {
                    Ok(elem) => vec![CursorRenderElement::Memory(elem)],
                    Err(err) => {
                        tracing::warn!(?err, "failed to upload cursor image");
                        Vec::new()
                    }
                }
            }
        }
    }

    /// Frame callbacks for a client cursor surface (animated cursors).
    pub fn send_frames(&self, output: &Output, time: Duration) {
        if let CursorImageStatus::Surface(surface) = &self.status {
            send_frames_surface_tree(surface, output, time, Some(Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
    }

    fn named(&mut self, icon: CursorIcon) -> &NamedCursor {
        // Misses are cached as None so a missing icon isn't looked up every frame.
        let (theme, size) = (&self.theme, self.size);
        let entry = self
            .cache
            .entry(icon)
            .or_insert_with(|| load_xcursor(theme, icon, size));
        match entry {
            Some(cursor) => cursor,
            None => &self.fallback,
        }
    }
}

fn load_xcursor(theme: &xcursor::CursorTheme, icon: CursorIcon, size: u32) -> Option<NamedCursor> {
    let Some(path) = std::iter::once(icon.name())
        .chain(icon.alt_names().iter().copied())
        .find_map(|name| theme.load_icon(name))
    else {
        tracing::debug!(
            ?icon,
            "cursor icon not found in theme; using built-in arrow"
        );
        return None;
    };
    let images = match std::fs::read(&path) {
        Ok(data) => xcursor::parser::parse_xcursor(&data),
        Err(err) => {
            tracing::debug!(?path, ?err, "failed to read cursor file");
            return None;
        }
    };
    let Some(images) = images else {
        tracing::debug!(?path, "failed to parse cursor file");
        return None;
    };

    // Nearest nominal size; first frame only (animated themes are rare for pointers).
    let nearest = images
        .iter()
        .min_by_key(|img| (img.size as i64 - size as i64).abs())?
        .size;
    let image = images.iter().find(|img| img.size == nearest)?;

    Some(NamedCursor {
        // `pixels_rgba` is misnamed: it holds the raw file bytes, i.e. little-endian ARGB
        // (B,G,R,A in memory) = DRM ARGB8888. `pixels_argb` is a byte-swapped copy.
        buffer: MemoryRenderBuffer::from_slice(
            &image.pixels_rgba,
            Fourcc::Argb8888,
            (image.width as i32, image.height as i32),
            1,
            Transform::Normal,
            None,
        ),
        hotspot: (image.xhot as i32, image.yhot as i32).into(),
    })
}

/// A plain arrow used when no xcursor theme is available.
fn builtin_arrow() -> NamedCursor {
    const ARROW: &[&str] = &[
        "#           ",
        "##          ",
        "#.#         ",
        "#..#        ",
        "#...#       ",
        "#....#      ",
        "#.....#     ",
        "#......#    ",
        "#.......#   ",
        "#........#  ",
        "#.........# ",
        "#......#####",
        "#...#..#    ",
        "#..##..#    ",
        "#.#  #..#   ",
        "##   #..#   ",
        "#     #..#  ",
        "      #..#  ",
        "       ##   ",
    ];
    const SCALE: usize = 2;
    let (w, h) = (ARROW[0].len() * SCALE, ARROW.len() * SCALE);
    let mut pixels = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            // BGRA byte order = little-endian ARGB8888, premultiplied.
            let bgra = match ARROW[y / SCALE].as_bytes()[x / SCALE] {
                b'#' => [0, 0, 0, 255],
                b'.' => [255, 255, 255, 255],
                _ => [0, 0, 0, 0],
            };
            pixels[(y * w + x) * 4..][..4].copy_from_slice(&bgra);
        }
    }
    NamedCursor {
        buffer: MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Argb8888,
            (w as i32, h as i32),
            1,
            Transform::Normal,
            None,
        ),
        hotspot: (0, 0).into(),
    }
}

//! wlr-screencopy-unstable-v1 (v3): output capture for grim, wf-recorder, OBS (wlrobs)
//! and xdg-desktop-portal-wlr (browser screen sharing).
//!
//! What is captured is the finished frame, the 3D view plus HUD as you see it (plan §9.5).
//! Clients get `wl_shm` XRGB8888 or a `linux_dmabuf` XRGB8888 buffer of the output's
//! physical size (or of the requested region).
//!
//! A `copy` is served by the next rendered frame; the scene is marked dirty so that frame
//! comes even when nothing moves. `copy_with_damage` waits for a frame that changed, as
//! the protocol asks, so a recorder of a still scene receives nothing until it changes.
//! Damage is reported as the whole region.
//!
//! Once per frame that has captures, the backend draws the frame (with or without the
//! cursor, per `overlay_cursor`) into an offscreen texture: DRM renders its frame's
//! elements again, nested draws its finished host buffer (so nested captures always show
//! the cursor). Each capture then reads its region back (shm) or has it drawn into its
//! dmabuf. Everything is drawn with textured quads, never `glBlitFramebuffer`: on NVIDIA,
//! blits out of an imported dmabuf silently write nothing.

use std::sync::atomic::{AtomicBool, Ordering};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, ExportMem, Frame as _, ImportDma, Offscreen, Renderer as _,
            TextureMapping,
            gles::{GlesRenderer, GlesTarget, GlesTexture},
        },
    },
    output::Output,
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            protocol::{wl_buffer::WlBuffer, wl_shm},
        },
    },
    utils::{Buffer, Clock, Monotonic, Physical, Rectangle, Size, Transform},
    wayland::{dmabuf::get_dmabuf, shm::with_buffer_contents_mut},
};

use crate::state::WayrState;

const VERSION: u32 = 3;

pub struct ScreencopyState {
    pending: Vec<PendingCopy>,
    clock: Clock<Monotonic>,
}

impl ScreencopyState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<WayrState, ZwlrScreencopyManagerV1, _>(VERSION, ());
        Self {
            pending: Vec::new(),
            clock: Clock::new(),
        }
    }

    /// Serve every copy this frame can (`damaged`: it differs from the previous frame).
    /// `fill` draws the whole frame into the given offscreen target, with or without the
    /// cursor; it only runs when there is something to serve.
    pub fn serve(
        &mut self,
        renderer: &mut GlesRenderer,
        size: Size<i32, Physical>,
        damaged: bool,
        mut fill: impl FnMut(&mut GlesRenderer, &mut GlesTarget<'_>, bool) -> anyhow::Result<()>,
    ) {
        if !self.pending.iter().any(|c| damaged || !c.with_damage) {
            return;
        }
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|c| damaged || !c.with_damage);
        self.pending = waiting;
        let now: std::time::Duration = self.clock.now().into();
        for with_cursor in [false, true] {
            let copies: Vec<&PendingCopy> = ready
                .iter()
                .filter(|c| c.overlay_cursor == with_cursor && c.frame.is_alive())
                .collect();
            if copies.is_empty() {
                continue;
            }
            let mut full = match render_full(renderer, size, |r, t| fill(r, t, with_cursor)) {
                Ok(t) => t,
                Err(err) => {
                    tracing::warn!(?err, "screencopy: drawing the frame failed");
                    copies.iter().for_each(|c| c.frame.failed());
                    continue;
                }
            };
            for copy in copies {
                match copy_region(renderer, &mut full, size.h, copy) {
                    Ok(()) => {
                        let region = copy.region;
                        copy.frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
                        if copy.with_damage {
                            copy.frame
                                .damage(0, 0, region.size.w as u32, region.size.h as u32);
                        }
                        let secs = now.as_secs();
                        copy.frame
                            .ready((secs >> 32) as u32, secs as u32, now.subsec_nanos());
                    }
                    Err(err) => {
                        tracing::warn!(?err, "screencopy: copy failed");
                        copy.frame.failed();
                    }
                }
            }
        }
    }
}

/// A `copy` waiting for the next suitable frame.
struct PendingCopy {
    frame: ZwlrScreencopyFrameV1,
    buffer: WlBuffer,
    /// Physical pixels, within the output.
    region: Rectangle<i32, Physical>,
    overlay_cursor: bool,
    with_damage: bool,
}

/// User data of a frame object.
pub struct FrameData {
    region: Option<Rectangle<i32, Physical>>,
    overlay_cursor: bool,
    used: AtomicBool,
}

/// The whole frame in a fresh offscreen texture.
fn render_full(
    renderer: &mut GlesRenderer,
    size: Size<i32, Physical>,
    fill: impl FnOnce(&mut GlesRenderer, &mut GlesTarget<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<GlesTexture> {
    let buffer_size = Size::<i32, Buffer>::from((size.w, size.h));
    let mut texture: GlesTexture =
        Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Xrgb8888, buffer_size)?;
    {
        let mut target = renderer.bind(&mut texture)?;
        fill(renderer, &mut target)?;
    }
    Ok(texture)
}

/// Draw `src` (a rectangle of `texture`, in its pixels) over all of `target`, which is
/// `size` big.
pub fn draw_texture(
    renderer: &mut GlesRenderer,
    target: &mut GlesTarget<'_>,
    size: Size<i32, Physical>,
    texture: &GlesTexture,
    src: Rectangle<i32, Physical>,
) -> anyhow::Result<()> {
    let whole = Rectangle::from_size(size);
    let src = Rectangle::<f64, Buffer>::new(
        (src.loc.x as f64, src.loc.y as f64).into(),
        (src.size.w as f64, src.size.h as f64).into(),
    );
    let mut frame = renderer.render(target, size, Transform::Normal)?;
    frame.clear(Color32F::BLACK, &[whole])?;
    frame.render_texture_from_to(
        texture,
        src,
        whole,
        &[whole],
        &[whole],
        Transform::Normal,
        1.0,
        None,
        &[],
    )?;
    frame.finish()?.wait()?;
    Ok(())
}

/// The nested backend's `fill`: its finished host buffer, drawn as a texture.
pub fn fill_from_dmabuf(
    renderer: &mut GlesRenderer,
    target: &mut GlesTarget<'_>,
    size: Size<i32, Physical>,
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
) -> anyhow::Result<()> {
    let texture = renderer.import_dmabuf(dmabuf, None)?;
    draw_texture(renderer, target, size, &texture, Rectangle::from_size(size))
}

/// Copy `copy.region` of the frame into the client's buffer.
fn copy_region(
    renderer: &mut GlesRenderer,
    full: &mut GlesTexture,
    full_height: i32,
    copy: &PendingCopy,
) -> anyhow::Result<()> {
    let region = copy.region;
    if let Ok(dmabuf) = get_dmabuf(&copy.buffer) {
        let mut dmabuf = dmabuf.clone();
        let mut target = renderer.bind(&mut dmabuf)?;
        return draw_texture(renderer, &mut target, region.size, full, region);
    }
    // glReadPixels counts rows from the bottom.
    let buffer_region = Rectangle::new(
        (region.loc.x, full_height - region.loc.y - region.size.h).into(),
        (region.size.w, region.size.h).into(),
    );
    let mapping = {
        let source = renderer.bind(full)?;
        renderer.copy_framebuffer(&source, buffer_region, Fourcc::Xrgb8888)?
    };
    let flipped = mapping.flipped();
    let pixels = renderer.map_texture(&mapping)?;
    let row = region.size.w as usize * 4;
    let rows = region.size.h as usize;
    with_buffer_contents_mut(&copy.buffer, |ptr, len, data| -> anyhow::Result<()> {
        let stride = data.stride as usize;
        let offset = data.offset as usize;
        anyhow::ensure!(offset + stride * rows <= len, "shm buffer too small");
        // SAFETY: the range was checked against the pool size above.
        let dst = unsafe { std::slice::from_raw_parts_mut(ptr.add(offset), stride * rows) };
        for y in 0..rows {
            // Rows come bottom-up unless smithay already flipped them.
            let src_y = if flipped { y } else { rows - 1 - y };
            dst[y * stride..y * stride + row]
                .copy_from_slice(&pixels[src_y * row..src_y * row + row]);
        }
        Ok(())
    })??;
    Ok(())
}

impl WayrState {
    /// The output's physical size and its logical → physical scale.
    fn capture_geometry(output: &Output) -> Option<(Size<i32, Physical>, f64)> {
        let mode = output.current_mode()?;
        Some((mode.size, output.current_scale().fractional_scale()))
    }
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for WayrState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for WayrState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_manager_v1::Request;
        let (frame, overlay_cursor, output, logical) = match request {
            Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, output, None),
            Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => (
                frame,
                overlay_cursor,
                output,
                Some(Rectangle::<i32, smithay::utils::Logical>::new(
                    (x, y).into(),
                    (width, height).into(),
                )),
            ),
            Request::Destroy => return,
            _ => return,
        };
        // One output: whichever wl_output the client names, it's ours.
        let geometry = Output::from_resource(&output)
            .or_else(|| state.space.outputs().next().cloned())
            .and_then(|o| Self::capture_geometry(&o));
        let region = geometry.and_then(|(size, scale)| {
            let full = Rectangle::from_size(size);
            match logical {
                None => Some(full),
                Some(r) => {
                    // Regions are in output-local logical coordinates.
                    let r = r.to_f64().to_physical(scale).to_i32_round();
                    r.intersection(full)
                        .filter(|r| r.size.w > 0 && r.size.h > 0)
                }
            }
        });
        let frame = data_init.init(
            frame,
            FrameData {
                region,
                overlay_cursor: overlay_cursor != 0,
                used: AtomicBool::new(false),
            },
        );
        let Some(region) = region else {
            frame.failed();
            return;
        };
        let (w, h) = (region.size.w as u32, region.size.h as u32);
        frame.buffer(wl_shm::Format::Xrgb8888, w, h, w * 4);
        if frame.version() >= 3 {
            frame.linux_dmabuf(Fourcc::Xrgb8888 as u32, w, h);
            frame.buffer_done();
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, FrameData> for WayrState {
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &FrameData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_frame_v1::{Error, Request};
        let (buffer, with_damage) = match request {
            Request::Copy { buffer } => (buffer, false),
            Request::CopyWithDamage { buffer } => (buffer, true),
            Request::Destroy => {
                state.screencopy.pending.retain(|c| &c.frame != frame);
                return;
            }
            _ => return,
        };
        let Some(region) = data.region else {
            frame.failed();
            return;
        };
        if data.used.swap(true, Ordering::Relaxed) {
            frame.post_error(Error::AlreadyUsed, "frame already used");
            return;
        }
        if !buffer_fits(&buffer, region.size) {
            frame.post_error(
                Error::InvalidBuffer,
                "buffer doesn't match the advertised one",
            );
            return;
        }
        state.screencopy.pending.push(PendingCopy {
            frame: frame.clone(),
            buffer,
            region,
            overlay_cursor: data.overlay_cursor,
            with_damage,
        });
        if !with_damage {
            // Serve it with the next frame, even if nothing moves.
            state.scene_dirty = true;
        }
    }
}

/// A shm buffer with the advertised format, size and room for the stride, or a dmabuf of
/// the advertised size.
fn buffer_fits(buffer: &WlBuffer, size: Size<i32, Physical>) -> bool {
    if let Ok(dmabuf) = get_dmabuf(buffer) {
        use smithay::backend::allocator::Buffer as _;
        let s = dmabuf.size();
        return s.w == size.w && s.h == size.h;
    }
    smithay::wayland::shm::with_buffer_contents(buffer, |_, _, data| {
        matches!(
            data.format,
            wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888
        ) && data.width == size.w
            && data.height == size.h
            && data.stride >= size.w * 4
    })
    .unwrap_or(false)
}

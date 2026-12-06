//! Screen and window capture, shared by wlr-screencopy (`screencopy.rs`) and
//! ext-image-copy-capture (`image_copy.rs`). The protocol modules validate requests and
//! queue a `Pending` copy; the backends call `serve` after rendering each frame.
//!
//! - **Output** sources capture the finished frame, the 3D view plus HUD as you see it
//!   (plan §9.5). Once per frame with output captures, the backend draws the frame into
//!   an offscreen texture: DRM renders its frame's elements again (so the cursor can be
//!   left out), nested draws its finished host buffer (cursor always included).
//! - **Toplevel** sources capture one window at its own resolution (its size × the
//!   output scale), wherever the camera is: its surface tree (popups included) is
//!   rendered on its own. Windows with a live capture session aren't throttled while out
//!   of view (`visibility.rs`), so their content keeps updating.
//!
//! A copy that must wait for damage is served by the next frame that changed; the others
//! by the next frame (the scene is marked dirty so it comes). While the session is
//! locked, toplevel captures wait; output captures show the lock screen.
//!
//! Each capture reads its region back (shm) or has it drawn into its dmabuf. Everything
//! is drawn with textured quads, never `glBlitFramebuffer`: on NVIDIA, blits out of an
//! imported dmabuf report success and write nothing.

use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf},
        renderer::{
            Bind, Color32F, ExportMem, Frame as _, ImportDma, Offscreen, Renderer as _,
            TextureMapping,
            damage::OutputDamageTracker,
            element::{AsRenderElements, surface::WaylandSurfaceRenderElement},
            gles::{GlesRenderer, GlesTarget, GlesTexture},
        },
    },
    desktop::Window,
    reexports::{
        wayland_protocols::ext::image_copy_capture::v1::server::{
            ext_image_copy_capture_frame_v1::{ExtImageCopyCaptureFrameV1, FailureReason},
            ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        },
        wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_frame_v1::{
            self, ZwlrScreencopyFrameV1,
        },
        wayland_server::{
            Resource,
            protocol::{wl_buffer::WlBuffer, wl_shm},
        },
    },
    utils::{Buffer, Clock, Monotonic, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::{dmabuf::get_dmabuf, shm::with_buffer_contents_mut},
};

/// What to capture.
#[derive(Clone)]
pub enum Source {
    /// A region of the output (physical pixels), with or without the cursor.
    Output {
        region: Rectangle<i32, Physical>,
        cursor: bool,
    },
    /// One window, at its own resolution.
    Toplevel(Window),
}

/// Where to report the result.
pub enum Reply {
    Wlr {
        frame: ZwlrScreencopyFrameV1,
        with_damage: bool,
    },
    Ext {
        frame: ExtImageCopyCaptureFrameV1,
        session: ExtImageCopyCaptureSessionV1,
    },
}

impl Reply {
    fn alive(&self) -> bool {
        match self {
            Reply::Wlr { frame, .. } => frame.is_alive(),
            Reply::Ext { frame, .. } => frame.is_alive(),
        }
    }

    fn ready(&self, size: Size<i32, Physical>, now: std::time::Duration) {
        let secs = now.as_secs();
        let (hi, lo, ns) = ((secs >> 32) as u32, secs as u32, now.subsec_nanos());
        match self {
            Reply::Wlr { frame, with_damage } => {
                frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
                if *with_damage {
                    frame.damage(0, 0, size.w as u32, size.h as u32);
                }
                frame.ready(hi, lo, ns);
            }
            Reply::Ext { frame, session } => {
                use smithay::reexports::wayland_server::protocol::wl_output::Transform as T;
                frame.transform(T::Normal);
                frame.damage(0, 0, size.w, size.h);
                frame.presentation_time(hi, lo, ns);
                frame.ready();
                super::image_copy::delivered(session);
            }
        }
    }

    pub fn failed(&self, reason: FailureReason) {
        match self {
            Reply::Wlr { frame, .. } => frame.failed(),
            Reply::Ext { frame, .. } => frame.failed(reason),
        }
    }

    pub fn is_frame(&self, resource: &impl Resource) -> bool {
        let id = resource.id();
        match self {
            Reply::Wlr { frame, .. } => frame.id() == id,
            Reply::Ext { frame, .. } => frame.id() == id,
        }
    }
}

/// A copy waiting for a suitable frame.
pub struct Pending {
    pub buffer: WlBuffer,
    pub source: Source,
    /// Serve only with a frame that differs from the previous one.
    pub wait_for_damage: bool,
    pub reply: Reply,
}

pub struct CaptureState {
    pending: Vec<Pending>,
    clock: Clock<Monotonic>,
    /// wlr-screencopy clients that already got a `copy_with_damage` frame. A client's
    /// first one is served at once, as if everything changed (as wlroots does):
    /// recorders such as wf-recorder otherwise wait forever on a still screen.
    pub damage_seen:
        std::collections::HashSet<smithay::reexports::wayland_server::backend::ClientId>,
}

impl Default for CaptureState {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            clock: Clock::new(),
            damage_seen: Default::default(),
        }
    }
}

impl CaptureState {
    pub fn push(&mut self, pending: Pending) {
        self.pending.push(pending);
    }

    /// Drop the copy belonging to this (destroyed) frame object.
    pub fn forget(&mut self, frame: &impl Resource) {
        self.pending.retain(|p| !p.reply.is_frame(frame));
    }

    /// Serve every copy this frame can (`damaged`: it differs from the previous frame).
    /// `fill` draws the whole frame into the given offscreen target, with or without the
    /// cursor; it only runs when an output capture needs it.
    pub fn serve(
        &mut self,
        renderer: &mut GlesRenderer,
        output_size: Size<i32, Physical>,
        scale: f64,
        damaged: bool,
        locked: bool,
        mut fill: impl FnMut(&mut GlesRenderer, &mut GlesTarget<'_>, bool) -> anyhow::Result<()>,
    ) {
        let servable = |p: &Pending| {
            (damaged || !p.wait_for_damage) && !(locked && matches!(p.source, Source::Toplevel(_)))
        };
        if !self.pending.iter().any(servable) {
            return;
        }
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(servable);
        self.pending = waiting;
        let now: std::time::Duration = self.clock.now().into();
        let ready: Vec<Pending> = ready.into_iter().filter(|p| p.reply.alive()).collect();

        // Output captures: one offscreen frame per cursor variant.
        let mut frames: [Option<GlesTexture>; 2] = [None, None];
        for p in &ready {
            let result = match &p.source {
                Source::Output { region, cursor } => {
                    let slot = &mut frames[usize::from(*cursor)];
                    if slot.is_none() {
                        match render_full(renderer, output_size, |r, t| fill(r, t, *cursor)) {
                            Ok(t) => *slot = Some(t),
                            Err(err) => {
                                tracing::warn!(?err, "capture: drawing the frame failed");
                                p.reply.failed(FailureReason::Unknown);
                                continue;
                            }
                        }
                    }
                    let full = slot.as_mut().expect("just rendered");
                    copy_region(renderer, full, output_size.h, *region, &p.buffer)
                        .map(|()| region.size)
                }
                Source::Toplevel(window) => {
                    let size = toplevel_size(window, scale);
                    if buffer_size(&p.buffer) != Some(size) {
                        // Resized since the client allocated; it gets new constraints.
                        p.reply.failed(FailureReason::BufferConstraints);
                        continue;
                    }
                    render_full(renderer, size, |r, t| {
                        render_window(r, t, window, scale, size)
                    })
                    .and_then(|mut full| {
                        copy_region(
                            renderer,
                            &mut full,
                            size.h,
                            Rectangle::from_size(size),
                            &p.buffer,
                        )
                    })
                    .map(|()| size)
                }
            };
            match result {
                Ok(size) => p.reply.ready(size, now),
                Err(err) => {
                    tracing::warn!(?err, "capture: copy failed");
                    p.reply.failed(FailureReason::Unknown);
                }
            }
        }
    }
}

/// A window's capture size: its geometry at the output scale.
pub fn toplevel_size(window: &Window, scale: f64) -> Size<i32, Physical> {
    let size = window
        .geometry()
        .size
        .to_f64()
        .to_physical(scale)
        .to_i32_round::<i32>();
    Size::from((size.w.max(1), size.h.max(1)))
}

/// The size of a client buffer (shm or dmabuf), if it's one we can write.
pub fn buffer_size(buffer: &WlBuffer) -> Option<Size<i32, Physical>> {
    if let Ok(dmabuf) = get_dmabuf(buffer) {
        use smithay::backend::allocator::Buffer as _;
        let s = dmabuf.size();
        return Some(Size::from((s.w, s.h)));
    }
    smithay::wayland::shm::with_buffer_contents(buffer, |_, _, data| {
        let ok = matches!(
            data.format,
            wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888
        ) && data.stride >= data.width * 4;
        ok.then(|| Size::from((data.width, data.height)))
    })
    .ok()
    .flatten()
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

/// One window's surface tree (popups included), its geometry at the target's origin.
fn render_window(
    renderer: &mut GlesRenderer,
    target: &mut GlesTarget<'_>,
    window: &Window,
    scale: f64,
    size: Size<i32, Physical>,
) -> anyhow::Result<()> {
    let loc = window.geometry().loc;
    let origin: Point<i32, Physical> =
        Point::<i32, smithay::utils::Logical>::from((-loc.x, -loc.y))
            .to_physical_precise_round(scale);
    let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        window.render_elements(renderer, origin, Scale::from(scale), 1.0);
    let mut tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
    tracker
        .render_output(renderer, target, 0, &elements, [0.0, 0.0, 0.0, 1.0])
        .map_err(|e| anyhow::anyhow!("{e:?}"))?
        .sync
        .wait()
        .map_err(|e| anyhow::anyhow!("{e:?}"))
}

/// Draw `src` (a rectangle of `texture`, in its pixels) over all of `target`, which is
/// `size` big.
fn draw_texture(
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
    dmabuf: &Dmabuf,
) -> anyhow::Result<()> {
    let texture = renderer.import_dmabuf(dmabuf, None)?;
    draw_texture(renderer, target, size, &texture, Rectangle::from_size(size))
}

/// The DRM backend's `fill`: the frame's elements, rendered again.
pub fn fill_from_elements<E>(
    renderer: &mut GlesRenderer,
    target: &mut GlesTarget<'_>,
    size: Size<i32, Physical>,
    scale: f64,
    elements: &[E],
) -> anyhow::Result<()>
where
    E: smithay::backend::renderer::element::RenderElement<GlesRenderer>,
{
    let mut tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
    tracker
        .render_output(renderer, target, 0, elements, [0.0, 0.0, 0.0, 1.0])
        .map_err(|e| anyhow::anyhow!("{e:?}"))?
        .sync
        .wait()
        .map_err(|e| anyhow::anyhow!("{e:?}"))
}

/// Copy `region` of `full` (`full_height` tall) into the client's buffer.
fn copy_region(
    renderer: &mut GlesRenderer,
    full: &mut GlesTexture,
    full_height: i32,
    region: Rectangle<i32, Physical>,
    buffer: &WlBuffer,
) -> anyhow::Result<()> {
    if let Ok(dmabuf) = get_dmabuf(buffer) {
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
    with_buffer_contents_mut(buffer, |ptr, len, data| -> anyhow::Result<()> {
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

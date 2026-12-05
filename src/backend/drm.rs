//! Standalone backend (M8): wAyR owns a GPU and a monitor from a text console.
//!
//! - **Session:** libseat (logind or seatd) opens the GPU and input devices for the
//!   logged-in user; switching VTs pauses and resumes us.
//! - **GPU:** `--drm-device` / `[drm] device`, else the boot GPU if it can render and drives
//!   a connected monitor, else the first GPU that does (e.g. a passed-through card next to
//!   a virtual display).
//! - **Output:** `--drm-connector` / `[drm] connector` (e.g. "HDMI-A-1"), else the first
//!   connected one, at its preferred mode. One output for now (multi-monitor is M10).
//! - **Frames:** smithay's `DrmCompositor` (planes, direct scanout of a 2D window when the
//!   hardware allows). The 3D scene is one full-screen element drawn by our GL pass, with
//!   the cursor and HUD as normal elements on top.
//! - **Input:** libinput; relative motion drives the camera while the pointer is
//!   "locked", otherwise a cursor clamped to the output.

use std::{
    cell::RefCell,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, NodeType,
            compositor::{DrmCompositor, FrameFlags},
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDisplay},
        input::{
            AbsolutePositionEvent, Axis, AxisSource, Event, InputEvent, KeyboardKeyEvent,
            PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            ImportDma,
            element::{Element, Id, Kind, RenderElement, render_elements},
            gles::{GlesError, GlesFrame, GlesRenderer},
            utils::{CommitCounter, OpaqueRegions},
        },
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{all_gpus, primary_gpu},
    },
    input::pointer::AxisFrame,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            EventLoop, LoopHandle,
            timer::{TimeoutAction, Timer},
        },
        drm::control::{Device as ControlDevice, Mode as DrmMode, ModeTypeFlags, connector, crtc},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
        wayland_server::Display,
    },
    utils::{
        Buffer as BufferCoords, DeviceFd, Logical, Physical, Point, Rectangle, Scale, Transform,
    },
    wayland::dmabuf::DmabufFeedbackBuilder,
};

use super::{Backend, frame};
use crate::{
    cursor::CursorRenderElement,
    render::{Outline, PanelDraw, Panorama, ScenePass, SceneRenderer, ShadowDraw},
    scene::ViewMode,
    state::WayrState,
};

const CLEAR_COLOR: [f32; 4] = [0.08, 0.08, 0.1, 1.0];
/// Re-render interval while idle (no vblank is pending because nothing was queued).
const IDLE_REDRAW: Duration = Duration::from_millis(16);

type GbmDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

pub struct DrmData {
    session: LibSeatSession,
    libinput: Libinput,
    drm: DrmDevice,
    compositor: GbmDrmCompositor,
    renderer: GlesRenderer,
    /// Shared with the scene element, which draws during the compositor's frame.
    scene: Rc<RefCell<SceneRenderer>>,
    tree_textures: frame::TextureCache,
    pub output: Output,
    size: (i32, i32),
    /// Our VT is active (devices usable).
    active: bool,
    /// A frame is queued; wait for its vblank.
    frame_pending: bool,
    /// The display was turned off (wlr-output-power-management): the CRTC is cleared
    /// and nothing renders until it's turned back on.
    powered_off: bool,
    idle_redraw_scheduled: bool,
    loop_handle: LoopHandle<'static, WayrState>,
    scene_id: Id,
    scene_commit: CommitCounter,
    /// Page flips completed since start; the first one is logged (the output is live).
    flips: u64,
    /// dev_t of the render node (clients allocate capture dmabufs on it).
    pub render_dev: u64,
    /// Connected libinput devices, to reconfigure on `[input]` changes.
    devices: Vec<smithay::reexports::input::Device>,
}

impl DrmData {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    pub fn apply_input_config(&mut self, input: &crate::config::InputConfig) {
        for device in &mut self.devices {
            configure_device(device, input);
        }
    }

    pub fn set_output_power(&mut self, on: bool) {
        if on == !self.powered_off {
            return;
        }
        self.powered_off = !on;
        if on {
            // The next queued frame re-enables the CRTC; queue one now.
            self.frame_pending = false;
            self.loop_handle.insert_idle(render);
        } else if self.active {
            if let Err(err) = self.compositor.clear() {
                tracing::warn!(?err, "DPMS off failed");
            }
            self.frame_pending = false;
        }
    }

    pub fn change_vt(&mut self, vt: i32) {
        if let Err(err) = self.session.change_vt(vt) {
            tracing::warn!(?err, vt, "VT switch failed");
        }
    }
}

// --- Init ------------------------------------------------------------------------

/// Where `--drm-device` / `--drm-connector` and `[drm]` point (CLI wins).
#[derive(Debug, Clone, Default)]
pub struct DrmChoice {
    pub device: Option<PathBuf>,
    pub connector: Option<String>,
    /// `WxH` or `WxH@Hz`, e.g. `3840x2160@60`.
    pub mode: Option<String>,
}

pub fn init(
    event_loop: &mut EventLoop<'static, WayrState>,
    display: Display<WayrState>,
    config: crate::config::Config,
    choice: DrmChoice,
) -> Result<WayrState> {
    let (mut session, session_notifier) = LibSeatSession::new().map_err(|err| {
        anyhow!(
            "no session ({err}). Run wAyR from a text console you logged in on (not over SSH), \
             with logind or seatd"
        )
    })?;
    let seat = session.seat();
    tracing::info!(seat, active = session.is_active(), "session");
    if !session.is_active() {
        bail!(
            "the session on {seat} isn't the active one, so the GPU and input devices can't \
             be opened. Run wAyR from a text console you logged in on (Ctrl+Alt+F2), not over \
             SSH or from inside another compositor"
        );
    }

    // GPU and its DRM device.
    let gpu = choose_gpu(&seat, choice.device.as_deref())?;
    tracing::info!(path = %gpu.display(), "GPU");
    let fd: OwnedFd = session
        .open(
            &gpu,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .with_context(|| format!("opening {}", gpu.display()))?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (mut drm, drm_notifier) = DrmDevice::new(fd.clone(), true).context("DRM device")?;
    let gbm = GbmDevice::new(fd.clone()).context("GBM device")?;
    let node = DrmNode::from_file(&fd).context("DRM node")?;
    let render_node = node
        .node_with_type(NodeType::Render)
        .and_then(Result::ok)
        .unwrap_or(node);

    let egl_display = unsafe { EGLDisplay::new(gbm.clone()) }.context("EGL display")?;
    let context = EGLContext::new(&egl_display).context("EGL context")?;
    let mut renderer = unsafe { GlesRenderer::new(context) }.context("GLES renderer")?;
    let panorama = Panorama::from_env_or(config.panorama().as_deref());
    let scene = renderer
        .with_context(|_| SceneRenderer::new(&panorama))
        .context("GL context for scene renderer")?
        .context("scene renderer")?;
    drop(panorama);

    // Connector, mode and CRTC.
    let (conn, conn_name, mode, crtc, phys_mm) =
        choose_output(&drm, choice.connector.as_deref(), choice.mode.as_deref())?;
    tracing::info!(
        connector = conn_name,
        mode = ?mode.size(),
        refresh = mode.vrefresh(),
        "output"
    );
    let surface = drm
        .create_surface(crtc, mode, &[conn])
        .context("creating the DRM surface")?;
    let planes = surface.planes().clone();
    let scanout_formats = surface.plane_info().formats.clone();

    let dh = display.handle();
    let output = Output::new(
        conn_name.clone(),
        PhysicalProperties {
            size: (phys_mm.0 as i32, phys_mm.1 as i32).into(),
            subpixel: Subpixel::Unknown,
            make: "wAyR".into(),
            model: conn_name,
        },
    );
    let _global = output.create_global::<WayrState>(&dh);
    let out_mode = Mode::from(mode);
    output.change_current_state(
        Some(out_mode),
        Some(Transform::Normal),
        None,
        Some((0, 0).into()),
    );
    output.set_preferred(out_mode);
    let (w, h) = mode.size();

    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(render_node));
    let renderer_formats = renderer.dmabuf_formats();
    let compositor = DrmCompositor::new(
        &output,
        surface,
        Some(planes),
        allocator,
        exporter,
        [Fourcc::Xrgb8888, Fourcc::Argb8888],
        renderer_formats.clone(),
        drm.cursor_size(),
        Some(gbm),
    )
    .map_err(|err| anyhow!("DRM compositor: {err}"))?;

    // Input.
    let mut libinput =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput
        .udev_assign_seat(&seat)
        .map_err(|()| anyhow!("libinput: cannot assign seat {seat}"))?;
    let input_backend = LibinputInputBackend::new(libinput.clone());

    let mut state = WayrState::new(
        event_loop,
        display,
        config,
        Backend::Drm(Box::new(DrmData {
            session,
            libinput,
            drm,
            compositor,
            renderer,
            scene: Rc::new(RefCell::new(scene)),
            tree_textures: frame::TextureCache::new(),
            output: output.clone(),
            size: (w as i32, h as i32),
            active: true,
            frame_pending: false,
            idle_redraw_scheduled: false,
            powered_off: false,
            loop_handle: event_loop.handle(),
            scene_id: Id::new(),
            scene_commit: CommitCounter::default(),
            flips: 0,
            devices: Vec::new(),
            render_dev: render_node.dev_id() as u64,
        })),
    )?;

    // Explicit sync: only when asked for and the kernel driver can signal syncobjs via
    // eventfd (the acquire blockers need it).
    if state.config.file.drm.explicit_sync {
        if smithay::wayland::drm_syncobj::supports_syncobj_eventfd(&fd) {
            state.syncobj_state = Some(smithay::wayland::drm_syncobj::DrmSyncobjState::new::<
                WayrState,
            >(&state.display_handle, fd.clone()));
            tracing::info!("explicit sync (linux-drm-syncobj-v1) enabled");
        } else {
            tracing::warn!("[drm] explicit_sync: the GPU driver lacks syncobj eventfd support");
        }
    }

    // linux-dmabuf for clients: render on our node, and prefer scanout-capable buffers.
    let feedback = DmabufFeedbackBuilder::new(render_node.dev_id(), renderer_formats.clone())
        .add_preference_tranche(
            node.dev_id(),
            Some(TrancheFlags::Scanout),
            scanout_formats.iter().copied(),
        )
        .build();
    let dmabuf_global = match feedback {
        Ok(feedback) => state
            .dmabuf_state
            .create_global_with_default_feedback::<WayrState>(&dh, &feedback),
        Err(err) => {
            tracing::warn!(?err, "dmabuf feedback failed; using dmabuf v3");
            state
                .dmabuf_state
                .create_global::<WayrState>(&dh, renderer_formats)
        }
    };
    state.dmabuf_global = Some(dmabuf_global);
    state.space.map_output(&output, (0, 0));
    state.screen_pointer = (w as f64 / 2.0, h as f64 / 2.0).into();

    let handle = event_loop.handle();
    handle
        .insert_source(input_backend, |event, _, state| handle_input(state, event))
        .map_err(|e| anyhow!("libinput source: {e}"))?;
    handle
        .insert_source(session_notifier, |event, _, state| match event {
            SessionEvent::PauseSession => pause(state),
            SessionEvent::ActivateSession => resume(state),
        })
        .map_err(|e| anyhow!("session source: {e}"))?;
    handle
        .insert_source(drm_notifier, |event, _, state| match event {
            DrmEvent::VBlank(_) => vblank(state),
            DrmEvent::Error(err) => tracing::error!(?err, "DRM error"),
        })
        .map_err(|e| anyhow!("DRM source: {e}"))?;

    // First frame.
    handle.insert_idle(render);
    Ok(state)
}

/// The GPU to use: an explicit choice, else the boot GPU if it can render and has a
/// connected monitor, else the first GPU that can and does, else the boot GPU.
fn choose_gpu(seat: &str, explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    let primary = primary_gpu(seat).ok().flatten();
    let mut gpus = all_gpus(seat).context("listing GPUs")?;
    if let Some(p) = &primary {
        gpus.retain(|g| g != p);
        gpus.insert(0, p.clone());
    }
    for gpu in &gpus {
        let renders = DrmNode::from_path(gpu)
            .ok()
            .and_then(|n| n.node_with_type(NodeType::Render))
            .is_some_and(|r| r.is_ok());
        let connected = has_connected_output(gpu);
        tracing::info!(gpu = %gpu.display(), renders, connected, "GPU candidate");
        if renders && connected {
            return Ok(gpu.clone());
        }
    }
    primary
        .or_else(|| gpus.first().cloned())
        .ok_or_else(|| anyhow!("no GPU found on seat {seat}"))
}

/// Whether `/dev/dri/cardN` has a connected connector (sysfs; no device open needed).
fn has_connected_output(card: &Path) -> bool {
    let Some(name) = card.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return false;
    };
    entries.flatten().any(|e| {
        let n = e.file_name();
        n.to_str()
            .is_some_and(|n| n.starts_with(&format!("{name}-")))
            && std::fs::read_to_string(e.path().join("status"))
                .is_ok_and(|s| s.trim() == "connected")
    })
}

type OutputChoice = (
    connector::Handle,
    String,
    smithay::reexports::drm::control::Mode,
    crtc::Handle,
    (u32, u32),
);

/// The requested (or first) connected connector, its mode (see [`pick_mode`]) and a CRTC
/// for it.
fn choose_output(
    drm: &DrmDevice,
    wanted: Option<&str>,
    wanted_mode: Option<&str>,
) -> Result<OutputChoice> {
    let res = drm.resource_handles().context("DRM resources")?;
    let mut names = Vec::new();
    for &handle in res.connectors() {
        let Ok(info) = drm.get_connector(handle, false) else {
            continue;
        };
        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
        let connected = info.state() == connector::State::Connected;
        names.push(format!(
            "{name} ({})",
            if connected { "connected" } else { "off" }
        ));
        if !connected || wanted.is_some_and(|w| w != name) {
            continue;
        }
        let Some(mode) = pick_mode(info.modes(), info.size(), wanted_mode)? else {
            continue;
        };
        let crtc = info
            .encoders()
            .iter()
            .filter_map(|&e| drm.get_encoder(e).ok())
            .flat_map(|enc| res.filter_crtcs(enc.possible_crtcs()))
            .next();
        let Some(crtc) = crtc else {
            tracing::warn!(connector = name, "no CRTC available");
            continue;
        };
        return Ok((handle, name, mode, crtc, info.size().unwrap_or((0, 0))));
    }
    match wanted {
        Some(w) => bail!(
            "connector {w} is not connected; connectors: {}",
            names.join(", ")
        ),
        None => bail!("no connected monitor; connectors: {}", names.join(", ")),
    }
}

/// The requested mode (`WxH` or `WxH@Hz`; without `@Hz`, the fastest of that size), else
/// the one the monitor marks preferred, else the best match for the panel: same aspect as
/// its physical size, then the most pixels, then the highest refresh.
///
/// The preferred mode can be missing when the driver drops it, e.g. an LG TV whose EDID
/// prefers 3840x2160@60 behind an HDMI link limited to 30 Hz at 4K: taking the first mode
/// there gave 4096x2160@30, the wrong aspect for the 16:9 panel.
fn pick_mode(
    modes: &[DrmMode],
    phys_mm: Option<(u32, u32)>,
    wanted: Option<&str>,
) -> Result<Option<DrmMode>> {
    let list = || {
        modes
            .iter()
            .map(|m| format!("{}x{}@{}", m.size().0, m.size().1, m.vrefresh()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    tracing::debug!(modes = list(), "connector modes");
    if let Some(w) = wanted {
        let (size, hz) = parse_mode(w)?;
        return modes
            .iter()
            .filter(|m| m.size() == size && hz.is_none_or(|hz| m.vrefresh() == hz))
            .max_by_key(|m| m.vrefresh())
            .copied()
            .map(Some)
            .ok_or_else(|| anyhow!("mode {w} not offered; modes: {}", list()));
    }
    if let Some(m) = modes
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
    {
        return Ok(Some(*m));
    }
    let aspect_ok = |m: &DrmMode| match phys_mm {
        Some((pw, ph)) if pw > 0 && ph > 0 => {
            let (w, h) = m.size();
            let (a, b) = (w as f64 / h as f64, pw as f64 / ph as f64);
            (a / b - 1.0).abs() < 0.03
        }
        _ => true,
    };
    let best = modes
        .iter()
        .max_by_key(|m| {
            (
                aspect_ok(m),
                m.size().0 as u32 * m.size().1 as u32,
                m.vrefresh(),
            )
        })
        .copied();
    if let Some(m) = best {
        tracing::info!(
            chosen = format!("{}x{}@{}", m.size().0, m.size().1, m.vrefresh()),
            modes = list(),
            "no preferred mode; picked the best match (override with --drm-mode)"
        );
    }
    Ok(best)
}

/// `WxH` or `WxH@Hz`.
fn parse_mode(s: &str) -> Result<((u16, u16), Option<u32>)> {
    let bad = || anyhow!("mode {s:?}: expected WxH or WxH@Hz, e.g. 3840x2160@60");
    let (size, hz) = match s.split_once('@') {
        Some((size, hz)) => (size, Some(hz.trim().parse().map_err(|_| bad())?)),
        None => (s, None),
    };
    let (w, h) = size.split_once('x').ok_or_else(bad)?;
    Ok((
        (
            w.trim().parse().map_err(|_| bad())?,
            h.trim().parse().map_err(|_| bad())?,
        ),
        hz,
    ))
}

#[cfg(test)]
mod tests {
    use super::parse_mode;

    #[test]
    fn parses_modes() {
        assert_eq!(
            parse_mode("3840x2160@60").unwrap(),
            ((3840, 2160), Some(60))
        );
        assert_eq!(parse_mode("1920x1080").unwrap(), ((1920, 1080), None));
        assert!(parse_mode("1920").is_err());
        assert!(parse_mode("1920x1080@fast").is_err());
    }
}

// --- Session ---------------------------------------------------------------------

fn pause(state: &mut WayrState) {
    let Backend::Drm(d) = &mut state.backend else {
        return;
    };
    tracing::info!("session paused (VT switched away)");
    d.active = false;
    d.libinput.suspend();
    d.drm.pause();
    state.held_keys.clear();
}

fn resume(state: &mut WayrState) {
    let Backend::Drm(d) = &mut state.backend else {
        return;
    };
    tracing::info!("session resumed");
    if d.libinput.resume().is_err() {
        tracing::warn!("libinput resume failed");
    }
    if let Err(err) = d.drm.activate(false) {
        tracing::error!(?err, "DRM activate failed");
    }
    if let Err(err) = d.compositor.reset_state() {
        tracing::warn!(?err, "DRM compositor reset failed");
    }
    d.compositor.reset_buffers();
    if d.powered_off
        && let Err(err) = d.compositor.clear()
    {
        tracing::warn!(?err, "DPMS off after resume failed");
    }
    d.active = true;
    d.frame_pending = false;
    state.scene_dirty = true;
    render(state);
}

fn vblank(state: &mut WayrState) {
    let Backend::Drm(d) = &mut state.backend else {
        return;
    };
    if let Err(err) = d.compositor.frame_submitted() {
        tracing::warn!(?err, "frame_submitted");
    }
    if d.flips == 0 {
        tracing::info!("first page flip completed: the GPU is scanning out");
    }
    d.flips += 1;
    d.frame_pending = false;
    render(state);
}

// --- Rendering -------------------------------------------------------------------

render_elements! {
    pub DrmElement<=GlesRenderer>;
    Overlay = CursorRenderElement<GlesRenderer>,
    Scene = SceneElement,
}

/// The 3D scene as one opaque, full-output element, drawn by our GL pass inside the
/// compositor's frame (the same path the nested backend uses into its host buffer).
pub struct SceneElement {
    id: Id,
    commit: CommitCounter,
    size: (i32, i32),
    scene: Rc<RefCell<SceneRenderer>>,
    view: glam::Mat4,
    view_rotation: glam::Mat4,
    projection: glam::Mat4,
    sky: bool,
    splat: Option<crate::splat::SplatDraw>,
    panels: Vec<PanelDraw>,
    popups: Vec<PanelDraw>,
    shadows: Vec<ShadowDraw>,
    occlude: bool,
    outlines: Vec<Outline>,
    reticle: bool,
    hot_corner: Option<f32>,
}

impl Element for SceneElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        Rectangle::from_size((self.size.0 as f64, self.size.1 as f64).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size(self.size.into())
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::from_slice(&[self.geometry(scale)])
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for SceneElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        _src: Rectangle<f64, BufferCoords>,
        _dst: Rectangle<i32, Physical>,
        _damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let pass = ScenePass {
            size: self.size,
            view: self.view,
            view_rotation: self.view_rotation,
            projection: self.projection,
            sky: self.sky,
            splat: self.splat.as_ref(),
            occlude: self.occlude,
            panels: &self.panels,
            popups: &self.popups,
            shadows: &self.shadows,
            outlines: &self.outlines,
            reticle: self.reticle,
            hot_corner: self.hot_corner,
        };
        let scene = &self.scene;
        if let Err(err) = frame.with_context(|_| scene.borrow_mut().render(&pass))? {
            tracing::error!(?err, "scene pass failed");
        }
        Ok(())
    }
}

/// Diagnostics: a queued first frame whose flip never completes means the driver
/// accepted the modeset but isn't scanning out (a dark monitor with no error otherwise).
fn warn_if_no_flip(d: &mut DrmData) {
    let res = d.loop_handle.insert_source(
        Timer::from_duration(Duration::from_secs(2)),
        |_, _, state| {
            if let Backend::Drm(d) = &state.backend
                && d.flips == 0
                && d.active
            {
                tracing::warn!("no page flip completed 2s after the first frame was queued");
            }
            TimeoutAction::Drop
        },
    );
    if let Err(err) = res {
        tracing::error!(?err, "failed to schedule flip check");
    }
}

/// While the display is off: wake once a second for frame callbacks (like hidden panels).
fn schedule_powered_off_tick(d: &mut DrmData) {
    if d.idle_redraw_scheduled {
        return;
    }
    d.idle_redraw_scheduled = true;
    let res = d.loop_handle.insert_source(
        Timer::from_duration(Duration::from_secs(1)),
        |_, _, state| {
            if let Backend::Drm(d) = &mut state.backend {
                d.idle_redraw_scheduled = false;
            }
            render(state);
            TimeoutAction::Drop
        },
    );
    if let Err(err) = res {
        tracing::error!(?err, "failed to schedule redraw");
    }
}

fn schedule_idle_redraw(d: &mut DrmData) {
    if d.idle_redraw_scheduled {
        return;
    }
    d.idle_redraw_scheduled = true;
    let res = d
        .loop_handle
        .insert_source(Timer::from_duration(IDLE_REDRAW), |_, _, state| {
            if let Backend::Drm(d) = &mut state.backend {
                d.idle_redraw_scheduled = false;
            }
            render(state);
            TimeoutAction::Drop
        });
    if let Err(err) = res {
        tracing::error!(?err, "failed to schedule redraw");
    }
}

fn render(state: &mut WayrState) {
    let time = state.elapsed_ms();
    let space3d = state.view == ViewMode::Space3D && !state.lock.is_locked();
    state.sync_lock_surface();
    state.tick();
    state.update_layout();
    state.update_visibility();
    {
        let Backend::Drm(d) = &mut state.backend else {
            return;
        };
        if !d.active || d.frame_pending {
            return;
        }
        if d.powered_off {
            // Nothing is shown: keep clients ticking slowly, and a lock needs no frame.
            schedule_powered_off_tick(d);
            let output = d.output.clone();
            frame::send_frame_callbacks(state, &output, time);
            state.confirm_lock();
            return;
        }
        // The 3D pass has no damage tracking: only redraw when something changed.
        if space3d && !state.scene_dirty {
            schedule_idle_redraw(d);
            let output = d.output.clone();
            frame::send_frame_callbacks(state, &output, time);
            return;
        }
    }
    let inputs = space3d.then(|| {
        state.scene_dirty = false;
        frame::SceneInputs::gather(state)
    });
    let pointer_pos = state
        .seat
        .get_pointer()
        .map(|p| p.current_location())
        .unwrap_or_default();
    let locked = state.lock.is_locked();
    let shown_2d = state.shown_2d();
    let Backend::Drm(d) = &mut state.backend else {
        return;
    };

    let (overlay, cursor_count) = frame::overlay_elements(
        &mut d.renderer,
        &d.output,
        &mut state.cursor,
        &state.space,
        state.desktop_window.as_ref(),
        &shown_2d,
        state.fullscreen.as_ref(),
        pointer_pos,
        inputs.as_ref(),
        &state.lock,
    );
    let mut elements: Vec<DrmElement> = overlay.into_iter().map(DrmElement::Overlay).collect();

    if let Some(inputs) = inputs {
        let (panels, popups) = {
            let scene = d.scene.borrow();
            frame::build_quads(
                &mut d.renderer,
                &scene,
                &mut d.tree_textures,
                &inputs,
                d.output.current_scale().fractional_scale(),
            )
        };
        d.scene_commit.increment();
        let aspect = d.size.0 as f32 / d.size.1.max(1) as f32;
        let camera = &state.camera;
        elements.push(DrmElement::Scene(SceneElement {
            id: d.scene_id.clone(),
            commit: d.scene_commit,
            size: d.size,
            scene: d.scene.clone(),
            view: camera.view(),
            view_rotation: camera.view_rotation(),
            projection: camera.projection(aspect),
            sky: inputs.sky,
            splat: inputs.splat,
            panels,
            popups,
            shadows: inputs.shadows,
            occlude: inputs.occlude,
            outlines: inputs.outlines,
            reticle: inputs.reticle,
            hot_corner: inputs.hot_corner,
        }));
    }

    let rendered =
        d.compositor
            .render_frame(&mut d.renderer, &elements, CLEAR_COLOR, FrameFlags::DEFAULT);
    if let Ok(result) = &rendered {
        // Captures: the frame's elements again, into an offscreen texture. The cursor
        // elements come first, so leaving the cursor out is skipping them.
        let size: smithay::utils::Size<i32, smithay::utils::Physical> = d.size.into();
        let scale = d.output.current_scale().fractional_scale();
        state.capture.serve(
            &mut d.renderer,
            size,
            scale,
            !result.is_empty,
            locked,
            |renderer, target, cursor| {
                let shown = if cursor {
                    &elements[..]
                } else {
                    &elements[cursor_count..]
                };
                crate::protocols::capture::fill_from_elements(renderer, target, size, scale, shown)
            },
        );
    }
    match rendered.map(|r| r.is_empty) {
        Ok(false) => match d.compositor.queue_frame(()) {
            Ok(()) => {
                d.frame_pending = true;
                if d.flips == 0 {
                    warn_if_no_flip(d);
                }
            }
            Err(err) => {
                tracing::warn!(?err, "queue_frame failed");
                schedule_idle_redraw(d);
            }
        },
        Ok(_) => schedule_idle_redraw(d),
        Err(err) => {
            tracing::warn!(?err, "render_frame failed");
            schedule_idle_redraw(d);
        }
    }
    let output = d.output.clone();
    // Rendered (or unchanged): the screen no longer shows the session if a lock is pending.
    state.confirm_lock();
    frame::send_frame_callbacks(state, &output, time);
}

// --- Input -----------------------------------------------------------------------

fn handle_input(state: &mut WayrState, event: InputEvent<LibinputInputBackend>) {
    match event {
        InputEvent::Keyboard { event } => {
            state.handle_key(event.key_code(), event.state(), event.time_msec());
        }
        InputEvent::PointerMotion { event } => {
            if state.pointer_locked {
                // Mouselook wants raw motion, not the desktop acceleration curve.
                let d = event.delta_unaccel();
                state.handle_relative_motion(d.x, d.y);
            } else {
                let pos = clamp_to_output(state, state.screen_pointer + event.delta());
                state.handle_pointer_motion(pos, event.time_msec());
            }
        }
        InputEvent::PointerMotionAbsolute { event } => {
            // Tablets and VM tablets: absolute positions (no mouselook possible).
            let Some(area) = state.output_area() else {
                return;
            };
            let pos: Point<f64, Logical> = (
                event.x_transformed(area.size.w),
                event.y_transformed(area.size.h),
            )
                .into();
            state.handle_pointer_motion(pos + area.loc.to_f64(), event.time_msec());
        }
        InputEvent::PointerButton { event } => {
            state.handle_pointer_button(event.button_code(), event.state(), event.time_msec());
        }
        InputEvent::PointerAxis { event } => {
            state.handle_pointer_axis(axis_frame(&event));
        }
        InputEvent::DeviceAdded { mut device } => {
            tracing::info!(name = device.name(), "input device added");
            configure_device(&mut device, &state.config.file.input);
            if let Backend::Drm(data) = &mut state.backend {
                data.devices.push(device);
            }
        }
        InputEvent::DeviceRemoved { device } => {
            tracing::info!(name = device.name(), "input device removed");
            if let Backend::Drm(data) = &mut state.backend {
                data.devices.retain(|d| d != &device);
            }
        }
        _ => {}
    }
}

/// Apply `[input.touchpad]` (devices that can tap) or `[input.mouse]` (other pointers).
/// Unset options keep libinput's default for the device.
fn configure_device(
    device: &mut smithay::reexports::input::Device,
    input: &crate::config::InputConfig,
) {
    use smithay::reexports::input::{AccelProfile, DeviceCapability};
    if !device.has_capability(DeviceCapability::Pointer) {
        return;
    }
    let touchpad = device.config_tap_finger_count() > 0;
    let cfg = if touchpad {
        &input.touchpad
    } else {
        &input.mouse
    };
    let name = device.name().to_string();
    let report = |what: &str, result: smithay::reexports::input::DeviceConfigResult| {
        if let Err(err) = result {
            tracing::warn!(device = name, what, ?err, "input setting not applied");
        }
    };
    if let Some(tap) = cfg.tap
        && touchpad
    {
        report("tap", device.config_tap_set_enabled(tap));
    }
    if let Some(natural) = cfg.natural_scroll
        && device.config_scroll_has_natural_scroll()
    {
        report(
            "natural_scroll",
            device.config_scroll_set_natural_scroll_enabled(natural),
        );
    }
    if device.config_accel_is_available() {
        if let Some(profile) = cfg.accel_profile.as_deref() {
            let profile = match profile {
                "flat" => AccelProfile::Flat,
                _ => AccelProfile::Adaptive,
            };
            report("accel_profile", device.config_accel_set_profile(profile));
        }
        if let Some(speed) = cfg.accel_speed {
            report("accel_speed", device.config_accel_set_speed(speed));
        }
    }
    if let Some(left) = cfg.left_handed {
        report("left_handed", device.config_left_handed_set(left));
    }
    if let Some(dwt) = cfg.disable_while_typing
        && device.config_dwt_is_available()
    {
        report("disable_while_typing", device.config_dwt_set_enabled(dwt));
    }
    tracing::debug!(device = name, touchpad, "input device configured");
}

fn clamp_to_output(state: &WayrState, pos: Point<f64, Logical>) -> Point<f64, Logical> {
    let Some(area) = state.output_area() else {
        return pos;
    };
    let max_x = (area.loc.x + area.size.w) as f64 - 1.0;
    let max_y = (area.loc.y + area.size.h) as f64 - 1.0;
    (
        pos.x.clamp(area.loc.x as f64, max_x),
        pos.y.clamp(area.loc.y as f64, max_y),
    )
        .into()
}

fn axis_frame(event: &impl PointerAxisEvent<LibinputInputBackend>) -> AxisFrame {
    let source = event.source();
    let mut frame = AxisFrame::new(event.time_msec()).source(source);
    for axis in [Axis::Horizontal, Axis::Vertical] {
        let v120 = event.amount_v120(axis);
        let amount = event
            .amount(axis)
            .or_else(|| v120.map(|v| v * 15.0 / 120.0))
            .unwrap_or(0.0);
        if amount != 0.0 {
            frame = frame.value(axis, amount);
            if let Some(v) = v120 {
                frame = frame.v120(axis, v as i32);
            }
        } else if source == AxisSource::Finger {
            frame = frame.stop(axis);
        }
    }
    frame
}

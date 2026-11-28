//! Nested backend: wAyR runs as a client of a host Wayland compositor, either locally or
//! remotely through waypipe (`waypipe ssh host -- wayr`).
//!
//! - Rendering is offscreen on our own render node (GBM + EGL + GlesRenderer) into a
//!   swapchain of opaque XRGB8888 dmabufs, preferring the LINEAR modifier when the host
//!   accepts it (the cheapest, most portable case for waypipe).
//! - Frames go to the host as `zwp_linux_dmabuf_v1` buffers with buffer damage, paced by
//!   host frame callbacks. A buffer is reused only after the host releases it.
//! - Fallback: if the host has no linux-dmabuf (e.g. `waypipe --no-gpu`), or
//!   `WAYR_HOST_SHM=1` is set, each frame is read back from the GPU and sent as a
//!   `wl_shm` buffer instead.
//! - The host's xdg_toplevel size drives our output mode, so tiling resizes propagate to
//!   our clients.
//! - The host cursor is hidden over our window; we draw our own (crate::cursor).
//!
//! The host connection has its own event queue (`HostState`). Its handlers only record
//! `HostEvent`s, which are applied to `WayrState` after each dispatch.

use std::{
    collections::{HashMap, HashSet},
    fs::OpenOptions,
    os::fd::OwnedFd,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use smithay::{
    backend::{
        allocator::{
            Buffer as _, Fourcc, Modifier, Slot, Swapchain,
            dmabuf::{AsDmabuf, Dmabuf},
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice},
        },
        drm::DrmNode,
        egl::{EGLContext, EGLDisplay},
        input::{Axis, AxisSource, ButtonState, KeyState},
        renderer::{
            Bind, ExportMem, Frame as _, ImportDma, Renderer as _, Texture as _, TextureMapping,
            damage::OutputDamageTracker,
            gles::{GlesRenderer, GlesTarget, GlesTexture},
            sync::SyncPoint,
            utils::{draw_render_elements, import_surface_tree},
        },
    },
    desktop::{Space, Window, layer_map_for_output, space::render_output},
    input::{keyboard::Keycode, pointer::AxisFrame},
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, Mode as TriggerMode, PostAction,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::Display,
    },
    utils::{DeviceFd, Logical, Point, Rectangle, Transform},
    wayland::{dmabuf::DmabufFeedbackBuilder, shell::wlr_layer::Layer as WlrLayer},
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_dmabuf, delegate_keyboard, delegate_output, delegate_pointer,
    delegate_pointer_constraints, delegate_registry, delegate_relative_pointer, delegate_seat,
    delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    dmabuf::{DmabufFeedback, DmabufHandler, DmabufState as HostDmabufState},
    output::{OutputHandler, OutputState},
    reexports::{
        client::{
            Connection, Dispatch, EventQueue, Proxy, QueueHandle,
            backend::{ObjectId, WaylandError},
            globals::registry_queue_init,
            protocol::{
                wl_buffer::WlBuffer,
                wl_keyboard::WlKeyboard,
                wl_output::{self, WlOutput},
                wl_pointer::{self, WlPointer},
                wl_seat::WlSeat,
                wl_shm,
                wl_surface::WlSurface,
            },
        },
        protocols::wp::{
            idle_inhibit::zv1::client::{
                zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
                zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
            },
            keyboard_shortcuts_inhibit::zv1::client::{
                zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
                zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
            },
            linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1},
            pointer_constraints::zv1::client::{
                zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
            },
            relative_pointer::zv1::client::zwp_relative_pointer_v1,
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keymap, Keysym, Modifiers},
        pointer::{AxisScroll, PointerEvent, PointerEventKind, PointerHandler},
        pointer_constraints::{PointerConstraintsHandler, PointerConstraintsState},
        relative_pointer::{RelativeMotionEvent, RelativePointerHandler, RelativePointerState},
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{Window as HostWindow, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer as ShmBuffer, SlotPool},
    },
};

use super::Backend;
use crate::{
    cursor::CursorRenderElement,
    render::{Outline, PanelDraw, Panorama, ScenePass, SceneRenderer},
    scene::{self, Camera, InputMode, PanelGeom, ViewMode},
    state::{PopupGeom, WayrState},
};
use smithay::{
    backend::renderer::{
        Color32F, Offscreen,
        element::{
            AsRenderElements, Kind,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
        },
    },
    reexports::wayland_server::{
        Resource as _, backend::ObjectId as ServerObjectId,
        protocol::wl_surface::WlSurface as ServerSurface,
    },
    utils::{Buffer, Physical, Scale, Size},
};

const CLEAR_COLOR: [f32; 4] = [0.08, 0.08, 0.1, 1.0];
const DEFAULT_SIZE: (i32, i32) = (1280, 800);
/// Re-render interval when the host isn't driving us with frame callbacks
/// (nothing was committed last frame because nothing changed).
const IDLE_REDRAW: Duration = Duration::from_millis(16);

// --- Host-side events ----------------------------------------------------------

enum HostEvent {
    Configure {
        size: Option<(i32, i32)>,
    },
    Close,
    Frame,
    BufferReleased(ObjectId),
    Key {
        raw_code: u32,
        state: KeyState,
        time: u32,
    },
    PointerMotion {
        x: f64,
        y: f64,
        time: u32,
    },
    PointerButton {
        button: u32,
        state: ButtonState,
        time: u32,
    },
    PointerAxis(AxisFrame),
    RelativeMotion {
        dx: f64,
        dy: f64,
    },
    PointerLocked(bool),
    Modifiers(crate::input::HostModifiers),
    Keymap(String),
}

/// sctk dispatch state for the host connection.
pub struct HostState {
    registry: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    xdg: XdgShell,
    dmabuf: HostDmabufState,
    shm: Shm,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    relative_pointer_state: RelativePointerState,
    relative_pointer: Option<zwp_relative_pointer_v1::ZwpRelativePointerV1>,
    constraints: PointerConstraintsState,
    locked_pointer: Option<zwp_locked_pointer_v1::ZwpLockedPointerV1>,
    seat: Option<WlSeat>,
    shortcuts_inhibit_manager: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    shortcuts_inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    idle_inhibit_manager: Option<ZwpIdleInhibitManagerV1>,
    idle_inhibitor: Option<ZwpIdleInhibitorV1>,
    /// (fourcc, modifier) pairs the host accepts.
    host_formats: Vec<(u32, u64)>,
    /// Raw keycodes currently held, released into wAyR if the host takes keyboard focus away.
    pressed_keys: HashSet<u32>,
    events: Vec<HostEvent>,
}

/// How frames reach the host.
enum Presentation {
    /// Our GBM buffers, shared as dmabufs.
    Dmabuf,
    /// GPU readback into shared memory. Buffers are reused once the host releases them.
    Shm {
        pool: SlotPool,
        buffers: Vec<ShmBuffer>,
    },
}

const MAX_SHM_BUFFERS: usize = 3;

pub struct NestedData {
    conn: Connection,
    queue: EventQueue<HostState>,
    qh: QueueHandle<HostState>,
    host: HostState,
    window: HostWindow,

    renderer: GlesRenderer,
    scene: SceneRenderer,
    /// Composited panel/popup textures, by root wl_surface.
    tree_textures: HashMap<ServerObjectId, GlesTexture>,
    swapchain: Swapchain<GbmAllocator<DeviceFd>>,
    presentation: Presentation,
    /// Slots attached to the host and not yet released, by wl_buffer id.
    in_flight: Vec<(ObjectId, Slot<GbmBuffer>)>,

    pub output: Output,
    damage_tracker: OutputDamageTracker,
    size: (i32, i32),
    configured: bool,
    /// Committed a frame and waiting for the host's frame callback.
    frame_pending: bool,
    idle_redraw_scheduled: bool,
    loop_handle: LoopHandle<'static, WayrState>,
}

impl NestedData {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    pub fn set_pointer_lock(&mut self, lock: bool) {
        if lock {
            if self.host.locked_pointer.is_some() {
                return;
            }
            let Some(pointer) = self.host.pointer.clone() else {
                return;
            };
            // Persistent: the host re-activates it when our window regains the pointer.
            match self.host.constraints.lock_pointer(
                self.window.wl_surface(),
                &pointer,
                None,
                zwp_pointer_constraints_v1::Lifetime::Persistent,
                &self.qh,
            ) {
                Ok(locked) => self.host.locked_pointer = Some(locked),
                Err(err) => tracing::warn!(?err, "host has no pointer constraints"),
            }
        } else if let Some(locked) = self.host.locked_pointer.take() {
            locked.destroy();
        }
        self.flush();
    }

    /// While active (and the host honours it), the host forwards its own shortcuts to us
    /// whenever our window has keyboard focus. Used only in Insert mode so the host's
    /// shortcuts keep working while navigating.
    pub fn set_shortcuts_inhibit(&mut self, inhibit: bool) {
        if inhibit && std::env::var_os("WAYR_NO_SHORTCUTS_INHIBIT").is_some() {
            tracing::debug!("shortcuts inhibit disabled by WAYR_NO_SHORTCUTS_INHIBIT");
            return;
        }
        if inhibit {
            if self.host.shortcuts_inhibitor.is_some() {
                return;
            }
            let (Some(manager), Some(seat)) =
                (&self.host.shortcuts_inhibit_manager, &self.host.seat)
            else {
                tracing::warn!(
                    manager = self.host.shortcuts_inhibit_manager.is_some(),
                    seat = self.host.seat.is_some(),
                    "cannot inhibit host shortcuts"
                );
                return;
            };
            let inhibitor = manager.inhibit_shortcuts(self.window.wl_surface(), seat, &self.qh, ());
            self.host.shortcuts_inhibitor = Some(inhibitor);
        } else if let Some(inhibitor) = self.host.shortcuts_inhibitor.take() {
            inhibitor.destroy();
        }
        self.flush();
    }

    /// Keep the host from idling (screen blank, lock) while a client inhibits idle.
    pub fn set_idle_inhibit(&mut self, inhibit: bool) {
        if inhibit {
            if self.host.idle_inhibitor.is_some() {
                return;
            }
            let Some(manager) = &self.host.idle_inhibit_manager else {
                tracing::debug!("host has no idle-inhibit");
                return;
            };
            let inhibitor = manager.create_inhibitor(self.window.wl_surface(), &self.qh, ());
            self.host.idle_inhibitor = Some(inhibitor);
        } else if let Some(inhibitor) = self.host.idle_inhibitor.take() {
            inhibitor.destroy();
        }
        self.flush();
    }

    pub fn flush(&self) {
        if let Err(err) = self.conn.flush() {
            tracing::warn!(?err, "failed to flush host connection");
        }
    }
}

// --- Init ------------------------------------------------------------------------

pub fn init(
    event_loop: &mut EventLoop<'static, WayrState>,
    display: Display<WayrState>,
    config: crate::config::Config,
) -> Result<WayrState> {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        bail!(
            "the nested backend needs a host Wayland compositor (WAYLAND_DISPLAY). \
             Remotely, run it through waypipe: waypipe ssh <vm> -- <wayr command>"
        );
    }
    let conn = Connection::connect_to_env().context("connecting to the host Wayland compositor")?;
    let (globals, mut queue) = registry_queue_init::<HostState>(&conn).context("host registry")?;
    let qh = queue.handle();

    let mut host = HostState {
        registry: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).context("host wl_compositor")?,
        xdg: XdgShell::bind(&globals, &qh).context("host xdg_wm_base")?,
        dmabuf: HostDmabufState::new(&globals, &qh),
        shm: Shm::bind(&globals, &qh).context("host wl_shm")?,
        keyboard: None,
        pointer: None,
        relative_pointer_state: RelativePointerState::bind(&globals, &qh),
        relative_pointer: None,
        constraints: PointerConstraintsState::bind(&globals, &qh),
        locked_pointer: None,
        seat: None,
        shortcuts_inhibit_manager: globals.bind(&qh, 1..=1, ()).ok(),
        shortcuts_inhibitor: None,
        idle_inhibit_manager: globals.bind(&qh, 1..=1, ()).ok(),
        idle_inhibitor: None,
        host_formats: Vec::new(),
        pressed_keys: HashSet::new(),
        events: Vec::new(),
    };

    // Learn which dmabuf formats/modifiers the host (or waypipe) accepts.
    let force_shm = std::env::var_os("WAYR_HOST_SHM").is_some_and(|v| v != "0");
    match host.dmabuf.version() {
        _ if force_shm => {}
        None => {}
        Some(v) if v >= 4 => {
            let _feedback = host.dmabuf.get_default_feedback(&qh)?;
            queue.roundtrip(&mut host)?;
        }
        Some(_) => {
            queue.roundtrip(&mut host)?;
            host.host_formats = host
                .dmabuf
                .modifiers()
                .iter()
                .map(|f| (f.format, f.modifier))
                .collect();
        }
    }

    // GPU: render node -> GBM -> EGL -> GLES.
    let node_path = render_node_path()?;
    tracing::info!(path = %node_path.display(), "render node");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&node_path)
        .with_context(|| format!("opening {}", node_path.display()))?;
    // A plain fd: render nodes have no DRM master, and DrmDeviceFd would warn about it.
    let device_fd = DeviceFd::from(OwnedFd::from(file));
    let node = DrmNode::from_path(&node_path)?;
    let gbm = GbmDevice::new(device_fd).context("creating GBM device")?;
    let egl_display = unsafe { EGLDisplay::new(gbm.clone()) }.context("creating EGL display")?;
    let context = EGLContext::new(&egl_display).context("creating EGL context")?;
    let mut renderer = unsafe { GlesRenderer::new(context) }.context("creating GLES renderer")?;
    let panorama = Panorama::from_env_or(config.panorama().as_deref());
    let scene = renderer
        .with_context(|_| SceneRenderer::new(&panorama))
        .context("GL context for scene renderer")?
        .context("creating scene renderer")?;
    drop(panorama);

    let use_shm = force_shm || host.dmabuf.version().is_none();
    let (modifiers, presentation) = if use_shm {
        let pool = SlotPool::new(
            DEFAULT_SIZE.0 as usize * DEFAULT_SIZE.1 as usize * 4,
            &host.shm,
        )
        .context("creating host shm pool")?;
        tracing::info!(
            forced = force_shm,
            "host presentation: wl_shm XRGB8888 (GPU readback)"
        );
        (
            render_modifiers(&renderer),
            Presentation::Shm {
                pool,
                buffers: Vec::new(),
            },
        )
    } else {
        let modifiers = choose_modifiers(&host.host_formats, &renderer);
        tracing::info!(?modifiers, "host presentation: dmabuf XRGB8888");
        (modifiers, Presentation::Dmabuf)
    };
    let allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);
    let swapchain = Swapchain::new(
        allocator,
        DEFAULT_SIZE.0 as u32,
        DEFAULT_SIZE.1 as u32,
        Fourcc::Xrgb8888,
        modifiers,
    );

    // Host window. Size comes from the first configure.
    let surface = host.compositor.create_surface(&qh);
    let window = host
        .xdg
        .create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title("wAyR");
    window.set_app_id("wayr");
    window.set_min_size(Some((320, 200)));
    window.commit();

    // Our output (what wAyR's clients see).
    let dh = display.handle();
    let output = Output::new(
        "wayr-nested".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "wAyR".into(),
            model: "nested".into(),
        },
    );
    let _global = output.create_global::<WayrState>(&dh);
    let mode = Mode {
        size: DEFAULT_SIZE.into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        None,
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    let damage_tracker = OutputDamageTracker::from_output(&output);

    let client_formats = renderer.dmabuf_formats();
    let poll_fd = conn
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .context("host connection fd")?;

    let mut state = WayrState::new(
        event_loop,
        display,
        config,
        Backend::Nested(Box::new(NestedData {
            conn,
            queue,
            qh,
            host,
            window,
            renderer,
            scene,
            tree_textures: HashMap::new(),
            swapchain,
            presentation,
            in_flight: Vec::new(),
            output: output.clone(),
            damage_tracker,
            size: DEFAULT_SIZE,
            configured: false,
            frame_pending: false,
            idle_redraw_scheduled: false,
            loop_handle: event_loop.handle(),
        })),
    )?;

    // linux-dmabuf for our own clients, with feedback pointing at our render node.
    let dmabuf_global =
        match DmabufFeedbackBuilder::new(node.dev_id(), client_formats.clone()).build() {
            Ok(feedback) => state
                .dmabuf_state
                .create_global_with_default_feedback::<WayrState>(&dh, &feedback),
            Err(err) => {
                tracing::warn!(?err, "dmabuf feedback failed; using dmabuf v3");
                state
                    .dmabuf_state
                    .create_global::<WayrState>(&dh, client_formats)
            }
        };
    state.dmabuf_global = Some(dmabuf_global);
    state.space.map_output(&output, (0, 0));

    event_loop
        .handle()
        .insert_source(
            Generic::new(poll_fd, Interest::READ, TriggerMode::Level),
            |_, _, state| {
                dispatch_host(state);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| anyhow::anyhow!("host connection source: {e}"))?;

    let Backend::Nested(data) = &state.backend;
    data.flush();
    Ok(state)
}

fn render_node_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("WAYR_RENDER_NODE") {
        return Ok(path.into());
    }
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .context("listing /dev/dri")?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    nodes
        .into_iter()
        .next()
        .context("no /dev/dri/renderD* node; set WAYR_RENDER_NODE")
}

/// Every XRGB8888 modifier our renderer can render to (shm mode: the host never sees them).
fn render_modifiers(renderer: &GlesRenderer) -> Vec<Modifier> {
    renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .filter(|f| f.code == Fourcc::Xrgb8888)
        .map(|f| f.modifier)
        .collect()
}

/// Pick XRGB8888 modifiers both the host accepts and our renderer can render to.
/// LINEAR alone is preferred: waypipe and cross-device hosts handle it best.
fn choose_modifiers(host_formats: &[(u32, u64)], renderer: &GlesRenderer) -> Vec<Modifier> {
    let xrgb = Fourcc::Xrgb8888 as u32;
    let host: Vec<Modifier> = host_formats
        .iter()
        .filter(|(f, _)| *f == xrgb)
        .map(|(_, m)| Modifier::from(*m))
        .collect();
    let render: HashSet<Modifier> = renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .filter(|f| f.code == Fourcc::Xrgb8888)
        .map(|f| f.modifier)
        .collect();

    if host.contains(&Modifier::Linear) && render.contains(&Modifier::Linear) {
        return vec![Modifier::Linear];
    }
    let both: Vec<Modifier> = host.into_iter().filter(|m| render.contains(m)).collect();
    if both.is_empty() {
        tracing::warn!("no common XRGB8888 modifier with the host; trying LINEAR");
        vec![Modifier::Linear]
    } else {
        both
    }
}

// --- Event pump ----------------------------------------------------------------------

fn dispatch_host(state: &mut WayrState) {
    let Backend::Nested(data) = &mut state.backend;

    let result = (|| -> Result<()> {
        data.queue.dispatch_pending(&mut data.host)?;
        if let Some(guard) = data.queue.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => return Err(err.into()),
            }
        }
        data.queue.dispatch_pending(&mut data.host)?;
        Ok(())
    })();
    if let Err(err) = result {
        tracing::error!(?err, "lost connection to the host compositor");
        state.loop_signal.stop();
        return;
    }

    let events = std::mem::take(&mut data.host.events);
    for event in events {
        handle_host_event(state, event);
    }
}

fn handle_host_event(state: &mut WayrState, event: HostEvent) {
    match event {
        HostEvent::Configure { size } => {
            let Backend::Nested(data) = &mut state.backend;
            let size = size.unwrap_or(data.size);
            let first = !data.configured;
            data.configured = true;
            if size != data.size || first {
                tracing::debug!(?size, "host configure");
                data.size = size;
                data.swapchain.resize(size.0 as u32, size.1 as u32);
                let mode = Mode {
                    size: size.into(),
                    refresh: 60_000,
                };
                data.output
                    .change_current_state(Some(mode), None, None, None);
                data.output.set_preferred(mode);
                smithay::desktop::layer_map_for_output(&data.output).arrange();
                state.last_usable_area = state.usable_area();
                state.reconfigure_windows();
            }
            // A configure must be followed by a commit; force a full frame.
            render(state, true);
        }
        HostEvent::Close => state.loop_signal.stop(),
        HostEvent::Frame => {
            let Backend::Nested(data) = &mut state.backend;
            data.frame_pending = false;
            render(state, false);
        }
        HostEvent::BufferReleased(id) => {
            let Backend::Nested(data) = &mut state.backend;
            data.in_flight.retain(|(buf, _)| *buf != id);
        }
        HostEvent::Key {
            raw_code,
            state: key_state,
            time,
        } => {
            // evdev -> xkb keycode
            state.handle_key(Keycode::new(raw_code + 8), key_state, time);
        }
        HostEvent::PointerMotion { x, y, time } => {
            state.handle_pointer_motion((x, y).into(), time);
        }
        HostEvent::PointerButton {
            button,
            state: button_state,
            time,
        } => state.handle_pointer_button(button, button_state, time),
        HostEvent::PointerAxis(frame) => state.handle_pointer_axis(frame),
        HostEvent::RelativeMotion { dx, dy } => state.handle_relative_motion(dx, dy),
        HostEvent::Modifiers(mods) => state.sync_host_modifiers(mods),
        HostEvent::Keymap(keymap) => state.set_keymap(keymap),
        HostEvent::PointerLocked(locked) => {
            tracing::debug!(locked, "host pointer lock");
            state.pointer_locked = locked;
            state.scene_dirty = true;
        }
    }
}

// --- Rendering --------------------------------------------------------------------------

fn render(state: &mut WayrState, force_commit: bool) {
    let time = state.elapsed_ms();
    let space3d = state.view == ViewMode::Space3D;
    state.tick(); // held movement keys -> camera motion -> scene_dirty
    state.update_layout();
    state.update_visibility();
    {
        let Backend::Nested(data) = &mut state.backend;
        if !data.configured || (data.frame_pending && !force_commit) {
            return;
        }
        // The 3D pass has no damage tracking: only redraw when something changed.
        if space3d && !state.scene_dirty && !force_commit {
            schedule_idle_redraw(data);
            send_frame_callbacks(state, time);
            return;
        }
    }
    // Needs the whole state, so gather it before borrowing the backend.
    let inputs = space3d.then(|| {
        state.scene_dirty = false;
        SceneInputs::gather(state)
    });
    let Backend::Nested(data) = &mut state.backend;

    let slot = match data.swapchain.acquire() {
        Ok(Some(slot)) => slot,
        Ok(None) => {
            tracing::debug!("all host buffers in flight; skipping frame");
            schedule_idle_redraw(data);
            return;
        }
        Err(err) => {
            tracing::error!(?err, "failed to allocate host buffer");
            return;
        }
    };
    let mut dmabuf = match slot.userdata().get::<Dmabuf>() {
        Some(d) => d.clone(),
        None => match slot.export() {
            Ok(d) => {
                slot.userdata().insert_if_missing(|| d.clone());
                d
            }
            Err(err) => {
                tracing::error!(?err, "failed to export host buffer");
                return;
            }
        },
    };

    let pointer_pos = state
        .seat
        .get_pointer()
        .map(|p| p.current_location())
        .unwrap_or_default();
    // 2D: cursor at the pointer. 3D: at the host pointer when it's free (unlocked or
    // Insert); hidden behind the reticle while locked.
    let cursor_at = match &inputs {
        None => Some(pointer_pos),
        Some(i) => i.cursor_at,
    };
    let mut cursor_elements = match cursor_at {
        Some(pos) => state.cursor.render_elements(&mut data.renderer, pos, 1.0),
        None => Vec::new(),
    };
    // Layer surfaces (Waybar, launchers): in 3D the overlay, top and bottom layers are a
    // HUD over the scene (Waybar defaults to the bottom layer); a background layer
    // (wallpaper) would cover the scene, so it only shows in 2D.
    if inputs.is_some() {
        cursor_elements.extend(layer_elements(
            &mut data.renderer,
            &data.output,
            &[WlrLayer::Overlay, WlrLayer::Top, WlrLayer::Bottom],
        ));
    }
    let hud = [WlrLayer::Overlay, WlrLayer::Top];
    // Desktop2D with a chosen window: draw just that window (with its popups) between the
    // layers, instead of the whole Space where every window shares the same position.
    let shown_2d = state.desktop_window.as_ref().filter(|_| inputs.is_none());
    if shown_2d.is_some() {
        cursor_elements.extend(layer_elements(&mut data.renderer, &data.output, &hud));
    }
    if let Some(window) = shown_2d {
        let location =
            state.space.element_location(window).unwrap_or_default() - window.geometry().loc;
        cursor_elements.extend(AsRenderElements::<GlesRenderer>::render_elements::<
            CursorRenderElement<GlesRenderer>,
        >(
            window,
            &mut data.renderer,
            location.to_physical_precise_round(1.0),
            Scale::from(1.0),
            1.0,
        ));
        cursor_elements.extend(layer_elements(
            &mut data.renderer,
            &data.output,
            &[WlrLayer::Bottom, WlrLayer::Background],
        ));
    }
    let spaces: Vec<&Space<Window>> = if shown_2d.is_some() {
        Vec::new()
    } else {
        vec![&state.space]
    };
    let (panels, popups) = match &inputs {
        Some(i) => build_quads(data, i),
        None => (Vec::new(), Vec::new()),
    };

    let age = if force_commit { 0 } else { slot.age() as usize };
    let shm = matches!(data.presentation, Presentation::Shm { .. });
    let (damage, readback) = {
        let mut target = match data.renderer.bind(&mut dmabuf) {
            Ok(t) => t,
            Err(err) => {
                tracing::error!(?err, "failed to bind host buffer");
                return;
            }
        };
        let damage = if let Some(inputs) = &inputs {
            match render_scene(
                &mut data.renderer,
                &mut target,
                &mut data.scene,
                data.size,
                &state.camera,
                &panels,
                &popups,
                inputs,
                &cursor_elements,
            ) {
                Ok(sync) => {
                    if let Err(err) = sync.wait() {
                        tracing::warn!(?err, "render sync interrupted");
                    }
                    // This buffer now holds a 3D frame the 2D damage tracker never saw.
                    // Forget its history so the next 2D frames redraw every buffer in full
                    // (otherwise stale fly-in frames show through between cursor damage).
                    data.damage_tracker = OutputDamageTracker::from_output(&data.output);
                    Some(vec![Rectangle::from_size(data.size.into())])
                }
                Err(err) => {
                    tracing::error!(?err, "scene render failed");
                    return;
                }
            }
        } else {
            match render_output::<_, CursorRenderElement<GlesRenderer>, _, _>(
                &data.output,
                &mut data.renderer,
                &mut target,
                1.0,
                age,
                spaces,
                &cursor_elements,
                &mut data.damage_tracker,
                CLEAR_COLOR,
            ) {
                Ok(result) => {
                    // The host reads the buffer once we commit; NVIDIA has no implicit sync.
                    if let Err(err) = result.sync.wait() {
                        tracing::warn!(?err, "render sync interrupted");
                    }
                    result.damage.cloned()
                }
                Err(err) => {
                    tracing::error!(?err, "render failed");
                    return;
                }
            }
        };
        let changed = damage.as_ref().is_some_and(|d| !d.is_empty()) || force_commit;
        // shm: download the finished frame while it's still bound.
        let readback = if shm && changed {
            let region = Rectangle::from_size(data.size.into());
            match data
                .renderer
                .copy_framebuffer(&target, region, Fourcc::Xrgb8888)
            {
                Ok(mapping) => Some(mapping),
                Err(err) => {
                    tracing::error!(?err, "framebuffer readback failed");
                    return;
                }
            }
        } else {
            None
        };
        (damage, readback)
    };

    let damage = match damage {
        Some(d) if !d.is_empty() || force_commit => d,
        _ => {
            // Nothing changed: don't commit, but keep clients' frame callbacks ticking.
            schedule_idle_redraw(data);
            send_frame_callbacks(state, time);
            return;
        }
    };

    let surface = data.window.wl_surface().clone();
    let mut in_flight_id = None;
    match &mut data.presentation {
        Presentation::Dmabuf => {
            let Some(buffer) = host_dmabuf_buffer(data, &slot, &dmabuf) else {
                return;
            };
            surface.attach(Some(&buffer), 0, 0);
            in_flight_id = Some(buffer.id());
        }
        Presentation::Shm { pool, buffers } => {
            let Some(mapping) = readback else { return };
            let pixels = match data.renderer.map_texture(&mapping) {
                Ok(p) => p,
                Err(err) => {
                    tracing::error!(?err, "mapping readback failed");
                    return;
                }
            };
            let (w, h) = data.size;
            let stride = w as usize * 4;
            // Reuse a released buffer of the right size; otherwise allocate (bounded).
            buffers.retain(|b| b.height() == h && b.stride() == stride as i32);
            let idx = match buffers.iter().position(|b| b.canvas(pool).is_some()) {
                Some(i) => i,
                None if buffers.len() < MAX_SHM_BUFFERS => {
                    match pool.create_buffer(w, h, stride as i32, wl_shm::Format::Xrgb8888) {
                        Ok((buffer, _)) => {
                            buffers.push(buffer);
                            buffers.len() - 1
                        }
                        Err(err) => {
                            tracing::error!(?err, "failed to allocate host shm buffer");
                            return;
                        }
                    }
                }
                None => {
                    tracing::debug!("all host shm buffers busy; skipping frame");
                    schedule_idle_redraw(data);
                    return;
                }
            };
            let buffer = &buffers[idx];
            let Some(canvas) = buffer.canvas(pool) else {
                return;
            };
            // GL readback rows are bottom-up unless smithay already flipped them.
            if !mapping.flipped() {
                for (dst, src) in canvas
                    .chunks_exact_mut(stride)
                    .zip(pixels.chunks_exact(stride).rev())
                {
                    dst.copy_from_slice(src);
                }
            } else {
                canvas[..pixels.len()].copy_from_slice(pixels);
            }
            if let Err(err) = buffer.attach_to(&surface) {
                tracing::error!(?err, "failed to attach shm buffer");
                return;
            }
        }
    }

    if force_commit {
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
    } else {
        for rect in &damage {
            surface.damage_buffer(rect.loc.x, rect.loc.y, rect.size.w, rect.size.h);
        }
    }
    surface.frame(&data.qh, surface.clone());
    surface.commit();
    data.swapchain.submitted(&slot);
    if let Some(id) = in_flight_id {
        // Held until the host releases it, so the swapchain won't reuse it early.
        data.in_flight.push((id, slot));
    }
    data.frame_pending = true;
    data.flush();

    send_frame_callbacks(state, time);
}

/// The host-side wl_buffer for a swapchain slot, created once per slot.
fn host_dmabuf_buffer(
    data: &NestedData,
    slot: &Slot<GbmBuffer>,
    dmabuf: &Dmabuf,
) -> Option<WlBuffer> {
    if let Some(b) = slot.userdata().get::<WlBuffer>() {
        return Some(b.clone());
    }
    let Ok(params) = data.host.dmabuf.create_params(&data.qh) else {
        tracing::error!("host dmabuf params unavailable");
        return None;
    };
    for (i, ((fd, offset), stride)) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .enumerate()
    {
        params.add(
            fd,
            i as u32,
            offset,
            stride,
            u64::from(dmabuf.format().modifier),
        );
    }
    let (buffer, _params) = params.create_immed(
        data.size.0,
        data.size.1,
        Fourcc::Xrgb8888 as u32,
        zwp_linux_buffer_params_v1::Flags::empty(),
        &data.qh,
    );
    slot.userdata().insert_if_missing(|| buffer.clone());
    Some(buffer)
}

/// Everything the 3D pass needs from `WayrState` (camera excluded).
struct SceneInputs {
    geoms: Vec<(Window, PanelGeom)>,
    /// Popups of all panels, floating in front of them.
    popups: Vec<PopupGeom>,
    /// Unit-quad models of the popups' shadows.
    shadows: Vec<glam::Mat4>,
    outlines: Vec<Outline>,
    reticle: bool,
    hot_corner: bool,
    /// Where to draw the pointer cursor, if visible.
    cursor_at: Option<Point<f64, Logical>>,
}

impl SceneInputs {
    fn gather(state: &WayrState) -> Self {
        // Hidden panels are culled: no compositing, drawing, or aiming.
        let mut geoms = state.panel_geometry();
        geoms.retain(|(w, _)| !state.hidden.contains(w));
        let navigate = state.input_mode == InputMode::Navigate;
        let locked = navigate && state.pointer_locked;

        let mut outlines = Vec::new();
        let outline = |window: &Window, color| {
            geoms
                .iter()
                .find(|(w, _)| w == window)
                .map(|(_, g)| Outline {
                    corners: g.corners(),
                    color,
                    width_px: state.config.file.colors.border_width_px,
                })
        };
        if let Some(focused) = &state.focused {
            let color = if navigate {
                state.config.focus
            } else {
                state.config.insert
            };
            outlines.extend(outline(focused, color));
        }
        if locked
            && let Some(aimed) = state.aimed_panel(&geoms)
            && Some(&aimed) != state.focused.as_ref()
        {
            outlines.extend(outline(&aimed, state.config.aim));
        }

        tracing::trace!(
            panels = geoms.len(),
            outlines = outlines.len(),
            focused = state.focused.is_some(),
            "scene inputs"
        );
        let mut popups = Vec::new();
        let mut shadows = Vec::new();
        for (window, panel) in &geoms {
            for popup in state.popup_geometry(window, panel) {
                let pad = scene::SHADOW_PAD_PX;
                let (ox, oy) = scene::SHADOW_OFFSET_PX;
                let (x, y) = (popup.geom.origin_px.0 as f32, popup.geom.origin_px.1 as f32);
                let (w, h) = (popup.geom.size_px.0 as f32, popup.geom.size_px.1 as f32);
                let size = (w + 2.0 * pad, h + 2.0 * pad);
                let pose = panel.sub_pose((x - pad + ox, y - pad + oy), size, scene::SHADOW_LIFT_M);
                let ppm = panel.ppm();
                shadows.push(pose.model((size.0 / ppm, size.1 / ppm)));
                popups.push(popup);
            }
        }
        Self {
            geoms,
            popups,
            shadows,
            outlines,
            reticle: locked,
            hot_corner: state.input_mode == InputMode::Insert && state.in_hot_corner(),
            cursor_at: (!locked).then_some(state.screen_pointer),
        }
    }
}

// ObjectId's interior mutability (alive flag) isn't part of Hash/Eq.
#[allow(clippy::mutable_key_type)]
/// Composite every panel (toplevel + subsurfaces) and every popup tree into textures and
/// pair them with their placement. Textures are cached per surface and get mipmaps.
fn build_quads(data: &mut NestedData, inputs: &SceneInputs) -> (Vec<PanelDraw>, Vec<PanelDraw>) {
    let mut used = HashSet::new();
    let mut quad = |data: &mut NestedData,
                    surface: &ServerSurface,
                    surface_origin: Point<i32, Logical>,
                    geom: &PanelGeom| {
        let bbox = Rectangle::new(geom.origin_px.into(), geom.size_px.into());
        let tex = composite_tree(
            &mut data.renderer,
            &mut data.tree_textures,
            &mut used,
            surface,
            surface_origin,
            bbox,
        )?;
        let scene = &data.scene;
        let _ = data
            .renderer
            .with_context(|_| scene.generate_mipmaps(tex.tex_id()));
        Some(PanelDraw {
            tex_id: tex.tex_id(),
            y_inverted: tex.is_y_inverted(),
            opaque: false,
            model: geom.model(),
            mipmapped: true,
        })
    };

    let panels = inputs
        .geoms
        .iter()
        .filter_map(|(window, geom)| {
            let surface = window.toplevel()?.wl_surface().clone();
            quad(data, &surface, (0, 0).into(), geom)
        })
        .collect();
    let popups = inputs
        .popups
        .iter()
        .filter_map(|p| quad(data, p.popup.wl_surface(), p.surface_origin, &p.geom))
        .collect();
    data.tree_textures.retain(|id, _| used.contains(id));
    (panels, popups)
}

// ObjectId's interior mutability (alive flag) isn't part of Hash/Eq.
#[allow(clippy::mutable_key_type)]
/// Render one surface tree (no popups) into a cached texture covering `bbox`
/// (window-local), with the tree's root surface at `surface_origin`.
fn composite_tree(
    renderer: &mut GlesRenderer,
    cache: &mut HashMap<ServerObjectId, GlesTexture>,
    used: &mut HashSet<ServerObjectId>,
    surface: &ServerSurface,
    surface_origin: Point<i32, Logical>,
    bbox: Rectangle<i32, Logical>,
) -> Option<GlesTexture> {
    let key = surface.id();
    used.insert(key.clone());
    let buffer_size: Size<i32, Buffer> = (bbox.size.w, bbox.size.h).into();
    let mut tex = match cache.get(&key) {
        Some(t) if t.size() == buffer_size => t.clone(),
        _ => {
            let t: GlesTexture =
                Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, buffer_size)
                    .map_err(|err| tracing::warn!(?err, "failed to allocate panel texture"))
                    .ok()?;
            cache.insert(key, t.clone());
            t
        }
    };

    if let Err(err) = import_surface_tree(renderer, surface) {
        tracing::warn!(?err, "failed to import client buffer");
    }
    let location = (surface_origin - bbox.loc)
        .to_f64()
        .to_physical(1.0)
        .to_i32_round();
    let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, surface, location, 1.0, 1.0, Kind::Unspecified);

    let size: Size<i32, Physical> = (bbox.size.w, bbox.size.h).into();
    let full = Rectangle::from_size(size);
    let result = (|| -> Result<SyncPoint> {
        let mut target = renderer.bind(&mut tex)?;
        let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
        frame.clear(Color32F::new(0.0, 0.0, 0.0, 0.0), &[full])?;
        draw_render_elements(&mut frame, 1.0, &elements, &[full])?;
        Ok(frame.finish()?)
    })();
    match result {
        Ok(sync) => {
            let _ = sync.wait();
            Some(tex)
        }
        Err(err) => {
            tracing::warn!(?err, "failed to composite surface tree");
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_scene(
    renderer: &mut GlesRenderer,
    target: &mut GlesTarget<'_>,
    scene: &mut SceneRenderer,
    size: (i32, i32),
    camera: &Camera,
    panels: &[PanelDraw],
    popups: &[PanelDraw],
    inputs: &SceneInputs,
    cursor: &[CursorRenderElement<GlesRenderer>],
) -> Result<SyncPoint> {
    let mut frame = renderer.render(target, size.into(), Transform::Normal)?;
    let aspect = size.0 as f32 / size.1.max(1) as f32;
    frame.with_context(|_| {
        scene.render(&ScenePass {
            size,
            view: camera.view(),
            view_rotation: camera.view_rotation(),
            projection: camera.projection(aspect),
            panels,
            popups,
            shadows: &inputs.shadows,
            outlines: &inputs.outlines,
            reticle: inputs.reticle,
            hot_corner: inputs
                .hot_corner
                .then_some(crate::input::HOT_CORNER_PX as f32),
        })
    })??;
    // The 2D cursor goes on top of the 3D frame.
    let full = Rectangle::from_size(size.into());
    draw_render_elements(&mut frame, 1.0, cursor, &[full])?;
    Ok(frame.finish()?)
}

fn schedule_idle_redraw(data: &mut NestedData) {
    if data.idle_redraw_scheduled {
        return;
    }
    data.idle_redraw_scheduled = true;
    let res = data
        .loop_handle
        .insert_source(Timer::from_duration(IDLE_REDRAW), |_, _, state| {
            let Backend::Nested(data) = &mut state.backend;
            data.idle_redraw_scheduled = false;
            render(state, false);
            TimeoutAction::Drop
        });
    if let Err(err) = res {
        tracing::error!(?err, "failed to schedule redraw");
    }
}

/// Render elements for the given layers of `output`, front to back.
fn layer_elements(
    renderer: &mut GlesRenderer,
    output: &Output,
    layers: &[WlrLayer],
) -> Vec<CursorRenderElement<GlesRenderer>> {
    let map = layer_map_for_output(output);
    let mut elements = Vec::new();
    for &layer in layers {
        for surface in map.layers_on(layer).rev() {
            let Some(geo) = map.layer_geometry(surface) else {
                continue;
            };
            elements.extend(AsRenderElements::<GlesRenderer>::render_elements::<
                CursorRenderElement<GlesRenderer>,
            >(
                surface,
                renderer,
                geo.loc.to_physical_precise_round(1.0),
                Scale::from(1.0),
                1.0,
            ));
        }
    }
    elements
}

fn send_frame_callbacks(state: &mut WayrState, time: u32) {
    let watchdog = state.watchdog_due(time);
    let Backend::Nested(data) = &state.backend;
    let output = data.output.clone();
    let time = Duration::from_millis(time as u64);
    for window in state.space.elements() {
        if !watchdog && state.hidden.contains(window) {
            continue;
        }
        window.send_frame(&output, time, Some(Duration::ZERO), |_, _| {
            Some(output.clone())
        });
    }
    // Layers: everything in 2D; in 3D everything but the background is shown.
    let space3d = state.view == ViewMode::Space3D;
    for layer in layer_map_for_output(&output).layers() {
        if space3d && layer.layer() == WlrLayer::Background {
            continue;
        }
        layer.send_frame(&output, time, Some(Duration::ZERO), |_, _| {
            Some(output.clone())
        });
    }
    state.cursor.send_frames(&output, time);
}

// --- sctk handlers (host side) ------------------------------------------------------------

impl CompositorHandler for HostState {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: i32,
    ) {
        // HiDPI hosts: we render at buffer scale 1 for now.
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: u32) {
        self.events.push(HostEvent::Frame);
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
}

impl OutputHandler for HostState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
}

impl WindowHandler for HostState {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &HostWindow) {
        self.events.push(HostEvent::Close);
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &HostWindow,
        configure: WindowConfigure,
        _serial: u32,
    ) {
        let size = match configure.new_size {
            (Some(w), Some(h)) => Some((w.get() as i32, h.get() as i32)),
            _ => None,
        };
        self.events.push(HostEvent::Configure { size });
    }
}

impl SeatHandler for HostState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: WlSeat) {
        self.seat.get_or_insert(seat);
    }
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        // sctk doesn't call new_seat for seats that existed at startup; the keyboard's seat
        // is the one keyboard-shortcuts-inhibit needs.
        if capability == Capability::Keyboard {
            self.seat = Some(seat.clone());
        }
        match capability {
            Capability::Keyboard if self.keyboard.is_none() => {
                match self.seat_state.get_keyboard(qh, &seat, None) {
                    Ok(kb) => self.keyboard = Some(kb),
                    Err(err) => tracing::warn!(?err, "host keyboard unavailable"),
                }
            }
            Capability::Pointer if self.pointer.is_none() => {
                match self.seat_state.get_pointer(qh, &seat) {
                    Ok(p) => {
                        match self.relative_pointer_state.get_relative_pointer(&p, qh) {
                            Ok(rp) => self.relative_pointer = Some(rp),
                            Err(err) => tracing::warn!(?err, "host has no relative pointer"),
                        }
                        self.pointer = Some(p);
                    }
                    Err(err) => tracing::warn!(?err, "host pointer unavailable"),
                }
            }
            _ => {}
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Keyboard => {
                if let Some(kb) = self.keyboard.take() {
                    kb.release();
                }
            }
            Capability::Pointer => {
                if let Some(rp) = self.relative_pointer.take() {
                    rp.destroy();
                }
                if let Some(locked) = self.locked_pointer.take() {
                    locked.destroy();
                }
                if let Some(p) = self.pointer.take() {
                    p.release();
                }
            }
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
}

impl KeyboardHandler for HostState {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: &WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: &WlSurface,
        _: u32,
    ) {
        // Release anything still held so wAyR's clients don't see stuck keys
        // (e.g. a host shortcut moved focus away mid-press).
        for raw_code in self.pressed_keys.drain() {
            self.events.push(HostEvent::Key {
                raw_code,
                state: KeyState::Released,
                time: 0,
            });
        }
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.pressed_keys.insert(event.raw_code);
        self.events.push(HostEvent::Key {
            raw_code: event.raw_code,
            state: KeyState::Pressed,
            time: event.time,
        });
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.pressed_keys.remove(&event.raw_code);
        self.events.push(HostEvent::Key {
            raw_code: event.raw_code,
            state: KeyState::Released,
            time: event.time,
        });
    }
    fn update_keymap(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        keymap: Keymap<'_>,
    ) {
        // Raw keycodes only mean something relative to the host's keymap (layouts,
        // virtual keyboards), so wAyR's seat uses the same one.
        self.events.push(HostEvent::Keymap(keymap.as_string()));
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: u32,
    ) {
        tracing::debug!(?modifiers, "host modifiers");
        // wAyR keeps its own xkb state from raw key events, but hosts may swallow modifier
        // key presses (e.g. a dwl-style compositor's mod key) while still reporting the
        // modifier state. wAyR reconciles the two (WayrState::sync_host_modifiers).
        self.events
            .push(HostEvent::Modifiers(crate::input::HostModifiers {
                shift: modifiers.shift,
                ctrl: modifiers.ctrl,
                alt: modifiers.alt,
                logo: modifiers.logo,
            }));
    }
}

impl PointerHandler for HostState {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        pointer: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    // Hide the host cursor; wAyR draws its own.
                    pointer.set_cursor(serial, None, 0, 0);
                    self.events.push(HostEvent::PointerMotion {
                        x: event.position.0,
                        y: event.position.1,
                        time: 0,
                    });
                }
                PointerEventKind::Leave { .. } => {}
                PointerEventKind::Motion { time } => self.events.push(HostEvent::PointerMotion {
                    x: event.position.0,
                    y: event.position.1,
                    time,
                }),
                PointerEventKind::Press { time, button, .. } => {
                    self.events.push(HostEvent::PointerButton {
                        button,
                        state: ButtonState::Pressed,
                        time,
                    })
                }
                PointerEventKind::Release { time, button, .. } => {
                    self.events.push(HostEvent::PointerButton {
                        button,
                        state: ButtonState::Released,
                        time,
                    })
                }
                PointerEventKind::Axis {
                    time,
                    horizontal,
                    vertical,
                    source,
                } => self.events.push(HostEvent::PointerAxis(axis_frame(
                    time, horizontal, vertical, source,
                ))),
            }
        }
    }
}

fn axis_frame(
    time: u32,
    horizontal: AxisScroll,
    vertical: AxisScroll,
    source: Option<wl_pointer::AxisSource>,
) -> AxisFrame {
    let source = match source {
        Some(wl_pointer::AxisSource::Finger) => AxisSource::Finger,
        Some(wl_pointer::AxisSource::Continuous) => AxisSource::Continuous,
        Some(wl_pointer::AxisSource::WheelTilt) => AxisSource::WheelTilt,
        _ => AxisSource::Wheel,
    };
    let mut frame = AxisFrame::new(time).source(source);
    for (axis, scroll) in [(Axis::Horizontal, horizontal), (Axis::Vertical, vertical)] {
        if scroll.absolute != 0.0 {
            frame = frame.value(axis, scroll.absolute);
        }
        if scroll.discrete != 0 {
            frame = frame.v120(axis, scroll.discrete * 120);
        }
        if scroll.stop {
            frame = frame.stop(axis);
        }
    }
    frame
}

impl DmabufHandler for HostState {
    fn dmabuf_state(&mut self) -> &mut HostDmabufState {
        &mut self.dmabuf
    }
    fn dmabuf_feedback(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        feedback: DmabufFeedback,
    ) {
        let table = feedback.format_table();
        self.host_formats = feedback
            .tranches()
            .iter()
            .flat_map(|t| t.formats.iter())
            .filter_map(|&i| table.get(i as usize))
            .map(|f| (f.format, f.modifier))
            .collect();
    }
    fn created(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        _: WlBuffer,
    ) {
    }
    fn failed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
    ) {
        tracing::error!("host rejected a dmabuf buffer");
    }
    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, buffer: &WlBuffer) {
        self.events.push(HostEvent::BufferReleased(buffer.id()));
    }
}

impl RelativePointerHandler for HostState {
    fn relative_pointer_motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
        _: &WlPointer,
        event: RelativeMotionEvent,
    ) {
        // Unaccelerated: mouselook should map hand motion 1:1.
        self.events.push(HostEvent::RelativeMotion {
            dx: event.delta_unaccel.0,
            dy: event.delta_unaccel.1,
        });
    }
}

impl PointerConstraintsHandler for HostState {
    fn confined(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        _: &WlSurface,
        _: &WlPointer,
    ) {
    }
    fn unconfined(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        _: &WlSurface,
        _: &WlPointer,
    ) {
    }
    fn locked(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        _: &WlSurface,
        _: &WlPointer,
    ) {
        self.events.push(HostEvent::PointerLocked(true));
    }
    fn unlocked(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        _: &WlSurface,
        _: &WlPointer,
    ) {
        self.events.push(HostEvent::PointerLocked(false));
    }
}

impl Dispatch<ZwpIdleInhibitManagerV1, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &ZwpIdleInhibitManagerV1,
        _: <ZwpIdleInhibitManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // No events.
    }
}

impl Dispatch<ZwpIdleInhibitorV1, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &ZwpIdleInhibitorV1,
        _: <ZwpIdleInhibitorV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // No events.
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitManagerV1, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitManagerV1,
        _: <ZwpKeyboardShortcutsInhibitManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // No events.
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => {
                tracing::info!("host shortcuts inhibited (keys pass through to wAyR)")
            }
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => {
                tracing::info!("host shortcuts restored")
            }
            _ => {}
        }
    }
}

impl ShmHandler for HostState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for HostState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(HostState);
delegate_output!(HostState);
delegate_seat!(HostState);
delegate_keyboard!(HostState);
delegate_pointer!(HostState);
delegate_xdg_shell!(HostState);
delegate_xdg_window!(HostState);
delegate_dmabuf!(HostState);
delegate_shm!(HostState);
delegate_relative_pointer!(HostState);
delegate_pointer_constraints!(HostState);
delegate_registry!(HostState);

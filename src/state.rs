use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    sync::Arc,
    time::Instant,
};

use smithay::{
    desktop::{
        PopupKind, PopupManager, Space, Window, WindowSurfaceType, utils::bbox_from_surface_tree,
    },
    input::{Seat, SeatState},
    reexports::{
        calloop::{EventLoop, Interest, LoopSignal, Mode, PostAction, generic::Generic},
        wayland_server::{
            Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{Logical, Point},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufGlobal, DmabufState},
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::xdg::XdgShellState,
        shm::ShmState,
        socket::ListeningSocketSource,
    },
};

use crate::{
    backend::Backend,
    cursor::Cursor,
    rostrum::Rostrums,
    scene::{self, Camera, InputMode, PanelGeom, ViewMode},
};

/// A popup floating in front of its panel.
pub struct PopupGeom {
    pub popup: PopupKind,
    /// Window-local origin of the popup's surface.
    pub surface_origin: Point<i32, Logical>,
    pub geom: PanelGeom,
}

pub struct WayrState {
    pub start_time: Instant,
    pub socket_name: OsString,
    /// `DISPLAY` of our xwayland-satellite, passed to programs we launch.
    pub x_display: Option<String>,
    pub display_handle: DisplayHandle,
    pub loop_signal: LoopSignal,

    pub backend: Backend,

    /// 2D scene for M0. The 3D scene (panels, rostrums, camera) is layered on in M1.
    pub space: Space<Window>,
    pub popups: PopupManager,

    // 3D scene
    pub view: ViewMode,
    pub camera: Camera,
    /// Toplevels in creation order (stable panel slots; Space order changes on raise).
    pub panels: Vec<Window>,
    pub rostrums: Rostrums,
    pub config: crate::config::Config,
    /// The config file, for reloads (`wayr msg reload`).
    pub config_path: Option<std::path::PathBuf>,
    /// The IPC socket (`wayr msg`), passed to programs we launch as WAYR_SOCKET.
    pub ipc_socket: Option<std::path::PathBuf>,
    /// Keeps the config file watcher alive.
    pub config_watcher: Option<notify::RecommendedWatcher>,
    /// The shown scene's file (`scene_store`) and its directory's watcher.
    pub scene: crate::scene_store::SceneStore,
    pub scenes_watcher: Option<notify::RecommendedWatcher>,
    /// Windows whose `[[rule]]`s were checked (once, when they first show).
    pub ruled: HashSet<Window>,
    /// Which rostrum (slot index) each window belongs to; set when it maps.
    pub window_rostrum: HashMap<Window, usize>,
    /// Free/tile placements, current layout targets, running reflow tweens.
    pub placements: HashMap<Window, crate::layout::Placement>,
    pub targets: HashMap<Window, scene::Pose>,
    pub tweens: HashMap<Window, crate::layout::Tween>,
    /// Panel sizes (meters): the latest target, and running size tweens.
    pub size_targets: HashMap<Window, (f32, f32)>,
    pub size_tweens: HashMap<Window, crate::layout::SizeTween>,
    /// Panel poses for this frame (see `update_layout`).
    pub layout_cache: Vec<(Window, PanelGeom)>,
    /// Desktop2D: the window shown, the one being flown to, and what to restore after.
    pub desktop_window: Option<Window>,
    /// The fullscreen window (shown in 2D over the whole output, HUD hidden), and
    /// whether going fullscreen is what entered 2D (so leaving it returns to 3D).
    pub fullscreen: Option<Window>,
    /// Toplevels marked modal (xdg-dialog-v1).
    pub modal: Vec<smithay::wayland::shell::xdg::ToplevelSurface>,
    pub fullscreen_entered_2d: bool,
    pub pending_2d: Option<Window>,
    pub return_2d: Option<crate::desktop2d::Return2d>,
    /// Something visible changed since the last presented 3D frame.
    pub scene_dirty: bool,
    /// Gaussian splat environment (loading, sorting).
    pub splats: crate::splat::SplatEnv,
    /// Window size as a factor of the usable area (absent = 1 × 1); see `panel_size`.
    pub panel_factors: HashMap<Window, (f32, f32)>,
    /// An oversized window shown at the usable area while in (or entering) 2D.
    pub fill_2d: Option<Window>,
    /// Entering 2D waits for this window to commit the usable-area size (since when).
    pub pending_fill: Option<(Window, Instant)>,
    /// Saved panels (rostrum, size, placement by app id) and each live window's entry.
    pub panel_store: crate::panel_store::PanelStore,
    pub panel_entries: HashMap<Window, u64>,
    /// Windows to place afresh on the next layout (reset workspace), not where shown.
    pub replace: HashSet<Window>,
    /// Fractional wheel notches not yet applied to a panel size.
    pub wheel_accum: f64,
    /// The free or row panel being carried with Ctrl+left drag.
    pub drag: Option<crate::layout::Drag>,
    /// Panels outside the view: suspended, left the output, watchdog-only frame callbacks.
    pub hidden: HashSet<Window>,
    pub last_watchdog_ms: u32,
    pub input_mode: InputMode,
    /// The panel with the orange (blue in Insert) border; owns keyboard focus.
    pub focused: Option<Window>,
    /// Navigate wants the host pointer locked (cleared by Escape, set by a click).
    pub pointer_lock_wanted: bool,
    /// Host confirmed the lock is active.
    pub pointer_locked: bool,
    /// Host pointer position in output coordinates (top-left origin).
    pub screen_pointer: Point<f64, Logical>,
    /// Movement keys held in Navigate (evdev codes).
    pub held_keys: HashSet<u32>,
    /// Keys whose press reached a client; only their releases are forwarded.
    pub forwarded_keys: HashSet<u32>,
    pub last_tick: Instant,
    /// Raw keys the backend reported as held (evdev codes).
    pub host_held_keys: HashSet<u32>,
    /// Modifier presses we synthesized because the host reported the modifier without
    /// sending its key event.
    pub synthetic_modifiers: HashSet<u32>,
    /// Insert: the host pointer currently projects onto the focused panel.
    pub insert_pointer_on_panel: bool,
    /// Insert: time of the last left click off the focused panel (double-click exits).
    pub last_empty_click: Option<Instant>,

    // Protocol state
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: smithay::wayland::shell::wlr_layer::WlrLayerShellState,
    /// A layer surface (launcher) holding the keyboard exclusively.
    pub keyboard_layer: Option<smithay::desktop::LayerSurface>,
    /// To notice exclusive-zone changes.
    pub last_usable_area: Option<smithay::utils::Rectangle<i32, Logical>>,
    /// Surfaces with an active idle inhibitor.
    pub idle_inhibitors: Vec<WlSurface>,
    pub foreign_toplevels: crate::protocols::foreign_toplevel::ForeignToplevelState,
    pub workspaces: crate::protocols::workspace::WorkspaceState,
    /// Screen and window capture (wlr-screencopy, ext-image-copy-capture).
    pub capture: crate::protocols::capture::CaptureState,
    pub image_copy: crate::protocols::image_copy::ImageCopyState,
    pub output_power: crate::protocols::output_power::OutputPowerState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    #[allow(dead_code)] // owns the wl_output/xdg_output manager globals
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<WayrState>,
    pub data_device_state: DataDeviceState,
    /// Middle-click paste.
    pub primary_selection_state:
        smithay::wayland::selection::primary_selection::PrimarySelectionState,
    /// Clipboard managers, `wl-copy`/`wl-paste --watch` (both protocol versions).
    pub ext_data_control_state: smithay::wayland::selection::ext_data_control::DataControlState,
    /// ext-session-lock: locked, and the locker's surface.
    pub lock: crate::handlers::session_lock::LockState,
    pub session_lock_state: smithay::wayland::session_lock::SessionLockManagerState,
    pub shortcuts_inhibit_state:
        smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
    /// linux-drm-syncobj-v1 (DRM backend, `[drm] explicit_sync`).
    pub syncobj_state: Option<smithay::wayland::drm_syncobj::DrmSyncobjState>,
    pub loop_handle: smithay::reexports::calloop::LoopHandle<'static, WayrState>,
    pub idle_notifier_state: smithay::wayland::idle_notify::IdleNotifierState<WayrState>,
    pub activation_state: smithay::wayland::xdg_activation::XdgActivationState,
    pub wlr_data_control_state: smithay::wayland::selection::wlr_data_control::DataControlState,

    pub seat: Seat<WayrState>,
    pub cursor: Cursor,
    #[allow(dead_code)] // owns the wp_cursor_shape_manager_v1 global
    pub cursor_shape_state: CursorShapeManagerState,
}

impl WayrState {
    pub fn new(
        event_loop: &mut EventLoop<'static, WayrState>,
        display: Display<WayrState>,
        config: crate::config::Config,
        backend: Backend,
    ) -> anyhow::Result<Self> {
        let dh = display.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        smithay::wayland::idle_inhibit::IdleInhibitManagerState::new::<Self>(&dh);
        smithay::wayland::shell::xdg::decoration::XdgDecorationState::new::<Self>(&dh);
        smithay::wayland::shell::xdg::dialog::XdgDialogState::new::<Self>(&dh);
        smithay::wayland::text_input::TextInputManagerState::new::<Self>(&dh);
        smithay::wayland::xdg_toplevel_icon::XdgToplevelIconManager::new::<Self>(&dh);
        // Privileged globals (input method, data-control, capture, window lists, session
        // lock) are hidden from sandboxed clients: see `client_is_trusted`.
        smithay::wayland::input_method::InputMethodManagerState::new::<Self, _>(
            &dh,
            client_is_trusted,
        );
        smithay::wayland::security_context::SecurityContextState::new::<Self, _>(
            &dh,
            client_is_trusted,
        );
        crate::handlers::scale::init_globals(&dh);
        let foreign_toplevels = crate::protocols::foreign_toplevel::ForeignToplevelState::new(&dh);
        let workspaces = crate::protocols::workspace::WorkspaceState::new(&dh);
        crate::protocols::screencopy::init(&dh);
        let image_copy = crate::protocols::image_copy::ImageCopyState::new(&dh);
        let output_power = crate::protocols::output_power::OutputPowerState::new(&dh);
        let layer_shell_state =
            smithay::wayland::shell::wlr_layer::WlrLayerShellState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let dmabuf_state = DmabufState::new();
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let primary_selection_state =
            smithay::wayland::selection::primary_selection::PrimarySelectionState::new::<Self>(&dh);
        let ext_data_control_state =
            smithay::wayland::selection::ext_data_control::DataControlState::new::<Self, _>(
                &dh,
                Some(&primary_selection_state),
                client_is_trusted,
            );
        let session_lock_state = smithay::wayland::session_lock::SessionLockManagerState::new::<
            Self,
            _,
        >(&dh, client_is_trusted);
        let shortcuts_inhibit_state =
            smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState::new::<Self>(
                &dh,
            );
        let idle_notifier_state =
            smithay::wayland::idle_notify::IdleNotifierState::new(&dh, event_loop.handle());
        let activation_state =
            smithay::wayland::xdg_activation::XdgActivationState::new::<Self>(&dh);
        let wlr_data_control_state =
            smithay::wayland::selection::wlr_data_control::DataControlState::new::<Self, _>(
                &dh,
                Some(&primary_selection_state),
                client_is_trusted,
            );
        let cursor_shape_state = CursorShapeManagerState::new::<Self>(&dh);

        let mut seat_state = SeatState::new();
        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "seat0");
        let kb = &config.file.input.keyboard;
        if let Err(err) = seat.add_keyboard(kb.xkb(), kb.repeat_delay, kb.repeat_rate) {
            tracing::error!(
                ?err,
                ?kb,
                "[input.keyboard]: keymap failed; using the default"
            );
            seat.add_keyboard(Default::default(), kb.repeat_delay, kb.repeat_rate)?;
        }
        seat.add_pointer();

        let socket_name = init_wayland_listener(display, event_loop)?;

        Ok(Self {
            start_time: Instant::now(),
            socket_name,
            x_display: None,
            display_handle: dh,
            loop_signal: event_loop.get_signal(),
            backend,
            space: Space::default(),
            popups: PopupManager::default(),
            view: ViewMode::Space3D,
            panels: Vec::new(),
            rostrums: {
                let mut r = Rostrums::new();
                r.apply_config(&config.seeds, config.default_layout);
                r
            },
            camera: Camera {
                fov_y: config.file.camera.fov_y.to_radians(),
                ..Camera::home()
            },
            config,
            config_path: None,
            ipc_socket: None,
            config_watcher: None,
            scene: Default::default(),
            scenes_watcher: None,
            ruled: HashSet::new(),
            window_rostrum: HashMap::new(),
            placements: HashMap::new(),
            targets: HashMap::new(),
            tweens: HashMap::new(),
            size_targets: HashMap::new(),
            size_tweens: HashMap::new(),
            layout_cache: Vec::new(),
            desktop_window: None,
            fullscreen: None,
            modal: Vec::new(),
            fullscreen_entered_2d: false,
            pending_2d: None,
            return_2d: None,
            scene_dirty: true,
            splats: Default::default(),
            panel_factors: HashMap::new(),
            fill_2d: None,
            pending_fill: None,
            panel_store: crate::panel_store::PanelStore::default(),
            panel_entries: HashMap::new(),
            replace: HashSet::new(),
            wheel_accum: 0.0,
            drag: None,
            hidden: HashSet::new(),
            last_watchdog_ms: 0,
            input_mode: InputMode::Navigate,
            focused: None,
            pointer_lock_wanted: false,
            pointer_locked: false,
            screen_pointer: (0.0, 0.0).into(),
            held_keys: HashSet::new(),
            forwarded_keys: HashSet::new(),
            last_tick: Instant::now(),
            host_held_keys: HashSet::new(),
            synthetic_modifiers: HashSet::new(),
            insert_pointer_on_panel: false,
            last_empty_click: None,
            compositor_state,
            xdg_shell_state,
            layer_shell_state,
            keyboard_layer: None,
            last_usable_area: None,
            idle_inhibitors: Vec::new(),
            foreign_toplevels,
            workspaces,
            capture: Default::default(),
            image_copy,
            output_power,
            shm_state,
            dmabuf_state,
            dmabuf_global: None,
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            ext_data_control_state,
            wlr_data_control_state,
            activation_state,
            idle_notifier_state,
            syncobj_state: None,
            loop_handle: event_loop.handle(),
            shortcuts_inhibit_state,
            lock: Default::default(),
            session_lock_state,
            seat,
            cursor: Cursor::new(),
            cursor_shape_state,
        })
    }

    /// Topmost surface under `pos` (global logical coordinates) in 2D and that surface's
    /// origin: overlay and top layers, the window, then bottom and background layers.
    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        use smithay::wayland::shell::wlr_layer::Layer;
        let fullscreen = self.fullscreen.is_some() && self.fullscreen == self.desktop_window;
        let upper: &[Layer] = if fullscreen {
            &[Layer::Overlay]
        } else {
            &[Layer::Overlay, Layer::Top]
        };
        if let Some(hit) = self.layer_surface_under(pos, upper) {
            return Some(hit);
        }
        // Windows only take input inside the usable area: a client's invisible resize
        // borders (foot's CSD) reach outside it, over a bottom-layer bar like Waybar.
        let area = if fullscreen {
            self.output_area()
        } else {
            self.usable_area()
        };
        let in_area = area.is_some_and(|area| area.to_f64().contains(pos));
        // In 2D only the shown window and its dialogs are there (the others share their
        // position), front to back.
        let shown = if in_area { self.shown_2d() } else { Vec::new() };
        shown
            .iter()
            .find_map(|w| {
                let location = self.space.element_location(w)?;
                w.surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, (p + location).to_f64()))
            })
            .or_else(|| {
                (!fullscreen)
                    .then(|| self.layer_surface_under(pos, &[Layer::Bottom, Layer::Background]))
                    .flatten()
            })
    }

    /// The topmost surface of the given layers (front to back) under `pos` (global).
    pub fn layer_surface_under(
        &self,
        pos: Point<f64, Logical>,
        layers: &[smithay::wayland::shell::wlr_layer::Layer],
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.space.outputs().next()?;
        let origin = self.space.output_geometry(output)?.loc;
        let map = smithay::desktop::layer_map_for_output(output);
        let local = pos - origin.to_f64();
        layers.iter().find_map(|&layer| {
            let surface = map.layer_under(layer, local)?;
            let geo = map.layer_geometry(surface)?;
            surface
                .surface_under(local - geo.loc.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, p)| (s, (p + geo.loc + origin).to_f64()))
        })
    }

    /// World placement of every mapped panel, as of the last `update_layout()`.
    pub fn panel_geometry(&self) -> Vec<(Window, PanelGeom)> {
        self.layout_cache.clone()
    }

    /// The rostrum (slot index) a window belongs to.
    pub fn rostrum_of(&self, window: &Window) -> usize {
        self.window_rostrum.get(window).copied().unwrap_or(0)
    }

    /// A window's identity (plan §2.2): rostrum number and its index on that rostrum.
    pub fn window_id(&self, window: &Window) -> (usize, usize) {
        let slot = self.rostrum_of(window);
        let index = self
            .panels
            .iter()
            .filter(|w| self.rostrum_of(w) == slot)
            .position(|w| w == window)
            .unwrap_or(0);
        (crate::rostrum::slot_name(slot), index)
    }

    /// The window's popups as quads floating in front of its panel (tree order: parents
    /// before children, so later entries are nearer the camera).
    pub fn popup_geometry(&self, window: &Window, panel: &PanelGeom) -> Vec<PopupGeom> {
        let Some(surface) = window.toplevel().map(|t| t.wl_surface().clone()) else {
            return Vec::new();
        };
        let window_geo = window.geometry();
        PopupManager::popups_for_surface(&surface)
            .enumerate()
            .filter_map(|(i, (popup, location))| {
                // Same placement as smithay's Window rendering.
                let surface_origin = window_geo.loc + location - popup.geometry().loc;
                let bbox = bbox_from_surface_tree(popup.wl_surface(), surface_origin);
                if bbox.size.w <= 0 || bbox.size.h <= 0 {
                    return None;
                }
                let lift = scene::POPUP_LIFT_M + i as f32 * scene::POPUP_STEP_M;
                let loc = (bbox.loc.x as f32, bbox.loc.y as f32);
                let size = (bbox.size.w as f32, bbox.size.h as f32);
                let ppm = panel.ppm();
                Some(PopupGeom {
                    popup,
                    surface_origin,
                    geom: PanelGeom {
                        pose: panel.sub_pose(loc, size, lift),
                        size_m: (size.0 / ppm, size.1 / ppm),
                        size_px: (bbox.size.w, bbox.size.h),
                        origin_px: (bbox.loc.x, bbox.loc.y),
                    },
                })
            })
            .collect()
    }

    /// The 3D view's aspect: the whole output (layers are a HUD over it).
    pub fn aspect(&self) -> f32 {
        self.output_area()
            .map(|r| r.size.w as f32 / r.size.h.max(1) as f32)
            .unwrap_or(16.0 / 9.0)
    }

    /// The panel under the center reticle.
    pub fn aimed_panel(&self, geoms: &[(Window, PanelGeom)]) -> Option<Window> {
        let ray = self.camera.ray_through(glam::Vec2::ZERO, self.aspect());
        let only: Vec<PanelGeom> = geoms.iter().map(|(_, g)| *g).collect();
        scene::raycast(&only, &ray).map(|i| geoms[i].0.clone())
    }

    /// Run a command through the shell, as a client of this compositor. A thread waits
    /// for it, so it doesn't linger as a zombie after it exits.
    pub fn spawn(&self, cmd: &str) {
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg(cmd)
            .env("WAYLAND_DISPLAY", &self.socket_name);
        if let Some(socket) = &self.ipc_socket {
            command.env("WAYR_SOCKET", socket);
        }
        match &self.x_display {
            Some(display) => command.env("DISPLAY", display),
            // Not the host's X server: X11 apps would open there, outside wAyR.
            None => command.env_remove("DISPLAY"),
        };
        let child = command.spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(err) => {
                tracing::error!(cmd, ?err, "failed to spawn client");
                return;
            }
        };
        let pid = child.id();
        tracing::info!(cmd, pid, "spawned client");
        let cmd = cmd.to_string();
        let reaper = std::thread::Builder::new()
            .name(format!("wait-{pid}"))
            .spawn(move || match child.wait() {
                Ok(status) if status.success() => tracing::debug!(cmd, pid, "client exited"),
                Ok(status) => tracing::info!(cmd, pid, %status, "client exited"),
                Err(err) => tracing::warn!(cmd, pid, ?err, "waiting for client failed"),
            });
        if let Err(err) = reaper {
            tracing::warn!(
                ?err,
                pid,
                "no reaper thread; the client may linger as a zombie"
            );
        }
    }

    /// `[startup] exec`, in order.
    pub fn run_startup(&self) {
        for cmd in &self.config.file.startup.exec {
            self.spawn(cmd);
        }
    }

    /// Apply `[input.keyboard]` to the seat's keyboard (on config reload).
    pub fn apply_keyboard_config(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let kb = self.config.file.input.keyboard.clone();
        if let Err(err) = keyboard.set_xkb_config(self, kb.xkb()) {
            tracing::error!(
                ?err,
                ?kb,
                "[input.keyboard]: keymap failed; keeping the previous one"
            );
        }
        keyboard.change_repeat_info(kb.repeat_rate, kb.repeat_delay);
    }

    /// The `terminal` action: `[commands] terminal`, `$TERMINAL`, else foot.
    pub fn spawn_terminal(&self) {
        self.spawn(&self.config.terminal());
    }

    /// The `launcher` action: `[commands] launcher`, `$WAYR_LAUNCHER`, else rofi.
    pub fn spawn_launcher(&self) {
        self.spawn(&self.config.launcher());
    }

    pub fn elapsed_ms(&self) -> u32 {
        self.start_time.elapsed().as_millis() as u32
    }
}

fn init_wayland_listener(
    display: Display<WayrState>,
    event_loop: &mut EventLoop<WayrState>,
) -> anyhow::Result<OsString> {
    let source = ListeningSocketSource::new_auto()?;
    let socket_name = source.socket_name().to_os_string();
    let handle = event_loop.handle();

    handle
        .insert_source(source, |stream, _, state| {
            if let Err(err) = state
                .display_handle
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                tracing::warn!(?err, "failed to insert client");
            }
        })
        .map_err(|e| anyhow::anyhow!("socket source: {e}"))?;

    handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                // SAFETY: the display is never dropped while the event loop holds it.
                unsafe { display.get_mut().dispatch_clients(state)? };
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| anyhow::anyhow!("display source: {e}"))?;

    Ok(socket_name)
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// Set for clients that connected through a security-context listener (Flatpak and
    /// other sandboxes); they don't get privileged protocols.
    pub security_context: Option<smithay::wayland::security_context::SecurityContext>,
}

/// Whether `client` may see privileged globals: data-control, screen and window capture,
/// window lists, input methods, session lock and security-context itself. Sandboxed
/// clients (connected through a security context) and unknown clients may not.
pub fn client_is_trusted(client: &smithay::reexports::wayland_server::Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|data| data.security_context.is_none())
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

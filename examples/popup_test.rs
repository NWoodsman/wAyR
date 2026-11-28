//! Test client: a window that opens a popup and a nested popup by itself (no grab), for
//! checking popup rendering and placement without input. Run inside wAyR:
//!
//!   WAYLAND_DISPLAY=wayland-N cargo run --example popup_test

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_output, delegate_registry, delegate_shm, delegate_xdg_popup,
    delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::{
        client::{
            Connection, QueueHandle,
            globals::registry_queue_init,
            protocol::{wl_output, wl_shm, wl_surface},
        },
        protocols::xdg::shell::client::xdg_positioner::{Anchor, Gravity},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        xdg::{
            XdgPositioner, XdgShell, XdgSurface,
            popup::{Popup, PopupConfigure, PopupHandler},
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};

struct App {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    xdg: XdgShell,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    size: (u32, u32),
    popups: Vec<Popup>,
    exit: bool,
}

fn main() {
    let conn = Connection::connect_to_env().expect("WAYLAND_DISPLAY");
    let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("registry");
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let xdg = XdgShell::bind(&globals, &qh).expect("xdg_wm_base");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let pool = SlotPool::new(4 << 20, &shm).expect("pool");

    let window = xdg.create_window(
        compositor.create_surface(&qh),
        WindowDecorations::RequestServer,
        &qh,
    );
    window.set_title("popup test");
    window.set_app_id("wayr.popup_test");
    window.commit();

    let mut app = App {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        compositor,
        xdg,
        shm,
        pool,
        window,
        size: (800, 500),
        popups: Vec::new(),
        exit: false,
    };
    while !app.exit {
        queue.blocking_dispatch(&mut app).expect("dispatch");
    }
}

impl App {
    /// Solid fill with a 4 px border, ARGB8888.
    fn draw(&mut self, surface: &wl_surface::WlSurface, size: (u32, u32), fill: u32, border: u32) {
        let (w, h) = (size.0 as i32, size.1 as i32);
        let (buffer, canvas) = self
            .pool
            .create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)
            .expect("buffer");
        for (i, px) in canvas.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as i32 % w, i as i32 / w);
            let edge = x < 4 || y < 4 || x >= w - 4 || y >= h - 4;
            px.copy_from_slice(&(if edge { border } else { fill }).to_le_bytes());
        }
        surface.damage_buffer(0, 0, w, h);
        buffer.attach_to(surface).expect("attach");
        surface.commit();
    }

    fn open_popup(&mut self, qh: &QueueHandle<Self>, anchor: (i32, i32), size: (i32, i32)) {
        let positioner = XdgPositioner::new(&self.xdg).expect("positioner");
        positioner.set_size(size.0, size.1);
        positioner.set_anchor_rect(anchor.0, anchor.1, 1, 1);
        positioner.set_anchor(Anchor::TopLeft);
        positioner.set_gravity(Gravity::BottomRight);
        let parent = match self.popups.last() {
            Some(p) => p.xdg_surface().clone(),
            None => self.window.xdg_surface().clone(),
        };
        let popup =
            Popup::new(&parent, &positioner, qh, &self.compositor, &self.xdg).expect("popup");
        self.popups.push(popup);
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        window: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        if let (Some(w), Some(h)) = configure.new_size {
            self.size = (w.get(), h.get());
        }
        let surface = window.wl_surface().clone();
        self.draw(&surface, self.size, 0xff20304a, 0xff6080b0);
        if self.popups.is_empty() {
            self.open_popup(qh, (120, 160), (320, 200));
        }
    }
}

impl PopupHandler for App {
    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        popup: &Popup,
        config: PopupConfigure,
    ) {
        let size = (config.width.max(1) as u32, config.height.max(1) as u32);
        let surface = popup.wl_surface().clone();
        let nested = self.popups.first().map(|p| p.wl_surface()) != Some(&surface);
        let (fill, border) = if nested {
            (0xffe0a030, 0xff704010)
        } else {
            (0xfff0f0f0, 0xff303030)
        };
        self.draw(&surface, size, fill, border);
        if self.popups.len() == 1 {
            // A submenu from the first popup's right side.
            self.open_popup(qh, (300, 60), (220, 140));
        }
    }
    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup) {
        self.popups.retain(|p| p.wl_surface() != popup.wl_surface());
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_xdg_shell!(App);
delegate_xdg_window!(App);
delegate_xdg_popup!(App);
delegate_registry!(App);

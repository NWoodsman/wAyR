//! Test client: a window that opens a dialog (a child toplevel with `set_parent`), for
//! checking dialog placement in 3D and 2D without input. Run inside wAyR:
//!
//!   WAYLAND_DISPLAY=wayland-N cargo run --example dialog_test
//!
//! The dialog closes itself after `DIALOG_SECS` (or never with `--keep`).

use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_output, delegate_registry, delegate_shm, delegate_xdg_shell,
    delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::client::{
        Connection, QueueHandle,
        globals::registry_queue_init,
        protocol::{wl_output, wl_shm, wl_surface},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};

const DIALOG_SECS: u64 = 4;
const DIALOG_SIZE: (u32, u32) = (420, 240);

struct App {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    xdg: XdgShell,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    size: (u32, u32),
    dialog: Option<Window>,
    dialog_opened: Option<Instant>,
    opened_once: bool,
    keep: bool,
    exit: bool,
}

fn main() {
    let keep = std::env::args().any(|a| a == "--keep");
    let conn = Connection::connect_to_env().expect("WAYLAND_DISPLAY");
    let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("registry");
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let xdg = XdgShell::bind(&globals, &qh).expect("xdg_wm_base");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let pool = SlotPool::new(8 << 20, &shm).expect("pool");

    let window = xdg.create_window(
        compositor.create_surface(&qh),
        WindowDecorations::RequestServer,
        &qh,
    );
    window.set_title("dialog test");
    window.set_app_id("wayr.dialog_test");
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
        dialog: None,
        dialog_opened: None,
        opened_once: false,
        keep,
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

    fn open_dialog(&mut self, qh: &QueueHandle<Self>) {
        let dialog = self.xdg.create_window(
            self.compositor.create_surface(qh),
            WindowDecorations::RequestServer,
            qh,
        );
        dialog.set_title("dialog test: dialog");
        dialog.set_app_id("wayr.dialog_test");
        dialog.set_parent(Some(&self.window));
        dialog.set_min_size(Some(DIALOG_SIZE));
        dialog.commit();
        self.dialog = Some(dialog);
        self.dialog_opened = Some(Instant::now());
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        if self.dialog.as_ref() == Some(window) {
            self.dialog = None;
        } else {
            self.exit = true;
        }
    }
    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        window: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let surface = window.wl_surface().clone();
        println!(
            "configure {} new_size={:?} state={:?}",
            if self.dialog.as_ref() == Some(window) {
                "dialog"
            } else {
                "parent"
            },
            configure.new_size,
            configure.state
        );
        if self.dialog.as_ref() == Some(window) {
            let size = match configure.new_size {
                (Some(w), Some(h)) => (w.get(), h.get()),
                _ => DIALOG_SIZE,
            };
            self.draw(&surface, size, 0xfff0f0f0, 0xffd04040);
            return;
        }
        if let (Some(w), Some(h)) = configure.new_size {
            self.size = (w.get(), h.get());
        }
        // Frame callbacks are the clock that closes the dialog.
        surface.frame(qh, surface.clone());
        self.draw(&surface, self.size, 0xff20304a, 0xff6080b0);
        if !self.opened_once {
            self.opened_once = true;
            self.open_dialog(qh);
        }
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
    fn frame(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if !self.keep
            && self
                .dialog_opened
                .is_some_and(|t| t.elapsed() > Duration::from_secs(DIALOG_SECS))
        {
            println!("closing the dialog");
            self.dialog = None;
            self.dialog_opened = None;
            return;
        }
        surface.frame(qh, surface.clone());
        surface.commit();
    }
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
delegate_registry!(App);

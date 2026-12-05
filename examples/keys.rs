//! Headless input injection for testing wAyR: a virtual keyboard with a real US keymap
//! (zwp_virtual_keyboard_v1) and a virtual pointer (zwlr_virtual_pointer_v1, e.g. sway).
//! Unlike wtype, keys arrive at their real evdev positions and the modifiers are real
//! modifier keys; unlike wlrctl, the pointer stays alive for the whole sequence, so the
//! host's seat keeps its pointer capability.
//!
//!   WAYLAND_DISPLAY=<host> cargo run --example keys -- alt+f sleep:1500 click:38,15
//!
//! Steps: `mod+...+key` taps a combo (`mod+key~MS` holds the mods MS after the tap), `key:MS` holds a key for MS milliseconds,
//! `sleep:MS` waits, `move:X,Y` moves the pointer to output pixel X,Y (absolute),
//! `click:X,Y` moves there and left-clicks, `mods+wheel:N` scrolls N wheel notches
//! (negative = up) with the modifiers held, `mods+drag:DX,DY` holds the modifiers and the
//! left button while moving DX,DY (relative, in small steps). Modifiers: shift, ctrl, alt,
//! super.

use std::{io::Write, os::fd::AsFd, time::Instant};

use smithay::input::keyboard::xkb;
use smithay_client_toolkit::reexports::client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_pointer, wl_registry, wl_seat},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

struct App;

fn main() {
    let steps: Vec<String> = std::env::args().skip(1).collect();
    let conn = Connection::connect_to_env().expect("WAYLAND_DISPLAY");
    let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("registry");
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).expect("wl_seat");
    let manager: ZwpVirtualKeyboardManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .expect("virtual keyboard manager");
    let vk = manager.create_virtual_keyboard(&seat, &qh, ());
    // Optional: only needed for pointer steps (sway/wlroots hosts).
    let pointer: Option<ZwlrVirtualPointerV1> = globals
        .bind::<ZwlrVirtualPointerManagerV1, _, _>(&qh, 1..=1, ())
        .ok()
        .map(|m| m.create_virtual_pointer(Some(&seat), &qh, ()));
    let extent = std::env::var("KEYS_EXTENT")
        .ok()
        .and_then(|e| {
            let (w, h) = e.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1280u32, 720u32));

    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap =
        xkb::Keymap::new_from_names(&ctx, "evdev", "pc105", "us", "", None, 0).expect("us keymap");
    let text = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let mut file = tempfile_in_runtime_dir();
    file.write_all(text.as_bytes()).expect("write keymap");
    file.write_all(&[0]).expect("write keymap");
    vk.keymap(1, file.as_fd(), text.len() as u32 + 1); // 1 = xkb_v1
    let mut kb = Keyboard {
        vk,
        state: xkb::State::new(&keymap),
        start: Instant::now(),
    };
    queue.roundtrip(&mut App).expect("roundtrip");
    // The host switches the focused client to the new keymap asynchronously; keys sent
    // before that are lost.
    sleep("200");

    for step in &steps {
        if let Some(ms) = step.strip_prefix("sleep:") {
            sleep(ms);
        } else if let Some(at) = step
            .strip_prefix("move:")
            .or_else(|| step.strip_prefix("click:"))
        {
            let p = pointer
                .as_ref()
                .expect("host has no zwlr_virtual_pointer_manager_v1");
            let (x, y) = at.split_once(',').expect("X,Y");
            let (x, y): (u32, u32) = (x.parse().expect("X"), y.parse().expect("Y"));
            let time = kb.start.elapsed().as_millis() as u32;
            p.motion_absolute(time, x, y, extent.0, extent.1);
            p.frame();
            if step.starts_with("click:") {
                queue.roundtrip(&mut App).expect("roundtrip");
                sleep("100");
                const BTN_LEFT: u32 = 0x110;
                p.button(time, BTN_LEFT, wl_pointer::ButtonState::Pressed);
                p.frame();
                p.button(time + 50, BTN_LEFT, wl_pointer::ButtonState::Released);
                p.frame();
            }
        } else if let Some((combo, delta)) = step.split_once("drag:") {
            let p = pointer
                .as_ref()
                .expect("host has no zwlr_virtual_pointer_manager_v1");
            let (dx, dy) = delta.split_once(',').expect("drag:DX,DY");
            let (dx, dy): (f64, f64) = (dx.parse().expect("DX"), dy.parse().expect("DY"));
            let mods: Vec<u32> = combo
                .split('+')
                .filter(|m| !m.is_empty())
                .map(key_code)
                .collect();
            for &m in &mods {
                kb.key(m, true);
            }
            queue.roundtrip(&mut App).expect("roundtrip");
            const BTN_LEFT: u32 = 0x110;
            let time = kb.start.elapsed().as_millis() as u32;
            p.button(time, BTN_LEFT, wl_pointer::ButtonState::Pressed);
            p.frame();
            queue.roundtrip(&mut App).expect("roundtrip");
            const STEPS: u32 = 30;
            for _ in 0..STEPS {
                sleep("16");
                let time = kb.start.elapsed().as_millis() as u32;
                p.motion(time, dx / STEPS as f64, dy / STEPS as f64);
                p.frame();
                queue.roundtrip(&mut App).expect("roundtrip");
            }
            sleep("100");
            let time = kb.start.elapsed().as_millis() as u32;
            p.button(time, BTN_LEFT, wl_pointer::ButtonState::Released);
            p.frame();
            queue.roundtrip(&mut App).expect("roundtrip");
            for &m in mods.iter().rev() {
                kb.key(m, false);
            }
        } else if let Some((combo, n)) = step.split_once("wheel:") {
            let p = pointer
                .as_ref()
                .expect("host has no zwlr_virtual_pointer_manager_v1");
            let notches: i32 = n.parse().expect("wheel:N");
            let mods: Vec<u32> = combo
                .split('+')
                .filter(|m| !m.is_empty())
                .map(key_code)
                .collect();
            for &m in &mods {
                kb.key(m, true);
            }
            queue.roundtrip(&mut App).expect("roundtrip");
            for _ in 0..notches.abs() {
                let time = kb.start.elapsed().as_millis() as u32;
                let sign = notches.signum();
                p.axis_source(wl_pointer::AxisSource::Wheel);
                p.axis_discrete(
                    time,
                    wl_pointer::Axis::VerticalScroll,
                    15.0 * sign as f64,
                    sign,
                );
                p.frame();
                queue.roundtrip(&mut App).expect("roundtrip");
                sleep("80");
            }
            for &m in mods.iter().rev() {
                kb.key(m, false);
            }
        } else if let Some((name, ms)) = step.split_once(':') {
            let code = key_code(name);
            kb.key(code, true);
            conn.flush().ok();
            sleep(ms);
            kb.key(code, false);
        } else {
            // `combo~MS` keeps the modifiers held MS after the tap (a slow Alt release).
            let (step, hold) = match step.split_once('~') {
                Some((combo, ms)) => (combo, Some(ms)),
                None => (step.as_str(), None),
            };
            let names: Vec<&str> = step.split('+').collect();
            let (key, mods) = names.split_last().expect("empty step");
            let mods: Vec<u32> = mods.iter().map(|m| key_code(m)).collect();
            for &m in &mods {
                kb.key(m, true);
            }
            kb.key(key_code(key), true);
            kb.key(key_code(key), false);
            if let Some(ms) = hold {
                queue.roundtrip(&mut App).expect("roundtrip");
                sleep(ms);
            }
            for &m in mods.iter().rev() {
                kb.key(m, false);
            }
        }
        queue.roundtrip(&mut App).expect("roundtrip");
        sleep("50");
    }
}

struct Keyboard {
    vk: ZwpVirtualKeyboardV1,
    state: xkb::State,
    start: Instant,
}

impl Keyboard {
    /// Send a key and the modifier state that results from it, like a real keyboard.
    fn key(&mut self, code: u32, pressed: bool) {
        let time = self.start.elapsed().as_millis() as u32;
        self.vk.key(time, code, pressed as u32);
        let dir = if pressed {
            xkb::KeyDirection::Down
        } else {
            xkb::KeyDirection::Up
        };
        self.state.update_key((code + 8).into(), dir);
        self.vk.modifiers(
            self.state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            self.state.serialize_mods(xkb::STATE_MODS_LATCHED),
            self.state.serialize_mods(xkb::STATE_MODS_LOCKED),
            self.state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        );
    }
}

/// evdev code for a key name.
fn key_code(name: &str) -> u32 {
    const LETTERS: &str = "qwertyuiop asdfghjkl  zxcvbnm";
    match name {
        "shift" => 42,
        "ctrl" => 29,
        "alt" => 56,
        "super" => 125,
        "esc" | "escape" => 1,
        "backspace" => 14,
        "tab" => 15,
        "enter" => 28,
        "space" => 57,
        "backslash" => 43,
        "up" => 103,
        "left" => 105,
        "right" => 106,
        "down" => 108,
        "0" => 11,
        d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
            (d.as_bytes()[0] - b'1') as u32 + 2
        }
        l if l.len() == 1 && LETTERS.contains(l) => {
            // Rows start at evdev 16 (q), 30 (a), 44 (z).
            let i = LETTERS.find(l).unwrap() as u32;
            match i {
                0..=9 => 16 + i,
                11..=19 => 30 + (i - 11),
                _ => 44 + (i - 22),
            }
        }
        other => panic!("unknown key {other:?}"),
    }
}

fn sleep(ms: &str) {
    let ms: u64 = ms.parse().expect("milliseconds");
    std::thread::sleep(std::time::Duration::from_millis(ms));
}

fn tempfile_in_runtime_dir() -> std::fs::File {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
    let path = std::path::Path::new(&dir).join(format!("wayr-keys-{}", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("keymap file");
    std::fs::remove_file(&path).ok(); // the fd stays valid
    file
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for App {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

macro_rules! ignore_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for App {
            fn event(_: &mut Self, _: &$t, _: <$t as smithay_client_toolkit::reexports::client::Proxy>::Event,
                     _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
ignore_events!(
    wl_seat::WlSeat,
    ZwlrVirtualPointerManagerV1,
    ZwlrVirtualPointerV1,
    ZwpVirtualKeyboardManagerV1,
    ZwpVirtualKeyboardV1
);

#[test]
fn key_names() {
    assert_eq!(key_code("q"), 16);
    assert_eq!(key_code("i"), 23);
    assert_eq!(key_code("f"), 33);
    assert_eq!(key_code("l"), 38);
    assert_eq!(key_code("z"), 44);
    assert_eq!(key_code("1"), 2);
    assert_eq!(key_code("9"), 10);
    assert_eq!(key_code("0"), 11);
}

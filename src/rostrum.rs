//! Rostrums (plan §2.2): ten numbered camera poses. `Ctrl+Shift+N` stores the current pose
//! in slot N, `Ctrl+N` flies there. Slot 1 starts at home; keys 1–9 are slots 1–9 and key 0
//! is slot 10. New windows join the current rostrum and are laid out around its view ray.
//!
//! Bound poses persist in `$XDG_STATE_HOME/wayr/rostrums` (one `slot x y z yaw pitch layout`
//! line each). The compositor owns this file; the user config (M7) only seeds it.

use std::{path::PathBuf, time::Instant};

use glam::Vec3;

use crate::scene::{Camera, layout::LayoutKind};

pub const SLOTS: usize = 10;
/// Seconds for a flight between rostrums.
const FLIGHT_SECS: f32 = 0.6;

/// A stored viewpoint: where the camera stands and where it looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
}

impl Pose {
    pub fn of(camera: &Camera) -> Self {
        Self {
            position: camera.position,
            yaw: camera.yaw,
            pitch: camera.pitch,
        }
    }
}

pub struct Rostrums {
    /// Index 0 = slot 1 … index 9 = slot 10 (key 0).
    slots: [Option<Pose>; SLOTS],
    layouts: [LayoutKind; SLOTS],
    /// The rostrum new windows join: the last one bound or flown to.
    pub current: usize,
    flight: Option<Flight>,
    path: Option<PathBuf>,
}

struct Flight {
    from: Pose,
    to: Pose,
    start: Instant,
}

impl Rostrums {
    pub fn load() -> Self {
        let mut slots = [None; SLOTS];
        let mut layouts = [LayoutKind::default(); SLOTS];
        slots[0] = Some(Pose::of(&Camera::home()));
        let path = state_path();
        if let Some(text) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for (slot, pose, layout) in text.lines().filter_map(parse_line) {
                slots[slot] = Some(pose);
                layouts[slot] = layout;
            }
            tracing::info!(path = ?path, "loaded rostrums");
        }
        Self {
            slots,
            layouts,
            current: 0,
            flight: None,
            path,
        }
    }

    pub fn get(&self, slot: usize) -> Option<Pose> {
        self.slots.get(slot).copied().flatten()
    }

    pub fn layout(&self, slot: usize) -> LayoutKind {
        self.layouts[slot]
    }

    pub fn cycle_layout(&mut self, slot: usize) -> LayoutKind {
        self.layouts[slot] = self.layouts[slot].next();
        self.save();
        self.layouts[slot]
    }

    /// Store `pose` in `slot` and make it current.
    pub fn bind(&mut self, slot: usize, pose: Pose) {
        self.slots[slot] = Some(pose);
        self.current = slot;
        tracing::info!(rostrum = slot_name(slot), ?pose, "rostrum bound");
        self.save();
    }

    /// Start flying from `from` to `slot`; false if the slot is unbound.
    pub fn fly(&mut self, slot: usize, from: Pose) -> bool {
        let Some(to) = self.get(slot) else {
            tracing::info!(rostrum = slot_name(slot), "rostrum not bound");
            return false;
        };
        self.current = slot;
        self.fly_to(from, to);
        tracing::info!(rostrum = slot_name(slot), "flying");
        true
    }

    /// Fly the camera between two poses (rostrum flights, the 2D handoff).
    pub fn fly_to(&mut self, from: Pose, mut to: Pose) {
        // Turn the short way round.
        let tau = std::f32::consts::TAU;
        to.yaw = from.yaw + (to.yaw - from.yaw + std::f32::consts::PI).rem_euclid(tau)
            - std::f32::consts::PI;
        self.flight = Some(Flight {
            from,
            to,
            start: Instant::now(),
        });
    }

    pub fn flying(&self) -> bool {
        self.flight.is_some()
    }

    /// Advance a flight: the camera pose for now, or None if not flying.
    pub fn step(&mut self) -> Option<Pose> {
        let flight = self.flight.as_ref()?;
        let t = (flight.start.elapsed().as_secs_f32() / FLIGHT_SECS).min(1.0);
        let e = t * t * (3.0 - 2.0 * t); // smoothstep
        let (a, b) = (flight.from, flight.to);
        let pose = Pose {
            position: a.position.lerp(b.position, e),
            yaw: a.yaw + (b.yaw - a.yaw) * e,
            pitch: a.pitch + (b.pitch - a.pitch) * e,
        };
        if t >= 1.0 {
            self.flight = None;
        }
        Some(pose)
    }

    pub fn cancel_flight(&mut self) {
        self.flight = None;
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let text: String = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.map(|p| format_line(i, &p, self.layouts[i])))
            .collect();
        let res = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(path, text));
        if let Err(err) = res {
            tracing::warn!(?err, ?path, "failed to save rostrums");
        }
    }
}

/// Slot index for a digit key's evdev code (KEY_1 = 2 … KEY_9 = 10, KEY_0 = 11).
pub fn slot_for_key(code: u32) -> Option<usize> {
    (2..=11).contains(&code).then(|| (code - 2) as usize)
}

/// The user-facing number: slot index 0 is rostrum 1, index 9 is rostrum 10 (key 0).
pub fn slot_name(slot: usize) -> usize {
    slot + 1
}

fn state_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("wayr/rostrums"))
}

fn format_line(slot: usize, p: &Pose, layout: LayoutKind) -> String {
    format!(
        "{} {} {} {} {} {} {}\n",
        slot_name(slot),
        p.position.x,
        p.position.y,
        p.position.z,
        p.yaw,
        p.pitch,
        layout.name()
    )
}

fn parse_line(line: &str) -> Option<(usize, Pose, LayoutKind)> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let (numbers, layout) = match words.len() {
        6 => (&words[..], LayoutKind::default()),
        7 => (&words[..6], LayoutKind::from_name(words[6])?),
        _ => return None,
    };
    let v: Vec<f32> = numbers
        .iter()
        .map(|w| w.parse())
        .collect::<Result<_, _>>()
        .ok()?;
    let [n, x, y, z, yaw, pitch] = v[..] else {
        return None;
    };
    let slot = (n as usize).checked_sub(1).filter(|s| *s < SLOTS)?;
    Some((
        slot,
        Pose {
            position: Vec3::new(x, y, z),
            yaw,
            pitch,
        },
        layout,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digit_keys_map_to_slots() {
        assert_eq!(slot_for_key(2), Some(0)); // 1 -> rostrum 1
        assert_eq!(slot_for_key(10), Some(8)); // 9 -> rostrum 9
        assert_eq!(slot_for_key(11), Some(9)); // 0 -> rostrum 10
        assert_eq!(slot_for_key(12), None);
        assert_eq!(slot_name(9), 10);
    }

    #[test]
    fn state_line_round_trips() {
        let p = Pose {
            position: Vec3::new(1.5, 1.6, -3.25),
            yaw: 0.5,
            pitch: -0.1,
        };
        let line = format_line(9, &p, LayoutKind::Tile);
        assert!(line.starts_with("10 ") && line.trim_end().ends_with(" tile"));
        assert_eq!(parse_line(line.trim()), Some((9, p, LayoutKind::Tile)));
        // M3 files have no layout column.
        assert_eq!(
            parse_line("2 0 0 0 0 0").map(|l| l.2),
            Some(LayoutKind::Free)
        );
        assert_eq!(parse_line("11 0 0 0 0 0"), None);
        assert_eq!(parse_line("garbage"), None);
    }

    #[test]
    fn flight_turns_the_short_way() {
        let mut r = Rostrums {
            slots: [None; SLOTS],
            layouts: [LayoutKind::default(); SLOTS],
            current: 0,
            flight: None,
            path: None,
        };
        let pi = std::f32::consts::PI;
        r.slots[1] = Some(Pose {
            position: Vec3::ZERO,
            yaw: -0.9 * pi,
            pitch: 0.0,
        });
        let from = Pose {
            position: Vec3::ZERO,
            yaw: 0.9 * pi,
            pitch: 0.0,
        };
        assert!(r.fly(1, from));
        let to = r.flight.as_ref().unwrap().to;
        assert!((to.yaw - 1.1 * pi).abs() < 1e-4, "{}", to.yaw);
        assert!(!r.fly(5, from), "unbound");
    }
}

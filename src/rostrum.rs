//! Rostrums (plan §2.2): ten numbered camera poses. `Ctrl+Shift+N` stores the current pose
//! in slot N, `Ctrl+N` flies there. Slot 1 starts at home; keys 1–9 are slots 1–9 and key 0
//! is slot 10. New windows join the current rostrum and are laid out around its view ray.
//!
//! Bound poses belong to the scene: they persist in the scene's file (`scene_store`), as
//! `[[rostrum]]` tables. The user config (M7) only seeds them. Before scene files, they
//! were in `$XDG_STATE_HOME/wayr/rostrums` (`slot x y z yaw pitch layout` lines), which
//! is migrated once (`read_legacy`).

use std::{path::PathBuf, time::Instant};

use glam::Vec3;

use crate::scene::{Camera, layout::LayoutKind};

pub const SLOTS: usize = 10;
/// Seconds for a flight between rostrums.
pub const FLIGHT_SECS: f32 = 0.6;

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
    /// None: the config's default layout.
    layouts: [Option<LayoutKind>; SLOTS],
    /// Tile/row radius (meters) set with `Shift+Alt+wheel`; None: the config's.
    radii: [Option<f32>; SLOTS],
    /// Slots bound or changed at runtime (or loaded from the state file): they override
    /// config seeds and are the only ones saved.
    from_state: [bool; SLOTS],
    default_layout: LayoutKind,
    /// The rostrum new windows join: the last one bound or flown to.
    pub current: usize,
    flight: Option<Flight>,
    /// Bound poses or layouts changed since the scene file was last written.
    pub dirty: bool,
}

/// A bound rostrum, as stored in a scene file.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RostrumEntry {
    /// 1–10.
    pub number: usize,
    pub position: [f32; 3],
    /// Radians.
    pub yaw: f32,
    pub pitch: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// Tile/row radius, meters (default: the config's `[panels] radius_m`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f32>,
}

struct Flight {
    from: Pose,
    to: Pose,
    start: Instant,
}

impl Rostrums {
    /// No bound rostrums yet (the scene's come with `set_entries`); call `apply_config`
    /// for config seeds and defaults.
    pub fn new() -> Self {
        let mut r = Self {
            slots: [None; SLOTS],
            layouts: [None; SLOTS],
            radii: [None; SLOTS],
            from_state: [false; SLOTS],
            default_layout: LayoutKind::default(),
            current: 0,
            flight: None,
            dirty: false,
        };
        r.apply_config(&[], LayoutKind::default());
        r
    }

    /// The rostrums bound at runtime, for the scene file.
    pub fn entries(&self) -> Vec<RostrumEntry> {
        (0..SLOTS)
            .filter(|&i| self.from_state[i])
            .filter_map(|i| {
                let p = self.slots[i]?;
                Some(RostrumEntry {
                    number: slot_name(i),
                    position: p.position.to_array(),
                    yaw: p.yaw,
                    pitch: p.pitch,
                    layout: self.layouts[i].map(|l| l.name().to_string()),
                    radius: self.radii[i],
                })
            })
            .collect()
    }

    /// Replace the bound rostrums with a scene's (then the config seeds fill the rest).
    pub fn set_entries(
        &mut self,
        entries: &[RostrumEntry],
        seeds: &[(usize, Pose, Option<LayoutKind>)],
        default: LayoutKind,
    ) {
        self.from_state = [false; SLOTS];
        self.slots = [None; SLOTS];
        self.layouts = [None; SLOTS];
        self.radii = [None; SLOTS];
        for e in entries {
            let Some(slot) = e.number.checked_sub(1).filter(|s| *s < SLOTS) else {
                continue;
            };
            let ok = e
                .position
                .iter()
                .chain([&e.yaw, &e.pitch])
                .all(|v| v.is_finite());
            if !ok {
                continue;
            }
            self.slots[slot] = Some(Pose {
                position: Vec3::from_array(e.position),
                yaw: e.yaw,
                pitch: e.pitch,
            });
            self.layouts[slot] = e.layout.as_deref().and_then(LayoutKind::from_name);
            self.radii[slot] = e.radius.filter(|r| r.is_finite() && *r > 0.0);
            self.from_state[slot] = true;
        }
        self.apply_config(seeds, default);
        self.current = 0;
    }

    /// The pre-scene-file rostrums (`$XDG_STATE_HOME/wayr/rostrums`), for migration.
    pub fn read_legacy() -> Vec<RostrumEntry> {
        let Some(text) = legacy_path().and_then(|p| std::fs::read_to_string(p).ok()) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(parse_line)
            .map(|(slot, p, layout)| RostrumEntry {
                number: slot_name(slot),
                position: p.position.to_array(),
                yaw: p.yaw,
                pitch: p.pitch,
                layout: layout.map(|l| l.name().to_string()),
                radius: None,
            })
            .collect()
    }

    /// Config seeds fill the slots not bound at runtime; rostrum 1 defaults to home.
    pub fn apply_config(
        &mut self,
        seeds: &[(usize, Pose, Option<LayoutKind>)],
        default: LayoutKind,
    ) {
        self.default_layout = default;
        for slot in (0..SLOTS).filter(|&s| !self.from_state[s]) {
            self.slots[slot] = (slot == 0).then(|| Pose::of(&Camera::home()));
            self.layouts[slot] = None;
            self.radii[slot] = None;
        }
        for &(slot, pose, layout) in seeds {
            if !self.from_state[slot] {
                self.slots[slot] = Some(pose);
                self.layouts[slot] = layout;
            }
        }
    }

    pub fn get(&self, slot: usize) -> Option<Pose> {
        self.slots.get(slot).copied().flatten()
    }

    pub fn layout(&self, slot: usize) -> LayoutKind {
        self.layouts[slot].unwrap_or(self.default_layout)
    }

    /// Set a slot's layout (IPC).
    pub fn set_layout(&mut self, slot: usize, kind: LayoutKind) {
        self.layouts[slot] = Some(kind);
        if self.slots[slot].is_some() {
            self.from_state[slot] = true;
        }
        self.save();
    }

    /// A slot's tile/row radius, if set (else the config's).
    pub fn radius(&self, slot: usize) -> Option<f32> {
        self.radii[slot]
    }

    /// Set a slot's tile/row radius (`Shift+Alt+wheel`).
    pub fn set_radius(&mut self, slot: usize, radius: f32) {
        self.radii[slot] = Some(radius);
        if self.slots[slot].is_some() {
            self.from_state[slot] = true;
        }
        self.save();
    }

    /// Whether a slot has a pose (bound at runtime or seeded by the config).
    pub fn is_bound(&self, slot: usize) -> bool {
        self.slots[slot].is_some()
    }

    pub fn cycle_layout(&mut self, slot: usize) -> LayoutKind {
        let next = self.layout(slot).next();
        self.layouts[slot] = Some(next);
        if self.slots[slot].is_some() {
            self.from_state[slot] = true;
        }
        self.save();
        next
    }

    /// Reset workspace: keep slot 1's pose and layout, unbind the rest (config seeds
    /// fill them again). Every radius goes back to the config's.
    pub fn reset(&mut self, seeds: &[(usize, Pose, Option<LayoutKind>)], default: LayoutKind) {
        let keep = (self.slots[0], self.layouts[0]);
        self.slots = [None; SLOTS];
        self.layouts = [None; SLOTS];
        self.radii = [None; SLOTS];
        self.from_state = [false; SLOTS];
        self.apply_config(seeds, default);
        if let Some(pose) = keep.0 {
            self.slots[0] = Some(pose);
            self.layouts[0] = keep.1;
            self.from_state[0] = true;
        }
        self.current = 0;
        self.save();
    }

    /// Store `pose` in `slot` and make it current.
    pub fn bind(&mut self, slot: usize, pose: Pose) {
        self.slots[slot] = Some(pose);
        self.from_state[slot] = true;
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

    /// Advance a flight lasting `secs` (0: arrive at once): the camera pose for now, or
    /// None if not flying.
    pub fn step(&mut self, secs: f32) -> Option<Pose> {
        let flight = self.flight.as_ref()?;
        let t = if secs > 0.0 {
            (flight.start.elapsed().as_secs_f32() / secs).min(1.0)
        } else {
            1.0
        };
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

    /// Bound poses changed: the scene file gets them on the next save.
    fn save(&mut self) {
        self.dirty = true;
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

/// `$XDG_STATE_HOME/wayr/rostrums`: where rostrums were kept before scene files.
pub fn legacy_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("wayr/rostrums"))
}

#[cfg(test)]
fn format_line(slot: usize, p: &Pose, layout: Option<LayoutKind>) -> String {
    let layout = layout.map(|l| format!(" {}", l.name())).unwrap_or_default();
    format!(
        "{} {} {} {} {} {}{}\n",
        slot_name(slot),
        p.position.x,
        p.position.y,
        p.position.z,
        p.yaw,
        p.pitch,
        layout
    )
}

fn parse_line(line: &str) -> Option<(usize, Pose, Option<LayoutKind>)> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let (numbers, layout) = match words.len() {
        6 => (&words[..], None),
        7 => (&words[..6], Some(LayoutKind::from_name(words[6])?)),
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
        let line = format_line(9, &p, Some(LayoutKind::Tile));
        assert!(line.starts_with("10 ") && line.trim_end().ends_with(" tile"));
        assert_eq!(
            parse_line(line.trim()),
            Some((9, p, Some(LayoutKind::Tile)))
        );
        // No layout column: the config's default layout.
        assert_eq!(parse_line("2 0 0 0 0 0").map(|l| l.2), Some(None));
        assert_eq!(parse_line("11 0 0 0 0 0"), None);
        assert_eq!(parse_line("garbage"), None);
    }

    /// A rostrum's radius is saved with it, comes back from the scene file (bad values
    /// dropped) and goes back to the config's on reset.
    #[test]
    fn radius_is_saved_and_reset() {
        let mut r = Rostrums::new();
        assert_eq!(r.radius(0), None);
        r.set_radius(0, 2.5);
        r.set_radius(3, 4.0); // unbound: kept for its panels, but not saved
        assert_eq!(r.radius(0), Some(2.5));
        let entries = r.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].radius, Some(2.5));

        let mut back = Rostrums::new();
        back.set_entries(&entries, &[], LayoutKind::Free);
        assert_eq!(back.radius(0), Some(2.5));
        let mut bad = entries.clone();
        bad[0].radius = Some(f32::NAN);
        back.set_entries(&bad, &[], LayoutKind::Free);
        assert_eq!(back.radius(0), None);

        r.reset(&[], LayoutKind::Free);
        assert_eq!((r.radius(0), r.radius(3)), (None, None));
    }

    #[test]
    fn runtime_binds_beat_config_seeds() {
        let mut r = Rostrums {
            slots: [None; SLOTS],
            layouts: [None; SLOTS],
            radii: [None; SLOTS],
            from_state: [false; SLOTS],
            default_layout: LayoutKind::default(),
            current: 0,
            flight: None,
            dirty: false,
        };
        let at = |x: f32| Pose {
            position: Vec3::new(x, 1.6, 0.0),
            yaw: 0.0,
            pitch: 0.0,
        };
        r.bind(1, at(1.0));
        r.apply_config(
            &[(1, at(9.0), None), (2, at(2.0), Some(LayoutKind::Tile))],
            LayoutKind::Row,
        );
        assert_eq!(
            r.get(1),
            Some(at(1.0)),
            "bound at runtime: the seed doesn't apply"
        );
        assert_eq!(r.get(2), Some(at(2.0)));
        assert_eq!(r.layout(2), LayoutKind::Tile);
        assert_eq!(r.layout(3), LayoutKind::Row, "config default layout");
        assert!(r.get(0).is_some(), "rostrum 1 is always home");
        // Removing a seed from the config removes the rostrum (but not runtime ones).
        r.apply_config(&[], LayoutKind::Free);
        assert_eq!(r.get(2), None);
        assert_eq!(r.get(1), Some(at(1.0)));
    }

    #[test]
    fn flight_turns_the_short_way() {
        let mut r = Rostrums {
            slots: [None; SLOTS],
            layouts: [None; SLOTS],
            radii: [None; SLOTS],
            from_state: [false; SLOTS],
            default_layout: LayoutKind::default(),
            current: 0,
            flight: None,
            dirty: false,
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

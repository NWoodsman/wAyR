//! Saved panels: each open window's rostrum, size and placement, remembered by app id
//! (and the title it opened with) so after a restart the app goes back where it was.
//! Closing a window forgets its entry, so a new window never takes an old one's place.
//! `Ctrl+Shift+R` (reset workspace) forgets them all.
//!
//! Saved panels belong to the scene (positions only make sense in it): they persist in
//! the scene's file (`scene_store`) as `[[panel]]` tables. Before scene files they were
//! in `$XDG_STATE_HOME/wayr/panels`, one tab-separated line per window:
//! `app_id  title  rostrum  width_factor height_factor  placement`, where placement is
//! `free x y z qx qy qz qw`, `tile yaw pitch` or `-`; that file is migrated once. A scene
//! file's entry keeps the free pose, the tile and the row rank, so each layout finds its
//! own.

// Window hashes by pointer identity, so its interior mutability is harmless as a key.
#![allow(clippy::mutable_key_type)]

use std::{
    collections::HashSet,
    path::PathBuf,
    time::{Duration, Instant},
};

use glam::{Quat, Vec3};
use smithay::desktop::Window;

use crate::{
    layout::Placement,
    rostrum::{self, SLOTS},
    scene::{Pose, layout::Tile},
    state::WayrState,
};

/// Entries kept, live windows included; the least recently used closed ones go first.
const MAX_ENTRIES: usize = 100;
/// At most one write per this long (a drag changes the placement every frame).
const WRITE_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy)]
pub struct Record {
    /// Slot index.
    pub rostrum: usize,
    /// Size factor of the usable area (see `panel_size`).
    pub factor: (f32, f32),
    pub placement: Placement,
}

impl PartialEq for Record {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (self.placement, other.placement);
        let same_free = match (a.free, b.free) {
            (None, None) => true,
            (Some(a), Some(b)) => a.position == b.position && a.rotation == b.rotation,
            _ => false,
        };
        let same_tile = match (a.tile, b.tile) {
            (None, None) => true,
            (Some(a), Some(b)) => (a.yaw, a.pitch) == (b.yaw, b.pitch),
            _ => false,
        };
        self.rostrum == other.rostrum
            && self.factor == other.factor
            && same_free
            && same_tile
            && a.row == b.row
    }
}

#[derive(Debug, Clone)]
struct Entry {
    id: u64,
    app_id: String,
    title: String,
    record: Record,
    /// Last claimed or changed (for trimming).
    used: u64,
}

#[derive(Default)]
pub struct PanelStore {
    entries: Vec<Entry>,
    next_id: u64,
    clock: u64,
    dirty: bool,
    last_write: Option<Instant>,
}

/// A saved panel, as stored in a scene file.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PanelEntry {
    pub app_id: String,
    pub title: String,
    /// 1–10.
    pub rostrum: usize,
    /// Size factor of the usable area (width, height).
    pub size: [f32; 2],
    /// Free placement: center x y z, rotation quaternion x y z w.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free: Option<[f32; 7]>,
    /// Tile placement: yaw, pitch (radians).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile: Option<[f32; 2]>,
    /// Row placement: rank in the rostrum's row (lowest first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<u32>,
}

impl PanelEntry {
    fn new(app_id: &str, title: &str, r: &Record) -> Self {
        Self {
            app_id: app_id.to_string(),
            title: title.to_string(),
            rostrum: rostrum::slot_name(r.rostrum),
            size: [r.factor.0, r.factor.1],
            free: r.placement.free.map(|p| {
                let (v, q) = (p.position, p.rotation);
                [v.x, v.y, v.z, q.x, q.y, q.z, q.w]
            }),
            tile: r.placement.tile.map(|t| [t.yaw, t.pitch]),
            row: r.placement.row,
        }
    }

    /// The record, or None if the entry is malformed.
    fn record(&self) -> Option<Record> {
        let slot = self.rostrum.checked_sub(1).filter(|s| *s < SLOTS)?;
        let ok = |f: f32| f.is_finite() && f > 0.0;
        if self.app_id.is_empty() || !ok(self.size[0]) || !ok(self.size[1]) {
            return None;
        }
        let free = match self.free {
            Some([x, y, z, qx, qy, qz, qw]) => {
                let q = Quat::from_xyzw(qx, qy, qz, qw);
                let position = Vec3::new(x, y, z);
                if !q.is_finite() || q.length() < 1e-3 || !position.is_finite() {
                    return None;
                }
                Some(Pose {
                    position,
                    rotation: q.normalize(),
                })
            }
            None => None,
        };
        let tile = match self.tile {
            Some([yaw, pitch]) if yaw.is_finite() && pitch.is_finite() => Some(Tile {
                yaw,
                pitch,
                size_m: (0.0, 0.0), // set from the window when laid out
            }),
            Some(_) => return None,
            None => None,
        };
        Some(Record {
            rostrum: slot,
            factor: (self.size[0], self.size[1]),
            placement: Placement {
                free,
                tile,
                row: self.row,
            },
        })
    }
}

impl PanelStore {
    /// A store holding a scene file's panels.
    pub fn from_entries(entries: &[PanelEntry]) -> Self {
        let mut s = Self::default();
        for e in entries {
            if let Some(record) = e.record() {
                s.push(e.app_id.clone(), e.title.clone(), record);
            }
        }
        s
    }

    /// The saved panels, for the scene file.
    pub fn entries(&self) -> Vec<PanelEntry> {
        self.entries
            .iter()
            .map(|e| PanelEntry::new(&e.app_id, &e.title, &e.record))
            .collect()
    }

    /// The pre-scene-file panels (`$XDG_STATE_HOME/wayr/panels`), for migration.
    pub fn read_legacy() -> Vec<PanelEntry> {
        let Some(text) = legacy_path().and_then(|p| std::fs::read_to_string(p).ok()) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(parse_line)
            .map(|(app_id, title, record)| PanelEntry::new(&app_id, &title, &record))
            .collect()
    }

    fn push(&mut self, app_id: String, title: String, record: Record) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.clock += 1;
        self.entries.push(Entry {
            id,
            app_id,
            title,
            record,
            used: self.clock,
        });
        id
    }

    /// Take an entry for a window that just opened: the first one with its app id not
    /// held by a live window, preferring one whose title matches.
    pub fn claim(
        &mut self,
        app_id: &str,
        title: &str,
        held: &HashSet<u64>,
    ) -> Option<(u64, Record)> {
        let free = |e: &Entry| e.app_id == app_id && !held.contains(&e.id);
        let index = self
            .entries
            .iter()
            .position(|e| free(e) && e.title == title)
            .or_else(|| self.entries.iter().position(free))?;
        self.clock += 1;
        let e = &mut self.entries[index];
        e.used = self.clock;
        Some((e.id, e.record))
    }

    /// A new entry for a window nothing was saved for. `live`: the other live windows'
    /// entries (never trimmed).
    pub fn add(&mut self, app_id: &str, title: &str, record: Record, live: &HashSet<u64>) -> u64 {
        self.dirty = true;
        let id = self.push(app_id.into(), clean(title), record);
        let mut live = live.clone();
        live.insert(id);
        self.trim(&live);
        id
    }

    /// Record a live window's current state.
    pub fn update(&mut self, id: u64, record: Record) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id)
            && e.record != record
        {
            self.clock += 1;
            e.record = record;
            e.used = self.clock;
            self.dirty = true;
        }
    }

    /// Forget a closed window's entry: a window opened later starts afresh rather than
    /// taking its place.
    pub fn remove(&mut self, id: u64) {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        self.dirty |= self.entries.len() != before;
    }

    /// Forget every entry except the live windows' (`keep`).
    pub fn reset(&mut self, keep: &HashSet<u64>) {
        self.entries.retain(|e| keep.contains(&e.id));
        self.dirty = true;
    }

    /// Drop the least recently used entries beyond the cap, never a live window's.
    fn trim(&mut self, live: &HashSet<u64>) {
        while self.entries.len() > MAX_ENTRIES {
            let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| !live.contains(&e.id))
                .min_by_key(|(_, e)| e.used)
                .map(|(i, _)| i)
            else {
                break;
            };
            self.entries.remove(oldest);
        }
    }

    /// Whether the panels changed and are due to be written (at most once per
    /// `WRITE_INTERVAL` unless `force`); a true answer counts as written.
    pub fn due(&mut self, force: bool) -> bool {
        if !self.dirty
            || (!force
                && self
                    .last_write
                    .is_some_and(|t| t.elapsed() < WRITE_INTERVAL))
        {
            return false;
        }
        self.dirty = false;
        self.last_write = Some(Instant::now());
        true
    }
}

impl WayrState {
    /// A window's first show (its app id and title are set): restore its saved state,
    /// or start remembering it. A `[[rule]]` rostrum (`ruled`) wins over the saved one;
    /// the saved placement then no longer applies.
    pub fn restore_panel(
        &mut self,
        window: &Window,
        app_id: &str,
        title: &str,
        ruled: Option<usize>,
    ) {
        if app_id.is_empty() {
            return;
        }
        let held: HashSet<u64> = self.panel_entries.values().copied().collect();
        let id = match self.panel_store.claim(app_id, title, &held) {
            Some((id, saved)) => {
                let slot = ruled.unwrap_or(saved.rostrum);
                if self.rostrums.get(slot).is_some() {
                    self.window_rostrum.insert(window.clone(), slot);
                    if slot == saved.rostrum {
                        self.placements.insert(window.clone(), saved.placement);
                    }
                }
                if saved.factor != (1.0, 1.0) {
                    self.panel_factors.insert(window.clone(), saved.factor);
                    self.apply_window_size(window);
                }
                tracing::info!(app_id, id = ?self.window_id(window), "restored saved panel");
                id
            }
            None => {
                let record = self.panel_record(window);
                self.panel_store.add(app_id, title, record, &held)
            }
        };
        self.panel_entries.insert(window.clone(), id);
    }

    fn panel_record(&self, window: &Window) -> Record {
        Record {
            rostrum: self.rostrum_of(window),
            factor: self.panel_factor(window),
            placement: self.placements.get(window).copied().unwrap_or_default(),
        }
    }

    /// Once per loop iteration: record the live windows' state and write if due.
    pub fn sync_panel_store(&mut self) {
        let closed: Vec<u64> = self
            .panel_entries
            .iter()
            .filter(|(w, _)| !self.panels.contains(w))
            .map(|(_, &id)| id)
            .collect();
        for id in closed {
            self.panel_store.remove(id);
        }
        self.panel_entries.retain(|w, _| self.panels.contains(w));
        let records: Vec<(u64, Record)> = self
            .panel_entries
            .iter()
            .map(|(w, &id)| (id, self.panel_record(w)))
            .collect();
        for (id, record) in records {
            self.panel_store.update(id, record);
        }
        self.save_scene(false);
    }

    /// `Ctrl+Shift+R`: rostrum 1 keeps its pose, the others are unbound (config seeds
    /// come back); every window moves to rostrum 1 at its default size and a fresh
    /// position around the rostrum (free: spread as a row; tile: from its view); saved
    /// panels are forgotten. Flies to rostrum 1.
    pub fn reset_workspace(&mut self) {
        tracing::info!(panels = self.panels.len(), "reset workspace");
        if self.view == crate::scene::ViewMode::Desktop2D {
            self.exit_2d();
        }
        self.end_drag();
        self.rostrums
            .reset(&self.config.seeds, self.config.default_layout);
        for window in self.panels.clone() {
            self.window_rostrum.insert(window.clone(), 0);
            self.placements.remove(&window);
            if self.panel_factors.remove(&window).is_some() {
                self.apply_window_size(&window);
            }
            self.replace.insert(window);
        }
        let keep: HashSet<u64> = self.panel_entries.values().copied().collect();
        self.panel_store.reset(&keep);
        let from = rostrum::Pose::of(&self.camera);
        if self.rostrums.fly(0, from) {
            self.held_keys.clear();
        }
        self.scene_dirty = true;
    }
}

/// `$XDG_STATE_HOME/wayr/panels`: where panels were kept before scene files.
pub fn legacy_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("wayr/panels"))
}

/// Tabs and newlines would break the line format.
fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

#[cfg(test)]
fn format_line(app_id: &str, title: &str, r: &Record) -> String {
    let placement = match (r.placement.free, r.placement.tile) {
        (Some(p), _) => {
            let (v, q) = (p.position, p.rotation);
            format!(
                "free {} {} {} {} {} {} {}",
                v.x, v.y, v.z, q.x, q.y, q.z, q.w
            )
        }
        (None, Some(t)) => format!("tile {} {}", t.yaw, t.pitch),
        (None, None) => "-".into(),
    };
    format!(
        "{}\t{}\t{}\t{} {}\t{}\n",
        clean(app_id),
        clean(title),
        rostrum::slot_name(r.rostrum),
        r.factor.0,
        r.factor.1,
        placement
    )
}

fn parse_line(line: &str) -> Option<(String, String, Record)> {
    let fields: Vec<&str> = line.split('\t').collect();
    let [app_id, title, rostrum, factor, placement] = fields[..] else {
        return None;
    };
    let n: usize = rostrum.parse().ok()?;
    if !(1..=SLOTS).contains(&n) || app_id.is_empty() {
        return None;
    }
    let nums =
        |s: &str| -> Option<Vec<f32>> { s.split_whitespace().map(|w| w.parse().ok()).collect() };
    let [fw, fh] = nums(factor)?[..] else {
        return None;
    };
    let words: Vec<&str> = placement.split_whitespace().collect();
    let placement = match words.first().copied() {
        Some("-") => Placement::default(),
        Some("free") => {
            let [x, y, z, qx, qy, qz, qw] = nums(&words[1..].join(" "))?[..] else {
                return None;
            };
            let q = Quat::from_xyzw(qx, qy, qz, qw);
            if !q.is_finite() || q.length() < 1e-3 {
                return None;
            }
            let rotation = q.normalize();
            Placement {
                free: Some(Pose {
                    position: Vec3::new(x, y, z),
                    rotation,
                }),
                tile: None,
                row: None,
            }
        }
        Some("tile") => {
            let [yaw, pitch] = nums(&words[1..].join(" "))?[..] else {
                return None;
            };
            Placement {
                free: None,
                tile: Some(Tile {
                    yaw,
                    pitch,
                    size_m: (0.0, 0.0), // set from the window when laid out
                }),
                row: None,
            }
        }
        _ => return None,
    };
    let ok = |f: f32| f.is_finite() && f > 0.0;
    if !ok(fw) || !ok(fh) {
        return None;
    }
    Some((
        app_id.to_string(),
        title.to_string(),
        Record {
            rostrum: n - 1,
            factor: (fw, fh),
            placement,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn free(x: f32) -> Record {
        Record {
            rostrum: 1,
            factor: (0.8, 1.0),
            placement: Placement {
                free: Some(Pose {
                    position: Vec3::new(x, 1.6, -2.0),
                    rotation: Quat::from_rotation_y(0.5),
                }),
                tile: None,
                row: None,
            },
        }
    }

    #[test]
    fn line_round_trip() {
        let line = format_line("foot", "a\tb", &free(1.0));
        let (app, title, r) = parse_line(line.trim_end()).unwrap();
        assert_eq!((app.as_str(), title.as_str()), ("foot", "a b"));
        assert_eq!(r.rostrum, 1);
        assert_eq!(r.factor, (0.8, 1.0));
        let Some(p) = r.placement.free else {
            panic!("free")
        };
        assert!(p.position.abs_diff_eq(Vec3::new(1.0, 1.6, -2.0), 1e-5));
        let tile = Record {
            rostrum: 9,
            factor: (1.0, 1.0),
            placement: Placement {
                free: None,
                tile: Some(Tile {
                    yaw: 0.3,
                    pitch: -0.1,
                    size_m: (1.0, 1.0),
                }),
                row: None,
            },
        };
        let (_, _, r) = parse_line(format_line("x", "", &tile).trim_end()).unwrap();
        assert!(r.placement.free.is_none());
        assert!(matches!(r.placement.tile, Some(t) if t.yaw == 0.3 && t.pitch == -0.1));
        assert_eq!(r.rostrum, 9);
        assert!(parse_line("foot\tt\t11\t1 1\t-").is_none());
        assert!(parse_line("garbage").is_none());
    }

    /// A panel's free pose, tile and row rank are all kept, so each layout finds its
    /// own spot.
    #[test]
    fn entry_keeps_every_layout() {
        let mut r = free(1.0);
        r.placement.tile = Some(Tile {
            yaw: 0.3,
            pitch: -0.1,
            size_m: (1.0, 1.0),
        });
        r.placement.row = Some(4);
        let entry = PanelEntry::new("foot", "t", &r);
        assert!(entry.free.is_some() && entry.tile.is_some() && entry.row == Some(4));
        let back = entry.record().unwrap();
        assert_eq!(back, r);
        let mut no_tile = r;
        no_tile.placement.tile = None;
        assert_ne!(back, no_tile);
        let mut other_rank = r;
        other_rank.placement.row = Some(5);
        assert_ne!(back, other_rank);
    }

    #[test]
    fn claim_prefers_title_and_skips_held() {
        let mut s = PanelStore::default();
        let none = HashSet::new();
        let a = s.add("foot", "one", free(1.0), &none);
        let b = s.add("foot", "two", free(2.0), &none);
        assert_eq!(s.claim("foot", "two", &none).map(|c| c.0), Some(b));
        assert_eq!(s.claim("foot", "other", &none).map(|c| c.0), Some(a));
        assert_eq!(
            s.claim("foot", "one", &HashSet::from([a])).map(|c| c.0),
            Some(b)
        );
        assert!(s.claim("foot", "x", &HashSet::from([a, b])).is_none());
        assert!(s.claim("gimp", "x", &none).is_none());
        s.reset(&HashSet::from([b]));
        assert!(s.claim("foot", "one", &HashSet::from([b])).is_none());
    }

    #[test]
    fn removed_entry_is_not_claimed() {
        let mut s = PanelStore::default();
        let held = HashSet::new();
        let a = s.add("foot", "t", free(1.0), &held);
        s.due(true);
        s.remove(a);
        assert!(s.due(true), "removal is written");
        assert!(s.entries().is_empty());
        assert!(s.claim("foot", "t", &held).is_none());
    }

    #[test]
    fn trim_keeps_live_and_recent() {
        let mut s = PanelStore::default();
        let none = HashSet::new();
        let first = s.add("app", "0", free(0.0), &none);
        let second = s.add("app", "1", free(0.0), &none);
        let live = HashSet::from([first]);
        for i in 2..MAX_ENTRIES + 5 {
            s.add("app", &i.to_string(), free(0.0), &live);
        }
        assert_eq!(s.entries.len(), MAX_ENTRIES);
        assert!(s.entries.iter().any(|e| e.id == first), "live entry kept");
        assert!(
            s.entries.iter().all(|e| e.id != second),
            "oldest closed entry dropped"
        );
    }
}

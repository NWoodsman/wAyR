//! Applies each rostrum's layout to its windows every tick (see `scene::layout` for the
//! geometry). Free and tile windows keep a stored placement; row windows are recomputed.
//! Any change of a window's target pose (new window, close, layout switch, rebind) tweens
//! the panel from where it is shown now.

// Window hashes by pointer identity, so its interior mutability is harmless as a key.
#![allow(clippy::mutable_key_type)]

use std::{collections::HashMap, time::Instant};

use glam::{Vec2, Vec3};
use smithay::desktop::Window;

use crate::{
    rostrum::{self, SLOTS},
    scene::{
        self, Camera, PanelGeom, Pose, Ray,
        layout::{self as geo, LayoutKind, Tile},
    },
    state::WayrState,
};

const TWEEN_SECS: f32 = 0.35;

/// Where a window lives in a free or tile layout.
#[derive(Debug, Clone, Copy)]
pub enum Placement {
    /// World pose, fixed in space.
    Free(Pose),
    /// On the rostrum sphere, relative to the rostrum (moves when it is rebound).
    Tile(Tile),
}

#[derive(Debug, Clone, Copy)]
pub struct Tween {
    from: Pose,
    start: Instant,
}

impl WayrState {
    /// Recompute every panel's pose; stores the result for `panel_geometry()`.
    pub fn update_layout(&mut self) {
        let Some(output) = self.usable_area() else {
            self.layout_cache.clear();
            return;
        };
        let ppm = output.size.h.max(1) as f32 / scene::PANEL_HEIGHT_M;
        // Where each panel is shown right now: the start of any new tween.
        let shown: HashMap<Window, Pose> = self
            .layout_cache
            .iter()
            .map(|(w, g)| (w.clone(), g.pose))
            .collect();
        let ray = self.camera.ray_through(Vec2::ZERO, self.aspect());
        let look = self.camera.rotation();
        let now = Instant::now();

        let mut out: Vec<(Window, PanelGeom)> = Vec::with_capacity(self.panels.len());
        for slot in 0..SLOTS {
            let windows: Vec<(
                Window,
                smithay::utils::Rectangle<i32, smithay::utils::Logical>,
            )> = self
                .panels
                .iter()
                .filter(|w| self.rostrum_of(w) == slot)
                .map(|w| (w.clone(), w.bbox()))
                .filter(|(_, b)| b.size.w > 0 && b.size.h > 0)
                .collect();
            if windows.is_empty() {
                continue;
            }
            let anchor = self
                .rostrums
                .get(slot)
                .unwrap_or_else(|| rostrum::Pose::of(&Camera::home()));
            let kind = self.rostrums.layout(slot);
            let sizes: Vec<(f32, f32)> = windows
                .iter()
                .map(|(_, b)| (b.size.w as f32 / ppm, b.size.h as f32 / ppm))
                .collect();

            let targets: Vec<Pose> = match kind {
                LayoutKind::Row => {
                    for (w, _) in &windows {
                        self.placements.remove(w);
                    }
                    geo::row_layout(&sizes, anchor.position, anchor.yaw)
                }
                LayoutKind::Tile => self.tile_targets(&windows, &sizes, &shown, &ray, anchor),
                LayoutKind::Free => Vec::new(), // placed one by one below
            };

            for (i, ((window, bbox), size_m)) in windows.into_iter().zip(sizes).enumerate() {
                let target = match kind {
                    LayoutKind::Free => match self.placements.get(&window) {
                        Some(Placement::Free(p)) => *p,
                        _ => {
                            // A layout switch freezes it where it is; a new window goes
                            // where the center ray points.
                            let placed: Vec<PanelGeom> = out.iter().map(|(_, g)| *g).collect();
                            let p = shown
                                .get(&window)
                                .copied()
                                .unwrap_or_else(|| geo::free_pose(&ray, look, &placed));
                            self.placements.insert(window.clone(), Placement::Free(p));
                            p
                        }
                    },
                    _ => targets[i],
                };
                let pose = self.animate(&window, target, shown.get(&window), now);
                out.push((
                    window,
                    PanelGeom {
                        pose,
                        size_m,
                        size_px: (bbox.size.w, bbox.size.h),
                        origin_px: (bbox.loc.x, bbox.loc.y),
                    },
                ));
            }
        }

        let alive: Vec<Window> = out.iter().map(|(w, _)| w.clone()).collect();
        self.placements.retain(|w, _| self.panels.contains(w));
        self.targets.retain(|w, _| alive.contains(w));
        self.tweens.retain(|w, _| alive.contains(w));
        if !self.tweens.is_empty() {
            self.scene_dirty = true;
        }
        self.layout_cache = out;
    }

    /// Tile targets for one rostrum; windows without a tile attach next to the placed ones.
    fn tile_targets(
        &mut self,
        windows: &[(
            Window,
            smithay::utils::Rectangle<i32, smithay::utils::Logical>,
        )],
        sizes: &[(f32, f32)],
        shown: &HashMap<Window, Pose>,
        ray: &Ray,
        anchor: rostrum::Pose,
    ) -> Vec<Pose> {
        let mut tiles: Vec<Tile> = windows
            .iter()
            .filter_map(|(w, _)| match self.placements.get(w) {
                Some(Placement::Tile(t)) => Some(*t),
                _ => None,
            })
            .collect();
        windows
            .iter()
            .zip(sizes)
            .map(|((w, _), &size_m)| {
                let tile = match self.placements.get(w) {
                    Some(Placement::Tile(t)) => Tile { size_m, ..*t },
                    _ => {
                        // Switching in: snap from where it is. New: follow the ray.
                        let dir = shown
                            .get(w)
                            .map(|p| (p.position - anchor.position).normalize_or(Vec3::NEG_Z))
                            .unwrap_or_else(|| ray_on_sphere(ray, anchor.position));
                        let t = geo::attach_tile(&tiles, geo::angles_of(dir, anchor.yaw), size_m);
                        tiles.push(t);
                        t
                    }
                };
                self.placements.insert(w.clone(), Placement::Tile(tile));
                geo::tile_pose(anchor.position, anchor.yaw, &tile)
            })
            .collect()
    }

    /// The pose to show this frame: the target, or a tween toward it.
    fn animate(
        &mut self,
        window: &Window,
        target: Pose,
        shown: Option<&Pose>,
        now: Instant,
    ) -> Pose {
        let changed = self
            .targets
            .insert(window.clone(), target)
            .is_some_and(|old| !geo::same_pose(&old, &target));
        if changed && let Some(from) = shown {
            self.tweens.insert(
                window.clone(),
                Tween {
                    from: *from,
                    start: now,
                },
            );
        }
        let Some(tween) = self.tweens.get(window) else {
            return target;
        };
        let t = (now - tween.start).as_secs_f32() / TWEEN_SECS;
        if t >= 1.0 {
            self.tweens.remove(window);
            return target;
        }
        geo::lerp_pose(&tween.from, &target, t)
    }

    /// Ctrl+L: next layout for the current rostrum.
    pub fn cycle_layout(&mut self) {
        let slot = self.rostrums.current;
        let kind = self.rostrums.cycle_layout(slot);
        tracing::info!(
            rostrum = rostrum::slot_name(slot),
            layout = kind.name(),
            "layout"
        );
        self.scene_dirty = true;
    }
}

/// Direction from `center` to where `ray` crosses the tile sphere (the camera may have
/// walked off the rostrum point); the ray's own direction if it misses.
fn ray_on_sphere(ray: &Ray, center: Vec3) -> Vec3 {
    let oc = ray.origin - center;
    let b = oc.dot(ray.dir);
    let c = oc.length_squared() - geo::TILE_RADIUS_M * geo::TILE_RADIUS_M;
    let disc = b * b - c;
    if disc < 0.0 {
        return ray.dir;
    }
    let t = -b + disc.sqrt();
    if t <= 0.0 {
        return ray.dir;
    }
    (ray.origin + ray.dir * t - center).normalize_or(ray.dir)
}

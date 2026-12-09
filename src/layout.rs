//! Applies each rostrum's layout to its windows every tick (see `scene::layout` for the
//! geometry). Each window keeps a placement per layout: a free pose, a tile, and a rank
//! in the row (the row itself is recomputed from the ranks). The others are kept while
//! one layout shows it, so switching its rostrum back flies it to where it was.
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
        Camera, PanelGeom, Pose, Ray,
        layout::{self as geo, LayoutKind, Tile},
    },
    state::WayrState,
};

const TWEEN_SECS: f32 = 0.35;
/// Push/pull: distance factor per wheel notch, and the allowed range (meters).
const PUSH_FACTOR: f32 = 1.1;
const PUSH_MIN_M: f32 = 0.3;
const PUSH_MAX_M: f32 = 50.0;

/// Where a window lives in each layout. Each layout sets only its own field, so the
/// others survive a layout switch and are used again on the way back.
#[derive(Debug, Clone, Copy, Default)]
pub struct Placement {
    /// Free: world pose, fixed in space.
    pub free: Option<Pose>,
    /// Tile: on the rostrum sphere, relative to the rostrum (moves when it is rebound).
    pub tile: Option<Tile>,
    /// Row: rank in the rostrum's row (lowest first); ties keep the opening order.
    pub row: Option<u32>,
}

/// A free or row panel being carried with `Ctrl+left drag` (Navigate). A free panel
/// stays where it is let go; a row panel takes the row slot nearest where it is held
/// (the others make room) and settles there when let go.
#[derive(Debug, Clone)]
pub struct Drag {
    window: Window,
    /// The rostrum's layout when grabbed; a layout switch ends the drag.
    layout: LayoutKind,
    /// Distance from the camera to the grabbed point, along the center ray.
    distance: f32,
    /// The grabbed point in panel-local meters from its center (+x right, +y up).
    grab: Vec2,
}

#[derive(Debug, Clone, Copy)]
pub struct Tween {
    from: Pose,
    start: Instant,
}

/// A panel growing or shrinking (meters) after its window changed size, e.g. resized to
/// the screen before 2D: the new buffer is drawn into a rectangle that eases from the
/// old size, instead of the panel snapping.
#[derive(Debug, Clone, Copy)]
pub struct SizeTween {
    from: (f32, f32),
    start: Instant,
    /// Duration: a reflow's, or the camera flight's when it happens during one (the 2D
    /// fly-in and back), so the panel's size and the camera move in step and the panel
    /// only grows (or shrinks) on screen instead of first going the other way.
    secs: f32,
}

impl WayrState {
    /// Pixels per meter on every panel (the usable area's height spans `height_m`).
    pub fn panel_ppm(&self) -> Option<f32> {
        let output = self.usable_area()?;
        Some(output.size.h.max(1) as f32 / self.config.file.panels.height_m.max(0.05))
    }
}

impl WayrState {
    /// `Shift+Alt+wheel`, `notches` steps outward (negative: inward). Free layout: move
    /// the panel along the line from the camera through it, keeping its orientation.
    /// Tile and row: grow or shrink the rostrum's sphere, so all its panels move along
    /// the lines from the rostrum point, keeping their angles, size and facing. Tiles
    /// can't be pulled in past where two of them would start to overlap.
    pub fn push_panel(&mut self, window: &Window, notches: i32) {
        let slot = self.rostrum_of(window);
        let kind = self.rostrums.layout(slot);
        if kind != LayoutKind::Free {
            let from = self.rostrum_spacing(slot).radius;
            let mut to = (from * PUSH_FACTOR.powi(notches)).clamp(PUSH_MIN_M, PUSH_MAX_M);
            if kind == LayoutKind::Tile && to < from {
                // Tiles keep their angles: stop before they start to overlap.
                let tiles: Vec<Tile> = self
                    .panels
                    .iter()
                    .filter(|w| self.rostrum_of(w) == slot && self.parent_window(w).is_none())
                    .filter_map(|w| self.placements.get(w).and_then(|p| p.tile))
                    .collect();
                to = to.max(geo::min_tile_radius(&tiles, from));
            }
            tracing::debug!(
                rostrum = rostrum::slot_name(slot),
                from,
                to,
                "rostrum radius"
            );
            self.rostrums.set_radius(slot, to);
            self.scene_dirty = true;
            return;
        }
        let Some(pose) = self.placements.get(window).and_then(|p| p.free) else {
            return;
        };
        let offset = pose.position - self.camera.position;
        let distance = offset.length();
        if distance < 1e-3 {
            return;
        }
        let to = (distance * PUSH_FACTOR.powi(notches)).clamp(PUSH_MIN_M, PUSH_MAX_M);
        let position = self.camera.position + offset * (to / distance);
        tracing::debug!(id = ?self.window_id(window), from = distance, to, "panel push");
        self.set_free(window, Pose { position, ..pose });
        self.scene_dirty = true;
    }

    /// `Ctrl+left press` in Navigate: grab the free or row panel under the reticle. It then
    /// follows the view (see `drag_pose`) until `end_drag`. Returns false if there's
    /// nothing to grab, so the click acts as a plain click.
    pub fn start_drag(&mut self) -> bool {
        let ray = self.camera.ray_through(Vec2::ZERO, self.aspect());
        let hit = self
            .panel_geometry()
            .into_iter()
            .filter_map(|(w, g)| g.hit(&ray).map(|(t, uv)| (w, g, t, uv)))
            .min_by(|a, b| a.2.total_cmp(&b.2));
        let Some((window, g, distance, uv)) = hit else {
            return false;
        };
        let kind = self.rostrums.layout(self.rostrum_of(&window));
        if kind == LayoutKind::Tile {
            tracing::debug!(?kind, "dragging needs the free or row layout");
            return false;
        }
        tracing::debug!(id = ?self.window_id(&window), distance, ?kind, "drag start");
        self.drag = Some(Drag {
            window: window.clone(),
            layout: kind,
            distance,
            grab: Vec2::new(uv.x * g.size_m.0, uv.y * g.size_m.1),
        });
        self.focus_window(Some(&window));
        self.scene_dirty = true;
        true
    }

    /// Left button released: a free panel stays where it is (its free placement); a row
    /// panel tweens into the slot it was holding.
    pub fn end_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            tracing::debug!(id = ?self.window_id(&drag.window), "drag end");
            self.scene_dirty = true;
        }
    }

    /// Where a dragged panel goes this frame: the grabbed point stays on the center ray
    /// at its distance, and the panel faces the camera square-on (its normal along the
    /// ray, no roll).
    fn drag_pose(&self, drag: &Drag) -> Pose {
        let rotation = self.camera.rotation();
        let point = self.camera.position + rotation * Vec3::NEG_Z * drag.distance;
        Pose {
            position: point - rotation * Vec3::new(drag.grab.x, drag.grab.y, 0.0),
            rotation,
        }
    }

    /// Recompute every panel's pose; stores the result for `panel_geometry()`.
    pub fn update_layout(&mut self) {
        let Some(output) = self.usable_area() else {
            self.layout_cache.clear();
            return;
        };
        let ppm = output.size.h.max(1) as f32 / self.config.file.panels.height_m.max(0.05);
        let spacing = self.spacing();
        let shown_size: HashMap<Window, (f32, f32)> = self
            .layout_cache
            .iter()
            .map(|(w, g)| (w.clone(), g.size_m))
            .collect();
        // Where each panel is shown right now: the start of any new tween.
        let shown: HashMap<Window, Pose> = self
            .layout_cache
            .iter()
            .map(|(w, g)| (w.clone(), g.pose))
            .collect();
        let ray = self.camera.ray_through(Vec2::ZERO, self.aspect());
        let look = self.camera.rotation();
        let now = Instant::now();
        // A drag ends if Navigate does (Escape, Insert, 2D) or its panel can't move.
        if let Some(drag) = &self.drag {
            let alive = self.panels.contains(&drag.window)
                && self.view == crate::scene::ViewMode::Space3D
                && self.input_mode == crate::scene::InputMode::Navigate
                && self.pointer_locked
                && self.rostrums.layout(self.rostrum_of(&drag.window)) == drag.layout;
            if !alive {
                self.end_drag();
            }
        }

        self.apply_rules();
        let mut out: Vec<(Window, PanelGeom)> = Vec::with_capacity(self.panels.len());
        for slot in 0..SLOTS {
            let windows: Vec<(
                Window,
                smithay::utils::Rectangle<i32, smithay::utils::Logical>,
            )> = self
                .panels
                .iter()
                .filter(|w| self.rostrum_of(w) == slot)
                // Dialogs float in front of their parent instead (below).
                .filter(|w| self.parent_window(w).is_none())
                // The window geometry, not the bbox: client shadows and invisible resize
                // margins outside it aren't part of the panel (or its border).
                .map(|w| (w.clone(), w.geometry()))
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
            // Tile and row: the rostrum's own radius.
            let ring = self.rostrum_spacing(slot);
            // New windows go where you're looking when they open on the rostrum you're at;
            // sent elsewhere (a rule), or while flying there, they go to the center of
            // that rostrum's view.
            let (ray, look) = if slot == self.rostrums.current && !self.rostrums.flying() {
                (ray, look)
            } else {
                let view = Camera {
                    position: anchor.position,
                    yaw: anchor.yaw,
                    pitch: anchor.pitch,
                    ..self.camera
                };
                (view.ray_through(Vec2::ZERO, self.aspect()), view.rotation())
            };
            let sizes: Vec<(f32, f32)> = windows
                .iter()
                .map(|(_, b)| (b.size.w as f32 / ppm, b.size.h as f32 / ppm))
                .collect();

            let targets: Vec<Pose> = match kind {
                LayoutKind::Row => {
                    let held = self
                        .drag
                        .as_ref()
                        .filter(|d| windows.iter().any(|(w, _)| *w == d.window))
                        .map(|d| (d.window.clone(), self.drag_pose(d)));
                    if let Some((window, pose)) = held {
                        self.drag_row_rank(&windows, &sizes, anchor, ring, &window, &pose);
                    }
                    self.row_targets(&windows, &sizes, anchor, ring)
                }
                LayoutKind::Tile => self.tile_targets(&windows, &sizes, &shown, &ray, anchor, ring),
                // Placed one by one below; after a reset, spread out as a row would be.
                LayoutKind::Free if windows.iter().any(|(w, _)| self.replace.contains(w)) => {
                    geo::row_layout(&sizes, anchor.position, anchor.yaw, ring)
                }
                LayoutKind::Free => Vec::new(),
            };

            for (i, ((window, bbox), size_m)) in windows.into_iter().zip(sizes).enumerate() {
                let dragged = self
                    .drag
                    .as_ref()
                    .filter(|d| d.window == window && kind != LayoutKind::Tile)
                    .map(|d| self.drag_pose(d));
                let target = match kind {
                    LayoutKind::Free if dragged.is_some() => {
                        let p = dragged.unwrap();
                        self.set_free(&window, p);
                        p
                    }
                    // Held over the row: its slot is kept free for it (see `drag_row_rank`).
                    LayoutKind::Row if dragged.is_some() => dragged.unwrap(),
                    LayoutKind::Free if self.replace.contains(&window) => {
                        self.set_free(&window, targets[i]);
                        targets[i]
                    }
                    LayoutKind::Free => match self.placements.get(&window).and_then(|p| p.free) {
                        // Its own spot, also after a stay in another layout.
                        Some(p) => p,
                        None => {
                            // Never free before: a layout switch freezes it where it is;
                            // a new window goes where the center ray points.
                            let placed: Vec<PanelGeom> = out.iter().map(|(_, g)| *g).collect();
                            let p = shown
                                .get(&window)
                                .copied()
                                .unwrap_or_else(|| geo::free_pose(&ray, look, &placed, spacing));
                            self.set_free(&window, p);
                            p
                        }
                    },
                    _ => targets[i],
                };
                let pose = if dragged.is_some() {
                    // Held in hand: no tween lag (it would trail the view).
                    self.targets.insert(window.clone(), target);
                    self.tweens.remove(&window);
                    self.scene_dirty = true;
                    target
                } else {
                    self.animate(&window, target, shown.get(&window), now)
                };
                let size_m = self.animate_size(&window, size_m, shown_size.get(&window), now);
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

        // Dialogs: centered in front of their parent, parents first.
        let mut children: Vec<(usize, Window)> = self
            .panels
            .iter()
            .filter(|w| self.parent_window(w).is_some())
            .map(|w| (self.dialog_depth(w), w.clone()))
            .collect();
        children.sort_by_key(|(depth, _)| *depth);
        for (depth, window) in children {
            let bbox = window.geometry();
            if bbox.size.w <= 0 || bbox.size.h <= 0 {
                continue;
            }
            let Some(parent) = self.parent_window(&window) else {
                continue;
            };
            let Some(pg) = out.iter().find(|(w, _)| *w == parent).map(|(_, g)| *g) else {
                continue;
            };
            // It belongs to its parent's rostrum (taskbar ids, workspaces).
            let slot = self.rostrum_of(&parent);
            self.window_rostrum.insert(window.clone(), slot);
            let ppm = pg.ppm();
            let size = (bbox.size.w as f32, bbox.size.h as f32);
            let parent_center = (
                pg.origin_px.0 as f32 + pg.size_px.0 as f32 / 2.0,
                pg.origin_px.1 as f32 + pg.size_px.1 as f32 / 2.0,
            );
            let loc = (
                parent_center.0 - size.0 / 2.0,
                parent_center.1 - size.1 / 2.0,
            );
            let lift = crate::dialogs::DIALOG_LIFT_M * depth as f32;
            let pose = pg.sub_pose(loc, size, lift);
            self.placements.remove(&window);
            out.push((
                window,
                PanelGeom {
                    pose,
                    size_m: (size.0 / ppm, size.1 / ppm),
                    size_px: (bbox.size.w, bbox.size.h),
                    origin_px: (bbox.loc.x, bbox.loc.y),
                },
            ));
        }

        let alive: Vec<Window> = out.iter().map(|(w, _)| w.clone()).collect();
        self.placements.retain(|w, _| self.panels.contains(w));
        self.panel_factors.retain(|w, _| self.panels.contains(w));
        self.targets.retain(|w, _| alive.contains(w));
        self.tweens.retain(|w, _| alive.contains(w));
        self.size_targets.retain(|w, _| alive.contains(w));
        self.size_tweens.retain(|w, _| alive.contains(w));
        if !self.tweens.is_empty() || !self.size_tweens.is_empty() {
            self.scene_dirty = true;
        }
        self.layout_cache = out;
        self.replace.clear();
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
        spacing: geo::Spacing,
    ) -> Vec<Pose> {
        let mut tiles: Vec<Tile> = windows
            .iter()
            .filter_map(|(w, _)| self.placements.get(w).and_then(|p| p.tile))
            .collect();
        windows
            .iter()
            .zip(sizes)
            .map(|((w, _), &size_m)| {
                let tile = match self.placements.get(w).and_then(|p| p.tile) {
                    Some(t) => Tile { size_m, ..t },
                    None => {
                        // Switching in: snap from where it is. New: follow the ray.
                        let dir = shown
                            .get(w)
                            .filter(|_| !self.replace.contains(w))
                            .map(|p| (p.position - anchor.position).normalize_or(Vec3::NEG_Z))
                            .unwrap_or_else(|| ray_on_sphere(ray, anchor.position, spacing.radius));
                        let t = geo::attach_tile(
                            &tiles,
                            geo::angles_of(dir, anchor.yaw),
                            size_m,
                            spacing,
                        );
                        tiles.push(t);
                        t
                    }
                };
                self.placements.entry(w.clone()).or_default().tile = Some(tile);
                geo::tile_pose(anchor.position, anchor.yaw, &tile, spacing)
            })
            .collect()
    }

    /// Row targets for one rostrum, ordered by rank; windows without one get the next
    /// ranks (a new window joins the end, a reopened one goes back to its place).
    fn row_targets(
        &mut self,
        windows: &[(
            Window,
            smithay::utils::Rectangle<i32, smithay::utils::Logical>,
        )],
        sizes: &[(f32, f32)],
        anchor: rostrum::Pose,
        spacing: geo::Spacing,
    ) -> Vec<Pose> {
        let ranks = self.row_ranks(windows);
        row_poses(&ranks, sizes, anchor, spacing)
    }

    /// Each window's row rank; windows without one get the next ranks, in order.
    fn row_ranks(
        &mut self,
        windows: &[(
            Window,
            smithay::utils::Rectangle<i32, smithay::utils::Logical>,
        )],
    ) -> Vec<u32> {
        let mut next = windows
            .iter()
            .filter_map(|(w, _)| self.placements.get(w).and_then(|p| p.row))
            .max()
            .map_or(0, |r| r.saturating_add(1));
        let mut ranks = Vec::with_capacity(windows.len());
        for (w, _) in windows {
            let placement = self.placements.entry(w.clone()).or_default();
            ranks.push(*placement.row.get_or_insert_with(|| {
                next = next.saturating_add(1);
                next - 1
            }));
        }
        ranks
    }

    /// Row drag: move the held window to the slot whose direction from the rostrum point
    /// is nearest the panel's, and renumber the row's ranks 0.. in the new order.
    fn drag_row_rank(
        &mut self,
        windows: &[(
            Window,
            smithay::utils::Rectangle<i32, smithay::utils::Logical>,
        )],
        sizes: &[(f32, f32)],
        anchor: rostrum::Pose,
        spacing: geo::Spacing,
        held: &Window,
        pose: &Pose,
    ) {
        let ranks = self.row_ranks(windows);
        let Some(d) = windows.iter().position(|(w, _)| w == held) else {
            return;
        };
        let mut others: Vec<usize> = (0..windows.len()).filter(|&i| i != d).collect();
        others.sort_by_key(|&i| ranks[i]);
        let best = nearest_row_slot(&others, d, sizes, anchor, spacing, pose.position);
        others.insert(best, d);
        for (rank, i) in others.into_iter().enumerate() {
            self.placements.entry(windows[i].0.clone()).or_default().row = Some(rank as u32);
        }
    }

    /// The size (meters) to show this frame: the target, or a tween toward it.
    fn animate_size(
        &mut self,
        window: &Window,
        target: (f32, f32),
        shown: Option<&(f32, f32)>,
        now: Instant,
    ) -> (f32, f32) {
        let changed = self
            .size_targets
            .insert(window.clone(), target)
            .is_some_and(|old| (old.0 - target.0).abs() + (old.1 - target.1).abs() > 1e-4);
        if changed && let Some(&from) = shown {
            let with_flight = self.rostrums.flying() || self.fill_2d.as_ref() == Some(window);
            let secs = if with_flight {
                self.flight_secs()
            } else {
                TWEEN_SECS
            };
            self.size_tweens.insert(
                window.clone(),
                SizeTween {
                    from,
                    start: now,
                    secs,
                },
            );
        }
        let Some(tween) = self.size_tweens.get(window) else {
            return target;
        };
        let t = (now - tween.start).as_secs_f32() / tween.secs.max(1e-3);
        if self.config.file.camera.reduced_motion || t >= 1.0 {
            self.size_tweens.remove(window);
            return target;
        }
        let e = t * t * (3.0 - 2.0 * t);
        (
            tween.from.0 + (target.0 - tween.from.0) * e,
            tween.from.1 + (target.1 - tween.from.1) * e,
        )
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
        let reduced = self.config.file.camera.reduced_motion;
        let t = (now - tween.start).as_secs_f32() / TWEEN_SECS;
        if reduced || t >= 1.0 {
            self.tweens.remove(window);
            return target;
        }
        geo::lerp_pose(&tween.from, &target, t)
    }

    /// `[[rule]]`s send a window to a rostrum once, when it first shows (its app id and
    /// title are set by then), and its saved state comes back (`restore_panel`).
    fn apply_rules(&mut self) {
        self.ruled.retain(|w| self.panels.contains(w));
        for window in self.panels.clone() {
            if window.bbox().size.w <= 0 || !self.ruled.insert(window.clone()) {
                continue;
            }
            let Some(toplevel) = window.toplevel() else {
                continue;
            };
            let (app_id, title) =
                smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                        .map(|d| {
                            let d = d.lock().unwrap();
                            (
                                d.app_id.clone().unwrap_or_default(),
                                d.title.clone().unwrap_or_default(),
                            )
                        })
                        .unwrap_or_default()
                });
            let ruled = self.config.rule_for(&app_id, &title);
            if let Some(slot) = ruled {
                tracing::info!(app_id, rostrum = rostrum::slot_name(slot), "window rule");
                self.window_rostrum.insert(window.clone(), slot);
            }
            self.restore_panel(&window, &app_id, &title, ruled);
        }
    }

    /// Store a window's free pose, keeping its tile.
    fn set_free(&mut self, window: &Window, pose: Pose) {
        self.placements.entry(window.clone()).or_default().free = Some(pose);
    }

    /// Tile/row spacing around a rostrum: the config's, with the rostrum's own radius
    /// if it has one (`Shift+Alt+wheel`).
    pub fn rostrum_spacing(&self, slot: usize) -> geo::Spacing {
        let s = self.spacing();
        geo::Spacing {
            radius: self.rostrums.radius(slot).unwrap_or(s.radius),
            ..s
        }
    }

    /// Panel spacing from the config.
    pub fn spacing(&self) -> geo::Spacing {
        let p = &self.config.file.panels;
        geo::Spacing {
            radius: p.radius_m.max(0.2),
            gap: p.gap_m.max(0.0),
        }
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

/// Row poses for windows with these ranks (lowest first; equal ranks keep the order
/// given), returned in the windows' order.
fn row_poses(
    ranks: &[u32],
    sizes: &[(f32, f32)],
    anchor: rostrum::Pose,
    spacing: geo::Spacing,
) -> Vec<Pose> {
    let mut order: Vec<usize> = (0..ranks.len()).collect();
    order.sort_by_key(|&i| ranks[i]); // stable
    let sorted: Vec<(f32, f32)> = order.iter().map(|&i| sizes[i]).collect();
    let poses = geo::row_layout(&sorted, anchor.position, anchor.yaw, spacing);
    let mut by_window: Vec<(usize, Pose)> = order.into_iter().zip(poses).collect();
    by_window.sort_by_key(|(i, _)| *i);
    by_window.into_iter().map(|(_, p)| p).collect()
}

/// Where in `others` (window indices in row order) window `d` goes so its slot's
/// direction from the rostrum point is nearest that of `held` (a world position).
fn nearest_row_slot(
    others: &[usize],
    d: usize,
    sizes: &[(f32, f32)],
    anchor: rostrum::Pose,
    spacing: geo::Spacing,
    held: Vec3,
) -> usize {
    let aim = (held - anchor.position).normalize_or(Vec3::NEG_Z);
    let closeness = |k: usize| {
        let mut order = others.to_vec();
        order.insert(k, d);
        let sorted: Vec<(f32, f32)> = order.iter().map(|&i| sizes[i]).collect();
        let slot = geo::row_layout(&sorted, anchor.position, anchor.yaw, spacing)[k];
        (slot.position - anchor.position)
            .normalize_or(Vec3::NEG_Z)
            .dot(aim)
    };
    (0..=others.len())
        .max_by(|&a, &b| closeness(a).total_cmp(&closeness(b)))
        .unwrap_or(0)
}

/// Direction from `center` to where `ray` crosses the tile sphere (the camera may have
/// walked off the rostrum point); the ray's own direction if it misses.
fn ray_on_sphere(ray: &Ray, center: Vec3, radius: f32) -> Vec3 {
    let oc = ray.origin - center;
    let b = oc.dot(ray.dir);
    let c = oc.length_squared() - radius * radius;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn anchor() -> rostrum::Pose {
        rostrum::Pose {
            position: Vec3::new(0.0, 1.6, 0.0),
            yaw: 0.0,
            pitch: 0.0,
        }
    }

    const SIZES: [(f32, f32); 3] = [(0.6, 0.4), (0.3, 0.5), (0.8, 0.45)];

    /// Ranks set the order along the row; the poses come back in the windows' order.
    #[test]
    fn row_poses_follow_ranks() {
        let s = geo::Spacing::default();
        let by_rank = row_poses(&[2, 0, 1], &SIZES, anchor(), s);
        let sorted = [SIZES[1], SIZES[2], SIZES[0]];
        let plain = geo::row_layout(&sorted, anchor().position, 0.0, s);
        for (window, slot) in [(1, 0), (2, 1), (0, 2)] {
            assert!(geo::same_pose(&by_rank[window], &plain[slot]));
        }
        // Equal ranks keep the given order.
        let tied = row_poses(&[0, 0, 0], &SIZES, anchor(), s);
        let plain = geo::row_layout(&SIZES, anchor().position, 0.0, s);
        assert!((0..3).all(|i| geo::same_pose(&tied[i], &plain[i])));
    }

    /// A panel held over a slot of the row takes that slot, also when carried closer
    /// to the camera than the row.
    #[test]
    fn held_panel_takes_the_nearest_slot() {
        let s = geo::Spacing::default();
        let others = [1, 2];
        for k in 0..=others.len() {
            let mut order = others.to_vec();
            order.insert(k, 0);
            let sorted: Vec<(f32, f32)> = order.iter().map(|&i| SIZES[i]).collect();
            let slot = geo::row_layout(&sorted, anchor().position, 0.0, s)[k];
            let held = anchor().position + (slot.position - anchor().position) * 0.6;
            let got = nearest_row_slot(&others, 0, &SIZES, anchor(), s, held);
            assert_eq!(got, k, "held over slot {k}");
        }
    }
}

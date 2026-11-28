//! Rostrum layouts (plan §2.5), as pure functions in world space.
//!
//! - **Free:** a new window appears where the center ray points, fixed in space.
//! - **Tile:** windows tile a sphere around the rostrum point, each facing it; a new
//!   window attaches to the tile edge nearest the ray, so tiles placed high arc overhead.
//! - **Row:** windows pack side by side around the rostrum; once the circle is full the
//!   gaps shrink down to a minimum, then a new row starts above.

use glam::{EulerRot, Quat, Vec3};

use super::{ARC_GAP_M, ARC_RADIUS_M, PanelGeom, Pose, Ray, arc_layout, raycast};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayoutKind {
    #[default]
    Free,
    Tile,
    Row,
}

impl LayoutKind {
    pub fn next(self) -> Self {
        match self {
            Self::Free => Self::Tile,
            Self::Tile => Self::Row,
            Self::Row => Self::Free,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Tile => "tile",
            Self::Row => "row",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Free, Self::Tile, Self::Row]
            .into_iter()
            .find(|k| k.name() == name)
    }
}

/// Distance along the ray for a free window.
pub const FREE_DISTANCE_M: f32 = ARC_RADIUS_M;
/// A free window placed onto an existing one sits this far in front of it.
pub const FREE_NUDGE_M: f32 = 0.05;
/// Tile sphere radius and the gap between tiles.
pub const TILE_RADIUS_M: f32 = ARC_RADIUS_M;
pub const TILE_GAP_M: f32 = 0.04;
/// Tiles stop short of the poles.
const TILE_MAX_PITCH: f32 = 1.3;
/// Row mode: the narrowest gap before a new row starts.
pub const ROW_MIN_GAP_M: f32 = 0.01;

/// Free placement: along the ray at a fixed distance, or just in front of the first panel
/// the ray hits before that. Faces back along the ray (toward the viewer).
pub fn free_pose(ray: &Ray, look: Quat, panels: &[PanelGeom]) -> Pose {
    let mut distance = FREE_DISTANCE_M;
    if let Some(i) = raycast(panels, ray)
        && let Some((t, _)) = panels[i].hit(ray)
        && t < FREE_DISTANCE_M + FREE_NUDGE_M
    {
        distance = (t - FREE_NUDGE_M).max(0.3);
    }
    Pose {
        position: ray.origin + ray.dir * distance,
        rotation: look,
    }
}

/// A tile: angular center on the rostrum sphere (relative to the rostrum's yaw) and size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tile {
    pub yaw: f32,
    pub pitch: f32,
    pub size_m: (f32, f32),
}

/// World pose of a tile around `center`, whose frame is turned by `base_yaw`.
pub fn tile_pose(center: Vec3, base_yaw: f32, tile: &Tile) -> Pose {
    let rotation = Quat::from_euler(EulerRot::YXZ, base_yaw + tile.yaw, tile.pitch, 0.0);
    Pose {
        position: center + rotation * Vec3::new(0.0, 0.0, -TILE_RADIUS_M),
        rotation,
    }
}

/// (yaw, pitch) of a direction, relative to `base_yaw`. Yaw grows to the left, as the
/// camera's does.
pub fn angles_of(dir: Vec3, base_yaw: f32) -> (f32, f32) {
    let yaw = (-dir.x).atan2(-dir.z) - base_yaw;
    let yaw = (yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    (yaw, dir.y.clamp(-1.0, 1.0).asin())
}

fn dir_of(yaw: f32, pitch: f32) -> Vec3 {
    Quat::from_euler(EulerRot::YXZ, yaw, pitch, 0.0) * Vec3::NEG_Z
}

/// Yaw span of `width` meters at `pitch` on the sphere (latitude circles shrink).
fn yaw_span(width: f32, pitch: f32) -> f32 {
    width / (TILE_RADIUS_M * pitch.cos().max(0.2))
}

/// Place a new tile of `size_m` aimed at `dir` (relative frame, from the rostrum point):
/// next to the existing tile edge nearest that direction, or at `dir` itself when there
/// are no tiles yet. Slots that would overlap another tile are skipped.
pub fn attach_tile(tiles: &[Tile], dir: (f32, f32), size_m: (f32, f32)) -> Tile {
    let target = dir_of(dir.0, dir.1);
    let (w, h) = size_m;
    let mut candidates: Vec<(f32, Tile)> = Vec::new();
    for t in tiles {
        let (tw, th) = t.size_m;
        let dyaw = yaw_span(tw / 2.0, t.pitch);
        let dpitch = (th / 2.0) / TILE_RADIUS_M;
        let step_yaw = yaw_span(tw / 2.0 + TILE_GAP_M + w / 2.0, t.pitch);
        let step_pitch = (th / 2.0 + TILE_GAP_M + h / 2.0) / TILE_RADIUS_M;
        // (edge midpoint, neighbor center) for right, left, top, bottom.
        let sides = [
            ((t.yaw - dyaw, t.pitch), (t.yaw - step_yaw, t.pitch)),
            ((t.yaw + dyaw, t.pitch), (t.yaw + step_yaw, t.pitch)),
            ((t.yaw, t.pitch + dpitch), (t.yaw, t.pitch + step_pitch)),
            ((t.yaw, t.pitch - dpitch), (t.yaw, t.pitch - step_pitch)),
        ];
        for (edge, (yaw, pitch)) in sides {
            if pitch.abs() > TILE_MAX_PITCH {
                continue;
            }
            let angle = dir_of(edge.0, edge.1).angle_between(target);
            candidates.push((angle, Tile { yaw, pitch, size_m }));
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    candidates
        .into_iter()
        .map(|(_, t)| t)
        .find(|c| tiles.iter().all(|t| !tiles_overlap(c, t)))
        .unwrap_or(Tile {
            yaw: dir.0,
            pitch: dir.1.clamp(-TILE_MAX_PITCH, TILE_MAX_PITCH),
            size_m,
        })
}

fn tiles_overlap(a: &Tile, b: &Tile) -> bool {
    let tol = 0.9; // neighbors exactly one step apart don't count
    let pitch = (a.pitch + b.pitch) / 2.0;
    let dyaw = (a.yaw - b.yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
        - std::f32::consts::PI;
    let dx = dyaw.abs() * TILE_RADIUS_M * pitch.cos();
    let dy = (a.pitch - b.pitch).abs() * TILE_RADIUS_M;
    dx < tol * (a.size_m.0 + b.size_m.0) / 2.0 && dy < tol * (a.size_m.1 + b.size_m.1) / 2.0
}

/// Row mode around `center`, centered on `facing`. Rows fill the full circle, shrinking
/// gaps from `ARC_GAP_M` down to `ROW_MIN_GAP_M`; the next row goes above.
pub fn row_layout(sizes_m: &[(f32, f32)], center: Vec3, facing: f32) -> Vec<Pose> {
    let circumference = std::f32::consts::TAU * ARC_RADIUS_M;
    let mut poses = Vec::with_capacity(sizes_m.len());
    let mut rest = sizes_m;
    let mut lift = 0.0;
    while !rest.is_empty() {
        // As many as fit around the circle at the minimum gap (at least one).
        let mut n = 0;
        let mut width = 0.0;
        while n < rest.len()
            && (n == 0 || width + rest[n].0 + (n + 1) as f32 * ROW_MIN_GAP_M <= circumference)
        {
            width += rest[n].0;
            n += 1;
        }
        let (row, next) = rest.split_at(n);
        // Normal gap while the row (plus one closing gap) fits; then share what's left.
        let gap = if width + n as f32 * ARC_GAP_M <= circumference {
            ARC_GAP_M
        } else {
            ((circumference - width) / n as f32).max(ROW_MIN_GAP_M)
        };
        let widths: Vec<f32> = row.iter().map(|s| s.0).collect();
        let row_center = center + Vec3::Y * lift;
        poses.extend(arc_layout(&widths, row_center, facing, ARC_RADIUS_M, gap));
        lift += row.iter().map(|s| s.1).fold(0.0, f32::max) + ARC_GAP_M;
        rest = next;
    }
    poses
}

/// Smoothstep tween between two poses.
pub fn lerp_pose(a: &Pose, b: &Pose, t: f32) -> Pose {
    let e = t * t * (3.0 - 2.0 * t);
    Pose {
        position: a.position.lerp(b.position, e),
        rotation: a.rotation.slerp(b.rotation, e),
    }
}

pub fn same_pose(a: &Pose, b: &Pose) -> bool {
    a.position.distance_squared(b.position) < 1e-8 && a.rotation.dot(b.rotation).abs() > 1.0 - 1e-7
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (f32, f32) = (1.6, 0.9);

    #[test]
    fn layout_cycle() {
        assert_eq!(LayoutKind::Free.next(), LayoutKind::Tile);
        assert_eq!(LayoutKind::Row.next(), LayoutKind::Free);
        assert_eq!(LayoutKind::from_name("tile"), Some(LayoutKind::Tile));
    }

    #[test]
    fn free_window_nudges_in_front_of_hit() {
        let ray = Ray {
            origin: Vec3::ZERO,
            dir: Vec3::NEG_Z,
        };
        let first = free_pose(&ray, Quat::IDENTITY, &[]);
        assert!((first.position - Vec3::new(0.0, 0.0, -FREE_DISTANCE_M)).length() < 1e-5);
        let panel = PanelGeom {
            pose: first,
            size_m: SIZE,
            size_px: (1600, 900),
            origin_px: (0, 0),
        };
        let second = free_pose(&ray, Quat::IDENTITY, &[panel]);
        let expect = FREE_DISTANCE_M - FREE_NUDGE_M;
        assert!(
            (second.position.z + expect).abs() < 1e-4,
            "{:?}",
            second.position
        );
    }

    #[test]
    fn angles_round_trip() {
        let (yaw, pitch) = angles_of(dir_of(0.7, -0.3), 0.2);
        assert!((yaw - 0.5).abs() < 1e-5 && (pitch + 0.3).abs() < 1e-5);
    }

    #[test]
    fn tile_attaches_to_nearest_edge() {
        let first = attach_tile(&[], (0.0, 0.0), SIZE);
        assert_eq!((first.yaw, first.pitch), (0.0, 0.0));
        // Aim a little right of the first tile's right edge (right = smaller yaw).
        let right = attach_tile(&[first], (-0.7, 0.0), SIZE);
        assert!(right.yaw < -1.0 && right.pitch == 0.0, "{right:?}");
        // Aim above: the new tile goes on top, tilted toward the rostrum point.
        let top = attach_tile(&[first, right], (0.0, 0.5), SIZE);
        assert!(top.yaw == 0.0 && top.pitch > 0.6, "{top:?}");
        let pose = tile_pose(Vec3::ZERO, 0.0, &top);
        let normal = pose.rotation * Vec3::Z;
        assert!(
            normal.dot(-pose.position.normalize()) > 0.999,
            "faces the center"
        );
        // Aiming at the first tile's right edge again skips the occupied slot.
        let next = attach_tile(&[first, right, top], (-0.6, 0.0), SIZE);
        assert!(!tiles_overlap(&next, &right) && !tiles_overlap(&next, &first));
    }

    #[test]
    fn row_packs_then_compresses_then_wraps() {
        let circ = std::f32::consts::TAU * ARC_RADIUS_M; // ~8.8 m: 5 panels of 1.6 m
        let five = row_layout(&[SIZE; 5], Vec3::ZERO, 0.0);
        assert!(five.iter().all(|p| p.position.y.abs() < 1e-5), "one row");
        let six = row_layout(&[SIZE; 6], Vec3::ZERO, 0.0);
        assert!(6.0 * 1.6 > circ);
        assert_eq!(
            six.iter().filter(|p| p.position.y > 0.5).count(),
            1,
            "sixth wraps up"
        );
        // Two panels keep the normal gap: chord between centers ~ (1.6 + gap) of arc.
        let two = row_layout(&[SIZE; 2], Vec3::ZERO, 0.0);
        let arc = (two[0].position.angle_between(two[1].position)) * ARC_RADIUS_M;
        assert!((arc - (1.6 + ARC_GAP_M)).abs() < 1e-3, "{arc}");
    }
}

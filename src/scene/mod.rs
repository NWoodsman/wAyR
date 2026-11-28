//! 3D scene state: view mode, camera, panel placement.
//!
//! World: right-handed, Y up, -Z forward, meters (docs/PLAN.md §1).

pub mod layout;

use glam::{EulerRot, Mat4, Quat, Vec2, Vec3, Vec4};

/// Which state the compositor is in (docs/PLAN.md §2.3, §2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ViewMode {
    /// Panels in 3D space over the environment; navigation input only.
    #[value(name = "3d")]
    Space3D,
    /// One window as a normal 2D desktop.
    #[value(name = "2d")]
    Desktop2D,
}

/// Input sub-state of Space3D.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    /// WASD + mouselook; keys drive the compositor, clients get nothing.
    Navigate,
    /// Keyboard and pointer go to the focused panel; the camera is frozen.
    Insert,
}

/// Mouselook sensitivity, radians per (unaccelerated) pointer unit. Config in M7.
pub const LOOK_SENSITIVITY: f32 = 0.0021;
/// Walking speed, m/s (x3 with Shift).
pub const MOVE_SPEED: f32 = 1.5;
const MAX_PITCH: f32 = 89f32.to_radians();

/// Panel border colors (straight alpha) and width. Config in M7.
pub const BORDER_FOCUS: [f32; 4] = [1.0, 0.55, 0.0, 1.0];
pub const BORDER_AIM: [f32; 4] = [1.0, 0.9, 0.1, 1.0];
pub const BORDER_INSERT: [f32; 4] = [0.2, 0.55, 1.0, 1.0];
pub const BORDER_WIDTH_PX: f32 = 2.0;

/// Popups float in front of their panel (option C): first level lift, extra per level.
pub const POPUP_LIFT_M: f32 = 0.02;
pub const POPUP_STEP_M: f32 = 0.008;
/// Popup shadow on the panel: padding and down-right offset (px), height above panel (m).
pub const SHADOW_PAD_PX: f32 = 14.0;
pub const SHADOW_OFFSET_PX: (f32, f32) = (6.0, 8.0);
pub const SHADOW_LIFT_M: f32 = 0.002;

/// Eye height of the home pose (rostrum 1), meters.
pub const EYE_HEIGHT: f32 = 1.6;
/// World height of a panel. Panels are the usable output size in pixels, so this fixes
/// pixels-per-meter. Temporary until config (M7).
pub const PANEL_HEIGHT_M: f32 = 0.9;
/// Default arc layout around home (M4 replaces this with per-rostrum layouts).
pub const ARC_RADIUS_M: f32 = 1.4;
pub const ARC_GAP_M: f32 = 0.08;

#[derive(Debug, Clone, Copy)]
pub struct Camera {
    pub position: Vec3,
    /// Radians, rotation about +Y. 0 looks down -Z.
    pub yaw: f32,
    /// Radians, positive looks up.
    pub pitch: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
}

impl Camera {
    pub fn home() -> Self {
        Self {
            position: Vec3::new(0.0, EYE_HEIGHT, 0.0),
            yaw: 0.0,
            pitch: 0.0,
            fov_y: 70f32.to_radians(),
        }
    }

    pub fn rotation(&self) -> Quat {
        Quat::from_euler(EulerRot::YXZ, self.yaw, self.pitch, 0.0)
    }

    pub fn view(&self) -> Mat4 {
        Mat4::from_rotation_translation(self.rotation(), self.position).inverse()
    }

    /// View with translation removed (for the environment at infinity).
    pub fn view_rotation(&self) -> Mat4 {
        Mat4::from_quat(self.rotation().inverse())
    }

    pub fn projection(&self, aspect: f32) -> Mat4 {
        glam::camera::rh::proj::opengl::perspective(self.fov_y, aspect, 0.05, 500.0)
    }

    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        self.projection(aspect) * self.view()
    }

    /// Ray from the eye through `ndc` (x right, y up, both in [-1, 1]).
    pub fn ray_through(&self, ndc: Vec2, aspect: f32) -> Ray {
        let inv = self.view_projection(aspect).inverse();
        let far = inv.project_point3(ndc.extend(1.0));
        Ray {
            origin: self.position,
            dir: (far - self.position).normalize(),
        }
    }

    pub fn look(&mut self, dx: f32, dy: f32) {
        self.yaw -= dx * LOOK_SENSITIVITY;
        self.pitch = (self.pitch - dy * LOOK_SENSITIVITY).clamp(-MAX_PITCH, MAX_PITCH);
    }

    /// Move in the yaw-only frame: x = right, y = up (world), z = forward.
    pub fn walk(&mut self, local: Vec3, distance: f32) {
        let yaw = Quat::from_rotation_y(self.yaw);
        let forward = yaw * Vec3::NEG_Z;
        let right = yaw * Vec3::X;
        let delta = right * local.x + Vec3::Y * local.y + forward * local.z;
        if delta.length_squared() > 0.0 {
            self.position += delta.normalize() * distance;
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Ray {
    pub origin: Vec3,
    pub dir: Vec3,
}

/// A textured quad's placement in the world and the window-local pixel rectangle it shows.
/// Window-local = relative to the toplevel surface origin (subsurfaces may be negative).
#[derive(Debug, Clone, Copy)]
pub struct PanelGeom {
    pub pose: Pose,
    pub size_m: (f32, f32),
    pub size_px: (i32, i32),
    /// Window-local position of the quad's top-left pixel.
    pub origin_px: (i32, i32),
}

impl PanelGeom {
    pub fn model(&self) -> Mat4 {
        self.pose.model(self.size_m)
    }

    /// Plane intersection in panel-local units (u right, v up, both in [-0.5, 0.5] when on
    /// the panel), with the ray distance. Either side of the panel counts.
    pub fn intersect(&self, ray: &Ray) -> Option<(f32, Vec2)> {
        let normal = self.pose.rotation * Vec3::Z;
        let denom = normal.dot(ray.dir);
        if denom.abs() < 1e-6 {
            return None;
        }
        let t = normal.dot(self.pose.position - ray.origin) / denom;
        if t <= 0.0 {
            return None;
        }
        let local = self.pose.rotation.inverse() * (ray.origin + ray.dir * t - self.pose.position);
        Some((
            t,
            Vec2::new(local.x / self.size_m.0, local.y / self.size_m.1),
        ))
    }

    pub fn hit(&self, ray: &Ray) -> Option<(f32, Vec2)> {
        self.intersect(ray)
            .filter(|(_, uv)| uv.x.abs() <= 0.5 && uv.y.abs() <= 0.5)
    }

    /// Panel-local uv -> window-local pixel coordinates.
    pub fn surface_point(&self, uv: Vec2) -> (f64, f64) {
        (
            ((uv.x + 0.5) * self.size_px.0 as f32) as f64 + self.origin_px.0 as f64,
            ((0.5 - uv.y) * self.size_px.1 as f32) as f64 + self.origin_px.1 as f64,
        )
    }

    /// Pixels per meter of this quad.
    pub fn ppm(&self) -> f32 {
        self.size_px.1.max(1) as f32 / self.size_m.1.max(1e-6)
    }

    /// Pose of a window-local pixel rectangle on this quad's plane, `lift` meters in front.
    pub fn sub_pose(&self, loc_px: (f32, f32), size_px: (f32, f32), lift: f32) -> Pose {
        let ppm = self.ppm();
        let center = (loc_px.0 + size_px.0 / 2.0, loc_px.1 + size_px.1 / 2.0);
        let own_center = (
            self.origin_px.0 as f32 + self.size_px.0 as f32 / 2.0,
            self.origin_px.1 as f32 + self.size_px.1 as f32 / 2.0,
        );
        let local = Vec3::new(
            (center.0 - own_center.0) / ppm,
            -(center.1 - own_center.1) / ppm,
            lift,
        );
        Pose {
            position: self.pose.position + self.pose.rotation * local,
            rotation: self.pose.rotation,
        }
    }

    /// World-space corners: top-left, top-right, bottom-right, bottom-left.
    /// Whether any part of the panel may be in view. `margin` widens the side planes (NDC
    /// fraction) so a panel resumes just before it scrolls in. Conservative: hidden only
    /// when all four corners lie beyond the same clip plane.
    pub fn in_frustum(&self, view_proj: Mat4, margin: f32) -> bool {
        let clip = self.corners().map(|c| view_proj * c.extend(1.0));
        let s = 1.0 + margin;
        let beyond = |f: fn(Vec4, f32) -> bool| clip.iter().all(|&c| f(c, s));
        !(beyond(|c, s| c.x < -s * c.w)
            || beyond(|c, s| c.x > s * c.w)
            || beyond(|c, s| c.y < -s * c.w)
            || beyond(|c, s| c.y > s * c.w)
            || beyond(|c, _| c.z < -c.w)
            || beyond(|c, _| c.z > c.w))
    }

    pub fn corners(&self) -> [Vec3; 4] {
        let m = self.model();
        [(-0.5, 0.5), (0.5, 0.5), (0.5, -0.5), (-0.5, -0.5)]
            .map(|(x, y)| m.transform_point3(Vec3::new(x, y, 0.0)))
    }
}

/// Nearest panel hit by `ray`, by index.
pub fn raycast(panels: &[PanelGeom], ray: &Ray) -> Option<usize> {
    panels
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.hit(ray).map(|(t, _)| (i, t)))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

#[derive(Debug, Clone, Copy)]
pub struct Pose {
    pub position: Vec3,
    pub rotation: Quat,
}

impl Pose {
    /// Model matrix for a unit quad (centered, facing +Z) scaled to `size` meters.
    pub fn model(&self, size: (f32, f32)) -> Mat4 {
        Mat4::from_scale_rotation_translation(
            Vec3::new(size.0, size.1, 1.0),
            self.rotation,
            self.position,
        )
    }
}

/// Panels side by side on a horizontal arc around `center`, each facing it. The arc is
/// centered on the direction `facing` (yaw, radians; 0 = -Z).
pub fn arc_layout(widths_m: &[f32], center: Vec3, facing: f32, radius: f32, gap: f32) -> Vec<Pose> {
    let total: f32 = widths_m.iter().sum::<f32>() + gap * widths_m.len().saturating_sub(1) as f32;
    // Arc length -> angle; start at the left edge so the group is centered on -Z.
    let mut angle = -(total / radius) / 2.0;
    widths_m
        .iter()
        .map(|w| {
            let half = (w / radius) / 2.0;
            let a = angle + half - facing;
            angle += (w + gap) / radius;
            Pose {
                position: center + Vec3::new(a.sin() * radius, 0.0, -a.cos() * radius),
                // A quad facing +Z rotated by -a faces back toward the center.
                rotation: Quat::from_rotation_y(-a),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel_at(position: Vec3) -> PanelGeom {
        PanelGeom {
            pose: Pose {
                position,
                rotation: Quat::IDENTITY,
            },
            size_m: (1.6, 0.9),
            size_px: (1600, 900),
            origin_px: (0, 0),
        }
    }

    #[test]
    fn arc_follows_facing() {
        // Facing yaw +90° (camera turned left) puts a single panel at -X, facing +X.
        let poses = arc_layout(&[1.0], Vec3::ZERO, std::f32::consts::FRAC_PI_2, 2.0, 0.1);
        assert!((poses[0].position - Vec3::new(-2.0, 0.0, 0.0)).length() < 1e-5);
        let normal = poses[0].rotation * Vec3::Z;
        assert!((normal - Vec3::X).length() < 1e-5);
    }

    #[test]
    fn frustum_culling() {
        let cam = Camera::home();
        let vp = cam.view_projection(16.0 / 9.0);
        let eye = cam.position;
        assert!(panel_at(eye + Vec3::new(0.0, 0.0, -2.0)).in_frustum(vp, 0.0));
        assert!(
            !panel_at(eye + Vec3::new(0.0, 0.0, 2.0)).in_frustum(vp, 0.0),
            "behind"
        );
        assert!(
            !panel_at(eye + Vec3::new(-20.0, 0.0, -2.0)).in_frustum(vp, 0.0),
            "far left"
        );
        // Straddling the right edge: still visible.
        let edge = 2.0 * (cam.fov_y / 2.0).tan() * 16.0 / 9.0; // half-width at 2 m
        assert!(panel_at(eye + Vec3::new(edge, 0.0, -2.0)).in_frustum(vp, 0.0));
        // Just past the edge: hidden without margin, kept with it.
        let past = panel_at(eye + Vec3::new(edge + 0.85, 0.0, -2.0));
        assert!(!past.in_frustum(vp, 0.0));
        assert!(past.in_frustum(vp, 0.15));
    }

    #[test]
    fn single_panel_is_straight_ahead() {
        let poses = arc_layout(&[1.0], Vec3::ZERO, 0.0, 2.0, 0.1);
        assert!((poses[0].position - Vec3::new(0.0, 0.0, -2.0)).length() < 1e-5);
    }

    #[test]
    fn panels_face_center() {
        let center = Vec3::new(0.0, 1.6, 0.0);
        for pose in arc_layout(&[1.0, 1.0, 1.0], center, 0.0, 1.5, 0.1) {
            let normal = pose.rotation * Vec3::Z;
            let to_center = (center - pose.position).normalize();
            assert!(normal.dot(to_center) > 0.9999);
        }
    }

    fn panel_ahead() -> PanelGeom {
        PanelGeom {
            pose: Pose {
                position: Vec3::new(0.0, 1.6, -2.0),
                rotation: Quat::IDENTITY,
            },
            size_m: (1.6, 0.9),
            size_px: (1600, 900),
            origin_px: (0, 0),
        }
    }

    #[test]
    fn sub_pose_is_offset_on_the_plane() {
        let p = panel_ahead();
        // A 100x100 px rect at the panel's top-left corner, lifted 2 cm.
        let pose = p.sub_pose((0.0, 0.0), (100.0, 100.0), 0.02);
        let expect = Vec3::new(-0.8 + 0.05, 1.6 + 0.45 - 0.05, -2.0 + 0.02);
        assert!(
            (pose.position - expect).length() < 1e-4,
            "{:?}",
            pose.position
        );
    }

    #[test]
    fn center_ray_hits_panel_center() {
        let cam = Camera::home();
        let ray = cam.ray_through(Vec2::ZERO, 16.0 / 9.0);
        let (t, uv) = panel_ahead().hit(&ray).expect("hit");
        assert!((t - 2.0).abs() < 1e-3, "t = {t}");
        assert!(uv.length() < 1e-4);
        let (x, y) = panel_ahead().surface_point(uv);
        assert!((x - 800.0).abs() < 0.5 && (y - 450.0).abs() < 0.5);
    }

    #[test]
    fn surface_y_is_top_down() {
        let p = panel_ahead();
        let (_, y_top) = p.surface_point(Vec2::new(0.0, 0.5));
        assert!(y_top.abs() < 1e-3);
    }

    #[test]
    fn looking_away_misses() {
        let mut cam = Camera::home();
        cam.look(1500.0, 0.0); // ~180 degrees
        let ray = cam.ray_through(Vec2::ZERO, 1.0);
        assert!(raycast(&[panel_ahead()], &ray).is_none());
    }

    #[test]
    fn walk_forward_follows_yaw() {
        let mut cam = Camera::home();
        cam.yaw = std::f32::consts::FRAC_PI_2; // facing -X
        cam.walk(Vec3::Z, 1.0);
        assert!((cam.position.x + 1.0).abs() < 1e-5);
    }

    #[test]
    fn layout_is_symmetric() {
        let poses = arc_layout(&[1.0, 1.0], Vec3::ZERO, 0.0, 2.0, 0.2);
        assert!((poses[0].position.x + poses[1].position.x).abs() < 1e-5);
    }
}

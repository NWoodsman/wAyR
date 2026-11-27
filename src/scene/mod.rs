//! 3D scene state: view mode, camera, panel placement.
//!
//! World: right-handed, Y up, -Z forward, meters (docs/PLAN.md §1).

use glam::{EulerRot, Mat4, Quat, Vec3};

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

/// Panels side by side on a horizontal arc around `center`, each facing it.
pub fn arc_layout(widths_m: &[f32], center: Vec3, radius: f32, gap: f32) -> Vec<Pose> {
    let total: f32 = widths_m.iter().sum::<f32>() + gap * widths_m.len().saturating_sub(1) as f32;
    // Arc length -> angle; start at the left edge so the group is centered on -Z.
    let mut angle = -(total / radius) / 2.0;
    widths_m
        .iter()
        .map(|w| {
            let half = (w / radius) / 2.0;
            let a = angle + half;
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

    #[test]
    fn single_panel_is_straight_ahead() {
        let poses = arc_layout(&[1.0], Vec3::ZERO, 2.0, 0.1);
        assert!((poses[0].position - Vec3::new(0.0, 0.0, -2.0)).length() < 1e-5);
    }

    #[test]
    fn panels_face_center() {
        let center = Vec3::new(0.0, 1.6, 0.0);
        for pose in arc_layout(&[1.0, 1.0, 1.0], center, 1.5, 0.1) {
            let normal = pose.rotation * Vec3::Z;
            let to_center = (center - pose.position).normalize();
            assert!(normal.dot(to_center) > 0.9999);
        }
    }

    #[test]
    fn layout_is_symmetric() {
        let poses = arc_layout(&[1.0, 1.0], Vec3::ZERO, 2.0, 0.2);
        assert!((poses[0].position.x + poses[1].position.x).abs() < 1e-5);
    }
}

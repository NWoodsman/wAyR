//! Equirectangular environment images (phase 1 background).

use std::path::Path;

use anyhow::{Context, Result};

/// RGBA8, equirectangular: x spans longitude -180°..180° (center = straight ahead, -Z),
/// y spans latitude +90° (top row) .. -90°.
pub struct Panorama {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Largest texture we upload; bigger images are downscaled (common GL_MAX_TEXTURE_SIZE).
const MAX_WIDTH: u32 = 8192;

impl Panorama {
    pub fn load(path: &Path) -> Result<Self> {
        let img = image::open(path)
            .with_context(|| format!("loading panorama {}", path.display()))?
            .to_rgba8();
        let img = if img.width() > MAX_WIDTH {
            let h = img.height() * MAX_WIDTH / img.width();
            tracing::info!(from = img.width(), to = MAX_WIDTH, "downscaling panorama");
            image::imageops::resize(&img, MAX_WIDTH, h, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        Ok(Self {
            width: img.width(),
            height: img.height(),
            rgba: img.into_raw(),
        })
    }

    /// `WAYR_PANORAMA`, else the configured image, else the procedural test environment.
    pub fn from_env_or(configured: Option<&Path>) -> Self {
        let env = std::env::var_os("WAYR_PANORAMA").map(std::path::PathBuf::from);
        if let Some(path) = env.as_deref().or(configured) {
            match Self::load(path) {
                Ok(p) => return p,
                Err(err) => tracing::error!(?err, ?path, "falling back to the test panorama"),
            }
        }
        Self::test_pattern(2048, 1024)
    }

    /// Sky gradient over a gridded ground with colored markers at the four horizon
    /// directions (red = forward -Z, green = right +X, blue = back +Z, yellow = left -X).
    pub fn test_pattern(width: u32, height: u32) -> Self {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        let px_deg = 360.0 / width as f32; // degrees per pixel
        for y in 0..height {
            let lat = (0.5 - (y as f32 + 0.5) / height as f32) * 180.0;
            for x in 0..width {
                let lon = ((x as f32 + 0.5) / width as f32 - 0.5) * 360.0;
                let mut c = if lat >= 0.0 {
                    let t = (lat / 90.0).powf(0.6);
                    mix([0.78, 0.85, 0.92], [0.10, 0.22, 0.50], t)
                } else {
                    let t = (-lat / 90.0).powf(0.5);
                    let mut g = mix([0.30, 0.32, 0.28], [0.10, 0.11, 0.10], t);
                    // Grid every 15° of longitude and 10° of latitude.
                    let on_lon = near_multiple(lon, 15.0, px_deg * 1.2);
                    let on_lat = near_multiple(lat, 10.0, px_deg * 1.2);
                    if on_lon || on_lat {
                        g = mix(g, [0.55, 0.58, 0.52], 0.7);
                    }
                    g
                };
                if lat.abs() < px_deg * 1.5 {
                    c = [0.95, 0.95, 0.9]; // horizon line
                }
                // Direction markers: 6° wide, from the horizon up to 12°.
                if (0.0..12.0).contains(&lat) {
                    for (center, color) in [
                        (0.0, [0.85, 0.15, 0.15]),
                        (90.0, [0.15, 0.7, 0.2]),
                        (180.0, [0.2, 0.35, 0.9]),
                        (-90.0, [0.9, 0.8, 0.15]),
                    ] {
                        let d = angle_diff(lon, center);
                        if d < 3.0 {
                            c = color;
                        }
                    }
                }
                rgba.extend(c.map(|v| (v.clamp(0.0, 1.0) * 255.0) as u8));
                rgba.push(255);
            }
        }
        Self {
            width,
            height,
            rgba,
        }
    }
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

fn near_multiple(v: f32, step: f32, tol: f32) -> bool {
    let r = v.rem_euclid(step);
    r < tol || step - r < tol
}

fn angle_diff(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pattern_size() {
        let p = Panorama::test_pattern(64, 32);
        assert_eq!(p.rgba.len(), 64 * 32 * 4);
    }

    #[test]
    fn forward_marker_is_red() {
        let p = Panorama::test_pattern(720, 360);
        // lon 0 = center column; lat +5° is just above the horizon row.
        let (x, y) = (360, 170);
        let i = ((y * 720 + x) * 4) as usize;
        assert!(p.rgba[i] > 180 && p.rgba[i + 1] < 80);
    }
}

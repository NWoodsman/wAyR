//! Gaussian splat environment (plan §2.8): loading, GPU packing, and back-to-front
//! ordering. Everything here is CPU-side; `render::splat` draws it.
//!
//! Files load on a thread and splats are sorted on another; both report through a
//! calloop channel, which marks the scene dirty so the result is drawn.

mod load;
mod sort;

use std::{
    cell::Cell,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

use glam::{Mat4, Vec3};
use smithay::reexports::calloop::{
    LoopHandle,
    channel::{Event, Sender, channel},
};

pub use sort::SplatOrder;

use crate::state::WayrState;

/// Splats per row of the data texture (two RGBA32UI texels each).
pub const SPLATS_PER_ROW: usize = 1024;
/// `u32`s per splat in `SplatCloud::packed`.
pub const WORDS_PER_SPLAT: usize = 8;

/// Splats in the GPU layout, plus their positions for sorting.
///
/// Per splat, 8 × u32 (two texels):
/// `[x, y, z (f32 bits), rgba8, half2(xx, xy), half2(xz, yy), half2(yz, zz), 0]`,
/// where xx..zz is the 3D covariance in scene units. Color is straight alpha.
pub struct SplatCloud {
    /// Unique per load, so the renderer knows when to re-upload.
    pub id: u64,
    pub positions: Vec<[f32; 3]>,
    pub packed: Vec<u32>,
}

/// One splat read back from `packed` (tests and diagnostics).
#[cfg_attr(not(test), allow(dead_code))]
pub struct PackedSplat {
    pub rgba: [u8; 4],
    pub cov: [f32; 6],
}

impl SplatCloud {
    fn with_capacity(n: usize) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            positions: Vec::with_capacity(n),
            packed: Vec::with_capacity(n * WORDS_PER_SPLAT),
        }
    }

    fn push(&mut self, s: &load::RawSplat) {
        let p = s.position.to_array();
        let rgba = s.rgba.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u32);
        let c = s.covariance();
        let h = |a: f32, b: f32| {
            half::f16::from_f32(a).to_bits() as u32
                | (half::f16::from_f32(b).to_bits() as u32) << 16
        };
        self.positions.push(p);
        self.packed.extend_from_slice(&[
            p[0].to_bits(),
            p[1].to_bits(),
            p[2].to_bits(),
            rgba[0] | rgba[1] << 8 | rgba[2] << 16 | rgba[3] << 24,
            h(c[0], c[1]),
            h(c[2], c[3]),
            h(c[4], c[5]),
            0,
        ]);
    }

    pub fn len(&self) -> usize {
        self.positions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn splat(&self, i: usize) -> PackedSplat {
        let w = &self.packed[i * WORDS_PER_SPLAT..(i + 1) * WORDS_PER_SPLAT];
        let half =
            |u: u32, hi: bool| half::f16::from_bits((u >> if hi { 16 } else { 0 }) as u16).to_f32();
        PackedSplat {
            rgba: w[3].to_le_bytes(),
            cov: [
                half(w[4], false),
                half(w[4], true),
                half(w[5], false),
                half(w[5], true),
                half(w[6], false),
                half(w[6], true),
            ],
        }
    }
}

pub enum SplatEvent {
    Loaded {
        generation: u64,
        path: PathBuf,
        /// The cloud and the file's SHA-256.
        result: Result<(Arc<SplatCloud>, String), String>,
    },
    Sorted(Arc<SplatOrder>),
}

/// What the scene pass needs to draw splats this frame.
#[derive(Clone)]
pub struct SplatDraw {
    pub cloud: Arc<SplatCloud>,
    pub order: Arc<SplatOrder>,
    /// Scene -> world.
    pub model: Mat4,
}

/// Re-sort once the camera has moved this far (meters) from the last sort position.
const RESORT_DISTANCE_M: f32 = 0.01;

/// The loaded scene and its latest order; lives in `WayrState`.
#[derive(Default)]
pub struct SplatEnv {
    events: Option<Sender<SplatEvent>>,
    sorter: Option<mpsc::Sender<sort::SortRequest>>,
    /// The file we want shown (loaded or loading).
    path: Option<PathBuf>,
    /// Bumps on every `set_path`, so stale loads are dropped.
    generation: u64,
    cloud: Option<Arc<SplatCloud>>,
    order: Option<Arc<SplatOrder>>,
    /// (cloud id, camera, model) of the last sort request.
    last_request: Cell<Option<(u64, Vec3, Mat4)>>,
    next_seq: Cell<u64>,
}

impl WayrState {
    /// Start the splat machinery and load the configured scene, if any.
    pub fn start_splats(&mut self, handle: &LoopHandle<'static, WayrState>) {
        let (tx, rx) = channel::<SplatEvent>();
        let res = handle.insert_source(rx, |event, _, state| {
            if let Event::Msg(ev) = event {
                if let Some((path, hash)) = state.splats.handle(ev) {
                    state.scene_loaded(&path, &hash);
                }
                state.scene_dirty = true;
            }
        });
        if let Err(err) = res {
            tracing::error!(?err, "splat events not registered; splats disabled");
            return;
        }
        self.splats.sorter = Some(sort::spawn(tx.clone()));
        self.splats.events = Some(tx);
        let path = self.config.splat_path();
        self.splats.set_path(path);
    }
}

impl SplatEnv {
    /// Show `path` (load it in the background), or nothing. The current scene stays up
    /// until a new one has loaded.
    pub fn set_path(&mut self, path: Option<PathBuf>) {
        if path == self.path {
            return;
        }
        self.generation += 1;
        self.path = path.clone();
        let Some(path) = path else {
            self.cloud = None;
            self.order = None;
            return;
        };
        let Some(events) = self.events.clone() else {
            return;
        };
        let generation = self.generation;
        tracing::info!(?path, "loading splats");
        let spawned = std::thread::Builder::new()
            .name("splat-load".into())
            .spawn(move || {
                let started = std::time::Instant::now();
                let result = load::load(&path)
                    .map(|(cloud, hash)| (Arc::new(cloud), hash))
                    .map_err(|e| format!("{e:#}"));
                if let Ok((cloud, _)) = &result {
                    tracing::info!(
                        ?path,
                        splats = cloud.len(),
                        secs = started.elapsed().as_secs_f32(),
                        "splats loaded"
                    );
                }
                let _ = events.send(SplatEvent::Loaded {
                    generation,
                    path,
                    result,
                });
            });
        if let Err(err) = spawned {
            tracing::error!(?err, "cannot start the splat loader thread");
        }
    }

    /// Apply a loader or sorter event; a newly shown scene returns its path and hash.
    fn handle(&mut self, event: SplatEvent) -> Option<(PathBuf, String)> {
        match event {
            SplatEvent::Loaded {
                generation,
                path,
                result,
            } => {
                if generation != self.generation {
                    return None; // superseded
                }
                match result {
                    Ok((cloud, hash)) => {
                        self.cloud = Some(cloud);
                        self.last_request.set(None);
                        return Some((path, hash));
                    }
                    Err(err) => tracing::error!(?path, "splats: {err}"),
                }
            }
            SplatEvent::Sorted(order) => {
                let current = self.cloud.as_ref().map(|c| c.id);
                let newer = self
                    .order
                    .as_ref()
                    .is_none_or(|o| o.cloud_id != order.cloud_id || o.seq < order.seq);
                if Some(order.cloud_id) == current && newer {
                    self.order = Some(order);
                }
            }
        }
        None
    }

    /// The draw for a camera at `camera` (world), requesting a re-sort if it moved.
    /// `None` until the scene is loaded and sorted once.
    pub fn frame(&self, camera: Vec3, model: Mat4) -> Option<SplatDraw> {
        let cloud = self.cloud.as_ref()?;
        let stale = match self.last_request.get() {
            None => true,
            Some((id, cam, m)) => {
                id != cloud.id || m != model || cam.distance(camera) > RESORT_DISTANCE_M
            }
        };
        if stale && let Some(sorter) = &self.sorter {
            let local = model.inverse().transform_point3(camera);
            let seq = self.next_seq.get() + 1;
            self.next_seq.set(seq);
            let _ = sorter.send(sort::SortRequest {
                cloud: cloud.clone(),
                camera: local.to_array(),
                seq,
            });
            self.last_request.set(Some((cloud.id, camera, model)));
        }
        let order = self.order.as_ref().filter(|o| o.cloud_id == cloud.id)?;
        Some(SplatDraw {
            cloud: cloud.clone(),
            order: order.clone(),
            model,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::config::SplatConfig;
    use glam::Vec3;

    #[test]
    fn default_placement_flips_colmap_scenes_upright() {
        let m = SplatConfig::default().model();
        // Scene -Y (up in COLMAP) -> world +Y; scene +Z (camera forward) -> world -Z.
        assert!(m.transform_vector3(Vec3::NEG_Y).abs_diff_eq(Vec3::Y, 1e-6));
        assert!(m.transform_vector3(Vec3::Z).abs_diff_eq(Vec3::NEG_Z, 1e-6));
    }

    #[test]
    fn origin_lands_on_position() {
        let c = SplatConfig {
            position: [1.0, 2.0, 3.0],
            origin: [5.0, -1.0, 0.5],
            up: [0.1, -0.8, -0.6],
            yaw: 33.0,
            scale: 0.3,
            ..Default::default()
        };
        let m = c.model();
        assert!(
            m.transform_point3(Vec3::from(c.origin))
                .abs_diff_eq(Vec3::new(1.0, 2.0, 3.0), 1e-5)
        );
        let up = m.transform_vector3(Vec3::from(c.up)).normalize();
        assert!(up.abs_diff_eq(Vec3::Y, 1e-5), "{up}");
    }
}

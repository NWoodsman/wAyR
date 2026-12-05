//! Back-to-front ordering of splats on a worker thread.
//!
//! Splats are ordered by **distance from the camera position**, not by depth along the
//! view direction. The order then doesn't change when the camera only turns, so
//! mouselook never needs a re-sort; only moving the camera does. The difference from a
//! view-depth sort is negligible for splats inside the view.

use std::sync::{Arc, mpsc};

use smithay::reexports::calloop::channel::Sender;

use super::{SplatCloud, SplatEvent};

/// Indices of `cloud_id`'s splats, farthest first.
pub struct SplatOrder {
    pub cloud_id: u64,
    pub indices: Vec<u32>,
    /// Bumps with every new order (so the renderer knows when to re-upload).
    pub seq: u64,
}

pub struct SortRequest {
    pub cloud: Arc<SplatCloud>,
    /// Camera position in the cloud's own coordinates.
    pub camera: [f32; 3],
    pub seq: u64,
}

/// Start the worker. It exits when the request sender is dropped.
pub fn spawn(events: Sender<SplatEvent>) -> mpsc::Sender<SortRequest> {
    let (tx, rx) = mpsc::channel::<SortRequest>();
    let spawned = std::thread::Builder::new()
        .name("splat-sort".into())
        .spawn(move || {
            let mut scratch = Scratch::default();
            while let Ok(mut req) = rx.recv() {
                // Only the newest camera position matters.
                while let Ok(newer) = rx.try_recv() {
                    req = newer;
                }
                let started = std::time::Instant::now();
                let indices = back_to_front(&req.cloud.positions, req.camera, &mut scratch);
                tracing::trace!(
                    splats = indices.len(),
                    ms = started.elapsed().as_secs_f32() * 1000.0,
                    "splats sorted"
                );
                let order = SplatOrder {
                    cloud_id: req.cloud.id,
                    indices,
                    seq: req.seq,
                };
                if events.send(SplatEvent::Sorted(Arc::new(order))).is_err() {
                    break;
                }
            }
        });
    if let Err(err) = spawned {
        tracing::error!(?err, "cannot start the splat sort thread");
    }
    tx
}

#[derive(Default)]
pub struct Scratch {
    keys: Vec<u32>,
    keys_tmp: Vec<u32>,
    idx_tmp: Vec<u32>,
    counts: Vec<u32>,
}

/// Exact LSD radix sort (two 16-bit passes) of squared distances, descending.
/// Non-negative floats order like their bit patterns, so `!bits` sorts far to near.
pub fn back_to_front(positions: &[[f32; 3]], cam: [f32; 3], s: &mut Scratch) -> Vec<u32> {
    let n = positions.len();
    s.keys.clear();
    s.keys.extend(positions.iter().map(|p| {
        let (dx, dy, dz) = (p[0] - cam[0], p[1] - cam[1], p[2] - cam[2]);
        let d = dx * dx + dy * dy + dz * dz;
        // NaN positions (bad files) sort last (nearest), so they can't corrupt the rest.
        if d.is_nan() { u32::MAX } else { !d.to_bits() }
    }));
    let mut idx: Vec<u32> = (0..n as u32).collect();
    s.keys_tmp.resize(n, 0);
    s.idx_tmp.resize(n, 0);
    s.counts.resize(1 << 16, 0);

    for shift in [0u32, 16] {
        s.counts.fill(0);
        for &k in &s.keys {
            s.counts[((k >> shift) & 0xffff) as usize] += 1;
        }
        let mut sum = 0;
        for c in s.counts.iter_mut() {
            let here = *c;
            *c = sum;
            sum += here;
        }
        for i in 0..n {
            let k = s.keys[i];
            let slot = &mut s.counts[((k >> shift) & 0xffff) as usize];
            s.keys_tmp[*slot as usize] = k;
            s.idx_tmp[*slot as usize] = idx[i];
            *slot += 1;
        }
        std::mem::swap(&mut s.keys, &mut s.keys_tmp);
        std::mem::swap(&mut idx, &mut s.idx_tmp);
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn farthest_first() {
        let pts = [
            [0.0, 0.0, -1.0],
            [0.0, 0.0, -10.0],
            [3.0, 0.0, 0.0],
            [0.0, 0.0, 0.5],
        ];
        let order = back_to_front(&pts, [0.0; 3], &mut Scratch::default());
        assert_eq!(order, vec![1, 2, 0, 3]);
    }

    #[test]
    fn matches_a_reference_sort() {
        // Deterministic pseudo-random points, some sharing a high key half.
        let mut x = 12345u32;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x as f32 / u32::MAX as f32) * 200.0 - 100.0
        };
        let pts: Vec<[f32; 3]> = (0..5000).map(|_| [rnd(), rnd(), rnd()]).collect();
        let cam = [1.5, -2.0, 0.25];
        let order = back_to_front(&pts, cam, &mut Scratch::default());
        let d = |i: u32| {
            let p = pts[i as usize];
            (p[0] - cam[0]).powi(2) + (p[1] - cam[1]).powi(2) + (p[2] - cam[2]).powi(2)
        };
        assert_eq!(order.len(), pts.len());
        assert!(order.windows(2).all(|w| d(w[0]) >= d(w[1])));
    }

    /// `cargo test --release sort_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn sort_speed() {
        let n = 1_200_000;
        let pts: Vec<[f32; 3]> = (0..n)
            .map(|i| {
                let f = i as f32;
                [
                    (f * 0.618).sin() * 5.0,
                    (f * 0.377).cos() * 3.0,
                    (f * 0.123).sin() * 8.0,
                ]
            })
            .collect();
        let mut s = Scratch::default();
        back_to_front(&pts, [0.0; 3], &mut s);
        let t = std::time::Instant::now();
        for i in 0..10 {
            back_to_front(&pts, [i as f32 * 0.1, 0.0, 0.0], &mut s);
        }
        println!(
            "{n} splats: {:.1} ms per sort",
            t.elapsed().as_secs_f32() * 100.0
        );
    }
}

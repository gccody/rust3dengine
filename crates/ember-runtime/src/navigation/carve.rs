//! Carving rebakes on worker threads.
//!
//! A carving obstacle that moves must rebake the navmesh tiles under its old and new
//! footprint, about 1–3 ms per 64-cell tile. Done in the fixed step, a moving door or a
//! pushed crate stalls every frame it moves. Instead, the navigation step hands the tiles
//! to rayon's thread pool (the pool the animation, skinning and transform passes use)
//! and keeps using the old tiles; the new ones are installed at the start of the next
//! navigation step.
//!
//! Determinism comes from *when* results are installed, not from how fast workers are:
//! every rebake submitted by a step is installed at the start of the following step, in
//! submission order, waiting for it if the worker has not finished (rare in a real game,
//! where rendering and the rest of the frame run in between). A rebake depends only on
//! the obstacles captured at submission and the bake input, so the simulation is the
//! same on every run, on any number of cores.

use std::collections::{BTreeMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, mpsc};

use ember_navigation::{BakeError, NavMeshBuilder, NavTile, Obstacle};
use rayon::prelude::*;

/// The tiles of one layer to rebake.
#[derive(Debug)]
pub(crate) struct CarveTask {
    /// Index of the layer in `Navigation::layers`.
    pub(crate) layer: usize,
    /// The layer's mesh generation when the task was made.
    pub(crate) generation: u64,
    /// The layer's bake input.
    pub(crate) builder: Arc<NavMeshBuilder>,
    /// Tiles to rebake, in grid order.
    pub(crate) coords: Vec<(u32, u32)>,
}

/// What a rebake produced: per layer, `(layer, generation, tiles)`.
#[derive(Debug)]
pub(crate) struct CarveResult {
    seq: u64,
    pub(crate) layers: Vec<(usize, u64, Result<Vec<NavTile>, String>)>,
}

/// Bakes the tasks' tiles with the carving `obstacles` (in parallel on rayon's pool when
/// called from a worker or the main thread alike). Results keep the task and tile order,
/// and the first failing tile in that order decides the error, so failures are
/// deterministic too.
pub(crate) fn bake(tasks: &[CarveTask], obstacles: &[Obstacle]) -> CarveResult {
    let jobs: Vec<(usize, u32, u32)> = tasks
        .iter()
        .enumerate()
        .flat_map(|(t, task)| task.coords.iter().map(move |&(x, z)| (t, x, z)))
        .collect();
    let tiles: Vec<Result<NavTile, BakeError>> = jobs
        .par_iter()
        .map(|&(t, x, z)| tasks[t].builder.bake_tile(x, z, obstacles))
        .collect();
    let mut tiles = tiles.into_iter();
    let layers = tasks
        .iter()
        .map(|task| {
            let baked: Result<Vec<NavTile>, BakeError> =
                tiles.by_ref().take(task.coords.len()).collect();
            (
                task.layer,
                task.generation,
                baked.map_err(|e| e.to_string()),
            )
        })
        .collect();
    CarveResult { seq: 0, layers }
}

/// Rebakes running on worker threads, installed in submission order (see the module
/// docs).
#[derive(Debug)]
pub(crate) struct CarveQueue {
    tx: mpsc::Sender<CarveResult>,
    rx: mpsc::Receiver<CarveResult>,
    next_seq: u64,
    /// Submitted and not yet taken, in order.
    pending: VecDeque<u64>,
    /// Finished results not yet taken.
    ready: BTreeMap<u64, CarveResult>,
}

impl Default for CarveQueue {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            next_seq: 0,
            pending: VecDeque::new(),
            ready: BTreeMap::new(),
        }
    }
}

impl CarveQueue {
    /// Number of submitted rebakes not taken yet.
    pub(crate) fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Starts baking `tasks` on rayon's pool with the carving `obstacles` of this moment.
    pub(crate) fn submit(&mut self, tasks: Vec<CarveTask>, obstacles: Arc<[Obstacle]>) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.pending.push_back(seq);
        let tx = self.tx.clone();
        rayon::spawn(move || {
            // A panic in a worker must not leave the main thread waiting forever (nor
            // abort the process, which is what rayon does with panicking spawns).
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| bake(&tasks, &obstacles)))
                .unwrap_or_else(|_| CarveResult {
                    seq,
                    layers: tasks
                        .iter()
                        .map(|t| {
                            (
                                t.layer,
                                t.generation,
                                Err("the rebake worker panicked".to_string()),
                            )
                        })
                        .collect(),
                });
            // The receiver is gone when the game was reset meanwhile.
            let _ = tx.send(CarveResult { seq, ..result });
        });
    }

    /// Blocks until every submitted rebake has finished.
    pub(crate) fn wait_all(&mut self) {
        while self.pending.iter().any(|s| !self.ready.contains_key(s)) {
            let r = match self.rx.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => {
                    // On one of rayon's threads, run queued work (perhaps this very
                    // rebake) instead of blocking a thread the pool needs.
                    if let Some(rayon::Yield::Executed) = rayon::yield_now() {
                        continue;
                    }
                    match self.rx.recv() {
                        Ok(r) => r,
                        // Unreachable: the queue owns a sender.
                        Err(_) => return,
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => return,
            };
            self.ready.insert(r.seq, r);
        }
    }

    /// Waits for every submitted rebake and returns them in submission order.
    pub(crate) fn take_all(&mut self) -> Vec<CarveResult> {
        self.wait_all();
        let mut out = Vec::with_capacity(self.pending.len());
        while let Some(seq) = self.pending.pop_front() {
            if let Some(r) = self.ready.remove(&seq) {
                out.push(r);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_navigation::glam::Vec3;
    use ember_navigation::{BakeConfig, InputGeometry, ObstacleShape};

    fn builder() -> Arc<NavMeshBuilder> {
        let mut g = InputGeometry::new();
        g.add_quad(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 30.0),
            Vec3::new(30.0, 0.0, 30.0),
            Vec3::new(30.0, 0.0, 0.0),
            1,
        );
        let cfg = BakeConfig {
            tile_size: 32,
            ..BakeConfig::default()
        };
        Arc::new(NavMeshBuilder::new(cfg, g, None).unwrap())
    }

    fn crate_at(x: f32) -> Obstacle {
        Obstacle {
            center: Vec3::new(x, 0.5, 15.0),
            rotation: Default::default(),
            shape: ObstacleShape::Box {
                half_extents: Vec3::splat(1.0),
            },
        }
    }

    #[test]
    fn results_come_back_in_submission_order_and_match_inline_bakes() {
        let b = builder();
        let mut q = CarveQueue::default();
        let mut inline = Vec::new();
        for k in 0..6 {
            let o = crate_at(4.0 + k as f32 * 4.0);
            let coords = b.tiles_touching_any(&[o.aabb()]);
            let task = || CarveTask {
                layer: k,
                generation: 7,
                builder: b.clone(),
                coords: coords.clone(),
            };
            inline.push(bake(&[task()], &[o]));
            q.submit(vec![task()], Arc::from([o]));
        }
        assert_eq!(q.pending(), 6);
        q.wait_all();
        assert_eq!(q.pending(), 6, "waiting does not take the results");
        let got = q.take_all();
        assert_eq!(q.pending(), 0);
        assert_eq!(got.len(), 6);
        for (k, (r, want)) in got.iter().zip(&inline).enumerate() {
            assert_eq!(r.seq, k as u64);
            assert_eq!(r.layers.len(), 1);
            assert_eq!(r.layers[0].0, k);
            assert_eq!(r.layers[0].1, 7);
            assert_eq!(r.layers[0].2, want.layers[0].2);
            assert!(
                r.layers[0]
                    .2
                    .as_ref()
                    .unwrap()
                    .iter()
                    .any(|t| !t.polys.is_empty())
            );
        }
        // Nothing pending: taking returns at once.
        assert!(q.take_all().is_empty());
    }

    #[test]
    fn tiles_are_split_back_into_their_layers() {
        let b = builder();
        let ok = CarveTask {
            layer: 0,
            generation: 0,
            builder: b.clone(),
            coords: vec![(0, 0)],
        };
        // A tile outside the grid bakes as empty rather than failing.
        let outside = CarveTask {
            layer: 1,
            generation: 0,
            builder: b,
            coords: vec![(999, 999)],
        };
        let r = bake(&[ok, outside], &[]);
        assert_eq!(r.layers.len(), 2);
        assert!(r.layers.iter().all(|(_, _, t)| t.is_ok()));
        assert!(r.layers[1].2.as_ref().unwrap()[0].polys.is_empty());
    }
}

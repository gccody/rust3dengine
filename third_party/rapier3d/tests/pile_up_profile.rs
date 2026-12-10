// Added for Ember: see third_party/README.md.
//! Where the first steps of a pile-up spend their time: 500 cylinders spawned into a 0.2 m
//! cube above a floor (the heaviest pile of `projects/physics_tests`, with Ember's position
//! iterations), stepped a few times, printing the pipeline's stage counters for each step.
//! The counters are filled only with the `profiler` feature; build it against the patched
//! parry and with Ember's release profile (see `third_party/README.md`), or the narrow phase
//! is upstream's:
//!
//! ```sh
//! cargo test --release --manifest-path third_party/rapier3d/Cargo.toml \
//!     --features parallel,profiler --test pile_up_profile \
//!     --config 'patch.crates-io.parry3d.path="third_party/parry3d"' \
//!     --config 'profile.release.lto="thin"' --config 'profile.release.codegen-units=1' \
//!     -- --ignored --nocapture
//! ```
//!
//! `PILEUP_RUNS` repeats the pile (default 5), `PILEUP_STEPS` the steps printed per pile
//! (default 3) and `PILEUP_SHAPE` picks `cylinder` (default), `box`, `capsule` or `sphere`.
//! `PILEUP_PILES` spawns that many piles 18 m apart (default 1) of `PILEUP_BODIES` bodies
//! each (default 500), and `PILEUP_SKIP` steps them that many times before measuring: the
//! steady state of `projects/physics_tests`' contact islands (16 piles of 200 bodies) is
//! `PILEUP_PILES=16 PILEUP_BODIES=200 PILEUP_SKIP=60 PILEUP_STEPS=240`. With more than five
//! steps, each run prints the median of every counter instead of each step.
//! `PILEUP_EVENTS=1` enables collision and contact-force events on every collider and collects
//! them like `ember-physics` does (`PILEUP_EVENTS=2`: enabled but not collected).
//! Each run ends with a hash of the bodies' poses, to compare the results of two builds.

use rapier3d::prelude::*;

fn env_or(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn pile() -> PhysicsWorld {
    let mut world = PhysicsWorld::new();
    world.integration_parameters.num_position_iterations = 2;
    world.integration_parameters.position_correction_factor = 0.5;
    world.insert(
        RigidBodyBuilder::fixed().translation(Vector::new(0.0, -0.5, 0.0)),
        ColliderBuilder::cuboid(50.0, 0.5, 50.0),
    );
    let shape = std::env::var("PILEUP_SHAPE").unwrap_or_default();
    let mut seed = 12345u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as Real / 16_777_216.0
    };
    let piles = env_or("PILEUP_PILES", 1);
    let side = (piles as f64).sqrt().ceil() as usize;
    for i in 0..piles * env_or("PILEUP_BODIES", 500) {
        let pile = i % piles;
        let at = Vector::new(
            (pile % side) as Real * 18.0 + rnd() * 0.2,
            7.0 + rnd() * 0.2,
            (pile / side) as Real * 18.0 + rnd() * 0.2,
        );
        let collider = match shape.as_str() {
            "box" => ColliderBuilder::cuboid(0.5, 0.5, 0.5),
            "capsule" => ColliderBuilder::capsule_y(0.5, 0.5),
            "sphere" => ColliderBuilder::ball(0.5),
            _ => ColliderBuilder::cylinder(1.0, 0.5),
        };
        let collider = if std::env::var("PILEUP_EVENTS").is_ok() {
            collider
                .active_events(ActiveEvents::COLLISION_EVENTS | ActiveEvents::CONTACT_FORCE_EVENTS)
        } else {
            collider
        };
        world.insert(
            RigidBodyBuilder::dynamic().translation(at),
            collider.friction(1.0).mass(1.0),
        );
    }
    world
}

#[test]
#[ignore = "performance measurement; run in release with --features parallel,profiler"]
fn first_steps_profile() {
    let runs = env_or("PILEUP_RUNS", 5);
    let steps = env_or("PILEUP_STEPS", 3);
    let skip = env_or("PILEUP_SKIP", 0);
    for run in 0..runs {
        let mut world = pile();
        let events = Events::default();
        for _ in 0..skip {
            world.step_with_events(&(), &events);
        }
        let mut rows = Vec::new();
        for step in 0..steps {
            let t = std::time::Instant::now();
            if std::env::var("PILEUP_EVENTS").is_ok_and(|v| v == "2") {
                world.step();
            } else {
                world.step_with_events(&(), &events);
            }
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let c = &world.physics_pipeline.counters;
            let row = [
                ms,
                c.stages.collision_detection_time.time_ms(),
                c.cd.broad_phase_time.time_ms(),
                c.cd.narrow_phase_time.time_ms(),
                c.stages.island_construction_time.time_ms(),
                c.stages.solver_time.time_ms(),
                c.solver.velocity_assembly_time.time_ms(),
                c.solver.velocity_resolution_time.time_ms(),
                c.stages.update_time.time_ms(),
                c.cd.ncontact_pairs as f64,
                c.solver.nconstraints as f64,
            ];
            if steps <= 5 {
                print_row(&format!("run {run} step {step}"), &row);
            }
            rows.push(row);
        }
        if steps > 5 {
            let median = core::array::from_fn(|i| {
                let mut v: Vec<f64> = rows.iter().map(|r| r[i]).collect();
                v.sort_by(f64::total_cmp);
                v[v.len() / 2]
            });
            print_row(&format!("run {run} medians of {steps} steps"), &median);
        }
        eprintln!("run {run}: poses {:016x}", pose_hash(&world));
    }
}

/// One line of counters: wall time, then the pipeline's stages (ms), pairs and constraints.
fn print_row(label: &str, r: &[f64; 11]) {
    eprintln!(
        "{label}: {:.2} ms | cd {:.2} (bp {:.2}, np {:.2}) | islands {:.2} | \
         solver {:.2} (assembly {:.2}, resolution {:.2}) | update {:.2} | {} pairs, {} constraints",
        r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7], r[8], r[9], r[10],
    );
}

/// FNV-1a over the bits of every body's translation and rotation, in handle order.
fn pose_hash(world: &PhysicsWorld) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for (_, body) in world.bodies.iter() {
        let (t, r) = (body.translation(), body.rotation());
        for v in [t.x, t.y, t.z, r.x, r.y, r.z, r.w] {
            for byte in v.to_bits().to_le_bytes() {
                hash = (hash ^ byte as u64).wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    hash
}

/// Collects events the way `ember-physics` does: every collision event, and an impact only
/// for a pair whose contact force just crossed its threshold.
#[derive(Default)]
struct Events {
    collisions: std::sync::Mutex<Vec<CollisionEvent>>,
    impacts: std::sync::Mutex<Vec<(ColliderHandle, ColliderHandle, Real)>>,
}

impl EventHandler for Events {
    fn handle_collision_event(
        &self,
        _: &RigidBodySet,
        _: &ColliderSet,
        event: CollisionEvent,
        _: Option<&ContactPair>,
    ) {
        self.collisions.lock().unwrap().push(event);
    }

    fn handle_contact_force_event(
        &self,
        dt: Real,
        _: &RigidBodySet,
        _: &ColliderSet,
        pair: &ContactPair,
        total_force_magnitude: Real,
    ) {
        let event = ContactForceEvent::from_contact_pair(dt, pair, total_force_magnitude);
        if event.started {
            let mut impacts = self.impacts.lock().unwrap();
            impacts.push((pair.collider1, pair.collider2, total_force_magnitude));
        }
    }

    fn handle_soft_body_tear_event(&self, _: &SoftBodySet, _: &SoftBodyTearEvent) {}
}

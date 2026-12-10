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
    for _ in 0..500 {
        let at = Vector::new(rnd() * 0.2, 7.0 + rnd() * 0.2, rnd() * 0.2);
        let collider = match shape.as_str() {
            "box" => ColliderBuilder::cuboid(0.5, 0.5, 0.5),
            "capsule" => ColliderBuilder::capsule_y(0.5, 0.5),
            "sphere" => ColliderBuilder::ball(0.5),
            _ => ColliderBuilder::cylinder(1.0, 0.5),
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
    for run in 0..runs {
        let mut world = pile();
        for step in 0..steps {
            let t = std::time::Instant::now();
            world.step();
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let c = &world.physics_pipeline.counters;
            eprintln!(
                "run {run} step {step}: {ms:.1} ms | cd {:.1} (bp {:.1}, np {:.1}) | islands {:.1} | \
                 solver {:.1} (assembly {:.1}, resolution {:.1}) | update {:.1} | {} pairs, {} constraints",
                c.stages.collision_detection_time.time_ms(),
                c.cd.broad_phase_time.time_ms(),
                c.cd.narrow_phase_time.time_ms(),
                c.stages.island_construction_time.time_ms(),
                c.stages.solver_time.time_ms(),
                c.solver.velocity_assembly_time.time_ms(),
                c.solver.velocity_resolution_time.time_ms(),
                c.stages.update_time.time_ms(),
                c.cd.ncontact_pairs,
                c.solver.nconstraints,
            );
        }
        eprintln!("run {run}: poses {:016x}", pose_hash(&world));
    }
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

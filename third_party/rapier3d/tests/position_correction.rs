// Added for Ember: see third_party/README.md.
//! The position pass (`IntegrationParameters::num_position_iterations`) separates bodies
//! spawned into each other in a few steps without throwing them around, leaves scenes
//! without deep penetration bit-for-bit unchanged, and stays deterministic on any number of
//! threads.

use rapier3d::parry::query;
use rapier3d::prelude::*;

/// The position pass as Ember configures it (`ember-physics`).
fn configure(world: &mut PhysicsWorld, iterations: usize) {
    world.integration_parameters.num_position_iterations = iterations;
    world.integration_parameters.position_correction_factor = 0.5;
}

/// `count` bodies of `shape` dropped into a 0.2 m cube (the pile-ups of Ember's
/// `projects/physics_tests`), no gravity.
fn pile(shape: &SharedShape, count: usize, iterations: usize) -> PhysicsWorld {
    let mut world = PhysicsWorld::new();
    world.gravity = Vector::ZERO;
    configure(&mut world, iterations);
    let mut seed = 12345u64;
    let mut rand = || {
        seed = (seed * 1103515245 + 12345) % 2147483648;
        seed as Real / 2147483648.0
    };
    for _ in 0..count {
        let at = Vector::new(rand(), rand(), rand()) * 0.2;
        world.insert(
            RigidBodyBuilder::dynamic().translation(at),
            ColliderBuilder::new(shape.clone()),
        );
    }
    world
}

/// The collider pairs penetrating deeper than `depth`.
fn deep_pairs(world: &PhysicsWorld, depth: Real) -> usize {
    let colliders: Vec<_> = world.colliders.iter().map(|(_, c)| c).collect();
    let mut deep = 0;
    for (i, a) in colliders.iter().enumerate() {
        for b in &colliders[i + 1..] {
            let contact = query::contact(a.position(), a.shape(), b.position(), b.shape(), 0.0);
            if contact.ok().flatten().is_some_and(|c| c.dist < -depth) {
                deep += 1;
            }
        }
    }
    deep
}

fn max_speed(world: &PhysicsWorld) -> Real {
    world
        .bodies
        .iter()
        .map(|(_, b)| b.linvel().length())
        .fold(0.0, Real::max)
}

fn shapes() -> [(&'static str, SharedShape); 5] {
    [
        ("box", SharedShape::cuboid(0.5, 0.5, 0.5)),
        ("ball", SharedShape::ball(0.5)),
        ("capsule", SharedShape::capsule_y(0.5, 0.5)),
        ("cylinder", SharedShape::cylinder(0.5, 0.5)),
        (
            "convex",
            SharedShape::convex_hull(&[
                Vector::new(-0.5, -0.5, -0.5),
                Vector::new(0.5, -0.5, -0.5),
                Vector::new(0.0, -0.5, 0.5),
                Vector::new(0.0, 0.5, 0.0),
            ])
            .unwrap(),
        ),
    ]
}

#[test]
fn deep_overlaps_separate_within_a_few_steps() {
    for (name, shape) in shapes() {
        let mut velocity_only = pile(&shape, 60, 0);
        let mut positions = pile(&shape, 60, 2);
        let slop = positions.integration_parameters.position_correction_slop();
        let start = deep_pairs(&positions, slop);
        assert!(start > 1000, "{name}: {start} deep pairs at the start");
        for _ in 0..3 {
            velocity_only.step();
            positions.step();
        }
        let (slow, fast) = (
            deep_pairs(&velocity_only, slop),
            deep_pairs(&positions, slop),
        );
        assert!(
            fast * 4 < slow,
            "{name}: {fast} deep pairs left with the position pass, {slow} without"
        );
        // The pass moves bodies, it adds no velocity: they leave the pile slower than the
        // velocity correction alone (capped at 3 m/s per contact) throws them.
        let (v_slow, v_fast) = (max_speed(&velocity_only), max_speed(&positions));
        assert!(v_fast < v_slow, "{name}: {v_fast} m/s against {v_slow} m/s");
    }
}

/// A box stack and balls rolling on the ground, all spawned resting, never penetrate deeper
/// than the slop: the pass never runs and the simulation is bit-identical to one without it.
/// (A 10 cm drop already would: it lands at 1.4 m/s, 2.3 cm per 60 Hz step.)
#[test]
fn scenes_without_deep_penetration_are_unchanged() {
    let scene = |iterations: usize| {
        let mut world = PhysicsWorld::new();
        configure(&mut world, iterations);
        let ground = world.insert_body(RigidBodyBuilder::fixed());
        world.insert_collider(ColliderBuilder::cuboid(50.0, 0.1, 50.0), Some(ground));
        for i in 0..10 {
            world.insert(
                RigidBodyBuilder::dynamic().translation(Vector::new(0.0, 0.6 + i as Real, 0.0)),
                ColliderBuilder::cuboid(0.5, 0.5, 0.5),
            );
        }
        for i in 0..20 {
            let x = 3.0 + (i % 5) as Real * 1.5;
            let z = (i / 5) as Real * 1.5;
            world.insert(
                RigidBodyBuilder::dynamic()
                    .translation(Vector::new(x, 0.6, z))
                    .linvel(Vector::new(0.0, 0.0, 1.0 + i as Real * 0.1)),
                ColliderBuilder::ball(0.5),
            );
        }
        for _ in 0..300 {
            world.step();
        }
        world
            .bodies
            .iter()
            .map(|(_, b)| format!("{:?} {:?}", b.translation(), b.rotation()))
            .collect::<Vec<_>>()
    };
    assert_eq!(scene(0), scene(2));
}

/// A pile spawned into the ground: the bodies touching it are anchored (the pass moves the
/// others off them), so none is pushed through the floor.
#[test]
fn piles_spawned_into_the_ground_stay_on_it() {
    for (name, shape) in shapes() {
        let mut world = PhysicsWorld::new();
        configure(&mut world, 2);
        let ground = world.insert_body(RigidBodyBuilder::fixed());
        let corners = [(-50.0, -50.0), (50.0, -50.0), (50.0, 50.0), (-50.0, 50.0)];
        let floor = ColliderBuilder::trimesh(
            corners.map(|(x, z)| Vector::new(x, 0.0, z)).to_vec(),
            vec![[0, 2, 1], [0, 3, 2]],
        )
        .unwrap();
        world.insert_collider(floor, Some(ground));
        let mut seed = 99u64;
        let mut rand = || {
            seed = (seed * 1103515245 + 12345) % 2147483648;
            seed as Real / 2147483648.0
        };
        let mut bodies = Vec::new();
        for _ in 0..100 {
            let at = Vector::new(rand() * 0.4, 0.45 + rand() * 0.2, rand() * 0.4);
            let body = RigidBodyBuilder::dynamic().translation(at);
            bodies.push(world.insert(body, ColliderBuilder::new(shape.clone())).0);
        }
        for _ in 0..120 {
            world.step();
            for body in &bodies {
                let y = world.bodies[*body].translation().y;
                assert!(y > 0.0, "{name}: a body fell through the floor (y = {y})");
            }
        }
    }
}

#[cfg(feature = "parallel")]
#[test]
fn position_pass_is_identical_on_any_number_of_threads() {
    let run = |threads: usize| {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        pool.install(|| {
            let mut results = Vec::new();
            for (_, shape) in shapes() {
                let mut world = pile(&shape, 80, 2);
                world.gravity = Vector::new(0.0, -9.81, 0.0);
                for _ in 0..20 {
                    world.step();
                }
                results.extend(
                    world
                        .bodies
                        .iter()
                        .map(|(_, b)| format!("{:?} {:?}", b.translation(), b.rotation())),
                );
            }
            results
        })
    };
    let one = run(1);
    assert_eq!(one, run(3));
    assert_eq!(one, run(8));
}

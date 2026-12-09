//! Collisions and sub-emitters of the particle simulation.

use ember_core::glam::{Quat, Vec3, Vec4};
use ember_core::particles::{
    CollisionPlane, FloatRange, MAX_COLLISION_QUERIES, MAX_SUB_EMITTER_EVENTS, ParticleBurst,
    ParticleCollision, SubEmitter, SubEmitterTrigger,
};
use ember_core::{Inactive, Transform};

use super::*;
use crate::particle_collisions::ColliderHit;

fn spawn(w: &mut World, at: Vec3, e: ParticleEmitter) -> EntityId {
    let id = w.spawn_named("Emitter");
    w.insert(
        id,
        Transform {
            translation: at,
            ..Transform::default()
        },
    )
    .unwrap();
    w.insert(id, e).unwrap();
    w.update_global_transforms();
    id
}

/// One burst of `n` particles thrown along +Y at `speed` (no spread), living `life` s.
fn thrown(n: u32, speed: f32, life: f32) -> ParticleEmitter {
    ParticleEmitter {
        rate: 0.0,
        looping: false,
        bursts: vec![ParticleBurst {
            count: n,
            ..ParticleBurst::default()
        }],
        lifetime: FloatRange::constant(life),
        speed: FloatRange::constant(speed),
        shape: EmitterShape::Cone {
            angle: 0.0,
            radius: 0.0,
        },
        gravity: Vec3::new(0.0, -10.0, 0.0),
        max_particles: 100_000,
        ..ParticleEmitter::default()
    }
}

fn floor(bounce: f32) -> ParticleCollision {
    ParticleCollision {
        enabled: true,
        colliders: false,
        planes: vec![CollisionPlane::default()],
        radius: 0.1,
        bounce,
        friction: 0.0,
        ..ParticleCollision::default()
    }
}

fn particles(w: &World, id: EntityId) -> Vec<Particle> {
    w.get::<ParticleState>(id).unwrap().particles().to_vec()
}

fn run(sys: &mut ParticleSystem, w: &mut World, frames: u32) {
    for _ in 0..frames {
        sys.update(w, 1.0 / 60.0, 1.0 / 60.0);
    }
}

#[test]
fn particles_land_on_planes_and_bounce() {
    let mut w = World::new();
    let dead = spawn(
        &mut w,
        Vec3::new(0.0, 2.0, 0.0),
        ParticleEmitter {
            collision: floor(0.0),
            ..thrown(5, 0.0, 10.0)
        },
    );
    let bouncy = spawn(
        &mut w,
        Vec3::new(3.0, 2.0, 0.0),
        ParticleEmitter {
            collision: floor(0.8),
            ..thrown(5, 0.0, 10.0)
        },
    );
    let mut sys = ParticleSystem::new();
    // 0.6 s: the fall from 2 m takes 0.63 s, so nothing touched the floor yet.
    run(&mut sys, &mut w, 36);
    let mut peak = 0.0f32;
    for frame in 0..240 {
        run(&mut sys, &mut w, 1);
        for p in particles(&w, dead) {
            assert!(p.position.y >= 0.1, "frame {frame}: {}", p.position);
        }
        let y = particles(&w, bouncy)[0].position.y;
        assert!(y >= 0.1 - 1e-4, "frame {frame}: {y}");
        if frame > 10 && frame < 60 {
            peak = peak.max(y);
        }
    }
    // Dead particles rest on the floor; bouncy ones came back up after the first hit.
    for p in particles(&w, dead) {
        assert!((p.position.y - 0.1).abs() < 0.01, "{}", p.position);
        assert!(p.velocity.length() < 0.2, "{}", p.velocity);
    }
    assert!(peak > 0.8, "bounced back up to {peak}");
}

#[test]
fn hits_can_kill_or_shorten_lives() {
    let mut w = World::new();
    let kill = spawn(
        &mut w,
        Vec3::new(0.0, 1.0, 0.0),
        ParticleEmitter {
            collision: ParticleCollision {
                kill_on_hit: true,
                ..floor(0.5)
            },
            ..thrown(10, 0.0, 10.0)
        },
    );
    let wear = spawn(
        &mut w,
        Vec3::new(3.0, 1.0, 0.0),
        ParticleEmitter {
            collision: ParticleCollision {
                lifetime_loss: 0.25,
                ..floor(1.0)
            },
            ..thrown(10, 0.0, 10.0)
        },
    );
    let mut sys = ParticleSystem::new();
    run(&mut sys, &mut w, 20);
    assert_eq!(status(&w, kill).1, 10, "still falling");
    run(&mut sys, &mut w, 40);
    assert_eq!(status(&w, kill).1, 0, "killed on the floor");
    // A quarter of the life per hit: four hits (one per bounce at full bounce) kill.
    let after_one = particles(&w, wear)[0];
    assert!(after_one.age > 2.5, "{}", after_one.age);
    run(&mut sys, &mut w, 600);
    assert_eq!(status(&w, wear).1, 0, "worn out by the bounces");
}

/// A wall at x = 2 facing -X, standing in for the physics world; counts its queries.
#[derive(Default)]
struct Wall(std::cell::Cell<usize>);

impl ParticleColliders for Wall {
    fn cast(&self, origin: Vec3, dir: Vec3, max: f32, _layers: u32) -> Option<ColliderHit> {
        self.0.set(self.0.get() + 1);
        if dir.x <= 0.0 || origin.x >= 2.0 {
            return None;
        }
        let distance = (2.0 - origin.x) / dir.x;
        (distance <= max).then(|| ColliderHit {
            point: origin + dir * distance,
            normal: Vec3::NEG_X,
            distance,
        })
    }
}

#[test]
fn particles_hit_colliders_in_world_and_local_space() {
    for space in [SimulationSpace::World, SimulationSpace::Local] {
        let mut w = World::new();
        // Thrown along +X (the emitter is turned so its +Y points along +X).
        let id = w.spawn_named("Hose");
        w.insert(
            id,
            Transform {
                rotation: Quat::from_rotation_z(-std::f32::consts::FRAC_PI_2),
                scale: Vec3::splat(2.0),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(
            id,
            ParticleEmitter {
                space,
                gravity: Vec3::ZERO,
                collision: ParticleCollision {
                    enabled: true,
                    radius: 0.1,
                    bounce: 1.0,
                    friction: 0.0,
                    ..ParticleCollision::default()
                },
                ..thrown(3, 4.0, 10.0)
            },
        )
        .unwrap();
        w.update_global_transforms();
        let wall = Wall::default();
        let mut sys = ParticleSystem::new();
        let mut max_x = 0.0f32;
        for _ in 0..90 {
            sys.update_with(&mut w, 1.0 / 60.0, 1.0 / 60.0, Some(&wall));
            let p = particles(&w, id)[0];
            let world_x = match space {
                SimulationSpace::World => p.position.x,
                SimulationSpace::Local => {
                    let g = *w.get::<GlobalTransform>(id).unwrap();
                    g.0.transform_point3(p.position).x
                }
            };
            max_x = max_x.max(world_x);
        }
        assert!(
            max_x < 1.9 + 1e-3,
            "{space:?}: stopped at the wall: {max_x}"
        );
        let p = particles(&w, id)[0];
        let world_vx = match space {
            SimulationSpace::World => p.velocity.x,
            SimulationSpace::Local => {
                let g = *w.get::<GlobalTransform>(id).unwrap();
                g.0.transform_vector3(p.velocity).x
            }
        };
        assert!(
            (world_vx + 4.0).abs() < 1e-3,
            "{space:?}: bounced back: {world_vx}"
        );
        assert!(wall.0.get() > 0, "the colliders were queried");
        // Without colliders (e.g. the editor preview) particles fly through.
        clear(&mut w, id).unwrap();
        burst(&mut w, id, 1).unwrap();
        run(&mut sys, &mut w, 90);
        let p = particles(&w, id)[0];
        let g = *w.get::<GlobalTransform>(id).unwrap();
        let x = match space {
            SimulationSpace::World => p.position.x,
            SimulationSpace::Local => g.0.transform_point3(p.position).x,
        };
        assert!(x > 4.0, "{space:?}: no wall without colliders: {x}");
    }
}

#[test]
fn collider_queries_are_bounded_and_round_robin() {
    let mut w = World::new();
    let n = MAX_COLLISION_QUERIES + 1000;
    let id = spawn(
        &mut w,
        Vec3::ZERO,
        ParticleEmitter {
            gravity: Vec3::ZERO,
            collision: ParticleCollision {
                enabled: true,
                ..ParticleCollision::default()
            },
            ..thrown(n, 1.0, 10.0)
        },
    );
    let wall = Wall::default();
    let mut sys = ParticleSystem::new();
    sys.update_with(&mut w, 1.0 / 60.0, 1.0 / 60.0, Some(&wall));
    assert_eq!(status(&w, id).1, n as usize);
    wall.0.set(0);
    sys.update_with(&mut w, 1.0 / 60.0, 1.0 / 60.0, Some(&wall));
    assert_eq!(wall.0.get(), MAX_COLLISION_QUERIES as usize, "bounded");
    assert_eq!(
        w.get::<ParticleState>(id).unwrap().query_cursor,
        MAX_COLLISION_QUERIES as usize,
        "the next step starts where this one stopped"
    );
    sys.update_with(&mut w, 1.0 / 60.0, 1.0 / 60.0, Some(&wall));
    assert_eq!(
        w.get::<ParticleState>(id).unwrap().query_cursor,
        (2 * MAX_COLLISION_QUERIES) as usize % n as usize
    );
}

/// A firework: a rocket emitter whose particles fire a spark emitter when they die.
fn firework(w: &mut World, trigger: SubEmitterTrigger) -> (EntityId, EntityId) {
    let sparks = spawn(
        w,
        Vec3::new(50.0, 0.0, 0.0),
        ParticleEmitter {
            play_on_start: false,
            rate: 0.0,
            gravity: Vec3::ZERO,
            speed: FloatRange::constant(0.0),
            shape: EmitterShape::Point,
            lifetime: FloatRange::constant(5.0),
            color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            max_particles: 100_000,
            ..ParticleEmitter::default()
        },
    );
    let rocket = spawn(
        w,
        Vec3::ZERO,
        ParticleEmitter {
            color: Vec4::new(1.0, 0.0, 0.0, 1.0),
            sub_emitters: vec![SubEmitter {
                trigger,
                emitter: sparks,
                count: 7,
                inherit_velocity: 1.0,
                inherit_color: true,
            }],
            collision: floor(0.0),
            ..thrown(3, 10.0, 0.5)
        },
    );
    (rocket, sparks)
}

#[test]
fn death_sub_emitters_spawn_where_particles_die() {
    let mut w = World::new();
    let (rocket, sparks) = firework(&mut w, SubEmitterTrigger::Death);
    let mut sys = ParticleSystem::new();
    run(&mut sys, &mut w, 20);
    assert_eq!(status(&w, rocket).1, 3);
    assert_eq!(
        status(&w, sparks),
        (false, 0),
        "the target waits for events"
    );
    let last = particles(&w, rocket)[0];
    run(&mut sys, &mut w, 12);
    assert_eq!(status(&w, rocket).1, 0);
    let spawned = particles(&w, sparks);
    assert_eq!(spawned.len(), 21, "7 per death");
    for p in &spawned {
        // At the rocket (not at the spark emitter 50 m away), moving like it did.
        assert!(p.position.distance(last.position) < 1.5, "{}", p.position);
        assert!(p.velocity.y > 0.0 && p.velocity.y < 10.0, "{}", p.velocity);
        assert_eq!(p.color, Vec4::new(0.5, 0.0, 0.0, 1.0), "colours multiply");
    }
    // Deterministic: the same run gives the same particles.
    let mut w2 = World::new();
    let (_, sparks2) = firework(&mut w2, SubEmitterTrigger::Death);
    let mut sys2 = ParticleSystem::new();
    run(&mut sys2, &mut w2, 32);
    assert_eq!(particles(&w2, sparks2), spawned);
}

#[test]
fn birth_and_collision_sub_emitters() {
    let mut w = World::new();
    let (rocket, sparks) = firework(&mut w, SubEmitterTrigger::Birth);
    let mut sys = ParticleSystem::new();
    run(&mut sys, &mut w, 1);
    assert_eq!(status(&w, rocket).1, 3);
    assert_eq!(status(&w, sparks).1, 21, "fired by the births");

    // Collisions: thrown down onto the floor from 1 m (lives long enough to land).
    let mut w = World::new();
    let (rocket, sparks) = firework(&mut w, SubEmitterTrigger::Collision);
    {
        let mut e = w.get_mut::<ParticleEmitter>(rocket).unwrap();
        e.lifetime = FloatRange::constant(10.0);
        e.speed = FloatRange::constant(0.0);
    }
    w.get_mut::<Transform>(rocket).unwrap().translation.y = 1.0;
    w.update_global_transforms();
    run(&mut sys, &mut w, 20);
    assert_eq!(status(&w, sparks).1, 0, "not landed yet");
    run(&mut sys, &mut w, 20);
    let spawned = particles(&w, sparks);
    assert_eq!(spawned.len(), 21, "one hit each (no bounce)");
    for p in &spawned {
        assert!(p.position.y.abs() < 0.2, "on the floor: {}", p.position);
    }
}

#[test]
fn sub_emitters_skip_inactive_targets_and_stay_bounded() {
    let mut w = World::new();
    let (rocket, sparks) = firework(&mut w, SubEmitterTrigger::Birth);
    w.insert(sparks, Inactive {}).unwrap();
    let mut sys = ParticleSystem::new();
    run(&mut sys, &mut w, 1);
    assert_eq!(status(&w, rocket).1, 3);
    assert_eq!(status(&w, sparks).1, 0, "inactive targets spawn nothing");

    // A huge burst records at most MAX_SUB_EMITTER_EVENTS events per emitter and frame.
    let mut w = World::new();
    let (rocket, sparks) = firework(&mut w, SubEmitterTrigger::Birth);
    {
        let mut e = w.get_mut::<ParticleEmitter>(rocket).unwrap();
        e.bursts[0].count = 5000;
        e.sub_emitters[0].count = 1;
    }
    run(&mut sys, &mut w, 1);
    assert_eq!(status(&w, rocket).1, 5000);
    assert_eq!(status(&w, sparks).1, MAX_SUB_EMITTER_EVENTS);
    // Script bursts fire birth sub-emitters at the next update.
    burst(&mut w, rocket, 10).unwrap();
    assert_eq!(
        w.get::<ParticleState>(rocket)
            .unwrap()
            .pending_events()
            .len(),
        10
    );
    run(&mut sys, &mut w, 1);
    assert_eq!(status(&w, sparks).1, MAX_SUB_EMITTER_EVENTS + 10);
}

#[test]
fn chains_fire_one_hop_per_frame_and_self_targets_stay_bounded() {
    let mut w = World::new();
    let id = spawn(&mut w, Vec3::ZERO, thrown(1, 0.0, 10.0));
    // Every birth spawns two more particles of the same emitter.
    w.get_mut::<ParticleEmitter>(id).unwrap().sub_emitters = vec![SubEmitter {
        trigger: SubEmitterTrigger::Birth,
        emitter: id,
        count: 2,
        ..SubEmitter::default()
    }];
    w.get_mut::<ParticleEmitter>(id).unwrap().max_particles = 50;
    let mut sys = ParticleSystem::new();
    run(&mut sys, &mut w, 1);
    assert_eq!(status(&w, id).1, 3, "one birth, two children this frame");
    run(&mut sys, &mut w, 1);
    assert_eq!(
        status(&w, id).1,
        7,
        "the children's births fire a frame later"
    );
    run(&mut sys, &mut w, 10);
    assert_eq!(status(&w, id).1, 50, "capped by max_particles");
}

#[test]
fn the_preview_does_not_play_sub_emitter_targets() {
    let mut w = World::new();
    let (rocket, sparks) = firework(&mut w, SubEmitterTrigger::Death);
    let mut preview = ParticleSystem::preview();
    preview.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
    assert!(status(&w, rocket).0, "the rocket plays in the preview");
    assert!(!status(&w, sparks).0, "the sparks wait for its events");
}

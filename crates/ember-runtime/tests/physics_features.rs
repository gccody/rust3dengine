//! The physics features through the game loop: render interpolation at
//! display rates above the physics rate, contact and joint-break hooks,
//! character movement from scripts, collision layer configuration and
//! physics diagnostics reaching the engine log.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::physics::render_transform;
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, Collider, ColliderShape, EntityId, MeshCollider, MeshColliderShape, MeshSource,
    RigidBody, Script, Transform, Velocity, World,
};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

fn assets(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn sim_with(
    build: impl FnOnce(&mut World),
    files: &[(&str, &str)],
    settings: &SimulationSettings,
) -> Simulation {
    let mut w = World::new();
    build(&mut w);
    let scene = SceneFile::from_world(&w, "Test", SceneSettings::default());
    Simulation::new(&scene, assets(files), Audio::silent(), settings).unwrap()
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect()
}

fn floor(w: &mut World) -> EntityId {
    let f = w.spawn_named("Floor");
    w.insert(f, Transform::from_translation(Vec3::new(0.0, -0.5, 0.0)))
        .unwrap();
    w.insert(
        f,
        RigidBody {
            body_type: BodyType::Fixed,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        f,
        Collider {
            shape: ColliderShape::Box {
                half_extents: Vec3::new(20.0, 0.5, 20.0),
            },
            ..Collider::default()
        },
    )
    .unwrap();
    f
}

fn ball(w: &mut World, name: &str, at: Vec3) -> EntityId {
    let b = w.spawn_named(name);
    w.insert(b, Transform::from_translation(at)).unwrap();
    w.insert(b, RigidBody::default()).unwrap();
    w.insert(
        b,
        Collider {
            shape: ColliderShape::Sphere { radius: 0.5 },
            ..Collider::default()
        },
    )
    .unwrap();
    b
}

#[test]
fn bodies_are_drawn_smoothly_at_144_hz() {
    let mut sim = sim_with(
        |w| {
            let b = ball(w, "Ball", Vec3::ZERO);
            w.insert(
                b,
                Velocity {
                    linear: Vec3::new(2.0, 0.0, 0.0),
                    angular: Vec3::ZERO,
                },
            )
            .unwrap();
            w.get_mut::<RigidBody>(b).unwrap().gravity_scale = 0.0;
            w.get_mut::<RigidBody>(b).unwrap().can_sleep = false;
            // A camera riding on the ball follows its drawn pose.
            let cam = w.spawn_named("Cam");
            w.insert(cam, Transform::from_translation(Vec3::new(0.0, 1.0, 3.0)))
                .unwrap();
            w.insert(cam, ember_runtime::core::Parent(b)).unwrap();
        },
        &[],
        &SimulationSettings::default(),
    );
    sim.start();
    let b = sim.state.world.find_by_name("Ball").unwrap();
    let cam = sim.state.world.find_by_name("Cam").unwrap();
    let mut drawn = Vec::new();
    let mut simulated = Vec::new();
    for _ in 0..288 {
        sim.frame(1.0 / 144.0);
        let ball_x = render_transform(&sim.state.world, b).translation().x;
        let cam_x = render_transform(&sim.state.world, cam).translation().x;
        assert!(
            (cam_x - ball_x).abs() < 1e-4,
            "the camera rides the drawn ball"
        );
        drawn.push(ball_x);
        simulated.push(sim.state.world.global_transform(b).translation().x);
    }
    let per_frame = 2.0 / 144.0;
    for (i, d) in drawn.windows(2).map(|w| w[1] - w[0]).enumerate().skip(4) {
        assert!((d - per_frame).abs() < 2e-4, "frame {i}: drawn step {d}");
    }
    // The simulated pose (what scripts read) still moves in 60 Hz steps.
    let still = simulated.windows(2).filter(|w| w[0] == w[1]).count();
    assert!(still > 50, "{still}");
    // A teleport shows on the very next frame.
    sim.state
        .world
        .get_mut::<Transform>(b)
        .unwrap()
        .translation
        .x = -50.0;
    sim.frame(1.0 / 144.0);
    let x = render_transform(&sim.state.world, b).translation().x;
    assert!(x < -49.0, "drawn at {x} right after the teleport");
}

const PROBE: &str = r#"
export var contacts: int = 0
export var impulse: float = 0.0
export var normal: vec3 = vec3(0, 0, 0)
export var other: entity
export var breaks: int = 0
fn on_contact(o: entity, point: vec3, n: vec3, i: float) {
    contacts += 1
    impulse = i
    normal = n
    other = o
}
fn on_joint_break(o: entity) { breaks += 1 }
"#;

#[test]
fn contact_and_joint_break_hooks_reach_scripts() {
    let mut sim = sim_with(
        |w| {
            floor(w);
            let b = ball(w, "Ball", Vec3::new(0.0, 2.0, 0.0));
            w.insert(b, Script::new("scripts/probe.spk")).unwrap();
            let hanging = ball(w, "Hanging", Vec3::new(5.0, 4.0, 0.0));
            w.insert(hanging, Script::new("scripts/probe.spk")).unwrap();
            w.insert(
                hanging,
                ember_runtime::core::Joint {
                    kind: ember_runtime::core::JointKind::Fixed,
                    break_force: 1.0,
                    ..ember_runtime::core::Joint::default()
                },
            )
            .unwrap();
        },
        &[("scripts/probe.spk", PROBE)],
        &SimulationSettings::default(),
    );
    sim.start();
    sim.step_frames(90, 1.0 / 60.0);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let b = sim.state.world.find_by_name("Ball").unwrap();
    let floor = sim.state.world.find_by_name("Floor").unwrap();
    let get = |id: EntityId, name: &str| sim.state.script_export(id, name).unwrap();
    assert!(get(b, "contacts").as_int().unwrap() >= 1);
    assert!(get(b, "impulse").as_float().unwrap() > 0.0);
    assert!(
        get(b, "normal").as_vec3().unwrap().y > 0.99,
        "pushed up, away from the floor"
    );
    assert_eq!(get(b, "other"), Value::Entity(floor.0));
    let hanging = sim.state.world.find_by_name("Hanging").unwrap();
    assert_eq!(get(hanging, "breaks"), Value::Int(1));
    assert!(!sim.state.world.has::<ember_runtime::core::Joint>(hanging));
}

const WALKER: &str = r#"
export var moved: float = 0.0
export var grounded: bool = false
fn on_start() {
    self.add_character_controller()
}
fn on_fixed_update(dt: float) {
    let m = self.move_and_slide(vec3(1.5, -5, 0), dt)
    moved += m.x
    grounded = self.is_grounded
}
"#;

#[test]
fn characters_move_from_scripts() {
    let mut sim = sim_with(
        |w| {
            floor(w);
            let c = w.spawn_named("Walker");
            w.insert(c, Transform::from_translation(Vec3::new(0.0, 0.82, 0.0)))
                .unwrap();
            w.insert(
                c,
                Collider {
                    shape: ColliderShape::Capsule {
                        half_height: 0.5,
                        radius: 0.3,
                    },
                    ..Collider::default()
                },
            )
            .unwrap();
            w.insert(c, Script::new("scripts/walker.spk")).unwrap();
        },
        &[("scripts/walker.spk", WALKER)],
        &SimulationSettings::default(),
    );
    sim.start();
    sim.step_frames(60, 1.0 / 60.0);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let c = sim.state.world.find_by_name("Walker").unwrap();
    let x = sim.state.world.get::<Transform>(c).unwrap().translation.x;
    assert!((x - 1.5).abs() < 0.05, "walked to {x}");
    let moved = sim
        .state
        .script_export(c, "moved")
        .unwrap()
        .as_float()
        .unwrap();
    assert!((moved as f32 - x).abs() < 1e-3);
    assert_eq!(
        sim.state.script_export(c, "grounded"),
        Some(Value::Bool(true))
    );
}

#[test]
fn collision_layers_come_from_the_project_settings() {
    let named = SimulationSettings {
        collision_layers: vec!["default".into(), "ghost".into()],
        ..SimulationSettings::default()
    };
    let sim = sim_with(|_| {}, &[], &named);
    assert_eq!(sim.state.collision_layers().bit("ghost"), Ok(2));
    assert!(errors(&sim).is_empty());

    let broken = SimulationSettings {
        collision_layers: vec!["a".into(), "a".into()],
        ..SimulationSettings::default()
    };
    let sim = sim_with(|_| {}, &[], &broken);
    assert_eq!(
        sim.state.collision_layers().names(),
        &["default".to_string()]
    );
    let errs = errors(&sim);
    assert!(
        errs.iter().any(|e| e.contains("collision_layers")),
        "{errs:?}"
    );
}

#[test]
fn physics_problems_are_logged_once() {
    let mut sim = sim_with(
        |w| {
            let e = w.spawn_named("Broken Terrain");
            w.insert(e, Transform::default()).unwrap();
            w.insert(
                e,
                MeshCollider {
                    shape: MeshColliderShape::Heightfield {
                        rows: 2,
                        cols: 2,
                        heights: vec![0.0; 5],
                        size: Vec3::ONE,
                    },
                },
            )
            .unwrap();
            let m = w.spawn_named("Missing Mesh");
            w.insert(m, Transform::default()).unwrap();
            w.insert(
                m,
                MeshCollider {
                    shape: MeshColliderShape::TriMesh {
                        mesh: MeshSource::Gltf {
                            path: "models/missing.glb".into(),
                            node: 0,
                        },
                    },
                },
            )
            .unwrap();
            // Primitive meshes need no asset at all.
            let p = w.spawn_named("Hull");
            w.insert(p, Transform::from_translation(Vec3::new(5.0, 0.0, 0.0)))
                .unwrap();
            w.insert(
                p,
                MeshCollider {
                    shape: MeshColliderShape::ConvexHull {
                        mesh: MeshSource::Primitive(ember_runtime::core::Primitive::Cylinder),
                    },
                },
            )
            .unwrap();
        },
        &[],
        &SimulationSettings::default(),
    );
    sim.start();
    sim.step_frames(30, 1.0 / 60.0);
    let errs = errors(&sim);
    assert_eq!(errs.len(), 2, "{errs:#?}");
    assert!(errs.iter().all(|e| e.starts_with("[physics]")));
    assert!(errs.iter().any(|e| e.contains("needs 4 heights")));
    assert!(errs.iter().any(|e| e.contains("missing.glb")));
    let hull = sim.state.world.find_by_name("Hull").unwrap();
    assert!(sim.state.physics.has_collider(hull));
}

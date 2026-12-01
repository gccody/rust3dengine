//! Navigation through the game loop: a scene with walls and obstacles where scripted
//! agents (moved by transform, character controller and dynamic body) navigate to their
//! targets, played headless; loading a baked asset; links; and the no-navmesh fallback.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, FieldValue, NavAgent,
    NavLink, NavMeshSurface, NavObstacle, NavObstacleShape, RigidBody, Script, Transform, World,
};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const WALKER: &str = r#"
export var target: vec3 = vec3(0, 0, 0)
export var arrived: int = 0
export var accepted: bool = false
export var max_remaining: float = 0.0

fn on_start() {
    accepted = self.set_destination(target)
}

fn on_update(dt: float) {
    max_remaining = math.max(max_remaining, self.remaining_distance())
}

fn on_destination_reached() {
    arrived += 1
}
"#;

fn assets(files: &[(&str, Vec<u8>)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, bytes) in files {
        w.add(p, bytes.clone()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn sim(world: &World, files: &[(&str, Vec<u8>)]) -> Simulation {
    let scene = SceneFile::from_world(world, "Nav", SceneSettings::default());
    let mut s = Simulation::new(
        &scene,
        assets(files),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.start();
    s
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect()
}

fn static_box(w: &mut World, name: &str, center: Vec3, half: Vec3) -> EntityId {
    let e = w.spawn_named(name);
    w.insert(e, Transform::from_translation(center)).unwrap();
    w.insert(
        e,
        RigidBody {
            body_type: BodyType::Fixed,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        e,
        Collider {
            shape: ColliderShape::Box { half_extents: half },
            ..Collider::default()
        },
    )
    .unwrap();
    e
}

fn walker(w: &mut World, name: &str, at: Vec3, target: Vec3) -> EntityId {
    let e = w.spawn_named(name);
    w.insert(e, Transform::from_translation(at)).unwrap();
    w.insert(e, NavAgent::default()).unwrap();
    let mut script = Script::new("scripts/walker.spk");
    script
        .fields
        .insert("target".into(), FieldValue::Vec3(target));
    w.insert(e, script).unwrap();
    e
}

/// A 40 m floor split by a wall with a passage at its north end, plus a carving obstacle
/// in the passage.
fn level() -> (World, Vec<(EntityId, Vec3)>) {
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(20.0, 0.5, 20.0),
    );
    // Wall along x = 0 from z = -20 to z = 10.
    static_box(
        &mut w,
        "Wall",
        Vec3::new(0.0, 1.5, -5.0),
        Vec3::new(0.25, 1.5, 15.0),
    );
    let s = w.spawn_named("NavMesh");
    w.insert(s, Transform::default()).unwrap();
    w.insert(s, NavMeshSurface::default()).unwrap();
    // A carving obstacle (a crate) in the passage, west of the wall's end.
    let crate_ = w.spawn_named("Crate");
    w.insert(
        crate_,
        Transform::from_translation(Vec3::new(-3.0, 0.75, 13.0)),
    )
    .unwrap();
    w.insert(
        crate_,
        NavObstacle {
            shape: NavObstacleShape::Box {
                half_extents: Vec3::new(1.5, 0.75, 1.5),
            },
            ..NavObstacle::default()
        },
    )
    .unwrap();
    let mut agents = Vec::new();
    for i in 0..3 {
        let z = -8.0 + i as f32 * 3.0;
        let target = Vec3::new(8.0, 0.0, z);
        agents.push((
            walker(
                &mut w,
                &format!("Walker {i}"),
                Vec3::new(-8.0, 0.0, z),
                target,
            ),
            target,
        ));
    }
    // A character-controller agent.
    let cc = walker(
        &mut w,
        "Character",
        Vec3::new(-6.0, 1.0, 4.0),
        Vec3::new(6.0, 0.0, 4.0),
    );
    w.insert(
        cc,
        NavAgent {
            base_offset: 1.0,
            ..NavAgent::default()
        },
    )
    .unwrap();
    w.insert(
        cc,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        cc,
        Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.6,
                radius: 0.35,
            },
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(cc, CharacterController::default()).unwrap();
    agents.push((cc, Vec3::new(6.0, 0.0, 4.0)));
    // A dynamic-body agent.
    let dyn_ = walker(
        &mut w,
        "Rolling",
        Vec3::new(-10.0, 1.0, -14.0),
        Vec3::new(10.0, 0.0, -14.0),
    );
    w.insert(
        dyn_,
        NavAgent {
            base_offset: 1.0,
            ..NavAgent::default()
        },
    )
    .unwrap();
    w.insert(
        dyn_,
        RigidBody {
            lock_rotations: true,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        dyn_,
        Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.6,
                radius: 0.35,
            },
            friction: 0.0,
            ..Collider::default()
        },
    )
    .unwrap();
    agents.push((dyn_, Vec3::new(10.0, 0.0, -14.0)));
    (w, agents)
}

fn run_level() -> (Simulation, Vec<(EntityId, Vec3)>, Vec<Vec<Vec3>>) {
    let (w, agents) = level();
    let mut s = sim(&w, &[("scripts/walker.spk", WALKER.as_bytes().to_vec())]);
    assert!(
        s.state.navigation.mesh().is_some(),
        "{:?}",
        s.state.log.entries().collect::<Vec<_>>()
    );
    let mut trails = vec![Vec::new(); agents.len()];
    for _ in 0..60 * 25 {
        s.step_frames(1, 1.0 / 60.0);
        for (k, (id, _)) in agents.iter().enumerate() {
            trails[k].push(s.state.world.global_transform(*id).translation());
        }
    }
    (s, agents, trails)
}

#[test]
fn scripted_agents_navigate_around_walls_and_obstacles() {
    let (s, agents, trails) = run_level();
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert!(
        s.state
            .log
            .entries()
            .any(|e| e.message.contains("baked the navmesh at start")),
        "the fallback bake is announced in the console"
    );
    for ((id, target), trail) in agents.iter().zip(&trails) {
        let name = s.state.world.name(*id);
        let field = |n: &str| s.state.script_export(*id, n);
        assert_eq!(field("accepted"), Some(Value::Bool(true)), "{name}");
        assert_eq!(
            field("arrived"),
            Some(Value::Int(1)),
            "{name} arrives exactly once"
        );
        let p = s.state.world.global_transform(*id).translation();
        let flat = Vec3::new(p.x - target.x, 0.0, p.z - target.z).length();
        assert!(flat < 0.6, "{name} stopped {flat} m from its target at {p}");
        let Some(Value::Float(max_rem)) = field("max_remaining") else {
            panic!("{name}: max_remaining")
        };
        // They had to walk around the wall's end: a detour longer than the straight line.
        let straight = Vec3::new(target.x - trail[0].x, 0.0, target.z - trail[0].z).length();
        assert!(
            max_rem as f32 > straight + 4.0,
            "{name}: remaining {max_rem} vs straight {straight}"
        );
        for q in trail {
            // Never through the wall (half thickness 0.25 + agent radius, with slack).
            assert!(
                !(q.x.abs() < 0.4 && q.z < 9.8),
                "{name} walked through the wall at {q}"
            );
            // Never through the crate.
            let in_crate = (q.x + 3.0).abs() < 1.5 && (q.z - 13.0).abs() < 1.5;
            assert!(!in_crate, "{name} walked through the crate at {q}");
        }
    }
    assert!(!s.state.navigation.crowd().is_empty());
}

#[test]
fn navigation_is_deterministic() {
    let (_, _, a) = run_level();
    let (_, _, b) = run_level();
    assert_eq!(a, b);
}

const NAV_QUERIES: &str = r#"
export var found: int = 0
export var partial: bool = false
export var reachable: bool = false
export var blocked: bool = false
export var length: float = 0.0
export var closest_y: float = -1.0
export var random_ok: bool = false
export var linked: bool = false

fn on_start() {
    let path = nav.find_path(vec3(-3, 0, 0), vec3(3, 0, 0))
    found = path.len()
    partial = nav.last_path_partial()
    reachable = nav.is_reachable(vec3(-3, 0, 0), vec3(3, 0, 0))
    length = nav.path_length(vec3(-3, 0, 0), vec3(3, 0, 0))
    blocked = nav.raycast(vec3(-3, 0, 0), vec3(3, 0, 0))
    closest_y = nav.closest_point(vec3(-3, 2, 0)).y
    let r = nav.random_point()
    random_ok = nav.is_on_mesh(r)
    linked = nav.has_mesh()
}
"#;

#[test]
fn baked_asset_loads_and_links_bridge_gaps() {
    // Two platforms separated by a 2 m gap, joined by a NavLink.
    let mut w = World::new();
    static_box(
        &mut w,
        "West",
        Vec3::new(-4.0, -0.5, 0.0),
        Vec3::new(3.0, 0.5, 3.0),
    );
    static_box(
        &mut w,
        "East",
        Vec3::new(4.0, -0.5, 0.0),
        Vec3::new(3.0, 0.5, 3.0),
    );
    let s_id = w.spawn_named("NavMesh");
    w.insert(s_id, Transform::default()).unwrap();
    let surface = NavMeshSurface {
        baked_path: "navmesh/test.navmesh".into(),
        bake_at_runtime: false,
        ..NavMeshSurface::default()
    };
    w.insert(s_id, surface.clone()).unwrap();
    // Bake through the runtime's own path and store the asset.
    w.update_global_transforms();
    let provider = ember_runtime::physics_meshes::AssetMeshProvider::new(assets(&[]));
    let bake = ember_runtime::navigation::bake_scene(&w, &provider, s_id, &surface).unwrap();
    let bytes = ember_navigation::encode(&bake.mesh);
    let q = w.spawn_named("Queries");
    w.insert(q, Transform::default()).unwrap();
    w.insert(q, Script::new("scripts/q.spk")).unwrap();
    let files = vec![
        ("navmesh/test.navmesh", bytes.clone()),
        ("scripts/q.spk", NAV_QUERIES.as_bytes().to_vec()),
        ("scripts/walker.spk", WALKER.as_bytes().to_vec()),
    ];
    let s = sim(&w, &files);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert!(
        s.state
            .log
            .entries()
            .any(|e| e.message.contains("loaded navmesh navmesh/test.navmesh"))
    );
    let f = |n: &str| s.state.script_export(q, n).unwrap();
    assert_eq!(f("partial"), Value::Bool(true), "the gap is not walkable");
    assert_eq!(f("reachable"), Value::Bool(false));
    assert_eq!(f("blocked"), Value::Bool(true));
    assert_eq!(f("length"), Value::Float(-1.0));
    assert_eq!(f("random_ok"), Value::Bool(true));
    let Value::Float(y) = f("closest_y") else {
        panic!()
    };
    assert!(y.abs() < 0.2, "{y}");
    // Now with a link across the gap, an agent walks over.
    let link = w.spawn_named("Jump");
    w.insert(link, Transform::from_translation(Vec3::new(0.0, 0.0, 0.0)))
        .unwrap();
    w.insert(
        link,
        NavLink {
            start: Vec3::new(-1.3, 0.0, 0.0),
            end: Vec3::new(1.3, 0.0, 0.0),
            bidirectional: false,
            ..NavLink::default()
        },
    )
    .unwrap();
    let a = walker(
        &mut w,
        "Jumper",
        Vec3::new(-5.0, 0.0, 1.0),
        Vec3::new(5.0, 0.0, -1.0),
    );
    let mut s = sim(&w, &files);
    assert_eq!(
        s.state.script_export(q, "reachable"),
        Some(Value::Bool(true))
    );
    s.step_frames(60 * 8, 1.0 / 60.0);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert_eq!(s.state.script_export(a, "arrived"), Some(Value::Int(1)));
    let p = s.state.world.global_transform(a).translation();
    assert!(p.distance(Vec3::new(5.0, 0.0, -1.0)) < 0.6, "{p}");
    // A damaged asset is reported and, without bake_at_runtime, navigation is off.
    let mut broken = bytes;
    broken.truncate(broken.len() / 2);
    let files = vec![
        ("navmesh/test.navmesh", broken),
        ("scripts/q.spk", NAV_QUERIES.as_bytes().to_vec()),
    ];
    let s = sim(&w, &files);
    assert!(s.state.navigation.mesh().is_none());
    assert!(
        s.state
            .log
            .entries()
            .any(|e| e.message.contains("cannot load the navmesh"))
    );
    assert_eq!(s.state.script_export(q, "found"), Some(Value::Int(0)));
    assert_eq!(s.state.script_export(q, "linked"), Some(Value::Bool(false)));
}

#[test]
fn inactive_entities_are_not_baked_and_inactive_agents_pause() {
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(10.0, 0.5, 4.0),
    );
    // An inactive wall across the floor: not baked, so the way is open.
    let wall = static_box(
        &mut w,
        "Hidden Wall",
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.25, 1.0, 4.5),
    );
    w.set_active(wall, false).unwrap();
    let s_id = w.spawn_named("NavMesh");
    w.insert(s_id, Transform::default()).unwrap();
    w.insert(s_id, NavMeshSurface::default()).unwrap();
    let a = walker(
        &mut w,
        "Sleeper",
        Vec3::new(-7.0, 0.0, 0.0),
        Vec3::new(7.0, 0.0, 0.0),
    );
    let mut s = sim(&w, &[("scripts/walker.spk", WALKER.as_bytes().to_vec())]);
    s.step_frames(30, 1.0 / 60.0);
    let filter = ember_navigation::QueryFilter::default();
    let mesh = s.state.navigation.mesh().unwrap();
    let mut q = ember_navigation::NavQuery::default();
    let p = q
        .find_path(
            mesh,
            Vec3::new(-7.0, 0.0, 0.0),
            Vec3::new(7.0, 0.0, 0.0),
            Vec3::ONE,
            &filter,
        )
        .unwrap();
    assert!(!p.partial && p.points.len() == 2, "{:?}", p.points);
    // Deactivate the agent mid-walk: it stops and leaves the crowd...
    s.state.world.set_active(a, false).unwrap();
    s.step_frames(2, 1.0 / 60.0);
    let paused_at = s.state.world.global_transform(a).translation();
    assert!(paused_at.x > -7.0, "it had started walking");
    s.step_frames(60, 1.0 / 60.0);
    assert_eq!(s.state.world.global_transform(a).translation(), paused_at);
    assert!(s.state.navigation.agent(a).is_none());
    // ...and resumes towards the same destination when reactivated.
    s.state.world.set_active(a, true).unwrap();
    s.step_frames(60 * 6, 1.0 / 60.0);
    let end = s.state.world.global_transform(a).translation();
    assert!(end.distance(Vec3::new(7.0, 0.0, 0.0)) < 0.6, "{end}");
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn without_a_surface_navigation_is_inert() {
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(5.0, 0.5, 5.0),
    );
    let a = walker(&mut w, "Lost", Vec3::ZERO, Vec3::new(3.0, 0.0, 0.0));
    let mut s = sim(&w, &[("scripts/walker.spk", WALKER.as_bytes().to_vec())]);
    s.step_frames(30, 1.0 / 60.0);
    assert!(errors(&s).is_empty());
    assert_eq!(
        s.state.script_export(a, "accepted"),
        Some(Value::Bool(false))
    );
    assert_eq!(s.state.world.global_transform(a).translation(), Vec3::ZERO);
}

#[test]
fn moving_a_carving_obstacle_reroutes_agents() {
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(10.0, 0.5, 4.0),
    );
    let s_id = w.spawn_named("NavMesh");
    w.insert(s_id, Transform::default()).unwrap();
    w.insert(s_id, NavMeshSurface::default()).unwrap();
    let door = w.spawn_named("Door");
    // A door fully blocking the corridor at x = 0.
    w.insert(door, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
        .unwrap();
    w.insert(
        door,
        NavObstacle {
            shape: NavObstacleShape::Box {
                half_extents: Vec3::new(0.3, 1.0, 4.5),
            },
            ..NavObstacle::default()
        },
    )
    .unwrap();
    let a = walker(
        &mut w,
        "Walker",
        Vec3::new(-7.0, 0.0, 0.0),
        Vec3::new(7.0, 0.0, 0.0),
    );
    let mut s = sim(&w, &[("scripts/walker.spk", WALKER.as_bytes().to_vec())]);
    s.step_frames(60 * 3, 1.0 / 60.0);
    let p = s.state.world.global_transform(a).translation();
    assert!(p.x < -0.5, "the closed door blocks the way: {p}");
    assert!(s.state.navigation.agent(a).unwrap().is_partial());
    // Open the door (move it away): the tiles are rebaked and the agent continues.
    s.state
        .world
        .get_mut::<Transform>(door)
        .unwrap()
        .translation = Vec3::new(0.0, 1.0, 30.0);
    s.state.world.get_mut::<Transform>(door).unwrap().rotation = Quat::IDENTITY;
    s.step_frames(60 * 6, 1.0 / 60.0);
    let p = s.state.world.global_transform(a).translation();
    assert!(p.distance(Vec3::new(7.0, 0.0, 0.0)) < 0.6, "{p}");
    assert_eq!(s.state.script_export(a, "arrived"), Some(Value::Int(1)));
}

/// Bake timings of the sandbox scene (its navigation lab, as configured, and the whole
/// scene without bounds). Run with
/// `cargo test --release -p ember-runtime --test navigation -- --ignored --nocapture`.
#[test]
#[ignore = "timing run"]
fn sandbox_bake_timings() {
    use ember_runtime::core::assets::FsAssetSource;
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let text = assets.read_string("scenes/main.scene.ron").unwrap();
    let mut world = SceneFile::from_ron(&text).unwrap().to_world().unwrap();
    world.update_global_transforms();
    let provider = ember_runtime::physics_meshes::AssetMeshProvider::new(assets.clone());
    let (id, surface) = ember_runtime::navigation::surface_entity(&world).unwrap();
    for (label, s) in [
        ("navigation lab (scene bounds)", surface.clone()),
        (
            "whole sandbox (no bounds)",
            NavMeshSurface {
                bounds: Vec3::ZERO,
                ..surface.clone()
            },
        ),
    ] {
        // Warm the mesh cache once, then time.
        let _ = ember_runtime::navigation::bake_scene(&world, &provider, id, &s).unwrap();
        let t = std::time::Instant::now();
        let bake = ember_runtime::navigation::bake_scene(&world, &provider, id, &s).unwrap();
        eprintln!(
            "{label}: {} entities, {} triangles -> {} polygons in {} tiles; collect {:.2} ms, bake {:.2} ms, total {:.2} ms",
            bake.entities,
            bake.stats.input_triangles,
            bake.stats.polys,
            bake.stats.tiles,
            bake.collect_ms,
            bake.stats.millis,
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
}

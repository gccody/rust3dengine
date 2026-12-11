//! Navigation through the game loop: a scene with walls and obstacles where scripted
//! agents (moved by transform, character controller and dynamic body) navigate to their
//! targets, played headless; loading a baked asset; links; and the no-navmesh fallback.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, FieldValue, NavAgent,
    NavArea, NavAreaShape, NavLink, NavLinkKind, NavMeshSurface, NavObstacle, NavObstacleShape,
    RigidBody, Script, Transform, World,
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
    // Open the door (move it away): the tiles are rebaked on a worker while the old ones
    // stay in use, installed at the next step, and the agent continues.
    s.state
        .world
        .get_mut::<Transform>(door)
        .unwrap()
        .translation = Vec3::new(0.0, 1.0, 30.0);
    s.state.world.get_mut::<Transform>(door).unwrap().rotation = Quat::IDENTITY;
    let version = s.state.navigation.mesh().unwrap().version();
    s.step_frames(1, 1.0 / 60.0);
    assert_eq!(s.state.navigation.carving_pending(), 1);
    assert_eq!(
        s.state.navigation.mesh().unwrap().version(),
        version,
        "the old tiles stay until the rebake is installed"
    );
    s.state.navigation.wait_for_carving();
    assert_eq!(
        s.state.navigation.mesh().unwrap().version(),
        version,
        "finished rebakes wait for the next step"
    );
    s.step_frames(1, 1.0 / 60.0);
    assert_eq!(s.state.navigation.carving_pending(), 0);
    assert!(s.state.navigation.mesh().unwrap().version() > version);
    s.step_frames(60 * 6, 1.0 / 60.0);
    let p = s.state.world.global_transform(a).translation();
    assert!(p.distance(Vec3::new(7.0, 0.0, 0.0)) < 0.6, "{p}");
    assert_eq!(s.state.script_export(a, "arrived"), Some(Value::Int(1)));
}

/// A door that opens and closes every half second while agents walk past it: the rebakes
/// run on workers, and the walk is identical on every run.
fn swinging_door_run() -> Vec<Vec3> {
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(12.0, 0.5, 6.0),
    );
    let s_id = w.spawn_named("NavMesh");
    w.insert(s_id, Transform::default()).unwrap();
    w.insert(s_id, NavMeshSurface::default()).unwrap();
    let door = w.spawn_named("Door");
    w.insert(door, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
        .unwrap();
    w.insert(
        door,
        NavObstacle {
            shape: NavObstacleShape::Box {
                half_extents: Vec3::new(0.3, 1.0, 2.0),
            },
            ..NavObstacle::default()
        },
    )
    .unwrap();
    let agents: Vec<EntityId> = (0..4)
        .map(|i| {
            let z = -3.0 + i as f32 * 2.0;
            walker(
                &mut w,
                "Walker",
                Vec3::new(-10.0, 0.0, z),
                Vec3::new(10.0, 0.0, -z),
            )
        })
        .collect();
    let mut s = sim(&w, &[("scripts/walker.spk", WALKER.as_bytes().to_vec())]);
    let mut trail = Vec::new();
    for k in 0..60 * 14 {
        // It swings for four seconds, then stays open.
        if k % 30 == 0 && k <= 60 * 4 {
            let z = if (k / 30) % 2 == 0 { 3.5 } else { 0.0 };
            s.state
                .world
                .get_mut::<Transform>(door)
                .unwrap()
                .translation = Vec3::new(0.0, 1.0, z);
        }
        s.step_frames(1, 1.0 / 60.0);
        trail.extend(
            agents
                .iter()
                .map(|a| s.state.world.global_transform(*a).translation()),
        );
    }
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    for a in &agents {
        assert_eq!(s.state.script_export(*a, "arrived"), Some(Value::Int(1)));
    }
    trail
}

#[test]
fn carving_on_workers_is_deterministic() {
    assert_eq!(swinging_door_run(), swinging_door_run());
}

const JUMPER: &str = r#"
export var target: vec3 = vec3(0, 0, 0)
export var arrived: int = 0
export var kind: str = ""
export var top: float = -100.0
export var progress: float = -1.0
export var idle_kind: str = "unset"

fn on_start() {
    self.set_destination(target)
    idle_kind = self.nav_link_kind()
}

fn on_fixed_update(dt: float) {
    if self.is_on_nav_link() {
        kind = self.nav_link_kind()
        progress = math.max(progress, self.nav_link_progress())
        top = math.max(top, self.world_position.y)
    }
}

fn on_destination_reached() {
    arrived += 1
}
"#;

#[test]
fn agents_jump_gaps_along_the_arc_of_jump_links() {
    // Two platforms 3 m apart; the east one 1 m higher. A jump link with a 1.5 m arc.
    let mut w = World::new();
    static_box(
        &mut w,
        "West",
        Vec3::new(-5.0, -0.5, 0.0),
        Vec3::new(3.5, 0.5, 3.0),
    );
    static_box(
        &mut w,
        "East",
        Vec3::new(5.0, 0.5, 0.0),
        Vec3::new(3.5, 0.5, 3.0),
    );
    let s_id = w.spawn_named("NavMesh");
    w.insert(s_id, Transform::default()).unwrap();
    w.insert(s_id, NavMeshSurface::default()).unwrap();
    let link = w.spawn_named("Jump");
    w.insert(link, Transform::default()).unwrap();
    w.insert(
        link,
        NavLink {
            start: Vec3::new(-1.8, 0.0, 0.0),
            end: Vec3::new(1.8, 1.0, 0.0),
            kind: NavLinkKind::Jump,
            jump_height: 1.5,
            bidirectional: false,
            ..NavLink::default()
        },
    )
    .unwrap();
    let a = w.spawn_named("Jumper");
    w.insert(a, Transform::from_translation(Vec3::new(-6.0, 0.0, 0.0)))
        .unwrap();
    w.insert(a, NavAgent::default()).unwrap();
    let mut script = Script::new("scripts/jumper.spk");
    script
        .fields
        .insert("target".into(), FieldValue::Vec3(Vec3::new(6.0, 1.0, 0.0)));
    w.insert(a, script).unwrap();
    let q = w.spawn_named("Queries");
    w.insert(q, Transform::default()).unwrap();
    w.insert(q, Script::new("scripts/q.spk")).unwrap();
    let mut s = sim(
        &w,
        &[
            ("scripts/jumper.spk", JUMPER.as_bytes().to_vec()),
            ("scripts/q.spk", NAV_QUERIES.as_bytes().to_vec()),
        ],
    );
    s.step_frames(60 * 8, 1.0 / 60.0);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    let f = |n: &str| s.state.script_export(a, n).unwrap();
    assert_eq!(f("arrived"), Value::Int(1));
    assert_eq!(f("idle_kind"), Value::str(""));
    assert_eq!(f("kind"), Value::str("jump"));
    let Value::Float(top) = f("top") else {
        panic!()
    };
    // The apex is 1.5 m above the higher end (y = 1), sampled at 60 Hz.
    assert!((top - 2.5).abs() < 0.15, "apex {top}");
    let Value::Float(progress) = f("progress") else {
        panic!()
    };
    assert!(progress > 0.8 && progress <= 1.0, "{progress}");
    let p = s.state.world.global_transform(a).translation();
    assert!(p.distance(Vec3::new(6.0, 1.0, 0.0)) < 0.6, "{p}");
    // Path queries count the arc: longer than the straight line through the gap.
    let mesh = s.state.navigation.mesh().unwrap();
    let path = ember_navigation::NavQuery::default()
        .find_path(
            mesh,
            Vec3::new(-6.0, 0.0, 0.0),
            Vec3::new(6.0, 1.0, 0.0),
            Vec3::ONE,
            &ember_navigation::QueryFilter::default(),
        )
        .unwrap();
    assert!(!path.partial);
    assert!(path.length_on(mesh) > path.length() + 0.5);
}

const AGENT_TYPES: &str = r#"
export var types: int = 0
export var has_big: bool = false
export var has_huge: bool = false
export var small_len: float = 0.0
export var big_len: float = 0.0
export var big_gap_reachable: bool = true
export var small_gap_reachable: bool = false
export var big_closest_z: float = 0.0

fn on_start() {
    let t = nav.agent_types()
    types = t.len()
    has_big = nav.has_mesh_for(1)
    has_huge = nav.has_mesh_for(7)
    small_len = nav.path_length(vec3(-6, 0, -3), vec3(6, 0, -3))
    big_len = nav.path_length_for(1, vec3(-6, 0, -3), vec3(6, 0, -3))
    small_gap_reachable = nav.is_reachable_for(0, vec3(-6, 0, -3), vec3(6, 0, -3))
    big_gap_reachable = nav.is_reachable_for(1, vec3(-6, 0, -3), vec3(6, 0, -3))
    big_closest_z = nav.closest_point_for(1, vec3(0, 0, -3)).z
    let p = nav.find_path_for(1, vec3(-6, 0, 3), vec3(6, 0, 3))
    if p.len() < 2 {
        types = -1
    }
}
"#;

#[test]
fn each_agent_type_walks_its_own_navmesh() {
    // A wall across the floor with a 1.2 m doorway at z = -3 and a 4 m opening at z = 3..7.
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(10.0, 0.5, 8.0),
    );
    static_box(
        &mut w,
        "Wall South",
        Vec3::new(0.0, 1.0, -6.0),
        Vec3::new(0.25, 1.0, 2.4),
    );
    static_box(
        &mut w,
        "Wall Middle",
        Vec3::new(0.0, 1.0, -0.2),
        Vec3::new(0.25, 1.0, 2.2),
    );
    let small = w.spawn_named("NavMesh Small");
    w.insert(small, Transform::default()).unwrap();
    w.insert(small, NavMeshSurface::default()).unwrap();
    let big = w.spawn_named("NavMesh Big");
    w.insert(big, Transform::default()).unwrap();
    w.insert(
        big,
        NavMeshSurface {
            agent_type: 1,
            agent_radius: 1.0,
            ..NavMeshSurface::default()
        },
    )
    .unwrap();
    // A second surface for type 1 is ignored (the lowest id wins).
    let dup = w.spawn_named("NavMesh Dup");
    w.insert(dup, Transform::default()).unwrap();
    w.insert(
        dup,
        NavMeshSurface {
            agent_type: 1,
            agent_radius: 0.2,
            ..NavMeshSurface::default()
        },
    )
    .unwrap();
    let q = w.spawn_named("Queries");
    w.insert(q, Transform::default()).unwrap();
    w.insert(q, Script::new("scripts/types.spk")).unwrap();
    // The small agent takes the doorway, the big one the wide opening; an agent of a type
    // without a mesh walks on the default one.
    let small_agent = walker(
        &mut w,
        "Small",
        Vec3::new(-6.0, 0.0, -3.0),
        Vec3::new(6.0, 0.0, -3.0),
    );
    let big_agent = walker(
        &mut w,
        "Big",
        Vec3::new(-6.0, 0.0, -3.5),
        Vec3::new(6.0, 0.0, -3.5),
    );
    w.insert(
        big_agent,
        NavAgent {
            agent_type: 1,
            radius: 1.0,
            ..NavAgent::default()
        },
    )
    .unwrap();
    let stray = walker(
        &mut w,
        "Stray",
        Vec3::new(-6.0, 0.0, 6.0),
        Vec3::new(6.0, 0.0, 6.0),
    );
    w.insert(
        stray,
        NavAgent {
            agent_type: 9,
            ..NavAgent::default()
        },
    )
    .unwrap();
    let mut s = sim(
        &w,
        &[
            ("scripts/walker.spk", WALKER.as_bytes().to_vec()),
            ("scripts/types.spk", AGENT_TYPES.as_bytes().to_vec()),
        ],
    );
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    let warnings: Vec<String> = s
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Warn)
        .map(|e| e.message.clone())
        .collect();
    assert!(
        warnings
            .iter()
            .any(|m| m.contains(&format!("entity {dup}'s nav_mesh_surface is ignored"))),
        "{warnings:?}"
    );
    assert_eq!(s.state.navigation.agent_types().collect::<Vec<_>>(), [0, 1]);
    assert_eq!(s.state.navigation.mesh_for(1).unwrap().agent_type(), 1);
    assert_eq!(
        s.state
            .navigation
            .mesh_for(1)
            .unwrap()
            .config()
            .agent_radius,
        1.0
    );
    let f = |n: &str| s.state.script_export(q, n).unwrap();
    assert_eq!(f("types"), Value::Int(2));
    assert_eq!(f("has_big"), Value::Bool(true));
    assert_eq!(f("has_huge"), Value::Bool(false));
    assert_eq!(f("small_gap_reachable"), Value::Bool(true));
    assert_eq!(f("big_gap_reachable"), Value::Bool(true));
    let (Value::Float(small_len), Value::Float(big_len)) = (f("small_len"), f("big_len")) else {
        panic!()
    };
    assert!(
        big_len > small_len + 4.0,
        "the big agent detours: {big_len} vs {small_len}"
    );
    let Value::Float(z) = f("big_closest_z") else {
        panic!()
    };
    assert!(z.abs() > 1.0, "the doorway is not on the big mesh: {z}");
    let mut big_min_x_in_doorway = f32::MAX;
    for _ in 0..60 * 12 {
        s.step_frames(1, 1.0 / 60.0);
        let p = s.state.world.global_transform(big_agent).translation();
        if p.z < -1.0 && p.x.abs() < 0.5 {
            big_min_x_in_doorway = big_min_x_in_doorway.min(p.x);
        }
    }
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    for a in [small_agent, big_agent, stray] {
        assert_eq!(
            s.state.script_export(a, "arrived"),
            Some(Value::Int(1)),
            "{}",
            s.state.world.name(a)
        );
    }
    assert_eq!(
        big_min_x_in_doorway,
        f32::MAX,
        "the big agent never squeezed through the doorway"
    );
    let Some(Value::Float(rem)) = s.state.script_export(small_agent, "max_remaining") else {
        panic!()
    };
    assert!(rem < 14.0, "the small agent took the doorway: {rem}");
    assert!(
        s.state
            .log
            .entries()
            .any(|e| e.message.contains("no navmesh for agent type 9")),
        "the missing type is reported"
    );
}

#[test]
fn version_1_assets_load_and_other_agent_types_are_rebaked() {
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(6.0, 0.5, 6.0),
    );
    let s_id = w.spawn_named("NavMesh");
    w.insert(s_id, Transform::default()).unwrap();
    let surface = NavMeshSurface {
        baked_path: "navmesh/old.navmesh".into(),
        bake_at_runtime: false,
        ..NavMeshSurface::default()
    };
    w.insert(s_id, surface.clone()).unwrap();
    w.update_global_transforms();
    let provider = ember_runtime::physics_meshes::AssetMeshProvider::new(assets(&[]));
    let bake = ember_runtime::navigation::bake_scene(&w, &provider, s_id, &surface).unwrap();
    let v2 = ember_navigation::encode(&bake.mesh);
    // The same mesh in format version 1 (no agent type after the version).
    let mut v1 = v2[..12].to_vec();
    v1[8..12].copy_from_slice(&1u32.to_le_bytes());
    v1.extend_from_slice(&v2[16..v2.len() - 8]);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in &v1 {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    v1.extend_from_slice(&h.to_le_bytes());
    let s = sim(&w, &[("navmesh/old.navmesh", v1.clone())]);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    let mesh = s
        .state
        .navigation
        .mesh()
        .expect("the version 1 asset loads");
    assert_eq!(mesh.poly_count(), bake.mesh.poly_count());
    assert!(s.state.navigation.status().starts_with("loaded"));
    // A surface of another agent type does not take an asset baked for type 0: it is
    // rebaked at start (bake_at_runtime) with a warning.
    w.insert(
        s_id,
        NavMeshSurface {
            agent_type: 2,
            bake_at_runtime: true,
            ..surface
        },
    )
    .unwrap();
    let s = sim(&w, &[("navmesh/old.navmesh", v1)]);
    assert!(
        s.state
            .log
            .entries()
            .any(|e| e.message.contains("baked for agent type 0")),
    );
    assert_eq!(s.state.navigation.agent_types().collect::<Vec<_>>(), [2]);
    assert!(s.state.navigation.mesh_for(0).is_none());
    assert_eq!(s.state.navigation.status(), "baked at start");
}

/// Bake timings of the sandbox scene (its bounds as configured, fitted to the level, and
/// the whole scene without bounds). Run with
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
        ("sandbox level (scene bounds)", surface.clone()),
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

/// Main-thread cost of a navigation step while a carving obstacle moves every step (it
/// crosses its threshold each time, so tiles are rebaked), against the same scene with
/// the obstacle at rest. Run with
/// `cargo test --release -p ember-runtime --test navigation -- --ignored --nocapture`.
#[test]
#[ignore = "timing run"]
fn carving_frame_cost() {
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(30.0, 0.5, 30.0),
    );
    for i in 0..6 {
        let x = -20.0 + i as f32 * 8.0;
        static_box(
            &mut w,
            "Pillar",
            Vec3::new(x, 1.0, 10.0),
            Vec3::new(1.0, 1.0, 1.0),
        );
    }
    let s_id = w.spawn_named("NavMesh");
    w.insert(s_id, Transform::default()).unwrap();
    w.insert(s_id, NavMeshSurface::default()).unwrap();
    let door = w.spawn_named("Mover");
    w.insert(door, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
        .unwrap();
    w.insert(
        door,
        NavObstacle {
            shape: NavObstacleShape::Box {
                half_extents: Vec3::new(1.5, 1.0, 1.5),
            },
            ..NavObstacle::default()
        },
    )
    .unwrap();
    for i in 0..8 {
        let z = -20.0 + i as f32 * 5.0;
        walker(
            &mut w,
            "Walker",
            Vec3::new(-25.0, 0.0, z),
            Vec3::new(25.0, 0.0, -z),
        );
    }
    let files = [("scripts/walker.spk", WALKER.as_bytes().to_vec())];
    for (moving, frame_paced) in [(false, true), (true, true), (true, false)] {
        let mut s = sim(&w, &files);
        s.step_frames(2, 1.0 / 60.0);
        let steps = 240;
        let mut times = Vec::with_capacity(steps);
        for k in 0..steps {
            if moving {
                let a = k as f32 * 0.05;
                s.state
                    .world
                    .get_mut::<Transform>(door)
                    .unwrap()
                    .translation = Vec3::new(a.cos() * 12.0, 1.0, a.sin() * 12.0);
            }
            let t = std::time::Instant::now();
            ember_runtime::navigation::fixed_update(&mut s.state, 1.0 / 60.0);
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            // The rest of a real frame (physics, scripts, rendering) runs while the
            // rebake bakes on a worker; stand in for it by waiting, outside the timing.
            if frame_paced {
                s.state.navigation.wait_for_carving();
            }
        }
        times.sort_by(f64::total_cmp);
        let mean = times.iter().sum::<f64>() / times.len() as f64;
        eprintln!(
            "carving obstacle {}: navigation step mean {mean:.3} ms, median {:.3} ms, p95 {:.3} ms, max {:.3} ms",
            match (moving, frame_paced) {
                (false, _) => "at rest",
                (true, true) => "moving (frame-paced)",
                (true, false) => "moving (steps back to back)",
            },
            times[times.len() / 2],
            times[times.len() * 95 / 100],
            times[times.len() - 1]
        );
    }
}

/// A cylinder and an L-shaped polygon no-go volume: an agent walking across the floor goes
/// around the circle (inside its bounding square is walkable), and the polygon's notch
/// stays walkable.
#[test]
fn cylinder_and_polygon_area_volumes_shape_the_navmesh() {
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(15.0, 0.5, 15.0),
    );
    let surface = w.spawn_named("NavMesh");
    w.insert(surface, Transform::default()).unwrap();
    w.insert(surface, NavMeshSurface::default()).unwrap();
    let pond = w.spawn_named("Pond");
    // Scaled ×2: radius 2 → 4.
    w.insert(
        pond,
        Transform {
            translation: Vec3::ZERO,
            scale: Vec3::splat(2.0),
            ..Transform::default()
        },
    )
    .unwrap();
    w.insert(
        pond,
        NavArea {
            area: 0,
            volume: Some(Vec3::new(2.0, 1.0, 0.0)),
            shape: NavAreaShape::Cylinder,
            ..NavArea::default()
        },
    )
    .unwrap();
    let yard = w.spawn_named("Yard");
    w.insert(yard, Transform::from_translation(Vec3::new(6.0, 0.0, 6.0)))
        .unwrap();
    w.insert(
        yard,
        NavArea {
            area: 0,
            volume: Some(Vec3::new(0.0, 1.0, 0.0)),
            shape: NavAreaShape::Polygon,
            points: vec![
                Vec2::new(0.0, 0.0),
                Vec2::new(7.0, 0.0),
                Vec2::new(7.0, 2.0),
                Vec2::new(2.0, 2.0),
                Vec2::new(2.0, 7.0),
                Vec2::new(0.0, 7.0),
            ],
        },
    )
    .unwrap();
    let a = walker(
        &mut w,
        "Walker",
        Vec3::new(-10.0, 0.0, 0.5),
        Vec3::new(10.0, 0.0, 0.5),
    );
    let mut s = sim(&w, &[("scripts/walker.spk", WALKER.as_bytes().to_vec())]);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    let mesh = s.state.navigation.mesh().expect("baked");
    let filter = s.state.navigation.filter();
    let ext = Vec3::new(0.05, 1.0, 0.05);
    let on = |p: Vec3| mesh.find_nearest_poly(p, ext, &filter).is_some();
    assert!(!on(Vec3::new(2.5, 0.0, 2.5)), "inside the scaled circle");
    assert!(
        on(Vec3::new(3.8, 0.0, 3.8)),
        "outside it, inside its bounding square"
    );
    assert!(!on(Vec3::new(10.0, 0.0, 7.0)), "the yard's arm");
    assert!(on(Vec3::new(10.5, 0.0, 10.5)), "the yard's notch");
    let mut closest = f32::INFINITY;
    for _ in 0..60 * 15 {
        s.step_frames(1, 1.0 / 60.0);
        let p = s.state.world.global_transform(a).translation();
        closest = closest.min(Vec2::new(p.x, p.z).length());
    }
    assert_eq!(s.state.script_export(a, "arrived"), Some(Value::Int(1)));
    assert!(closest > 4.0, "walked {closest} m from the pond's centre");
}

/// An agent with `align_to_surface` tilts with a ramp it walks up and keeps its heading;
/// one without stays upright.
#[test]
fn aligned_agents_tilt_with_the_slope() {
    let mut w = World::new();
    static_box(
        &mut w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(20.0, 0.5, 8.0),
    );
    // A 15° ramp rising towards +x between x = 0 and x ≈ 9.7.
    let angle = 15f32.to_radians();
    let ramp = static_box(
        &mut w,
        "Ramp",
        Vec3::new(5.0 * angle.cos(), 5.0 * angle.sin() - 0.25, 0.0),
        Vec3::new(5.0, 0.25, 6.0),
    );
    w.get_mut::<Transform>(ramp).unwrap().rotation = Quat::from_rotation_z(angle);
    let surface = w.spawn_named("NavMesh");
    w.insert(surface, Transform::default()).unwrap();
    w.insert(surface, NavMeshSurface::default()).unwrap();
    let top = Vec3::new(8.0, 8.0 * angle.tan(), 0.0);
    let aligned = walker(
        &mut w,
        "Aligned",
        Vec3::new(-6.0, 0.0, -2.0),
        top - Vec3::Z * 2.0,
    );
    w.get_mut::<NavAgent>(aligned).unwrap().align_to_surface = true;
    let upright = walker(
        &mut w,
        "Upright",
        Vec3::new(-6.0, 0.0, 2.0),
        top + Vec3::Z * 2.0,
    );
    let mut s = sim(&w, &[("scripts/walker.spk", WALKER.as_bytes().to_vec())]);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    let mut tilt_on_ramp: f32 = 0.0;
    for _ in 0..60 * 12 {
        s.step_frames(1, 1.0 / 60.0);
        let g = s.state.world.global_transform(aligned);
        let p = g.translation();
        let (_, rot, _) = g.0.to_scale_rotation_translation();
        if (4.0..7.0).contains(&p.x) {
            tilt_on_ramp = tilt_on_ramp.max((rot * Vec3::Y).angle_between(Vec3::Y));
            // Heading uphill (+x): forward points along +x and up the slope.
            let fwd = rot * Vec3::NEG_Z;
            assert!(fwd.x > 0.9 && fwd.y > 0.15, "forward {fwd} at {p}");
        }
        let (_, up_rot, _) = s
            .state
            .world
            .global_transform(upright)
            .0
            .to_scale_rotation_translation();
        assert!(
            (up_rot * Vec3::Y).angle_between(Vec3::Y) < 1e-3,
            "the default agent stays upright"
        );
    }
    for id in [aligned, upright] {
        assert_eq!(s.state.script_export(id, "arrived"), Some(Value::Int(1)));
    }
    assert!(
        (tilt_on_ramp.to_degrees() - 15.0).abs() < 3.0,
        "tilt on the ramp {}°",
        tilt_on_ramp.to_degrees()
    );
}

//! Splines, path followers and patrols through the game loop: a kinematic
//! platform rides a closed loop, a follower goes back and forth or stops at
//! the end (calling `on_path_end`), a character walks a route through its
//! controller, a guard patrols markers on a navmesh, and scripts query and
//! steer it all through the `spline` module.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, FieldValue, NavAgent,
    NavMeshSurface, NavPatrol, Parent, PathFollower, PathMode, RigidBody, Script, Spline,
    Transform, World,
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

fn sim(world: &World, files: &[(&str, &str)]) -> Simulation {
    let scene = SceneFile::from_world(world, "Paths", SceneSettings::default());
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

fn problems(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level >= LogLevel::Warn)
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect()
}

fn pos(sim: &Simulation, id: EntityId) -> Vec3 {
    sim.state.world.global_transform(id).translation()
}

fn spline_entity(w: &mut World, name: &str, at: Vec3, points: &[Vec3], closed: bool) -> EntityId {
    let e = w.spawn_named(name);
    w.insert(e, Transform::from_translation(at)).unwrap();
    w.insert(e, Spline::through(points.iter().copied(), closed))
        .unwrap();
    e
}

fn follower(w: &mut World, name: &str, path: EntityId, f: PathFollower) -> EntityId {
    let e = w.spawn_named(name);
    w.insert(e, Transform::default()).unwrap();
    w.insert(e, PathFollower { path, ..f }).unwrap();
    e
}

fn floor(w: &mut World) {
    let e = w.spawn_named("Floor");
    w.insert(e, Transform::from_translation(Vec3::new(0.0, -0.5, 0.0)))
        .unwrap();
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
            shape: ColliderShape::Box {
                half_extents: Vec3::new(30.0, 0.5, 30.0),
            },
            ..Collider::default()
        },
    )
    .unwrap();
}

#[test]
fn a_platform_rides_a_closed_loop_at_its_speed() {
    let mut w = World::new();
    let square = [
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(6.0, 0.0, 0.0),
        Vec3::new(6.0, 0.0, 6.0),
        Vec3::new(0.0, 0.0, 6.0),
    ];
    // The spline's entity is moved up 2 m: its points are local.
    let path = spline_entity(&mut w, "Loop", Vec3::new(0.0, 2.0, 0.0), &square, true);
    let platform = follower(
        &mut w,
        "Platform",
        path,
        PathFollower {
            speed: 4.0,
            ..PathFollower::default()
        },
    );
    w.insert(
        platform,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .unwrap();
    let mut s = sim(&w, &[]);
    assert!(problems(&s).is_empty(), "{:?}", problems(&s));
    let len = s
        .state
        .paths
        .path_of(&s.state.world, path)
        .unwrap()
        .length();
    let mut travelled = 0.0;
    // Placed on the curve at the start: the loop's first point, 2 m up.
    s.step_frames(1, 1.0 / 60.0);
    assert!((pos(&s, platform) - Vec3::new(0.0, 2.0, 0.0)).length() < 0.2);
    let mut last = pos(&s, platform);
    for _ in 0..180 {
        s.step_frames(1, 1.0 / 60.0);
        let p = pos(&s, platform);
        travelled += (p - last).length();
        last = p;
        assert!((p.y - 2.0).abs() < 1e-3, "stays on the raised loop: {p}");
    }
    // 3 s at 4 m/s along the curve (the chord length a little shorter).
    assert!(travelled > 11.5 && travelled < 12.1, "{travelled}");
    let d = s.state.paths.follower(platform).unwrap().distance;
    assert!(d > 0.0 && d < len, "wraps round the loop: {d} of {len}");
    // Faces the direction of travel (-Z forward): heading along the curve.
    let fwd = s
        .state
        .world
        .global_transform(platform)
        .to_transform()
        .rotation
        * Vec3::NEG_Z;
    let along = s
        .state
        .paths
        .path_of(&s.state.world, path)
        .unwrap()
        .direction_at(d);
    assert!(fwd.dot(along) > 0.95, "{fwd} vs {along}");
}

const END_COUNTER: &str = r#"
export var ends: int = 0

fn on_path_end() {
    ends += 1
}
"#;

#[test]
fn once_stops_at_the_end_and_calls_on_path_end_and_ping_pong_turns_back() {
    let mut w = World::new();
    let line = [Vec3::ZERO, Vec3::new(5.0, 0.0, 0.0)];
    let path = spline_entity(&mut w, "Line", Vec3::ZERO, &line, false);
    let once = follower(
        &mut w,
        "Once",
        path,
        PathFollower {
            speed: 5.0,
            mode: PathMode::Once,
            ..PathFollower::default()
        },
    );
    w.insert(once, Script::new("scripts/ends.spk")).unwrap();
    let back = follower(
        &mut w,
        "PingPong",
        path,
        PathFollower {
            speed: 5.0,
            mode: PathMode::PingPong,
            wait_at_ends: 0.5,
            ..PathFollower::default()
        },
    );
    let waiting = follower(
        &mut w,
        "Waits",
        path,
        PathFollower {
            play_on_start: false,
            ..PathFollower::default()
        },
    );
    let mut s = sim(&w, &[("scripts/ends.spk", END_COUNTER)]);
    s.step_frames(60 * 3, 1.0 / 60.0);
    assert!(problems(&s).is_empty(), "{:?}", problems(&s));
    assert!((pos(&s, once) - Vec3::new(5.0, 0.0, 0.0)).length() < 1e-3);
    assert_eq!(s.state.script_export(once, "ends"), Some(Value::Int(1)));
    assert!(s.state.paths.follower(once).unwrap().finished);
    // Ping-pong: 1 s out, 0.5 s wait, 1 s back, 0.5 s wait: at the start again
    // after 3 s, heading out.
    let p = pos(&s, back);
    assert!(p.x < 0.3, "back at the start: {p}");
    // Never moved without a script asking.
    assert!(pos(&s, waiting).length() < 1e-3);
}

const STEERING: &str = r#"
export var track: entity
export var length: float = 0.0
export var mid: vec3 = vec3(0, 0, 0)
export var nearest: float = 0.0
export var count: int = 0
export var done: bool = false

fn on_start() {
    length = spline.length(track)
    mid = spline.point_at(track, length / 2.0)
    nearest = spline.closest_distance(track, vec3(3, 5, 0))
    let i = spline.add_point(track, vec3(10, 0, 0))
    count = spline.point_count(track)
    spline.set_point(track, i, vec3(12, 0, 0))
    self.follow_path(track)
    self.path_speed = 6.0
    self.path_distance = 2.0
}

fn on_path_end() {
    done = true
}
"#;

#[test]
fn scripts_query_edit_and_drive_paths() {
    let mut w = World::new();
    let line = [Vec3::ZERO, Vec3::new(6.0, 0.0, 0.0)];
    let path = spline_entity(&mut w, "Track", Vec3::ZERO, &line, false);
    let cart = w.spawn_named("Cart");
    w.insert(cart, Transform::default()).unwrap();
    let mut script = Script::new("scripts/steer.spk");
    script
        .fields
        .insert("track".into(), FieldValue::Entity(path));
    w.insert(cart, script).unwrap();
    let mut s = sim(&w, &[("scripts/steer.spk", STEERING)]);
    let field = |s: &Simulation, n: &str| s.state.script_export(cart, n);
    let Some(Value::Float(len)) = field(&s, "length") else {
        panic!("length")
    };
    assert!((len - 6.0).abs() < 0.05, "{len}");
    let Some(Value::Vec3(mid)) = field(&s, "mid") else {
        panic!("mid")
    };
    assert!((mid - Vec3::new(3.0, 0.0, 0.0)).length() < 0.05, "{mid}");
    let Some(Value::Float(nearest)) = field(&s, "nearest") else {
        panic!("nearest")
    };
    assert!((nearest - 3.0).abs() < 0.05);
    assert_eq!(field(&s, "count"), Some(Value::Int(3)));
    let third = s.state.world.get::<Spline>(path).unwrap().points[2].position;
    assert_eq!(third, Vec3::new(12.0, 0.0, 0.0));
    // follow_path added a follower (Loop by default); make it stop at the end.
    s.state.world.get_mut::<PathFollower>(cart).unwrap().mode = PathMode::Once;
    s.step_frames(1, 1.0 / 60.0);
    // Starts where the script put it (2 m along), not at the start.
    assert!(pos(&s, cart).x > 1.9, "{}", pos(&s, cart));
    s.step_frames(60 * 3, 1.0 / 60.0);
    assert_eq!(field(&s, "done"), Some(Value::Bool(true)));
    assert!((pos(&s, cart) - Vec3::new(12.0, 0.0, 0.0)).length() < 0.05);
    assert!(problems(&s).is_empty(), "{:?}", problems(&s));
}

#[test]
fn bad_script_arguments_are_errors_not_crashes() {
    const BAD: &str = r#"
export var track: entity
fn on_start() {
    spline.get_point(track, 7)
}
"#;
    let mut w = World::new();
    let path = spline_entity(&mut w, "Track", Vec3::ZERO, &[Vec3::ZERO, Vec3::X], false);
    let e = w.spawn_named("Bad");
    w.insert(e, Transform::default()).unwrap();
    let mut script = Script::new("scripts/bad.spk");
    script
        .fields
        .insert("track".into(), FieldValue::Entity(path));
    w.insert(e, script).unwrap();
    let s = sim(&w, &[("scripts/bad.spk", BAD)]);
    assert!(
        s.state
            .log
            .entries()
            .any(|e| e.message.contains("point index 7 is out of range")),
        "{:?}",
        problems(&s)
    );
}

#[test]
fn a_character_walks_its_route_through_the_controller() {
    let mut w = World::new();
    floor(&mut w);
    let route = [
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(8.0, 0.0, 0.0),
        Vec3::new(8.0, 0.0, 8.0),
    ];
    let path = spline_entity(&mut w, "Route", Vec3::ZERO, &route, false);
    let walker = follower(
        &mut w,
        "Walker",
        path,
        PathFollower {
            speed: 3.0,
            mode: PathMode::Once,
            ..PathFollower::default()
        },
    );
    w.insert(
        walker,
        Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)),
    )
    .unwrap();
    w.insert(walker, CharacterController::default()).unwrap();
    w.insert(
        walker,
        Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.5,
                radius: 0.4,
            },
            ..Collider::default()
        },
    )
    .unwrap();
    let mut s = sim(&w, &[]);
    let mut lowest = f32::MAX;
    for _ in 0..60 * 8 {
        s.step_frames(1, 1.0 / 60.0);
        lowest = lowest.min(pos(&s, walker).y);
    }
    let p = pos(&s, walker);
    // Arrived at the end, standing on the floor (not pulled down to the
    // spline drawn on the ground).
    assert!(
        Vec3::new(p.x - 8.0, 0.0, p.z - 8.0).length() < 0.5,
        "walked to the end: {p}"
    );
    assert!(lowest > 0.5, "stayed on the floor: lowest {lowest}");
    assert!(problems(&s).is_empty(), "{:?}", problems(&s));
}

#[test]
fn a_path_under_its_own_follower_stays_put() {
    let mut w = World::new();
    let mover = w.spawn_named("Mover");
    w.insert(mover, Transform::default()).unwrap();
    let path = spline_entity(
        &mut w,
        "Own path",
        Vec3::ZERO,
        &[Vec3::ZERO, Vec3::new(4.0, 0.0, 0.0)],
        false,
    );
    w.insert(path, Parent(mover)).unwrap();
    w.insert(
        mover,
        PathFollower {
            path,
            speed: 2.0,
            mode: PathMode::Once,
            ..PathFollower::default()
        },
    )
    .unwrap();
    let mut s = sim(&w, &[]);
    s.step_frames(60 * 3, 1.0 / 60.0);
    // Reaches the end of the path where it was (it does not run away with it).
    assert!((pos(&s, mover) - Vec3::new(4.0, 0.0, 0.0)).length() < 1e-2);
    assert!(
        s.state
            .log
            .entries()
            .any(|e| e.message.contains("parented under itself"))
    );
}

#[test]
fn a_follower_without_a_path_says_so() {
    let mut w = World::new();
    follower(&mut w, "Lost", EntityId::INVALID, PathFollower::default());
    let mut s = sim(&w, &[]);
    s.step_frames(10, 1.0 / 60.0);
    let warnings: Vec<_> = problems(&s)
        .into_iter()
        .filter(|m| m.contains("without a path"))
        .collect();
    assert_eq!(warnings.len(), 1, "warned once: {warnings:?}");
}

const GUARD: &str = r#"
export var reached: int = 0

fn on_destination_reached() {
    reached += 1
}
"#;

#[test]
fn a_guard_patrols_its_markers_and_waits_at_each() {
    let mut w = World::new();
    floor(&mut w);
    let s_ = w.spawn_named("NavMesh");
    w.insert(s_, Transform::default()).unwrap();
    w.insert(s_, NavMeshSurface::default()).unwrap();
    // The route: a folder of three markers.
    let route = w.spawn_named("Route");
    w.insert(route, Transform::default()).unwrap();
    let marks = [
        Vec3::new(6.0, 0.0, 0.0),
        Vec3::new(6.0, 0.0, 6.0),
        Vec3::new(0.0, 0.0, 6.0),
    ];
    for (i, m) in marks.iter().enumerate() {
        let e = w.spawn_named(format!("Point {i}"));
        w.insert(e, Transform::from_translation(*m)).unwrap();
        w.insert(e, Parent(route)).unwrap();
    }
    let guard = w.spawn_named("Guard");
    w.insert(guard, Transform::default()).unwrap();
    w.insert(
        guard,
        NavAgent {
            speed: 4.0,
            ..NavAgent::default()
        },
    )
    .unwrap();
    w.insert(
        guard,
        NavPatrol {
            route,
            mode: PathMode::PingPong,
            wait: 0.5,
            ..NavPatrol::default()
        },
    )
    .unwrap();
    w.insert(guard, Script::new("scripts/guard.spk")).unwrap();
    // A second agent told to walk to one spot only (a no-code "Move To").
    let runner = w.spawn_named("Runner");
    w.insert(
        runner,
        Transform::from_translation(Vec3::new(-4.0, 0.0, -4.0)),
    )
    .unwrap();
    w.insert(runner, NavAgent::default()).unwrap();
    w.insert(
        runner,
        NavPatrol {
            waypoints: vec![Vec3::new(-4.0, 0.0, 8.0)],
            mode: PathMode::Once,
            ..NavPatrol::default()
        },
    )
    .unwrap();
    let mut s = sim(&w, &[("scripts/guard.spk", GUARD)]);
    assert!(s.state.navigation.mesh().is_some());
    let mut visited = Vec::new();
    for _ in 0..60 * 14 {
        s.step_frames(1, 1.0 / 60.0);
        let i = s.state.paths.patrol(guard).map(|p| p.index);
        if visited.last().copied() != i
            && let Some(i) = i
        {
            visited.push(i);
        }
    }
    // Out along the markers and back again (ping-pong), arriving each time.
    assert!(visited.starts_with(&[0, 1, 2, 1, 0]), "visited {visited:?}");
    let Some(Value::Int(reached)) = s.state.script_export(guard, "reached") else {
        panic!("reached")
    };
    assert!(reached >= 4, "{reached}");
    let r = pos(&s, runner);
    assert!(
        Vec3::new(r.x + 4.0, 0.0, r.z - 8.0).length() < 0.6,
        "the runner went there: {r}"
    );
    let rs = s.state.paths.patrol(runner).unwrap();
    assert!(rs.finished && !rs.playing);
    let errors: Vec<_> = s
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

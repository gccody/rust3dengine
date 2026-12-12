//! Behavioural tests of the game loop with small in-memory projects.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, Collider, ColliderShape, EntityId, FieldValue, RigidBody, Script, Transform, World,
};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

/// An in-memory asset source with the given files.
fn assets(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn scene_with(build: impl FnOnce(&mut World)) -> SceneFile {
    let mut w = World::new();
    build(&mut w);
    SceneFile::from_world(&w, "Test", SceneSettings::default())
}

fn scripted(w: &mut World, name: &str, path: &str) -> EntityId {
    let id = w.spawn_named(name);
    w.insert(id, Script::new(path)).unwrap();
    id
}

fn sim(scene: &SceneFile, files: &[(&str, &str)]) -> Simulation {
    Simulation::new(
        scene,
        assets(files),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap()
}

fn messages(sim: &Simulation) -> Vec<String> {
    sim.state.log.entries().map(|e| e.message.clone()).collect()
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

fn export(sim: &Simulation, id: EntityId, name: &str) -> Value {
    sim.state
        .script_export(id, name)
        .unwrap_or_else(|| panic!("no export {name}"))
}

#[test]
fn lifecycle_order_and_counts() {
    let src = r#"
        export var updates: int = 0
        export var fixed: int = 0
        fn on_start() { print("start") }
        fn on_update(dt: float) {
            if updates == 0 { print("first update") }
            updates += 1
        }
        fn on_fixed_update(dt: float) { fixed += 1 }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "A", "a.spk"));
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.start();
    assert_eq!(messages(&s), vec!["start"]);
    s.step_frames(30, DT);
    assert_eq!(export(&s, id, "updates"), Value::Int(30));
    assert_eq!(export(&s, id, "fixed"), Value::Int(30));
    assert_eq!(messages(&s), vec!["start", "first update"]);
    assert_eq!(s.state.time.frame, 30);
}

/// What `on_start` moves is in the cached global transforms once `start()`
/// returns: the renderer, picking and the camera read them before the
/// first frame.
#[test]
fn start_refreshes_global_transforms() {
    let src = r#"
        fn on_start() {
            self.position = vec3(3, 4, 5)
        }
    "#;
    let mut id = EntityId::INVALID;
    let mut child = EntityId::INVALID;
    let scene = scene_with(|w| {
        id = scripted(w, "Mover", "m.spk");
        child = w.spawn_named("Child");
        w.set_parent(child, Some(id)).unwrap();
        w.insert(child, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
            .unwrap();
    });
    let mut s = sim(&scene, &[("m.spk", src)]);
    s.start();
    let cached = |e: EntityId| {
        s.state
            .world
            .get::<ember_runtime::core::GlobalTransform>(e)
            .unwrap()
            .translation()
    };
    assert_eq!(cached(id), Vec3::new(3.0, 4.0, 5.0));
    assert_eq!(cached(child), Vec3::new(3.0, 5.0, 5.0));
}

#[test]
fn fixed_update_ms_times_every_scripts_fixed_hooks() {
    // Two scripts busy for at least 2 ms each per fixed step (spinning on
    // the clock), a third reads the total from on_update.
    let busy = r#"
        fn on_fixed_update(dt: float) {
            let t0 = time.clock()
            while time.clock() - t0 < 0.002 { }
        }
    "#;
    let reader = r#"
        export var before: float = -1.0
        export var ms: float = -1.0
        fn on_start() { before = time.fixed_update_ms() }
        fn on_update(dt: float) { ms = time.fixed_update_ms() }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| {
        scripted(w, "A", "busy.spk");
        scripted(w, "B", "busy.spk");
        id = scripted(w, "R", "reader.spk");
    });
    let mut s = sim(&scene, &[("busy.spk", busy), ("reader.spk", reader)]);
    s.start();
    s.step_frames(1, 0.0);
    assert_eq!(export(&s, id, "before").as_float(), Some(0.0));
    s.step_frames(3, DT);
    let ms = export(&s, id, "ms").as_float().unwrap();
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert!((4.0..200.0).contains(&ms), "two 2 ms hooks took {ms} ms");
}

#[test]
fn fixed_alpha_reports_the_unsimulated_part_of_a_step() {
    let src = r#"
        export var alpha: float = -1.0
        fn on_update(dt: float) { alpha = time.fixed_alpha() }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "A", "a.spk"));
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.start();
    // A 144 Hz display over 60 Hz physics: 0.4167 of a step per frame.
    let frame = 1.0 / 144.0;
    s.step_frames(1, frame);
    let a = export(&s, id, "alpha").as_float().unwrap();
    assert!((a - 60.0 / 144.0).abs() < 1e-6, "alpha {a}");
    s.step_frames(2, frame);
    let a = export(&s, id, "alpha").as_float().unwrap();
    assert!(
        (a - (3.0 * 60.0 / 144.0 - 1.0)).abs() < 1e-6,
        "one step ran, alpha wrapped: {a}"
    );
    // Frames matching the physics rate leave nothing over.
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.start();
    s.step_frames(10, DT);
    assert!(export(&s, id, "alpha").as_float().unwrap().abs() < 1e-6);
}

#[test]
fn field_overrides_apply_before_start() {
    let src = "export var speed: float = 1.0\nexport var seen: float = 0.0\nfn on_start() { seen = speed }";
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| {
        id = w.spawn();
        let mut s = Script::new("a.spk");
        s.fields.insert("speed".into(), FieldValue::Float(7.5));
        s.fields.insert("missing".into(), FieldValue::Int(1));
        w.insert(id, s).unwrap();
    });
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.start();
    assert_eq!(export(&s, id, "seen"), Value::Float(7.5));
    // Unknown overrides only warn.
    assert!(errors(&s).is_empty());
    assert!(
        s.state
            .log
            .entries()
            .any(|e| e.level == LogLevel::Warn && e.message.contains("missing"))
    );
}

#[test]
fn enum_and_asset_fields_apply_from_the_scene() {
    let src = "enum Mode { Idle, Patrol, Chase }\n\
               export var mode = Mode.Idle\n\
               export var stale = Mode.Patrol\n\
               export var enemy: prefab = \"prefabs/a.prefab.ron\"\n\
               export var chasing = false\n\
               export var spawned = \"\"\n\
               fn on_start() {\n\
                   chasing = mode == Mode.Chase\n\
                   spawned = enemy\n\
               }";
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| {
        id = w.spawn();
        let mut s = Script::new("a.spk");
        s.fields
            .insert("mode".into(), FieldValue::Str("Chase".into()));
        s.fields
            .insert("stale".into(), FieldValue::Str("Sleep".into()));
        s.fields.insert(
            "enemy".into(),
            FieldValue::Str("prefabs/b.prefab.ron".into()),
        );
        w.insert(id, s).unwrap();
    });
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.start();
    assert_eq!(export(&s, id, "chasing"), Value::Bool(true));
    assert_eq!(
        export(&s, id, "spawned"),
        Value::str("prefabs/b.prefab.ron")
    );
    // A variant the enum no longer has keeps the default and warns.
    assert_eq!(
        export(&s, id, "stale").export_variant_name(),
        Some("Patrol")
    );
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert!(
        s.state
            .log
            .entries()
            .any(|e| e.level == LogLevel::Warn && e.message.contains("stale")),
        "{:?}",
        messages(&s)
    );
    // Live values convert back to the stored form.
    assert_eq!(
        ember_runtime::bindings::value_to_field(&export(&s, id, "mode")),
        Some(FieldValue::Str("Chase".into()))
    );
}

#[test]
fn destroy_runs_on_destroy_and_removes_children() {
    let src = r#"
        var t = 0
        fn on_update(dt: float) {
            t += 1
            if t == 3 { world.destroy(self) }
        }
        fn on_destroy() { print("bye " + self.name) }
    "#;
    let (mut parent, mut child) = (EntityId::INVALID, EntityId::INVALID);
    let scene = scene_with(|w| {
        parent = scripted(w, "P", "a.spk");
        child = w.spawn_named("C");
        w.set_parent(child, Some(parent)).unwrap();
    });
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.step_frames(2, DT);
    assert!(s.state.world.contains(parent));
    s.step_frames(1, DT);
    assert!(!s.state.world.contains(parent));
    assert!(!s.state.world.contains(child));
    assert_eq!(messages(&s), vec!["bye P"]);
}

#[test]
fn spawned_scripts_start_in_the_same_frame() {
    let spawner = r#"
        fn on_start() {
            let e = world.spawn("Child")
            e.add_script("child.spk")
        }
    "#;
    let child = r#"fn on_start() { print("child started") }"#;
    let scene = scene_with(|w| {
        scripted(w, "Spawner", "spawner.spk");
    });
    let mut s = sim(&scene, &[("spawner.spk", spawner), ("child.spk", child)]);
    s.start();
    assert_eq!(messages(&s), vec!["child started"]);
    assert!(s.state.world.find_by_name("Child").is_some());
}

/// A body destroyed in `on_fixed_update` leaves the simulation at the
/// next physics step, not at the end of the frame: it no longer collides in
/// the fixed steps left in the frame.
#[test]
fn destroyed_bodies_leave_physics_at_the_next_step() {
    let src = r#"
        export var tick: int = 0
        export var after: int = -1
        fn on_fixed_update(dt: float) {
            tick += 1
            if tick == 1 {
                world.destroy(world.find("Doomed"))
            } else if tick == 2 {
                after = physics.body_count()
            }
        }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| {
        id = scripted(w, "Runner", "r.spk");
        for (name, x) in [("Doomed", 0.0), ("Other", 3.0)] {
            let b = w.spawn_named(name);
            w.insert(b, Transform::from_translation(Vec3::new(x, 0.0, 0.0)))
                .unwrap();
            w.insert(b, RigidBody::default()).unwrap();
            w.insert(b, Collider::default()).unwrap();
            // A child collider goes with its body.
            let part = w.spawn_named("Part");
            w.set_parent(part, Some(b)).unwrap();
            w.insert(part, Collider::default()).unwrap();
        }
    });
    let mut s = sim(&scene, &[("r.spk", src)]);
    s.start();
    assert_eq!(s.state.physics.body_count(), 2);
    // One frame long enough for three fixed steps.
    s.frame(3.0 * DT);
    assert_eq!(export(&s, id, "tick"), Value::Int(3));
    assert_eq!(export(&s, id, "after"), Value::Int(1));
    assert_eq!(s.state.physics.collider_count(), 2);
    assert!(s.state.world.find_by_name("Doomed").is_none());
}

#[test]
fn collision_hooks_fire() {
    let src = r#"
        export var hits: int = 0
        export var other_name: str = ""
        fn on_collision(other: entity) {
            hits += 1
            other_name = other.name
        }
    "#;
    let mut ball = EntityId::INVALID;
    let scene = scene_with(|w| {
        let floor = w.spawn_named("Floor");
        w.insert(
            floor,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .unwrap();
        w.insert(
            floor,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(10.0, 0.5, 10.0),
                },
                ..Collider::default()
            },
        )
        .unwrap();
        ball = scripted(w, "Ball", "ball.spk");
        w.insert(ball, Transform::from_translation(Vec3::new(0.0, 3.0, 0.0)))
            .unwrap();
        w.insert(ball, RigidBody::default()).unwrap();
        w.insert(
            ball,
            Collider {
                shape: ColliderShape::Sphere { radius: 0.5 },
                ..Collider::default()
            },
        )
        .unwrap();
    });
    let mut s = sim(&scene, &[("ball.spk", src)]);
    s.step_frames(120, DT);
    assert_eq!(export(&s, ball, "hits"), Value::Int(1));
    assert_eq!(export(&s, ball, "other_name"), Value::str("Floor"));
}

#[test]
fn an_error_caused_by_a_failed_on_start_names_the_variable_it_never_set() {
    // `on_start` fails on line 4, before it sets `player` on line 5; the
    // error in `on_update` is the consequence and says so.
    let src = r#"var player: entity
var speed: float = 1.0
fn on_start() {
    let parts: [int] = []
    speed = float(parts[2])
    player = world.find("Good")
}
fn on_update(dt: float) {
    player.position = vec3(1, 2, 3)
}
"#;
    let scene = scene_with(|w| {
        scripted(w, "Bad", "bad.spk");
        scripted(w, "Good", "good.spk");
    });
    let mut s = sim(
        &scene,
        &[
            ("bad.spk", src),
            ("good.spk", "fn on_update(dt: float) { }"),
        ],
    );
    s.step_frames(3, DT);
    let errs = errors(&s);
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert!(errs[0].contains("index"), "the cause first: {}", errs[0]);
    let later = &errs[1];
    assert!(later.contains("entity is not set"), "{later}");
    assert!(
        later.contains(
            "`player` (set on line 6) was never set because `on_start` stopped at bad.spk:5"
        ),
        "names the root cause: {later}"
    );
}

#[test]
fn runtime_errors_are_logged_once_and_game_continues() {
    let bad = r#"
        fn on_update(dt: float) {
            let e = world.find("nobody")
            e.position = vec3(1, 2, 3)
        }
    "#;
    let good = "export var n: int = 0\nfn on_update(dt: float) { n += 1 }";
    let mut ok = EntityId::INVALID;
    let scene = scene_with(|w| {
        scripted(w, "Bad", "bad.spk");
        ok = scripted(w, "Good", "good.spk");
    });
    let mut s = sim(&scene, &[("bad.spk", bad), ("good.spk", good)]);
    s.step_frames(10, DT);
    let errs = errors(&s);
    assert_eq!(errs.len(), 1, "identical errors are suppressed: {errs:?}");
    assert!(errs[0].contains("entity is not set"), "{}", errs[0]);
    assert!(
        errs[0].contains(":4:"),
        "error has a line number: {}",
        errs[0]
    );
    assert_eq!(export(&s, ok, "n"), Value::Int(10));
}

#[test]
fn an_error_with_changing_values_is_reported_every_few_seconds() {
    // The index grows every frame, so no two messages are identical: before
    // this was throttled it logged one error per frame (a console flood).
    let bad = "var t: int = 0
fn on_update(dt: float) {
    t += 1
    let arr = [1, 2]
    let bad = arr[t]
}
";
    let other = "var t: int = 0
fn on_update(dt: float) {
    t += 1
    if t == 30 {
        let m = {\"a\": 1}
        let x = m[\"zz\"]
    }
}
";
    let scene = scene_with(|w| {
        scripted(w, "Bad", "bad.spk");
        scripted(w, "Bad2", "bad.spk");
        scripted(w, "Other", "other.spk");
    });
    let mut s = sim(&scene, &[("bad.spk", bad), ("other.spk", other)]);
    // Five seconds of play.
    s.step_frames(300, DT);
    let errs = errors(&s);
    let bad_errs: Vec<&String> = errs.iter().filter(|e| e.contains("out of")).collect();
    // Per entity: the first error, then one every 2 s (at 2 s and 4 s).
    assert_eq!(bad_errs.len(), 6, "{errs:#?}");
    assert!(
        bad_errs[2].contains("similar errors skipped"),
        "the skipped count is reported: {}",
        bad_errs[2]
    );
    assert!(
        bad_errs.iter().all(|e| e.contains("bad.spk:5:")),
        "{errs:#?}"
    );
    // A different error is reported right away.
    assert_eq!(errs.iter().filter(|e| e.contains("zz")).count(), 1);
}

#[test]
fn infinite_loops_hit_the_instruction_budget() {
    let src = "fn on_update(dt: float) { while true { } }";
    let scene = scene_with(|w| {
        scripted(w, "Loop", "loop.spk");
    });
    let settings = SimulationSettings {
        script_instruction_budget: 100_000,
        ..SimulationSettings::default()
    };
    let mut s = Simulation::new(
        &scene,
        assets(&[("loop.spk", src)]),
        Audio::silent(),
        &settings,
    )
    .unwrap();
    s.step_frames(3, DT);
    let errs = errors(&s);
    assert_eq!(errs.len(), 1);
    assert!(errs[0].contains("budget"), "{}", errs[0]);
}

#[test]
fn compile_errors_are_reported_and_other_scripts_run() {
    let broken = "fn on_update(dt: float) { let x: int = \"text\" }";
    let good = "export var n: int = 0\nfn on_update(dt: float) { n += 1 }";
    let mut ok = EntityId::INVALID;
    let scene = scene_with(|w| {
        scripted(w, "Broken", "broken.spk");
        ok = scripted(w, "Good", "good.spk");
    });
    let mut s = sim(&scene, &[("broken.spk", broken), ("good.spk", good)]);
    s.step_frames(2, DT);
    let errs = errors(&s);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("broken.spk:1:"), "{}", errs[0]);
    assert_eq!(export(&s, ok, "n"), Value::Int(2));
    assert_eq!(s.scripts().diagnostics("broken.spk").len(), 1);
}

#[test]
fn hot_reload_preserves_state_and_changes_behaviour() {
    let v1 = "export var count: int = 0\nfn on_update(dt: float) { count += 1 }";
    let v2 = "export var count: int = 0\nvar extra = 5\nfn on_update(dt: float) { count += 10 }";
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "A", "a.spk"));
    let mut s = sim(&scene, &[("a.spk", v1)]);
    s.step_frames(3, DT);
    assert_eq!(export(&s, id, "count"), Value::Int(3));
    let entity_count = s.state.world.len();
    assert_eq!(s.hot_reload("a.spk", v2).unwrap(), 1);
    s.step_frames(1, DT);
    assert_eq!(
        export(&s, id, "count"),
        Value::Int(13),
        "state kept, new code runs"
    );
    assert_eq!(s.state.world.len(), entity_count, "scene state untouched");

    // A broken reload changes nothing.
    let diags = s
        .hot_reload("a.spk", "fn on_update(dt: float) { nope }")
        .unwrap_err();
    assert!(!diags.is_empty());
    s.step_frames(1, DT);
    assert_eq!(export(&s, id, "count"), Value::Int(23));
}

#[test]
fn scene_load_switches_scenes() {
    let a = r#"fn on_update(dt: float) { scene.load("b.scene.ron") }"#;
    let scene_a = scene_with(|w| {
        scripted(w, "Loader", "a.spk");
    });
    let scene_b = scene_with(|w| {
        w.spawn_named("Only In B");
    });
    let b_text = scene_b.to_ron().unwrap();
    let mut s = sim(&scene_a, &[("a.spk", a), ("b.scene.ron", &b_text)]);
    s.step_frames(1, DT);
    assert!(s.state.world.find_by_name("Only In B").is_some());
    assert!(s.state.world.find_by_name("Loader").is_none());
}

#[test]
fn quit_and_time_scale() {
    let src = r#"
        fn on_start() { time.set_scale(0.0) }
        fn on_update(dt: float) { if dt == 0.0 { game.quit() } }
    "#;
    let mut ball = EntityId::INVALID;
    let scene = scene_with(|w| {
        scripted(w, "A", "a.spk");
        ball = w.spawn();
        w.insert(ball, Transform::from_translation(Vec3::new(0.0, 5.0, 0.0)))
            .unwrap();
        w.insert(ball, RigidBody::default()).unwrap();
        w.insert(ball, Collider::default()).unwrap();
    });
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.step_frames(10, DT);
    assert!(s.state.quit_requested);
    let y = s.state.world.global_transform(ball).translation().y;
    assert_eq!(y, 5.0, "physics paused with time scale 0");
}

#[test]
fn time_scale_is_bounded() {
    let src = r#"
        fn on_start() { time.set_scale(100.0) }
        fn on_update(dt: float) { time.set_scale(1000.0) }
    "#;
    let scene = scene_with(|w| {
        scripted(w, "A", "a.spk");
    });
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.step_frames(2, DT);
    assert_eq!(
        s.state.time.time_scale, 100.0,
        "100 is allowed, 1000 is not"
    );
    let errs = errors(&s);
    assert!(
        errs.iter()
            .any(|e| e.contains("time scale must be in 0..=100")),
        "{errs:?}"
    );
}

#[test]
fn simulation_is_deterministic() {
    let src = r#"
        fn on_start() {
            for i in 0..10 {
                let e = world.spawn_primitive("cube", vec3(math.random_range(-2.0, 2.0), 3.0 + float(i), 0.0))
                e.add_rigid_body("dynamic")
                e.add_box_collider(vec3(0.5, 0.5, 0.5))
            }
        }
    "#;
    let run = || {
        let scene = scene_with(|w| {
            scripted(w, "Spawner", "a.spk");
            let floor = w.spawn();
            w.insert(
                floor,
                RigidBody {
                    body_type: BodyType::Fixed,
                    ..RigidBody::default()
                },
            )
            .unwrap();
            w.insert(
                floor,
                Collider {
                    shape: ColliderShape::Box {
                        half_extents: Vec3::new(10.0, 0.1, 10.0),
                    },
                    ..Collider::default()
                },
            )
            .unwrap();
        });
        let mut s = sim(&scene, &[("a.spk", src)]);
        s.step_frames(90, DT);
        s.state
            .world
            .entities()
            .into_iter()
            .map(|id| s.state.world.global_transform(id).translation())
            .collect::<Vec<_>>()
    };
    assert_eq!(run(), run());
}

#[test]
fn snapshot_reflects_runtime_changes() {
    let src = "fn on_start() { self.position = vec3(4, 5, 6) }";
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "A", "a.spk"));
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.start();
    let snap = s.snapshot();
    let rec = snap.entities.iter().find(|r| r.id == id).unwrap();
    assert_eq!(rec.transform.unwrap().translation, Vec3::new(4.0, 5.0, 6.0));
}

#[test]
fn fixing_a_broken_script_starts_it_with_overrides() {
    let broken = "export var speed: float = 1.0\nfn on_start() { nope }";
    let fixed = "export var speed: float = 1.0\nexport var started: bool = false\nfn on_start() { started = true }";
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| {
        id = w.spawn();
        let mut s = Script::new("a.spk");
        s.fields.insert("speed".into(), FieldValue::Float(9.0));
        w.insert(id, s).unwrap();
    });
    let mut s = sim(&scene, &[("a.spk", broken)]);
    s.step_frames(1, DT);
    assert_eq!(errors(&s).len(), 1);
    assert_eq!(s.hot_reload("a.spk", fixed).unwrap(), 1);
    s.step_frames(1, DT);
    assert_eq!(export(&s, id, "started"), Value::Bool(true), "on_start ran");
    assert_eq!(
        export(&s, id, "speed"),
        Value::Float(9.0),
        "field override applied"
    );
}

#[test]
fn failed_reload_is_not_retried_by_polling() {
    let good = "fn on_update(dt: float) { }";
    let scene = scene_with(|w| {
        scripted(w, "A", "a.spk");
    });
    let mut s = sim(&scene, &[("a.spk", good)]);
    s.step_frames(1, DT);
    assert!(
        s.hot_reload("a.spk", "fn on_update(dt: float) { nope }")
            .is_err()
    );
    let errs = errors(&s).len();
    // The asset source still holds the good text, which differs from the
    // failed text, so polling reloads it (successfully) exactly once.
    assert_eq!(s.reload_changed_scripts(), vec!["a.spk".to_string()]);
    assert!(s.reload_changed_scripts().is_empty());
    assert_eq!(errors(&s).len(), errs);
}

#[test]
fn script_master_volume_is_not_overridden_by_listener() {
    let src = "fn on_start() { audio.set_master_volume(0.2) }";
    let scene = scene_with(|w| {
        let cam = scripted(w, "Cam", "a.spk");
        w.insert(cam, ember_runtime::core::AudioListener { volume: 0.5 })
            .unwrap();
    });
    let mut s = sim(&scene, &[("a.spk", src)]);
    s.step_frames(3, DT);
    assert!((s.state.audio.master_volume() - 0.2).abs() < 1e-6);
    assert!((s.state.audio.listener_volume() - 0.5).abs() < 1e-6);
    assert!((s.state.audio.output_volume() - 0.1).abs() < 1e-6);
}

#[test]
fn physics_substeps_setting_reaches_physics_and_scripts() {
    let src = "export var n: int = 0\nfn on_update(dt: float) { n = physics.substeps() }";
    let scene = scene_with(|w| {
        scripted(w, "Probe", "a.spk");
    });
    let settings = SimulationSettings {
        physics_substeps: 2,
        ..SimulationSettings::default()
    };
    let mut s = Simulation::new(
        &scene,
        assets(&[("a.spk", src)]),
        Audio::silent(),
        &settings,
    )
    .unwrap();
    s.step_frames(1, DT);
    assert_eq!(s.state.physics.solver_substeps(), 2);
    let probe = s.state.world.find_by_name("Probe").unwrap();
    assert_eq!(s.state.script_export(probe, "n"), Some(Value::Int(2)));
    // Loading another scene keeps the project setting.
    s.load_scene(&scene).unwrap();
    s.step_frames(1, DT);
    assert_eq!(s.state.physics.solver_substeps(), 2);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn script_stats_count_calls_and_instructions() {
    let scene = scene_with(|w| {
        scripted(w, "A", "scripts/loop.spk");
        scripted(w, "B", "scripts/loop.spk");
        scripted(w, "C", "scripts/idle.spk");
    });
    let mut sim = sim(
        &scene,
        &[
            (
                "scripts/loop.spk",
                "var acc = 0\nfn on_update(dt: float) { for i in 0..100 { acc += i } }",
            ),
            ("scripts/idle.spk", "fn on_start() { }"),
        ],
    );
    sim.step_frames(10, DT);
    let stats = sim.scripts().stats();
    let looped = stats["scripts/loop.spk"];
    // Two instances x 10 frames of on_update (loop.spk has no on_start).
    assert_eq!(looped.calls, 20);
    assert!(looped.instructions >= 20 * 200, "{looped:?}");
    // The idle script only ran its (empty) on_start once.
    assert_eq!(stats["scripts/idle.spk"].calls, 1);
    sim.reset_script_stats();
    assert!(sim.scripts().stats().is_empty());
    sim.step_frames(1, DT);
    assert_eq!(sim.scripts().stats()["scripts/loop.spk"].calls, 2);
}

/// An error that cuts a hook short says which hook and what that means, and
/// is counted every time even though the log reports it once.
#[test]
fn an_error_names_the_hook_it_cut_short_and_is_counted_every_frame() {
    let bad = "fn on_update(dt: float) {
    let arr = [1]
    let x = arr[3]
    print(\"hud\")
}
";
    let scene = scene_with(|w| {
        scripted(w, "Hud", "hud.spk");
    });
    let mut s = sim(&scene, &[("hud.spk", bad)]);
    s.step_frames(10, DT);
    let errs = errors(&s);
    assert_eq!(errs.len(), 1, "{errs:#?}");
    assert!(
        errs[0].contains("note: the rest of `on_update` was skipped"),
        "{}",
        errs[0]
    );
    let summary = s.scripts().errors();
    assert_eq!(summary.count, 10);
    let latest = summary.latest.as_ref().unwrap();
    assert_eq!(latest.path, "hud.spk");
    assert_eq!((latest.line, latest.hook.as_str()), (3, "on_update"));
    assert!(latest.message.contains("out of"), "{}", latest.message);
}

#[test]
fn an_entity_failing_in_two_hooks_is_throttled_for_each() {
    // Two hooks of one entity fail every frame with changing values.
    let bad = "var t: int = 0
fn on_update(dt: float) {
    t += 1
    let arr = [1, 2]
    let bad = arr[t]
}
fn on_late_update(dt: float) {
    let m = [1]
    let bad2 = m[t + 5]
}
";
    let scene = scene_with(|w| {
        scripted(w, "Bad", "bad.spk");
    });
    let mut s = sim(&scene, &[("bad.spk", bad)]);
    s.step_frames(300, DT);
    let errs = errors(&s);
    // Each hook's error at 0, 2 and 4 seconds: six lines, not 600.
    assert_eq!(errs.len(), 6, "{errs:#?}");
    assert_eq!(
        errs.iter()
            .filter(|e| e.contains("similar errors skipped"))
            .count(),
        4,
        "{errs:#?}"
    );
}

#[test]
fn a_forgotten_error_kind_reports_what_it_held_back() {
    // One failing line for nine frames, then eight other failing lines:
    // the first kind is forgotten and its skipped count is reported.
    let bad = "var t: int = 0
fn on_update(dt: float) {
    t += 1
    let a = [1]
    if t < 10 {
        let x = a[t]
    } else if t == 10 {
        let x0 = a[t]
    } else if t == 11 {
        let x1 = a[t]
    } else if t == 12 {
        let x2 = a[t]
    } else if t == 13 {
        let x3 = a[t]
    } else if t == 14 {
        let x4 = a[t]
    } else if t == 15 {
        let x5 = a[t]
    } else if t == 16 {
        let x6 = a[t]
    } else if t == 17 {
        let x7 = a[t]
    }
}
";
    let scene = scene_with(|w| {
        scripted(w, "Bad", "bad.spk");
    });
    let mut s = sim(&scene, &[("bad.spk", bad)]);
    s.step_frames(20, DT);
    let errs = errors(&s);
    let note = ember_runtime::log::skipped_note(8);
    assert!(
        errs.iter()
            .any(|e| e.contains(&note) && e.contains("index 1 ")),
        "{errs:#?}"
    );
    // The first line, the eight others, and the note.
    assert_eq!(errs.len(), 10, "{errs:#?}");
}

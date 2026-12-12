//! The `mesh.*` RPC methods as an automation client uses them: block out a
//! deck, convert it, extrude, bevel and loop-cut it, cut a doorway with a
//! boolean, give faces a material, and check that the game's physics
//! collides with the result. Every edit is one undo step.

use ember_editor::core::EditorCore;
use ember_editor::rpc::methods::{Effects, dispatch};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EntityId, MeshSource};
use serde_json::{Value, json};

fn call(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, String> {
    let mut effects = Effects::default();
    dispatch(core, None, method, &params, &mut effects).map_err(|e| e.message)
}

fn ok(core: &mut EditorCore, method: &str, params: Value) -> Value {
    call(core, method, params).unwrap_or_else(|e| panic!("{method}: {e}"))
}

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    (dir, core)
}

/// The index of the face whose normal is `n`.
fn facing(mesh: &Value, n: [f32; 3]) -> u64 {
    let verts: Vec<Vec3> = mesh["vertices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            Vec3::new(
                v[0].as_f64().unwrap() as f32,
                v[1].as_f64().unwrap() as f32,
                v[2].as_f64().unwrap() as f32,
            )
        })
        .collect();
    let want = Vec3::from(n);
    mesh["faces"]
        .as_array()
        .unwrap()
        .iter()
        .position(|f| {
            let pts: Vec<Vec3> = f["vertices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| verts[i.as_u64().unwrap() as usize])
                .collect();
            let normal = ember_runtime::core::editable_mesh::polygon_normal(&pts);
            normal.abs_diff_eq(want, 1e-4)
        })
        .unwrap() as u64
}

#[test]
fn a_deck_is_converted_edited_and_cut_over_rpc() {
    let (_d, mut core) = project();
    let deck = ok(
        &mut core,
        "level.blockout_create",
        json!({"blockout": {"shape": {"Platform": {"width": 6.0, "depth": 4.0, "height": 0.5}}}}),
    );
    let id = deck["id"].as_u64().unwrap();
    assert_eq!(deck["parts"].as_array().unwrap().len(), 1);
    let undo = core.history.undo_len();
    let mesh = ok(&mut core, "mesh.convert", json!({"id": id}));
    assert_eq!(mesh["faces"].as_array().unwrap().len(), 6);
    assert_eq!(mesh["closed"], json!(true));
    assert_eq!(core.history.undo_len(), undo + 1);

    // Extrude the top up a metre: one undo step, the top stays selected.
    let top = facing(&mesh, [0.0, 1.0, 0.0]);
    let r = ok(
        &mut core,
        "mesh.extrude",
        json!({"id": id, "faces": [top], "distance": 1.0}),
    );
    assert_eq!(r["selection"]["faces"], json!([top]));
    assert_eq!(core.history.undo_len(), undo + 2);
    let mesh = ok(&mut core, "mesh.get", json!({"id": id}));
    assert_eq!(mesh["faces"].as_array().unwrap().len(), 10);
    // Bevel one edge of the new top, loop-cut a side.
    let edge = mesh["edges"][0].clone();
    ok(
        &mut core,
        "mesh.bevel",
        json!({"id": id, "edges": [edge], "width": 0.1}),
    );
    let mesh = ok(&mut core, "mesh.get", json!({"id": id}));
    assert_eq!(mesh["closed"], json!(true));
    // Errors are reported, with no undo step.
    let before = core.history.undo_len();
    let err = call(
        &mut core,
        "mesh.inset",
        json!({"id": id, "faces": [0], "amount": 100.0}),
    )
    .unwrap_err();
    assert!(err.contains("wider"), "{err}");
    assert!(call(&mut core, "mesh.extrude", json!({"id": id, "faces": [999]})).is_err());
    assert!(
        call(
            &mut core,
            "mesh.op",
            json!({"id": id, "op": {"op": "nope"}})
        )
        .is_err()
    );
    assert_eq!(core.history.undo_len(), before);

    // Cut a doorway with a cube cutter: the cutter goes, the deck is solid.
    let cutter = ok(
        &mut core,
        "entity.create",
        json!({"name": "Cutter", "components": {
            "transform": {"translation": [0.0, 1.0, 0.0], "scale": [1.0, 3.0, 1.0]},
            "mesh_renderer": {"mesh": {"Primitive": "Cube"}}}}),
    );
    let cutter = cutter["id"].as_u64().unwrap();
    let cut = ok(
        &mut core,
        "mesh.boolean",
        json!({"target": id, "cutter": cutter, "op": "subtract"}),
    );
    assert_eq!(cut["closed"], json!(true));
    assert!(!core.world.contains(EntityId(cutter)));
    // A ray straight down through the hole misses the deck now.
    let hit = ok(
        &mut core,
        "level.raycast",
        json!({"origin": [0.0, 5.0, 0.0], "direction": [0.0, -1.0, 0.0], "ground": false}),
    );
    assert!(
        hit["hit"].is_null() || hit["hit"]["entity"] != json!(id),
        "{hit}"
    );
    // ... but not beside it.
    let hit = ok(
        &mut core,
        "level.raycast",
        json!({"origin": [2.0, 5.0, 0.0], "direction": [0.0, -1.0, 0.0], "ground": false}),
    );
    assert_eq!(hit["hit"]["entity"], json!(id));
    assert!((hit["hit"]["point"][1].as_f64().unwrap() - 1.5).abs() < 1e-4);

    // Undo the boolean: the cutter is back.
    ok(&mut core, "history.undo", json!({}));
    assert!(core.world.contains(EntityId(cutter)));
    ok(&mut core, "history.redo", json!({}));

    // A face material, by asset.
    std::fs::create_dir_all(core.project_dir.join("materials")).unwrap();
    std::fs::write(
        core.project_dir.join("materials/trim.material.ron"),
        "(base_color: (0.2, 0.4, 0.9, 1.0))",
    )
    .unwrap();
    let r = ok(
        &mut core,
        "mesh.set_face_material",
        json!({"id": id, "faces": [0], "material": "materials/trim.material.ron"}),
    );
    assert_eq!(r["slot"], json!(1));
    let mesh = ok(&mut core, "mesh.get", json!({"id": id}));
    assert_eq!(mesh["slots"][1], json!("materials/trim.material.ron"));
    ok(
        &mut core,
        "mesh.set_face_uv",
        json!({"id": id, "faces": [0], "scale": [2.0, 2.0], "rotation": 45.0}),
    );
    let mesh = ok(&mut core, "mesh.get", json!({"id": id}));
    assert_eq!(mesh["faces"][0]["uv"]["rotation"], json!(45.0));

    // The game sees it: in play mode a box dropped onto the deck rests on it.
    let ball = ok(
        &mut core,
        "entity.create",
        json!({"name": "Ball", "components": {
            "transform": {"translation": [2.0, 4.0, 0.0]},
            "mesh_renderer": {"mesh": {"Primitive": "Cube"}},
            "rigid_body": {"body_type": "Dynamic"},
            "collider": {}}}),
    );
    let ball = ball["id"].as_u64().unwrap();
    ok(&mut core, "play.start", json!({}));
    ok(&mut core, "play.step", json!({"frames": 180}));
    let y = core
        .active_world()
        .global_transform(EntityId(ball))
        .translation()
        .y;
    assert!(
        (y - 2.0).abs() < 0.1,
        "the box rests on the 1.5 m deck top: {y}"
    );
    ok(&mut core, "play.stop", json!({}));
    assert!(matches!(
        core.world
            .get::<ember_runtime::core::MeshRenderer>(EntityId(id))
            .map(|m| m.mesh.clone()),
        Some(MeshSource::Editable(_))
    ));
}

#[test]
fn convert_and_boolean_refuse_what_they_cannot_do() {
    let (_d, mut core) = project();
    let empty = ok(&mut core, "entity.create", json!({"name": "Empty"}));
    let empty = empty["id"].as_u64().unwrap();
    let err = call(&mut core, "mesh.convert", json!({"id": empty})).unwrap_err();
    assert!(err.contains("no mesh"), "{err}");
    let err = call(&mut core, "mesh.get", json!({"id": empty})).unwrap_err();
    assert!(err.contains("not an editable mesh"), "{err}");
    let err = call(
        &mut core,
        "mesh.boolean",
        json!({"target": empty, "cutter": empty, "op": "union"}),
    )
    .unwrap_err();
    assert!(err.contains("two different"), "{err}");
    let err = call(
        &mut core,
        "mesh.boolean",
        json!({"target": empty, "cutter": 9999, "op": "carve"}),
    )
    .unwrap_err();
    assert!(err.contains("subtract"), "{err}");
}

#[test]
fn mesh_create_makes_a_solid_editable_box_and_cylinder() {
    let (_d, mut core) = project();
    let undo = core.history.undo_len();
    let b = ok(
        &mut core,
        "mesh.create",
        json!({"shape": "box", "size": [4, 3, 0.5], "position": [1, 0, 6]}),
    );
    assert_eq!(core.history.undo_len(), undo + 1);
    assert_eq!(b["faces"].as_array().unwrap().len(), 6);
    assert_eq!(b["closed"], json!(true));
    let id = EntityId(b["id"].as_u64().unwrap());
    let (lo, hi) = core.editable_mesh(id).unwrap().bounds().unwrap();
    assert!((hi - lo - Vec3::new(4.0, 3.0, 0.5)).length() < 1e-5);
    assert!(core.world.has::<ember_runtime::core::Collider>(id));
    let c = ok(
        &mut core,
        "mesh.create",
        json!({"shape": "cylinder", "size": [2, 1, 2], "sides": 8, "name": "Pillar"}),
    );
    // Eight sides and two caps.
    assert_eq!(c["faces"].as_array().unwrap().len(), 10);
    let id = EntityId(c["id"].as_u64().unwrap());
    assert_eq!(core.world.name(id), "Pillar");
    for (params, needle) in [
        (json!({"shape": "cone"}), "box"),
        (json!({"shape": "box", "size": [0, 1, 1]}), "size"),
        (json!({"shape": "cylinder", "sides": 2}), "sides"),
    ] {
        let e = call(&mut core, "mesh.create", params).unwrap_err();
        assert!(e.contains(needle), "{e}");
    }
}

#[test]
fn play_characters_reports_the_ground_and_walls_a_character_touches() {
    let (dir, mut core) = project();
    std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/runner.spk"),
        "fn on_fixed_update(dt: float) {\n    self.walk(vec3(3, 0, 0), dt)\n}\n",
    )
    .unwrap();
    ok(
        &mut core,
        "entity.create",
        json!({"name": "Ground", "components": {
            "transform": {"translation": [0.0, -0.5, 0.0], "scale": [20.0, 1.0, 20.0]},
            "rigid_body": {"body_type": "Fixed"},
            "collider": {}}}),
    );
    ok(
        &mut core,
        "mesh.create",
        json!({"shape": "box", "size": [1.0, 3.0, 4.0], "position": [3.0, 1.5, 0.0], "name": "Wall"}),
    );
    let hero = ok(
        &mut core,
        "entity.create",
        json!({"name": "Hero", "components": {
            "transform": {"translation": [0.0, 1.0, 0.0]},
            "rigid_body": {"body_type": "KinematicPosition"},
            "collider": {},
            "character_controller": {},
            "script": {"path": "scripts/runner.spk"}}}),
    );
    let hero = hero["id"].as_u64().unwrap();
    // A shape is replaced whole (a partial object would merge into the box).
    ok(
        &mut core,
        "component.set",
        json!({"id": hero, "component": "collider",
               "value": {"shape": {"Capsule": {"half_height": 0.5, "radius": 0.5}}}}),
    );
    // Not playing: nothing to report.
    let none = ok(&mut core, "play.characters", json!({}));
    assert_eq!(none["characters"], json!([]));

    ok(&mut core, "play.start", json!({}));
    ok(&mut core, "play.step", json!({"frames": 120}));
    let got = ok(&mut core, "play.characters", json!({}));
    let list = got["characters"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{got}");
    let c = &list[0];
    assert_eq!(c["id"], json!(hero));
    assert_eq!(c["name"], json!("Hero"));
    assert_eq!(c["moved"], json!(true));
    assert_eq!(c["grounded"], json!(true), "{c}");
    assert_eq!(c["on_wall"], json!(true), "ran into the wall: {c}");
    let x = c["position"][0].as_f64().unwrap();
    assert!((x - 2.0).abs() < 0.05, "stopped against the wall: {c}");
    assert!(c["ground_point"][1].as_f64().unwrap().abs() < 0.05, "{c}");
    assert!(c["ground_normal"][1].as_f64().unwrap() > 0.99, "{c}");
    assert!(
        c["wall_normal"][0].as_f64().unwrap() < -0.99,
        "the wall faces back at it: {c}"
    );

    // The scene view's collision overlay draws it (green: grounded).
    let mut lines = Vec::new();
    ember_editor::gui::viewport::character_lines(&mut lines, &core);
    assert!(lines.len() > 20, "{} lines", lines.len());
    ok(&mut core, "play.stop", json!({}));
    let mut lines = Vec::new();
    ember_editor::gui::viewport::character_lines(&mut lines, &core);
    assert!(lines.is_empty());
}

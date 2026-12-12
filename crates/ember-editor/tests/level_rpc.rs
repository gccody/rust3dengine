//! Level-design RPC methods as automation uses them: `level.arrange`,
//! `level.place_prefab` with `yaw_degrees` and `beside`, the default door
//! wall on the navmesh, a damaged wall in a scene file, the brush edits,
//! the scatter brush and prefab variants.

use ember_editor::core::EditorCore;
use ember_editor::core::blockout::validate;
use ember_editor::rpc::methods::{Effects, dispatch};
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::{Blockout, BlockoutShape, EntityId, Transform};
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

fn at(core: &mut EditorCore, name: &str, p: Vec3) -> EntityId {
    core.create_entity(name, None, Some(Transform::from_translation(p)))
        .unwrap()
}

fn pos(core: &EditorCore, id: EntityId) -> Vec3 {
    core.world.global_transform(id).translation()
}

#[test]
fn arrange_aligns_distributes_and_snaps_in_one_undo_step_each() {
    let (_d, mut core) = project();
    let a = at(&mut core, "A", Vec3::new(0.0, 0.0, 0.0));
    let b = at(&mut core, "B", Vec3::new(1.0, 7.0, 2.0));
    let c = at(&mut core, "C", Vec3::new(2.0, 4.0, 4.3));
    let ids = json!([a.0, b.0, c.0]);
    let undo = core.history.undo_len();
    // Distribute along Y between the outermost two (0 and 7), order kept.
    let r = ok(
        &mut core,
        "level.arrange",
        json!({"ids": ids, "op": "distribute_y"}),
    );
    assert_eq!(r["moved"], 1, "{r}");
    assert!((pos(&core, c).y - 3.5).abs() < 1e-5, "{}", pos(&core, c));
    assert_eq!(core.history.undo_len(), undo + 1);
    // Align Z to the first object.
    ok(
        &mut core,
        "level.arrange",
        json!({"ids": ids, "op": "align_z"}),
    );
    assert_eq!(pos(&core, b).z, 0.0);
    assert_eq!(pos(&core, c).z, 0.0);
    // Snap pivots to a 2 m grid.
    ok(
        &mut core,
        "level.arrange",
        json!({"ids": [c.0], "op": "snap_to_grid", "step": 2.0}),
    );
    assert!(pos(&core, c).abs_diff_eq(Vec3::new(2.0, 4.0, 0.0), 1e-5));
    assert_eq!(core.history.undo_len(), undo + 3);
    core.undo().unwrap();
    core.undo().unwrap();
    core.undo().unwrap();
    assert!(pos(&core, c).abs_diff_eq(Vec3::new(2.0, 4.0, 4.3), 1e-5));
    // Bad requests are refused and change nothing.
    for bad in [
        json!({"ids": ids, "op": "align_w"}),
        json!({"ids": [a.0], "op": "align_x"}),
        json!({"ids": [a.0], "op": "snap_to_grid", "step": 0.0}),
        json!({"ids": [a.0], "op": "snap_to_grid", "step": -1.0}),
        json!({"ids": [a.0], "op": "snap_to_grid", "step": 1e30}),
        json!({"ids": [999_999], "op": "snap_to_grid"}),
        json!({"ids": [a.0]}),
    ] {
        assert!(
            call(&mut core, "level.arrange", bad.clone()).is_err(),
            "{bad}"
        );
    }
    assert_eq!(core.history.undo_len(), undo);
}

#[test]
fn place_prefab_turns_and_nests_beside_the_given_entity() {
    let (_d, mut core) = project();
    // A prefab: a 1 m cube.
    let src = core.create_entity("Crate", None, None).unwrap();
    ok(
        &mut core,
        "component.set",
        json!({"id": src.0, "component": "mesh_renderer", "value": {"mesh": {"Primitive": "Cube"}}}),
    );
    ok(
        &mut core,
        "prefab.create",
        json!({"id": src.0, "path": "prefabs/crate.prefab.ron"}),
    );
    ok(&mut core, "entity.delete", json!({"id": src.0}));
    // A folder with one piece, and a piece at the root.
    let level = core.create_entity("Level", None, None).unwrap();
    let wall = core.create_entity("Wall", Some(level), None).unwrap();
    ok(
        &mut core,
        "component.set",
        json!({"id": wall.0, "component": "mesh_renderer", "value": {"mesh": {"Primitive": "Cube"}}}),
    );
    let place = |core: &mut EditorCore, x: f32, extra: Value| {
        let mut p = json!({
            "path": "prefabs/crate.prefab.ron",
            "origin": [x, 10.0, 0.0],
            "direction": [0.0, -1.0, 0.0],
        });
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        let r = ok(core, "level.place_prefab", p);
        EntityId(r["id"].as_u64().unwrap())
    };
    // Turned a quarter about +Y.
    let turned = place(&mut core, 6.0, json!({"yaw_degrees": 90.0}));
    let rot = core.world.global_transform(turned).to_transform().rotation;
    assert!(
        rot.abs_diff_eq(Quat::from_rotation_y(std::f32::consts::FRAC_PI_2), 1e-4),
        "{rot}"
    );
    assert_eq!(core.world.parent(turned), None, "no beside: the root list");
    // Beside a group: inside it, numbered.
    let inside = place(&mut core, 9.0, json!({"beside": level.0}));
    assert_eq!(core.world.parent(inside), Some(level));
    assert_eq!(core.world.name(inside), "Crate (2)");
    // Beside a piece in the group: right after it.
    let after = place(&mut core, 12.0, json!({"beside": wall.0}));
    assert_eq!(
        core.world.children_ordered(level),
        vec![wall, after, inside]
    );
    // Every placement rests on the ground, keeps no override, and is one
    // undo step; bad arguments are refused.
    for (id, x) in [(turned, 6.0), (inside, 9.0), (after, 12.0)] {
        let p = pos(&core, id);
        assert!((p.y - 0.5).abs() < 1e-4 && (p.x - x).abs() < 1e-4, "{p}");
        let o = ok(&mut core, "prefab.overrides", json!({"id": id.0}));
        assert_eq!(o.as_array().map(Vec::len), Some(0), "{o}");
    }
    let undo = core.history.undo_len();
    place(&mut core, 15.0, json!({}));
    assert_eq!(core.history.undo_len(), undo + 1);
    // With an active folder (and no `beside`): into it.
    let props = ok(&mut core, "entity.create_folder", json!({"name": "Props"}));
    let props = EntityId(props["id"].as_u64().unwrap());
    ok(&mut core, "entity.active_folder", json!({"id": props.0}));
    let filed = place(&mut core, 18.0, json!({}));
    assert_eq!(core.world.parent(filed), Some(props));
    ok(&mut core, "entity.active_folder", json!({"id": null}));
    for bad in [json!({"beside": 999_999}), json!({"yaw_degrees": "east"})] {
        let mut p = json!({
            "path": "prefabs/crate.prefab.ron",
            "origin": [6.0, 10.0, 0.0],
            "direction": [0.0, -1.0, 0.0],
        });
        for (k, v) in bad.as_object().unwrap() {
            p[k] = v.clone();
        }
        assert!(call(&mut core, "level.place_prefab", p).is_err(), "{bad}");
    }
}

/// A prefab of a 1 m cube at `prefabs/crate.prefab.ron`.
fn crate_prefab(core: &mut EditorCore) {
    let src = core.create_entity("Crate", None, None).unwrap();
    ok(
        core,
        "component.set",
        json!({"id": src.0, "component": "mesh_renderer", "value": {"mesh": {"Primitive": "Cube"}}}),
    );
    ok(
        core,
        "prefab.create",
        json!({"id": src.0, "path": "prefabs/crate.prefab.ron"}),
    );
    ok(core, "entity.delete", json!({"id": src.0}));
}

#[test]
fn placed_and_dropped_objects_tilt_with_the_surface_when_aligned() {
    let (_d, mut core) = project();
    crate_prefab(&mut core);
    // A wide slab tilted 30° about Z, away from the new scene's objects: a
    // slope whose normal leans towards -X.
    let tilt = Quat::from_rotation_z(30f32.to_radians());
    let slope = core
        .create_entity(
            "Slope",
            None,
            Some(Transform {
                translation: Vec3::new(40.0, 0.0, 0.0),
                rotation: tilt,
                scale: Vec3::new(20.0, 1.0, 20.0),
            }),
        )
        .unwrap();
    ok(
        &mut core,
        "component.set",
        json!({"id": slope.0, "component": "mesh_renderer", "value": {"mesh": {"Primitive": "Cube"}}}),
    );
    let n = tilt * Vec3::Y;
    let place = |core: &mut EditorCore, align: Option<bool>| {
        let mut p = json!({
            "path": "prefabs/crate.prefab.ron",
            "origin": [40.0, 10.0, 0.0],
            "direction": [0.0, -1.0, 0.0],
        });
        if let Some(a) = align {
            p["align"] = json!(a);
        }
        let r = ok(core, "level.place_prefab", p);
        let hit = Vec3::from_slice(
            &r["point"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_f64().unwrap() as f32)
                .collect::<Vec<_>>(),
        );
        (EntityId(r["id"].as_u64().unwrap()), hit)
    };
    // Aligned: the crate's up is the slope's normal and its base sits on
    // the slope (its centre half a metre out along the normal).
    let (tilted, hit) = place(&mut core, Some(true));
    let t = core.world.global_transform(tilted).to_transform();
    assert!(
        (t.rotation * Vec3::Y).abs_diff_eq(n, 1e-4),
        "{}",
        t.rotation
    );
    assert!(
        (t.translation - (hit + n * 0.5)).length() < 1e-3,
        "{} vs {}",
        t.translation,
        hit + n * 0.5
    );
    // Not aligned (the default): the prefab's own, level rotation.
    let (level, _) = place(&mut core, None);
    let r = core.world.global_transform(level).to_transform().rotation;
    assert!(r.abs_diff_eq(Quat::IDENTITY, 1e-5), "{r}");
    assert!(
        call(
            &mut core,
            "level.place_prefab",
            json!({"path": "prefabs/crate.prefab.ron", "origin": [0, 10, 0], "direction": [0, -1, 0], "align": "yes"})
        )
        .is_err()
    );

    // A drop (the scene view's): under a turned, moved parent, settled on
    // a point of the slope with and without alignment.
    let parent = core
        .create_entity(
            "Props",
            None,
            Some(Transform {
                translation: Vec3::new(1.0, 2.0, 0.0),
                rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
                scale: Vec3::ONE,
            }),
        )
        .unwrap();
    let cube = core
        .create_entity(
            "Box",
            Some(parent),
            Some(Transform::from_translation(Vec3::new(0.0, 3.0, 2.0))),
        )
        .unwrap();
    ok(
        &mut core,
        "component.set",
        json!({"id": cube.0, "component": "mesh_renderer", "value": {"mesh": {"Primitive": "Cube"}}}),
    );
    let start = core.world.global_transform(cube).to_transform();
    let point = Vec3::new(2.0, 0.3, -1.0);
    core.settle_dropped(cube, point, Vec3::Y, false).unwrap();
    let g = core.world.global_transform(cube).to_transform();
    assert!(g.rotation.abs_diff_eq(start.rotation, 1e-5));
    assert!(
        g.translation.abs_diff_eq(
            Vec3::new(start.translation.x, 0.8, start.translation.z),
            1e-4
        ),
        "rests straight down: {}",
        g.translation
    );
    core.settle_dropped(cube, point, n, true).unwrap();
    let g = core.world.global_transform(cube).to_transform();
    assert!(
        (g.rotation * Vec3::Y).abs_diff_eq(n, 1e-4),
        "{}",
        g.rotation
    );
    assert!(
        (g.rotation * Vec3::X).y.abs() > 0.1 || (g.rotation * Vec3::Z).y.abs() > 0.1,
        "tilted, keeping its heading"
    );
    assert!(
        (g.translation - (point + n * 0.5)).length() < 1e-3,
        "{}",
        g.translation
    );
    assert_eq!(core.world.parent(cube), Some(parent), "still nested");
    assert!(core.settle_dropped(cube, Vec3::NAN, n, true).is_err());
    assert!(
        core.settle_dropped(EntityId(999_999), point, n, true)
            .is_err()
    );
}

#[test]
fn the_default_doorway_is_on_the_navmesh() {
    // A long wall across the floor with the default door in the middle:
    // the only way from one side to the other is through the doorway.
    let (_d, mut core) = project();
    let door = match BlockoutShape::DEFAULT_DOOR_WALL {
        BlockoutShape::Wall {
            height,
            thickness,
            opening_width,
            opening_height,
            sill,
            offset,
            ..
        } => {
            json!({"Wall": {"length": 20.4, "height": height, "thickness": thickness, "opening_width": opening_width, "opening_height": opening_height, "sill": sill, "offset": offset}})
        }
        _ => unreachable!(),
    };
    ok(
        &mut core,
        "level.blockout_create",
        json!({"blockout": {"shape": door}, "position": [0.0, 0.0, 5.0]}),
    );
    ok(
        &mut core,
        "entity.create",
        json!({"name": "NavMesh", "components": {"nav_mesh_surface": {}}}),
    );
    ok(&mut core, "nav.bake", json!({}));
    let path = ok(
        &mut core,
        "nav.path",
        json!({"from": [3.0, 0.0, 0.0], "to": [3.0, 0.0, 8.0]}),
    );
    assert_eq!(path["found"], true, "{path}");
    assert_eq!(path["partial"], false, "the agent fits through: {path}");
    // It goes round through the doorway (x near 0), not through the wall.
    assert!(path["length"].as_f64().unwrap() > 8.0, "{path}");
}

#[test]
fn a_damaged_wall_in_a_scene_file_is_repaired_on_load() {
    let (dir, mut core) = project();
    let id = core
        .create_blockout(BlockoutShape::DEFAULT_DOOR_WALL, None, Transform::default())
        .unwrap();
    core.save_scene(None).unwrap();
    let path = dir.path().join(&core.scene_path);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("opening_height: 2.3"), "{text}");
    std::fs::write(
        &path,
        text.replacen("opening_height: 2.3", "opening_height: NaN", 1),
    )
    .unwrap();
    let scene = core.scene_path.clone();
    core.open_scene(&scene).unwrap();
    let shape = core.world.get::<Blockout>(id).unwrap().shape;
    assert!(validate(&shape).is_ok(), "{shape:?}");
    assert!(
        core.log
            .entries()
            .any(|e| e.message.contains("invalid parameters")),
        "the repair is reported"
    );
    // Editing it works (no panic, parts rebuilt).
    let wider = match shape {
        BlockoutShape::Wall {
            height,
            thickness,
            opening_width,
            opening_height,
            sill,
            offset,
            ..
        } => BlockoutShape::Wall {
            length: 6.0,
            height,
            thickness,
            opening_width,
            opening_height,
            sill,
            offset,
        },
        other => other,
    };
    core.set_blockout(id, wider).unwrap();
}

#[test]
fn brush_edits_resize_a_face_and_extrude_a_new_box() {
    let (_d, mut core) = project();
    let id = ok(
        &mut core,
        "entity.create",
        json!({"name": "Floor", "components": {"mesh_renderer": {"mesh": {"Primitive": "Cube"}}}}),
    )["id"]
        .as_u64()
        .unwrap();
    // Lengthen from -X to exactly 3 m: +X stays at 0.5.
    let r = ok(
        &mut core,
        "level.resize_face",
        json!({"id": id, "face": "-x", "size": 3.0}),
    );
    let t = &r["transform"];
    assert!((t["scale"][0].as_f64().unwrap() - 3.0).abs() < 1e-5, "{r}");
    assert!(
        (t["translation"][0].as_f64().unwrap() - -1.0).abs() < 1e-5,
        "{r}"
    );
    // A 2 m box out of the top.
    let r = ok(
        &mut core,
        "level.extrude_face",
        json!({"id": id, "face": "+y", "distance": 2.0}),
    );
    let block = EntityId(r["id"].as_u64().unwrap());
    let p = pos(&core, block);
    assert!(p.abs_diff_eq(Vec3::new(-1.0, 1.5, 0.0), 1e-4), "{p}");
    assert!(
        call(
            &mut core,
            "level.extrude_face",
            json!({"id": id, "face": "up", "distance": 1})
        )
        .is_err()
    );
    assert!(
        call(
            &mut core,
            "level.resize_face",
            json!({"id": id, "face": "+x"})
        )
        .is_err()
    );
}

#[test]
fn blockout_pieces_extrude_new_pieces() {
    let (_d, mut core) = project();
    let r = ok(
        &mut core,
        "level.blockout_create",
        json!({"blockout": {"shape": {"Ramp": {"height": 2.0, "length": 6.0, "width": 3.0}}}, "position": [0.0, 0.0, 0.0]}),
    );
    let ramp = r["id"].as_u64().unwrap();
    // A 4 m landing level with the ramp's top, beyond its high end.
    let r = ok(
        &mut core,
        "level.extrude_blockout",
        json!({"id": ramp, "side": "+z", "distance": 4.0}),
    );
    let landing = EntityId(r["id"].as_u64().unwrap());
    let p = pos(&core, landing);
    assert!(p.abs_diff_eq(Vec3::new(0.0, 0.0, 8.0), 1e-4), "{p}");
    assert_eq!(
        core.world.get::<Blockout>(landing).unwrap().shape,
        BlockoutShape::Platform {
            width: 3.0,
            depth: 4.0,
            height: 2.0
        }
    );
    // Bad sides, distances and pieces are refused with a reason.
    for bad in [
        json!({"id": ramp, "side": "up", "distance": 1.0}),
        json!({"id": ramp, "side": "+z", "distance": 0.0}),
        json!({"id": ramp, "side": "-z", "distance": 1.0}),
        json!({"id": ramp, "side": "+z"}),
    ] {
        assert!(
            call(&mut core, "level.extrude_blockout", bad.clone()).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn scatter_paints_and_erases_prefabs_one_stroke_per_step() {
    let (_d, mut core) = project();
    let rock = ok(
        &mut core,
        "entity.create",
        json!({"name": "Rock", "components": {"mesh_renderer": {"mesh": {"Primitive": "Cube"}}}}),
    )["id"]
        .as_u64()
        .unwrap();
    let path = core
        .create_prefab(EntityId(rock), "prefabs/rock.prefab.ron")
        .unwrap();
    let undo = core.history.undo_len();
    let r = ok(
        &mut core,
        "level.scatter",
        json!({"prefabs": [path], "points": [[20, 0, 0], [22, 0, 0]], "radius": 2, "density": 1, "seed": 4}),
    );
    let placed = r["placed"].as_array().unwrap().len();
    assert!(placed >= 10, "{r}");
    assert_eq!(core.history.undo_len(), undo + 1);
    let r = ok(
        &mut core,
        "level.scatter",
        json!({"prefabs": [path], "points": [[20, 0, 0]], "radius": 30, "erase": true}),
    );
    assert_eq!(r["erased"].as_u64().unwrap() as usize, placed, "{r}");
    assert!(
        core.world.contains(EntityId(rock)),
        "the original is not scattered"
    );
    assert!(call(&mut core, "level.scatter", json!({"prefabs": [path]})).is_err());
    assert!(
        call(
            &mut core,
            "level.scatter",
            json!({"prefabs": [path], "points": [[0, 0, 0]], "radius": -1})
        )
        .is_err()
    );
    // Surface filters: only the selected Rock's top (none without a
    // selection), only gentle slopes, no props poking into others.
    for bad in [
        json!({"prefabs": [path], "points": [[0, 0, 0]], "surfaces": "walls"}),
        json!({"prefabs": [path], "points": [[0, 0, 0]], "max_slope": 120}),
        json!({"prefabs": [path], "points": [[0, 0, 0]], "surfaces": "selected"}),
    ] {
        assert!(
            call(&mut core, "level.scatter", bad.clone()).is_err(),
            "{bad}"
        );
    }
    // The Rock away from the default scene's cube.
    core.world
        .insert(
            EntityId(rock),
            Transform::from_translation(Vec3::new(-30.0, 0.5, 0.0)),
        )
        .unwrap();
    core.world.update_global_transforms();
    core.selection.set(Some(EntityId(rock)));
    let r = ok(
        &mut core,
        "level.scatter",
        json!({"prefabs": [path], "points": [[-30, 1, 0]], "radius": 3, "density": 5,
               "surfaces": "selected", "max_slope": 30, "avoid_overlaps": true, "seed": 2}),
    );
    let on_rock = r["placed"].as_array().unwrap();
    assert!(!on_rock.is_empty(), "{r}");
    for id in on_rock {
        let p = core
            .world
            .global_transform(EntityId(id.as_u64().unwrap()))
            .translation();
        assert!(
            p.y > 1.4 && (p.x + 30.0).abs() <= 0.5 && p.z.abs() <= 0.5,
            "{p}"
        );
    }
}

#[test]
fn prefab_variants_over_rpc() {
    let (_d, mut core) = project();
    let rock = ok(
        &mut core,
        "entity.create",
        json!({"name": "Rock", "components": {"mesh_renderer": {"mesh": {"Primitive": "Cube"}}}}),
    )["id"]
        .as_u64()
        .unwrap();
    let base = ok(
        &mut core,
        "prefab.create",
        json!({"id": rock, "path": "prefabs/rock.prefab.ron"}),
    )["path"]
        .as_str()
        .unwrap()
        .to_string();
    let r = ok(
        &mut core,
        "prefab.create_variant",
        json!({"base": base, "path": "prefabs/mossy_rock.prefab.ron"}),
    );
    assert_eq!(r["path"], "prefabs/mossy_rock.prefab.ron");
    let r = ok(
        &mut core,
        "prefab.base",
        json!({"path": "prefabs/mossy_rock.prefab.ron"}),
    );
    assert_eq!(r["base"], json!(base));
    let r = ok(&mut core, "prefab.base", json!({"path": base}));
    assert!(r["base"].is_null());
    assert!(
        call(
            &mut core,
            "prefab.create_variant",
            json!({"base": "prefabs/none.prefab.ron", "path": "prefabs/y.prefab.ron"})
        )
        .is_err()
    );
}

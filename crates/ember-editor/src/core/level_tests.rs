//! Level-design operations through `EditorCore`: ray casts against mesh
//! triangles, vertex snapping, surface placement, array duplication,
//! parametric blockout pieces, and following renamed scene files on undo.

use super::*;
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::{
    BLOCKOUT_PART_TAG, Blockout, BlockoutShape, Inactive, MeshRenderer, Primitive, Tags,
};

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    (dir, core)
}

fn cube_at(core: &mut EditorCore, name: &str, pos: Vec3, scale: Vec3) -> EntityId {
    let id = core
        .create_entity(
            name,
            None,
            Some(Transform::from_translation(pos).with_scale(scale)),
        )
        .unwrap();
    core.edit("mesh", |w, _| {
        w.insert(
            id,
            MeshRenderer::primitive(Primitive::Cube, Default::default()),
        )
        .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    id
}

fn pos(core: &EditorCore, id: EntityId) -> Vec3 {
    core.world.global_transform(id).translation()
}

#[test]
fn raycasts_hit_triangles_with_normals_and_skip_what_they_should() {
    let (_d, mut core) = project();
    let cube = core.world.find_by_name("Cube").unwrap();
    // Straight down onto the starter cube's top (y = 1).
    let hit = core
        .raycast_surface(Vec3::new(0.2, 5.0, 0.1), Vec3::NEG_Y, &[], true)
        .unwrap();
    assert_eq!(hit.entity, Some(cube));
    assert!(hit.point.abs_diff_eq(Vec3::new(0.2, 1.0, 0.1), 1e-4));
    assert!(hit.normal.abs_diff_eq(Vec3::Y, 1e-4));
    assert!((hit.distance - 4.0).abs() < 1e-4);
    // Sideways onto its +X face, through a rotated, scaled cube.
    let wall = cube_at(
        &mut core,
        "Wall",
        Vec3::new(5.0, 1.0, 0.0),
        Vec3::new(1.0, 2.0, 4.0),
    );
    core.edit("turn", |w, _| {
        let mut t = *w.get::<Transform>(wall).unwrap();
        t.rotation = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        w.insert(wall, t).map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let hit = core
        .raycast_surface(Vec3::new(20.0, 1.0, 0.0), Vec3::NEG_X, &[], false)
        .unwrap();
    assert_eq!(hit.entity, Some(wall));
    assert!((hit.point.x - 7.0).abs() < 1e-4, "{}", hit.point);
    assert!(hit.normal.abs_diff_eq(Vec3::X, 1e-4), "{}", hit.normal);
    // Excluding an object (and its children) lets the ray through; the
    // floor plane is a mesh too.
    let hit = core
        .raycast_surface(Vec3::new(0.2, 5.0, 0.1), Vec3::NEG_Y, &[cube], false)
        .unwrap();
    assert_eq!(hit.entity, core.world.find_by_name("Floor"));
    // Hidden and inactive meshes are ignored.
    let floor = core.world.find_by_name("Floor").unwrap();
    core.edit("hide", |w, _| {
        w.get_mut::<MeshRenderer>(floor).unwrap().visible = false;
        w.insert(cube, Inactive {})
            .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    assert!(
        core.raycast_surface(Vec3::new(0.2, 5.0, 0.1), Vec3::NEG_Y, &[], false)
            .is_none()
    );
    // The ground plane catches what misses everything.
    let ground = core
        .raycast_surface(
            Vec3::new(0.0, 5.0, 0.0),
            Vec3::new(-1.0, -1.0, 0.0),
            &[],
            true,
        )
        .unwrap();
    assert_eq!(ground.entity, None);
    assert!(ground.point.abs_diff_eq(Vec3::new(-5.0, 0.0, 0.0), 1e-4));
    // Degenerate rays hit nothing.
    assert!(
        core.raycast_surface(Vec3::ZERO, Vec3::ZERO, &[], true)
            .is_none()
    );
    assert!(
        core.raycast_surface(Vec3::splat(f32::NAN), Vec3::Y, &[], true)
            .is_none()
    );
}

#[test]
fn vertex_snap_moves_a_corner_exactly_onto_another() {
    let (_d, mut core) = project();
    let a = core.world.find_by_name("Cube").unwrap();
    let b = cube_at(&mut core, "B", Vec3::new(3.2, 0.5, 0.3), Vec3::ONE);
    let undo = core.history.undo_len();
    // Grab A's +X+Y+Z corner and drop it on B's -X+Y+Z corner.
    let snap = core
        .snap_vertex(
            &[a],
            Vec3::new(2.75, 1.0, 0.8),
            Some(Vec3::new(0.5, 1.0, 0.5)),
            1.0,
        )
        .unwrap();
    assert!(snap.source.abs_diff_eq(Vec3::new(0.5, 1.0, 0.5), 1e-5));
    assert!(snap.target.abs_diff_eq(Vec3::new(2.7, 1.0, 0.8), 1e-5));
    assert!(pos(&core, a).abs_diff_eq(Vec3::new(2.2, 0.5, 0.3), 1e-5));
    assert_eq!(core.history.undo_len(), undo + 1, "one undo step");
    core.undo().unwrap();
    assert!(pos(&core, a).abs_diff_eq(Vec3::new(0.0, 0.5, 0.0), 1e-5));
    // Its own vertices never count; nothing in range is an error.
    let err = core
        .snap_vertex(&[a], Vec3::new(0.5, 1.0, 0.5), None, 0.1)
        .unwrap_err();
    assert!(err.to_string().contains("no scene vertex"), "{err}");
    assert!(
        core.snap_vertex(&[a], Vec3::splat(f32::NAN), None, 1.0)
            .is_err()
    );
    assert!(core.snap_vertex(&[a], Vec3::ZERO, None, -1.0).is_err());
    assert!(
        core.snap_vertex(&[EntityId(9999)], Vec3::ZERO, None, 1.0)
            .is_err()
    );
    assert!(core.snap_vertex(&[], Vec3::ZERO, None, 1.0).is_err());
    // An object without a mesh snaps by its origin.
    let empty = core
        .create_entity("Marker", None, Some(Transform::from_translation(Vec3::ONE)))
        .unwrap();
    core.snap_vertex(&[empty], Vec3::new(3.6, 1.1, 0.8), None, 0.5)
        .unwrap();
    assert!(pos(&core, empty).abs_diff_eq(Vec3::new(3.7, 1.0, 0.8), 1e-5));
    let _ = b;
}

#[test]
fn placing_on_a_surface_rests_and_optionally_aligns() {
    let (_d, mut core) = project();
    let cube = core.world.find_by_name("Cube").unwrap();
    // A 45° ramp-like block to land on.
    let slope = cube_at(
        &mut core,
        "Slope",
        Vec3::new(6.0, 0.0, 0.0),
        Vec3::new(4.0, 1.0, 4.0),
    );
    core.edit("tilt", |w, _| {
        let mut t = *w.get::<Transform>(slope).unwrap();
        t.rotation = Quat::from_rotation_z(std::f32::consts::FRAC_PI_4);
        w.insert(slope, t).map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    // On the floor first: straight down at (-4, 0, 3).
    let hit = core
        .place_on_surface(&[cube], Vec3::new(-4.0, 10.0, 3.0), Vec3::NEG_Y, false)
        .unwrap();
    assert_eq!(hit.entity, core.world.find_by_name("Floor"));
    assert!(pos(&core, cube).abs_diff_eq(Vec3::new(-4.0, 0.5, 3.0), 1e-4));
    // Onto the slope, aligned: the cube's up follows the normal and its
    // bottom face touches the surface.
    let hit = core
        .place_on_surface(&[cube], Vec3::new(6.0, 10.0, 0.0), Vec3::NEG_Y, true)
        .unwrap();
    assert_eq!(hit.entity, Some(slope));
    let n = hit.normal;
    assert!(
        n.abs_diff_eq(Vec3::new(-1.0, 1.0, 0.0).normalize(), 1e-4),
        "{n}"
    );
    let t = core.world.global_transform(cube).to_transform();
    assert!((t.rotation * Vec3::Y).abs_diff_eq(n, 1e-4));
    assert!((t.translation - hit.point).dot(n) - 0.5 < 1e-4);
    // Both placements are undoable steps.
    core.undo().unwrap();
    core.undo().unwrap();
    assert!(pos(&core, cube).abs_diff_eq(Vec3::new(0.0, 0.5, 0.0), 1e-4));
    // A ray into the sky has nothing to land on.
    assert!(
        core.place_on_surface(&[cube], Vec3::new(0.0, 5.0, 0.0), Vec3::Y, false)
            .is_err()
    );
    assert!(
        core.place_on_surface(&[cube], Vec3::ZERO, Vec3::ZERO, false)
            .is_err()
    );
}

#[test]
fn group_placement_moves_children_with_their_parent_once() {
    let (_d, mut core) = project();
    let a = cube_at(&mut core, "A", Vec3::new(0.0, 3.0, 0.0), Vec3::ONE);
    let child = cube_at(&mut core, "Child", Vec3::new(0.0, 5.0, 0.0), Vec3::ONE);
    core.set_parent(child, Some(a)).unwrap();
    let b = cube_at(&mut core, "B", Vec3::new(2.0, 3.0, 0.0), Vec3::ONE);
    // The child is selected too: it must not move twice.
    core.place_on_surface(
        &[a, child, b],
        Vec3::new(-5.0, 10.0, -5.0),
        Vec3::NEG_Y,
        false,
    )
    .unwrap();
    // The ray ignores the moved objects; A rests on the floor, B and the
    // child keep their offsets from A.
    assert!(pos(&core, a).abs_diff_eq(Vec3::new(-5.0, 0.5, -5.0), 1e-4));
    assert!(pos(&core, child).abs_diff_eq(Vec3::new(-5.0, 2.5, -5.0), 1e-4));
    assert!(pos(&core, b).abs_diff_eq(Vec3::new(-3.0, 0.5, -5.0), 1e-4));
}

#[test]
fn array_duplicate_is_one_step_with_offsets_and_bounds() {
    let (_d, mut core) = project();
    let cube = core.world.find_by_name("Cube").unwrap();
    let before = core.world.len();
    let undo = core.history.undo_len();
    let copies = core
        .duplicate_array(&[cube], 4, Vec3::new(1.5, 0.0, 0.0))
        .unwrap();
    assert_eq!(copies.len(), 4);
    for (i, c) in copies.iter().enumerate() {
        let expected = Vec3::new(1.5 * (i + 1) as f32, 0.5, 0.0);
        assert!(pos(&core, *c).abs_diff_eq(expected, 1e-5), "copy {i}");
        assert_ne!(core.world.name(*c), "Cube", "numbered names");
    }
    assert_eq!(core.history.undo_len(), undo + 1);
    assert!(core.history.undo_label().unwrap().contains("×4"));
    core.undo().unwrap();
    assert_eq!(core.world.len(), before);
    // Duplicate with offset (count 1), and subtrees come along.
    let parent = core.create_entity("Group", None, None).unwrap();
    core.set_parent(cube, Some(parent)).unwrap();
    let one = core
        .duplicate_array(&[parent, cube], 1, Vec3::new(0.0, 0.0, -3.0))
        .unwrap();
    assert_eq!(one.len(), 1, "the child moves with its parent");
    assert_eq!(core.world.children(one[0]).len(), 1);
    assert!(core.history.undo_label().unwrap().contains("with offset"));
    // Bounds.
    assert!(core.duplicate_array(&[cube], 0, Vec3::X).is_err());
    assert!(
        core.duplicate_array(&[cube], MAX_ARRAY_COPIES + 1, Vec3::X)
            .is_err()
    );
    assert!(
        core.duplicate_array(&[cube], 2, Vec3::splat(f32::INFINITY))
            .is_err()
    );
    assert!(
        core.duplicate_array(&[cube], 2, Vec3::splat(MAX_ARRAY_OFFSET * 2.0))
            .is_err()
    );
    let many: Vec<EntityId> = (0..3)
        .map(|i| core.create_entity(&format!("E{i}"), None, None).unwrap())
        .collect();
    assert!(
        core.duplicate_array(&many, 400, Vec3::X).is_err(),
        "1200 copies"
    );
}

#[test]
fn blockout_pieces_regenerate_as_undoable_steps() {
    let (dir, mut core) = project();
    let undo = core.history.undo_len();
    let stairs = core
        .create_blockout(
            BlockoutShape::DEFAULT_STAIRS,
            None,
            Transform::from_translation(Vec3::new(5.0, 0.0, 0.0)),
        )
        .unwrap();
    assert_eq!(core.history.undo_len(), undo + 1);
    assert_eq!(core.world.name(stairs), "Stairs");
    let parts = blockout::parts(&core.world, stairs);
    assert_eq!(parts.len(), 8);
    for p in &parts {
        assert!(
            core.world
                .get::<Tags>(*p)
                .unwrap()
                .contains(BLOCKOUT_PART_TAG)
        );
    }
    // The flight is walkable from the ground: a ray down the middle of the
    // first tread hits it at the first step's height.
    let first = core
        .raycast_surface(Vec3::new(5.0, 3.0, -1.05), Vec3::NEG_Y, &[], false)
        .unwrap();
    assert!((first.point.y - 0.15).abs() < 1e-4, "{}", first.point);
    // Edit: more, taller steps.
    core.set_blockout(
        stairs,
        BlockoutShape::Stairs {
            steps: 10,
            rise: 0.2,
            run: 0.3,
            width: 3.0,
        },
    )
    .unwrap();
    let more = blockout::parts(&core.world, stairs);
    assert_eq!(more.len(), 10);
    assert_eq!(&more[..8], &parts[..], "parts are reused");
    core.undo().unwrap();
    assert_eq!(blockout::parts(&core.world, stairs).len(), 8);
    assert_eq!(
        core.world.get::<Blockout>(stairs).unwrap().shape,
        BlockoutShape::DEFAULT_STAIRS
    );
    core.redo().unwrap();
    assert_eq!(blockout::parts(&core.world, stairs).len(), 10);
    // Invalid shapes and non-pieces are refused without a step.
    let depth = core.history.undo_len();
    let bad = BlockoutShape::Stairs {
        steps: 0,
        rise: 0.2,
        run: 0.3,
        width: 3.0,
    };
    assert!(core.set_blockout(stairs, bad).is_err());
    let cube = core.world.find_by_name("Cube").unwrap();
    assert!(
        core.set_blockout(cube, BlockoutShape::DEFAULT_RAMP)
            .is_err()
    );
    assert!(
        core.create_blockout(bad, None, Transform::IDENTITY)
            .is_err()
    );
    assert_eq!(core.history.undo_len(), depth);
    // Pieces save and load like any entity; the component survives.
    core.save_scene(None).unwrap();
    core.open_scene("scenes/main.scene.ron").unwrap();
    assert_eq!(blockout::parts(&core.world, stairs).len(), 10);
    assert!(core.world.has::<Blockout>(stairs));
    // A ramp under a parent keeps its world placement.
    let parent = core
        .create_entity(
            "Level",
            None,
            Some(Transform::from_translation(Vec3::new(0.0, 2.0, 0.0))),
        )
        .unwrap();
    let ramp = core
        .create_blockout(
            BlockoutShape::DEFAULT_RAMP,
            Some(parent),
            Transform::from_translation(Vec3::new(0.0, 0.0, 10.0)),
        )
        .unwrap();
    assert_eq!(core.world.parent(ramp), Some(parent));
    assert!(pos(&core, ramp).abs_diff_eq(Vec3::new(0.0, 0.0, 10.0), 1e-5));
    assert!(
        core.create_blockout(
            BlockoutShape::DEFAULT_RAMP,
            Some(EntityId(99_999)),
            Transform::IDENTITY
        )
        .is_err()
    );
    let _ = dir;
}

#[test]
fn undoing_a_scene_rename_restores_the_scene_path() {
    let (dir, mut core) = project();
    core.save_scene(None).unwrap();
    assert_eq!(core.scene_path, "scenes/main.scene.ron");
    core.rename_asset("scenes/main.scene.ron", "scenes/level1.scene.ron")
        .unwrap();
    assert_eq!(core.scene_path, "scenes/level1.scene.ron");
    core.undo().unwrap();
    assert_eq!(
        core.scene_path, "scenes/main.scene.ron",
        "follows the file back"
    );
    assert!(dir.path().join("scenes/main.scene.ron").exists());
    assert!(!dir.path().join("scenes/level1.scene.ron").exists());
    assert!(
        !core.scene_changed_on_disk(),
        "the editor's own restore is not an outside change"
    );
    // Saving writes where the scene now is.
    core.save_scene(None).unwrap();
    assert!(!dir.path().join("scenes/level1.scene.ron").exists());
    core.redo().unwrap();
    assert_eq!(core.scene_path, "scenes/level1.scene.ron");
    assert!(dir.path().join("scenes/level1.scene.ron").exists());
    // Renaming the folder holding the scene works the same way.
    core.rename_asset("scenes", "levels").unwrap();
    assert_eq!(core.scene_path, "levels/level1.scene.ron");
    core.undo().unwrap();
    assert_eq!(core.scene_path, "scenes/level1.scene.ron");
    // Unrelated renames leave it alone.
    std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
    core.rename_asset("notes.txt", "notes2.txt").unwrap();
    core.undo().unwrap();
    assert_eq!(core.scene_path, "scenes/level1.scene.ron");
}

#[test]
fn renaming_the_waiting_scene_in_prefab_mode_is_followed() {
    let (_dir, mut core) = project();
    core.save_scene(None).unwrap();
    let cube = core.world.find_by_name("Cube").unwrap();
    core.create_prefab(cube, "prefabs/cube.prefab.ron").unwrap();
    core.open_prefab("prefabs/cube.prefab.ron").unwrap();
    core.rename_asset("scenes/main.scene.ron", "scenes/renamed.scene.ron")
        .unwrap();
    assert_eq!(core.scene_path, "prefabs/cube.prefab.ron");
    core.close_prefab(false).unwrap();
    assert_eq!(core.scene_path, "scenes/renamed.scene.ron");
    // Renaming the open prefab itself.
    core.open_prefab("prefabs/cube.prefab.ron").unwrap();
    core.rename_asset("prefabs/cube.prefab.ron", "prefabs/box.prefab.ron")
        .unwrap();
    assert_eq!(core.prefab_mode(), Some("prefabs/box.prefab.ron"));
    core.undo().unwrap();
    assert_eq!(core.prefab_mode(), Some("prefabs/cube.prefab.ron"));
    assert_eq!(core.scene_path, "prefabs/cube.prefab.ron");
}

#[test]
fn remap_path_matches_files_and_folders_only() {
    assert_eq!(
        remap_path("a/b.ron", "a/b.ron", "c.ron").as_deref(),
        Some("c.ron")
    );
    assert_eq!(remap_path("a/b.ron", "a", "x").as_deref(), Some("x/b.ron"));
    assert_eq!(
        remap_path("ab/c.ron", "a", "x"),
        None,
        "not a folder prefix"
    );
    assert_eq!(remap_path("a", "a/b", "x"), None);
}

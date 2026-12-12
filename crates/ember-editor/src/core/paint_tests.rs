use super::*;
use ember_runtime::core::{Primitive, Transform};

fn core_with_plane() -> (tempfile::TempDir, EditorCore, EntityId) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let id = core.create_entity("Ground Plane", None, None).unwrap();
    core.edit("mesh", |w, _| {
        w.insert(
            id,
            MeshRenderer::primitive(Primitive::Plane, Default::default()),
        )
        .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))?;
        // A 10 m plane facing up.
        if let Some(mut t) = w.get_mut::<Transform>(id) {
            t.scale = Vec3::splat(10.0);
        }
        Ok(())
    })
    .unwrap();
    (dir, core, id)
}

fn red_brush(radius: f32) -> PaintBrush {
    PaintBrush {
        radius,
        strength: 1.0,
        falloff: Falloff::Constant,
        color: [255, 0, 0, 255],
        ..PaintBrush::default()
    }
}

#[test]
fn falloff_and_blending_reach_the_target() {
    assert_eq!(Falloff::Smooth.weight(0.0), 1.0);
    assert_eq!(Falloff::Smooth.weight(1.0), 0.0);
    assert!((Falloff::Linear.weight(0.25) - 0.75).abs() < 1e-6);
    assert_eq!(Falloff::Constant.weight(0.99), 1.0);
    let mut c = [100, 100, 100, 100];
    // A faint dab still moves one step; channels outside the mask stay.
    assert!(blend(
        &mut c,
        [200, 0, 100, 0],
        0.001,
        [true, true, true, false]
    ));
    assert_eq!(c, [101, 99, 100, 100]);
    for _ in 0..200 {
        blend(&mut c, [200, 0, 100, 0], 0.3, [true, true, true, false]);
    }
    assert_eq!(c, [200, 0, 100, 100]);
    assert!(!blend(
        &mut c,
        [200, 0, 100, 0],
        0.5,
        [true, true, true, false]
    ));
}

#[test]
fn a_vertex_stroke_paints_inside_the_brush_and_is_one_undo_step() {
    let (_dir, mut core, id) = core_with_plane();
    let undo = core.history.undo_len();
    // A plane primitive has its corners at ±5 m: a brush at one corner reaches only it.
    let n = core
        .paint_stroke(
            &[id],
            PaintMode::Vertex,
            None,
            red_brush(1.0),
            false,
            &[Vec3::new(5.0, 0.0, 5.0), Vec3::new(5.0, 0.0, 4.9)],
            Some(Vec3::NEG_Y),
        )
        .unwrap();
    assert!(n >= 1, "{n}");
    assert_eq!(core.history.undo_len(), undo + 1);
    let paint = core
        .world
        .get::<MeshRenderer>(id)
        .unwrap()
        .vertex_paint
        .clone();
    let colors = &paint.parts[0].0;
    assert!(colors.contains(&[255, 0, 0, 255]));
    assert!(
        colors.contains(&[255, 255, 255, 255]),
        "the far corners stay"
    );
    // Sampling at the painted corner reads the paint back.
    let c = core
        .paint_sample(id, PaintMode::Vertex, None, Vec3::new(5.0, 0.0, 5.0))
        .unwrap();
    assert_eq!(c, [255, 0, 0, 255]);
    // The scene saves it compactly and loads it back.
    let text = core.scene_document().to_ron().unwrap();
    assert!(text.contains("vertex_paint: [\""), "{text}");
    let back = ember_runtime::core::scene::SceneFile::from_ron(&text).unwrap();
    assert_eq!(
        back.to_ron().unwrap(),
        text,
        "the paint survives a save and a load"
    );
    core.undo().unwrap();
    assert!(
        core.world
            .get::<MeshRenderer>(id)
            .unwrap()
            .vertex_paint
            .is_empty()
    );
}

#[test]
fn front_faces_only_leaves_the_far_side_alone() {
    let (_dir, mut core, id) = core_with_plane();
    // Looking up from below: the plane faces away, nothing is painted.
    let n = core
        .paint_stroke(
            &[id],
            PaintMode::Vertex,
            None,
            red_brush(20.0),
            false,
            &[Vec3::ZERO],
            Some(Vec3::Y),
        )
        .unwrap();
    assert_eq!(n, 0);
    let mut brush = red_brush(20.0);
    brush.front_only = false;
    let n = core
        .paint_stroke(
            &[id],
            PaintMode::Vertex,
            None,
            brush,
            false,
            &[Vec3::ZERO],
            Some(Vec3::Y),
        )
        .unwrap();
    assert!(n > 0);
}

#[test]
fn fill_and_clear_are_undoable() {
    let (_dir, mut core, id) = core_with_plane();
    core.paint_fill(&[id], PaintMode::Vertex, None, [0, 0, 0, 255], [true; 4])
        .unwrap();
    let paint = core
        .world
        .get::<MeshRenderer>(id)
        .unwrap()
        .vertex_paint
        .clone();
    assert!(paint.parts[0].0.iter().all(|c| *c == [0, 0, 0, 255]));
    assert_eq!(core.vertex_painted_objects().len(), 1);
    assert_eq!(core.clear_vertex_paint(&[id]).unwrap(), 1);
    assert!(core.vertex_painted_objects().is_empty());
    core.undo().unwrap();
    assert_eq!(core.vertex_painted_objects().len(), 1);
}

#[test]
fn texture_painting_creates_assigns_and_saves_one_step_per_stroke() {
    let (_dir, mut core, id) = core_with_plane();
    let path = core
        .create_paint_texture(id, &TextureSlot::BaseColor, 64)
        .unwrap();
    assert_eq!(path, "assets/textures/ground_plane_color.png");
    assert_eq!(
        core.world
            .get::<MeshRenderer>(id)
            .unwrap()
            .material
            .base_color_texture
            .as_deref(),
        Some(path.as_str())
    );
    assert_eq!(
        core.paintable_textures(id).unwrap(),
        vec![PaintableTexture {
            path: path.clone(),
            slot: "Base colour".into()
        }]
    );
    let undo = core.history.undo_len();
    let n = core
        .paint_stroke(
            &[id],
            PaintMode::Texture,
            Some(&path),
            red_brush(1.0),
            false,
            &[Vec3::ZERO],
            Some(Vec3::NEG_Y),
        )
        .unwrap();
    // A 1 m brush on a 10 m plane with a 64-texel texture: a disc about 13 texels across.
    assert!((80..200).contains(&n), "{n}");
    assert_eq!(core.history.undo_len(), undo + 1);
    let bytes = core.assets.read(&path).unwrap();
    let img = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!(img.get_pixel(32, 32).0, [255, 0, 0, 255], "the centre");
    assert_eq!(img.get_pixel(2, 2).0, [255, 255, 255, 255], "far away");
    assert_eq!(
        core.paint_sample(id, PaintMode::Texture, Some(&path), Vec3::ZERO)
            .unwrap(),
        [255, 0, 0, 255]
    );
    // Undo restores the file; the next stroke starts from it.
    core.undo().unwrap();
    let img = image::load_from_memory(&core.assets.read(&path).unwrap())
        .unwrap()
        .to_rgba8();
    assert_eq!(img.get_pixel(32, 32).0, [255, 255, 255, 255]);
    assert_eq!(
        core.paint_sample(id, PaintMode::Texture, Some(&path), Vec3::ZERO)
            .unwrap(),
        [255, 255, 255, 255]
    );
}

#[test]
fn live_previews_come_before_the_save() {
    let (_dir, mut core, id) = core_with_plane();
    let path = core
        .create_paint_texture(id, &TextureSlot::Shader("mask".into()), 32)
        .unwrap();
    let mut stroke = core
        .begin_paint_stroke(
            PaintMode::Texture,
            Some(&path),
            red_brush(2.0),
            false,
            &[id],
        )
        .unwrap();
    core.paint_dab(&mut stroke, Vec3::ZERO, None).unwrap();
    let previews = core.take_texture_previews();
    assert_eq!(previews.len(), 1);
    assert_eq!((previews[0].1, previews[0].2), (32, 32));
    assert!(core.take_texture_previews().is_empty());
    // Not saved yet: the file still holds the black mask.
    let img = image::load_from_memory(&core.assets.read(&path).unwrap())
        .unwrap()
        .to_rgba8();
    assert_eq!(img.get_pixel(16, 16).0, [0, 0, 0, 255]);
    core.end_paint_stroke(stroke).unwrap();
    let img = image::load_from_memory(&core.assets.read(&path).unwrap())
        .unwrap()
        .to_rgba8();
    assert_eq!(img.get_pixel(16, 16).0, [255, 0, 0, 255]);
}

#[test]
fn bad_requests_are_refused() {
    let (_dir, mut core, id) = core_with_plane();
    let mut brush = red_brush(1.0);
    brush.channels = [false; 4];
    assert!(
        core.paint_stroke(
            &[id],
            PaintMode::Vertex,
            None,
            brush,
            false,
            &[Vec3::ZERO],
            None
        )
        .is_err()
    );
    brush = red_brush(f32::NAN);
    assert!(
        core.paint_stroke(
            &[id],
            PaintMode::Vertex,
            None,
            brush,
            false,
            &[Vec3::ZERO],
            None
        )
        .is_err()
    );
    // A texture the object does not use.
    assert!(
        core.paint_stroke(
            &[id],
            PaintMode::Texture,
            Some("assets/textures/none.png"),
            red_brush(1.0),
            false,
            &[Vec3::ZERO],
            None
        )
        .is_err()
    );
    let empty = core.create_entity("Empty", None, None).unwrap();
    assert!(
        core.paint_stroke(
            &[empty],
            PaintMode::Vertex,
            None,
            red_brush(1.0),
            false,
            &[Vec3::ZERO],
            None
        )
        .is_err()
    );
    assert!(
        core.create_paint_texture(id, &TextureSlot::BaseColor, 4)
            .is_err()
    );
    assert_eq!(
        TextureSlot::parse("shader:mask"),
        Some(TextureSlot::Shader("mask".into()))
    );
    assert_eq!(TextureSlot::parse("shader:"), None);
}

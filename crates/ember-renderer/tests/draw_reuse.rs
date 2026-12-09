//! Frames that say which draws are unchanged ([`DrawChanges`]) reuse what the renderer
//! derived from the others (packed draw data, bounds, sort keys, the uploaded draw buffer)
//! and, for a still view, the culled lists and batches. Each must render exactly like the
//! same draws prepared from scratch: after moved and recoloured draws, appended ones,
//! draws removed in place (holes of `MeshHandle::NONE`) and draws filling those holes, a
//! still or a moving camera, a skipped revision, and a destroyed mesh whose slot a new one
//! took.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Vec2, Vec3, Vec4};
use ember_renderer::{
    CameraDesc, DirectionalLightDesc, DrawChanges, DrawItem, FrameDesc, MaterialParams, MeshData,
    MeshHandle, RenderSettings, Renderer,
};

fn max_channel_difference(a: &Image, b: &Image) -> u8 {
    a.pixels
        .iter()
        .zip(&b.pixels)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

fn settings() -> RenderSettings {
    let mut s = plain_settings();
    // Shadow casters go through the reused lists too.
    s.shadows.enabled = true;
    s
}

fn frame<'a>(
    camera: CameraDesc,
    settings: &'a RenderSettings,
    draws: &'a [DrawItem],
    draw_changes: Option<DrawChanges<'a>>,
) -> FrameDesc<'a> {
    FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(-0.4, -1.0, -0.3),
            color: Vec3::ONE,
            intensity: 3.0,
            cast_shadows: true,
        }),
        draws,
        draw_changes,
        ..FrameDesc::new(camera, settings)
    }
}

/// Renders `draws` through `hinted` with `changes` and through `reference` from scratch,
/// and checks both agree.
fn same_as_fresh(
    hinted: &mut Renderer,
    reference: &mut Renderer,
    ctx: &ember_renderer::GpuContext,
    camera: CameraDesc,
    draws: &[DrawItem],
    changes: DrawChanges<'_>,
    what: &str,
) -> Image {
    let settings = settings();
    let image = render(
        hinted,
        ctx,
        &frame(camera, &settings, draws, Some(changes)),
        96,
        96,
    );
    let fresh = render(
        reference,
        ctx,
        &frame(camera, &settings, draws, None),
        96,
        96,
    );
    let difference = max_channel_difference(&image, &fresh);
    assert!(
        difference <= 2,
        "{what}: differs from a fresh frame by {difference}"
    );
    image
}

#[test]
fn reused_draws_render_like_fresh_ones() {
    let Some((ctx, mut hinted)) = setup() else {
        return;
    };
    let mut reference = Renderer::new(&ctx, FORMAT).expect("renderer creation");
    let cube = hinted.create_mesh(&ctx, &MeshData::cube(0.8));
    let floor = hinted.create_mesh(&ctx, &MeshData::plane(Vec2::splat(12.0), 0));
    let reference_cube = reference.create_mesh(&ctx, &MeshData::cube(0.8));
    let reference_floor = reference.create_mesh(&ctx, &MeshData::plane(Vec2::splat(12.0), 0));
    // Both renderers hand out the same handles for the same creation order.
    assert_eq!((cube, floor), (reference_cube, reference_floor));
    let mut draws = vec![draw(
        floor,
        gray(0.5, 0.8),
        Mat4::from_translation(Vec3::new(0.0, -0.4, 0.0)),
        true,
    )];
    for i in 0..16 {
        let (x, z) = ((i % 4) as f32 - 1.5, (i / 4) as f32 - 1.5);
        draws.push(draw(
            cube,
            gray(0.8, 0.5),
            Mat4::from_translation(Vec3::new(x * 1.2, 0.0, z * 1.2)),
            true,
        ));
    }
    let still = CameraDesc::look_at(Vec3::new(1.0, 5.0, 7.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let changes = |revision, base, kept, changed| DrawChanges {
        revision,
        base,
        kept,
        changed,
    };
    let first = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        still,
        &draws,
        changes(1, None, 0, &[]),
        "first frame",
    );
    assert!(first.total_luma() > 0.0, "something is drawn");

    // One cube moves, another turns red: only they are prepared again.
    draws[3].transform = Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0));
    draws[7].material = MaterialParams::color(Vec4::new(0.9, 0.1, 0.1, 1.0), 0.0, 0.5);
    let n = draws.len() as u32;
    let edited = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        still,
        &draws,
        changes(2, Some(1), n, &[3, 7]),
        "moved and recoloured draws",
    );
    assert!(
        max_channel_difference(&first, &edited) > 50,
        "the edits show"
    );

    // Nothing changed and the camera is still: last frame's lists stand.
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        still,
        &draws,
        changes(3, Some(2), n, &[]),
        "idle frame",
    );
    // The same list prepared again (another target).
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        still,
        &draws,
        changes(3, Some(2), n, &[]),
        "same revision again",
    );
    // Nothing changed, the camera moved: culled again.
    let moved = CameraDesc::look_at(Vec3::new(-4.0, 3.0, 5.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(4, Some(3), n, &[]),
        "moving camera",
    );
    // New draws at the end (the base list's are kept).
    draws.push(draw(
        cube,
        MaterialParams::color(Vec4::new(0.1, 0.2, 0.9, 1.0), 0.0, 0.5),
        Mat4::from_translation(Vec3::new(2.5, 0.5, 2.5)),
        true,
    ));
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(5, Some(4), n, &[]),
        "appended draw",
    );
    // The last draw goes again, nothing else changes, the camera stays: the view's lists
    // must not keep it.
    let appended = draws.pop().unwrap();
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(6, Some(5), n, &[]),
        "removed draw",
    );
    // A draw removed in place (a hole of `MeshHandle::NONE`, as a host splicing its list
    // leaves), the camera still: it disappears from the view's lists and the shadows.
    let removed = draws[5];
    let before_hole = render(
        &mut reference,
        &ctx,
        &frame(moved, &settings(), &draws, None),
        96,
        96,
    );
    draws[5] = DrawItem {
        mesh: MeshHandle::NONE,
        ..removed
    };
    let holed = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(7, Some(6), n, &[5]),
        "hole",
    );
    assert!(
        max_channel_difference(&before_hole, &holed) > 50,
        "the removed draw is gone"
    );
    // Another draw takes the hole's place, and one more is appended.
    draws[5] = DrawItem {
        material: MaterialParams::color(Vec4::new(0.1, 0.9, 0.2, 1.0), 0.0, 0.5),
        transform: Mat4::from_translation(Vec3::new(-2.5, 1.5, -2.5)),
        ..removed
    };
    draws.push(appended);
    let filled = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(8, Some(7), n, &[5]),
        "filled hole",
    );
    assert!(
        max_channel_difference(&holed, &filled) > 50,
        "the draws in the hole and at the end show"
    );
    // A base the renderer did not prepare last: everything is prepared again.
    draws[5].transform = Mat4::from_translation(Vec3::new(-2.5, 1.0, 0.0));
    let n = draws.len() as u32;
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(10, Some(9), n, &[]),
        "unknown base",
    );
    // The cube is destroyed and a sphere takes its slot: the draws still holding the
    // cube's handle (reported unchanged) must not draw the sphere.
    assert!(hinted.destroy_mesh(cube));
    assert!(reference.destroy_mesh(cube));
    let sphere = hinted.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 16, 12));
    assert_ne!(sphere, cube);
    reference.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 16, 12));
    let gone = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(11, Some(10), n, &[]),
        "destroyed mesh",
    );
    let floor_only = render(
        &mut reference,
        &ctx,
        &frame(moved, &settings(), &draws[..1], None),
        96,
        96,
    );
    assert!(
        max_channel_difference(&gone, &floor_only) <= 2,
        "draws of a destroyed mesh are skipped"
    );
}

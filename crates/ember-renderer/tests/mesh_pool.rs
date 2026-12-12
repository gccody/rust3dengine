//! Rigid meshes share vertex and index pages (`mesh_pool`): a mesh is drawn from its
//! range of a page with a base vertex and a first index. A mesh created after another was
//! destroyed takes the freed range, and must render (shaded and as a wireframe) exactly
//! like the same meshes uploaded to a fresh renderer.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Vec2, Vec3};
use ember_renderer::{
    CameraDesc, DebugView, DirectionalLightDesc, FrameDesc, MeshData, MeshHandle, Renderer,
};

fn max_channel_difference(a: &Image, b: &Image) -> u8 {
    a.pixels
        .iter()
        .zip(&b.pixels)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

/// The cube and the floor, shaded and as a wireframe.
fn shots(
    renderer: &mut Renderer,
    ctx: &ember_renderer::GpuContext,
    cube: MeshHandle,
    floor: MeshHandle,
) -> (Image, Image) {
    let settings = plain_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.5, 2.5, 6.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let draws = [
        draw(
            cube,
            gray(0.8, 0.5),
            Mat4::from_translation(Vec3::new(-1.0, 0.0, 0.0)),
            true,
        ),
        draw(
            floor,
            gray(0.5, 0.8),
            Mat4::from_translation(Vec3::new(0.0, -0.5, 0.0)),
            true,
        ),
    ];
    let frame = |debug_view| FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(-0.4, -1.0, -0.3),
            color: Vec3::ONE,
            intensity: 3.0,
            cast_shadows: true,
            ..Default::default()
        }),
        draws: &draws,
        debug_view,
        ..FrameDesc::new(camera, &settings)
    };
    let shaded = render(renderer, ctx, &frame(DebugView::Lit), 96, 96);
    let wire = render(renderer, ctx, &frame(DebugView::Wireframe), 96, 96);
    (shaded, wire)
}

#[test]
fn meshes_in_reused_pool_ranges_render_like_fresh_ones() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // The sphere takes the start of the first page, the cube follows it; destroying the
    // sphere frees the start again, and the floor (first fit) lands there.
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.8, 24, 16));
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    assert!(renderer.destroy_mesh(sphere));
    let floor = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(6.0), 2));
    let (shaded, wire) = shots(&mut renderer, &ctx, cube, floor);
    shaded.save("mesh_pool_reused");

    let Some((fresh_ctx, mut fresh)) = setup() else {
        return;
    };
    let cube = fresh.create_mesh(&fresh_ctx, &MeshData::cube(1.0));
    let floor = fresh.create_mesh(&fresh_ctx, &MeshData::plane(Vec2::splat(6.0), 2));
    let (fresh_shaded, fresh_wire) = shots(&mut fresh, &fresh_ctx, cube, floor);

    // Something was drawn, and the same thing in both renderers.
    assert!(shaded.total_luma() > 0.0);
    assert!(max_channel_difference(&shaded, &wire) > 50);
    assert!(
        max_channel_difference(&shaded, &fresh_shaded) <= 2,
        "shaded frames differ"
    );
    assert!(
        max_channel_difference(&wire, &fresh_wire) <= 2,
        "wireframes differ"
    );
}

//! Meshes made mostly of axis-aligned faces are uploaded sorted by facing direction, and
//! single-sided draws of them leave out the directions that face away from the camera
//! (`facing.rs`). What is left out would have been culled by the rasterizer, so the image
//! must be the same pixel for pixel, from any side, mirrored or not, while the frame
//! statistics show the triangles saved.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3};
use ember_renderer::{
    CameraDesc, DirectionalLightDesc, FrameDesc, FrameStats, GpuContext, MeshData, MeshHandle,
    RenderSettings, Renderer, Vertex,
};

const SIZE: u32 = 96;

/// A block terrain: an 8 x 8 grid of columns of varying height, every visible face of
/// every block (tops, and walls down to the lower neighbour or the ground).
fn steps() -> MeshData {
    let height = |x: i32, z: i32| -> i32 {
        if !(0..8).contains(&x) || !(0..8).contains(&z) {
            return 0;
        }
        1 + ((x * 7 + z * 3) % 5)
    };
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut quad = |corners: [Vec3; 4], normal: Vec3| {
        let base = vertices.len() as u32;
        for (c, uv) in corners.into_iter().zip([
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0, 0.0),
            Vec2::new(1.0, 1.0),
            Vec2::new(0.0, 1.0),
        ]) {
            vertices.push(Vertex::new(c, normal, uv));
        }
        indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    };
    for z in 0..8 {
        for x in 0..8 {
            let h = height(x, z) as f32;
            let (x0, z0) = (x as f32, z as f32);
            let (x1, z1) = (x0 + 1.0, z0 + 1.0);
            quad(
                [
                    Vec3::new(x0, h, z1),
                    Vec3::new(x1, h, z1),
                    Vec3::new(x1, h, z0),
                    Vec3::new(x0, h, z0),
                ],
                Vec3::Y,
            );
            // Walls down to each neighbour (counter-clockwise seen from outside).
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let low = height(x + dx, z + dz) as f32;
                if low >= h {
                    continue;
                }
                let n = Vec3::new(dx as f32, 0.0, dz as f32);
                let corners = match (dx, dz) {
                    (1, 0) => [(x1, z1), (x1, z0)],
                    (-1, 0) => [(x0, z0), (x0, z1)],
                    (0, 1) => [(x0, z1), (x1, z1)],
                    _ => [(x1, z0), (x0, z0)],
                };
                let [(ax, az), (bx, bz)] = corners;
                quad(
                    [
                        Vec3::new(ax, low, az),
                        Vec3::new(bx, low, bz),
                        Vec3::new(bx, h, bz),
                        Vec3::new(ax, h, az),
                    ],
                    n,
                );
            }
        }
    }
    let mut mesh = MeshData::new(vertices, indices);
    mesh.generate_tangents();
    mesh
}

/// A renderer with the terrain mesh, facing culling on or off.
fn renderer(ctx: &GpuContext, facing: bool) -> (Renderer, MeshHandle) {
    let mut renderer = Renderer::new(ctx, FORMAT).expect("renderer creation");
    renderer.set_facing_culling(facing);
    let mesh = renderer.create_mesh(ctx, &steps());
    (renderer, mesh)
}

fn shot(
    ctx: &GpuContext,
    (renderer, mesh): &mut (Renderer, MeshHandle),
    eye: Vec3,
    mirrored: bool,
) -> (Image, FrameStats) {
    let mirror = if mirrored {
        Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0))
    } else {
        Mat4::IDENTITY
    };
    let draws = [draw(
        *mesh,
        gray(0.7, 0.6),
        mirror
            * Mat4::from_rotation_translation(
                Quat::from_rotation_y(0.3),
                Vec3::new(-4.0, -2.0, -4.0),
            ),
        true,
    )];
    let mut settings = RenderSettings::default();
    settings.bloom.enabled = false;
    settings.ssao.enabled = true;
    settings.shadows.enabled = true;
    let camera = CameraDesc::look_at(eye, Vec3::ZERO, 0.9, 0.1, 100.0);
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(-0.4, -1.0, -0.3),
            color: Vec3::ONE,
            intensity: 3.0,
            cast_shadows: true,
            ..Default::default()
        }),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let image = render(renderer, ctx, &frame, SIZE, SIZE);
    (image, renderer.frame_stats())
}

#[test]
fn faces_left_out_by_direction_change_no_pixel() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut on = renderer(&ctx, true);
    let mut off = renderer(&ctx, false);
    let eyes = [
        Vec3::new(9.0, 8.0, 11.0),
        Vec3::new(-10.0, 6.0, 3.0),
        Vec3::new(2.0, 12.0, -9.0),
        // Inside the terrain's x and z range, above it.
        Vec3::new(0.5, 9.0, 0.5),
    ];
    for (i, eye) in eyes.into_iter().enumerate() {
        for mirrored in [false, true] {
            let (culled, stats) = shot(&ctx, &mut on, eye, mirrored);
            let (whole, whole_stats) = shot(&ctx, &mut off, eye, mirrored);
            if i == 0 && !mirrored {
                culled.save("facing_culled");
            }
            assert!(
                culled.pixels == whole.pixels,
                "eye {eye}, mirrored {mirrored}: the images differ"
            );
            assert_eq!(whole_stats.facing_culled_triangles, 0);
            // From beside the terrain the walls facing away on that axis are left out of
            // the prepass and the opaque pass; from over the middle every wall direction
            // has a face towards the camera.
            if i < 3 {
                assert!(
                    stats.facing_culled_triangles > 0,
                    "eye {eye}: nothing left out"
                );
            } else {
                assert_eq!(stats.facing_culled_triangles, 0, "eye {eye}");
            }
            assert_eq!(
                stats.triangles + stats.facing_culled_triangles,
                whole_stats.triangles,
                "eye {eye}"
            );
        }
    }
    // The scene is lit at all (a black frame would match too).
    let (image, _) = shot(&ctx, &mut on, eyes[0], false);
    assert!(image.total_luma() > 20.0, "{}", image.total_luma());
}

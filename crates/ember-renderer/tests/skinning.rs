//! GPU tests for skinning, morph targets, vertex colors and texture transforms. They render
//! headlessly and inspect pixels; every test skips without an adapter.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::samples::{ARM_BONE_LENGTH, ARM_BONES, arm_mesh, morph_cube_mesh};
use ember_renderer::{
    CameraDesc, Deform, DirectionalLightDesc, DrawItem, FrameDesc, JointMatrix, MaterialParams,
    MeshData, RenderSettings, Tonemapper, UvTransform,
};

const W: u32 = 128;
const H: u32 = 128;

/// No sky, black background, a frontal sun: geometry is bright, background black.
fn settings(shadows: bool) -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = Vec3::ZERO;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s.shadows.enabled = shadows;
    s
}

fn sun() -> DirectionalLightDesc {
    DirectionalLightDesc {
        direction: Vec3::new(0.3, -0.6, -1.0),
        color: Vec3::ONE,
        intensity: 3.0,
        cast_shadows: true,
        ..Default::default()
    }
}

fn front_camera() -> CameraDesc {
    CameraDesc::look_at(
        Vec3::new(0.0, 1.5, 9.0),
        Vec3::new(0.0, 1.5, 0.0),
        0.8,
        0.1,
        100.0,
    )
}

/// The arm's model matrix in these tests (deliberately not the identity, so the palette is
/// computed through a real inverse).
fn arm_transform() -> Mat4 {
    Mat4::from_rotation_translation(Quat::from_rotation_y(0.3), Vec3::new(0.2, 0.0, 0.0))
}

/// Palette of the arm with `Bone1` rotated by `bend` radians about Z, relative to the mesh:
/// `inverse(mesh) · joint_world · inverse_bind`.
fn arm_palette(mesh_world: Mat4, bend: f32) -> Vec<JointMatrix> {
    let up = Mat4::from_translation(Vec3::new(0.0, ARM_BONE_LENGTH, 0.0));
    let j0 = mesh_world;
    let j1 = j0 * up * Mat4::from_quat(Quat::from_rotation_z(bend));
    let j2 = j1 * up;
    let binds: Vec<Mat4> = (0..ARM_BONES)
        .map(|i| Mat4::from_translation(Vec3::new(0.0, -ARM_BONE_LENGTH * i as f32, 0.0)))
        .collect();
    [j0, j1, j2]
        .iter()
        .zip(&binds)
        .map(|(j, b)| JointMatrix::from_mat4(&(mesh_world.inverse() * *j * *b)))
        .collect()
}

fn skinned(mesh: ember_renderer::MeshHandle, transform: Mat4, joints: (u32, u32)) -> DrawItem {
    DrawItem {
        deform: Some(Deform {
            joint_offset: joints.0,
            joint_count: joints.1,
            ..Deform::default()
        }),
        ..draw(mesh, gray(0.8, 0.5), transform, true)
    }
}

fn max_channel_difference(a: &Image, b: &Image) -> u8 {
    a.pixels
        .iter()
        .zip(&b.pixels)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

#[test]
fn bind_pose_renders_like_the_unskinned_mesh() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut rigid = arm_mesh();
    rigid.skin = None;
    let rigid = renderer.create_mesh(&ctx, &rigid);
    let skinned_mesh = renderer.create_mesh(&ctx, &arm_mesh());
    let floor = ground(&mut renderer, &ctx, 12.0);
    let floor_draw = draw(floor, gray(0.6, 0.8), Mat4::IDENTITY, true);
    let settings = settings(true);
    let camera = front_camera();
    let transform = arm_transform();

    let draws = [draw(rigid, gray(0.8, 0.5), transform, true), floor_draw];
    let frame = FrameDesc {
        sun: Some(sun()),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let reference = render(&mut renderer, &ctx, &frame, W, H);
    reference.save("skin_reference");

    // Skinned through the deformed pipelines with the bind-pose palette.
    let palette = arm_palette(transform, 0.0);
    let draws = [skinned(skinned_mesh, transform, (0, 3)), floor_draw];
    let frame = FrameDesc {
        sun: Some(sun()),
        draws: &draws,
        joint_matrices: &palette,
        ..FrameDesc::new(camera, &settings)
    };
    let bind = render(&mut renderer, &ctx, &frame, W, H);
    bind.save("skin_bind_pose");
    let diff = max_channel_difference(&reference, &bind);
    assert!(
        diff <= 2,
        "bind pose differs from the unskinned mesh by {diff}"
    );

    // A skinned mesh drawn without deformation renders its bind pose too.
    let draws = [
        draw(skinned_mesh, gray(0.8, 0.5), transform, true),
        floor_draw,
    ];
    let frame = FrameDesc {
        sun: Some(sun()),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let plain = render(&mut renderer, &ctx, &frame, W, H);
    assert!(max_channel_difference(&reference, &plain) <= 2);
}

/// Renders the arm (identity model matrix) with `Bone1` bent by `bend` radians, optionally
/// above a floor, with a sun travelling down and slightly towards -Z.
fn render_arm(
    renderer: &mut ember_renderer::Renderer,
    ctx: &ember_renderer::GpuContext,
    camera: CameraDesc,
    bend: f32,
    floor: bool,
) -> Image {
    let arm = renderer.create_mesh(ctx, &arm_mesh());
    let ground_mesh = ground(renderer, ctx, 12.0);
    let mut settings = settings(true);
    settings.ibl_intensity = 0.2;
    let palette = arm_palette(Mat4::IDENTITY, bend);
    let mut draws = vec![skinned(arm, Mat4::IDENTITY, (0, 3))];
    if floor {
        draws.push(draw(
            ground_mesh,
            gray(0.6, 0.8),
            Mat4::from_translation(Vec3::new(0.0, -0.3, 0.0)),
            true,
        ));
    }
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(0.0, -1.0, -0.2),
            ..sun()
        }),
        draws: &draws,
        joint_matrices: &palette,
        ..FrameDesc::new(camera, &settings)
    };
    let img = render(renderer, ctx, &frame, W, H);
    renderer.destroy_mesh(arm);
    renderer.destroy_mesh(ground_mesh);
    img
}

#[test]
fn posed_frame_bends_the_arm() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let camera = front_camera();
    let straight = render_arm(&mut renderer, &ctx, camera, 0.0, false);
    let bent = render_arm(
        &mut renderer,
        &ctx,
        camera,
        std::f32::consts::FRAC_PI_2,
        false,
    );
    straight.save("skin_straight");
    bent.save("skin_bent");
    // The upper arm left its vertical position...
    let (ux, uy) = project(&camera, W, H, Vec3::new(0.0, 2.5, 0.2));
    assert!(straight.mean_luma(ux, uy, 1) > 20.0, "straight arm visible");
    assert!(bent.mean_luma(ux, uy, 1) < 5.0);
    // ...and now points along -X at the height of the elbow.
    let (bx, by) = project(&camera, W, H, Vec3::new(-1.5, 1.0, 0.2));
    assert!(bent.mean_luma(bx, by, 1) > 20.0, "bent arm visible");
    assert!(straight.mean_luma(bx, by, 1) < 5.0);
}

#[test]
fn skinned_shadows_follow_the_pose() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // Looking down at the floor so the shadow covers several pixels.
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 6.0, 7.0),
        Vec3::new(-0.5, 0.5, 0.0),
        0.8,
        0.1,
        100.0,
    );
    let straight = render_arm(&mut renderer, &ctx, camera, 0.0, true);
    let bent = render_arm(
        &mut renderer,
        &ctx,
        camera,
        std::f32::consts::FRAC_PI_2,
        true,
    );
    bent.save("skin_bent_shadow");
    // The deformed shadow pass: the horizontal forearm shades the floor below it (the sun
    // travels slightly towards -Z, so the shadow lands just behind the forearm).
    let (sx, sy) = project(&camera, W, H, Vec3::new(-1.5, -0.3, -0.26));
    let lit = straight.mean_luma(sx, sy, 1);
    let shaded = bent.mean_luma(sx, sy, 1);
    assert!(
        shaded < lit * 0.6,
        "shadow under the bent arm: {shaded} vs {lit}"
    );
}

#[test]
fn culling_uses_the_deformed_bounds() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let arm = renderer.create_mesh(&ctx, &arm_mesh());
    let settings = settings(false);
    // The camera looks at x = 30, far away from the mesh's bind-pose bounds.
    let camera = CameraDesc::look_at(
        Vec3::new(30.0, 1.5, 9.0),
        Vec3::new(30.0, 1.5, 0.0),
        0.8,
        0.1,
        100.0,
    );
    let moved: Vec<JointMatrix> = arm_palette(Mat4::IDENTITY, 0.0)
        .iter()
        .map(|m| {
            JointMatrix::from_mat4(
                &(Mat4::from_translation(Vec3::new(30.0, 0.0, 0.0)) * m.to_mat4()),
            )
        })
        .collect();
    let draws = [skinned(arm, Mat4::IDENTITY, (0, 3))];
    let frame = FrameDesc {
        sun: Some(sun()),
        draws: &draws,
        joint_matrices: &moved,
        ..FrameDesc::new(camera, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, W, H);
    let (x, y) = project(&camera, W, H, Vec3::new(30.0, 1.5, 0.2));
    assert!(
        img.mean_luma(x, y, 1) > 20.0,
        "the moved arm must not be culled"
    );

    // The culling data is computed on the calling thread for a few deformed draws among
    // many rigid ones (a level), and on the thread pool for a crowd; both see the moved
    // arm. The rigid draws stand out of view.
    let hidden = Mat4::from_translation(Vec3::new(-100.0, 0.0, 0.0));
    let mut level: Vec<DrawItem> = (0..300)
        .map(|_| draw(arm, gray(0.8, 0.5), hidden, true))
        .collect();
    level.push(skinned(arm, Mat4::IDENTITY, (0, 3)));
    let crowd: Vec<DrawItem> = (0..300)
        .map(|_| skinned(arm, Mat4::IDENTITY, (0, 3)))
        .collect();
    for draws in [&level, &crowd] {
        let frame = FrameDesc {
            sun: Some(sun()),
            draws,
            joint_matrices: &moved,
            ..FrameDesc::new(camera, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, W, H);
        assert!(
            img.mean_luma(x, y, 1) > 20.0,
            "the moved arm must not be culled ({} draws)",
            draws.len()
        );
    }
}

#[test]
fn instanced_skinned_draws_keep_their_own_palettes() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let arm = renderer.create_mesh(&ctx, &arm_mesh());
    let settings = settings(false);
    let camera = front_camera();
    let left = Mat4::from_translation(Vec3::new(-2.0, 0.0, 0.0));
    let right = Mat4::from_translation(Vec3::new(2.0, 0.0, 0.0));
    let mut palettes = arm_palette(left, 0.0);
    palettes.extend(arm_palette(right, -std::f32::consts::FRAC_PI_2));
    let draws = [skinned(arm, left, (0, 3)), skinned(arm, right, (3, 3))];
    let frame = FrameDesc {
        sun: Some(sun()),
        draws: &draws,
        joint_matrices: &palettes,
        ..FrameDesc::new(camera, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, W, H);
    img.save("skin_instanced");
    // Left arm straight, right arm bent towards +X.
    let (x, y) = project(&camera, W, H, Vec3::new(-2.0, 2.5, 0.2));
    assert!(img.mean_luma(x, y, 1) > 20.0);
    let (x, y) = project(&camera, W, H, Vec3::new(2.0, 2.5, 0.2));
    assert!(img.mean_luma(x, y, 1) < 5.0);
    let (x, y) = project(&camera, W, H, Vec3::new(3.5, 1.0, 0.2));
    assert!(img.mean_luma(x, y, 1) > 20.0);
}

#[test]
fn invalid_deformation_input_renders_the_bind_pose() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let arm = renderer.create_mesh(&ctx, &arm_mesh());
    let settings = settings(false);
    let camera = front_camera();
    let reference = {
        let draws = [draw(arm, gray(0.8, 0.5), Mat4::IDENTITY, true)];
        let frame = FrameDesc {
            sun: Some(sun()),
            draws: &draws,
            ..FrameDesc::new(camera, &settings)
        };
        render(&mut renderer, &ctx, &frame, W, H)
    };
    let mut nan = arm_palette(Mat4::IDENTITY, 0.5);
    nan[1] = JointMatrix::from_mat4(&Mat4::NAN);
    for (palette, range) in [
        (arm_palette(Mat4::IDENTITY, 0.5), (2, 3)),
        (arm_palette(Mat4::IDENTITY, 0.5), (u32::MAX, 3)),
        (nan, (0, 3)),
    ] {
        let draws = [skinned(arm, Mat4::IDENTITY, range)];
        let frame = FrameDesc {
            sun: Some(sun()),
            draws: &draws,
            joint_matrices: &palette,
            morph_weights: &[f32::NAN, 1e30],
            directional_lights: &[],
            spot_lights: &[],
            debug_view: ember_renderer::DebugView::Lit,
            delta_time: 0.0,
            ..FrameDesc::new(camera, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, W, H);
        assert!(max_channel_difference(&reference, &img) <= 2, "{range:?}");
    }
    // A palette shorter than the joints the mesh uses: indices are clamped, no crash.
    let palette = arm_palette(Mat4::IDENTITY, 0.0);
    let draws = [skinned(arm, Mat4::IDENTITY, (0, 1))];
    let frame = FrameDesc {
        sun: Some(sun()),
        draws: &draws,
        joint_matrices: &palette,
        ..FrameDesc::new(camera, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, W, H);
    assert!(max_channel_difference(&reference, &img) <= 2);
}

#[test]
fn morph_targets_displace_vertices() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &morph_cube_mesh());
    let settings = settings(false);
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 0.3, 5.0),
        Vec3::new(0.0, 0.3, 0.0),
        0.8,
        0.1,
        50.0,
    );
    let render_weights = |renderer: &mut ember_renderer::Renderer, weights: &[f32]| {
        let draws = [DrawItem {
            deform: Some(Deform {
                weight_offset: 0,
                weight_count: weights.len() as u32,
                ..Deform::default()
            }),
            ..draw(cube, gray(0.8, 0.5), Mat4::IDENTITY, false)
        }];
        let frame = FrameDesc {
            sun: Some(sun()),
            draws: &draws,
            morph_weights: weights,
            directional_lights: &[],
            spot_lights: &[],
            debug_view: ember_renderer::DebugView::Lit,
            delta_time: 0.0,
            ..FrameDesc::new(camera, &settings)
        };
        render(renderer, &ctx, &frame, W, H)
    };
    let rest = render_weights(&mut renderer, &[0.0, 0.0]);
    let stretched = render_weights(&mut renderer, &[0.0, 1.0]);
    let inflated = render_weights(&mut renderer, &[4.0]);
    stretched.save("morph_stretched");
    // "stretch" raises the top face from y = 0.5 to y = 1.0.
    let (x, y) = project(&camera, W, H, Vec3::new(0.0, 0.8, 0.5));
    assert!(rest.mean_luma(x, y, 1) < 5.0);
    assert!(stretched.mean_luma(x, y, 1) > 20.0);
    // "inflate" ×4 pushes the front face from z = 0.5 to z = 1.5 (the missing second weight
    // counts as 0), so it covers more of the image.
    let (x, y) = project(&camera, W, H, Vec3::new(0.45, 0.3, 1.5));
    assert!(rest.luma(x, y) < 5.0, "{}", rest.luma(x, y));
    assert!(inflated.luma(x, y) > 20.0, "{}", inflated.luma(x, y));
}

#[test]
fn vertex_colors_and_texture_transforms() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut flat = settings(false);
    flat.ibl_intensity = 0.0;
    // A quad facing the camera; its vertex colors are pure red.
    let mut quad = MeshData::plane(Vec2::splat(2.0), 0);
    for v in &mut quad.vertices {
        v.color = [1.0, 0.0, 0.0, 1.0];
    }
    let quad = renderer.create_mesh(&ctx, &quad);
    let camera = CameraDesc::look_at(Vec3::new(0.0, 3.0, 0.001), Vec3::ZERO, 0.8, 0.1, 50.0);
    let emissive = |base: Vec4| MaterialParams {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0) * base,
        emissive: Vec3::ONE,
        ..MaterialParams::default()
    };
    let lit = MaterialParams {
        base_color: Vec4::ONE,
        roughness: 1.0,
        ..MaterialParams::default()
    };
    let draws = [draw(quad, lit, Mat4::IDENTITY, false)];
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::NEG_Y,
            ..sun()
        }),
        draws: &draws,
        ..FrameDesc::new(camera, &flat)
    };
    let img = render(&mut renderer, &ctx, &frame, W, H);
    let c = img.mean_rgb(W / 2, H / 2, 2);
    assert!(
        c.x > 100.0 && c.x > 2.0 * c.y && c.x > 2.0 * c.z,
        "vertex color tints: {c}"
    );

    // A 2×1 texture, red on the left, blue on the right; offsetting U by half swaps them.
    let tex = renderer
        .create_texture_rgba8(&ctx, 2, 1, &[255, 0, 0, 255, 0, 0, 255, 255], true)
        .unwrap();
    let plain = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(2.0), 0));
    let shot = |renderer: &mut ember_renderer::Renderer, transform: UvTransform| {
        let mut m = emissive(Vec4::ONE);
        m.emissive_texture = Some(tex);
        m.uv_transforms[4] = transform;
        let draws = [draw(plain, m, Mat4::IDENTITY, false)];
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(camera, &flat)
        };
        render(renderer, &ctx, &frame, W, H)
    };
    let (lx, ly) = project(&camera, W, H, Vec3::new(-0.5, 0.0, 0.0));
    let identity = shot(&mut renderer, UvTransform::IDENTITY);
    let left = identity.mean_rgb(lx, ly, 1);
    assert!(left.x > 150.0 && left.z < 60.0, "left is red: {left}");
    let shifted = shot(
        &mut renderer,
        UvTransform {
            offset: Vec2::new(0.5, 0.0),
            ..UvTransform::IDENTITY
        },
    );
    let left = shifted.mean_rgb(lx, ly, 1);
    assert!(
        left.z > 150.0 && left.x < 60.0,
        "offset swaps the halves: {left}"
    );
}

#[test]
fn mirrored_joints_render_front_faces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let arm = renderer.create_mesh(&ctx, &arm_mesh());
    let settings = settings(false);
    let camera = front_camera();
    let flip = Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    let mut shoot = |palette: &[JointMatrix]| {
        let draws = [skinned(arm, Mat4::IDENTITY, (0, 3))];
        let frame = FrameDesc {
            sun: Some(sun()),
            draws: &draws,
            joint_matrices: palette,
            ..FrameDesc::new(camera, &settings)
        };
        render(&mut renderer, &ctx, &frame, W, H)
    };
    let normal = arm_palette(Mat4::IDENTITY, 0.0);
    // Every joint mirrored (the whole arm flipped about its own axis).
    let all: Vec<JointMatrix> = normal
        .iter()
        .map(|m| JointMatrix::from_mat4(&(flip * m.to_mat4())))
        .collect();
    // Only the tip joint mirrored about its pivot: the winding flips for its vertices alone.
    let mut mixed = normal.clone();
    let tip = Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0));
    mixed[2] = JointMatrix::from_mat4(&(tip * flip * tip.inverse() * normal[2].to_mat4()));
    let reference = shoot(&normal);
    let (x, y) = project(&camera, W, H, Vec3::new(0.0, 2.5, 0.2));
    let lit = reference.mean_luma(x, y, 1);
    // In the mixed case the joint ring, weighted half to a mirrored and half to an unmirrored
    // joint, pinches to zero width (linear blend skinning), so a little area is lost.
    for (name, palette, tolerance) in [("all", all, 0.05), ("mixed", mixed, 0.2)] {
        let img = shoot(&palette);
        img.save(&format!("skin_mirrored_{name}"));
        let ratio = img.total_luma() / reference.total_luma();
        assert!(
            (ratio - 1.0).abs() < tolerance,
            "{name}: luma ratio {ratio}"
        );
        // The front of the tip segment is lit, not culled or shaded as a back face.
        let tip_luma = img.mean_luma(x, y, 1);
        assert!(tip_luma > lit * 0.8, "{name}: {tip_luma} vs {lit}");
    }
}

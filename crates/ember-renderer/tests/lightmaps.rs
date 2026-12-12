//! GPU test of baked lightmaps: a lightmap baked under the renderer's own sky lights an open
//! floor like the sky does without one, a roof baked over the floor darkens it (while the
//! roof itself is not drawn), and the density view draws a texel checker on lightmapped
//! surfaces only. One test: the bake's worker threads must not outlive a GPU test binary
//! that runs others in parallel. Skips without an adapter.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Vec2, Vec3};
use ember_renderer::lightmap::{
    BakeControl, BakeLight, BakeMesh, LightmapBakeInput, LightmapBakeSettings, bake_lightmaps,
};
use ember_renderer::{CameraDesc, DebugView, DrawItem, FrameDesc, MeshData, Tonemapper};

const SIZE: u32 = 96;

#[test]
fn lightmaps_replace_the_sky_light_and_bake_shadowing() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = plain_settings();
    settings.tonemapper = Tonemapper::None;
    settings.fxaa = false;
    settings.show_skybox = false;
    let camera = CameraDesc::look_at(Vec3::new(0.0, 3.0, 0.01), Vec3::ZERO, 0.6, 0.1, 50.0);
    let floor_mesh = MeshData::plane(Vec2::splat(2.0), 1);
    let floor = renderer.create_mesh(&ctx, &floor_mesh);
    let material = gray(0.8, 1.0);
    fn frame_of<'a>(
        camera: CameraDesc,
        settings: &'a ember_renderer::RenderSettings,
        draws: &'a [DrawItem],
        view: DebugView,
    ) -> FrameDesc<'a> {
        FrameDesc {
            draws,
            debug_view: view,
            ..FrameDesc::new(camera, settings)
        }
    }
    // Reference: the floor lit by the sky (no lightmap), indirect light only.
    let plain = [draw(floor, material, Mat4::IDENTITY, false)];
    let reference = render(
        &mut renderer,
        &ctx,
        &frame_of(camera, &settings, &plain, DebugView::IndirectLighting),
        SIZE,
        SIZE,
    );
    let center = (SIZE / 2, SIZE / 2);
    let sky_lit = reference.mean_luma(center.0, center.1, 4);
    assert!(sky_lit > 20.0, "the sky lights the floor: {sky_lit}");

    let sky = renderer
        .lightmap_sky(&ctx, &settings)
        .expect("sky readback");
    let bake = |roof: bool| {
        let mut meshes = vec![BakeMesh {
            id: 1,
            key: 0,
            mesh: floor_mesh.clone(),
            transform: Mat4::IDENTITY,
            albedo: Vec3::splat(0.8),
            emissive: Vec3::ZERO,
            double_sided: false,
            lightmapped: true,
            scale: 1.0,
            lod: None,
            alpha_mask: None,
        }];
        if roof {
            meshes.push(BakeMesh {
                id: 2,
                key: 0,
                mesh: MeshData::plane(Vec2::splat(30.0), 1),
                transform: Mat4::from_translation(Vec3::Y * 0.3),
                albedo: Vec3::splat(0.1),
                emissive: Vec3::ZERO,
                double_sided: true,
                lightmapped: false,
                scale: 1.0,
                lod: None,
                alpha_mask: None,
            });
        }
        let input = LightmapBakeInput {
            meshes,
            lights: Vec::<BakeLight>::new(),
            sky: sky.clone(),
            settings: LightmapBakeSettings {
                texels_per_meter: 16.0,
                page_size: 128,
                samples: 128,
                bounces: 2,
                denoise: true,
            },
        };
        bake_lightmaps(&input, &BakeControl::default()).expect("bake")
    };
    let mut lightmapped = |data: &ember_renderer::lightmap::LightmapData, view| {
        let uploaded = renderer
            .set_lightmaps(&ctx, Some(data))
            .expect("upload lightmaps");
        assert_eq!(uploaded.len(), 1);
        let item = DrawItem {
            mesh: uploaded[0].mesh,
            lightmap: Some(uploaded[0].lightmap),
            ..draw(floor, material, Mat4::IDENTITY, false)
        };
        render(
            &mut renderer,
            &ctx,
            &frame_of(camera, &settings, &[item], view),
            SIZE,
            SIZE,
        )
    };

    let open = bake(false);
    let image = lightmapped(&open, DebugView::IndirectLighting);
    image.save("lightmap_open_floor");
    let baked = image.mean_luma(center.0, center.1, 4);
    assert!(
        (baked - sky_lit).abs() < 0.12 * sky_lit,
        "an open floor's lightmap matches the sky light: {baked} vs {sky_lit}"
    );

    let roofed = bake(true);
    let image = lightmapped(&roofed, DebugView::IndirectLighting);
    image.save("lightmap_roofed_floor");
    let shaded = image.mean_luma(center.0, center.1, 4);
    assert!(
        shaded < 0.6 * sky_lit,
        "a roof baked over the floor shades it: {shaded} vs {sky_lit}"
    );

    // The density view: a checker of texels (neighbouring pixels differ somewhere in the
    // middle), dark red without a lightmap.
    let density = lightmapped(&open, DebugView::LightmapDensity);
    density.save("lightmap_density");
    let row: Vec<f32> = (SIZE / 4..3 * SIZE / 4)
        .map(|x| density.luma(x, center.1))
        .collect();
    let flips = row
        .windows(2)
        .filter(|w| (w[0] - w[1]).abs() > 30.0)
        .count();
    assert!(flips >= 4, "a texel checker: {flips} edges");
    let unlit = render(
        &mut renderer,
        &ctx,
        &frame_of(camera, &settings, &plain, DebugView::LightmapDensity),
        SIZE,
        SIZE,
    );
    let p = unlit.pixel(center.0, center.1);
    assert!(
        p[0] > p[1] + 40 && p[0] > p[2] + 40,
        "dark red without a lightmap: {p:?}"
    );

    // Removing the lightmaps destroys their meshes.
    let meshes = renderer.mesh_count();
    renderer.set_lightmaps(&ctx, None).unwrap();
    assert_eq!(renderer.mesh_count(), meshes - 1);
    assert_eq!(renderer.lightmap_bytes(), 0);
}

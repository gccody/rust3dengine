//! GPU tests for the round-6 lighting features: baked irradiance volumes (bounce light,
//! no sky leaking into closed rooms, probe validity), screen-space reflections, volumetric
//! fog light shafts, screen-space GI and area lights. Dynamic volumes relight and blend their probes. Each asserts that the effect shows in the pixels.
//! Bakes that reuse prepared draws across probes and frames and cull capture faces by
//! level-of-detail range match bakes that prepare every face from scratch.
//! Skip without an adapter.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::wgpu;
use ember_renderer::{
    AreaLightDesc, AreaLightShape, BakeStatus, CameraDesc, DirectionalLightDesc, DrawChanges,
    DrawItem, DrawLod, FrameDesc, GpuContext, IrradianceBakeSettings, IrradianceRelightRequest,
    IrradianceRelightStep, IrradianceSurfaceData, IrradianceVolumeData, IrradianceVolumeDesc,
    MaterialParams, MeshData, MeshHandle, PointLightDesc, RenderSettings, Renderer, SpotLightDesc,
    Tonemapper,
};

const SIZE: u32 = 128;
/// Least linear-output luma of the mirror image of a radiance-0.5 panel.
const MIRROR_MIN: f32 = 60.0;

/// Linear output, no sky light, no post effects; shadows on.
fn dark_settings() -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = Vec3::ZERO;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s.shadows.enabled = true;
    s
}

fn slab(cube: MeshHandle, center: Vec3, size: Vec3, material: MaterialParams) -> DrawItem {
    draw(
        cube,
        material,
        Mat4::from_translation(center) * Mat4::from_scale(size),
        true,
    )
}

/// A closed 10 × 4 × 10 room of 0.4-thick slabs (interior x, z in −5..5, y in 0..4),
/// optionally with a 2 × 2 hole in the middle of the ceiling.
fn room(cube: MeshHandle, hole: bool) -> Vec<DrawItem> {
    let wall = gray(0.8, 0.9);
    let mut items = vec![
        slab(
            cube,
            Vec3::new(0.0, -0.2, 0.0),
            Vec3::new(10.8, 0.4, 10.8),
            wall,
        ),
        slab(
            cube,
            Vec3::new(-5.2, 2.0, 0.0),
            Vec3::new(0.4, 4.0, 10.8),
            wall,
        ),
        slab(
            cube,
            Vec3::new(5.2, 2.0, 0.0),
            Vec3::new(0.4, 4.0, 10.8),
            wall,
        ),
        slab(
            cube,
            Vec3::new(0.0, 2.0, -5.2),
            Vec3::new(10.8, 4.0, 0.4),
            wall,
        ),
        slab(
            cube,
            Vec3::new(0.0, 2.0, 5.2),
            Vec3::new(10.8, 4.0, 0.4),
            wall,
        ),
    ];
    if hole {
        // Four ceiling pieces around a 2 × 2 opening.
        items.push(slab(
            cube,
            Vec3::new(-3.2, 4.2, 0.0),
            Vec3::new(4.4, 0.4, 10.8),
            wall,
        ));
        items.push(slab(
            cube,
            Vec3::new(3.2, 4.2, 0.0),
            Vec3::new(4.4, 0.4, 10.8),
            wall,
        ));
        items.push(slab(
            cube,
            Vec3::new(0.0, 4.2, -3.2),
            Vec3::new(2.0, 0.4, 4.4),
            wall,
        ));
        items.push(slab(
            cube,
            Vec3::new(0.0, 4.2, 3.2),
            Vec3::new(2.0, 0.4, 4.4),
            wall,
        ));
    } else {
        items.push(slab(
            cube,
            Vec3::new(0.0, 4.2, 0.0),
            Vec3::new(10.8, 0.4, 10.8),
            wall,
        ));
    }
    items
}

/// The box of the room's interior.
fn interior() -> Mat4 {
    Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0)) * Mat4::from_scale(Vec3::new(4.9, 1.95, 4.9))
}

/// Inside the room, looking at the −z wall.
fn room_camera() -> CameraDesc {
    CameraDesc::look_at(
        Vec3::new(0.0, 2.0, 4.0),
        Vec3::new(0.0, 1.5, -5.0),
        1.2,
        0.05,
        100.0,
    )
}

fn volume_desc(volume: ember_renderer::IrradianceVolumeHandle) -> IrradianceVolumeDesc {
    IrradianceVolumeDesc {
        volume,
        transform: interior(),
        blend_distance: 0.0,
        intensity: 1.0,
        priority: 0,
        normal_bias: 0.3,
    }
}

fn bake(
    ctx: &GpuContext,
    renderer: &mut Renderer,
    frame: &FrameDesc<'_>,
    counts: [u32; 3],
    transform: Mat4,
) -> IrradianceVolumeData {
    let settings = IrradianceBakeSettings {
        transform,
        counts,
        bounces: 2,
        resolution: 16,
        surfaces: false,
    };
    renderer
        .start_irradiance_bake(ctx, &settings, frame.settings)
        .expect("bake starts");
    renderer
        .finish_irradiance_bake(ctx, frame)
        .expect("bake finishes")
}

#[test]
fn irradiance_volume_bounces_sunlight_into_a_room() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let items = room(cube, true);
    let settings = dark_settings();
    let sun = DirectionalLightDesc {
        direction: Vec3::new(0.05, -1.0, 0.1),
        color: Vec3::ONE,
        intensity: 6.0,
        cast_shadows: true,
        ..Default::default()
    };
    let frame = FrameDesc {
        draws: &items,
        sun: Some(sun),
        ..FrameDesc::new(room_camera(), &settings)
    };
    let data = bake(&ctx, &mut renderer, &frame, [4, 3, 4], interior());
    assert_eq!(data.probe_count(), 48);
    assert!(data.validate().is_ok());
    let volume = renderer
        .create_irradiance_volume(&ctx, &data)
        .expect("upload");

    let without = render(&mut renderer, &ctx, &frame, SIZE, SIZE);
    let volumes = [volume_desc(volume)];
    let lit = FrameDesc {
        irradiance_volumes: &volumes,
        ..frame
    };
    let with = render(&mut renderer, &ctx, &lit, SIZE, SIZE);
    without.save("gi_room_without");
    with.save("gi_room_with");
    // The far wall is out of the sun: only bounce light reaches it.
    let (x, y) = (SIZE / 2, SIZE / 3);
    let dark = without.mean_luma(x, y, 6);
    let bounced = with.mean_luma(x, y, 6);
    assert!(dark < 2.0, "the wall has no direct light: {dark}");
    assert!(
        bounced > dark + 10.0,
        "bounce light brightens the wall: {dark} -> {bounced}"
    );
    // The sunlit patch on the floor is direct light: about the same either way.
    assert!(with.total_luma() > without.total_luma());
}

/// The reference for the bake's scale: inside a closed room whose walls glow with radiance
/// `L` (black, so nothing bounces), the irradiance is `π L` from every direction, so a
/// probe must store `L` (the renderer's irradiance / π convention) facing any way. A bake
/// that lost energy here would make bounce light too faint everywhere.
#[test]
fn a_probe_in_a_glowing_room_stores_its_radiance() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let glow = Vec3::new(1.0, 0.5, 0.25);
    let mut items = room(cube, false);
    for item in &mut items {
        item.material = MaterialParams {
            emissive: glow,
            emissive_strength: 1.0,
            ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
        };
    }
    let settings = dark_settings();
    let frame = FrameDesc {
        draws: &items,
        ..FrameDesc::new(room_camera(), &settings)
    };
    let data = bake(&ctx, &mut renderer, &frame, [1, 1, 1], interior());
    let probe = &data.probes[0];
    assert!(probe.validity > 0.99, "{probe:?}");
    for n in [
        Vec3::X,
        Vec3::NEG_X,
        Vec3::Y,
        Vec3::NEG_Y,
        Vec3::Z,
        Vec3::NEG_Z,
    ] {
        let e = probe.irradiance(n);
        let error = ((e - glow) / glow).abs().max_element();
        assert!(error < 0.1, "facing {n}: {e} vs {glow}");
    }
}

#[test]
fn captures_render_their_shadows_once_for_all_six_faces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let items = room(cube, true);
    let mut settings = dark_settings();
    settings.shadows.cascades = 4;
    let sun = DirectionalLightDesc {
        direction: Vec3::new(0.05, -1.0, 0.1),
        color: Vec3::ONE,
        intensity: 6.0,
        cast_shadows: true,
        ..Default::default()
    };
    let lamp = [PointLightDesc {
        position: Vec3::new(2.0, 3.0, 2.0),
        color: Vec3::ONE,
        intensity: 2.0,
        range: 8.0,
        cast_shadows: true,
        ..Default::default()
    }];
    let frame = FrameDesc {
        draws: &items,
        sun: Some(sun),
        point_lights: &lamp,
        ..FrameDesc::new(room_camera(), &settings)
    };
    // A reflection probe: six faces, one set of cascades and one point-light cube.
    let before = renderer.shadow_render_counts();
    renderer
        .capture_reflection_probe(&ctx, &frame, Vec3::new(0.0, 2.0, 0.0), 32)
        .expect("capture");
    let after = renderer.shadow_render_counts();
    assert_eq!(after.cascades - before.cascades, 4, "not one set per face");
    assert!(after.tiles - before.tiles <= 6, "{after:?}");
    // A bake: at most one set of cascades per probe capture (neighbouring probes share
    // the outer cascades), never one per face.
    let before = renderer.shadow_render_counts();
    let data = bake(&ctx, &mut renderer, &frame, [3, 2, 3], interior());
    let after = renderer.shadow_render_counts();
    let captures = 18 * 2;
    let cascades = after.cascades - before.cascades;
    assert!(
        cascades <= captures * 4,
        "{cascades} cascades for {captures} captures"
    );
    assert!(after.tiles - before.tiles <= captures * 6, "{after:?}");
    assert!(data.validate().is_ok());
}

#[test]
fn irradiance_volume_keeps_sky_light_out_of_a_closed_room() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let items = room(cube, false);
    let mut settings = dark_settings();
    settings.ibl_intensity = 1.0;
    let frame = FrameDesc {
        draws: &items,
        ..FrameDesc::new(room_camera(), &settings)
    };
    let leaking = render(&mut renderer, &ctx, &frame, SIZE, SIZE);
    let data = bake(&ctx, &mut renderer, &frame, [3, 2, 3], interior());
    let volume = renderer
        .create_irradiance_volume(&ctx, &data)
        .expect("upload");
    let volumes = [volume_desc(volume)];
    let sealed = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            irradiance_volumes: &volumes,
            ..frame
        },
        SIZE,
        SIZE,
    );
    let before = leaking.mean_luma(SIZE / 2, SIZE / 2, 10);
    let after = sealed.mean_luma(SIZE / 2, SIZE / 2, 10);
    assert!(
        before > 20.0,
        "the sky lights the walls without a volume: {before}"
    );
    assert!(
        after < before * 0.2,
        "a closed room is dark: {before} -> {after}"
    );
}

#[test]
fn probes_inside_geometry_are_invalid() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let floor = ground(&mut renderer, &ctx, 40.0);
    let items = [
        slab(cube, Vec3::ZERO, Vec3::splat(2.0), gray(0.5, 0.8)),
        draw(
            floor,
            gray(0.5, 0.8),
            Mat4::from_translation(Vec3::Y * -3.0),
            false,
        ),
    ];
    let mut settings = dark_settings();
    settings.ibl_intensity = 1.0;
    settings.show_skybox = true;
    let frame = FrameDesc {
        draws: &items,
        ..FrameDesc::new(room_camera(), &settings)
    };
    // Three probes along x at −4, 0 and 4: the middle one is inside the cube.
    let data = bake(
        &ctx,
        &mut renderer,
        &frame,
        [3, 1, 1],
        Mat4::from_scale(Vec3::new(6.0, 1.0, 1.0)),
    );
    let validity: Vec<f32> = data.probes.iter().map(|p| p.validity).collect();
    assert_eq!(validity[1], 0.0, "inside the cube: {validity:?}");
    assert_eq!(validity[0], 1.0, "{validity:?}");
    assert_eq!(validity[2], 1.0, "{validity:?}");
    // Outside probes see the sky above and the floor below: more light from above.
    let p = &data.probes[0];
    assert!(p.irradiance(Vec3::Y).length() > p.irradiance(-Vec3::Y).length());
}

#[test]
fn bake_steps_report_progress_and_can_be_cancelled() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let items = [slab(cube, Vec3::ZERO, Vec3::ONE, gray(0.5, 0.5))];
    let settings = dark_settings();
    let frame = FrameDesc {
        draws: &items,
        ..FrameDesc::new(room_camera(), &settings)
    };
    assert_eq!(
        renderer.step_irradiance_bake(&ctx, &frame, 1).unwrap(),
        BakeStatus::Idle
    );
    let bake_settings = IrradianceBakeSettings {
        transform: Mat4::from_scale(Vec3::splat(3.0)),
        counts: [2, 2, 2],
        bounces: 2,
        resolution: 8,
        surfaces: false,
    };
    let start = renderer
        .start_irradiance_bake(&ctx, &bake_settings, &settings)
        .unwrap();
    assert_eq!((start.done, start.total), (0, 16));
    let mut last = 0;
    for _ in 0..3 {
        match renderer.step_irradiance_bake(&ctx, &frame, 2).unwrap() {
            BakeStatus::Running(p) => {
                assert!(p.done > last && p.total == 16, "{p:?}");
                last = p.done;
            }
            other => panic!("still running: {other:?}"),
        }
    }
    assert!(renderer.is_baking_irradiance());
    let data = renderer.finish_irradiance_bake(&ctx, &frame).unwrap();
    assert_eq!(data.counts, [2, 2, 2]);
    assert!(!renderer.is_baking_irradiance());

    renderer
        .start_irradiance_bake(&ctx, &bake_settings, &settings)
        .unwrap();
    assert!(renderer.cancel_irradiance_bake());
    assert!(!renderer.cancel_irradiance_bake());
    assert!(renderer.finish_irradiance_bake(&ctx, &frame).is_err());

    let bad = IrradianceBakeSettings {
        counts: [0, 2, 2],
        ..bake_settings
    };
    assert!(
        renderer
            .start_irradiance_bake(&ctx, &bad, &settings)
            .is_err()
    );
}

#[test]
fn volumes_are_validated_freed_and_ignored_once_destroyed() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut data = IrradianceVolumeData::uniform([2, 2, 2], Vec3::splat(0.5)).unwrap();
    data.probes[3].coefficients[0].x = f32::NAN;
    assert!(renderer.create_irradiance_volume(&ctx, &data).is_err());
    let data = IrradianceVolumeData::uniform([2, 2, 2], Vec3::new(1.0, 0.0, 0.0)).unwrap();
    let volume = renderer.create_irradiance_volume(&ctx, &data).unwrap();
    assert!(renderer.is_irradiance_volume(volume));
    assert_eq!(renderer.irradiance_volume_count(), 1);
    assert_eq!(renderer.irradiance_volume_counts(volume), Some([2, 2, 2]));

    let floor = ground(&mut renderer, &ctx, 20.0);
    let items = [draw(floor, gray(0.8, 0.9), Mat4::IDENTITY, false)];
    let settings = dark_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 3.0, 3.0), Vec3::ZERO, 0.8, 0.1, 50.0);
    let volumes = [IrradianceVolumeDesc {
        volume,
        transform: Mat4::from_scale(Vec3::splat(10.0)),
        blend_distance: 0.0,
        intensity: 1.0,
        priority: 0,
        normal_bias: 0.0,
    }];
    let frame = FrameDesc {
        draws: &items,
        irradiance_volumes: &volumes,
        ..FrameDesc::new(camera, &settings)
    };
    // A uniform red volume lights the floor red (and nothing else lights it).
    let red = render(&mut renderer, &ctx, &frame, 64, 64).mean_rgb(32, 32, 4);
    assert!(red.x > 80.0 && red.y < 2.0 && red.z < 2.0, "{red}");
    assert!(renderer.destroy_irradiance_volume(volume));
    assert!(!renderer.destroy_irradiance_volume(volume));
    assert_eq!(renderer.irradiance_volume_counts(volume), None);
    let gone = render(&mut renderer, &ctx, &frame, 64, 64).mean_rgb(32, 32, 4);
    assert!(gone.x < 2.0, "a destroyed volume is ignored: {gone}");
}

/// Sum of the constant terms of the usable probes (the volume's overall brightness).
fn total_light(data: &IrradianceVolumeData) -> f32 {
    data.probes
        .iter()
        .filter(|p| p.validity > 0.0)
        .map(|p| p.coefficients[0].length())
        .sum()
}

/// Relights every probe of `volume` over the bake's two bounces (24 probes per call, the
/// first starting over and capturing the surfaces of every probe not captured yet),
/// showing the result at once. Returns the calls it took.
fn relight(
    ctx: &GpuContext,
    renderer: &mut Renderer,
    frame: &FrameDesc<'_>,
    volume: ember_renderer::IrradianceVolumeHandle,
) -> u32 {
    for call in 1..=10 {
        let request = IrradianceRelightRequest {
            volume,
            transform: interior(),
            probes: 24,
            captures: 64,
            refresh: false,
            resolution: 16,
            bounces: 2,
            restart: call == 1,
            skip_buried: true,
        };
        let step = renderer
            .relight_irradiance_volumes(ctx, frame, &[request], 0.016, 0.0)
            .remove(0)
            .expect("relight");
        assert_eq!(step.pass, 48, "every probe of the room is usable");
        assert_eq!(step.captured, 48, "the first call captures every probe");
        assert_eq!(step.probes, 24);
        if step.finished {
            return call;
        }
    }
    panic!("the relight never finished");
}

#[test]
fn dynamic_volumes_follow_light_changes() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let items = room(cube, true);
    let settings = dark_settings();
    let sun = DirectionalLightDesc {
        direction: Vec3::new(0.05, -1.0, 0.1),
        color: Vec3::ONE,
        intensity: 6.0,
        cast_shadows: true,
        ..Default::default()
    };
    let lit = FrameDesc {
        draws: &items,
        sun: Some(sun),
        ..FrameDesc::new(room_camera(), &settings)
    };
    let dark = FrameDesc { sun: None, ..lit };
    let baked = bake(&ctx, &mut renderer, &lit, [4, 3, 4], interior());
    let volume = renderer.create_irradiance_volume(&ctx, &baked).unwrap();
    let volumes = [volume_desc(volume)];
    let (x, y) = (SIZE / 2, SIZE / 3);
    let wall = |renderer: &mut Renderer, frame: &FrameDesc<'_>| {
        let shown = FrameDesc {
            irradiance_volumes: &volumes,
            ..*frame
        };
        render(renderer, &ctx, &shown, SIZE, SIZE).mean_luma(x, y, 6)
    };
    let bounced = wall(&mut renderer, &lit);
    assert!(
        bounced > 10.0,
        "the bake bounces light onto the wall: {bounced}"
    );

    // The sun goes out: two passes of two calls each, and no light is left.
    assert_eq!(relight(&ctx, &mut renderer, &dark, volume), 4);
    let out = renderer.read_irradiance_volume(&ctx, volume).unwrap();
    assert!(
        total_light(&out) < total_light(&baked) * 1e-3,
        "{} -> {}",
        total_light(&baked),
        total_light(&out)
    );
    let unlit = wall(&mut renderer, &dark);
    assert!(unlit < 2.0, "no light left on the wall: {unlit}");

    // It comes back: a relight is the bake again, spread over calls. The surfaces are
    // shaded as the bake shades them, and sun shadows come from the bake's own cascades
    // (same splits, same texel grid) picked by each texel's distance to its probe. What is
    // left is where the bake's cascade for a texel lies outside the box-wide set and a
    // coarser one stands in. Measured on an RTX 3080: 2.8% on the worst probe (was 6%
    // with cascades fitted around the box's centre), 0.2% on average (was 0.7%).
    relight(&ctx, &mut renderer, &lit, volume);
    let back = renderer.read_irradiance_volume(&ctx, volume).unwrap();
    let (max_error, mean_error) = relight_error(&back, &baked);
    assert!(
        max_error < 0.04 && mean_error < 0.004,
        "max {max_error}, mean {mean_error}"
    );
    let relit = wall(&mut renderer, &lit);
    render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            irradiance_volumes: &volumes,
            ..lit
        },
        SIZE,
        SIZE,
    )
    .save("gi_room_relit");
    assert!(
        (relit - bounced).abs() < 1.0,
        "relit wall {relit} vs baked {bounced}"
    );
    assert!(!renderer.irradiance_volume_settling(volume));
}

#[test]
fn bakes_save_surfaces_that_dynamic_volumes_relight_from_at_once() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let items = room(cube, true);
    let settings = dark_settings();
    let lit = FrameDesc {
        draws: &items,
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(0.05, -1.0, 0.1),
            color: Vec3::ONE,
            intensity: 6.0,
            cast_shadows: true,
            ..Default::default()
        }),
        ..FrameDesc::new(room_camera(), &settings)
    };
    // Two bounces of 48 probes, then their surfaces: one more pass of progress.
    let bake_settings = IrradianceBakeSettings {
        transform: interior(),
        counts: [4, 3, 4],
        bounces: 2,
        resolution: 16,
        surfaces: true,
    };
    renderer
        .start_irradiance_bake(&ctx, &bake_settings, &settings)
        .unwrap();
    let mut last = 0;
    let mut baked = None;
    for _ in 0..200 {
        match renderer.step_irradiance_bake(&ctx, &lit, 8).unwrap() {
            BakeStatus::Running(p) => {
                assert!(p.done >= last && p.total == 144, "{p:?}");
                last = p.done;
                // A frame passes between steps: the GPU finishes the step's work, so a
                // readback the bake started is ready at the next step (on an M1 the
                // readbacks outlasted 200 back-to-back steps).
                ctx.device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .unwrap();
            }
            BakeStatus::Finished(data) => {
                baked = Some(data);
                break;
            }
            BakeStatus::Idle => panic!("the bake stopped"),
        }
    }
    let baked = baked.expect("the bake finishes");
    assert!(
        last > 96,
        "the surfaces were captured after the bounces: {last}"
    );
    let surfaces = renderer.take_irradiance_bake_surfaces().expect("surfaces");
    assert!(renderer.take_irradiance_bake_surfaces().is_none(), "taken");
    assert_eq!(surfaces.irradiance_hash, baked.fingerprint());
    assert_eq!((surfaces.size, surfaces.probes.len()), (16, 48));
    assert_eq!(surfaces.transform, interior());
    assert_eq!(
        IrradianceSurfaceData::from_bytes(&surfaces.to_bytes()).unwrap(),
        surfaces
    );

    // They are the texels a relight captures for itself (but for a few where coplanar
    // faces tie: batches of other probes draw in another order; 96 of 221184 here).
    let own = renderer.create_irradiance_volume(&ctx, &baked).unwrap();
    relight(&ctx, &mut renderer, &lit, own);
    let captured = renderer
        .read_irradiance_surfaces(&ctx, own)
        .unwrap()
        .expect("every probe is captured");
    assert_eq!(captured.probes, surfaces.probes);
    let differing = captured
        .words
        .iter()
        .zip(&surfaces.words)
        .filter(|(a, b)| a != b)
        .count();
    // WARP (Windows' software rasterizer) breaks more of those ties the other way:
    // 630 of 221184 in a Windows 11 VM, against under 0.1% on GPUs (Vulkan on Linux, Metal,
    // and DX12 and Vulkan on Windows, the last two on an RTX 3080 passed through to that VM).
    let software = ctx.adapter.get_info().device_type == wgpu::DeviceType::Cpu;
    let allowed_per_mille = if software { 5 } else { 1 };
    assert!(
        differing * 1000 < surfaces.words.len() * allowed_per_mille,
        "{differing} of {} words differ",
        surfaces.words.len()
    );

    // A volume handed them relights on its first call, as well as one that captured.
    let volume = renderer.create_irradiance_volume(&ctx, &baked).unwrap();
    let request = IrradianceRelightRequest {
        volume,
        transform: interior(),
        probes: 48,
        captures: 0,
        refresh: false,
        resolution: 16,
        bounces: 2,
        restart: false,
        skip_buried: true,
    };
    assert!(
        renderer
            .upload_irradiance_surfaces(&ctx, &request, &surfaces)
            .unwrap()
    );
    let mut finished = false;
    for _ in 0..2 {
        let step = renderer
            .relight_irradiance_volumes(&ctx, &lit, &[request], 0.016, 0.0)
            .remove(0)
            .unwrap();
        assert_eq!((step.captures, step.captured, step.probes), (0, 48, 48));
        finished = step.finished;
    }
    assert!(finished, "two passes, two calls");
    let relit = renderer.read_irradiance_volume(&ctx, volume).unwrap();
    let (max, mean) = relight_error(&relit, &baked);
    assert!(max < 0.04 && mean < 0.004, "max {max}, mean {mean}");

    // Captures that no longer fit are left alone: the probes are captured again.
    let fresh = renderer.create_irradiance_volume(&ctx, &baked).unwrap();
    let moved = IrradianceRelightRequest {
        volume: fresh,
        transform: Mat4::from_translation(Vec3::X) * interior(),
        ..request
    };
    assert!(
        !renderer
            .upload_irradiance_surfaces(&ctx, &moved, &surfaces)
            .unwrap()
    );
    let smaller = IrradianceRelightRequest {
        volume: fresh,
        resolution: 8,
        ..request
    };
    assert!(
        !renderer
            .upload_irradiance_surfaces(&ctx, &smaller, &surfaces)
            .unwrap()
    );
    let other_grid = renderer
        .create_irradiance_volume(&ctx, &IrradianceVolumeData::new([2, 2, 2]).unwrap())
        .unwrap();
    let other = IrradianceRelightRequest {
        volume: other_grid,
        ..request
    };
    assert!(
        !renderer
            .upload_irradiance_surfaces(&ctx, &other, &surfaces)
            .unwrap()
    );
    let step = renderer
        .relight_irradiance_volumes(
            &ctx,
            &lit,
            &[IrradianceRelightRequest {
                captures: 0,
                ..smaller
            }],
            0.016,
            0.0,
        )
        .remove(0)
        .unwrap();
    assert_eq!(
        (step.captured, step.probes),
        (0, 0),
        "nothing to relight from"
    );
    // Broken data is an error, not a mismatch.
    let broken = IrradianceSurfaceData {
        words: Vec::new(),
        ..surfaces.clone()
    };
    assert!(
        renderer
            .upload_irradiance_surfaces(&ctx, &request, &broken)
            .is_err()
    );
}

/// Largest and mean relative error of the relit probes' constant terms against a bake.
fn relight_error(relit: &IrradianceVolumeData, baked: &IrradianceVolumeData) -> (f32, f32) {
    let errors: Vec<f32> = relit
        .probes
        .iter()
        .zip(&baked.probes)
        .filter(|(_, b)| b.validity > 0.0)
        .map(|(a, b)| {
            let (a, b) = (a.coefficients[0], b.coefficients[0]);
            (a - b).length() / (b.length() + 1e-4)
        })
        .collect();
    let max = errors.iter().copied().fold(0.0, f32::max);
    (max, errors.iter().sum::<f32>() / errors.len() as f32)
}

#[test]
fn relights_match_bakes_of_local_lights_sky_fog_and_emissive_surfaces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    // The sky shows through the ceiling's hole; a glowing block, a shadowed point light
    // behind a pillar, a shadowed spot light and an area light light the room.
    let mut items = room(cube, true);
    let glow = MaterialParams {
        emissive: Vec3::new(1.0, 0.3, 0.1),
        emissive_strength: 4.0,
        ..gray(0.2, 0.8)
    };
    items.push(slab(
        cube,
        Vec3::new(-4.6, 0.3, -4.6),
        Vec3::splat(0.6),
        glow,
    ));
    items.push(slab(
        cube,
        Vec3::new(2.5, 2.0, 0.0),
        Vec3::new(0.5, 4.0, 0.5),
        gray(0.5, 0.6),
    ));
    let mut settings = dark_settings();
    settings.shadows.local_shadows = true;
    settings.show_skybox = true;
    settings.ibl_intensity = 1.0;
    settings.fog.enabled = true;
    settings.fog.density = 0.02;
    let point = [PointLightDesc {
        position: Vec3::new(3.6, 2.0, 0.0),
        color: Vec3::new(1.0, 0.8, 0.6),
        intensity: 30.0,
        range: 12.0,
        cast_shadows: true,
        ..Default::default()
    }];
    let spot = [SpotLightDesc {
        position: Vec3::new(-3.0, 3.6, 3.0),
        direction: Vec3::new(0.3, -1.0, -0.3),
        color: Vec3::new(0.6, 0.8, 1.0),
        intensity: 60.0,
        range: 10.0,
        inner_angle: 0.4,
        outer_angle: 0.7,
        cast_shadows: true,
        ..Default::default()
    }];
    let area = [AreaLightDesc {
        position: Vec3::new(0.0, 3.7, -3.0),
        ..panel(true)
    }];
    let frame = FrameDesc {
        draws: &items,
        point_lights: &point,
        spot_lights: &spot,
        area_lights: &area,
        ..FrameDesc::new(room_camera(), &settings)
    };
    let baked = bake(&ctx, &mut renderer, &frame, [4, 3, 4], interior());
    let volume = renderer.create_irradiance_volume(&ctx, &baked).unwrap();
    // Relit with the same lights, the probes are the bake's again: the same shading of the
    // same surfaces, local lights' shadows chosen the same way (around the box's centre
    // instead of each probe, at the same tile sizes).
    relight(&ctx, &mut renderer, &frame, volume);
    let relit = renderer.read_irradiance_volume(&ctx, volume).unwrap();
    let (max, mean) = relight_error(&relit, &baked);
    // Measured on an RTX 3080 with three-word texels: 2.1% on the worst probe, 0.15% on
    // average.
    assert!(max < 0.03 && mean < 0.005, "max {max}, mean {mean}");
}

/// Captures draw the levels of detail chosen for their own position: the frame's view
/// draws only `main` draws, irradiance bakes and dynamic volumes' surface captures the
/// draws whose capture range holds each probe.
#[test]
fn captures_pick_levels_of_detail_from_their_own_position() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mut items = room(cube, false);
    let center = Vec3::new(0.0, 2.0, 0.0);
    // One glowing block drawn three ways: red for the frame's view only, green for
    // captures closer than 3 m, blue for those farther away.
    let glow = |color: Vec3, lod: DrawLod| DrawItem {
        lod,
        ..slab(
            cube,
            center,
            Vec3::splat(0.6),
            MaterialParams {
                emissive: color,
                emissive_strength: 4.0,
                ..gray(0.0, 0.8)
            },
        )
    };
    let split = 3.0;
    let never = DrawLod {
        main: true,
        center,
        near: f32::INFINITY,
        far: f32::INFINITY,
    };
    let near = DrawLod {
        main: false,
        center,
        near: 0.0,
        far: split,
    };
    let far = DrawLod {
        main: false,
        center,
        near: split,
        far: f32::INFINITY,
    };
    items.push(glow(Vec3::X, never));
    items.push(glow(Vec3::Y, near));
    items.push(glow(Vec3::Z, far));
    let settings = dark_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 2.0, 4.0), center, 1.0, 0.05, 100.0);
    let frame = FrameDesc {
        draws: &items,
        ..FrameDesc::new(camera, &settings)
    };
    let seen = render(&mut renderer, &ctx, &frame, 64, 64).mean_rgb(32, 32, 2);
    assert!(
        seen.x > 100.0 && seen.y < 5.0 && seen.z < 5.0,
        "the view draws its own level: {seen}"
    );
    let counts = [4, 3, 4];
    // Each probe saw the level of its distance from the block (and some of the other
    // through the walls the other probes lit in the second bounce), never the view's.
    let check = |data: &IrradianceVolumeData, what: &str| {
        let (mut close, mut distant) = (0, 0);
        for z in 0..counts[2] {
            for y in 0..counts[1] {
                for x in 0..counts[0] {
                    let unit = IrradianceVolumeData::probe_position(counts, x, y, z);
                    let position = interior().transform_point3(unit);
                    let light = data.probes[data.probe_index(x, y, z)].coefficients[0];
                    let total = light.x + light.y + light.z;
                    assert!(total > 0.0, "{what}: probe {x} {y} {z} sees the block");
                    assert!(light.x < 0.02 * total, "{what}: {light} at {position}");
                    if position.distance(center) < split {
                        close += 1;
                        assert!(light.y > 3.0 * light.z, "{what}: {light} at {position}");
                    } else {
                        distant += 1;
                        assert!(light.z > 3.0 * light.y, "{what}: {light} at {position}");
                    }
                }
            }
        }
        assert!(close > 0 && distant > 0, "{close} {distant}");
    };
    let baked = bake(&ctx, &mut renderer, &frame, counts, interior());
    check(&baked, "bake");
    // A dynamic volume's surface captures (all its probes in one batch) choose per probe.
    let volume = renderer.create_irradiance_volume(&ctx, &baked).unwrap();
    relight(&ctx, &mut renderer, &frame, volume);
    let relit = renderer.read_irradiance_volume(&ctx, volume).unwrap();
    check(&relit, "relight");
}

/// One of the two scenes [`bakes_reusing_draws_match_bakes_preparing_every_face`] switches
/// between: the closed room with glowing blocks drawn as two levels of detail each (green
/// or white for captures near the block, blue or orange for those farther away), one only
/// the frame's view draws, and a pair that moves. Scene 1 puts the pair (draws
/// [`REUSE_MOVING`]) at the other end of the room, scene 2 also appends a cyan block.
fn reuse_scene(cube: MeshHandle, scene: usize) -> Vec<DrawItem> {
    let glow = |center: Vec3, color: Vec3, lod: DrawLod| DrawItem {
        lod,
        ..slab(
            cube,
            center,
            Vec3::splat(0.6),
            MaterialParams {
                emissive: color,
                emissive_strength: 4.0,
                ..gray(0.0, 0.8)
            },
        )
    };
    let levels = |items: &mut Vec<DrawItem>, center: Vec3, split: f32, colors: [Vec3; 2]| {
        let range = |near, far| DrawLod {
            main: false,
            center,
            near,
            far,
        };
        items.push(glow(center, colors[0], range(0.0, split)));
        items.push(glow(center, colors[1], range(split, f32::INFINITY)));
    };
    let mut items = room(cube, false);
    let main_only = DrawLod {
        main: true,
        center: Vec3::ZERO,
        near: f32::INFINITY,
        far: f32::INFINITY,
    };
    items.push(glow(Vec3::new(0.0, 2.0, 0.0), Vec3::X, main_only));
    levels(
        &mut items,
        Vec3::new(-2.0, 1.5, -1.5),
        3.0,
        [Vec3::Y, Vec3::Z],
    );
    levels(
        &mut items,
        Vec3::new(2.0, 3.0, 1.5),
        4.0,
        [Vec3::ONE, Vec3::new(1.0, 0.5, 0.0)],
    );
    assert_eq!(items.len(), REUSE_MOVING[0] as usize);
    let moving = if scene > 0 {
        Vec3::new(1.5, 1.0, -2.0)
    } else {
        Vec3::new(-1.5, 3.0, 2.0)
    };
    levels(
        &mut items,
        moving,
        3.5,
        [Vec3::new(1.0, 1.0, 0.0), Vec3::new(0.5, 0.0, 1.0)],
    );
    if scene == 2 {
        items.push(glow(
            Vec3::new(0.0, 0.5, -3.5),
            Vec3::new(0.0, 1.0, 1.0),
            DrawLod::ALL,
        ));
    }
    items
}

/// The draws of [`reuse_scene`] that move.
const REUSE_MOVING: [u32; 2] = [11, 12];

/// Irradiance bakes reuse prepared draws across probes, steps and frames (through the
/// frames' [`DrawChanges`]), and each capture face culls only the draws whose level of
/// detail its probe draws, listed once per capture point. None of that may change what a
/// probe sees: a bake stepped a few probes at a time over frames that move draws, add and
/// remove one and render the view in between matches, probe for probe and surface for
/// surface, a bake on a fresh renderer without draw changes that captures one face per
/// step (so every face prepares and culls every draw from scratch) and the surfaces in
/// the same batches, over the same scene for each capture.
#[test]
fn bakes_reusing_draws_match_bakes_preparing_every_face() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let scenes = [0, 1, 2].map(|scene| reuse_scene(cube, scene));
    let mut settings = dark_settings();
    settings.shadows.local_shadows = true;
    let lamp = [PointLightDesc {
        position: Vec3::new(0.5, 3.4, 0.5),
        color: Vec3::ONE,
        intensity: 20.0,
        range: 12.0,
        cast_shadows: true,
        ..Default::default()
    }];
    let frame_of = |scene: usize, draw_changes: Option<DrawChanges<'static>>| FrameDesc {
        draws: &scenes[scene],
        point_lights: &lamp,
        draw_changes,
        ..FrameDesc::new(room_camera(), &settings)
    };
    let bake_settings = IrradianceBakeSettings {
        transform: interior(),
        counts: [3, 2, 3],
        bounces: 2,
        resolution: 16,
        surfaces: true,
    };
    // Steps of a few probes; the scene changes between some of them (moving the pair,
    // adding the block, moving the pair back and removing the block: a still scene keeps
    // its draw list's revision, as the runtime does).
    let sizes = [1, 2, 1, 3, 2, 1, 1, 4];
    let switches = [false, true, false, true, true, false, false, true, false];

    // The bake under test: one step per frame, draw changes relative to the last frame.
    // Records the scene of each probe capture (every bounce's, then the surfaces'), by
    // the faces done before and after each step.
    renderer
        .start_irradiance_bake(&ctx, &bake_settings, &settings)
        .expect("bake starts");
    let [x, y, z] = bake_settings.counts;
    let captures = (x * y * z * bake_settings.bounces) as usize;
    let mut capture_scene = Vec::new();
    // The surface captures of each step, by the index of their first in `capture_scene`.
    let mut surface_batches = std::collections::BTreeMap::new();
    let mut revision = 1;
    let mut scene = 0;
    let mut reused = None;
    for step in 0..1000 {
        let switched = step > 0 && switches[step % switches.len()];
        let changes = if step == 0 {
            DrawChanges {
                revision,
                base: None,
                kept: 0,
                changed: &[],
            }
        } else if switched {
            let last = scene;
            scene = (scene + 1) % scenes.len();
            revision += 1;
            DrawChanges {
                revision,
                base: Some(revision - 1),
                // The draws all scenes share; the moving pair moved, or not.
                kept: scenes[0].len() as u32,
                changed: if last.min(scene) == 0 {
                    &REUSE_MOVING
                } else {
                    &[]
                },
            }
        } else {
            DrawChanges {
                revision,
                base: Some(revision),
                kept: scenes[scene].len() as u32,
                changed: &[],
            }
        };
        let frame = frame_of(scene, Some(changes));
        if step % 3 == 1 {
            // The frame's own view prepares and culls in storage of its own.
            render(&mut renderer, &ctx, &frame, 32, 32);
        }
        let before = renderer.irradiance_bake_faces_done().expect("bake runs");
        let status = renderer
            .step_irradiance_bake(&ctx, &frame, sizes[step % sizes.len()])
            .expect("bake step");
        // The step that captures the last surfaces can finish the bake.
        let after = match status {
            BakeStatus::Finished(data) => {
                let surfaces = renderer
                    .take_irradiance_bake_surfaces()
                    .expect("the bake captured surfaces");
                let after = (captures + surfaces.probes.len()) as u64 * 6;
                reused = Some((data, surfaces));
                after
            }
            _ => renderer.irradiance_bake_faces_done().expect("bake runs"),
        };
        assert_eq!((before % 6, after % 6), (0, 0), "whole probes per step");
        let probes = ((after - before) / 6) as usize;
        if probes > 0 && capture_scene.len() >= captures {
            surface_batches.insert(capture_scene.len(), probes as u32);
        }
        capture_scene.extend(std::iter::repeat_n(scene, probes));
        if reused.is_some() {
            break;
        }
    }
    let (reused, reused_surfaces) = reused.expect("the bake finishes");
    let prepared = renderer.draws_prepared();

    // The reference: a fresh renderer, one face per step, no draw changes.
    let mut fresh = Renderer::new(&ctx, FORMAT).expect("renderer creation");
    let cube = fresh.create_mesh(&ctx, &MeshData::cube(1.0));
    let scenes = [0, 1, 2].map(|scene| reuse_scene(cube, scene));
    let frame_of = |scene: usize| FrameDesc {
        draws: &scenes[scene],
        point_lights: &lamp,
        ..FrameDesc::new(room_camera(), &settings)
    };
    fresh
        .start_irradiance_bake(&ctx, &bake_settings, &settings)
        .expect("bake starts");
    let mut reference = None;
    for _ in 0..10_000 {
        let before = fresh.irradiance_bake_faces_done().expect("bake runs");
        let capture = (before / 6) as usize;
        let scene = capture_scene.get(capture).copied().unwrap_or(0);
        let frame = frame_of(scene);
        let status = if capture < captures {
            fresh.step_irradiance_bake_faces(&ctx, &frame, 1)
        } else {
            // Surface captures in the same batches: a probe's tile in the batch's atlas
            // moves its depth by a rounding step here and there.
            let batch = surface_batches.get(&capture).copied().unwrap_or(1);
            fresh.step_irradiance_bake(&ctx, &frame, batch)
        };
        match status.expect("bake step") {
            BakeStatus::Finished(data) => {
                reference = Some(data);
                break;
            }
            // A step that made no progress waits for a readback: a frame passes
            // (software rasterizers such as WARP take far longer than these
            // back-to-back steps to finish the work it reads back).
            _ if fresh.irradiance_bake_faces_done() == Some(before) => {
                ctx.device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .unwrap();
            }
            _ => {}
        }
    }
    let reference = reference.expect("the reference bake finishes");
    let reference_surfaces = fresh
        .take_irradiance_bake_surfaces()
        .expect("the reference captured surfaces");
    assert!(
        (0..scenes.len()).all(|scene| capture_scene.contains(&scene)),
        "every scene captured: {capture_scene:?}"
    );
    // Surface captures batch the probes of a step (culled by the box around them, each
    // drawing the levels of detail of its own position).
    assert_eq!(reused_surfaces.probes, reference_surfaces.probes);
    assert!(!reused_surfaces.probes.is_empty());
    let texels = reused_surfaces.words.len();
    assert_eq!(texels, reference_surfaces.words.len());
    let differing = reused_surfaces
        .words
        .iter()
        .zip(&reference_surfaces.words)
        .filter(|(a, b)| a != b)
        .count();
    eprintln!("surface words differing: {differing} of {texels}");
    assert_eq!(differing, 0, "surface captures differ");

    let scale = reference
        .probes
        .iter()
        .flat_map(|p| p.coefficients)
        .map(|c| c.abs().max_element())
        .fold(0.0f32, f32::max);
    assert!(scale > 0.0, "the probes see the glowing blocks");
    let mut worst = (0.0f32, 0);
    for (index, (got, want)) in reused.probes.iter().zip(&reference.probes).enumerate() {
        for (a, b) in got.coefficients.iter().zip(&want.coefficients) {
            let error = (*a - *b).abs().max_element() / scale;
            if error > worst.0 {
                worst = (error, index);
            }
        }
        assert!(
            (got.validity - want.validity).abs() < 1e-3,
            "probe {index}: validity {} vs {}",
            got.validity,
            want.validity
        );
    }
    let (error, index) = worst;
    eprintln!("worst probe error {error} (probe {index})");
    assert!(
        error < 1e-4,
        "probe {index} differs by {error} of the brightest coefficient: {:?} vs {:?}",
        reused.probes[index],
        reference.probes[index]
    );
    // Reuse did happen: the bake under test prepared a fraction of the draws.
    let faces_prepared = fresh.draws_prepared();
    assert!(
        prepared * 10 < faces_prepared,
        "prepared {prepared}, every face {faces_prepared}"
    );
}

#[test]
fn relit_probes_blend_in_and_snap_once_settled() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // Eight red probes in an empty black scene: relit, they go black.
    let mut data = IrradianceVolumeData::uniform([2, 2, 2], Vec3::X).unwrap();
    data.probes[0].validity = 0.0;
    let volume = renderer.create_irradiance_volume(&ctx, &data).unwrap();
    let settings = dark_settings();
    let frame = FrameDesc::new(room_camera(), &settings);
    let request = IrradianceRelightRequest {
        volume,
        transform: Mat4::from_scale(Vec3::splat(2.0)),
        probes: 3,
        captures: 8,
        refresh: false,
        resolution: 8,
        bounces: 1,
        restart: false,
        skip_buried: true,
    };
    let red = |renderer: &Renderer, i: usize| {
        renderer
            .read_irradiance_volume(&ctx, volume)
            .unwrap()
            .probes[i]
            .coefficients[0]
            .x
    };
    // Calls of three: the pass of the seven usable probes ends in the third call, and
    // nothing shows before it does.
    let mut steps = Vec::new();
    for _ in 0..2 {
        let step = renderer
            .relight_irradiance_volumes(&ctx, &frame, &[request], 0.1, 1.0)
            .remove(0)
            .unwrap();
        steps.push((step.probes, step.pass, step.finished));
    }
    assert_eq!(red(&renderer, 1), 1.0, "unchanged until the pass ends");
    assert!(!renderer.irradiance_volume_settling(volume));
    let step = renderer
        .relight_irradiance_volumes(&ctx, &frame, &[request], 0.1, 1.0)
        .remove(0)
        .unwrap();
    steps.push((step.probes, step.pass, step.finished));
    assert_eq!(
        steps,
        [(3, 7, false), (3, 7, false), (1, 7, true)],
        "the buried probe is left out; a call ends at the end of a pass"
    );
    assert!(renderer.irradiance_volume_settling(volume));
    // The shown probes move towards black by 1 − e^(−0.1) in that call.
    let expected = (-0.1f32).exp();
    for i in 1..8 {
        let v = red(&renderer, i);
        assert!((v - expected).abs() < 0.01, "probe {i}: {v} vs {expected}");
    }
    let shown = renderer.read_irradiance_volume(&ctx, volume).unwrap();
    assert_eq!(
        shown.probes[0].validity, 0.0,
        "a skipped probe stays unused"
    );
    assert!(shown.probes[1..].iter().all(|p| p.validity == 1.0));
    // Blending goes on without relights, then snaps exactly.
    renderer.relight_irradiance_volumes(&ctx, &frame, &[], 0.2, 1.0);
    let v = red(&renderer, 1);
    assert!((v - (-0.3f32).exp()).abs() < 0.01, "{v}");
    renderer.relight_irradiance_volumes(&ctx, &frame, &[], 10.0, 1.0);
    assert!(!renderer.irradiance_volume_settling(volume));
    assert_eq!(red(&renderer, 1), 0.0);

    // Bad requests fail alone; a pass without skipping covers every probe.
    let flat = IrradianceRelightRequest {
        transform: Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0)),
        ..request
    };
    let all = IrradianceRelightRequest {
        skip_buried: false,
        probes: 0,
        ..request
    };
    let other = renderer
        .create_irradiance_volume(&ctx, &IrradianceVolumeData::new([1, 1, 1]).unwrap())
        .unwrap();
    assert!(renderer.destroy_irradiance_volume(other));
    let gone = IrradianceRelightRequest {
        volume: other,
        ..request
    };
    let results = renderer.relight_irradiance_volumes(&ctx, &frame, &[flat, all, gone], 0.1, 1.0);
    assert!(results[0].is_err());
    assert_eq!(
        results[1].as_ref().unwrap(),
        &IrradianceRelightStep {
            probes: 0,
            pass: 8,
            finished: false,
            captures: 8,
            captured: 8,
        },
        "a new order captures every probe again"
    );
    assert!(results[2].is_err());
    // A destroyed volume forgets its relight.
    assert!(renderer.destroy_irradiance_volume(volume));
    assert!(!renderer.irradiance_volume_settling(volume));
}

#[test]
fn relights_wait_for_every_probes_surfaces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let data = IrradianceVolumeData::uniform([2, 2, 2], Vec3::X).unwrap();
    let volume = renderer.create_irradiance_volume(&ctx, &data).unwrap();
    let settings = dark_settings();
    let frame = FrameDesc::new(room_camera(), &settings);
    let request = IrradianceRelightRequest {
        volume,
        transform: Mat4::from_scale(Vec3::splat(2.0)),
        probes: 8,
        captures: 3,
        refresh: false,
        resolution: 8,
        bounces: 1,
        restart: false,
        skip_buried: false,
    };
    let mut step = |request: IrradianceRelightRequest| {
        let s = renderer
            .relight_irradiance_volumes(&ctx, &frame, &[request], 0.1, 0.0)
            .remove(0)
            .unwrap();
        (s.captures, s.captured, s.probes, s.finished)
    };
    // Three surfaces per call: nothing is relit until all eight are captured.
    assert_eq!(step(request), (3, 3, 0, false));
    assert_eq!(step(request), (3, 6, 0, false));
    assert_eq!(step(request), (2, 8, 8, true));
    // Captured once, unless refreshed.
    assert_eq!(step(request), (0, 8, 8, true));
    let refresh = IrradianceRelightRequest {
        refresh: true,
        probes: 0,
        ..request
    };
    assert_eq!(step(refresh), (3, 8, 0, false));
    // A moved box or a larger face size captures every probe again.
    let moved = IrradianceRelightRequest {
        transform: Mat4::from_scale(Vec3::splat(3.0)),
        captures: 0,
        ..request
    };
    assert_eq!(step(moved), (0, 0, 0, false));
    assert_eq!(
        step(IrradianceRelightRequest {
            captures: 8,
            ..moved
        }),
        (8, 8, 8, true)
    );
    let finer = IrradianceRelightRequest {
        resolution: 16,
        captures: 0,
        ..moved
    };
    assert_eq!(step(finer), (0, 0, 0, false));
    let gone = renderer
        .read_irradiance_volume(&ctx, volume)
        .unwrap()
        .probes[0]
        .coefficients[0];
    assert!(
        gone.length() < 1e-4,
        "an empty scene relights black: {gone}"
    );
}

/// A mirror floor under a bright emissive red box, no other light.
fn mirror_scene(
    ctx: &GpuContext,
    renderer: &mut Renderer,
    roughness: f32,
) -> (Vec<DrawItem>, CameraDesc) {
    let floor = renderer.create_mesh(ctx, &MeshData::plane(Vec2::splat(20.0), 0));
    let cube = renderer.create_mesh(ctx, &MeshData::cube(1.0));
    let mirror = MaterialParams::color(Vec4::new(0.9, 0.9, 0.9, 1.0), 1.0, roughness);
    let glow = MaterialParams {
        emissive: Vec3::new(1.0, 0.1, 0.05),
        emissive_strength: 2.0,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    };
    let items = vec![
        draw(floor, mirror, Mat4::IDENTITY, false),
        draw(
            cube,
            glow,
            Mat4::from_translation(Vec3::new(0.0, 1.0, -2.0)),
            false,
        ),
    ];
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 2.0, 5.0),
        Vec3::new(0.0, 0.0, -1.0),
        0.9,
        0.1,
        50.0,
    );
    (items, camera)
}

/// Mean red (0-255) where the floor mirrors the box: around the box's mirror image.
fn floor_red(image: &Image, camera: &CameraDesc) -> f32 {
    let (x, y) = project(camera, SIZE, SIZE, Vec3::new(0.0, -1.0, -2.0));
    image.mean_rgb(x, y, 3).x
}

#[test]
fn screen_space_reflections_show_what_the_fallback_cannot() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let (items, camera) = mirror_scene(&ctx, &mut renderer, 0.05);
    let mut settings = dark_settings();
    settings.shadows.enabled = false;
    let off = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &items,
            ..FrameDesc::new(camera, &settings)
        },
        SIZE,
        SIZE,
    );
    assert_eq!(renderer.screen_effects_memory(), 0, "allocated lazily");
    settings.ssr.enabled = true;
    let on = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &items,
            ..FrameDesc::new(camera, &settings)
        },
        SIZE,
        SIZE,
    );
    off.save("ssr_off");
    on.save("ssr_on");
    assert!(renderer.screen_effects_memory() > 0);
    let (dark, reflected) = (floor_red(&off, &camera), floor_red(&on, &camera));
    assert!(dark < 2.0, "no fallback reflection without sky: {dark}");
    assert!(
        reflected > dark + 60.0,
        "the box shows in the floor: {dark} -> {reflected}"
    );
}

#[test]
fn screen_space_reflections_skip_rough_surfaces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let (items, camera) = mirror_scene(&ctx, &mut renderer, 0.9);
    let mut settings = dark_settings();
    settings.shadows.enabled = false;
    settings.ssr.enabled = true;
    settings.ssr.max_roughness = 0.5;
    let image = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &items,
            ..FrameDesc::new(camera, &settings)
        },
        SIZE,
        SIZE,
    );
    let red = floor_red(&image, &camera);
    assert!(red < 2.0, "{red}");
}

#[test]
fn screen_space_reflections_through_volumetric_fog_are_fogged_once() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let (items, camera) = mirror_scene(&ctx, &mut renderer, 0.05);
    let mut settings = dark_settings();
    settings.shadows.enabled = false;
    settings.ssr.enabled = true;
    // Keep the box (radiance 2) below the 8-bit output's white.
    settings.exposure = 0.3;
    // Fog that only absorbs: no lights, no ambient, so its in-scattering is black.
    settings.volumetric_fog.density = 0.08;
    settings.volumetric_fog.ambient_intensity = 0.0;
    settings.volumetric_fog.temporal = false;
    let mut shot = |settings: &RenderSettings, msaa: u32, name: &str| {
        let mut s = settings.clone();
        s.msaa_samples = msaa;
        let frame = FrameDesc {
            draws: &items,
            ..FrameDesc::new(camera, &s)
        };
        // Twice: the reflections read the previous frame, which must have the same fog.
        render(&mut renderer, &ctx, &frame, SIZE, SIZE);
        let image = render(&mut renderer, &ctx, &frame, SIZE, SIZE);
        image.save(name);
        image
    };
    let (bx, by) = project(&camera, SIZE, SIZE, Vec3::new(0.0, 1.0, -1.5));
    for msaa in [1, 4] {
        settings.volumetric_fog.enabled = false;
        let clear = shot(&settings, msaa, &format!("ssr_vfog_clear_{msaa}x"));
        settings.volumetric_fog.enabled = true;
        let foggy = shot(&settings, msaa, &format!("ssr_vfog_foggy_{msaa}x"));
        // How much of the box's light the fog lets through, seen directly and mirrored.
        let direct = foggy.mean_rgb(bx, by, 2).x / clear.mean_rgb(bx, by, 2).x.max(1.0);
        let mirrored = floor_red(&foggy, &camera) / floor_red(&clear, &camera).max(1.0);
        assert!(
            floor_red(&clear, &camera) > 60.0,
            "the floor mirrors the box ({msaa}x)"
        );
        assert!(direct > 0.2 && direct < 0.85, "the fog absorbs: {direct}");
        // The mirror image lies a little closer than the box, so fogged once (by the
        // floor only) it keeps at least as much as the box; fogged twice, about the
        // square of that.
        assert!(
            mirrored > direct * 0.9,
            "the reflection is fogged once ({msaa}x): mirrored {mirrored}, direct {direct}"
        );
    }
}

/// A white rough floor in front of a bright red emissive wall (its face at z = −1.9), no
/// other light unless `settings` add sky light.
fn bounce_scene(ctx: &GpuContext, renderer: &mut Renderer) -> (Vec<DrawItem>, CameraDesc) {
    let floor = renderer.create_mesh(ctx, &MeshData::plane(Vec2::splat(20.0), 0));
    let cube = renderer.create_mesh(ctx, &MeshData::cube(1.0));
    let glow = MaterialParams {
        emissive: Vec3::new(1.0, 0.05, 0.02),
        emissive_strength: 2.0,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    };
    let items = vec![
        draw(floor, gray(0.8, 1.0), Mat4::IDENTITY, false),
        slab(
            cube,
            Vec3::new(0.0, 1.0, -2.0),
            Vec3::new(4.0, 2.0, 0.2),
            glow,
        ),
    ];
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 2.5, 3.0),
        Vec3::new(0.0, 0.0, -1.0),
        0.9,
        0.1,
        50.0,
    );
    (items, camera)
}

fn scene_frame<'a>(
    items: &'a [DrawItem],
    camera: CameraDesc,
    settings: &'a RenderSettings,
) -> FrameDesc<'a> {
    FrameDesc {
        draws: items,
        ..FrameDesc::new(camera, settings)
    }
}

#[test]
fn screen_space_gi_bounces_the_light_of_what_is_on_screen() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let (items, camera) = bounce_scene(&ctx, &mut renderer);
    let mut settings = dark_settings();
    settings.shadows.enabled = false;
    let near = project(&camera, SIZE, SIZE, Vec3::new(0.0, 0.0, -1.4));
    let off = render(
        &mut renderer,
        &ctx,
        &scene_frame(&items, camera, &settings),
        SIZE,
        SIZE,
    );
    let unlit = off.mean_rgb(near.0, near.1, 2);
    assert!(unlit.x < 2.0, "nothing lights the floor: {unlit}");
    let base_memory = renderer.screen_effects_memory();

    settings.ssgi.enabled = true;
    // A few frames: the first reads the previous one, the next ones accumulate.
    let mut on = render(
        &mut renderer,
        &ctx,
        &scene_frame(&items, camera, &settings),
        SIZE,
        SIZE,
    );
    for _ in 0..3 {
        on = render(
            &mut renderer,
            &ctx,
            &scene_frame(&items, camera, &settings),
            SIZE,
            SIZE,
        );
    }
    on.save("ssgi_on");
    let lit = on.mean_rgb(near.0, near.1, 2);
    assert!(
        lit.x > unlit.x + 12.0,
        "the wall's light reaches the floor: {unlit} -> {lit}"
    );
    assert!(lit.x > lit.y * 3.0, "and it is red: {lit}");
    let far = project(&camera, SIZE, SIZE, Vec3::new(0.0, 0.0, 1.5));
    assert!(
        on.mean_rgb(far.0, far.1, 2).x < lit.x * 0.6,
        "less of it further away"
    );
    let with_gi = renderer.screen_effects_memory();
    assert!(with_gi > base_memory);

    // Every option renders (no history, no denoiser, every quality).
    for (quality, temporal, denoise) in [
        (ember_renderer::LightingQuality::Low, false, false),
        (ember_renderer::LightingQuality::High, true, false),
        (ember_renderer::LightingQuality::Medium, false, true),
    ] {
        settings.ssgi.quality = quality;
        settings.ssgi.temporal = temporal;
        settings.ssgi.denoise = denoise;
        let image = render(
            &mut renderer,
            &ctx,
            &scene_frame(&items, camera, &settings),
            SIZE,
            SIZE,
        );
        let red = image.mean_rgb(near.0, near.1, 2).x;
        assert!(
            red > unlit.x + 8.0,
            "{quality:?} {temporal} {denoise}: {red}"
        );
    }

    // With MSAA (new targets, so the first frame warms the history up again).
    settings.msaa_samples = 4;
    let image = render(
        &mut renderer,
        &ctx,
        &scene_frame(&items, camera, &settings),
        SIZE,
        SIZE,
    );
    let red = image.mean_rgb(near.0, near.1, 2).x;
    assert!(red > unlit.x + 8.0, "with MSAA: {red}");

    // Off again: the buffers go and the floor is dark.
    settings.ssgi.enabled = false;
    let again = render(
        &mut renderer,
        &ctx,
        &scene_frame(&items, camera, &settings),
        SIZE,
        SIZE,
    );
    assert!(again.mean_rgb(near.0, near.1, 2).x < 2.0);
    assert!(renderer.screen_effects_memory() < with_gi);
}

#[test]
fn screen_space_gi_keeps_the_probe_light_where_its_rays_miss() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let (mut items, camera) = bounce_scene(&ctx, &mut renderer);
    // A gray wall: only the sky lights the scene.
    items[1].material = gray(0.5, 1.0);
    let mut settings = plain_settings();
    settings.tonemapper = Tonemapper::None;
    settings.fxaa = false;
    settings.show_skybox = false;
    let open = project(&camera, SIZE, SIZE, Vec3::new(0.0, 0.0, 2.0));
    let corner = project(&camera, SIZE, SIZE, Vec3::new(0.0, 0.0, -1.75));
    let off = render(
        &mut renderer,
        &ctx,
        &scene_frame(&items, camera, &settings),
        SIZE,
        SIZE,
    );
    settings.ssgi.enabled = true;
    let mut on = render(
        &mut renderer,
        &ctx,
        &scene_frame(&items, camera, &settings),
        SIZE,
        SIZE,
    );
    for _ in 0..3 {
        on = render(
            &mut renderer,
            &ctx,
            &scene_frame(&items, camera, &settings),
            SIZE,
            SIZE,
        );
    }
    on.save("ssgi_sky");
    let (sky, kept) = (
        off.mean_luma(open.0, open.1, 2),
        on.mean_luma(open.0, open.1, 2),
    );
    assert!(sky > 20.0, "the sky lights the floor: {sky}");
    assert!(
        (kept - sky).abs() < sky * 0.15,
        "the open floor keeps its sky light: {sky} -> {kept}"
    );
    let (lit, occluded) = (
        off.mean_luma(corner.0, corner.1, 1),
        on.mean_luma(corner.0, corner.1, 1),
    );
    assert!(
        occluded < lit * 0.95,
        "the wall shadows the sky at its foot: {lit} -> {occluded}"
    );
}

/// A roof of four slabs with a 2 × 2 hole over the origin, at height 8.
fn shaft_scene(ctx: &GpuContext, renderer: &mut Renderer) -> Vec<DrawItem> {
    let cube = renderer.create_mesh(ctx, &MeshData::cube(1.0));
    let m = gray(0.5, 0.9);
    vec![
        slab(
            cube,
            Vec3::new(-11.0, 8.0, 0.0),
            Vec3::new(20.0, 0.5, 40.0),
            m,
        ),
        slab(
            cube,
            Vec3::new(11.0, 8.0, 0.0),
            Vec3::new(20.0, 0.5, 40.0),
            m,
        ),
        slab(
            cube,
            Vec3::new(0.0, 8.0, -11.0),
            Vec3::new(2.0, 0.5, 20.0),
            m,
        ),
        slab(
            cube,
            Vec3::new(0.0, 8.0, 11.0),
            Vec3::new(2.0, 0.5, 20.0),
            m,
        ),
    ]
}

#[test]
fn volumetric_fog_shows_shadowed_light_shafts() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let items = shaft_scene(&ctx, &mut renderer);
    let mut settings = dark_settings();
    settings.shadows.max_distance = 60.0;
    let sun = DirectionalLightDesc {
        direction: Vec3::NEG_Y,
        color: Vec3::ONE,
        intensity: 8.0,
        cast_shadows: true,
        ..Default::default()
    };
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 3.0, 12.0),
        Vec3::new(0.0, 3.0, 0.0),
        1.0,
        0.1,
        100.0,
    );
    let mut frame_with = |s: &RenderSettings| -> Image {
        let frame = FrameDesc {
            draws: &items,
            sun: Some(sun),
            ..FrameDesc::new(camera, s)
        };
        render(&mut renderer, &ctx, &frame, SIZE, SIZE)
    };
    let clear = frame_with(&settings);
    settings.volumetric_fog.enabled = true;
    settings.volumetric_fog.density = 0.08;
    settings.volumetric_fog.ambient_intensity = 0.0;
    settings.volumetric_fog.anisotropy = 0.0;
    settings.volumetric_fog.temporal = false;
    let foggy = frame_with(&settings);
    clear.save("vfog_off");
    foggy.save("vfog_on");
    let (cx, cy) = project(&camera, SIZE, SIZE, Vec3::new(0.0, 3.0, 0.0));
    let (sx, sy) = project(&camera, SIZE, SIZE, Vec3::new(-4.0, 3.0, 0.0));
    assert!(clear.mean_luma(cx, cy, 2) < 2.0, "no fog, nothing to see");
    let shaft = foggy.mean_luma(cx, cy, 2);
    let shadowed = foggy.mean_luma(sx, sy, 2);
    assert!(
        shaft > shadowed + 10.0,
        "the shaft under the hole is brighter than the fog in the roof's shadow: {shaft} vs {shadowed}"
    );
    // Off again: nothing is computed and the image is the clear one.
    settings.volumetric_fog.enabled = false;
    let again = frame_with(&settings);
    assert!((again.mean_luma(cx, cy, 2) - clear.mean_luma(cx, cy, 2)).abs() < 0.5);
}

#[test]
fn volumetric_fog_scatters_point_lights_and_hides_the_background() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let glow = MaterialParams {
        emissive: Vec3::ONE,
        emissive_strength: 1.0,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    };
    let items = [slab(
        wall,
        Vec3::new(0.0, 2.0, -30.0),
        Vec3::new(80.0, 40.0, 1.0),
        glow,
    )];
    let mut settings = dark_settings();
    let lights = [PointLightDesc {
        position: Vec3::new(0.0, 2.0, 0.0),
        color: Vec3::ONE,
        intensity: 40.0,
        range: 6.0,
        cast_shadows: false,
        ..Default::default()
    }];
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 2.0, 8.0),
        Vec3::new(0.0, 2.0, -30.0),
        1.0,
        0.1,
        100.0,
    );
    let (lx, ly) = project(&camera, SIZE, SIZE, lights[0].position);
    let (fx, fy) = project(&camera, SIZE, SIZE, Vec3::new(20.0, 12.0, -30.0));
    let mut luma = |settings: &RenderSettings, lit: bool, name: &str| {
        let frame = FrameDesc {
            draws: &items,
            point_lights: if lit { &lights } else { &[] },
            ..FrameDesc::new(camera, settings)
        };
        let image = render(&mut renderer, &ctx, &frame, SIZE, SIZE);
        image.save(name);
        (image.mean_luma(lx, ly, 2), image.mean_luma(fx, fy, 2))
    };
    let (_, clear_wall) = luma(&settings, false, "vfog_wall_clear");
    settings.volumetric_fog.enabled = true;
    settings.volumetric_fog.density = 0.15;
    settings.volumetric_fog.ambient_intensity = 0.0;
    settings.volumetric_fog.temporal = false;
    let (dark_center, foggy_wall) = luma(&settings, false, "vfog_wall_foggy");
    let (halo, _) = luma(&settings, true, "vfog_point");
    assert!(
        clear_wall > 200.0,
        "the wall glows without fog: {clear_wall}"
    );
    // 38 units of fog at 0.15 per unit let 0.3 % through.
    assert!(
        foggy_wall < 20.0,
        "the fog absorbs the background: {foggy_wall}"
    );
    assert!(dark_center < 20.0, "{dark_center}");
    assert!(
        halo > dark_center + 40.0,
        "the light glows in the fog: {halo}"
    );
}

fn floor_and_area(area: AreaLightDesc) -> (Vec<AreaLightDesc>, CameraDesc) {
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    (vec![area], camera)
}

fn panel(facing_down: bool) -> AreaLightDesc {
    AreaLightDesc {
        position: Vec3::new(0.0, 2.0, 0.0),
        right: Vec3::X,
        // right × up = −Y faces the floor.
        up: if facing_down { Vec3::Z } else { Vec3::NEG_Z },
        width: 2.0,
        height: 1.0,
        shape: AreaLightShape::Rectangle,
        color: Vec3::ONE,
        intensity: 10.0,
        two_sided: false,
        range: 20.0,
        cast_shadows: false,
    }
}

#[test]
fn area_lights_light_their_front_side() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 30.0);
    let items = [draw(floor, gray(0.8, 0.9), Mat4::IDENTITY, false)];
    let settings = dark_settings();
    let mut luma = |area: AreaLightDesc| {
        let (lights, camera) = floor_and_area(area);
        let frame = FrameDesc {
            draws: &items,
            area_lights: &lights,
            ..FrameDesc::new(camera, &settings)
        };
        let image = render(&mut renderer, &ctx, &frame, SIZE, SIZE);
        let (x, y) = project(&camera, SIZE, SIZE, Vec3::ZERO);
        image.mean_luma(x, y, 3)
    };
    let down = luma(panel(true));
    let up = luma(panel(false));
    let two_sided = luma(AreaLightDesc {
        two_sided: true,
        ..panel(false)
    });
    let disc = luma(AreaLightDesc {
        shape: AreaLightShape::Disc,
        ..panel(true)
    });
    assert!(down > 20.0, "the panel lights the floor below: {down}");
    assert!(up < 2.0, "its back emits nothing: {up}");
    assert!(
        (two_sided - down).abs() < 3.0,
        "two-sided: {two_sided} vs {down}"
    );
    assert!(disc > 20.0, "discs light too: {disc}");
}

/// Floor luma under a 0.5 m cube hovering halfway between the floor and a square panel of
/// edge `size` at 3 m, sampled at the floor points `xs` along +X, as a fraction of the same
/// points lit without shadows.
fn area_shadow_profile(
    ctx: &GpuContext,
    renderer: &mut Renderer,
    size: f32,
    settings: &RenderSettings,
    xs: &[f32],
    name: &str,
) -> Vec<f32> {
    let floor = ground(renderer, ctx, 30.0);
    let cube = renderer.create_mesh(ctx, &MeshData::cube(0.5));
    let items = [
        draw(floor, gray(0.8, 1.0), Mat4::IDENTITY, true),
        draw(
            cube,
            gray(0.8, 1.0),
            Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
            true,
        ),
    ];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let (w, h) = (256, 256);
    let mut luma = |cast_shadows: bool| {
        let area = [AreaLightDesc {
            position: Vec3::new(0.0, 3.0, 0.0),
            width: size,
            height: size,
            intensity: 30.0,
            range: 30.0,
            cast_shadows,
            ..panel(true)
        }];
        let image = render(
            renderer,
            ctx,
            &FrameDesc {
                draws: &items,
                area_lights: &area,
                ..FrameDesc::new(camera, settings)
            },
            w,
            h,
        );
        if cast_shadows {
            image.save(name);
        }
        xs.iter()
            .map(|&x| {
                let (px, py) = project(&camera, w, h, Vec3::new(x, 0.0, 0.0));
                image.mean_luma(px, py, 1)
            })
            .collect::<Vec<f32>>()
    };
    let open = luma(false);
    let shadowed = luma(true);
    open.iter()
        .zip(&shadowed)
        .map(|(o, s)| s / o.max(1e-3))
        .collect()
}

#[test]
fn area_light_shadows_soften_with_the_light_size() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = dark_settings();
    settings.shadows.local_shadows = true;
    // Under the cube; just outside the shadow a point light there would cast (0.5 m);
    // farther out.
    let xs = [0.0, 0.8, 2.5];
    let small = area_shadow_profile(
        &ctx,
        &mut renderer,
        0.1,
        &settings,
        &xs,
        "area_shadow_small",
    );
    let medium = area_shadow_profile(
        &ctx,
        &mut renderer,
        0.6,
        &settings,
        &xs,
        "area_shadow_medium",
    );
    let large = area_shadow_profile(
        &ctx,
        &mut renderer,
        2.0,
        &settings,
        &xs,
        "area_shadow_large",
    );
    eprintln!("visible fraction, small: {small:?}, medium: {medium:?}, large: {large:?}");
    // A small light casts a dark, hard shadow.
    assert!(small[0] < 0.15, "umbra under a small light: {small:?}");
    assert!(small[1] > 0.85, "hard edge: {small:?}");
    // A large one is seen around the cube: no umbra, and a penumbra reaching past the
    // small light's shadow.
    assert!(
        large[0] > 0.3 && large[0] < 0.9,
        "soft shadow under a large light: {large:?}"
    );
    assert!(large[1] < 0.97, "wide penumbra: {large:?}");
    // The penumbra widens with the light (the cube still hides all of the medium one from
    // the floor below it).
    assert!(
        small[0] <= medium[0]
            && medium[0] < large[0]
            && small[1] >= medium[1]
            && medium[1] > large[1],
        "{small:?} {medium:?} {large:?}"
    );
    // Open floor stays lit.
    assert!(small[2] > 0.95 && large[2] > 0.95, "{small:?} {large:?}");

    // Without local shadows (or budget) area lights stay unshadowed.
    settings.shadows.max_local_shadows = 0;
    let none = area_shadow_profile(&ctx, &mut renderer, 0.1, &settings, &xs, "area_shadow_none");
    assert!(none[0] > 0.95, "no shadow without budget: {none:?}");
}

/// Visible fraction of a rectangle light (centre `light`, half sizes `hx` along X and `hz`
/// along Z, facing down) from the floor point `p`, by ray casting against the box
/// `lo..hi`: every light point weighted by the cosines at both ends over the squared
/// distance (the diffuse form factor), on a fine grid.
fn reference_visibility(p: Vec3, light: Vec3, hx: f32, hz: f32, lo: Vec3, hi: Vec3) -> f32 {
    let blocked = |q: Vec3| {
        // Slab test of the segment p → q against the box.
        let d = q - p;
        let (mut t0, mut t1) = (0.0f32, 1.0f32);
        for k in 0..3 {
            if d[k].abs() < 1e-9 {
                if p[k] < lo[k] || p[k] > hi[k] {
                    return false;
                }
            } else {
                let (a, b) = ((lo[k] - p[k]) / d[k], (hi[k] - p[k]) / d[k]);
                t0 = t0.max(a.min(b));
                t1 = t1.min(a.max(b));
            }
        }
        t0 <= t1
    };
    let (nx, nz) = (600, 12);
    let (mut seen, mut all) = (0.0, 0.0);
    for i in 0..nx {
        for j in 0..nz {
            let q = light
                + Vec3::new(
                    hx * ((i as f32 + 0.5) / nx as f32 * 2.0 - 1.0),
                    0.0,
                    hz * ((j as f32 + 0.5) / nz as f32 * 2.0 - 1.0),
                );
            let d = q - p;
            let r2 = d.length_squared();
            let w = (d.y / r2.sqrt()).max(0.0) * (d.y / r2.sqrt()).max(0.0) / r2;
            all += w;
            if !blocked(q) {
                seen += w;
            }
        }
    }
    seen / all
}

/// A long strip light over a thin plate and over a cube: their shadows on the floor are
/// sharp across the strip and stretched along it, as ray casting says, not one round
/// penumbra the size of the strip (which missed by up to 0.25 here).
#[test]
fn area_light_shadows_of_strips_stretch_along_the_strip() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = dark_settings();
    settings.shadows.local_shadows = true;
    let floor = ground(&mut renderer, &ctx, 30.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(0.5));
    // Above and in front: the floor points sampled (+X, +Z) are not hidden by the caster.
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let (w, h) = (384, 384);
    let light = Vec3::new(0.0, 3.0, 0.0);
    let (hx, hz) = (1.5, 0.05);
    let points: Vec<Vec3> = [0.0, 0.4, 0.8, 1.2, 1.6, 2.2]
        .iter()
        .map(|x| Vec3::new(*x, 0.0, 0.0))
        .chain(
            [0.2, 0.4, 0.5, 0.6, 0.8]
                .iter()
                .map(|z| Vec3::new(0.0, 0.0, *z)),
        )
        .collect();
    // The image is sRGB encoded: visibility is the ratio of linear values.
    let linear = |l: f32| {
        let c = l / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let center = Vec3::new(0.0, 1.5, 0.0);
    for (name, half) in [
        ("plate", Vec3::new(0.25, 0.01, 0.25)),
        ("cube", Vec3::splat(0.25)),
    ] {
        let items = [
            draw(floor, gray(0.8, 1.0), Mat4::IDENTITY, true),
            draw(
                cube,
                gray(0.8, 1.0),
                Mat4::from_scale_rotation_translation(half / 0.25, Quat::IDENTITY, center),
                true,
            ),
        ];
        let mut luma = |cast_shadows: bool| {
            let area = [AreaLightDesc {
                position: light,
                width: 2.0 * hx,
                height: 2.0 * hz,
                intensity: 12.0,
                range: 30.0,
                cast_shadows,
                ..panel(true)
            }];
            let image = render(
                &mut renderer,
                &ctx,
                &FrameDesc {
                    draws: &items,
                    area_lights: &area,
                    ..FrameDesc::new(camera, &settings)
                },
                w,
                h,
            );
            if cast_shadows {
                image.save(&format!("area_shadow_strip_{name}"));
            }
            points
                .iter()
                .map(|p| {
                    let (px, py) = project(&camera, w, h, *p);
                    image.mean_luma(px, py, 2)
                })
                .collect::<Vec<f32>>()
        };
        let open = luma(false);
        let shadowed = luma(true);
        assert!(
            open.iter().all(|l| *l > 20.0 && *l < 250.0),
            "{name} exposure: {open:?}"
        );
        let (lo, hi) = (center - half, center + half);
        let mut worst: f32 = 0.0;
        for ((p, o), s) in points.iter().zip(&open).zip(&shadowed) {
            let seen = linear(*s) / linear(*o);
            let expect = reference_visibility(*p, light, hx, hz, lo, hi);
            eprintln!("{name} {p}: {seen:.3} (ray cast {expect:.3})");
            worst = worst.max((seen - expect).abs());
        }
        assert!(
            worst < 0.1,
            "{name}: largest difference from ray casting: {worst}"
        );
    }
}

#[test]
fn small_distant_area_lights_match_point_lights() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 30.0);
    let items = [draw(floor, gray(0.8, 1.0), Mat4::IDENTITY, false)];
    let settings = dark_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let height = 6.0;
    let area = [AreaLightDesc {
        position: Vec3::new(0.0, height, 0.0),
        width: 0.3,
        height: 0.3,
        intensity: 60.0,
        range: 50.0,
        ..panel(true)
    }];
    let point = [PointLightDesc {
        position: Vec3::new(0.0, height, 0.0),
        color: Vec3::ONE,
        intensity: 60.0,
        range: 50.0,
        cast_shadows: false,
        ..Default::default()
    }];
    let (x, y) = project(&camera, SIZE, SIZE, Vec3::ZERO);
    let a = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &items,
            area_lights: &area,
            ..FrameDesc::new(camera, &settings)
        },
        SIZE,
        SIZE,
    )
    .mean_luma(x, y, 2);
    let p = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &items,
            point_lights: &point,
            ..FrameDesc::new(camera, &settings)
        },
        SIZE,
        SIZE,
    )
    .mean_luma(x, y, 2);
    assert!(p > 10.0, "{p}");
    assert!((a - p).abs() < p * 0.2, "area {a} vs point {p}");
}

#[test]
fn everything_on_with_msaa_and_transparency_renders() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let (mut items, camera) = mirror_scene(&ctx, &mut renderer, 0.1);
    let glass = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 16, 8));
    items.push(draw(
        glass,
        MaterialParams {
            alpha_mode: ember_renderer::AlphaMode::Blend,
            ..MaterialParams::color(Vec4::new(0.2, 0.4, 1.0, 0.5), 0.0, 0.2)
        },
        Mat4::from_translation(Vec3::new(1.0, 0.5, 0.0)),
        false,
    ));
    let data = IrradianceVolumeData::uniform([2, 2, 2], Vec3::splat(0.2)).unwrap();
    let volume = renderer.create_irradiance_volume(&ctx, &data).unwrap();
    let volumes = [IrradianceVolumeDesc {
        volume,
        transform: Mat4::from_scale(Vec3::splat(8.0)),
        blend_distance: 1.0,
        intensity: 1.0,
        priority: 0,
        normal_bias: 0.1,
    }];
    let (areas, _) = floor_and_area(AreaLightDesc {
        cast_shadows: true,
        ..panel(true)
    });
    let mut settings = RenderSettings {
        msaa_samples: 4,
        ..RenderSettings::default()
    };
    settings.shadows.local_shadows = true;
    settings.ssr.enabled = true;
    settings.volumetric_fog.enabled = true;
    let frame = FrameDesc {
        draws: &items,
        irradiance_volumes: &volumes,
        area_lights: &areas,
        ..FrameDesc::new(camera, &settings)
    };
    for _ in 0..3 {
        let image = render(&mut renderer, &ctx, &frame, 96, 64);
        assert!(image.total_luma() > 0.0);
    }
    // Resizing reallocates the size-dependent targets.
    let image = render(&mut renderer, &ctx, &frame, 64, 96);
    assert!(image.total_luma() > 0.0);
}

/// Linear-output luma of the floor point under the panel's mirror image, for a mirror
/// floor and a 1 × 1 m panel of fixed radiance at `height`.
fn mirror_image_luma(
    ctx: &GpuContext,
    renderer: &mut Renderer,
    items: &[DrawItem],
    settings: &RenderSettings,
    height: f32,
) -> f32 {
    let (hc, zc) = (2.0f32, 6.0f32);
    let camera = CameraDesc::look_at(Vec3::new(0.0, hc, zc), Vec3::ZERO, 0.9, 0.05, 100.0);
    let area = [AreaLightDesc {
        position: Vec3::new(0.0, height, 0.0),
        width: 1.0,
        height: 1.0,
        // Radiance 0.5 (intensity / area).
        intensity: 0.5,
        range: 100.0,
        ..panel(true)
    }];
    // Where the eye sees the panel's centre in the mirror.
    let z = zc * height / (hc + height);
    let (x, y) = project(&camera, SIZE, SIZE, Vec3::new(0.0, 0.0, z));
    render(
        renderer,
        ctx,
        &FrameDesc {
            draws: items,
            area_lights: &area,
            ..FrameDesc::new(camera, settings)
        },
        SIZE,
        SIZE,
    )
    .mean_luma(x, y, 1)
}

#[test]
fn mirror_floors_reflect_area_lights_at_their_brightness() {
    // Review R1: the specular lobe was widened twice, so a mirror showed an area light
    // at a few percent of its brightness.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 60.0);
    let mirror = MaterialParams::color(Vec4::new(0.9, 0.9, 0.9, 1.0), 1.0, 0.05);
    let items = [draw(floor, mirror, Mat4::IDENTITY, false)];
    let settings = dark_settings();
    let lumas: Vec<f32> = [0.5f32, 1.0, 2.0, 4.0]
        .iter()
        .map(|h| mirror_image_luma(&ctx, &mut renderer, &items, &settings, *h))
        .collect();
    for (h, l) in [0.5f32, 1.0, 2.0, 4.0].iter().zip(&lumas) {
        eprintln!("panel at {h} m: mirror image luma {l:.1}");
    }
    let (lo, hi) = lumas
        .iter()
        .fold((f32::MAX, 0.0f32), |(lo, hi), l| (lo.min(*l), hi.max(*l)));
    assert!(
        lo > MIRROR_MIN,
        "the mirror shows the panel brightly: {lumas:?}"
    );
    assert!(hi < lo * 1.6, "at every height: {lumas:?}");
}

#[test]
fn thin_area_lights_keep_their_brightness() {
    // Review R2: a clamped edge angle made thin strips and tiny squares up to 11× too
    // bright. At the same intensity the floor below must stay as lit as the strip
    // narrows.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 60.0);
    let items = [draw(floor, gray(0.8, 1.0), Mat4::IDENTITY, false)];
    let settings = dark_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let (x, y) = project(&camera, SIZE, SIZE, Vec3::ZERO);
    let mut luma = |width: f32, height: f32, intensity: f32| {
        let area = [AreaLightDesc {
            position: Vec3::new(0.0, 3.0, 0.0),
            width,
            height,
            intensity,
            range: 50.0,
            ..panel(true)
        }];
        render(
            &mut renderer,
            &ctx,
            &FrameDesc {
                draws: &items,
                area_lights: &area,
                ..FrameDesc::new(camera, &settings)
            },
            SIZE,
            SIZE,
        )
        .mean_luma(x, y, 2)
    };
    let strips: Vec<f32> = [0.2f32, 0.02, 0.005, 0.002]
        .iter()
        .map(|h| luma(2.0, *h, 3.0))
        .collect();
    let squares: Vec<f32> = [0.1f32, 0.01, 0.005]
        .iter()
        .map(|s| luma(*s, *s, 15.0))
        .collect();
    eprintln!("strips {strips:?} squares {squares:?}");
    assert!(
        strips[0] > 10.0 && squares[0] > 10.0,
        "{strips:?} {squares:?}"
    );
    for l in &strips[1..] {
        assert!(
            (l - strips[0]).abs() < strips[0] * 0.15,
            "strips: {strips:?}"
        );
    }
    for l in &squares[1..] {
        assert!(
            (l - squares[0]).abs() < squares[0] * 0.15,
            "squares: {squares:?}"
        );
    }
}

/// Reflected radiance of a GGX surface (normal +Y, `f0` 1, roughness `alpha` = perceptual²)
/// at `p` seen from `eye`, lit by the downward-facing panel `light` of radiance
/// `radiance`: the BRDF (height-correlated Smith) integrated over the panel by brute force.
fn ggx_panel_reference(
    light: &AreaLightDesc,
    radiance: f32,
    p: Vec3,
    eye: Vec3,
    alpha: f32,
) -> f32 {
    let n = Vec3::Y;
    let v = (eye - p).normalize();
    let n_dot_v = n.dot(v).max(1e-4);
    let a2 = alpha * alpha;
    let light_n = light.right.cross(light.up).normalize();
    let (nx, ny) = (600, 300);
    let d_area = light.width * light.height / (nx * ny) as f32;
    let mut sum = 0.0;
    for j in 0..ny {
        for i in 0..nx {
            let sx = ((i as f32 + 0.5) / nx as f32 - 0.5) * light.width;
            let sy = ((j as f32 + 0.5) / ny as f32 - 0.5) * light.height;
            let q = light.position + light.right * sx + light.up * sy;
            let to = q - p;
            let d2 = to.length_squared();
            let l = to / d2.sqrt();
            let n_dot_l = n.dot(l);
            let cos_light = (-l).dot(light_n);
            if n_dot_l <= 0.0 || cos_light <= 0.0 {
                continue;
            }
            let h = (v + l).normalize();
            let n_dot_h = n.dot(h).max(0.0);
            let k = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
            let d = a2 / (std::f32::consts::PI * k * k);
            let gv = n_dot_l * (n_dot_v * n_dot_v * (1.0 - a2) + a2).sqrt();
            let gl = n_dot_v * (n_dot_l * n_dot_l * (1.0 - a2) + a2).sqrt();
            let vis = 0.5 / (gv + gl);
            sum += radiance * d * vis * n_dot_l * d_area * cos_light / d2;
        }
    }
    sum
}

/// Linear value of an sRGB-encoded 8-bit channel.
fn srgb_to_linear(c: u8) -> f32 {
    let c = f32::from(c) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[test]
fn glossy_reflections_of_area_lights_match_the_integrated_ggx_lobe() {
    // The specular of area lights integrates the GGX lobe over the light (linearly
    // transformed cosines): a glossy floor's reflection of a panel has the brightness and
    // the shape of the brute-force integral, stretched towards the viewer, at every
    // roughness. The representative point it replaced was 2–3× off away from the
    // highlight's centre.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 60.0);
    let settings = dark_settings();
    let eye = Vec3::new(0.0, 2.5, 6.0);
    let camera = CameraDesc::look_at(eye, Vec3::new(0.0, 0.0, 0.5), 1.0, 0.1, 100.0);
    let radiance = 0.6;
    let light = AreaLightDesc {
        position: Vec3::new(0.0, 2.0, 0.0),
        width: 2.0,
        height: 1.0,
        intensity: radiance * 2.0,
        range: 100.0,
        ..panel(true)
    };
    let points = [
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 0.75),
        Vec3::new(0.0, 0.0, 1.5),
        Vec3::new(0.0, 0.0, 2.5),
        Vec3::new(0.0, 0.0, -1.0),
        Vec3::new(1.0, 0.0, 1.0),
        Vec3::new(1.8, 0.0, 0.5),
        Vec3::new(-0.8, 0.0, 2.0),
    ];
    let mut checked = 0;
    for roughness in [0.25f32, 0.45, 0.7] {
        let items = [draw(
            floor,
            MaterialParams::color(Vec4::ONE, 1.0, roughness),
            Mat4::IDENTITY,
            false,
        )];
        let lights = [light];
        let image = render(
            &mut renderer,
            &ctx,
            &FrameDesc {
                draws: &items,
                area_lights: &lights,
                ..FrameDesc::new(camera, &settings)
            },
            SIZE,
            SIZE,
        );
        image.save(&format!("area_ltc_r{}", (roughness * 100.0) as u32));
        for p in points {
            let (x, y) = project(&camera, SIZE, SIZE, p);
            let got = srgb_to_linear(image.pixel(x, y)[1]);
            let want = ggx_panel_reference(&light, radiance, p, eye, roughness * roughness);
            eprintln!("roughness {roughness} at {p}: {got:.4} vs reference {want:.4}");
            if want > 0.95 {
                // Clipped by the 8-bit output.
                continue;
            }
            checked += 1;
            assert!(
                (got - want).abs() <= want * 0.15 + 0.006,
                "roughness {roughness} at {p}: {got} vs {want}"
            );
        }
    }
    assert!(checked >= 18, "{checked}");
}

#[test]
fn long_area_lights_reach_their_range_from_every_point() {
    // Review R9: the range was measured from the centre, so the floor under the end of a
    // long strip got a fraction of the light under its middle.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 60.0);
    let items = [draw(floor, gray(0.8, 1.0), Mat4::IDENTITY, false)];
    let settings = dark_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 14.0, 10.0), Vec3::ZERO, 1.2, 0.1, 100.0);
    let strip = [AreaLightDesc {
        position: Vec3::new(0.0, 2.0, 0.0),
        width: 20.0,
        height: 0.3,
        intensity: 40.0,
        range: 8.0,
        ..panel(true)
    }];
    let image = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &items,
            area_lights: &strip,
            ..FrameDesc::new(camera, &settings)
        },
        SIZE,
        SIZE,
    );
    let at = |p: Vec3| {
        let (x, y) = project(&camera, SIZE, SIZE, p);
        image.mean_luma(x, y, 1)
    };
    let middle = at(Vec3::ZERO);
    let end = at(Vec3::new(8.0, 0.0, 0.0));
    eprintln!("under the middle {middle:.1}, near the end {end:.1}");
    assert!(middle > 10.0, "{middle}");
    assert!(end > middle * 0.8, "middle {middle} vs end {end}");
}

#[test]
fn irradiance_volumes_fitted_to_a_room_keep_the_sky_off_its_walls() {
    // Review R3: the volume faded in over its blend distance inside the box, so the walls
    // of a room it was fitted to got the sky's light back (a denser grid has a normal bias
    // smaller than the blend distance). It now fades out beyond the box.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let items = room(cube, false);
    let mut settings = dark_settings();
    settings.ibl_intensity = 1.0;
    let frame = FrameDesc {
        draws: &items,
        ..FrameDesc::new(room_camera(), &settings)
    };
    // Exactly the room's interior: x, z in −5..5, y in 0..4.
    let fitted = Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0))
        * Mat4::from_scale(Vec3::new(5.0, 2.0, 5.0));
    let leaking = render(&mut renderer, &ctx, &frame, SIZE, SIZE);
    let counts = [8, 4, 8];
    let data = bake(&ctx, &mut renderer, &frame, counts, fitted);
    let volume = renderer
        .create_irradiance_volume(&ctx, &data)
        .expect("upload");
    // The automatic normal bias: a quarter of the smallest probe spacing (1 m).
    let volumes = [IrradianceVolumeDesc {
        transform: fitted,
        blend_distance: 0.5,
        normal_bias: 0.25,
        ..volume_desc(volume)
    }];
    let sealed = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            irradiance_volumes: &volumes,
            ..frame
        },
        SIZE,
        SIZE,
    );
    for (what, x, y, r) in [
        ("back wall", SIZE / 2, SIZE / 2, 10),
        ("floor", SIZE / 2, SIZE - 8, 6),
    ] {
        let before = leaking.mean_luma(x, y, r);
        let after = sealed.mean_luma(x, y, r);
        eprintln!("{what}: {before:.1} -> {after:.1}");
        assert!(
            before > 20.0,
            "{what}: the sky lights it without a volume: {before}"
        );
        assert!(
            after < before * 0.2,
            "{what}: dark with the volume: {before} -> {after}"
        );
    }
}

#[test]
fn reflection_probes_in_a_baked_room_see_its_baked_light() {
    // Review R4: probe captures ignored the irradiance volumes, so a glossy floor in a
    // closed room reflected walls lit by the sky.
    use ember_renderer::ReflectionProbeDesc;
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mut items = room(cube, false);
    // A glossy floor instead of the rough one.
    items[0] = slab(
        cube,
        Vec3::new(0.0, -0.2, 0.0),
        Vec3::new(10.8, 0.4, 10.8),
        MaterialParams::color(Vec4::new(0.9, 0.9, 0.9, 1.0), 1.0, 0.1),
    );
    let mut settings = dark_settings();
    settings.ibl_intensity = 1.0;
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 2.0, 4.0),
        Vec3::new(0.0, 0.0, -2.0),
        1.2,
        0.05,
        100.0,
    );
    let frame = FrameDesc {
        draws: &items,
        ..FrameDesc::new(camera, &settings)
    };
    let data = bake(&ctx, &mut renderer, &frame, [3, 2, 3], interior());
    let volume = renderer
        .create_irradiance_volume(&ctx, &data)
        .expect("upload");
    let volumes = [volume_desc(volume)];
    let with_volume = FrameDesc {
        irradiance_volumes: &volumes,
        ..frame
    };
    let probe = renderer
        .capture_reflection_probe(&ctx, &with_volume, Vec3::new(0.0, 2.0, 0.0), 64)
        .expect("capture");
    let probes = [ReflectionProbeDesc {
        probe,
        transform: Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0))
            * Mat4::from_scale(Vec3::new(5.0, 2.1, 5.0)),
        capture_position: Vec3::new(0.0, 2.0, 0.0),
        box_projection: true,
        blend_distance: 0.0,
        intensity: 1.0,
        priority: 0,
    }];
    let (x, y) = project(&camera, SIZE, SIZE, Vec3::new(0.0, 0.0, -2.0));
    let no_probe = render(&mut renderer, &ctx, &with_volume, SIZE, SIZE).mean_luma(x, y, 4);
    let with_probe = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            reflection_probes: &probes,
            ..with_volume
        },
        SIZE,
        SIZE,
    )
    .mean_luma(x, y, 4);
    eprintln!("floor: volume only {no_probe:.1}, with a reflection probe {with_probe:.1}");
    assert!(
        with_probe < no_probe * 1.5 + 5.0,
        "the probe sees the dark room: {no_probe} -> {with_probe}"
    );
}

#[test]
fn screen_space_reflections_are_stable_in_a_still_scene() {
    // Review R5: the trace noise moved every frame without temporal accumulation, so
    // reflections of thin objects flickered in a still scene.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(20.0), 0));
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mirror = MaterialParams::color(Vec4::new(0.9, 0.9, 0.9, 1.0), 1.0, 0.05);
    let glow = MaterialParams {
        emissive: Vec3::new(1.0, 0.1, 0.05),
        emissive_strength: 2.0,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    };
    let mut items = vec![draw(floor, mirror, Mat4::IDENTITY, false)];
    // Thin poles: what coarse traces hit at some steps and miss at others.
    for i in 0..9 {
        items.push(draw(
            cube,
            glow,
            Mat4::from_translation(Vec3::new(-4.0 + i as f32, 1.0, -2.0 - i as f32 * 0.7))
                * Mat4::from_scale(Vec3::new(0.04, 2.0, 0.04)),
            false,
        ));
    }
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 2.0, 5.0),
        Vec3::new(0.0, 0.0, -1.0),
        0.9,
        0.1,
        50.0,
    );
    let mut settings = dark_settings();
    settings.ssr.enabled = true;
    settings.ssr.quality = ember_renderer::LightingQuality::Low;
    let frame = FrameDesc {
        draws: &items,
        ..FrameDesc::new(camera, &settings)
    };
    // The first frames fill the reflection history.
    let images: Vec<Image> = (0..4)
        .map(|_| render(&mut renderer, &ctx, &frame, 256, 256))
        .collect();
    let (a, b) = (&images[2], &images[3]);
    let mut differing = 0;
    for y in 0..256 {
        for x in 0..256 {
            let (p, q) = (a.pixel(x, y), b.pixel(x, y));
            if (0..3).any(|c| (i32::from(p[c]) - i32::from(q[c])).abs() > 2) {
                differing += 1;
            }
        }
    }
    assert_eq!(
        differing, 0,
        "{differing} pixels changed between still frames"
    );
}

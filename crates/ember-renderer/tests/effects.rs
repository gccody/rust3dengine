//! GPU tests for the round-5 rendering features: stylised shading (toon bands, rim light,
//! outlines), depth of field, reflection probes (capture, volumes, box projection) and soft
//! and lit particles. Skip without an adapter.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::{
    CameraDesc, Deform, DepthOfFieldSettings, DirectionalLightDesc, DofQuality, DrawChanges,
    DrawItem, FrameDesc, MaterialParams, MeshData, ParticleBatch, ParticleBlendMode,
    ParticleInstance, ProbeRefreshRequest, ReflectionProbeDesc, RenderSettings, StylizedShading,
    Tonemapper,
};

const SIZE: u32 = 128;

/// No IBL, no sky, no post effects, linear clamp tonemapping: output = linear color.
fn flat_settings() -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = Vec3::ZERO;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0)
}

fn sun(direction: Vec3, intensity: f32) -> DirectionalLightDesc {
    DirectionalLightDesc {
        direction,
        color: Vec3::ONE,
        intensity,
        cast_shadows: false,
        ..Default::default()
    }
}

fn emissive(color: Vec3) -> MaterialParams {
    MaterialParams {
        emissive: color,
        emissive_strength: 1.0,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    }
}

/// Fraction of the given luma values that fall into the `bins` most common values.
fn concentration(values: &[u8], bins: usize) -> f32 {
    let mut histogram = [0usize; 256];
    for v in values {
        histogram[*v as usize] += 1;
    }
    let mut counts: Vec<usize> = histogram.to_vec();
    counts.sort_unstable_by(|a, b| b.cmp(a));
    counts[..bins].iter().sum::<usize>() as f32 / values.len().max(1) as f32
}

#[test]
fn toon_bands_quantize_the_lighting() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 64, 32));
    let settings = flat_settings();
    let shade = |renderer: &mut ember_renderer::Renderer, stylized: StylizedShading| {
        let draws = [draw(
            sphere,
            MaterialParams {
                stylized,
                ..gray(0.8, 0.6)
            },
            Mat4::IDENTITY,
            false,
        )];
        let frame = FrameDesc {
            draws: &draws,
            sun: Some(sun(Vec3::new(-1.0, -0.6, -0.8), 2.5)),
            ..FrameDesc::new(camera(), &settings)
        };
        render(renderer, &ctx, &frame, SIZE, SIZE)
    };
    let lit_values = |img: &Image| -> Vec<u8> {
        let mut values = Vec::new();
        for y in 0..SIZE {
            for x in 0..SIZE {
                let l = img.luma(x, y);
                if l > 4.0 {
                    values.push(l.round() as u8);
                }
            }
        }
        values
    };
    let pbr = shade(&mut renderer, StylizedShading::default());
    pbr.save("effects_toon_off");
    let toon = shade(
        &mut renderer,
        StylizedShading {
            toon_bands: 3,
            band_smoothness: 0.02,
            ..StylizedShading::default()
        },
    );
    toon.save("effects_toon_on");
    let (pbr_values, toon_values) = (lit_values(&pbr), lit_values(&toon));
    assert!(toon_values.len() > 1000, "the lit side is visible");
    let (pbr_c, toon_c) = (
        concentration(&pbr_values, 3),
        concentration(&toon_values, 3),
    );
    assert!(toon_c > 0.85, "three flat bands: {toon_c}");
    assert!(pbr_c < 0.4, "smooth PBR falloff: {pbr_c}");
}

#[test]
fn rim_light_brightens_the_silhouette() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 64, 32));
    let settings = flat_settings();
    let draws = [draw(
        sphere,
        MaterialParams {
            stylized: StylizedShading {
                rim_color: Vec3::new(1.0, 0.2, 0.0),
                rim_strength: 2.0,
                rim_power: 2.0,
                ..StylizedShading::default()
            },
            ..gray(0.0, 0.8)
        },
        Mat4::IDENTITY,
        false,
    )];
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, SIZE, SIZE);
    img.save("effects_rim");
    let (cx, cy) = project(&camera(), SIZE, SIZE, Vec3::ZERO);
    assert!(img.pixel(cx, cy)[0] < 10, "{:?}", img.pixel(cx, cy));
    // Near the silhouette (the point of the sphere seen at a grazing angle).
    let edge = img.mean_rgb(cx - 36, cy, 1);
    assert!(edge.x > 150.0 && edge.x > edge.z + 100.0, "{edge}");
}

#[test]
fn outlines_surround_the_silhouette_at_a_fixed_pixel_width() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 64, 32));
    let settings = flat_settings();
    let (cx, cy) = project(&camera(), SIZE, SIZE, Vec3::ZERO);
    // Horizontal pixel radius of the silhouette.
    let radius = {
        let tangent = (1.0f32 / 15.0).sqrt();
        (tangent / 0.4f32.tan() * SIZE as f32 * 0.5) as u32
    };
    let outlined = |renderer: &mut ember_renderer::Renderer, width: f32, transform: Mat4| {
        let draws = [draw(
            sphere,
            MaterialParams {
                stylized: StylizedShading {
                    outline_width: width,
                    outline_color: Vec3::new(0.0, 1.0, 0.0),
                    ..StylizedShading::default()
                },
                ..emissive(Vec3::new(0.5, 0.0, 0.0))
            },
            transform,
            false,
        )];
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(camera(), &settings)
        };
        render(renderer, &ctx, &frame, SIZE, SIZE)
    };
    let plain = outlined(&mut renderer, 0.0, Mat4::IDENTITY);
    let img = outlined(&mut renderer, 5.0, Mat4::IDENTITY);
    img.save("effects_outline");
    let just_outside = img.pixel(cx + radius + 3, cy);
    assert!(
        just_outside[1] > 200 && just_outside[0] < 30,
        "{just_outside:?}"
    );
    assert!(plain.pixel(cx + radius + 3, cy)[1] < 10);
    assert!(img.pixel(cx + radius + 12, cy)[1] < 10, "only a few pixels");
    let centre = img.pixel(cx, cy);
    assert!(centre[0] > 150 && centre[1] < 10, "{centre:?}");
    // Mirrored transforms still outline (the mirrored hull pipeline).
    let mirrored = outlined(
        &mut renderer,
        5.0,
        Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)),
    );
    let p = mirrored.pixel(cx + radius + 3, cy);
    assert!(p[1] > 200 && mirrored.pixel(cx, cy)[0] > 150, "{p:?}");
}

/// Pixels with a luma strictly between 15% and 85% of `peak` along row `y`, `x0..x1`.
fn edge_width(img: &Image, y: u32, x0: u32, x1: u32, peak: f32) -> usize {
    (x0..x1)
        .filter(|x| {
            let l = img.luma(*x, y);
            l > peak * 0.15 && l < peak * 0.85
        })
        .count()
}

#[test]
fn depth_of_field_blurs_out_of_focus_objects_only() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    // A telephoto lens focused at 4 m.
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.2, 0.1, 100.0);
    let near_pos = Vec3::new(-0.15, 0.0, 0.0);
    let far_pos = Vec3::new(1.2, 0.0, -26.0);
    let draws = [
        draw(
            cube,
            emissive(Vec3::ONE),
            Mat4::from_scale_rotation_translation(Vec3::splat(0.2), Quat::IDENTITY, near_pos),
            false,
        ),
        draw(
            cube,
            emissive(Vec3::ONE),
            Mat4::from_scale_rotation_translation(Vec3::splat(1.5), Quat::IDENTITY, far_pos),
            false,
        ),
    ];
    let dof = DepthOfFieldSettings {
        enabled: true,
        focus_distance: 4.0,
        f_stop: 1.4,
        max_blur: 64.0,
        quality: DofQuality::High,
    };
    let mut settings = flat_settings();
    settings.msaa_samples = 1;
    let shot = |renderer: &mut ember_renderer::Renderer,
                settings: &RenderSettings,
                camera_dof: Option<DepthOfFieldSettings>| {
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(
                CameraDesc {
                    depth_of_field: camera_dof,
                    ..camera
                },
                settings,
            )
        };
        render(renderer, &ctx, &frame, SIZE, SIZE)
    };
    let sharp = shot(&mut renderer, &settings, None);
    let blurred = shot(&mut renderer, &settings, Some(dof));
    sharp.save("effects_dof_off");
    blurred.save("effects_dof_on");
    let (nx, ny) = project(&camera, SIZE, SIZE, near_pos);
    let (fx, fy) = project(&camera, SIZE, SIZE, far_pos);
    let peak = sharp.luma(fx, fy);
    assert!(peak > 200.0, "{peak}");
    // The far cube's right edge spreads over many pixels, the focused cube's stays crisp.
    let far_sharp = edge_width(&sharp, fy, fx, (fx + 30).min(SIZE), peak);
    let far_blurred = edge_width(&blurred, fy, fx, (fx + 30).min(SIZE), peak);
    assert!(far_sharp <= 2, "{far_sharp}");
    assert!(far_blurred >= 5, "{far_blurred}");
    let near_blurred = edge_width(&blurred, ny, nx, nx + 15, peak);
    assert!(
        near_blurred <= 2,
        "the focus plane stays sharp: {near_blurred}"
    );
    assert!(blurred.luma(nx, ny) > 200.0);

    // The settings enable it for cameras without their own; a camera can switch it off.
    let mut with_dof = settings.clone();
    with_dof.depth_of_field = dof;
    let from_settings = shot(&mut renderer, &with_dof, None);
    assert!(edge_width(&from_settings, fy, fx, (fx + 30).min(SIZE), peak) >= 5);
    let off = DepthOfFieldSettings {
        enabled: false,
        ..dof
    };
    let overridden = shot(&mut renderer, &with_dof, Some(off));
    assert!(edge_width(&overridden, fy, fx, (fx + 30).min(SIZE), peak) <= 2);

    // Garbage parameters never break the frame.
    let garbage = DepthOfFieldSettings {
        enabled: true,
        focus_distance: f32::NAN,
        f_stop: -1.0,
        max_blur: f32::INFINITY,
        quality: DofQuality::Low,
    };
    let img = shot(&mut renderer, &settings, Some(garbage));
    assert!(img.luma(nx, ny) > 100.0 || img.luma(fx, fy) > 100.0);
}

/// A chrome sphere inside a closed, emissive red room lit by the default sky IBL.
struct Room {
    draws: Vec<DrawItem>,
    settings: RenderSettings,
    camera: CameraDesc,
}

fn red_room(renderer: &mut ember_renderer::Renderer, ctx: &ember_renderer::GpuContext) -> Room {
    let cube = renderer.create_mesh(ctx, &MeshData::cube(20.0));
    let sphere = renderer.create_mesh(ctx, &MeshData::uv_sphere(1.0, 64, 32));
    let mut settings = plain_settings();
    settings.show_skybox = false;
    settings.tonemapper = Tonemapper::None;
    settings.fxaa = false;
    let walls = MaterialParams {
        double_sided: true,
        ..emissive(Vec3::new(0.8, 0.0, 0.0))
    };
    Room {
        draws: vec![
            draw(cube, walls, Mat4::IDENTITY, false),
            draw(
                sphere,
                gray(1.0, 0.05).with_metallic(1.0),
                Mat4::IDENTITY,
                false,
            ),
        ],
        settings,
        camera: camera(),
    }
}

trait WithMetallic {
    fn with_metallic(self, metallic: f32) -> Self;
}

impl WithMetallic for MaterialParams {
    fn with_metallic(self, metallic: f32) -> Self {
        Self { metallic, ..self }
    }
}

#[test]
fn reflection_probes_replace_the_sky_inside_their_volume() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let room = red_room(&mut renderer, &ctx);
    let frame = FrameDesc {
        draws: &room.draws,
        ..FrameDesc::new(room.camera, &room.settings)
    };
    let (cx, cy) = project(&room.camera, SIZE, SIZE, Vec3::ZERO);
    let before = render(&mut renderer, &ctx, &frame, SIZE, SIZE);
    before.save("effects_probe_none");
    let sky = before.mean_rgb(cx, cy, 2);
    assert!(
        sky.z > sky.x,
        "without a probe the chrome reflects the sky: {sky}"
    );

    let probe = renderer
        .capture_reflection_probe(&ctx, &frame, Vec3::ZERO, 64)
        .expect("capture");
    assert_eq!(renderer.reflection_probe_count(), 1);
    // Capturing leaves the regular view untouched.
    let again = render(&mut renderer, &ctx, &frame, SIZE, SIZE);
    assert_eq!(
        again.pixels, before.pixels,
        "capture must not disturb the view"
    );

    let volume = |scale: f32, translation: Vec3| ReflectionProbeDesc {
        probe,
        transform: Mat4::from_scale_rotation_translation(
            Vec3::splat(scale),
            Quat::IDENTITY,
            translation,
        ),
        capture_position: Vec3::ZERO,
        box_projection: true,
        blend_distance: 0.0,
        intensity: 1.0,
        priority: 0,
    };
    let probes = [volume(10.0, Vec3::ZERO)];
    let with_probe = FrameDesc {
        reflection_probes: &probes,
        ..frame
    };
    let img = render(&mut renderer, &ctx, &with_probe, SIZE, SIZE);
    img.save("effects_probe_room");
    let red = img.mean_rgb(cx, cy, 2);
    assert!(
        red.x > 120.0 && red.x > red.z * 3.0,
        "the probe reflects the red room: {red}"
    );

    // A volume elsewhere does not light the sphere; intensity scales the probe.
    let away = [volume(1.0, Vec3::new(0.0, 0.0, -8.0))];
    let img = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            reflection_probes: &away,
            ..frame
        },
        SIZE,
        SIZE,
    );
    let c = img.mean_rgb(cx, cy, 2);
    assert!(c.z > c.x, "outside the volume the sky lights it: {c}");
    let dim = [ReflectionProbeDesc {
        intensity: 0.25,
        ..probes[0]
    }];
    let img = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            reflection_probes: &dim,
            ..frame
        },
        SIZE,
        SIZE,
    );
    assert!(img.mean_rgb(cx, cy, 2).x < red.x - 30.0);

    // Destroyed probes are ignored (the sky comes back), handles are not reused blindly.
    assert!(renderer.destroy_reflection_probe(probe));
    assert!(!renderer.destroy_reflection_probe(probe));
    assert!(!renderer.is_reflection_probe(probe));
    let img = render(&mut renderer, &ctx, &with_probe, SIZE, SIZE);
    assert_eq!(img.pixels, before.pixels);

    // Invalid captures are errors, not panics.
    assert!(
        renderer
            .capture_reflection_probe(&ctx, &frame, Vec3::NAN, 64)
            .is_err()
    );
    // Out-of-range resolutions are clamped.
    let tiny = renderer
        .capture_reflection_probe(&ctx, &frame, Vec3::ZERO, 0)
        .expect("clamped capture");
    assert!(renderer.is_reflection_probe(tiny));
}

#[test]
fn the_probe_budget_sets_how_many_probes_a_frame_shades() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let room = red_room(&mut renderer, &ctx);
    let frame = FrameDesc {
        draws: &room.draws,
        ..FrameDesc::new(room.camera, &room.settings)
    };
    let probe = renderer
        .capture_reflection_probe(&ctx, &frame, Vec3::ZERO, 32)
        .expect("capture");
    // Six slabs stacked along y, each covering a sixth of the sphere's height. Ranked by
    // distance from the eye (on the y = 0 plane): the middle two, then the next two out,
    // then the bottom and top ones (in submission order).
    let slabs: Vec<ReflectionProbeDesc> = (0..6)
        .map(|i| ReflectionProbeDesc {
            probe,
            transform: Mat4::from_scale_rotation_translation(
                Vec3::new(3.0, 1.0 / 6.0, 3.0),
                Quat::IDENTITY,
                Vec3::new(0.0, -1.0 + (2 * i + 1) as f32 / 6.0, 0.0),
            ),
            capture_position: Vec3::ZERO,
            box_projection: false,
            blend_distance: 0.0,
            intensity: 1.0,
            priority: 0,
        })
        .collect();
    let at = |y: f32| {
        project(
            &room.camera,
            SIZE,
            SIZE,
            Vec3::new(0.0, y, (1.0 - y * y).sqrt()),
        )
    };
    let (top, middle, bottom) = (at(0.8), at(-0.05), at(-0.8));
    let reflects_red = |c: Vec3| c.x > 100.0 && c.x > c.z * 3.0;
    let mut memory = Vec::new();
    for (budget, top_red, bottom_red) in [
        (1, false, false),
        (4, false, false),
        (5, false, true),
        (6, true, true),
    ] {
        let settings = RenderSettings {
            max_reflection_probes: budget,
            ..room.settings.clone()
        };
        let img = render(
            &mut renderer,
            &ctx,
            &FrameDesc {
                draws: &room.draws,
                reflection_probes: &slabs,
                ..FrameDesc::new(room.camera, &settings)
            },
            SIZE,
            SIZE,
        );
        img.save(&format!("effects_probe_budget_{budget}"));
        let rgb = |(x, y): (u32, u32)| img.mean_rgb(x, y, 1);
        assert!(
            reflects_red(rgb(middle)),
            "budget {budget}: {}",
            rgb(middle)
        );
        assert_eq!(
            reflects_red(rgb(top)),
            top_red,
            "budget {budget}: {}",
            rgb(top)
        );
        assert_eq!(
            reflects_red(rgb(bottom)),
            bottom_red,
            "budget {budget}: {}",
            rgb(bottom)
        );
        memory.push(renderer.reflection_probe_memory());
    }
    // The atlas holds one slot per probe the budget allows (at least two cubes' worth:
    // see `ProbeAtlas::create`).
    assert!(memory.windows(2).all(|m| m[0] < m[1]), "{memory:?}");
}

#[test]
fn probe_refreshes_render_a_few_faces_at_a_time() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut room = red_room(&mut renderer, &ctx);
    let probe = {
        let frame = FrameDesc {
            draws: &room.draws,
            ..FrameDesc::new(room.camera, &room.settings)
        };
        renderer
            .capture_reflection_probe(&ctx, &frame, Vec3::ZERO, 32)
            .expect("capture")
    };
    let probes = [ReflectionProbeDesc {
        probe,
        transform: Mat4::from_scale(Vec3::splat(10.0)),
        capture_position: Vec3::ZERO,
        box_projection: true,
        blend_distance: 0.0,
        intensity: 1.0,
        priority: 0,
    }];
    let (cx, cy) = project(&room.camera, SIZE, SIZE, Vec3::ZERO);
    // The walls turn green; the probe still shows the red room until a refresh completes.
    room.draws[0].material = MaterialParams {
        double_sided: true,
        ..emissive(Vec3::new(0.0, 0.8, 0.0))
    };
    let frame = FrameDesc {
        draws: &room.draws,
        reflection_probes: &probes,
        ..FrameDesc::new(room.camera, &room.settings)
    };
    let shown = |renderer: &mut ember_renderer::Renderer| {
        render(renderer, &ctx, &frame, SIZE, SIZE).mean_rgb(cx, cy, 2)
    };
    let mut steps = Vec::new();
    for _ in 0..3 {
        let step = renderer
            .refresh_reflection_probe(&ctx, probe, &frame, Vec3::ZERO, 32, 2)
            .expect("refresh");
        steps.push((step, shown(&mut renderer)));
    }
    for (i, (step, c)) in steps.iter().enumerate() {
        assert_eq!(step.faces, 2);
        if i < 2 {
            assert!(!step.completed);
            assert!(c.x > c.y * 2.0, "step {i}: still the old capture: {c}");
        } else {
            assert!(step.completed, "the third call renders faces 5 and 6");
            assert!(c.y > c.x * 2.0, "the refreshed capture is green: {c}");
        }
    }
    assert_eq!(renderer.probe_faces_rendered(), 6);
    // Asking for more faces than a cycle has left renders only those; a new position
    // restarts the cycle.
    let step = renderer
        .refresh_reflection_probe(&ctx, probe, &frame, Vec3::ZERO, 32, 4)
        .unwrap();
    assert_eq!((step.faces, step.completed), (4, false));
    let step = renderer
        .refresh_reflection_probe(&ctx, probe, &frame, Vec3::ZERO, 32, 6)
        .unwrap();
    assert_eq!((step.faces, step.completed), (2, true));
    renderer
        .refresh_reflection_probe(&ctx, probe, &frame, Vec3::ZERO, 32, 3)
        .unwrap();
    let step = renderer
        .refresh_reflection_probe(&ctx, probe, &frame, Vec3::X, 32, 6)
        .unwrap();
    assert_eq!(
        (step.faces, step.completed),
        (6, true),
        "moved: a whole new cycle"
    );
    // Garbage is refused.
    assert!(
        renderer
            .refresh_reflection_probe(&ctx, probe, &frame, Vec3::NAN, 32, 1)
            .is_err()
    );
    assert!(renderer.destroy_reflection_probe(probe));
    assert!(
        renderer
            .refresh_reflection_probe(&ctx, probe, &frame, Vec3::ZERO, 32, 1)
            .is_err(),
        "a destroyed probe"
    );
}

/// Probe captures prepare draws into storage of their own: a probe refreshed over several
/// frames prepares only the draws that changed (like the main view), the main view keeps
/// its prepared draws across the captures, and the result is what a renderer capturing
/// from scratch shows.
#[test]
fn captures_keep_their_own_prepared_draws() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut reference = ember_renderer::Renderer::new(&ctx, FORMAT).expect("renderer creation");
    let mut room = red_room(&mut renderer, &ctx);
    red_room(&mut reference, &ctx);
    let block = renderer.create_mesh(&ctx, &MeshData::cube(1.5));
    reference.create_mesh(&ctx, &MeshData::cube(1.5));
    for i in 0..4 {
        let at = Vec3::new(i as f32 * 3.0 - 4.5, -3.0, -6.0);
        room.draws.push(draw(
            block,
            emissive(Vec3::new(0.1, 0.1, 0.9)),
            Mat4::from_translation(at),
            false,
        ));
    }
    let n = room.draws.len() as u64;
    let changes = |revision, base, kept, changed| DrawChanges {
        revision,
        base,
        kept,
        changed,
    };
    let (camera, settings) = (room.camera, room.settings.clone());
    let frame = |draws, draw_changes, probes| FrameDesc {
        draws,
        draw_changes,
        reflection_probes: probes,
        ..FrameDesc::new(camera, &settings)
    };
    let probe = renderer
        .capture_reflection_probe(
            &ctx,
            &frame(&room.draws, Some(changes(1, None, 0, &[])), &[]),
            Vec3::ZERO,
            32,
        )
        .expect("capture");
    let probes = [ReflectionProbeDesc {
        probe,
        transform: Mat4::from_scale(Vec3::splat(10.0)),
        capture_position: Vec3::ZERO,
        box_projection: true,
        blend_distance: 0.0,
        intensity: 1.0,
        priority: 0,
    }];
    assert_eq!(
        renderer.draws_prepared(),
        n,
        "the capture's six faces share them"
    );
    let kept = n as u32;
    render(
        &mut renderer,
        &ctx,
        &frame(&room.draws, Some(changes(1, None, 0, &[])), &probes),
        SIZE,
        SIZE,
    );
    assert_eq!(renderer.draws_prepared(), 2 * n);

    // One block moves: refreshing faces prepares it alone, and so does the main view.
    let mut moved_draws = room.draws.clone();
    moved_draws[3].transform = Mat4::from_translation(Vec3::new(0.0, 3.0, -6.0));
    let moved = frame(&moved_draws, Some(changes(2, Some(1), kept, &[3])), &probes);
    renderer
        .refresh_reflection_probe(&ctx, probe, &moved, Vec3::ZERO, 32, 2)
        .unwrap();
    assert_eq!(renderer.draws_prepared(), 2 * n + 1);
    render(&mut renderer, &ctx, &moved, SIZE, SIZE);
    assert_eq!(
        renderer.draws_prepared(),
        2 * n + 2,
        "the main view kept its draws across the capture"
    );
    renderer
        .refresh_reflection_probe(&ctx, probe, &moved, Vec3::ZERO, 32, 2)
        .unwrap();
    let idle = frame(&moved_draws, Some(changes(3, Some(2), kept, &[])), &probes);
    let step = renderer
        .refresh_reflection_probe(&ctx, probe, &idle, Vec3::ZERO, 32, 2)
        .unwrap();
    assert!(step.completed);
    assert_eq!(renderer.draws_prepared(), 2 * n + 2, "nothing else changed");
    let image = render(&mut renderer, &ctx, &idle, SIZE, SIZE);

    // A renderer that captures the final scene from scratch shows the same.
    let fresh_probe = reference
        .capture_reflection_probe(&ctx, &frame(&moved_draws, None, &[]), Vec3::ZERO, 32)
        .unwrap();
    let fresh_probes = [ReflectionProbeDesc {
        probe: fresh_probe,
        ..probes[0]
    }];
    let expected = render(
        &mut reference,
        &ctx,
        &frame(&moved_draws, None, &fresh_probes),
        SIZE,
        SIZE,
    );
    let difference = image
        .pixels
        .iter()
        .zip(&expected.pixels)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0);
    assert!(
        difference <= 2,
        "differs from a fresh capture by {difference}"
    );
}

/// Probes refreshed together from one frame prepare it once: the volatile (skinned) draw
/// is prepared for the first face only, where separate refreshes prepare it per call, and
/// the probes come out the same either way.
#[test]
fn probes_refreshed_together_share_the_frame() {
    let Some((ctx, mut together)) = setup() else {
        return;
    };
    let mut apart = ember_renderer::Renderer::new(&ctx, FORMAT).expect("renderer creation");
    let mut room = red_room(&mut together, &ctx);
    red_room(&mut apart, &ctx);
    let arm = together.create_mesh(&ctx, &ember_renderer::samples::arm_mesh());
    apart.create_mesh(&ctx, &ember_renderer::samples::arm_mesh());
    room.draws.push(DrawItem {
        deform: Some(Deform {
            joint_offset: 0,
            joint_count: 3,
            ..Deform::default()
        }),
        ..draw(
            arm,
            emissive(Vec3::new(0.1, 0.9, 0.1)),
            Mat4::from_translation(Vec3::new(2.0, -3.0, -3.0)),
            true,
        )
    });
    let palette = [ember_renderer::JointMatrix::IDENTITY; 3];
    let n = room.draws.len() as u64;
    let (camera, settings) = (room.camera, room.settings.clone());
    let frame = |revision, base| FrameDesc {
        draws: &room.draws,
        joint_matrices: &palette,
        draw_changes: Some(DrawChanges {
            revision,
            base,
            kept: if base.is_some() { n as u32 } else { 0 },
            changed: &[],
        }),
        ..FrameDesc::new(camera, &settings)
    };
    let positions = [Vec3::new(-2.0, 0.0, 0.0), Vec3::new(2.0, 1.0, 0.0)];
    let mut probes = Vec::new();
    for renderer in [&mut together, &mut apart] {
        probes.push(positions.map(|p| {
            renderer
                .capture_reflection_probe(&ctx, &frame(1, None), p, 32)
                .unwrap()
        }));
    }
    let start = (together.draws_prepared(), apart.draws_prepared());
    for (revision, base) in [(2, Some(1)), (3, Some(2))] {
        let requests: Vec<ProbeRefreshRequest> = (0..2)
            .map(|i| ProbeRefreshRequest {
                probe: probes[0][i],
                position: positions[i],
                resolution: 32,
                faces: 3,
            })
            .collect();
        let steps = together.refresh_reflection_probes(&ctx, &frame(revision, base), &requests);
        assert!(steps.iter().all(|s| s.as_ref().is_ok_and(|s| s.faces == 3)));
        for i in 0..2 {
            let step = apart
                .refresh_reflection_probe(
                    &ctx,
                    probes[1][i],
                    &frame(revision, base),
                    positions[i],
                    32,
                    3,
                )
                .unwrap();
            assert_eq!(step.faces, 3);
        }
    }
    // Two frames: the skinned draw is prepared once per frame for all twelve faces when
    // refreshed together, once per call apart.
    assert_eq!(together.draws_prepared() - start.0, 2, "once per frame");
    assert_eq!(apart.draws_prepared() - start.1, 4, "once per call");
    // The last call of each completed both probes: the main view shows the same.
    let descs = |handles: &[ember_renderer::ProbeHandle; 2]| {
        [0, 1].map(|i| ReflectionProbeDesc {
            probe: handles[i],
            transform: Mat4::from_translation(positions[i]) * Mat4::from_scale(Vec3::splat(3.0)),
            capture_position: positions[i],
            box_projection: false,
            blend_distance: 0.0,
            intensity: 1.0,
            priority: i as i32,
        })
    };
    let (a, b) = (descs(&probes[0]), descs(&probes[1]));
    let shown = |renderer: &mut ember_renderer::Renderer, descs: &[ReflectionProbeDesc]| {
        render(
            renderer,
            &ctx,
            &FrameDesc {
                reflection_probes: descs,
                ..frame(4, Some(3))
            },
            SIZE,
            SIZE,
        )
    };
    let (x, y) = (shown(&mut together, &a), shown(&mut apart, &b));
    let difference = x
        .pixels
        .iter()
        .zip(&y.pixels)
        .map(|(p, q)| p.abs_diff(*q))
        .max()
        .unwrap_or(0);
    assert!(difference <= 2, "together and apart differ by {difference}");
    // A request for a probe that does not exist fails alone.
    assert!(together.destroy_reflection_probe(probes[0][1]));
    let steps = together.refresh_reflection_probes(
        &ctx,
        &frame(5, Some(4)),
        &[
            ProbeRefreshRequest {
                probe: probes[0][1],
                position: positions[1],
                resolution: 32,
                faces: 1,
            },
            ProbeRefreshRequest {
                probe: probes[0][0],
                position: positions[0],
                resolution: 32,
                faces: 1,
            },
        ],
    );
    assert!(steps[0].is_err());
    assert_eq!(steps[1].as_ref().ok().map(|s| s.faces), Some(1));
    assert_eq!(
        together.reflection_probe_faces_done(probes[0][0], positions[0], 32),
        1
    );
    assert_eq!(
        together.reflection_probe_faces_done(probes[0][0], positions[1], 32),
        0,
        "another position starts a new cycle"
    );
}

#[test]
fn box_projection_corrects_reflection_parallax() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // A dark 10 m room whose +Z wall is blue for x < 2 and green for x > 2.
    let room = renderer.create_mesh(&ctx, &MeshData::cube(10.4));
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 48, 24));
    let blue_wall = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::new(7.0, 10.0), 0));
    let green_wall = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::new(3.0, 10.0), 0));
    // The plane faces +Y; turned to face -Z, into the room.
    let wall = |x: f32| {
        Mat4::from_translation(Vec3::new(x, 0.0, 4.9))
            * Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2)
    };
    let two_sided = |m: MaterialParams| MaterialParams {
        double_sided: true,
        ..m
    };
    let draws = [
        draw(room, two_sided(gray(0.0, 1.0)), Mat4::IDENTITY, false),
        draw(
            blue_wall,
            two_sided(emissive(Vec3::new(0.0, 0.0, 1.0))),
            wall(-1.5),
            false,
        ),
        draw(
            green_wall,
            two_sided(emissive(Vec3::new(0.0, 1.0, 0.0))),
            wall(3.5),
            false,
        ),
        draw(
            sphere,
            gray(1.0, 0.05).with_metallic(1.0),
            Mat4::from_translation(Vec3::new(4.0, 0.0, 0.0)),
            false,
        ),
    ];
    let mut settings = plain_settings();
    settings.show_skybox = false;
    settings.ibl_intensity = 0.0;
    settings.tonemapper = Tonemapper::None;
    settings.fxaa = false;
    let camera = CameraDesc::look_at(
        Vec3::new(4.0, 0.0, 3.0),
        Vec3::new(4.0, 0.0, 0.0),
        0.6,
        0.1,
        100.0,
    );
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let probe = renderer
        .capture_reflection_probe(&ctx, &frame, Vec3::ZERO, 128)
        .expect("capture");
    let probes = |box_projection: bool| {
        [ReflectionProbeDesc {
            probe,
            transform: Mat4::from_scale(Vec3::splat(5.0)),
            capture_position: Vec3::ZERO,
            box_projection,
            blend_distance: 0.0,
            intensity: 1.0,
            priority: 0,
        }]
    };
    let (cx, cy) = project(&camera, SIZE, SIZE, Vec3::new(4.0, 0.0, 0.0));
    // The sphere's centre reflects straight back (+Z), hitting the wall at x = 4: green.
    let projected = probes(true);
    let img = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            reflection_probes: &projected,
            ..frame
        },
        SIZE,
        SIZE,
    );
    img.save("effects_probe_box_projection");
    let c = img.mean_rgb(cx, cy, 1);
    assert!(c.y > 80.0 && c.y > c.z * 2.0, "box projected: {c}");
    // Without box projection the cubemap is read as if infinitely far away: the +Z
    // direction from the capture point sees the blue part of the wall.
    let infinite = probes(false);
    let img = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            reflection_probes: &infinite,
            ..frame
        },
        SIZE,
        SIZE,
    );
    img.save("effects_probe_infinite");
    let c = img.mean_rgb(cx, cy, 1);
    assert!(c.z > 80.0 && c.z > c.y * 2.0, "infinite: {c}");
}

#[test]
fn probe_blend_distance_fades_at_the_volume_edge() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let room = red_room(&mut renderer, &ctx);
    let frame = FrameDesc {
        draws: &room.draws,
        ..FrameDesc::new(room.camera, &room.settings)
    };
    let probe = renderer
        .capture_reflection_probe(&ctx, &frame, Vec3::ZERO, 32)
        .expect("capture");
    let (cx, cy) = project(&room.camera, SIZE, SIZE, Vec3::ZERO);
    let red_at = |renderer: &mut ember_renderer::Renderer, blend: f32| {
        // The sphere's front point (z = 1) is 1 m inside the volume's +Z face.
        let probes = [ReflectionProbeDesc {
            probe,
            transform: Mat4::from_scale(Vec3::splat(2.0)),
            capture_position: Vec3::ZERO,
            box_projection: false,
            blend_distance: blend,
            intensity: 1.0,
            priority: 0,
        }];
        let img = render(
            renderer,
            &ctx,
            &FrameDesc {
                reflection_probes: &probes,
                ..frame
            },
            SIZE,
            SIZE,
        );
        img.mean_rgb(cx, cy, 1)
    };
    let hard = red_at(&mut renderer, 0.0);
    let soft = red_at(&mut renderer, 4.0);
    // A quarter of the probe at the sphere's front, the sky (bright, bluish) fills the rest.
    assert!(hard.x > soft.x + 10.0, "{hard} vs {soft}");
    assert!(soft.z > hard.z + 100.0, "{hard} vs {soft}");
}

#[test]
fn soft_particles_fade_near_geometry() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(10.0), 0));
    let settings = flat_settings();
    // A black wall 0.2 m behind the particle.
    let draws = [draw(
        wall,
        gray(0.0, 1.0),
        Mat4::from_translation(Vec3::new(0.0, 0.0, -0.2))
            * Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2),
        false,
    )];
    let particles = [ParticleInstance {
        position: Vec3::ZERO,
        size: 2.0,
        color: Vec4::ONE,
        rotation: 0.0,
        frame: 0,
    }];
    let (cx, cy) = project(&camera(), SIZE, SIZE, Vec3::ZERO);
    let brightness = |renderer: &mut ember_renderer::Renderer, soft_distance: f32, samples| {
        let batches = [ParticleBatch {
            count: 1,
            soft_distance,
            ..ParticleBatch::default()
        }];
        let mut settings = settings.clone();
        settings.msaa_samples = samples;
        let frame = FrameDesc {
            draws: &draws,
            particle_batches: &batches,
            particles: &particles,
            ..FrameDesc::new(camera(), &settings)
        };
        let img = render(renderer, &ctx, &frame, SIZE, SIZE);
        img.save(&format!("effects_soft_{soft_distance}_{samples}"));
        img.luma(cx, cy)
    };
    for samples in [1, 4] {
        let hard = brightness(&mut renderer, 0.0, samples);
        let short = brightness(&mut renderer, 0.05, samples);
        let soft = brightness(&mut renderer, 1.0, samples);
        assert!(hard > 240.0, "{hard}");
        assert!(
            (short - hard).abs() < 3.0,
            "beyond the fade distance: {short}"
        );
        // 0.2 of a 1 m fade: smoothstep(0.2) ≈ 0.1 linear → ~90 in sRGB.
        assert!(soft < 130.0 && soft > 40.0, "faded near the wall: {soft}");
    }
}

#[test]
fn lit_particles_take_the_scene_light() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = flat_settings();
    settings.clear_color = Vec3::new(0.0, 0.0, 1.0);
    let particles = [ParticleInstance {
        position: Vec3::ZERO,
        size: 2.0,
        color: Vec4::ONE,
        rotation: 0.0,
        frame: 0,
    }];
    let (cx, cy) = project(&camera(), SIZE, SIZE, Vec3::ZERO);
    let shot = |renderer: &mut ember_renderer::Renderer, lit: f32, light: Option<f32>| {
        let batches = [ParticleBatch {
            count: 1,
            lit,
            blend: ParticleBlendMode::Alpha,
            ..ParticleBatch::default()
        }];
        let frame = FrameDesc {
            particle_batches: &batches,
            particles: &particles,
            // Travelling towards -Z: lights the camera-facing side.
            sun: light.map(|i| sun(Vec3::NEG_Z, i)),
            ..FrameDesc::new(camera(), &settings)
        };
        render(renderer, &ctx, &frame, SIZE, SIZE).pixel(cx, cy)
    };
    let unlit = shot(&mut renderer, 0.0, None);
    assert!(
        unlit[0] > 245 && unlit[2] > 245,
        "emissive white: {unlit:?}"
    );
    let dark = shot(&mut renderer, 1.0, None);
    assert!(
        dark[0] < 10 && dark[2] < 30,
        "no light reaches it: {dark:?}"
    );
    let half = shot(&mut renderer, 0.5, None);
    assert!(half[0] > 150 && half[0] < 220, "half lit: {half:?}");
    // A sun of intensity π: wrapped diffuse 1 at the centre → white again.
    let sunlit = shot(&mut renderer, 1.0, Some(std::f32::consts::PI));
    assert!(sunlit[0] > 235, "{sunlit:?}");
    // Point lights reach it too.
    let point = [ember_renderer::PointLightDesc {
        position: Vec3::new(0.0, 0.0, 1.0),
        color: Vec3::ONE,
        intensity: 20.0,
        range: 5.0,
        cast_shadows: false,
        ..Default::default()
    }];
    let batches = [ParticleBatch {
        count: 1,
        lit: 1.0,
        blend: ParticleBlendMode::Alpha,
        ..ParticleBatch::default()
    }];
    let frame = FrameDesc {
        particle_batches: &batches,
        particles: &particles,
        point_lights: &point,
        ..FrameDesc::new(camera(), &settings)
    };
    let p = render(&mut renderer, &ctx, &frame, SIZE, SIZE).pixel(cx, cy);
    assert!(p[0] > 100, "{p:?}");

    // A shadow-casting point light beside the puff, a cube between them: the cube's
    // atlas shadow darkens the puff (beside it on screen, so it does not cover it).
    let mut shadowed = settings.clone();
    shadowed.shadows.enabled = true;
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(0.5));
    let side = |renderer: &mut ember_renderer::Renderer, blocked: bool| {
        let point = [ember_renderer::PointLightDesc {
            position: Vec3::new(2.5, 0.0, 0.0),
            color: Vec3::ONE,
            intensity: 40.0,
            range: 8.0,
            cast_shadows: true,
            ..Default::default()
        }];
        let at = if blocked {
            Vec3::X * 1.4
        } else {
            Vec3::new(1.4, 3.0, 0.0)
        };
        let draws = [draw(
            cube,
            MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0),
            Mat4::from_translation(at),
            true,
        )];
        let frame = FrameDesc {
            draws: &draws,
            particle_batches: &batches,
            particles: &particles,
            point_lights: &point,
            ..FrameDesc::new(camera(), &shadowed)
        };
        let img = render(renderer, &ctx, &frame, SIZE, SIZE);
        img.save(if blocked {
            "particle_lit_shadowed"
        } else {
            "particle_lit_open"
        });
        img.pixel(cx, cy)
    };
    let open = side(&mut renderer, false);
    let blocked = side(&mut renderer, true);
    assert!(open[0] > 80, "the side light reaches it: {open:?}");
    assert!(
        (blocked[0] as f32) < open[0] as f32 * 0.4,
        "the cube shadows it: {blocked:?} vs {open:?}"
    );
    renderer.destroy_mesh(cube);
}

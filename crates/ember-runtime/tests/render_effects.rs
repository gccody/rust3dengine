//! GPU tests of the stylised and lens features from scene data to pixels through the
//! `SceneRenderer`: stylised materials, camera depth of field, reflection probe entities
//! (captured at load, recaptured on move, on bake and when another lighting scenario
//! takes over, dropped with their entity, one
//! capture per live frame, everything due in screenshots, time-sliced refreshes of
//! on-change and realtime probes within the face budget) and
//! post-process volumes. Skips without a GPU adapter.

use std::sync::OnceLock;

use ember_runtime::core::assets::FsAssetSource;
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::render_features::{
    DepthOfField, GradingOverrides, GradingPreset, PostProcessVolume, ProbeUpdate, ReflectionProbe,
    StylizedShading,
};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{Camera, EntityId, Material, MeshRenderer, Primitive, Transform, World};
use ember_runtime::render::{SceneRenderer, camera_desc, graded_camera};
use ember_runtime::renderer::{CameraDesc, GpuContext, wgpu};

const SIZE: u32 = 64;

fn gpu() -> Option<GpuContext> {
    static CTX: OnceLock<Option<GpuContext>> = OnceLock::new();
    CTX.get_or_init(|| match GpuContext::new_headless() {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            None
        }
    })
    .clone()
}

fn settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.fxaa = false;
    env.tonemapping = ember_runtime::core::scene::Tonemapping::None;
    s
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.6, 0.1, 100.0)
}

fn spawn_mesh(
    world: &mut World,
    primitive: Primitive,
    material: Material,
    t: Transform,
) -> EntityId {
    let id = world.spawn_named("Mesh");
    world
        .insert(id, MeshRenderer::primitive(primitive, material))
        .unwrap();
    world.insert(id, t).unwrap();
    id
}

fn scaled(s: f32) -> Transform {
    Transform {
        scale: Vec3::splat(s),
        ..Transform::default()
    }
}

fn shoot(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    settings: &SceneSettings,
    camera: CameraDesc,
) -> Vec<u8> {
    let assets = FsAssetSource::new(std::env::temp_dir());
    renderer
        .render_to_rgba(ctx, world, settings, &assets, camera, &[], &[], SIZE, SIZE)
        .unwrap()
}

fn pixel(px: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * SIZE + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

/// A chrome sphere inside a closed, emissive red box, lit by the default sky.
fn red_room() -> World {
    let mut world = World::new();
    let walls = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::new(0.8, 0.0, 0.0),
        double_sided: true,
        ..Material::default()
    };
    spawn_mesh(&mut world, Primitive::Cube, walls, scaled(20.0));
    let chrome = Material {
        metallic: 1.0,
        roughness: 0.05,
        ..Material::default()
    };
    spawn_mesh(&mut world, Primitive::Sphere, chrome, scaled(2.0));
    world.update_global_transforms();
    world
}

#[test]
fn probe_entities_capture_at_load_and_follow_their_entity() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let settings = settings();
    let mut world = red_room();
    let centre = SIZE / 2;
    let sky = pixel(
        &shoot(&mut renderer, &ctx, &world, &settings, camera()),
        centre,
        centre,
    );
    assert!(sky[2] > sky[0], "no probe: the sky is reflected {sky:?}");
    assert_eq!(renderer.reflection_probe_count(), 0);

    let probe = world.spawn_named("Probe");
    world
        .insert(
            probe,
            ReflectionProbe {
                size: Vec3::splat(19.0),
                resolution: 32,
                ..ReflectionProbe::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let red = pixel(
        &shoot(&mut renderer, &ctx, &world, &settings, camera()),
        centre,
        centre,
    );
    assert_eq!(
        renderer.reflection_probe_count(),
        1,
        "captured on first sight"
    );
    assert!(red[0] > 120 && red[0] > red[2] * 3, "{red:?}");
    assert!(renderer.take_errors().is_empty());

    // A bake recaptures (still one capture), an inactive probe is dropped.
    renderer.bake_reflection_probes();
    shoot(&mut renderer, &ctx, &world, &settings, camera());
    assert_eq!(renderer.reflection_probe_count(), 1);

    // A static probe keeps its capture when the room changes, until another lighting
    // scenario takes over.
    paint_walls(&world, Vec3::new(0.0, 0.0, 0.8));
    let kept = pixel(
        &shoot(&mut renderer, &ctx, &world, &settings, camera()),
        centre,
        centre,
    );
    assert!(
        kept[0] > kept[2] * 3,
        "static: still the red capture {kept:?}"
    );
    let mut night = settings.clone();
    night
        .lighting_scenarios
        .add("Night", &world, &settings.environment)
        .unwrap();
    let blue = pixel(
        &shoot(&mut renderer, &ctx, &world, &night, camera()),
        centre,
        centre,
    );
    assert!(
        blue[2] > blue[0] * 3,
        "recaptured for the scenario {blue:?}"
    );
    paint_walls(&world, Vec3::new(0.8, 0.0, 0.0));
    shoot(&mut renderer, &ctx, &world, &settings, camera());
    world.set_active(probe, false).unwrap();
    let back = pixel(
        &shoot(&mut renderer, &ctx, &world, &settings, camera()),
        centre,
        centre,
    );
    assert_eq!(renderer.reflection_probe_count(), 0);
    assert_eq!(back, sky);
}

/// One live (windowed) frame: `SceneRenderer::render` into a throwaway target.
fn live_frame(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    settings: &SceneSettings,
) {
    let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("live frame"),
        size: wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let assets = FsAssetSource::new(std::env::temp_dir());
    renderer.render(
        ctx,
        world,
        settings,
        &assets,
        camera(),
        &[],
        &[],
        &[],
        &view,
        SIZE,
        SIZE,
    );
}

/// Before the review fixes a live frame captured up to 8 probes (each one a blocking
/// read-back) and screenshots were throttled like live frames, so a screenshot right
/// after moving a probe showed its old capture.
#[test]
fn live_frames_spread_captures_and_screenshots_capture_everything_due() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let settings = settings();
    let mut world = red_room();
    let count = 3;
    let probes: Vec<EntityId> = (0..count)
        .map(|i| {
            let probe = world.spawn_named("Probe");
            world
                .insert(
                    probe,
                    Transform::from_translation(Vec3::new(i as f32 * 0.5 - 3.0, 0.0, -2.0)),
                )
                .unwrap();
            world
                .insert(
                    probe,
                    ReflectionProbe {
                        size: Vec3::splat(2.0),
                        resolution: 32,
                        ..ReflectionProbe::default()
                    },
                )
                .unwrap();
            probe
        })
        .collect();
    world.update_global_transforms();
    // Live frames: one capture each.
    let budget = ember_runtime::render_effects::MAX_CAPTURES_PER_FRAME;
    assert_eq!(budget, 1);
    for frame in 1..=count {
        live_frame(&mut renderer, &ctx, &world, &settings);
        assert_eq!(renderer.reflection_probe_count(), frame * budget);
    }
    // A bake also proceeds one probe per live frame, then stops.
    renderer.bake_reflection_probes();
    for _ in 0..count - 1 {
        live_frame(&mut renderer, &ctx, &world, &settings);
        assert!(renderer.reflection_probe_bake_pending());
    }
    live_frame(&mut renderer, &ctx, &world, &settings);
    assert!(!renderer.reflection_probe_bake_pending());
    // A screenshot finishes a whole bake at once.
    renderer.bake_reflection_probes();
    let captured_after = std::time::Instant::now();
    shoot(&mut renderer, &ctx, &world, &settings, camera());
    assert!(!renderer.reflection_probe_bake_pending());
    assert_eq!(renderer.reflection_probe_count(), count);

    // Move a probe right after its capture: a live frame waits (throttled), a screenshot
    // recaptures it at once.
    let moved = probes[0];
    let before = renderer.reflection_probe_capture_position(moved).unwrap();
    let target = Vec3::new(1.0, 0.5, -1.0);
    world
        .insert(moved, Transform::from_translation(target))
        .unwrap();
    world.update_global_transforms();
    live_frame(&mut renderer, &ctx, &world, &settings);
    // The throttle runs on the wall clock. On a slow adapter (CI's software Vulkan) the
    // screenshot and this frame can outlast the interval, and the recapture is then due;
    // `render_effects`' unit tests check the throttle itself with injected times.
    let elapsed = captured_after.elapsed();
    if elapsed < ember_runtime::render_effects::RECAPTURE_INTERVAL {
        assert_eq!(
            renderer.reflection_probe_capture_position(moved),
            Some(before),
            "live frames throttle a moving probe"
        );
    } else {
        eprintln!("throttle check skipped: the frames took {elapsed:?}");
    }
    shoot(&mut renderer, &ctx, &world, &settings, camera());
    assert_eq!(
        renderer.reflection_probe_capture_position(moved),
        Some(target),
        "screenshots never show a stale probe"
    );
    assert!(renderer.take_errors().is_empty());
}

/// Recolours the walls of [`red_room`] (its first entity).
fn paint_walls(world: &World, color: Vec3) {
    let walls = world.entities()[0];
    world
        .get_mut::<MeshRenderer>(walls)
        .expect("walls")
        .material
        .emissive = color;
}

#[test]
fn dynamic_probes_refresh_in_time_slices_within_the_face_budget() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let settings = settings();
    let mut world = red_room();
    let probe = world.spawn_named("Probe");
    let component = ReflectionProbe {
        size: Vec3::splat(19.0),
        resolution: 32,
        update: ProbeUpdate::OnChange,
        faces_per_frame: 2,
        ..ReflectionProbe::default()
    };
    world.insert(probe, component).unwrap();
    world.update_global_transforms();
    let faces = |r: &SceneRenderer| r.renderer.probe_faces_rendered();
    let centre = SIZE / 2;
    // The first live frame captures the probe whole; while nothing changes, nothing is
    // refreshed.
    for _ in 0..3 {
        live_frame(&mut renderer, &ctx, &world, &settings);
    }
    assert_eq!(renderer.reflection_probe_count(), 1);
    assert_eq!(faces(&renderer), 0, "nothing changed");
    // A mesh outside the box changes: not this probe's business.
    let far = spawn_mesh(
        &mut world,
        Primitive::Cube,
        Material::default(),
        Transform::from_translation(Vec3::new(60.0, 0.0, 0.0)),
    );
    world.update_global_transforms();
    live_frame(&mut renderer, &ctx, &world, &settings);
    assert_eq!(faces(&renderer), 0, "a change outside the box");
    // The walls inside it turn green: two faces per live frame until the refresh is done.
    paint_walls(&world, Vec3::new(0.0, 0.8, 0.0));
    for frame in 1..=3 {
        live_frame(&mut renderer, &ctx, &world, &settings);
        assert_eq!(faces(&renderer), 2 * frame);
    }
    live_frame(&mut renderer, &ctx, &world, &settings);
    assert_eq!(faces(&renderer), 6, "done until the next change");
    let green = pixel(
        &shoot(&mut renderer, &ctx, &world, &settings, camera()),
        centre,
        centre,
    );
    assert!(green[1] > 120 && green[1] > green[0] * 3, "{green:?}");
    // Despawning anything counts as a change (where it was is unknown).
    world.despawn(far).unwrap();
    live_frame(&mut renderer, &ctx, &world, &settings);
    assert_eq!(faces(&renderer), 8);

    // Static probes ignore changes, screenshots included.
    world
        .insert(
            probe,
            ReflectionProbe {
                update: ProbeUpdate::Static,
                ..component
            },
        )
        .unwrap();
    paint_walls(&world, Vec3::new(0.8, 0.0, 0.0));
    let before = faces(&renderer);
    let stale = pixel(
        &shoot(&mut renderer, &ctx, &world, &settings, camera()),
        centre,
        centre,
    );
    assert_eq!(faces(&renderer), before);
    assert!(
        stale[1] > stale[0] * 3,
        "still the green capture: {stale:?}"
    );

    // Two realtime probes asking for six faces each share the budget of six per live
    // frame; a screenshot refreshes both whole.
    let second = world.spawn_named("Probe 2");
    for p in [probe, second] {
        world
            .insert(
                p,
                ReflectionProbe {
                    update: ProbeUpdate::Realtime,
                    faces_per_frame: 6,
                    ..component
                },
            )
            .unwrap();
    }
    world.update_global_transforms();
    live_frame(&mut renderer, &ctx, &world, &settings);
    assert_eq!(
        renderer.reflection_probe_count(),
        2,
        "the new probe is captured whole"
    );
    let budget = ember_runtime::render_effects::PROBE_FACE_BUDGET;
    assert_eq!(
        settings.environment.reflection_probes.face_budget, budget,
        "the scene's default budget"
    );
    for _ in 0..4 {
        let before = faces(&renderer);
        live_frame(&mut renderer, &ctx, &world, &settings);
        assert_eq!(faces(&renderer) - before, u64::from(budget));
    }
    // The scene sets the budget: more faces per frame, or none (paused).
    for budget in [9, 0] {
        let mut budgeted = settings.clone();
        budgeted.environment.reflection_probes.face_budget = budget;
        for _ in 0..2 {
            let before = faces(&renderer);
            live_frame(&mut renderer, &ctx, &world, &budgeted);
            assert_eq!(faces(&renderer) - before, u64::from(budget));
        }
    }
    let red = pixel(
        &shoot(&mut renderer, &ctx, &world, &settings, camera()),
        centre,
        centre,
    );
    assert!(
        red[0] > 120 && red[0] > red[1] * 3,
        "refreshed for the screenshot: {red:?}"
    );
    assert!(renderer.take_errors().is_empty());
}

#[test]
fn stylized_materials_and_camera_dof_reach_the_renderer() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let mut settings = settings();
    settings.environment.ibl_intensity = 0.0;
    let mut world = World::new();
    let outlined = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::new(1.0, 0.0, 0.0),
        stylized: StylizedShading {
            outline_width: 4.0,
            outline_color: Vec3::new(0.0, 1.0, 0.0),
            ..StylizedShading::default()
        },
        ..Material::default()
    };
    spawn_mesh(
        &mut world,
        Primitive::Sphere,
        outlined,
        Transform::default(),
    );
    let cam = world.spawn_named("Camera");
    world
        .insert(cam, Transform::from_translation(Vec3::new(0.0, 0.0, 4.0)))
        .unwrap();
    world
        .insert(
            cam,
            Camera {
                fov_y_degrees: 34.0,
                depth_of_field: DepthOfField {
                    enabled: true,
                    focus_distance: 0.2,
                    f_stop: 1.4,
                    max_blur: 64.0,
                    ..DepthOfField::default()
                },
                ..Camera::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let desc = camera_desc(&world, cam).unwrap();
    let dof = desc.depth_of_field.expect("camera depth of field");
    assert_eq!(dof.focus_distance, 0.2);

    // Sharp view: the green outline ring is a few pixels wide around the red sphere.
    let sharp = shoot(
        &mut renderer,
        &ctx,
        &world,
        &settings,
        CameraDesc {
            depth_of_field: None,
            ..desc
        },
    );
    let ring: Vec<u32> = (0..SIZE)
        .filter(|x| pixel(&sharp, *x, SIZE / 2)[1] > 200)
        .collect();
    assert!(
        (2..=12).contains(&ring.len()),
        "outline pixels on the centre row: {ring:?}"
    );
    let centre = pixel(&sharp, SIZE / 2, SIZE / 2);
    assert!(centre[0] > 200 && centre[1] < 10, "{centre:?}");
    // Focused at 0.2 m, the sphere at 4 m is blurred: its edges smear over many pixels.
    let blurred = shoot(&mut renderer, &ctx, &world, &settings, desc);
    let soft_pixels = |px: &[u8]| {
        (0..SIZE)
            .filter(|x| {
                let p = pixel(px, *x, SIZE / 2);
                let m = p[0].max(p[1]);
                m > 40 && m < 190
            })
            .count()
    };
    let (sharp_soft, blurred_soft) = (soft_pixels(&sharp), soft_pixels(&blurred));
    assert!(
        blurred_soft >= sharp_soft + 6,
        "{sharp_soft} vs {blurred_soft}"
    );
}

#[test]
fn post_process_volumes_grade_the_view_around_the_camera() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let mut settings = settings();
    settings.environment.ibl_intensity = 0.0;
    let mut world = World::new();
    let red = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::new(0.6, 0.1, 0.1),
        ..Material::default()
    };
    spawn_mesh(&mut world, Primitive::Cube, red, Transform::default());
    let volume = world.spawn_named("Noir volume");
    world
        .insert(
            volume,
            PostProcessVolume {
                size: Vec3::splat(4.0),
                blend_distance: 2.0,
                grading: GradingPreset::Noir.grading(),
                overrides: GradingOverrides::all(),
                ..PostProcessVolume::default()
            },
        )
        .unwrap();
    world
        .insert(
            volume,
            Transform::from_translation(Vec3::new(0.0, 0.0, 4.0)),
        )
        .unwrap();
    world.update_global_transforms();
    let c = SIZE / 2;
    // Inside the volume: black and white.
    let inside = pixel(
        &shoot(&mut renderer, &ctx, &world, &settings, camera()),
        c,
        c,
    );
    assert!(inside[0].abs_diff(inside[1]) < 4, "desaturated: {inside:?}");
    // Far outside: the scene's own (neutral) grading.
    let far_camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 12.0), Vec3::ZERO, 0.3, 0.1, 100.0);
    let outside = pixel(
        &shoot(&mut renderer, &ctx, &world, &settings, far_camera),
        c,
        c,
    );
    assert!(outside[0] > outside[1] + 60, "colored: {outside:?}");
    // In the blend band: partly graded.
    let edge = graded_camera(
        &world,
        &settings,
        CameraDesc::look_at(Vec3::new(0.0, 0.0, 7.0), Vec3::ZERO, 0.6, 0.1, 100.0),
    );
    let saturation = edge.grading.expect("in the blend band").saturation;
    assert!(saturation > 0.2 && saturation < 0.8, "{saturation}");
    // A camera with its own grading ignores the volumes.
    let own = CameraDesc {
        grading: Some(ember_runtime::render::grading(&Default::default())),
        ..camera()
    };
    let p = pixel(&shoot(&mut renderer, &ctx, &world, &settings, own), c, c);
    assert!(p[0] > p[1] + 60, "{p:?}");
}

#[test]
fn gradient_sky_colours_draw_the_background_and_follow_edits() {
    let Some(ctx) = gpu() else { return };
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let world = World::new();
    let mut s = settings();
    s.environment.show_skybox = true;
    s.environment.sky_gradient = Some(ember_runtime::core::scene::SkyGradient {
        top: Vec3::new(0.8, 0.0, 0.0),
        horizon: Vec3::new(0.8, 0.0, 0.0),
        ground_horizon: Vec3::new(0.0, 0.8, 0.0),
        ground_bottom: Vec3::new(0.0, 0.8, 0.0),
        ..Default::default()
    });
    let look = |y: f32| CameraDesc::look_at(Vec3::ZERO, Vec3::new(0.0, y, 0.01), 0.6, 0.1, 100.0);
    let up = shoot(&mut renderer, &ctx, &world, &s, look(10.0));
    let [r, g, b, _] = pixel(&up, SIZE / 2, SIZE / 2);
    assert!(
        r > 150 && g < 40 && b < 40,
        "sky should be red: {r} {g} {b}"
    );
    let down = shoot(&mut renderer, &ctx, &world, &s, look(-10.0));
    let [r, g, b, _] = pixel(&down, SIZE / 2, SIZE / 2);
    assert!(
        g > 150 && r < 40 && b < 40,
        "ground should be green: {r} {g} {b}"
    );
    // Editing the colours rebuilds the environment.
    if let Some(sky) = &mut s.environment.sky_gradient {
        sky.top = Vec3::new(0.0, 0.0, 0.8);
        sky.horizon = Vec3::new(0.0, 0.0, 0.8);
    }
    let up = shoot(&mut renderer, &ctx, &world, &s, look(10.0));
    let [r, _, b, _] = pixel(&up, SIZE / 2, SIZE / 2);
    assert!(b > 150 && r < 40, "edited sky should be blue: {r} {b}");
    // An HDRI wins over the gradient; without the gradient the default sky returns.
    s.environment.sky_gradient = None;
    let up = shoot(&mut renderer, &ctx, &world, &s, look(10.0));
    let [r, g, b, _] = pixel(&up, SIZE / 2, SIZE / 2);
    assert!(b > r && b > g, "default sky is blue-ish: {r} {g} {b}");
}

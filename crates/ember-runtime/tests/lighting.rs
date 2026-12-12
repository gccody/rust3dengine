//! GPU tests of the lighting features from scene data to pixels through the
//! `SceneRenderer`: an irradiance volume entity baked over several steps, saved, loaded
//! from its file and reloaded when the file changes; area light entities (and their
//! activation); dynamic volumes relit when their lights change; volumetric fog and
//! screen-space reflections from the scene environment.
//! GPU tests skip without a GPU adapter; the Spark bindings' error paths run without one.

use std::sync::{Arc, OnceLock};

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Quat, Vec3, Vec4};
use ember_runtime::core::lighting::{
    AreaLight, GiUpdate, IrradianceVolume, irradiance_surfaces_path,
};
use ember_runtime::core::lookdev::SpotLight;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    EntityId, Inactive, Material, MeshRenderer, PointLight, Primitive, Script, Transform, World,
};
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{BakeStatus, CameraDesc, GpuContext, IrradianceVolumeData, wgpu};
use ember_runtime::{LogLevel, Simulation};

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
    env.auto_exposure.enabled = false;
    env.tonemapping = ember_runtime::core::scene::Tonemapping::None;
    s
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

fn shoot(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    settings: &SceneSettings,
    assets: &FsAssetSource,
    camera: CameraDesc,
) -> Vec<u8> {
    renderer
        .render_to_rgba(ctx, world, settings, assets, camera, &[], &[], SIZE, SIZE)
        .unwrap()
}

/// Mean RGB (0..255) of the `2r × 2r` block around `(x, y)`.
fn mean(px: &[u8], x: u32, y: u32, r: u32) -> Vec3 {
    let mut sum = Vec3::ZERO;
    let mut n = 0.0;
    for yy in y - r..y + r {
        for xx in x - r..x + r {
            let i = ((yy * SIZE + xx) * 4) as usize;
            sum += Vec3::new(f32::from(px[i]), f32::from(px[i + 1]), f32::from(px[i + 2]));
            n += 1.0;
        }
    }
    sum / n
}

/// A closed white room (10 units) whose floor glows red, with an irradiance volume
/// filling it.
fn glowing_room() -> (World, EntityId) {
    let mut world = World::new();
    let walls = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        roughness: 1.0,
        double_sided: true,
        ..Material::default()
    };
    spawn_mesh(
        &mut world,
        Primitive::Cube,
        walls,
        Transform {
            scale: Vec3::splat(10.0),
            ..Transform::default()
        },
    );
    let floor = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::new(2.0, 0.0, 0.0),
        ..Material::default()
    };
    spawn_mesh(
        &mut world,
        Primitive::Cube,
        floor,
        Transform {
            translation: Vec3::new(0.0, -4.9, 0.0),
            scale: Vec3::new(9.9, 0.1, 9.9),
            ..Transform::default()
        },
    );
    let volume = world.spawn_named("Volume");
    world
        .insert(
            volume,
            IrradianceVolume {
                size: Vec3::splat(9.8),
                probe_counts: [3, 3, 3],
                bounces: 1,
                resolution: 16,
                ..IrradianceVolume::default()
            },
        )
        .unwrap();
    world.insert(volume, Transform::default()).unwrap();
    world.update_global_transforms();
    (world, volume)
}

/// Looking up at the ceiling from inside the room.
fn ceiling_camera() -> CameraDesc {
    CameraDesc::look_at(
        Vec3::new(0.0, -2.0, 0.0),
        Vec3::new(0.0, 5.0, 0.01),
        1.0,
        0.1,
        50.0,
    )
}

/// Steps a bake to the end (small steps, like an editor frame loop).
fn bake(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    settings: &SceneSettings,
    assets: &FsAssetSource,
) -> IrradianceVolumeData {
    let mut last = 0;
    for _ in 0..100_000 {
        match renderer
            .step_irradiance_bake(ctx, world, settings, assets, 4)
            .unwrap()
        {
            BakeStatus::Running(p) => {
                assert!(p.done >= last, "progress never goes back");
                last = p.done;
                // Steps never wait for the GPU; the test does, or a slow adapter
                // (Windows' software WARP) is still reading back when the loop ends.
                let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
            }
            BakeStatus::Finished(data) => return data,
            BakeStatus::Idle => panic!("the bake stopped without a result"),
        }
    }
    panic!("the bake never finished");
}

#[test]
fn baked_volume_entities_light_the_room_from_their_file() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("scenes")).unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let settings = settings();
    let (mut world, volume) = glowing_room();

    // Without baked probes the sky's ambient light reaches into the closed room.
    let before = mean(
        &shoot(
            &mut renderer,
            &ctx,
            &world,
            &settings,
            &assets,
            ceiling_camera(),
        ),
        32,
        32,
        6,
    );

    let progress = renderer
        .start_irradiance_bake(&ctx, &world, &settings, volume)
        .unwrap();
    assert_eq!(progress.total, 27);
    assert_eq!(renderer.irradiance_bake_entity(), Some(volume));
    let data = bake(&mut renderer, &ctx, &world, &settings, &assets);
    assert_eq!(renderer.irradiance_bake_entity(), None, "finished");
    assert_eq!(data.counts, [3, 3, 3]);
    assert!(
        data.probes.iter().all(|p| p.validity > 0.5),
        "every probe is inside the room"
    );

    let path = "scenes/room.1.irradiance";
    std::fs::write(dir.path().join(path), data.to_bytes()).unwrap();
    world.get_mut::<IrradianceVolume>(volume).unwrap().data = Some(path.into());
    let after = mean(
        &shoot(
            &mut renderer,
            &ctx,
            &world,
            &settings,
            &assets,
            ceiling_camera(),
        ),
        32,
        32,
        6,
    );
    assert_eq!(renderer.irradiance_volume_count(), 1);
    // The ceiling now shows the floor's red bounce instead of the grey-blue sky.
    assert!(
        after.x > after.z * 2.0,
        "red bounce: {after} (before {before})"
    );
    assert!(
        before.z > after.z + 5.0,
        "the sky no longer leaks in: {before} → {after}"
    );

    // An inactive volume is ignored.
    world.insert(volume, Inactive {}).unwrap();
    let off = mean(
        &shoot(
            &mut renderer,
            &ctx,
            &world,
            &settings,
            &assets,
            ceiling_camera(),
        ),
        32,
        32,
        6,
    );
    assert!((off - before).length() < 3.0, "inactive: {off} vs {before}");
    world
        .remove_component(volume, ember_runtime::core::ComponentKind::Inactive)
        .unwrap();

    // Re-baking overwrites the file; the renderer reloads the changed file.
    let green = IrradianceVolumeData::uniform([2, 2, 2], Vec3::new(0.0, 0.6, 0.0)).unwrap();
    std::fs::write(dir.path().join(path), green.to_bytes()).unwrap();
    // Some file systems keep whole-second times: make sure the time moves on.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(dir.path().join(path))
        .unwrap()
        .set_modified(later)
        .unwrap();
    let reloaded = renderer.reload_changed_assets(&assets);
    assert!(reloaded.contains(&path.to_string()), "{reloaded:?}");
    let green_px = mean(
        &shoot(
            &mut renderer,
            &ctx,
            &world,
            &settings,
            &assets,
            ceiling_camera(),
        ),
        32,
        32,
        6,
    );
    assert!(green_px.y > green_px.x + 10.0, "reloaded: {green_px}");

    // A broken file is reported once and ignored; the file nothing references any
    // more leaves the GPU at once (review E10), not only when the world is replaced.
    std::fs::write(dir.path().join("scenes/bad.irradiance"), b"nope").unwrap();
    world.get_mut::<IrradianceVolume>(volume).unwrap().data = Some("scenes/bad.irradiance".into());
    shoot(
        &mut renderer,
        &ctx,
        &world,
        &settings,
        &assets,
        ceiling_camera(),
    );
    assert_eq!(
        renderer.irradiance_volume_count(),
        0,
        "the old bake is freed"
    );
    let errors = renderer.take_errors();
    assert!(
        errors.iter().any(|e| e.contains("bad.irradiance")),
        "{errors:?}"
    );
    shoot(
        &mut renderer,
        &ctx,
        &world,
        &settings,
        &assets,
        ceiling_camera(),
    );
    assert!(renderer.take_errors().is_empty(), "reported once");

    // So is a path outside the project, frame after frame (review E3: the errors are
    // taken every frame, so remembering the message is not enough).
    world.get_mut::<IrradianceVolume>(volume).unwrap().data = Some("../escape.irradiance".into());
    let mut reports = 0;
    for _ in 0..3 {
        shoot(
            &mut renderer,
            &ctx,
            &world,
            &settings,
            &assets,
            ceiling_camera(),
        );
        reports += renderer
            .take_errors()
            .iter()
            .filter(|e| e.contains("escape.irradiance"))
            .count();
    }
    assert_eq!(reports, 1, "an invalid path is reported once");
}

#[test]
fn bakes_need_an_active_volume_and_can_be_cancelled() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let settings = settings();
    let (mut world, volume) = glowing_room();
    let not_a_volume = world.spawn_named("Empty");
    assert!(
        renderer
            .start_irradiance_bake(&ctx, &world, &settings, not_a_volume)
            .is_err()
    );
    world.insert(volume, Inactive {}).unwrap();
    assert!(
        renderer
            .start_irradiance_bake(&ctx, &world, &settings, volume)
            .is_err()
    );
    world
        .remove_component(volume, ember_runtime::core::ComponentKind::Inactive)
        .unwrap();
    renderer
        .start_irradiance_bake(&ctx, &world, &settings, volume)
        .unwrap();
    let status = renderer
        .step_irradiance_bake(&ctx, &world, &settings, &assets, 2)
        .unwrap();
    assert!(matches!(status, BakeStatus::Running(p) if p.done == 2));
    assert_eq!(renderer.cancel_irradiance_bake(), Some(volume));
    assert_eq!(
        renderer
            .step_irradiance_bake(&ctx, &world, &settings, &assets, 2)
            .unwrap(),
        BakeStatus::Idle
    );
}

#[test]
fn baked_dynamic_volumes_load_the_surfaces_their_bake_saved() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("scenes")).unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let mut settings = settings();
    // One capture a frame: 27 frames before the volume could relight on its own.
    settings.environment.dynamic_gi.captures_per_frame = 1;
    let (mut world, volume) = glowing_room();
    world.get_mut::<IrradianceVolume>(volume).unwrap().update = GiUpdate::OnLightChange;

    // A dynamic volume's bake captures the surfaces after its bounce: one more pass.
    let progress = renderer
        .start_irradiance_bake(&ctx, &world, &settings, volume)
        .unwrap();
    assert_eq!(progress.total, 54);
    let data = bake(&mut renderer, &ctx, &world, &settings, &assets);
    let surfaces = renderer.take_irradiance_bake_surfaces().expect("surfaces");
    assert_eq!(surfaces.irradiance_hash, data.fingerprint());
    assert_eq!(surfaces.probes.len(), 27);

    let path = "scenes/room.1.irradiance";
    let sidecar = irradiance_surfaces_path(path);
    std::fs::write(dir.path().join(path), data.to_bytes()).unwrap();
    world.get_mut::<IrradianceVolume>(volume).unwrap().data = Some(path.into());
    let frame = |renderer: &mut SceneRenderer, world: &World| {
        renderer.extract_frame(&ctx, world, &settings, &assets, ceiling_camera(), &[], &[]);
    };
    // Without them, its probes are captured one a frame.
    frame(&mut renderer, &world);
    assert!(!renderer.irradiance_relight_warm(volume));
    // Saved next to the volume file (noticed like a re-bake), they are ready at once.
    std::fs::write(dir.path().join(&sidecar), surfaces.to_bytes()).unwrap();
    assert_eq!(
        renderer.reload_changed_assets(&assets),
        vec![path.to_string()]
    );
    frame(&mut renderer, &world);
    assert!(renderer.irradiance_relight_warm(volume));
    assert!(renderer.take_errors().is_empty());

    // Another bake's volume file: they no longer belong to it (an undone re-bake).
    let mut other = data.clone();
    other.probes[0].coefficients[0] += Vec3::splat(0.5);
    std::fs::write(dir.path().join(path), other.to_bytes()).unwrap();
    renderer.reload_changed_assets(&assets);
    frame(&mut renderer, &world);
    assert!(!renderer.irradiance_relight_warm(volume));
    assert!(renderer.take_errors().is_empty(), "stale, not broken");
    // A moved volume captures again too.
    std::fs::write(dir.path().join(path), data.to_bytes()).unwrap();
    renderer.reload_changed_assets(&assets);
    world
        .insert(
            volume,
            Transform::from_translation(Vec3::new(0.0, 0.5, 0.0)),
        )
        .unwrap();
    world.update_global_transforms();
    frame(&mut renderer, &world);
    assert!(!renderer.irradiance_relight_warm(volume));
    assert!(renderer.take_errors().is_empty());
    // A broken file is reported once.
    world.insert(volume, Transform::default()).unwrap();
    world.update_global_transforms();
    std::fs::write(dir.path().join(&sidecar), b"EMBRSRF1 junk").unwrap();
    renderer.reload_changed_assets(&assets);
    frame(&mut renderer, &world);
    frame(&mut renderer, &world);
    assert!(!renderer.irradiance_relight_warm(volume));
    let errors = renderer.take_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(".surfaces"), "{errors:?}");
}

/// A grey floor seen from above, no other light.
/// Brightness of the probes of dynamic volume entity `id` (sum of their constant terms).
fn dynamic_light(renderer: &SceneRenderer, ctx: &GpuContext, id: EntityId) -> f32 {
    renderer
        .read_dynamic_irradiance_volume(ctx, id)
        .expect("a dynamic upload")
        .probes
        .iter()
        .map(|p| p.coefficients[0].length())
        .sum()
}

#[test]
fn dynamic_volume_entities_relight_when_their_lights_change() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let mut settings = settings();
    settings.environment.ibl_intensity = 0.0;
    settings.environment.dynamic_gi.probes_per_frame = 3;
    settings.environment.dynamic_gi.captures_per_frame = 4;
    settings.environment.dynamic_gi.blend_time = 0.0;
    // A closed white room lit by a lamp, an unbaked dynamic volume filling it, and a lamp
    // far away whose light cannot reach it.
    let mut world = World::new();
    spawn_mesh(
        &mut world,
        Primitive::Cube,
        Material {
            base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
            roughness: 1.0,
            double_sided: true,
            ..Material::default()
        },
        Transform {
            scale: Vec3::splat(10.0),
            ..Transform::default()
        },
    );
    let volume = world.spawn_named("Volume");
    world
        .insert(
            volume,
            IrradianceVolume {
                size: Vec3::splat(9.0),
                probe_counts: [2, 2, 2],
                bounces: 1,
                resolution: 8,
                update: GiUpdate::OnLightChange,
                ..IrradianceVolume::default()
            },
        )
        .unwrap();
    world.insert(volume, Transform::default()).unwrap();
    let lamp = world.spawn_named("Lamp");
    world.insert(lamp, PointLight::default()).unwrap();
    world
        .insert(lamp, Transform::from_translation(Vec3::new(0.0, 2.0, 0.0)))
        .unwrap();
    let far = world.spawn_named("Far Lamp");
    world
        .insert(
            far,
            PointLight {
                range: 2.0,
                ..PointLight::default()
            },
        )
        .unwrap();
    world
        .insert(far, Transform::from_translation(Vec3::new(100.0, 0.0, 0.0)))
        .unwrap();
    world.update_global_transforms();
    let frame = |renderer: &mut SceneRenderer, world: &World, settings: &SceneSettings| {
        renderer.extract_frame(&ctx, world, settings, &assets, ceiling_camera(), &[], &[]);
    };

    // Unbaked, it is black: lit as soon as it is seen, once its eight probes captured
    // their surfaces (four a frame: two frames), three probes a frame (one bounce: three
    // frames, the first with the second capture).
    frame(&mut renderer, &world, &settings);
    assert_eq!(renderer.dynamic_irradiance_volume_count(), 1);
    assert_eq!(renderer.irradiance_volume_count(), 0, "not a shared file");
    assert!(renderer.irradiance_relight_due(volume));
    assert!(!renderer.irradiance_relight_warm(volume));
    assert!(
        renderer.settling(),
        "a host drawing on demand keeps drawing"
    );
    assert_eq!(
        dynamic_light(&renderer, &ctx, volume),
        0.0,
        "shown when done"
    );
    frame(&mut renderer, &world, &settings);
    assert!(renderer.irradiance_relight_warm(volume));
    frame(&mut renderer, &world, &settings);
    assert!(renderer.irradiance_relight_due(volume));
    frame(&mut renderer, &world, &settings);
    assert!(!renderer.irradiance_relight_due(volume));
    let lit = dynamic_light(&renderer, &ctx, volume);
    assert!(lit > 0.1, "the lamp's light reached the probes: {lit}");

    // Nothing changed: nothing to do.
    frame(&mut renderer, &world, &settings);
    assert!(!renderer.irradiance_relight_due(volume));
    assert!(
        !renderer.settling(),
        "the light arrived: nothing left to draw for"
    );
    // A lamp out of reach changes: still nothing.
    world.get_mut::<PointLight>(far).unwrap().intensity = 50.0;
    frame(&mut renderer, &world, &settings);
    assert!(!renderer.irradiance_relight_due(volume));

    // The lamp goes out: the volume follows within three frames.
    world.get_mut::<PointLight>(lamp).unwrap().intensity = 0.0;
    frame(&mut renderer, &world, &settings);
    assert!(renderer.irradiance_relight_due(volume));
    assert!(renderer.settling());
    assert_eq!(dynamic_light(&renderer, &ctx, volume), lit, "not yet");
    frame(&mut renderer, &world, &settings);
    frame(&mut renderer, &world, &settings);
    assert!(!renderer.irradiance_relight_due(volume));
    let out = dynamic_light(&renderer, &ctx, volume);
    assert!(out < lit * 0.01, "{lit} -> {out}");

    // A budget of zero pauses relights; an inactive volume is not relit either.
    world.get_mut::<PointLight>(lamp).unwrap().intensity = 10.0;
    let mut paused = settings.clone();
    paused.environment.dynamic_gi.probes_per_frame = 0;
    for _ in 0..3 {
        frame(&mut renderer, &world, &paused);
    }
    assert!(renderer.irradiance_relight_due(volume));
    assert_eq!(dynamic_light(&renderer, &ctx, volume), out);
    world.insert(volume, Inactive {}).unwrap();
    for _ in 0..3 {
        frame(&mut renderer, &world, &settings);
    }
    assert_eq!(dynamic_light(&renderer, &ctx, volume), out);
    world.remove::<Inactive>(volume).unwrap();
    for _ in 0..3 {
        frame(&mut renderer, &world, &settings);
    }
    assert!(!renderer.irradiance_relight_due(volume));
    let back = dynamic_light(&renderer, &ctx, volume);
    assert!((back - lit).abs() < lit * 0.01, "{lit} -> {back}");

    // Realtime volumes relight all the time; a static one gives its upload back.
    world.get_mut::<IrradianceVolume>(volume).unwrap().update = GiUpdate::Realtime;
    frame(&mut renderer, &world, &settings);
    assert!(renderer.irradiance_relight_due(volume));
    world.get_mut::<IrradianceVolume>(volume).unwrap().update = GiUpdate::Static;
    frame(&mut renderer, &world, &settings);
    assert_eq!(renderer.dynamic_irradiance_volume_count(), 0);
    assert!(renderer.take_errors().is_empty());
}

fn floor_scene() -> World {
    let mut world = World::new();
    spawn_mesh(
        &mut world,
        Primitive::Plane,
        Material {
            base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
            roughness: 1.0,
            ..Material::default()
        },
        Transform {
            scale: Vec3::splat(20.0),
            ..Transform::default()
        },
    );
    world
}

fn dark(mut s: SceneSettings) -> SceneSettings {
    s.environment.ibl_intensity = 0.0;
    s
}

#[test]
fn area_light_entities_light_the_floor_below_them() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let settings = dark(settings());
    let mut world = floor_scene();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 4.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let unlit = mean(
        &shoot(&mut renderer, &ctx, &world, &settings, &assets, camera),
        32,
        32,
        6,
    );
    // A panel 2 units up, facing down (its -Z points to -Y).
    let panel = world.spawn_named("Panel");
    world
        .insert(
            panel,
            AreaLight {
                width: 2.0,
                height: 2.0,
                intensity: 20.0,
                ..AreaLight::default()
            },
        )
        .unwrap();
    world
        .insert(
            panel,
            Transform {
                translation: Vec3::new(0.0, 2.0, 0.0),
                rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                ..Transform::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let lit = mean(
        &shoot(&mut renderer, &ctx, &world, &settings, &assets, camera),
        32,
        32,
        6,
    );
    assert!(
        lit.x > unlit.x + 30.0,
        "the panel lights the floor: {unlit} → {lit}"
    );
    // Facing up, a one-sided panel leaves the floor dark; two-sided lights it again.
    world.get_mut::<Transform>(panel).unwrap().rotation =
        Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
    world.update_global_transforms();
    let away = mean(
        &shoot(&mut renderer, &ctx, &world, &settings, &assets, camera),
        32,
        32,
        6,
    );
    assert!(away.x < unlit.x + 3.0, "facing away: {away}");
    world.get_mut::<AreaLight>(panel).unwrap().two_sided = true;
    let both = mean(
        &shoot(&mut renderer, &ctx, &world, &settings, &assets, camera),
        32,
        32,
        6,
    );
    assert!((both.x - lit.x).abs() < 6.0, "two-sided: {both} vs {lit}");
    // Inactive lights are not drawn.
    world.insert(panel, Inactive {}).unwrap();
    let off = mean(
        &shoot(&mut renderer, &ctx, &world, &settings, &assets, camera),
        32,
        32,
        6,
    );
    assert!(off.x < unlit.x + 3.0, "inactive: {off}");
}

#[test]
fn scene_environment_turns_on_volumetric_fog_and_reflections() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let mut settings = settings();
    let mut world = floor_scene();
    let sun = world.spawn_named("Sun");
    world
        .insert(
            sun,
            ember_runtime::core::DirectionalLight {
                intensity: 3.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert(
            sun,
            Transform {
                rotation: Quat::from_rotation_x(-1.0),
                ..Transform::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 2.0, 8.0),
        Vec3::new(0.0, 1.0, 0.0),
        0.9,
        0.1,
        50.0,
    );
    // The black background above the horizon.
    let clear = mean(
        &shoot(&mut renderer, &ctx, &world, &settings, &assets, camera),
        32,
        8,
        4,
    );
    settings.environment.volumetric_fog.enabled = true;
    settings.environment.volumetric_fog.density = 0.2;
    let foggy = mean(
        &shoot(&mut renderer, &ctx, &world, &settings, &assets, camera),
        32,
        8,
        4,
    );
    assert!(
        foggy.x > clear.x + 10.0,
        "sunlit fog fills the view: {clear} → {foggy}"
    );
    settings.environment.volumetric_fog.enabled = false;
    let again = mean(
        &shoot(&mut renderer, &ctx, &world, &settings, &assets, camera),
        32,
        8,
        4,
    );
    assert!((again - clear).length() < 3.0, "off again: {again}");
    // Reflections are mapped too (their effect is tested in the renderer).
    settings.environment.ssr.enabled = true;
    let mapped = ember_runtime::render::render_settings(&settings.environment);
    assert!(mapped.ssr.enabled && !mapped.volumetric_fog.enabled);
    shoot(&mut renderer, &ctx, &world, &settings, &assets, camera);
    // And screen-space GI.
    settings.environment.ssgi.enabled = true;
    settings.environment.ssgi.intensity = 0.5;
    let mapped = ember_runtime::render::render_settings(&settings.environment);
    assert!(mapped.ssgi.is_active() && mapped.ssgi.intensity == 0.5);
    shoot(&mut renderer, &ctx, &world, &settings, &assets, camera);
}

/// Runs one frame of a scene where each `(name, script, area light?)` entity runs its
/// script once; returns the simulation and the logged errors.
fn run_scripts(entities: &[(&str, &str, bool)]) -> (Simulation, Vec<String>) {
    let mut w = PakWriter::new();
    let mut world = World::new();
    for (i, (name, src, area)) in entities.iter().enumerate() {
        let path = format!("scripts/s{i}.spk");
        w.add(&path, format!("fn on_start() {{\n{src}\n}}\n").into_bytes())
            .unwrap();
        let id = world.spawn_named(*name);
        world.insert(id, Script::new(&path)).unwrap();
        if *area {
            world.insert(id, AreaLight::default()).unwrap();
        }
    }
    let assets: Arc<dyn AssetSource> = Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
    let scene = SceneFile::from_world(&world, "Bindings", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    sim.step_frames(2, 1.0 / 60.0);
    let errors = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect();
    (sim, errors)
}

#[test]
fn lighting_bindings_refuse_bad_names_wrong_components_and_nan() {
    let cases = [
        (
            "env.set_ssr_quality(\"ultra\")",
            false,
            "unknown quality `ultra`",
        ),
        (
            "env.set_volumetric_fog_quality(\"best\")",
            false,
            "unknown quality `best`",
        ),
        (
            "self.area_light_shape = \"triangle\"",
            true,
            "unknown area light shape",
        ),
        ("let s = self.area_light_size", false, "has no area_light"),
        (
            "self.irradiance_intensity = 2.0",
            false,
            "has no irradiance_volume",
        ),
        (
            "self.area_light_size = vec2(0.0 / 0.0, 1.0)",
            true,
            "must be finite",
        ),
        ("self.light_temperature = 3000.0", false, "has no light"),
        (
            "env.set_ssgi_quality(\"ultra\")",
            false,
            "unknown quality `ultra`",
        ),
        ("env.set_ssgi_intensity(0.0 / 0.0)", false, "must be finite"),
    ];
    for (src, area, expected) in cases {
        let (_, errors) = run_scripts(&[("E", src, area)]);
        assert!(
            errors.iter().any(|e| e.contains(expected)),
            "{src}: expected `{expected}` in {errors:?}"
        );
    }
}

#[test]
fn area_lights_take_a_temperature() {
    // Review E9: `light_temperature` reaches area lights.
    let (sim, errors) = run_scripts(&[(
        "Panel",
        "self.light_temperature = 2700.0\n\
         if self.light_temperature != 2700.0 { self.light_temperature = 0.0 }",
        true,
    )]);
    assert!(errors.is_empty(), "{errors:?}");
    let world = &sim.state.world;
    let id = world.find_by_name("Panel").unwrap();
    let light = *world.get::<AreaLight>(id).unwrap();
    assert!(light.use_temperature);
    assert_eq!(light.temperature, 2700.0);
}

#[test]
fn light_getters_read_what_the_setters_write_and_the_renderer_uses() {
    // Review E10: with a spot and an area light on one entity, the setter used to write
    // the area light while the getter read the spot; and getters returned values out of
    // their documented ranges.
    let mut w = PakWriter::new();
    w.add(
        "scripts/range.spk",
        b"fn on_start() {\n self.light_range = 3.0\n if self.light_range != 3.0 { self.light_range = 99.0 }\n}\n".to_vec(),
    )
    .unwrap();
    // A wrong value makes the script read a component the entity lacks: an error.
    w.add(
        "scripts/clamped.spk",
        b"fn on_start() {\n if self.area_light_size.x != 4.0 { let a = self.irradiance_intensity }\n}\n".to_vec(),
    )
    .unwrap();
    w.add(
        "scripts/intensity.spk",
        b"fn on_start() {\n if self.irradiance_intensity != 64.0 { let a = self.area_light_size }\n}\n".to_vec(),
    )
    .unwrap();
    let mut world = World::new();
    let id = world.spawn_named("Both");
    world.insert(id, Script::new("scripts/range.spk")).unwrap();
    world.insert(id, SpotLight::default()).unwrap();
    world.insert(id, AreaLight::default()).unwrap();
    let wide = world.spawn_named("Wide");
    world
        .insert(wide, Script::new("scripts/clamped.spk"))
        .unwrap();
    world
        .insert(
            wide,
            AreaLight {
                width: -4.0,
                ..AreaLight::default()
            },
        )
        .unwrap();
    let bright = world.spawn_named("Bright");
    world
        .insert(bright, Script::new("scripts/intensity.spk"))
        .unwrap();
    world
        .insert(
            bright,
            IrradianceVolume {
                intensity: 1000.0,
                ..IrradianceVolume::default()
            },
        )
        .unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
    let scene = SceneFile::from_world(&world, "Range", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    sim.step_frames(2, 1.0 / 60.0);
    let errors: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    let world = &sim.state.world;
    assert_eq!(world.get::<SpotLight>(id).unwrap().range, 3.0);
    assert_eq!(
        world.get::<AreaLight>(id).unwrap().range,
        AreaLight::default().range
    );
}

//! GPU tests of the look-development path from scene data to pixels: material assets (with
//! hot reload and error reporting), spot lights with temperatures, color LUT assets and
//! debug views through the `SceneRenderer`. Skips without a GPU adapter.

use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Quat, Vec3, Vec4};
use ember_runtime::core::lookdev::MaterialOverrides;
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{
    Material, MeshRenderer, MeshSource, Primitive, SpotLight, Transform, World,
};
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, DebugView, GpuContext, wgpu};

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

fn write(dir: &Path, path: &str, text: &str) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(&full, text).unwrap();
}

/// Moves a file's modification time forward so change detection never depends on the
/// file system's timestamp resolution.
fn touch_later(dir: &Path, path: &str, seconds: u64) {
    let file = std::fs::File::options()
        .write(true)
        .open(dir.join(path))
        .unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(seconds))
        .unwrap();
}

fn dark_settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.ibl_intensity = 0.0;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.fxaa = false;
    env.tonemapping = ember_runtime::core::scene::Tonemapping::None;
    s
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.6, 0.1, 50.0)
}

/// An emissive-only cube filling the view center, rendered with an optional material asset.
fn shoot(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    settings: &SceneSettings,
    assets: &dyn AssetSource,
) -> [u8; 4] {
    let px = renderer
        .render_to_rgba(ctx, world, settings, assets, camera(), &[], &[], 32, 32)
        .unwrap();
    let i = (16 * 32 + 16) * 4;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

fn cube_world(asset: Option<&str>) -> World {
    let mut world = World::new();
    let id = world.spawn_named("Cube");
    world
        .insert(
            id,
            MeshRenderer {
                material_asset: asset.map(str::to_string),
                ..MeshRenderer::primitive(Primitive::Cube, Material::default())
            },
        )
        .unwrap();
    world.update_global_transforms();
    world
}

#[test]
fn material_instances_render_their_parent_and_follow_it() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let parent = "materials/master.material.ron";
    let child = "materials/variant.material.ron";
    write(
        dir.path(),
        parent,
        "(base_color: (0.0, 0.0, 0.0, 1.0), emissive: (1.0, 0.0, 0.0))",
    );
    // The instance stores stale values (green) for the emissive it does not override.
    write(
        dir.path(),
        child,
        "(parent: \"materials/master.material.ron\", overrides: [\"roughness\"], \
         base_color: (0.0, 0.0, 0.0, 1.0), emissive: (0.0, 1.0, 0.0), roughness: 0.9)",
    );
    let assets = FsAssetSource::new(dir.path());
    let settings = dark_settings();
    let world = cube_world(Some(child));
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let red = shoot(&mut renderer, &ctx, &world, &settings, &assets);
    assert!(
        red[0] > 200 && red[1] < 20,
        "inherited from the parent: {red:?}"
    );
    assert!(renderer.take_errors().is_empty());
    // Retuning the parent retunes the instance.
    write(
        dir.path(),
        parent,
        "(base_color: (0.0, 0.0, 0.0, 1.0), emissive: (0.0, 0.0, 1.0))",
    );
    touch_later(dir.path(), parent, 10);
    assert_eq!(
        renderer.reload_changed_materials(&assets),
        1,
        "the instance"
    );
    let blue = shoot(&mut renderer, &ctx, &world, &settings, &assets);
    assert!(
        blue[2] > 200 && blue[0] < 20,
        "followed the parent: {blue:?}"
    );
    // An unsaved draft of the parent (an editor dragging its colour) shows at once, in
    // its instances too, and dropping it shows the file again.
    let draft = ember_runtime::core::lookdev::parse_material(
        "(base_color: (0.0, 0.0, 0.0, 1.0), emissive: (0.0, 1.0, 0.0))",
    )
    .unwrap();
    renderer.set_material_drafts(&[(parent.to_string(), draft)].into());
    let drafted = shoot(&mut renderer, &ctx, &world, &settings, &assets);
    assert!(
        drafted[1] > 200 && drafted[2] < 20,
        "the draft: {drafted:?}"
    );
    renderer.set_material_drafts(&Default::default());
    let saved = shoot(&mut renderer, &ctx, &world, &settings, &assets);
    assert!(saved[2] > 200 && saved[1] < 20, "the file again: {saved:?}");
    // A lost parent leaves the instance's stored values and says why.
    std::fs::remove_file(dir.path().join(parent)).unwrap();
    renderer.reload_changed_materials(&assets);
    let green = shoot(&mut renderer, &ctx, &world, &settings, &assets);
    assert!(green[1] > 200 && green[2] < 20, "stored values: {green:?}");
    let errors = renderer.take_errors();
    assert!(
        errors.len() == 1 && errors[0].contains("master.material.ron"),
        "{errors:?}"
    );
}

#[test]
fn material_assets_render_hot_reload_and_report_errors() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let path = "materials/glow.material.ron";
    write(
        dir.path(),
        path,
        "(base_color: (0.0, 0.0, 0.0, 1.0), emissive: (1.0, 0.0, 0.0))",
    );
    let assets = FsAssetSource::new(dir.path());
    let settings = dark_settings();
    let world = cube_world(Some(path));
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let red = shoot(&mut renderer, &ctx, &world, &settings, &assets);
    assert!(red[0] > 200 && red[2] < 20, "asset material drawn: {red:?}");
    assert!(renderer.take_errors().is_empty());

    // Edit the file: the change is picked up (forced check; rendering polls by itself).
    write(
        dir.path(),
        path,
        "(base_color: (0.0, 0.0, 0.0, 1.0), emissive: (0.0, 0.0, 1.0))",
    );
    touch_later(dir.path(), path, 10);
    assert_eq!(renderer.reload_changed_materials(&assets), 1);
    assert_eq!(
        renderer.reload_changed_materials(&assets),
        0,
        "nothing else changed"
    );
    let blue = shoot(&mut renderer, &ctx, &world, &settings, &assets);
    assert!(blue[2] > 200 && blue[0] < 20, "reloaded: {blue:?}");

    // A broken edit is reported once and falls back to the inline material (white, unlit
    // here: black).
    write(dir.path(), path, "(roughness: \"oops\")");
    touch_later(dir.path(), path, 20);
    renderer.reload_changed_materials(&assets);
    let fallback = shoot(&mut renderer, &ctx, &world, &settings, &assets);
    assert!(fallback[0] < 20 && fallback[2] < 20, "{fallback:?}");
    let errors = renderer.take_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("glow.material.ron"), "{errors:?}");
    shoot(&mut renderer, &ctx, &world, &settings, &assets);
    assert!(renderer.take_errors().is_empty(), "reported once");

    // Missing and invalid paths are errors, never panics.
    for bad in [
        "materials/missing.material.ron",
        "../escape.material.ron",
        "not_a_material.png",
    ] {
        let world = cube_world(Some(bad));
        shoot(&mut renderer, &ctx, &world, &settings, &assets);
        assert_eq!(renderer.take_errors().len(), 1, "{bad}");
    }

    // The inline material tints the asset; a cleared asset uses the inline material.
    write(
        dir.path(),
        path,
        "(base_color: (0.0, 0.0, 0.0, 1.0), emissive: (1.0, 1.0, 1.0))",
    );
    touch_later(dir.path(), path, 30);
    renderer.reload_changed_materials(&assets);
    let tinted = cube_world(Some(path));
    let id = tinted.find_by_name("Cube").unwrap();
    tinted
        .get_mut::<MeshRenderer>(id)
        .unwrap()
        .material
        .emissive = Vec3::new(0.0, 1.0, 0.0);
    let green_added = shoot(&mut renderer, &ctx, &tinted, &settings, &assets);
    assert!(
        green_added[1] > 250 && green_added[0] > 200,
        "{green_added:?}"
    );
}

#[test]
fn spot_lights_with_temperature_and_lut_assets() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    // A LUT that maps everything to pure green.
    let mut cube = String::from("LUT_3D_SIZE 2\n");
    for _ in 0..8 {
        cube.push_str("0 1 0\n");
    }
    write(dir.path(), "luts/green.cube", &cube);
    write(dir.path(), "luts/broken.cube", "LUT_3D_SIZE 99999\n");
    let assets = FsAssetSource::new(dir.path());
    let mut world = World::new();
    let floor = world.spawn_named("Floor");
    world
        .insert(
            floor,
            MeshRenderer::primitive(Primitive::Plane, Material::color(Vec3::ONE)),
        )
        .unwrap();
    world
        .insert(
            floor,
            Transform {
                scale: Vec3::splat(20.0),
                ..Transform::default()
            },
        )
        .unwrap();
    let lamp = world.spawn_named("Lamp");
    world
        .insert(
            lamp,
            SpotLight {
                use_temperature: true,
                temperature: 2000.0,
                ..SpotLight::default()
            },
        )
        .unwrap();
    // Pointing straight down from 4 units up.
    world
        .insert(
            lamp,
            Transform {
                translation: Vec3::new(0.0, 4.0, 0.0),
                rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                scale: Vec3::ONE,
            },
        )
        .unwrap();
    world.update_global_transforms();
    let mut settings = dark_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 8.0, 0.01), Vec3::ZERO, 0.9, 0.1, 50.0);
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let shot = |renderer: &mut SceneRenderer, settings: &SceneSettings| {
        let px = renderer
            .render_to_rgba(&ctx, &world, settings, &assets, camera, &[], &[], 64, 64)
            .unwrap();
        let at = |x: usize, y: usize| {
            let i = (y * 64 + x) * 4;
            [px[i], px[i + 1], px[i + 2]]
        };
        (at(32, 32), at(2, 2))
    };
    let (center, corner) = shot(&mut renderer, &settings);
    assert!(center[0] > 120, "spot lights the floor: {center:?}");
    assert!(center[0] > center[2] + 40, "2000 K is warm: {center:?}");
    assert!(corner[0] < 5, "outside the cone: {corner:?}");

    settings.environment.color_lut = Some("luts/green.cube".into());
    let (graded, _) = shot(&mut renderer, &settings);
    assert!(graded[1] > 240 && graded[0] < 10, "LUT applied: {graded:?}");
    settings.environment.grading.lut_strength = 0.0;
    let (off, _) = shot(&mut renderer, &settings);
    assert_eq!(off, center, "zero strength is a no-op");
    assert!(renderer.take_errors().is_empty());

    settings.environment.color_lut = Some("luts/broken.cube".into());
    settings.environment.grading.lut_strength = 1.0;
    let (broken, _) = shot(&mut renderer, &settings);
    assert_eq!(broken, center, "a broken LUT is reported and ignored");
    assert_eq!(renderer.take_errors().len(), 1);

    renderer.set_debug_view(DebugView::Unlit);
    assert_eq!(renderer.debug_view(), DebugView::Unlit);
    let (unlit, _) = shot(&mut renderer, &settings);
    assert_eq!(unlit, [255, 255, 255], "albedo view");
    renderer.set_debug_view(DebugView::Lit);
}

/// Frame-time impact of the look-development passes on the sandbox scene (headless, includes
/// readback). Run with
/// `cargo test --release -p ember-runtime --test lookdev_render -- --ignored --nocapture`.
#[test]
#[ignore = "performance report"]
fn lookdev_frame_time_report() {
    use ember_runtime::core::scene::SceneFile;
    use ember_runtime::render::game_camera;
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    let assets = FsAssetSource::new(&dir);
    let text = std::fs::read_to_string(dir.join("scenes/main.scene.ron")).unwrap();
    let scene = SceneFile::from_ron(&text).unwrap();
    let world = scene.to_world().unwrap();
    let camera = game_camera(&world);
    let authored = scene.settings.clone();
    let mut base = authored.clone();
    {
        let env = &mut base.environment;
        env.fog.enabled = false;
        env.grading = Default::default();
        env.color_lut = None;
        env.msaa_samples = 1;
        env.fxaa = true;
        env.shadows.local_shadows = false;
        env.auto_exposure.enabled = false;
    }
    type Variant<'a> = (&'a str, Box<dyn Fn(&mut SceneSettings) + 'a>);
    let variants: Vec<Variant<'_>> = vec![
        ("baseline (new passes off, FXAA)", Box::new(|_| {})),
        (
            "+ fog",
            Box::new(|s| s.environment.fog = authored.environment.fog),
        ),
        (
            "+ grading + LUT",
            Box::new(|s| {
                s.environment.grading = authored.environment.grading;
                s.environment.color_lut = authored.environment.color_lut.clone();
            }),
        ),
        (
            "+ local shadows (1 spot, 1 point)",
            Box::new(|s| s.environment.shadows.local_shadows = true),
        ),
        (
            "+ eye adaptation",
            Box::new(|s| s.environment.auto_exposure.enabled = true),
        ),
        (
            "MSAA 4x instead of FXAA",
            Box::new(|s| {
                s.environment.msaa_samples = 4;
                s.environment.fxaa = false;
            }),
        ),
    ];
    let (w, h) = (1920u32, 1080u32);
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    // Each variant adds to the previous one.
    let mut cumulative = Vec::new();
    let mut settings = base.clone();
    for (label, apply) in &variants {
        apply(&mut settings);
        cumulative.push((*label, settings.clone()));
    }
    // Interleaved rounds, best of each: other GPU work on the machine only adds time.
    let mut best = vec![f64::MAX; cumulative.len()];
    for _round in 0..10 {
        for (i, (_, settings)) in cumulative.iter().enumerate() {
            for _ in 0..3 {
                renderer
                    .render_to_rgba(&ctx, &world, settings, &assets, camera, &[], &[], w, h)
                    .unwrap();
            }
            let frames = 20;
            let start = std::time::Instant::now();
            for _ in 0..frames {
                renderer
                    .render_to_rgba(&ctx, &world, settings, &assets, camera, &[], &[], w, h)
                    .unwrap();
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
            best[i] = best[i].min(ms);
        }
    }
    for ((label, _), ms) in cumulative.iter().zip(&best) {
        eprintln!("{label:40} {ms:7.2} ms/frame at {w}x{h}");
    }
    assert!(renderer.take_errors().is_empty());
}

/// A world with the repository's textured crate model (one glTF primitive) filling the view.
fn crate_world(mr: impl FnOnce(&mut MeshRenderer)) -> World {
    let mut world = World::new();
    let id = world.spawn_named("Crate");
    let mut renderer = MeshRenderer {
        mesh: MeshSource::Gltf {
            path: "models/crate.glb".into(),
            node: 0,
        },
        ..MeshRenderer::default()
    };
    mr(&mut renderer);
    world.insert(id, renderer).unwrap();
    world.update_global_transforms();
    world
}

#[test]
fn material_slots_and_overrides_render() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let model = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../projects/sandbox/assets/models/textured_crate.glb");
    std::fs::create_dir_all(dir.path().join("models")).unwrap();
    std::fs::copy(model, dir.path().join("models/crate.glb")).unwrap();
    write(
        dir.path(),
        "m/blue.material.ron",
        "(base_color: (0.0, 0.0, 0.0, 1.0), emissive: (0.0, 0.0, 1.0))",
    );
    let assets = FsAssetSource::new(dir.path());
    let settings = dark_settings();
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();

    // Unlit and not emissive: the model's own material is black here.
    let own = shoot(
        &mut renderer,
        &ctx,
        &crate_world(|_| {}),
        &settings,
        &assets,
    );
    assert!(own[0] < 20 && own[1] < 20 && own[2] < 20, "{own:?}");

    // An emissive override on the model's own material keeps its textures and glows.
    let glow = crate_world(|mr| {
        mr.material_overrides = MaterialOverrides {
            emissive: Some(Vec3::new(0.0, 1.0, 0.0)),
            emissive_strength: Some(1.0),
            ..MaterialOverrides::default()
        };
    });
    let green = shoot(&mut renderer, &ctx, &glow, &settings, &assets);
    assert!(
        green[1] > 200 && green[0] < 20,
        "override applied: {green:?}"
    );

    // A slot asset replaces the primitive's material (and wins over material_asset).
    let slotted = crate_world(|mr| {
        mr.material_slots = vec![Some("m/blue.material.ron".into())];
        mr.material_asset = Some("m/missing.material.ron".into());
    });
    let blue = shoot(&mut renderer, &ctx, &slotted, &settings, &assets);
    assert!(
        blue[2] > 200 && blue[0] < 20,
        "slot material drawn: {blue:?}"
    );
    renderer.take_errors();

    // Overrides layer on the slot material too (emissive replaced by red).
    let slotted_red = crate_world(|mr| {
        mr.material_slots = vec![Some("m/blue.material.ron".into())];
        mr.material_overrides.emissive = Some(Vec3::X);
    });
    let red = shoot(&mut renderer, &ctx, &slotted_red, &settings, &assets);
    assert!(red[0] > 200 && red[2] < 20, "override on slot: {red:?}");

    // A slot pointing at a file that does not load falls back to the model's material.
    let broken = crate_world(|mr| mr.material_slots = vec![Some("m/nope.material.ron".into())]);
    let fallback = shoot(&mut renderer, &ctx, &broken, &settings, &assets);
    assert!(fallback[2] < 20, "{fallback:?}");
    assert!(
        !renderer.take_errors().is_empty(),
        "missing slot file reported"
    );
}

/// Mesh renderers' resolved draws are reused between frames (`CachedDraws`): what is drawn
/// must still follow every change of the component, the transform, activation and despawning.
#[test]
fn reused_draws_follow_components_transforms_and_activation() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let settings = dark_settings();
    let mut world = cube_world(None);
    let cube = world.find_by_name("Cube").unwrap();
    let glow = |rgb: Vec3| Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: rgb,
        ..Material::default()
    };
    world.get_mut::<MeshRenderer>(cube).unwrap().material = glow(Vec3::X);
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let mut shot = |world: &World| shoot(&mut renderer, &ctx, world, &settings, &assets);
    for _ in 0..2 {
        let red = shot(&world);
        assert!(red[0] > 200 && red[2] < 20, "{red:?}");
    }
    // A component edit is drawn on the next frame.
    world.get_mut::<MeshRenderer>(cube).unwrap().material = glow(Vec3::Z);
    let blue = shot(&world);
    assert!(blue[2] > 200 && blue[0] < 20, "{blue:?}");
    // So is a move (out of the view center), and the way back.
    world
        .insert(cube, Transform::from_translation(Vec3::new(5.0, 0.0, 0.0)))
        .unwrap();
    world.update_global_transforms();
    assert_eq!(shot(&world)[..3], [0, 0, 0], "moved away");
    world.insert(cube, Transform::default()).unwrap();
    world.update_global_transforms();
    assert!(shot(&world)[2] > 200, "back");
    // Hidden, deactivated and despawned entities draw nothing; shown again, they draw.
    world.get_mut::<MeshRenderer>(cube).unwrap().visible = false;
    assert_eq!(shot(&world)[..3], [0, 0, 0], "hidden");
    world.get_mut::<MeshRenderer>(cube).unwrap().visible = true;
    world.set_active(cube, false).unwrap();
    assert_eq!(shot(&world)[..3], [0, 0, 0], "inactive");
    world.set_active(cube, true).unwrap();
    assert!(shot(&world)[2] > 200, "active again");
    world.despawn(cube).unwrap();
    assert_eq!(shot(&world)[..3], [0, 0, 0], "despawned");
}

/// A render scale renders the live view at a fraction (or multiple) of the target's size
/// and resamples it: the picture stays the same apart from resolution, the target keeps its
/// size, and screenshots are not scaled.
#[test]
fn render_scale_resamples_the_live_view() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let settings = dark_settings();
    let world = cube_world(None);
    let cube = world.find_by_name("Cube").unwrap();
    world.get_mut::<MeshRenderer>(cube).unwrap().material = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::X,
        ..Material::default()
    };
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let (w, h) = (96u32, 64u32);
    let live = |renderer: &mut SceneRenderer, scale: f32| {
        renderer.set_render_scale(scale);
        let prepared = renderer.prepare(&ctx, &world, &settings, &assets, camera(), &[], &[], w, h);
        assert_eq!(
            prepared.size(),
            (w, h),
            "the target's size, not the scaled one"
        );
        record_and_read(renderer, &ctx, prepared)
    };
    let native = live(&mut renderer, 1.0);
    let red = |px: &[u8], x: u32, y: u32| px[((y * w + x) * 4) as usize];
    assert!(red(&native, w / 2, h / 2) > 200);
    assert_eq!(red(&native, 2, 2), 0);
    for scale in [0.5, 0.25, 0.75, 1.5, 2.0] {
        let px = live(&mut renderer, scale);
        assert_eq!(px.len(), native.len());
        assert!(red(&px, w / 2, h / 2) > 200, "{scale}: center");
        assert_eq!(red(&px, 2, 2), 0, "{scale}: corner");
        // Only the cube's edges differ (a resolution change).
        let differing = px
            .chunks(4)
            .zip(native.chunks(4))
            .filter(|(a, b)| a[0].abs_diff(b[0]) > 64)
            .count();
        let limit = if scale < 0.5 { 0.12 } else { 0.06 };
        assert!(
            (differing as f32) < (w * h) as f32 * limit,
            "{scale}: {differing} pixels differ"
        );
    }
    // Screenshots ignore the live render scale.
    renderer.set_render_scale(0.25);
    let shot = renderer
        .render_to_rgba(&ctx, &world, &settings, &assets, camera(), &[], &[], w, h)
        .unwrap();
    renderer.set_render_scale(1.0);
    let reference = renderer
        .render_to_rgba(&ctx, &world, &settings, &assets, camera(), &[], &[], w, h)
        .unwrap();
    assert_eq!(shot, reference);
    assert!(renderer.take_errors().is_empty());
}

/// Records a prepared frame into a fresh `width`×`height` texture and reads it back (the
/// path `ember-player` takes with its swapchain image).
fn record_and_read(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    prepared: ember_runtime::render::PreparedScene,
) -> Vec<u8> {
    let (width, height) = prepared.size();
    let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = renderer.record(ctx, prepared, &[], &view);
    let padded = (width * 4).div_ceil(256) * 256;
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("test readback"),
        size: u64::from(padded * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let start = std::time::Instant::now();
    ctx.queue.submit([encoder.finish()]);
    renderer.submitted(start, start.elapsed());
    buffer.map_async(wgpu::MapMode::Read, .., |r| r.unwrap());
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let mapped = buffer.get_mapped_range(..).unwrap();
    mapped
        .chunks(padded as usize)
        .take(height as usize)
        .flat_map(|row| row[..width as usize * 4].to_vec())
        .collect()
}

/// `ember-player` extracts a frame, then prepares and records it on a second thread while
/// the next simulation step changes the world: the frame shows the world as extracted,
/// and can be prepared again for another target size.
#[test]
fn extracted_frames_show_the_world_as_it_was_extracted() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let settings = dark_settings();
    let mut world = cube_world(None);
    let cube = world.find_by_name("Cube").unwrap();
    world.get_mut::<MeshRenderer>(cube).unwrap().material = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::X,
        ..Material::default()
    };
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let center = |px: &[u8], w: usize, h: usize| {
        let i = ((h / 2) * w + w / 2) * 4;
        [px[i], px[i + 1], px[i + 2]]
    };
    for _ in 0..2 {
        let extracted =
            renderer.extract_frame(&ctx, &world, &settings, &assets, camera(), &[], &[]);
        // The simulation moves the cube out of view meanwhile.
        world
            .insert(cube, Transform::from_translation(Vec3::new(5.0, 0.0, 0.0)))
            .unwrap();
        world.update_global_transforms();
        let prepared = renderer.prepare_extracted(&ctx, &extracted, 32, 32);
        let red = center(&record_and_read(&mut renderer, &ctx, prepared), 32, 32);
        assert!(red[0] > 200 && red[2] < 20, "{red:?}");
        // The surface was resized: the same extraction, another size.
        let prepared = renderer.prepare_extracted(&ctx, &extracted, 48, 24);
        let px = record_and_read(&mut renderer, &ctx, prepared);
        assert_eq!(px.len(), 48 * 24 * 4);
        assert!(center(&px, 48, 24)[0] > 200);
        // The next frame shows the cube moved away; then it comes back.
        let prepared =
            renderer.prepare(&ctx, &world, &settings, &assets, camera(), &[], &[], 32, 32);
        assert_eq!(
            center(&record_and_read(&mut renderer, &ctx, prepared), 32, 32),
            [0, 0, 0]
        );
        world.insert(cube, Transform::default()).unwrap();
        world.update_global_transforms();
    }
    assert!(renderer.take_errors().is_empty());
}

#[test]
fn timed_draws_are_named_after_their_meshes() {
    use ember_runtime::core::pak::{PakAssetSource, PakWriter};
    use ember_runtime::render::{instantiate_model, load_model_nodes};
    use ember_runtime::renderer::samples;

    let Some(ctx) = gpu() else {
        return;
    };
    let features = ctx.device.features();
    if !features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES) {
        eprintln!("skipping: no timestamps inside passes");
        return;
    }
    let mut w = PakWriter::new();
    w.add("models/arm.glb", samples::rigged_arm_glb().unwrap())
        .unwrap();
    let assets = PakAssetSource::from_bytes(w.to_bytes()).unwrap();
    let layout = load_model_nodes(&assets, "models/arm.glb").unwrap();
    let mut world = cube_world(None);
    instantiate_model(&mut world, &layout, "models/arm.glb", "Arm");
    world.update_global_transforms();

    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    renderer.request_draw_timing();
    let settings = dark_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 1.0, 6.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    for _ in 0..4 {
        renderer
            .render_to_rgba(&ctx, &world, &settings, &assets, camera, &[], &[], 32, 32)
            .unwrap();
    }
    let draws = renderer.frame_stats().gpu_draws.expect("draw timings");
    let labels: Vec<&str> = draws.iter().map(|d| d.label.as_str()).collect();
    assert!(labels.contains(&"Cube"), "{labels:?}");
    assert!(
        labels.iter().any(|l| l.starts_with("models/arm.glb: ")),
        "{labels:?}"
    );
    for d in &draws {
        assert_eq!(
            renderer.mesh_label(d.mesh).as_deref(),
            Some(d.label.as_str())
        );
    }
}

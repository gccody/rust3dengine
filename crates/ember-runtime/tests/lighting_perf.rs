//! Measured costs of the lighting features on the sandbox scene (ignored: run with
//! `cargo test --release -p ember-runtime --test lighting_perf -- --ignored --nocapture`).
//! The numbers in `docs/renderer.md` come from here.

#![allow(clippy::print_stdout)]

use std::time::{Duration, Instant};

use ember_runtime::core::EntityId;
use ember_runtime::core::assets::FsAssetSource;
use ember_runtime::core::lighting::{AreaLight, LightingQuality};
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::render::{SceneRenderer, game_camera};
use ember_runtime::renderer::{BakeStatus, GpuContext, wgpu};

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;

fn sandbox() -> (FsAssetSource, ember_runtime::core::World, SceneSettings) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    let text = std::fs::read_to_string(dir.join("scenes/main.scene.ron")).unwrap();
    let scene = SceneFile::from_ron(&text).unwrap();
    let mut world = scene.to_world().unwrap();
    world.update_global_transforms();
    (FsAssetSource::new(&dir), world, scene.settings)
}

/// Median wall time of `frames` live frames, each waited for on the GPU.
fn frame_time(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &ember_runtime::core::World,
    settings: &SceneSettings,
    assets: &FsAssetSource,
    view: &wgpu::TextureView,
    frames: usize,
) -> Duration {
    let camera = game_camera(world);
    let mut times = Vec::new();
    for _ in 0..frames {
        let t = Instant::now();
        renderer.render(
            ctx,
            world,
            settings,
            assets,
            camera,
            &[],
            &[],
            &[],
            view,
            WIDTH,
            HEIGHT,
        );
        ctx.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        times.push(t.elapsed());
    }
    times.sort();
    times[times.len() / 2]
}

#[test]
#[ignore = "performance measurement"]
fn lighting_feature_costs() {
    let Ok(ctx) = GpuContext::new_headless() else {
        println!("no GPU adapter");
        return;
    };
    let (assets, world, base) = sandbox();
    // The same scene with its area light casting shadows.
    let (_, shadowed, _) = sandbox();
    let panels: Vec<EntityId> = ember_runtime::render_lighting::gather_area_lights(&shadowed)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert!(!panels.is_empty(), "the sandbox has an area light");
    for id in panels {
        shadowed.get_mut::<AreaLight>(id).unwrap().cast_shadows = true;
    }
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("perf target"),
        size: wgpu::Extent3d {
            width: WIDTH,
            height: HEIGHT,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let mut configs = vec![("all lighting features off".to_string(), base.clone())];
    // Measured on the shadowed world (see below).
    configs.push(("area light shadows".to_string(), base.clone()));
    let shadowed_config = 1;
    for q in LightingQuality::ALL {
        let mut s = base.clone();
        s.environment.volumetric_fog.enabled = true;
        s.environment.volumetric_fog.quality = q;
        configs.push((format!("volumetric fog {}", q.label()), s));
        let mut s = base.clone();
        s.environment.ssr.enabled = true;
        s.environment.ssr.quality = q;
        configs.push((format!("screen-space reflections {}", q.label()), s));
    }
    // Reflections and fog together split the forward pass (the reflection history is
    // taken before the fog); with MSAA that adds a resolve.
    for msaa in [1, 4] {
        let mut s = base.clone();
        s.environment.msaa_samples = msaa;
        configs.push((format!("MSAA {msaa}x"), s.clone()));
        s.environment.volumetric_fog.enabled = true;
        s.environment.ssr.enabled = true;
        configs.push((format!("reflections + fog Medium, MSAA {msaa}x"), s));
    }
    // One renderer per configuration (targets and pipelines stay allocated), measured in
    // interleaved rounds so load changes on the machine hit every configuration alike.
    let mut renderers: Vec<SceneRenderer> = configs
        .iter()
        .enumerate()
        .map(|(i, (_, s))| {
            let w = if i == shadowed_config {
                &shadowed
            } else {
                &world
            };
            let mut r = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
            frame_time(&mut r, &ctx, w, s, &assets, &view, 5);
            r
        })
        .collect();
    let mut best = vec![Duration::MAX; configs.len()];
    for _ in 0..10 {
        for (i, (_, s)) in configs.iter().enumerate() {
            let w = if i == shadowed_config {
                &shadowed
            } else {
                &world
            };
            let t = frame_time(&mut renderers[i], &ctx, w, s, &assets, &view, 10);
            best[i] = best[i].min(t);
        }
    }
    println!("sandbox at {WIDTH}x{HEIGHT}, best of 10 interleaved rounds (median of 10 frames):");
    for ((name, _), t) in configs.iter().zip(&best) {
        println!(
            "{name}: {:.2} ms ({:+.2} ms)",
            t.as_secs_f64() * 1e3,
            (t.as_secs_f64() - best[0].as_secs_f64()) * 1e3
        );
    }

    // Bake steps under the editor's GUI budget.
    let renderer = &mut renderers[0];
    let volume = EntityId(406);
    renderer
        .start_irradiance_bake(&ctx, &world, &base, volume)
        .unwrap();
    let started = Instant::now();
    let mut steps = Vec::new();
    loop {
        let t = Instant::now();
        let status = renderer
            .step_irradiance_bake_within(&ctx, &world, &base, &assets, Duration::from_millis(8))
            .unwrap();
        steps.push(t.elapsed());
        if matches!(status, BakeStatus::Finished(_)) {
            break;
        }
    }
    steps.sort();
    println!(
        "bake of 4x2x4 probes, 2 bounces: {:?} in {} steps, median step {:?}, worst {:?}",
        started.elapsed(),
        steps.len(),
        steps[steps.len() / 2],
        steps[steps.len() - 1]
    );
}

/// Bake time of the TPS demo's level (`projects/tps_demo`, a large level lit by the sun
/// and shadowed point lights): a 6 x 3 x 6 probe sub-volume around the reactor, one
/// bounce, 16² faces. The numbers in `docs/renderer.md` ("Baking") come from here.
#[test]
#[ignore = "performance measurement"]
fn tps_demo_bake_cost() {
    use ember_runtime::core::lighting::IrradianceVolume;
    let Ok(ctx) = GpuContext::new_headless() else {
        println!("no GPU adapter");
        return;
    };
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/tps_demo");
    let text = std::fs::read_to_string(dir.join("scenes/level.scene.ron")).unwrap();
    let scene = SceneFile::from_ron(&text).unwrap();
    let mut world = scene.to_world().unwrap();
    world.update_global_transforms();
    let assets = FsAssetSource::new(&dir);
    let volume = world
        .entities()
        .into_iter()
        .find(|&e| world.get::<IrradianceVolume>(e).is_some())
        .expect("the level has an irradiance volume");
    if let Some(mut v) = world.get_mut::<IrradianceVolume>(volume) {
        v.probe_counts = [6, 3, 6];
        v.bounces = 1;
        v.resolution = 16;
    }
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("perf target"),
        size: wgpu::Extent3d {
            width: 640,
            height: 360,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    // Load the level's meshes and textures first: the bake times only the captures.
    let camera = game_camera(&world);
    for _ in 0..3 {
        renderer.render(
            &ctx,
            &world,
            &scene.settings,
            &assets,
            camera,
            &[],
            &[],
            &[],
            &view,
            640,
            360,
        );
    }
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let mut best = Duration::MAX;
    for _ in 0..3 {
        renderer
            .start_irradiance_bake(&ctx, &world, &scene.settings, volume)
            .unwrap();
        let started = Instant::now();
        loop {
            let status = renderer
                .step_irradiance_bake_within(
                    &ctx,
                    &world,
                    &scene.settings,
                    &assets,
                    Duration::from_millis(50),
                )
                .unwrap();
            if matches!(status, BakeStatus::Finished(_)) {
                break;
            }
        }
        ctx.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        best = best.min(started.elapsed());
    }
    println!(
        "tps_demo bake of 6x3x6 probes, 1 bounce, 16² faces: best of 3 {:.0} ms ({:.2} ms per probe)",
        best.as_secs_f64() * 1e3,
        best.as_secs_f64() * 1e3 / 108.0
    );
}

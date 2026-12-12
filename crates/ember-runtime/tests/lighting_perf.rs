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
use ember_runtime::renderer::glam::Vec3;
use ember_runtime::renderer::{BakeStatus, CameraDesc, GpuContext, wgpu};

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

/// Median wall time of `frames` live frames, each waited for on the GPU, and their median
/// GPU time (the timed passes' sum; `None` without timestamp queries). The wall time is
/// mostly the CPU's on a busy machine; the GPU time shows the cost of shading features.
fn frame_time(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &ember_runtime::core::World,
    settings: &SceneSettings,
    assets: &FsAssetSource,
    view: &wgpu::TextureView,
    camera: CameraDesc,
    frames: usize,
) -> (Duration, Option<f32>) {
    let mut times = Vec::new();
    let mut gpu = Vec::new();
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
        gpu.extend(renderer.frame_stats().gpu_total_ms());
    }
    times.sort();
    gpu.sort_by(f32::total_cmp);
    (times[times.len() / 2], gpu.get(gpu.len() / 2).copied())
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
    // The area light is in the Light Lab, out of the game camera's view: these two look
    // into the lab (filled by its floor and walls), with the light unshadowed and casting
    // shadows (on the shadowed world, see below), and compare with each other.
    configs.push(("Light Lab, area light".to_string(), base.clone()));
    configs.push(("Light Lab, area light shadows".to_string(), base.clone()));
    let (lab_config, shadowed_config) = (1, 2);
    let lab_camera = CameraDesc::look_at(
        Vec3::new(50.0, 1.6, 3.0),
        Vec3::new(50.0, 0.8, -1.5),
        60f32.to_radians(),
        0.1,
        500.0,
    );
    let camera = |i: usize| {
        if i == lab_config || i == shadowed_config {
            lab_camera
        } else {
            game_camera(&world)
        }
    };
    let baseline = |i: usize| {
        if i == shadowed_config { lab_config } else { 0 }
    };
    for q in LightingQuality::ALL {
        let mut s = base.clone();
        s.environment.volumetric_fog.enabled = true;
        s.environment.volumetric_fog.quality = q;
        configs.push((format!("volumetric fog {}", q.label()), s));
        let mut s = base.clone();
        s.environment.ssr.enabled = true;
        s.environment.ssr.quality = q;
        configs.push((format!("screen-space reflections {}", q.label()), s));
        // Screen-space GI replaces the sandbox's SSAO.
        let mut s = base.clone();
        s.environment.ssgi.enabled = true;
        s.environment.ssgi.quality = q;
        configs.push((format!("screen-space GI {}", q.label()), s));
    }
    let mut s = base.clone();
    s.environment.ssao.enabled = false;
    configs.push(("SSAO off".to_string(), s));
    let mut s = base.clone();
    s.environment.ssgi.enabled = true;
    s.environment.ssgi.denoise = false;
    configs.push(("screen-space GI Medium, no denoiser".to_string(), s));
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
            r.set_gpu_timing(ember_runtime::renderer::GpuTiming::On);
            frame_time(&mut r, &ctx, w, s, &assets, &view, camera(i), 5);
            r
        })
        .collect();
    let mut best = vec![Duration::MAX; configs.len()];
    let mut best_gpu = vec![f32::MAX; configs.len()];
    for _ in 0..10 {
        for (i, (_, s)) in configs.iter().enumerate() {
            let w = if i == shadowed_config {
                &shadowed
            } else {
                &world
            };
            let (t, gpu) = frame_time(&mut renderers[i], &ctx, w, s, &assets, &view, camera(i), 10);
            best[i] = best[i].min(t);
            best_gpu[i] = best_gpu[i].min(gpu.unwrap_or(f32::NAN));
        }
    }
    println!("sandbox at {WIDTH}x{HEIGHT}, best of 10 interleaved rounds (median of 10 frames):");
    println!("(differences from all features off; the shadows' from the Light Lab's)");
    for (i, (name, _)) in configs.iter().enumerate() {
        let b = baseline(i);
        // The ambient occlusion and GI group of the last frame (SSAO or SSGI alone).
        let ao_gi = renderers[i]
            .frame_stats()
            .gpu_passes
            .as_ref()
            .and_then(|p| p.get(2).map(|t| t.ms))
            .unwrap_or(f32::NAN);
        println!(
            "{name}: {:.2} ms ({:+.2} ms), GPU {:.2} ms ({:+.2} ms), AO & GI group {ao_gi:.3} ms",
            best[i].as_secs_f64() * 1e3,
            (best[i].as_secs_f64() - best[b].as_secs_f64()) * 1e3,
            best_gpu[i],
            best_gpu[i] - best_gpu[b]
        );
    }
    let tiles = renderers[shadowed_config]
        .frame_stats()
        .local_shadow_tiles
        .len()
        .saturating_sub(renderers[lab_config].frame_stats().local_shadow_tiles.len());
    assert!(tiles > 0, "the area light casts shadows");
    println!("area light shadow tiles: {tiles}");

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

/// Dynamic GI on the TPS demo's level (`projects/tps_demo`): its 24 x 10 x 24 volume
/// switched to `Realtime`; the time its surface captures take, frame times at 1280 x 720
/// with 0 (static) to all probes relit per frame (with no surface refresh, then with the
/// default one per frame), then the time of a whole relight (`OnLightChange` after a lamp
/// changed). The numbers in `docs/renderer.md` ("Performance") come from here.
#[test]
#[ignore = "performance measurement"]
fn tps_demo_dynamic_gi_cost() {
    use ember_runtime::core::PointLight;
    use ember_runtime::core::lighting::{
        GiUpdate, IrradianceVolume, MAX_RELIGHT_PROBES_PER_FRAME, MAX_SURFACE_CAPTURES_PER_FRAME,
        irradiance_surfaces_path,
    };
    use ember_runtime::render_lighting::load_volume;
    let Ok(ctx) = GpuContext::new_headless() else {
        println!("no GPU adapter");
        return;
    };
    let (w, h) = (1280, 720);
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
    world.get_mut::<IrradianceVolume>(volume).unwrap().update = GiUpdate::Realtime;
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("perf target"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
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
    let camera = game_camera(&world);
    // One frame: CPU time of the render call, and the wall time once the GPU is done.
    let frame =
        |renderer: &mut SceneRenderer, world: &ember_runtime::core::World, s: &SceneSettings| {
            let t = Instant::now();
            renderer.render(&ctx, world, s, &assets, camera, &[], &[], &[], &view, w, h);
            let cpu = t.elapsed();
            ctx.device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            (cpu, t.elapsed())
        };
    let median = |mut v: Vec<Duration>| {
        v.sort();
        v[v.len() / 2].as_secs_f64() * 1e3
    };
    println!("tps_demo at {w}x{h}, volume Realtime (median of 60 frames, waited for):");
    // Warm-up: every usable probe captures its surfaces.
    let mut s = scene.settings.clone();
    s.environment.dynamic_gi.probes_per_frame = 0;
    s.environment.dynamic_gi.captures_per_frame = MAX_SURFACE_CAPTURES_PER_FRAME;
    let started = Instant::now();
    let mut frames = 0;
    while !renderer.irradiance_relight_warm(volume) && frames < 100_000 {
        frame(&mut renderer, &world, &s);
        frames += 1;
    }
    println!(
        "  surface captures at {MAX_SURFACE_CAPTURES_PER_FRAME} per frame: {frames} frames, {:.0} ms",
        started.elapsed().as_secs_f64() * 1e3
    );
    println!(
        "  irradiance volume GPU memory: {:.1} MB",
        renderer.irradiance_volume_memory() as f64 / 1e6
    );
    let all = [0, 1, 4, 16, 256, 1024, 4096];
    for (captures, probe_counts) in [(0, &all[..]), (1, &all[..]), (4, &[0][..]), (16, &[0][..])] {
        for &probes in probe_counts {
            let mut s = scene.settings.clone();
            s.environment.dynamic_gi.probes_per_frame = probes;
            s.environment.dynamic_gi.captures_per_frame = captures;
            for _ in 0..20 {
                frame(&mut renderer, &world, &s);
            }
            let (cpu, wall): (Vec<_>, Vec<_>) =
                (0..60).map(|_| frame(&mut renderer, &world, &s)).unzip();
            println!(
                "  {probes:>4} probes, {captures:>2} surface captures per frame: CPU {:.2} ms, frame {:.2} ms",
                median(cpu),
                median(wall)
            );
        }
    }
    // A whole relight: a lamp dims, the volume relights every usable probe over its
    // bounces, at the default budget and at the largest.
    world.get_mut::<IrradianceVolume>(volume).unwrap().update = GiUpdate::OnLightChange;
    let lamp = world
        .entities()
        .into_iter()
        .find(|&e| world.get::<PointLight>(e).is_some())
        .expect("the level has point lights");
    for probes in [
        scene.settings.environment.dynamic_gi.probes_per_frame,
        MAX_RELIGHT_PROBES_PER_FRAME,
    ] {
        let mut s = scene.settings.clone();
        s.environment.dynamic_gi.probes_per_frame = probes;
        for _ in 0..3 {
            frame(&mut renderer, &world, &s);
        }
        world.get_mut::<PointLight>(lamp).unwrap().intensity *= 0.5;
        let started = Instant::now();
        let mut frames = 0;
        let mut cpu = Duration::ZERO;
        loop {
            cpu += frame(&mut renderer, &world, &s).0;
            frames += 1;
            if !renderer.irradiance_relight_due(volume) || frames > 100_000 {
                break;
            }
        }
        println!(
            "  whole relight at {probes} probes per frame: {frames} frames, {:.1} ms ({:.1} ms of render calls)",
            started.elapsed().as_secs_f64() * 1e3,
            cpu.as_secs_f64() * 1e3
        );
    }
    // The surfaces saved with a bake: a fresh renderer loads them with the volume instead
    // of capturing every probe (the level's assets are loaded first, by static frames).
    let mut surfaces = renderer
        .read_dynamic_irradiance_surfaces(&ctx, volume)
        .expect("every probe is captured");
    let data_path = world
        .get::<IrradianceVolume>(volume)
        .and_then(|v| v.data.clone())
        .expect("the level's volume is baked");
    surfaces.irradiance_hash = load_volume(&assets, &data_path).unwrap().fingerprint();
    let bytes = surfaces.to_bytes();
    let with_surfaces = WithFile {
        inner: &assets,
        path: irradiance_surfaces_path(&data_path),
        bytes: bytes.clone(),
    };
    let mut fresh = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    world.get_mut::<IrradianceVolume>(volume).unwrap().update = GiUpdate::Static;
    let s = scene.settings.clone();
    for _ in 0..3 {
        fresh.render(
            &ctx,
            &world,
            &s,
            &with_surfaces,
            camera,
            &[],
            &[],
            &[],
            &view,
            w,
            h,
        );
    }
    world.get_mut::<IrradianceVolume>(volume).unwrap().update = GiUpdate::OnLightChange;
    let started = Instant::now();
    fresh.render(
        &ctx,
        &world,
        &s,
        &with_surfaces,
        camera,
        &[],
        &[],
        &[],
        &view,
        w,
        h,
    );
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert!(
        fresh.irradiance_relight_warm(volume),
        "{:?}",
        fresh.take_errors()
    );
    println!(
        "  saved surfaces ({:.1} MB, {} probes at {}²): ready on the first frame, {:.0} ms",
        bytes.len() as f64 / 1e6,
        surfaces.probes.len(),
        surfaces.size,
        started.elapsed().as_secs_f64() * 1e3
    );
}

/// The dynamic GI quality presets (`LightingQuality::dynamic_gi` and `dynamic_volume`) on
/// the TPS demo's level: its volume with each preset's bounces, capture size and update
/// mode and the scene at each preset's budget; median frame times at 1280 x 720 (Medium
/// and High relighting and refreshing surfaces all the time, Low idle until a light
/// changes), each interleaved with a frame without relights, and the frames and time a
/// whole relight takes after a lamp changed (`OnLightChange`). The table in `docs/renderer.md` ("Dynamic GI
/// quality") comes from here.
#[test]
#[ignore = "performance measurement"]
fn tps_demo_dynamic_gi_presets() {
    use ember_runtime::core::PointLight;
    use ember_runtime::core::lighting::{
        GiUpdate, IrradianceVolume, MAX_SURFACE_CAPTURES_PER_FRAME,
    };
    let Ok(ctx) = GpuContext::new_headless() else {
        println!("no GPU adapter");
        return;
    };
    let (w, h) = (1280, 720);
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/tps_demo");
    let text = std::fs::read_to_string(dir.join("scenes/level.scene.ron")).unwrap();
    let scene = SceneFile::from_ron(&text).unwrap();
    let assets = FsAssetSource::new(&dir);
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("perf target"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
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
    println!("tps_demo at {w}x{h}, dynamic GI presets (median of 60 frames, waited for):");
    for q in LightingQuality::ALL {
        let mut world = scene.to_world().unwrap();
        world.update_global_transforms();
        let volume = world
            .entities()
            .into_iter()
            .find(|&e| world.get::<IrradianceVolume>(e).is_some())
            .expect("the level has an irradiance volume");
        {
            let preset = q.dynamic_volume();
            let mut v = world.get_mut::<IrradianceVolume>(volume).unwrap();
            v.update = GiUpdate::Realtime;
            v.bounces = preset.bounces;
            v.resolution = preset.resolution;
        }
        let camera = game_camera(&world);
        let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let frame = |renderer: &mut SceneRenderer,
                     world: &ember_runtime::core::World,
                     s: &SceneSettings| {
            let t = Instant::now();
            renderer.render(&ctx, world, s, &assets, camera, &[], &[], &[], &view, w, h);
            let cpu = t.elapsed();
            ctx.device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            (cpu, t.elapsed())
        };
        let median = |mut v: Vec<Duration>| {
            v.sort();
            v[v.len() / 2].as_secs_f64() * 1e3
        };
        // Every probe captures first (at the largest budget, not timed here).
        let mut warm = scene.settings.clone();
        warm.environment.dynamic_gi.probes_per_frame = 0;
        warm.environment.dynamic_gi.captures_per_frame = MAX_SURFACE_CAPTURES_PER_FRAME;
        let mut frames = 0;
        while !renderer.irradiance_relight_warm(volume) && frames < 100_000 {
            frame(&mut renderer, &world, &warm);
            frames += 1;
        }
        world.get_mut::<IrradianceVolume>(volume).unwrap().update = q.dynamic_volume().update;
        let mut s = scene.settings.clone();
        s.environment.dynamic_gi = q.dynamic_gi();
        // Interleaved with the same frames without relights or refreshes (the machine's
        // load drifts; the difference is the preset's cost).
        let mut still = s.clone();
        still.environment.dynamic_gi.probes_per_frame = 0;
        still.environment.dynamic_gi.captures_per_frame = 0;
        for _ in 0..20 {
            frame(&mut renderer, &world, &s);
        }
        let (mut cpu, mut wall, mut base) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..60 {
            base.push(frame(&mut renderer, &world, &still).1);
            let (c, t) = frame(&mut renderer, &world, &s);
            cpu.push(c);
            wall.push(t);
        }
        // A whole relight after a lamp changed.
        world.get_mut::<IrradianceVolume>(volume).unwrap().update = GiUpdate::OnLightChange;
        for _ in 0..3 {
            frame(&mut renderer, &world, &s);
        }
        let lamp = world
            .entities()
            .into_iter()
            .find(|&e| world.get::<PointLight>(e).is_some())
            .expect("the level has point lights");
        world.get_mut::<PointLight>(lamp).unwrap().intensity *= 0.5;
        let started = Instant::now();
        let mut relight_frames = 0;
        loop {
            frame(&mut renderer, &world, &s);
            relight_frames += 1;
            if !renderer.irradiance_relight_due(volume) || relight_frames > 100_000 {
                break;
            }
        }
        println!(
            "  {:<6} ({} bounces, {}², {} probes / {} captures per frame): CPU {:.2} ms, frame {:.2} ms (without relights {:.2} ms); whole relight {} frames, {:.0} ms; capture warm-up {frames} frames",
            q.label(),
            q.dynamic_volume().bounces,
            q.dynamic_volume().resolution.min(16),
            q.dynamic_gi().probes_per_frame,
            q.dynamic_gi().captures_per_frame,
            median(cpu),
            median(wall),
            median(base),
            relight_frames,
            started.elapsed().as_secs_f64() * 1e3,
        );
    }
}

/// Realtime reflection probes on the TPS demo's level (`projects/tps_demo`): its three
/// probes (inactive in the shipped level) switched on and to `Realtime` (six faces per frame each), frame times at 1280 x 720 with
/// a face budget of 0 (no refresh) and 6, 12 and 18 faces per frame. The difference per
/// face is what a face of a realtime probe costs. The numbers in `docs/renderer.md`
/// ("Reflection probes") come from here.
#[test]
#[ignore = "performance measurement"]
fn tps_demo_probe_face_cost() {
    use ember_runtime::core::render_features::{ProbeUpdate, ReflectionProbe};
    let Ok(ctx) = GpuContext::new_headless() else {
        println!("no GPU adapter");
        return;
    };
    let (w, h) = (1280, 720);
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/tps_demo");
    let text = std::fs::read_to_string(dir.join("scenes/level.scene.ron")).unwrap();
    let scene = SceneFile::from_ron(&text).unwrap();
    let mut world = scene.to_world().unwrap();
    world.update_global_transforms();
    let assets = FsAssetSource::new(&dir);
    let probes: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter(|&e| world.get::<ReflectionProbe>(e).is_some())
        .collect();
    assert!(!probes.is_empty(), "the level has reflection probes");
    // The level ships them switched off (their group is inactive).
    for &p in &probes {
        if let Some(parent) = world.parent(p) {
            world.set_active(parent, true).unwrap();
        }
    }
    for &p in &probes {
        let mut probe = world.get_mut::<ReflectionProbe>(p).unwrap();
        probe.update = ProbeUpdate::Realtime;
        probe.faces_per_frame = 6;
    }
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("perf target"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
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
    let camera = game_camera(&world);
    let mut frame = |s: &SceneSettings| {
        let t = Instant::now();
        renderer.render(&ctx, &world, s, &assets, camera, &[], &[], &[], &view, w, h);
        let cpu = t.elapsed();
        ctx.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        (cpu, t.elapsed())
    };
    let median = |mut v: Vec<Duration>| {
        v.sort();
        v[v.len() / 2].as_secs_f64() * 1e3
    };
    println!(
        "tps_demo at {w}x{h}, {} probes Realtime (median of 60 frames, waited for):",
        probes.len()
    );
    // Loads the level and captures every probe once.
    let mut s = scene.settings.clone();
    s.environment.reflection_probes.face_budget = 24;
    for _ in 0..30 {
        frame(&s);
    }
    let mut base = None;
    for budget in [0, 6, 12, 18] {
        let mut s = scene.settings.clone();
        s.environment.reflection_probes.face_budget = budget;
        for _ in 0..20 {
            frame(&s);
        }
        let (cpu, wall): (Vec<_>, Vec<_>) = (0..60).map(|_| frame(&s)).unzip();
        let (cpu, wall) = (median(cpu), median(wall));
        let per_face = base.map_or(String::new(), |(c, f): (f64, f64)| {
            format!(
                " (per face: CPU {:.2} ms, frame {:.2} ms)",
                (cpu - c) / f64::from(budget),
                (wall - f) / f64::from(budget)
            )
        });
        println!("  {budget:>2} faces per frame: CPU {cpu:.2} ms, frame {wall:.2} ms{per_face}");
        if budget == 0 {
            base = Some((cpu, wall));
        }
    }
}

/// An asset source with one more file than `inner` (in memory).
#[derive(Debug)]
struct WithFile<'a> {
    inner: &'a FsAssetSource,
    path: String,
    bytes: Vec<u8>,
}

impl ember_runtime::core::assets::AssetSource for WithFile<'_> {
    fn read(&self, path: &str) -> Result<Vec<u8>, ember_runtime::core::assets::AssetError> {
        if path == self.path {
            Ok(self.bytes.clone())
        } else {
            self.inner.read(path)
        }
    }

    fn exists(&self, path: &str) -> bool {
        path == self.path || self.inner.exists(path)
    }

    fn list(&self) -> Vec<String> {
        let mut all = self.inner.list();
        all.push(self.path.clone());
        all.sort();
        all
    }

    fn modified(&self, path: &str) -> Option<std::time::SystemTime> {
        self.inner.modified(path)
    }

    fn file_path(&self, path: &str) -> Option<std::path::PathBuf> {
        (path != self.path)
            .then(|| self.inner.file_path(path))
            .flatten()
    }

    fn size(&self, path: &str) -> Option<u64> {
        if path == self.path {
            Some(self.bytes.len() as u64)
        } else {
            self.inner.size(path)
        }
    }
}

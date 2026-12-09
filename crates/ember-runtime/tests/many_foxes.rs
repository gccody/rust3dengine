//! Plays the Ember port of Bevy's `many_foxes` stress test
//! (`projects/many_foxes`) headless: 1000 skinned foxes spawn in Bevy's
//! concentric rings, play the "Run" clip out of phase, the rings turn in
//! alternating directions at 2 m/s, the keyboard controls pause, speed up and
//! switch the clip, and the benchmark scene records its frames and quits.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::animation::Animator;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{EulerRot, Quat, Vec3};
use ember_runtime::core::input::Key;
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::{EntityId, Transform};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn start_scene(scene: &str) -> Simulation {
    let mut sim = load_scene(scene);
    sim.start();
    sim
}

/// The scene loaded but not started (its scripts have not run).
fn load_scene(scene: &str) -> Simulation {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/many_foxes");
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let diags = runtime.check_all(assets.as_ref());
    assert!(diags.is_empty(), "{diags:?}");
    Simulation::from_scene_path(scene, assets, Audio::silent(), &manifest.simulation).unwrap()
}

fn named(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity `{name}`"))
}

/// The ring entities, innermost first.
fn rings(sim: &Simulation) -> Vec<EntityId> {
    (0..)
        .map_while(|i| sim.state.world.find_by_name(&format!("Ring {i}")))
        .collect()
}

/// Every fox (entity with an animator), ascending ids.
fn foxes(sim: &Simulation) -> Vec<EntityId> {
    let world = &sim.state.world;
    world
        .entities()
        .into_iter()
        .filter(|e| world.get::<Animator>(*e).is_some())
        .collect()
}

fn yaw(sim: &Simulation, e: EntityId) -> f32 {
    let r = sim.state.world.get::<Transform>(e).unwrap().rotation;
    r.to_euler(EulerRot::YXZ).0
}

/// Local rotations of every bone the fox's animator drives.
fn pose(sim: &Simulation, fox: EntityId) -> Vec<Quat> {
    let world = &sim.state.world;
    let nodes = world.get::<Animator>(fox).unwrap().nodes.clone();
    nodes
        .iter()
        .filter_map(|n| world.get::<Transform>(*n).map(|t| t.rotation))
        .collect()
}

fn pose_distance(a: &[Quat], b: &[Quat]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| 1.0 - x.dot(*y).abs())
        .sum::<f32>()
}

fn tap(sim: &mut Simulation, key: Key) {
    sim.state.input.press_key(key);
    sim.step_frames(1, DT);
    sim.state.input.release_key(key);
    sim.step_frames(1, DT);
}

fn assert_clean(sim: &Simulation) {
    let log: Vec<String> = sim
        .state
        .log
        .entries()
        .map(|e| format!("{:?} [{}] {}", e.level, e.source, e.message))
        .collect();
    assert!(
        !sim.state
            .log
            .entries()
            .any(|e| matches!(e.level, LogLevel::Error | LogLevel::Warn)),
        "{log:#?}"
    );
}

#[test]
fn a_thousand_foxes_run_in_bevys_rings() {
    let mut sim = load_scene("scenes/main.scene.ron");
    // The script sets the shadow reach from the crowd's radius.
    sim.state.settings.environment.shadows.max_distance = 1.0;
    sim.start();
    sim.step_frames(1, DT);
    let rings = rings(&sim);
    let foxes = foxes(&sim);
    // Bevy's layout: rings every 2 m holding floor(2πr / 2) foxes each, the
    // last one partly filled.
    assert_eq!(foxes.len(), 1000);
    assert_eq!(rings.len(), 18);
    let world = &sim.state.world;
    for (i, ring) in rings.iter().enumerate() {
        let radius = 2.0 * (i as f32 + 1.0);
        let children: Vec<EntityId> = world
            .children(*ring)
            .into_iter()
            .filter(|c| world.get::<Animator>(*c).is_some())
            .collect();
        let full = (std::f32::consts::TAU * radius / 2.0) as usize;
        if i + 1 < rings.len() {
            assert_eq!(children.len(), full, "ring {i}");
        } else {
            assert_eq!(children.len(), 1000 - 952, "the last ring holds the rest");
        }
        for c in children {
            let t = world.get::<Transform>(c).unwrap();
            let r = t.translation.length();
            assert!((r - radius).abs() < 1e-3, "fox on ring {i} at {r} m");
            assert!((t.scale - Vec3::splat(0.01)).length() < 1e-6);
        }
    }
    // The camera looks at the rings from Bevy's spot (radius 38 after the
    // last ring).
    let cam = world.get::<Transform>(named(&sim, "Camera")).unwrap();
    assert!((cam.translation - Vec3::new(38.0, 15.2, 45.6)).length() < 1e-3);
    // Bevy's cascades reach 2.8 times that radius.
    let reach = sim.state.settings.environment.shadows.max_distance;
    assert!((reach - 106.4).abs() < 1e-3, "shadow distance {reach}");
    assert_clean(&sim);
}

#[test]
fn rings_turn_and_foxes_run_out_of_phase() {
    let mut sim = start_scene("scenes/main.scene.ron");
    sim.step_frames(1, DT);
    let rings = rings(&sim);
    let foxes = foxes(&sim);
    let before: Vec<f32> = rings.iter().map(|r| yaw(&sim, *r)).collect();
    let pose_a = pose(&sim, foxes[0]);
    sim.step_frames(30, DT);
    // 2 m/s along the circumference: ω = 2 / r, alternating directions.
    for (i, ring) in rings.iter().enumerate() {
        let radius = 2.0 * (i as f32 + 1.0);
        let turned = yaw(&sim, *ring) - before[i];
        let expected = 2.0 / radius * 0.5 * if i % 2 == 0 { 1.0 } else { -1.0 };
        assert!(
            (turned - expected).abs() < 1e-3,
            "ring {i} turned {turned}, expected {expected}"
        );
    }
    // The clip plays: the bones move.
    assert!(pose_distance(&pose_a, &pose(&sim, foxes[0])) > 1e-3);
    // Not in sync: neighbours start 0.1 s apart in the clip.
    assert!(pose_distance(&pose(&sim, foxes[0]), &pose(&sim, foxes[1])) > 1e-3);
    assert_clean(&sim);
}

#[test]
fn the_keyboard_pauses_and_switches_clips() {
    let mut sim = start_scene("scenes/main.scene.ron");
    sim.step_frames(1, DT);
    let ring = rings(&sim)[0];
    let fox = foxes(&sim)[0];
    tap(&mut sim, Key::Space);
    let (yaw0, pose0) = (yaw(&sim, ring), pose(&sim, fox));
    sim.step_frames(20, DT);
    assert!((yaw(&sim, ring) - yaw0).abs() < 1e-6, "paused rings stand");
    assert!(
        pose_distance(&pose0, &pose(&sim, fox)) < 1e-6,
        "paused clip"
    );
    tap(&mut sim, Key::Space);
    sim.step_frames(5, DT);
    assert!((yaw(&sim, ring) - yaw0).abs() > 1e-3, "running again");

    let runner = named(&sim, "Foxes");
    assert_eq!(
        sim.state.script_export(runner, "playing"),
        Some(Value::Str("Run".into()))
    );
    tap(&mut sim, Key::Enter);
    assert_eq!(
        sim.state.script_export(runner, "playing"),
        Some(Value::Str("Walk".into()))
    );
    assert_clean(&sim);
}

#[test]
fn the_benchmark_records_frames_and_quits() {
    let mut sim = start_scene("scenes/benchmark.scene.ron");
    let runner = named(&sim, "Foxes");
    sim.state
        .set_script_export(runner, "bench_frames", Value::Int(30))
        .unwrap();
    sim.state
        .set_script_export(runner, "warmup_frames", Value::Int(5))
        .unwrap();
    let mut quit = false;
    for _ in 0..100 {
        sim.step_frames(1, DT);
        if sim.state.quit_requested {
            quit = true;
            break;
        }
    }
    assert!(quit, "the benchmark quits when done");
    assert!(
        sim.state.log.entries().any(|e| e
            .message
            .starts_with("BENCH ember test=many_foxes/1000 frames=30 ")),
        "prints the result"
    );
    assert_clean(&sim);
}

/// Where a large crowd's simulation time goes, without a GPU or a window: 5000 foxes
/// (`FOXES` overrides the count) step 300 frames of 1/120 s after a warm-up, and the
/// profiler's summary is printed (animation scheduling, sampling and pose writes, the
/// transform pass, physics sync). Run in release:
/// `cargo test --release -p ember-runtime --test many_foxes -- --ignored --nocapture`.
/// The player's own profile (`EMBER_PROFILE`, see `docs/profiling.md`) adds extraction and
/// the render thread.
#[test]
#[ignore = "performance measurement; run in release"]
fn crowd_simulation_profile() {
    use ember_runtime::core::profiler;
    use ember_runtime::core::{FieldValue, Script};
    let mut sim = load_scene("scenes/main.scene.ron");
    let count = std::env::var("FOXES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000);
    let runner = named(&sim, "Foxes");
    sim.state
        .world
        .get_mut::<Script>(runner)
        .unwrap()
        .fields
        .insert("count".into(), FieldValue::Int(count));
    sim.start();
    sim.step_frames(60, DT);
    assert_eq!(foxes(&sim).len(), count as usize);
    profiler::start(300);
    for _ in 0..300 {
        sim.step_frames(1, 1.0 / 120.0);
        profiler::end_frame();
    }
    let capture = profiler::stop().unwrap();
    eprintln!("{count} foxes:\n{}", capture.summary_text());
    assert_clean(&sim);
}

/// What a large crowd costs the renderer, without a window: 5000 foxes (`FOXES` overrides
/// the count) are extracted, prepared (culling, batching, uploads), recorded and submitted
/// at 1920×1080 every frame for 300 frames after a warm-up, one after the other with the
/// simulation (the player overlaps them), and the profiler's summary is printed (the
/// extraction's skin palettes, renderables and draws; the renderer's draw collection,
/// shadow batches and uploads). Run in release:
/// `cargo test --release -p ember-runtime --test many_foxes -- --ignored --nocapture crowd_render`.
/// Skips without a GPU.
#[test]
#[ignore = "performance measurement; run in release"]
fn crowd_render_profile() {
    use ember_runtime::core::profiler;
    use ember_runtime::core::{FieldValue, Script};
    use ember_runtime::render::SceneRenderer;
    use ember_runtime::renderer::{GpuContext, wgpu};
    let ctx = match GpuContext::new_headless() {
        Ok(ctx) => ctx,
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            return;
        }
    };
    let mut sim = load_scene("scenes/main.scene.ron");
    let count = std::env::var("FOXES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000);
    let runner = named(&sim, "Foxes");
    sim.state
        .world
        .get_mut::<Script>(runner)
        .unwrap()
        .fields
        .insert("count".into(), FieldValue::Int(count));
    sim.start();
    sim.step_frames(60, DT);
    assert_eq!(foxes(&sim).len(), count as usize);
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut renderer = SceneRenderer::new(&ctx, format).unwrap();
    let (width, height) = (1920, 1080);
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("crowd target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut frame = |sim: &mut Simulation| {
        sim.step_frames(1, 1.0 / 120.0);
        let state = &sim.state;
        let camera = ember_runtime::render::game_camera(&state.world);
        let extracted = renderer.extract_frame(
            &ctx,
            &state.world,
            &state.settings,
            state.assets.as_ref(),
            camera,
            &[],
            &[],
        );
        let prepared = {
            let _render = profiler::scope("render");
            renderer.prepare_extracted(&ctx, &extracted, width, height)
        };
        let encoder = renderer.record(&ctx, prepared, &[], &view);
        let start = std::time::Instant::now();
        ctx.queue.submit([encoder.finish()]);
        renderer.submitted(start, start.elapsed());
        ctx.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
    };
    for _ in 0..30 {
        frame(&mut sim);
    }
    profiler::start(300);
    for _ in 0..300 {
        frame(&mut sim);
        profiler::end_frame();
    }
    let capture = profiler::stop().unwrap();
    eprintln!("{count} foxes:\n{}", capture.summary_text());
    assert_clean(&sim);
}

//! GPU-simulated particle emitters from the world to pixels: the compute path draws what
//! the CPU path draws, two renderers of one world (the editor's quad view) both see every
//! particle, clearing empties the pool and pools of removed emitters are freed. One test
//! (wgpu in parallel test threads can hang some drivers at teardown); it skips without an
//! adapter. The ignored `gpu_particle_costs` measures CPU against GPU simulation:
//! `cargo test --release -p ember-runtime --test gpu_particles -- --ignored --nocapture`.

use std::time::Instant;

use ember_runtime::core::assets::FsAssetSource;
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::particles::{
    EmitterShape, FloatRange, ParticleBlend, ParticleCurve, ParticleEmitter,
};
use ember_runtime::core::scene::{SceneSettings, Tonemapping};
use ember_runtime::core::{EntityId, Transform, World};
use ember_runtime::particles::{self, ParticleSystem};
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, GpuContext, wgpu};

const SIZE: u32 = 96;
const DT: f64 = 1.0 / 60.0;

fn settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.ibl_intensity = 0.0;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.fxaa = false;
    env.tonemapping = Tonemapping::None;
    s
}

/// A red additive cloud: a sphere of particles drifting out, shrinking, under gravity.
fn emitter(gpu: bool) -> ParticleEmitter {
    ParticleEmitter {
        gpu,
        rate: 400.0,
        max_particles: 2000,
        lifetime: FloatRange::constant(1.5),
        speed: FloatRange { min: 0.2, max: 0.6 },
        size: FloatRange::constant(0.25),
        color: Vec4::new(0.6, 0.05, 0.02, 1.0),
        blend: ParticleBlend::Additive,
        shape: EmitterShape::Sphere {
            radius: 1.0,
            surface: false,
        },
        gravity: Vec3::new(0.0, -0.5, 0.0),
        drag: 0.3,
        size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.4)]),
        seed: 7,
        ..ParticleEmitter::default()
    }
}

fn world_with(e: ParticleEmitter) -> (World, EntityId) {
    let mut w = World::new();
    let id = w.spawn_named("Emitter");
    w.insert(id, Transform::default()).unwrap();
    w.insert(id, e).unwrap();
    w.update_global_transforms();
    (w, id)
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 0.0, 6.0), Vec3::ZERO, 0.9, 0.1, 50.0)
}

fn shoot(
    r: &mut SceneRenderer,
    ctx: &GpuContext,
    w: &World,
    assets: &FsAssetSource,
    size: (u32, u32),
) -> Vec<u8> {
    r.render_to_rgba(
        ctx,
        w,
        &settings(),
        assets,
        camera(),
        &[],
        &[],
        size.0,
        size.1,
    )
    .unwrap()
}

/// Pixels brighter than black, and the summed red channel.
fn coverage(img: &[u8]) -> (usize, u64) {
    let lit = img.as_chunks::<4>().0.iter().filter(|p| p[0] > 8).count();
    let red = img.as_chunks::<4>().0.iter().map(|p| u64::from(p[0])).sum();
    (lit, red)
}

#[test]
fn gpu_emitters_draw_what_the_cpu_draws() {
    let ctx = match GpuContext::new_headless() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            return;
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let size = (SIZE, SIZE);

    // The same effect simulated on the CPU and on the GPU, every frame drawn; the GPU world
    // is drawn by two renderers (the second joins at the start like the quad view).
    let (mut cpu_w, cpu_id) = world_with(emitter(false));
    let (mut gpu_w, gpu_id) = world_with(emitter(true));
    let mut cpu_sys = ParticleSystem::new();
    let mut gpu_sys = ParticleSystem::new();
    gpu_sys.set_gpu(true);
    let mut cpu_r = SceneRenderer::new(&ctx, format).unwrap();
    let mut gpu_r = SceneRenderer::new(&ctx, format).unwrap();
    let mut second = SceneRenderer::new(&ctx, format).unwrap();
    let (mut cpu_img, mut gpu_img, mut second_img) = (Vec::new(), Vec::new(), Vec::new());
    for frame in 0..90 {
        cpu_sys.update(&mut cpu_w, DT, DT);
        gpu_sys.update(&mut gpu_w, DT, DT);
        cpu_img = shoot(&mut cpu_r, &ctx, &cpu_w, &assets, size);
        gpu_img = shoot(&mut gpu_r, &ctx, &gpu_w, &assets, size);
        // The second view skips every other frame (a pane drawn at half rate).
        if frame % 2 == 1 {
            second_img = shoot(&mut second, &ctx, &gpu_w, &assets, size);
        }
    }
    let state = gpu_w.get::<particles::ParticleState>(gpu_id).unwrap();
    assert!(state.on_gpu());
    let live = state.live_count();
    drop(state);
    assert_eq!(live, 600, "1.5 s of 400 per second");
    assert_eq!(particles::status(&cpu_w, cpu_id).1, live);
    assert_eq!(gpu_r.gpu_particle_pool_count(), 1);
    assert_eq!(cpu_r.gpu_particle_pool_count(), 0);
    let slots = gpu_r.drawn_gpu_particle_slots();
    assert!(
        (live..=live + 8).contains(&slots),
        "{slots} slots for {live}"
    );
    assert!(cpu_r.drawn_particle_count() >= live);

    let (cpu_lit, cpu_red) = coverage(&cpu_img);
    let (gpu_lit, gpu_red) = coverage(&gpu_img);
    assert!(cpu_lit > 500, "the cloud covers the view: {cpu_lit}");
    let close =
        |a: u64, b: u64, tolerance: f64| (a as f64 - b as f64).abs() <= b as f64 * tolerance;
    assert!(
        close(gpu_lit as u64, cpu_lit as u64, 0.03),
        "lit pixels: GPU {gpu_lit}, CPU {cpu_lit}"
    );
    assert!(
        close(gpu_red, cpu_red, 0.03),
        "brightness: GPU {gpu_red}, CPU {cpu_red}"
    );
    let diff: u64 = gpu_img
        .iter()
        .zip(&cpu_img)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    let mean = diff as f64 / gpu_img.len() as f64;
    assert!(mean < 1.5, "mean difference {mean:.3} per channel");

    // The half-rate view drew the same frame as the main one.
    let (second_lit, second_red) = coverage(&second_img);
    assert!(
        close(second_lit as u64, gpu_lit as u64, 0.01) && close(second_red, gpu_red, 0.01),
        "second view: {second_lit}/{second_red} against {gpu_lit}/{gpu_red}"
    );

    // Clearing empties the pool on the next frame.
    particles::clear(&mut gpu_w, gpu_id).unwrap();
    let img = shoot(&mut gpu_r, &ctx, &gpu_w, &assets, size);
    assert_eq!(coverage(&img).0, 0, "cleared");
    assert_eq!(gpu_r.drawn_gpu_particle_slots(), 0);
    // Emission continues into the emptied pool.
    for _ in 0..10 {
        gpu_sys.update(&mut gpu_w, DT, DT);
        shoot(&mut gpu_r, &ctx, &gpu_w, &assets, size);
    }
    let live = particles::status(&gpu_w, gpu_id).1;
    assert!((60..=72).contains(&live), "{live}");
    assert_eq!(gpu_r.drawn_gpu_particle_slots(), live);

    // A removed emitter's pool is freed after a grace period.
    gpu_w.despawn(gpu_id).unwrap();
    for _ in 0..=ember_runtime::renderer::gpu_particles::GPU_POOL_GRACE_FRAMES {
        shoot(&mut gpu_r, &ctx, &gpu_w, &assets, (8, 8));
    }
    assert_eq!(gpu_r.gpu_particle_pool_count(), 0);
    assert!(gpu_r.take_errors().is_empty());
}

/// Frame costs of one emitter of `n` particles (2 s lifetimes, 10 s for a million at the
/// largest rate; 1 m sphere, tiny billboards) simulated on the CPU or the GPU: the simulation update and the whole
/// rendered frame (prepare, compute, draw, 640×360 readback), against an empty frame.
#[test]
#[ignore = "benchmark: run in release with --ignored --nocapture"]
fn gpu_particle_costs() {
    let Ok(ctx) = GpuContext::new_headless() else {
        eprintln!("skipping GPU benchmark: no adapter");
        return;
    };
    eprintln!("adapter: {}", ctx.adapter.get_info().name);
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let size = (640, 360);
    let mut r = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let frames = 60;
    let empty = World::new();
    for _ in 0..10 {
        shoot(&mut r, &ctx, &empty, &assets, size);
    }
    let start = Instant::now();
    for _ in 0..frames {
        shoot(&mut r, &ctx, &empty, &assets, size);
    }
    let base = start.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
    eprintln!("empty frame: {base:.2} ms");
    eprintln!("particles  path  live      update ms  frame ms  (frame - empty)");
    for n in [10_000u32, 100_000, 1_000_000] {
        for gpu in [false, true] {
            if !gpu && n > ember_runtime::core::particles::MAX_PARTICLES {
                continue;
            }
            // Emission is capped at MAX_RATE per second: big pools live longer.
            let life = (n as f32 / ember_runtime::core::particles::MAX_RATE).max(2.0);
            let (mut w, id) = world_with(ParticleEmitter {
                gpu,
                rate: n as f32 / life,
                max_particles: n,
                lifetime: FloatRange::constant(life),
                speed: FloatRange { min: 0.1, max: 0.4 },
                size: FloatRange::constant(0.01),
                shape: EmitterShape::Sphere {
                    radius: 1.0,
                    surface: false,
                },
                gravity: Vec3::new(0.0, -0.2, 0.0),
                drag: 0.2,
                size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.2)]),
                ..ParticleEmitter::default()
            });
            let mut sys = ParticleSystem::new();
            sys.set_gpu(true);
            // Fill up (one lifetime), drawing every frame.
            for _ in 0..(life * 60.0) as u32 + 5 {
                sys.update(&mut w, DT, DT);
                shoot(&mut r, &ctx, &w, &assets, size);
            }
            let (mut update, mut frame) = (0.0, 0.0);
            for _ in 0..frames {
                let t = Instant::now();
                sys.update(&mut w, DT, DT);
                update += t.elapsed().as_secs_f64();
                let t = Instant::now();
                shoot(&mut r, &ctx, &w, &assets, size);
                frame += t.elapsed().as_secs_f64();
            }
            let per = |s: f64| s * 1000.0 / f64::from(frames);
            eprintln!(
                "{n:>9}  {:4}  {:>8}  {:>9.3}  {:>8.2}  ({:+.2})",
                if gpu { "GPU" } else { "CPU" },
                particles::status(&w, id).1,
                per(update),
                per(frame),
                per(frame) - base,
            );
        }
    }
}

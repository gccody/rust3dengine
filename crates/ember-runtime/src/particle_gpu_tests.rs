//! The CPU side of GPU-simulated emitters: slot bookkeeping, exact counts, the birth
//! window and the read-only extraction (the GPU side is `tests/gpu_particles.rs`).

use ember_core::particles::{FloatRange, ParticleNoise, ParticleTrails};
use ember_core::{Transform, World};

use super::*;

fn world_with(e: ParticleEmitter) -> (World, EntityId) {
    let mut w = World::new();
    let id = w.spawn_named("Emitter");
    w.insert(id, Transform::default()).unwrap();
    w.insert(id, e).unwrap();
    w.update_global_transforms();
    (w, id)
}

fn gpu_emitter(rate: f32, life: f32) -> ParticleEmitter {
    ParticleEmitter {
        gpu: true,
        rate,
        lifetime: FloatRange::constant(life),
        ..ParticleEmitter::default()
    }
}

fn gpu_system() -> ParticleSystem {
    let mut sys = ParticleSystem::new();
    sys.set_gpu(true);
    sys
}

fn run(sys: &mut ParticleSystem, w: &mut World, frames: u32, dt: f64) {
    for _ in 0..frames {
        sys.update(w, dt, dt);
    }
}

fn extracted(w: &World) -> ParticleExtraction {
    let mut out = ParticleExtraction::default();
    extract(w, 0.0, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
    out
}

#[test]
fn the_gpu_path_emits_exactly_what_the_cpu_does() {
    let e = gpu_emitter(240.0, 0.75);
    let (mut cpu_w, cpu_id) = world_with(e.clone());
    let (mut gpu_w, gpu_id) = world_with(e);
    let mut cpu = ParticleSystem::new();
    let mut gpu = gpu_system();
    for frame in 0..120 {
        cpu.update(&mut cpu_w, 1.0 / 60.0, 1.0 / 60.0);
        gpu.update(&mut gpu_w, 1.0 / 60.0, 1.0 / 60.0);
        assert_eq!(
            status(&cpu_w, cpu_id),
            status(&gpu_w, gpu_id),
            "frame {frame}"
        );
    }
    let cpu_state = cpu_w.get::<ParticleState>(cpu_id).unwrap();
    let gpu_state = gpu_w.get::<ParticleState>(gpu_id).unwrap();
    assert!(!cpu_state.on_gpu() && gpu_state.on_gpu());
    assert_eq!(gpu_state.live_count(), 180);
    // Only the recent births (the window and a step) stay on the CPU, simulated exactly
    // like the CPU path's.
    let window = GPU_BIRTH_WINDOW + 1.0 / 60.0;
    let kept = gpu_state.particles().len();
    assert!((24..=29).contains(&kept), "{kept}");
    for p in gpu_state.particles() {
        let twin = cpu_state
            .particles()
            .iter()
            .find(|c| c.serial == p.serial)
            .unwrap();
        assert!(p.position.abs_diff_eq(twin.position, 1e-5));
        assert!(p.age <= window + 1e-4);
    }
}

#[test]
fn slots_are_reused_and_the_pool_stays_small() {
    let (mut w, id) = world_with(gpu_emitter(100.0, 0.5));
    let mut sys = gpu_system();
    run(&mut sys, &mut w, 600, 1.0 / 60.0);
    let state = w.get::<ParticleState>(id).unwrap();
    let g = state.gpu.as_ref().unwrap();
    assert_eq!(state.live_count(), 50);
    // About one lifetime of births, not ten seconds' worth.
    assert!(g.active <= 52, "{}", g.active);
    // Every live particle has its own slot.
    let mut slots: Vec<u32> = g.deaths.iter().map(|Reverse((_, s))| *s).collect();
    slots.sort_unstable();
    slots.dedup();
    assert_eq!(slots.len(), 50);
    assert!(slots.iter().all(|&s| s < g.active));
}

#[test]
fn the_cap_holds_on_the_gpu_too() {
    let mut e = gpu_emitter(1000.0, 10.0);
    e.max_particles = 64;
    let (mut w, id) = world_with(e);
    let mut sys = gpu_system();
    run(&mut sys, &mut w, 60, 1.0 / 60.0);
    let state = w.get::<ParticleState>(id).unwrap();
    assert_eq!(state.live_count(), 64);
    assert_eq!(state.gpu.as_ref().unwrap().active, 64);
}

#[test]
fn extraction_only_reads_and_numbers_its_births() {
    let (mut w, id) = world_with(gpu_emitter(120.0, 2.0));
    let mut sys = gpu_system();
    run(&mut sys, &mut w, 30, 1.0 / 60.0);
    let a = extracted(&w);
    // Several renderers of one world see the same frame.
    let b = extracted(&w);
    assert_eq!(a.gpu, b.gpu);
    assert_eq!(a.gpu_spawns.len(), b.gpu_spawns.len());
    assert!(a.batches.is_empty() && a.instances.is_empty());
    let g = a.gpu[0];
    assert_eq!(g.capacity, ParticleEmitter::default().max_particles);
    assert_eq!(g.active, 60);
    assert!((g.clock - 0.5).abs() < 1e-6, "{}", g.clock);
    assert_eq!(
        g.spawns_count as usize,
        w.get::<ParticleState>(id).unwrap().particles().len()
    );
    let serials: Vec<u32> = a.gpu_spawns.iter().map(|s| s.serial).collect();
    assert!(serials.windows(2).all(|p| p[1] > p[0]), "{serials:?}");
    assert!(a.gpu_spawns.iter().all(|s| s.slot < g.active));
    // A clear empties the pool: a new generation, nothing live.
    clear(&mut w, id).unwrap();
    let c = extracted(&w);
    assert_ne!(c.gpu[0].generation, g.generation);
    assert_eq!((c.gpu[0].active, c.gpu[0].spawns_count), (0, 0));
    assert_eq!(status(&w, id).1, 0);
}

#[test]
fn headless_hosts_and_cpu_only_modules_stay_on_the_cpu() {
    // A host without a renderer never moves emitters to the GPU.
    let (mut w, id) = world_with(gpu_emitter(60.0, 1.0));
    let mut sys = ParticleSystem::new();
    run(&mut sys, &mut w, 10, 1.0 / 60.0);
    assert!(!w.get::<ParticleState>(id).unwrap().on_gpu());
    // Trails, sub-emitters, ... need the CPU.
    let mut e = gpu_emitter(60.0, 1.0);
    e.trails = ParticleTrails {
        enabled: true,
        ..ParticleTrails::default()
    };
    let (mut w, id) = world_with(e);
    let mut sys = gpu_system();
    run(&mut sys, &mut w, 10, 1.0 / 60.0);
    assert!(!w.get::<ParticleState>(id).unwrap().on_gpu());
    assert!(!extracted(&w).batches.is_empty() || status(&w, id).1 > 0);
}

#[test]
fn switching_keeps_emitting_and_moves_the_particles() {
    let (mut w, id) = world_with(gpu_emitter(60.0, 5.0));
    let mut sys = ParticleSystem::new();
    run(&mut sys, &mut w, 60, 1.0 / 60.0);
    assert_eq!(status(&w, id).1, 60);
    sys.set_gpu(true);
    sys.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
    {
        let state = w.get::<ParticleState>(id).unwrap();
        assert!(state.on_gpu());
        assert_eq!(state.live_count(), 61);
    }
    // The moved particles reach the renderer although they are older than the window.
    assert_eq!(extracted(&w).gpu_spawns.len(), 61);
    run(&mut sys, &mut w, 30, 1.0 / 60.0);
    assert!(w.get::<ParticleState>(id).unwrap().particles().len() < 10);
    // A new size starts the pool over.
    w.get_mut::<ParticleEmitter>(id).unwrap().max_particles = 500;
    sys.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
    let state = w.get::<ParticleState>(id).unwrap();
    assert_eq!(state.gpu.as_ref().unwrap().capacity, 500);
    drop(state);
    sys.set_gpu(false);
    sys.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
    assert!(!w.get::<ParticleState>(id).unwrap().on_gpu());
}

#[test]
fn prewarmed_gpu_effects_hand_every_particle_over() {
    let mut e = gpu_emitter(50.0, 2.0);
    e.prewarm = true;
    let (mut w, id) = world_with(e);
    let mut sys = gpu_system();
    sys.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
    let live = status(&w, id).1;
    assert!(live > 90, "{live}");
    assert_eq!(extracted(&w).gpu_spawns.len(), live);
}

#[test]
fn copies_draw_into_their_own_pool() {
    let (mut w, id) = world_with(gpu_emitter(60.0, 1.0));
    let mut sys = gpu_system();
    run(&mut sys, &mut w, 5, 1.0 / 60.0);
    let state = w.get::<ParticleState>(id).unwrap();
    let copy = ParticleState::clone(&state);
    assert_ne!(
        copy.gpu.as_ref().unwrap().pool,
        state.gpu.as_ref().unwrap().pool
    );
    assert_eq!(copy.live_count(), state.live_count());
}

#[test]
fn turbulence_and_curves_reach_the_renderer() {
    let mut e = gpu_emitter(60.0, 1.0);
    e.noise = ParticleNoise {
        strength: 3.0,
        ..ParticleNoise::default()
    };
    e.size_over_lifetime = ember_core::ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]);
    let (mut w, _) = world_with(e);
    let mut sys = gpu_system();
    run(&mut sys, &mut w, 10, 1.0 / 60.0);
    let out = extracted(&w);
    let g = &out.gpu[0];
    assert_eq!(g.noise.strength, 3.0);
    assert!(g.noise.time > 0.0);
    let size = g.curves.size.unwrap();
    assert!((size[0] - 1.0).abs() < 1e-5 && size[31].abs() < 1e-5);
    assert!(g.curves.speed.is_none() && g.curves.spin.is_none());
    assert!(g.curves.color.is_some(), "the default gradient fades out");
}

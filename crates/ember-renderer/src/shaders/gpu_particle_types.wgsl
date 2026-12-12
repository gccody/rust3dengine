// GPU particle pools (see `gpu_particles.rs`): the layout shared by the simulation
// (`gpu_particle_sim.wgsl`) and the billboards (`gpu_particles.wgsl`). Each module declares
// `gp`, the emitter's parameters, at its own binding; the helpers here read it.

struct GpuParticle {
    // xyz position (simulation space), w age (s).
    pos_age: vec4<f32>,
    // xyz velocity, w lifetime (s); a lifetime <= 0 marks a free slot.
    vel_life: vec4<f32>,
    // Start colour.
    color: vec4<f32>,
    // x size, y rotation (radians), z spin (radians/s), w first flipbook frame.
    misc: vec4<f32>,
};

struct GpuSpawn {
    particle: GpuParticle,
    // x: pool slot.
    slot: vec4<u32>,
};

struct GpuParticleParams {
    // xyz gravity (simulation space), w drag.
    gravity_drag: vec4<f32>,
    // Turbulence: strength, frequency, scroll, the field's time.
    noise: vec4<f32>,
    // x step (s), y intensity, z flipbook fps, w soft fade distance.
    step: vec4<f32>,
    // x slots to process, y spawns, z GP_* flags, w turbulence octaves.
    counts: vec4<u32>,
    // x flipbook columns, y rows, z textured (0/1), w lit amount.
    look: vec4<f32>,
    // Simulation space to world.
    to_world: mat4x4<f32>,
    speed: array<vec4<f32>, 8>,
    spin: array<vec4<f32>, 8>,
    size: array<vec4<f32>, 8>,
    color: array<vec4<f32>, 32>,
};

const GP_SPEED: u32 = 1u;
const GP_SPIN: u32 = 2u;
const GP_SIZE: u32 = 4u;
const GP_COLOR: u32 = 8u;
const GP_RESET: u32 = 16u;
// Samples per curve (`GPU_CURVE_SAMPLES`).
const GP_SAMPLES: u32 = 32u;

// Position of normalized age `t` between curve samples: (index, fraction).
fn gp_curve_pos(t: f32) -> vec2<f32> {
    let x = clamp(t, 0.0, 1.0) * f32(GP_SAMPLES - 1u);
    let i = min(floor(x), f32(GP_SAMPLES - 2u));
    return vec2<f32>(i, x - i);
}

fn gp_speed_at(t: f32) -> f32 {
    let c = gp_curve_pos(t);
    let i = u32(c.x);
    let j = i + 1u;
    return mix(gp.speed[i / 4u][i % 4u], gp.speed[j / 4u][j % 4u], c.y);
}

fn gp_spin_at(t: f32) -> f32 {
    let c = gp_curve_pos(t);
    let i = u32(c.x);
    let j = i + 1u;
    return mix(gp.spin[i / 4u][i % 4u], gp.spin[j / 4u][j % 4u], c.y);
}

fn gp_size_at(t: f32) -> f32 {
    let c = gp_curve_pos(t);
    let i = u32(c.x);
    let j = i + 1u;
    return mix(gp.size[i / 4u][i % 4u], gp.size[j / 4u][j % 4u], c.y);
}

fn gp_color_at(t: f32) -> vec4<f32> {
    let c = gp_curve_pos(t);
    let i = u32(c.x);
    return mix(gp.color[i], gp.color[i + 1u], c.y);
}

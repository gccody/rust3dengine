// GPU particle simulation (see `gpu_particles.rs`): `cs_advance` ages and moves every live
// slot by the frame's step like the CPU simulation (`ember_runtime::particles`), then
// `cs_spawn` (a later pass) writes the particles born this frame into their slots.
// Appended to `gpu_particle_types.wgsl`.

@group(0) @binding(0) var<uniform> gp: GpuParticleParams;
@group(0) @binding(1) var<storage, read_write> pool: array<GpuParticle>;
@group(0) @binding(2) var<storage, read> spawns: array<GpuSpawn>;

const GP_TAU: f32 = 6.28318530718;

fn gp_finite(v: vec3<f32>) -> bool {
    return all(v == v) && all(abs(v) < vec3<f32>(3.0e38));
}

// A random value in -1..=1 for a lattice point: the CPU's `lattice` hash.
fn gp_lattice(c: vec3<i32>) -> f32 {
    var h = (bitcast<u32>(c.x) * 0x8da6b343u) ^ (bitcast<u32>(c.y) * 0xd8163841u)
        ^ (bitcast<u32>(c.z) * 0xcb1ab31fu);
    h ^= h >> 15u;
    h *= 0x2c1b3c6du;
    h ^= h >> 12u;
    h *= 0x297a2d39u;
    h ^= h >> 15u;
    return f32(h >> 8u) / 16777215.0 * 2.0 - 1.0;
}

// Smooth value noise in -1..=1 (the CPU's `value_noise`).
fn gp_value_noise(q: vec3<f32>) -> f32 {
    // The field repeats every 4096 units (truncated remainder, like Rust's `%`).
    let p = q - 4096.0 * trunc(q / 4096.0);
    let i = floor(p);
    let f = p - i;
    let u = f * f * (3.0 - 2.0 * f);
    let c = vec3<i32>(i);
    let x00 = mix(gp_lattice(c), gp_lattice(c + vec3<i32>(1, 0, 0)), u.x);
    let x10 = mix(gp_lattice(c + vec3<i32>(0, 1, 0)), gp_lattice(c + vec3<i32>(1, 1, 0)), u.x);
    let x01 = mix(gp_lattice(c + vec3<i32>(0, 0, 1)), gp_lattice(c + vec3<i32>(1, 0, 1)), u.x);
    let x11 = mix(gp_lattice(c + vec3<i32>(0, 1, 1)), gp_lattice(c + vec3<i32>(1, 1, 1)), u.x);
    return mix(mix(x00, x10, u.y), mix(x01, x11, u.y), u.z);
}

// The turbulence acceleration at `p` (the CPU's `ParticleNoise::acceleration`).
fn gp_turbulence(p: vec3<f32>) -> vec3<f32> {
    let w = gp.noise.w * gp.noise.z;
    var sum = vec3<f32>(0.0);
    var amp = 1.0;
    var norm = 0.0;
    var f = gp.noise.y;
    let octaves = clamp(gp.counts.w, 1u, 4u);
    for (var octave = 0u; octave < octaves; octave++) {
        let q = p * f;
        let o = f32(octave) * 17.31;
        sum += amp * vec3<f32>(
            gp_value_noise(q + vec3<f32>(w + o, 0.0, 0.0)),
            gp_value_noise(q + vec3<f32>(31.7, w + 47.2 + o, 0.0)),
            gp_value_noise(q + vec3<f32>(0.0, 59.3, w + 13.9 + o)),
        );
        norm += amp;
        amp *= 0.5;
        f *= 2.0;
    }
    return sum / norm * gp.noise.x;
}

@compute @workgroup_size(64)
fn cs_advance(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= gp.counts.x || i >= arrayLength(&pool) {
        return;
    }
    if (gp.counts.z & GP_RESET) != 0u {
        pool[i].vel_life.w = 0.0;
        return;
    }
    var p = pool[i];
    let dt = gp.step.x;
    if p.vel_life.w <= 0.0 || dt <= 0.0 {
        return;
    }
    p.pos_age.w += dt;
    if p.pos_age.w >= p.vel_life.w {
        pool[i].vel_life.w = 0.0;
        return;
    }
    let t = clamp(p.pos_age.w / max(p.vel_life.w, 1e-6), 0.0, 1.0);
    var accel = gp.gravity_drag.xyz;
    if gp.noise.x != 0.0 {
        accel += gp_turbulence(p.pos_age.xyz);
    }
    let vel = (p.vel_life.xyz + accel * dt) * exp(-gp.gravity_drag.w * dt);
    var speed = 1.0;
    if (gp.counts.z & GP_SPEED) != 0u {
        speed = gp_speed_at(t);
    }
    let pos = p.pos_age.xyz + vel * (speed * dt);
    var spin = 1.0;
    if (gp.counts.z & GP_SPIN) != 0u {
        spin = gp_spin_at(t);
    }
    if !(gp_finite(pos) && gp_finite(vel)) {
        pool[i].vel_life.w = 0.0;
        return;
    }
    p.pos_age = vec4<f32>(pos, p.pos_age.w);
    p.vel_life = vec4<f32>(vel, p.vel_life.w);
    p.misc.y = (p.misc.y + p.misc.z * spin * dt) % GP_TAU;
    pool[i] = p;
}

@compute @workgroup_size(64)
fn cs_spawn(@builtin(global_invocation_id) id: vec3<u32>) {
    let k = id.x;
    if k >= gp.counts.y || k >= arrayLength(&spawns) {
        return;
    }
    let s = spawns[k];
    if s.slot.x < arrayLength(&pool) {
        pool[s.slot.x] = s.particle;
    }
}

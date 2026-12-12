// Billboards of GPU particle pools (see `gpu_particles.rs`): one instance per pool slot,
// read from the pool the simulation wrote; free slots collapse to nothing. The size curve,
// colour over lifetime and flipbook frame are applied here, like the CPU extraction does
// for CPU particles, and the quad is built by `particle_billboard` (`particles.wgsl`), so
// the fragment shaders are the CPU particles'. Appended to the particle module after
// `gpu_particle_types.wgsl`; the pool lives in group 1 next to the particle texture.

@group(1) @binding(9) var<uniform> gp: GpuParticleParams;
@group(1) @binding(10) var<storage, read> gpu_pool: array<GpuParticle>;

@vertex
fn vs_gpu_particle(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> ParticleOut {
    let p = gpu_pool[instance];
    if p.vel_life.w <= 0.0 {
        // A free slot: outside the clip volume, nothing is rasterized.
        var out: ParticleOut;
        out.clip = vec4<f32>(0.0, 0.0, 2.0, 1.0);
        return out;
    }
    let age = p.pos_age.w;
    let t = clamp(age / max(p.vel_life.w, 1e-6), 0.0, 1.0);
    var size = p.misc.x;
    if (gp.counts.z & GP_SIZE) != 0u {
        size *= max(gp_size_at(t), 0.0);
    }
    var color = p.color;
    if (gp.counts.z & GP_COLOR) != 0u {
        color *= gp_color_at(t);
    }
    let intensity = gp.step.y;
    color *= vec4<f32>(intensity, intensity, intensity, 1.0);
    // Flipbook frame (the CPU's `Flipbook::frame`) and its rectangle (`flipbook_rect`).
    let columns = max(u32(gp.look.x), 1u);
    let rows = max(u32(gp.look.y), 1u);
    let frames = columns * rows;
    var frame = 0u;
    if frames > 1u {
        var advanced = 0u;
        if gp.step.z > 0.0 {
            advanced = u32(clamp(age * gp.step.z, 0.0, 4.0e9));
        } else {
            advanced = min(u32(t * f32(frames)), frames - 1u);
        }
        frame = (u32(p.misc.w) % frames + advanced % frames) % frames;
    }
    let cell = vec2<f32>(1.0 / f32(columns), 1.0 / f32(rows));
    let rect = vec4<f32>(f32(frame % columns) * cell.x, f32(frame / columns) * cell.y, cell);
    let world = (gp.to_world * vec4<f32>(p.pos_age.xyz, 1.0)).xyz;
    return particle_billboard(
        vertex,
        vec4<f32>(world, size),
        color,
        rect,
        vec4<f32>(p.misc.y, gp.look.z, gp.step.w, gp.look.w),
    );
}

// Particle trails and ribbons: camera-facing strips expanded on the CPU (see `trails.rs`).
// Appended after particles.wgsl in the particle shader module, whose output struct,
// texture bindings (group 1; trail bind groups use a repeating sampler), soft fade and
// lighting it reuses, so a trail shades exactly like the particles it follows.

struct TrailIn {
    // xyz: world position (already widened), w: across the strip (-0.5 left, 0.5 right).
    @location(0) pos_across: vec4<f32>,
    @location(1) color: vec4<f32>,
    // x: texture coordinate along the trail, y: 1 textured / 0 soft strip.
    @location(2) uv: vec4<f32>,
    // x: soft fade distance, y: lit amount.
    @location(3) misc: vec4<f32>,
};

@vertex
fn vs_trail(in: TrailIn) -> ParticleOut {
    let world = in.pos_across.xyz;
    var out: ParticleOut;
    out.clip = view.view_proj * vec4<f32>(world, 1.0);
    out.uv = vec2<f32>(in.uv.x, in.pos_across.w + 0.5);
    out.color = in.color;
    out.world_pos = world;
    out.local = vec2<f32>(0.0, in.pos_across.w);
    out.textured = in.uv.y;
    out.rect = vec4<f32>(0.0, 0.0, 1.0, 1.0);
    out.soft_lit = in.misc.xy;
    // A thin strip is lit like a translucent sheet facing the viewer.
    out.normal = view_dir_to_camera(world);
    return out;
}

// Colour and coverage of a trail fragment: the texture repeats along the trail (the
// sampler wraps), untextured strips fade out towards their edges.
fn trail_color(in: ParticleOut) -> vec4<f32> {
    let tex = textureSample(t_particle, s_particle, in.uv);
    let d = clamp(1.0 - abs(in.local.y) * 2.0, 0.0, 1.0);
    let edge = d * (2.0 - d);
    let shape = select(vec4<f32>(1.0, 1.0, 1.0, edge), tex, in.textured > 0.5);
    let c = in.color * shape;
    return vec4<f32>(max(c.rgb, vec3<f32>(0.0)), clamp(c.a, 0.0, 1.0));
}

fn trail_shaded(in: ParticleOut) -> vec4<f32> {
    var c = trail_color(in);
    let lit = clamp(in.soft_lit.y, 0.0, 1.0);
    if lit > 0.0 {
        c = vec4<f32>(mix(c.rgb, c.rgb * particle_light(in.world_pos, in.normal), lit), c.a);
    }
    return vec4<f32>(c.rgb, c.a * soft_fade(in));
}

@fragment
fn fs_trail_alpha(in: ParticleOut) -> @location(0) vec4<f32> {
    let c = trail_shaded(in);
    let rgb = min(apply_fog(c.rgb, in.world_pos), vec3<f32>(PARTICLE_MAX_HALF));
    return vec4<f32>(rgb * c.a, c.a);
}

@fragment
fn fs_trail_add(in: ParticleOut) -> @location(0) vec4<f32> {
    let c = trail_shaded(in);
    var visible = 1.0;
    if fog.extra.x > 0.5 {
        visible = 1.0 - fog_opacity(in.world_pos);
    }
    return vec4<f32>(min(c.rgb * c.a * visible, vec3<f32>(PARTICLE_MAX_HALF)), 0.0);
}

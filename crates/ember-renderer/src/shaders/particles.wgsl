// Particle billboards. Appended to common.wgsl and mesh.wgsl, whose view uniforms (group 0)
// and fog (group 2) it uses; the particle texture lives in group 1 at bindings that mesh.wgsl
// does not use. Particles are unlit: their color (HDR, may exceed 1) times the texture.

struct ParticleIn {
    @builtin(vertex_index) vertex: u32,
    // xyz: world position, w: size.
    @location(0) pos_size: vec4<f32>,
    @location(1) color: vec4<f32>,
    // xy: texture offset, zw: texture scale of the flipbook frame.
    @location(2) uv_rect: vec4<f32>,
    // x: rotation (radians), y: 1 textured / 0 soft dot.
    @location(3) misc: vec4<f32>,
};

struct ParticleOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) world_pos: vec3<f32>,
    // Corner position in -0.5..0.5 (the soft dot's distance field).
    @location(3) local: vec2<f32>,
    @location(4) @interpolate(flat) textured: f32,
    // The flipbook frame's rectangle in the texture (offset, scale).
    @location(5) @interpolate(flat) rect: vec4<f32>,
};

@group(1) @binding(7) var t_particle: texture_2d<f32>;
@group(1) @binding(8) var s_particle: sampler;

// Largest value written into the half-float HDR target.
const PARTICLE_MAX_HALF: f32 = 60000.0;

var<private> PARTICLE_CORNERS: array<vec2<f32>, 6> = array<vec2<f32>, 6>(
    vec2<f32>(-0.5, -0.5), vec2<f32>(0.5, -0.5), vec2<f32>(0.5, 0.5),
    vec2<f32>(-0.5, -0.5), vec2<f32>(0.5, 0.5), vec2<f32>(-0.5, 0.5),
);

@vertex
fn vs_particle(in: ParticleIn) -> ParticleOut {
    let corner = PARTICLE_CORNERS[in.vertex % 6u];
    let s = sin(in.misc.x);
    let c = cos(in.misc.x);
    let offset = vec2<f32>(corner.x * c - corner.y * s, corner.x * s + corner.y * c) * in.pos_size.w;
    // Camera right and up axes: the first two rows of the view matrix.
    let right = vec3<f32>(view.view[0].x, view.view[1].x, view.view[2].x);
    let up = vec3<f32>(view.view[0].y, view.view[1].y, view.view[2].y);
    let world = in.pos_size.xyz + right * offset.x + up * offset.y;
    var out: ParticleOut;
    out.clip = view.view_proj * vec4<f32>(world, 1.0);
    out.uv = in.uv_rect.xy + vec2<f32>(corner.x + 0.5, 0.5 - corner.y) * in.uv_rect.zw;
    out.color = in.color;
    out.world_pos = world;
    out.local = corner;
    out.textured = in.misc.y;
    out.rect = in.uv_rect;
    return out;
}

// Color and coverage of a particle fragment. The texture is always sampled (uniform control
// flow); untextured particles use a smooth radial falloff instead.
//
// Flipbook frames share one texture, so the filter must not reach into the neighbouring
// frame: the lookup is clamped to the frame inset by half a texel of the coarsest mip level
// the sampler may blend (the screen-space footprint in texels bounds it), and the gradients
// of the unclamped coordinates keep the mip choice smooth at the clamp. Once a frame is only
// a few texels wide in the chosen mip, its own mip texels already mix frames.
fn particle_color(in: ParticleOut) -> vec4<f32> {
    let dims = vec2<f32>(textureDimensions(t_particle, 0));
    let ddx = dpdx(in.uv);
    let ddy = dpdy(in.uv);
    let footprint = max(length(ddx * dims), length(ddy * dims));
    let inset = min(vec2<f32>(max(footprint, 0.5)) / dims, in.rect.zw * 0.5);
    let uv = clamp(in.uv, in.rect.xy + inset, in.rect.xy + in.rect.zw - inset);
    let tex = textureSampleGrad(t_particle, s_particle, uv, ddx, ddy);
    let d = clamp(1.0 - length(in.local) * 2.0, 0.0, 1.0);
    let dot_alpha = d * d * (3.0 - 2.0 * d);
    let shape = select(vec4<f32>(1.0, 1.0, 1.0, dot_alpha), tex, in.textured > 0.5);
    let c = in.color * shape;
    return vec4<f32>(max(c.rgb, vec3<f32>(0.0)), clamp(c.a, 0.0, 1.0));
}

// Alpha-blended particles: fogged like surfaces, premultiplied (One, OneMinusSrcAlpha).
@fragment
fn fs_particle_alpha(in: ParticleOut) -> @location(0) vec4<f32> {
    let c = particle_color(in);
    let rgb = min(apply_fog(c.rgb, in.world_pos), vec3<f32>(PARTICLE_MAX_HALF));
    return vec4<f32>(rgb * c.a, c.a);
}

// Additive particles (One, One): fog hides the light they add instead of tinting it.
@fragment
fn fs_particle_add(in: ParticleOut) -> @location(0) vec4<f32> {
    let c = particle_color(in);
    var visible = 1.0;
    if fog.extra.x > 0.5 {
        visible = 1.0 - fog_opacity(in.world_pos);
    }
    return vec4<f32>(min(c.rgb * c.a * visible, vec3<f32>(PARTICLE_MAX_HALF)), 0.0);
}

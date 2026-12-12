// Particle billboards. Appended to common.wgsl and mesh.wgsl, whose view uniforms (group 0)
// and lighting group (group 2: lights, shadows, sky irradiance, fog) it uses; the particle
// texture lives in group 1 at bindings that mesh.wgsl does not use and the resolved scene
// depth in group 3 (soft particles). A particle's color (HDR, may exceed 1) times the texture
// is its emission; `lit` blends towards that color modulated by the scene's light.

struct ParticleIn {
    @builtin(vertex_index) vertex: u32,
    // xyz: world position, w: size.
    @location(0) pos_size: vec4<f32>,
    @location(1) color: vec4<f32>,
    // xy: texture offset, zw: texture scale of the flipbook frame.
    @location(2) uv_rect: vec4<f32>,
    // x: rotation (radians), y: 1 textured / 0 soft dot, z: soft fade distance (world units,
    // 0 = hard), w: lit amount (0..1).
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
    // x: soft fade distance, y: lit amount.
    @location(6) @interpolate(flat) soft_lit: vec2<f32>,
    // Sphere-like normal of the billboard (lit particles).
    @location(7) normal: vec3<f32>,
};

@group(1) @binding(7) var t_particle: texture_2d<f32>;
@group(1) @binding(8) var s_particle: sampler;
// The opaque scene depth (group 3) and `scene_depth(px)` are declared by a prelude chosen
// per MSAA mode (see `renderer/particles.rs`).

// Largest value written into the half-float HDR target.
const PARTICLE_MAX_HALF: f32 = 60000.0;

var<private> PARTICLE_CORNERS: array<vec2<f32>, 6> = array<vec2<f32>, 6>(
    vec2<f32>(-0.5, -0.5), vec2<f32>(0.5, -0.5), vec2<f32>(0.5, 0.5),
    vec2<f32>(-0.5, -0.5), vec2<f32>(0.5, 0.5), vec2<f32>(-0.5, 0.5),
);

@vertex
fn vs_particle(in: ParticleIn) -> ParticleOut {
    return particle_billboard(in.vertex, in.pos_size, in.color, in.uv_rect, in.misc);
}

// Corner `vertex % 6` of a camera-facing quad (the fields as in `ParticleIn`); shared by the
// CPU particles' instances and the GPU pools (`gpu_particles.wgsl`).
fn particle_billboard(
    vertex: u32,
    pos_size: vec4<f32>,
    color: vec4<f32>,
    uv_rect: vec4<f32>,
    misc: vec4<f32>,
) -> ParticleOut {
    let corner = PARTICLE_CORNERS[vertex % 6u];
    let s = sin(misc.x);
    let c = cos(misc.x);
    let offset = vec2<f32>(corner.x * c - corner.y * s, corner.x * s + corner.y * c) * pos_size.w;
    // Camera right and up axes: the first two rows of the view matrix.
    let right = vec3<f32>(view.view[0].x, view.view[1].x, view.view[2].x);
    let up = vec3<f32>(view.view[0].y, view.view[1].y, view.view[2].y);
    let world = pos_size.xyz + right * offset.x + up * offset.y;
    var out: ParticleOut;
    out.clip = view.view_proj * vec4<f32>(world, 1.0);
    out.uv = uv_rect.xy + vec2<f32>(corner.x + 0.5, 0.5 - corner.y) * uv_rect.zw;
    out.color = color;
    out.world_pos = world;
    out.local = corner;
    out.textured = misc.y;
    out.rect = uv_rect;
    out.soft_lit = misc.zw;
    // Bent towards the corner like a sphere's normal, so lit puffs read as volumes.
    let to_camera = view_dir_to_camera(pos_size.xyz);
    out.normal = to_camera + (right * corner.x + up * corner.y) * 1.4;
    return out;
}

// Distance from the camera plane of a reversed-Z depth value.
fn particle_view_depth(d: f32) -> f32 {
    let v = view.inv_proj * vec4<f32>(0.0, 0.0, d, 1.0);
    let w = select(v.w, 1e-8, abs(v.w) < 1e-8);
    return -v.z / w;
}

// Soft particles: coverage fades out as the billboard approaches the opaque surface behind
// it, instead of cutting a hard line where the quad intersects geometry.
fn soft_fade(in: ParticleOut) -> f32 {
    let distance = in.soft_lit.x;
    if distance <= 0.0 {
        return 1.0;
    }
    let scene = particle_view_depth(scene_depth(vec2<i32>(in.clip.xy)));
    let own = particle_view_depth(in.clip.z);
    let t = clamp((scene - own) / distance, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// Light reaching a particle: sky irradiance, the sun (with its shadows), the other
// directional lights and the local lights (with their atlas shadows), with wrapped diffuse
// so the unlit side is not black (particles are translucent). Per unit albedo.
//
// Local shadows take one bilinear comparison, offset towards the light, like the volumetric
// fog's injection: a puff has no surface to filter a penumbra on, it is blurred by its own
// size and by the overlapping puffs around it, and the 16-tap filter of surfaces would be
// paid for every layer of overdraw.
fn particle_light(world_pos: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    let n = normalize(normal);
    let tint = lights.ibl_tint.rgb;
    let sky = textureSampleLevel(t_irradiance, s_ibl, env_dir(n), 0.0).rgb * tint;
    // Inside irradiance volumes their baked light replaces the sky's.
    let gi_light = gi_irradiance(world_pos, n);
    var light = gi_light.rgb + (1.0 - gi_light.w) * sky + lights.ambient_light.rgb;
    let wrap = 0.5;
    if lights.sun_direction.w > 0.5 {
        let l = lights.sun_direction.xyz;
        let view_depth = -(view.view * vec4<f32>(world_pos, 1.0)).z;
        let shadow = sun_shadow(world_pos, l, 1.0, view_depth);
        let w = clamp((dot(n, l) + wrap) / (1.0 + wrap), 0.0, 1.0);
        light += lights.sun_color.rgb * sun_cookie(world_pos) * (w * shadow / PI);
    }
    let dir_count = min(lights.counts.y, MAX_DIR_LIGHTS);
    for (var i = 0u; i < dir_count; i++) {
        let dl = lights.dir_lights[i];
        let w = clamp((dot(n, dl.direction.xyz) + wrap) / (1.0 + wrap), 0.0, 1.0);
        light += dl.color.rgb * (w / PI);
    }
    let local_count = min(lights.counts.x, MAX_LOCAL_LIGHTS);
    for (var i = 0u; i < local_count; i++) {
        let ll = lights.local_lights[i];
        let to_light = ll.position_range.xyz - world_pos;
        let dist = length(to_light);
        if dist < ll.position_range.w && dist > 1e-5 {
            let l = to_light / dist;
            let w = clamp((dot(n, l) + wrap) / (1.0 + wrap), 0.0, 1.0);
            let falloff = range_attenuation(dist, ll.position_range.w) * cone_attenuation(ll, l);
            let shadow = local_shadow_taps(ll, world_pos, l, l, 1u);
            light += ll.color_shadow.rgb * light_cookie(ll, l) * (w * falloff * shadow / PI);
        }
    }
    return light;
}

// The particle's color with lighting and the soft fade applied.
fn particle_shaded(in: ParticleOut) -> vec4<f32> {
    var c = particle_color(in);
    let lit = clamp(in.soft_lit.y, 0.0, 1.0);
    if lit > 0.0 {
        c = vec4<f32>(mix(c.rgb, c.rgb * particle_light(in.world_pos, in.normal), lit), c.a);
    }
    return vec4<f32>(c.rgb, c.a * soft_fade(in));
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
    let c = particle_shaded(in);
    let depth = particle_view_depth(in.clip.z);
    let fogged = vfog_apply(apply_fog(c.rgb, in.world_pos), in.clip.xy, depth);
    let rgb = min(fogged, vec3<f32>(PARTICLE_MAX_HALF));
    return vec4<f32>(rgb * c.a, c.a);
}

// Additive particles (One, One): fog hides the light they add instead of tinting it.
@fragment
fn fs_particle_add(in: ParticleOut) -> @location(0) vec4<f32> {
    let c = particle_shaded(in);
    var visible = 1.0;
    if fog.extra.x > 0.5 {
        visible = 1.0 - fog_opacity(in.world_pos);
    }
    visible *= vfog_sample(in.clip.xy, particle_view_depth(in.clip.z)).a;
    return vec4<f32>(min(c.rgb * c.a * visible, vec3<f32>(PARTICLE_MAX_HALF)), 0.0);
}

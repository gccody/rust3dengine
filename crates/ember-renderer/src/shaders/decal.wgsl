// Projected box decals (composed after common.wgsl). Each decal draws the back faces of its
// box; every pixel whose prepass depth lies inside the box receives the decal. Four layers
// are written into the decal buffer that the opaque forward pass reads (see
// decal_apply.wgsl):
//   layer 0: rgb = colour composited over black, a = coverage;
//   layer 1: rgb = world normal composited over zero, a = normal weight;
//   layer 2: rg = roughness and metalness composited over zero, a = their weight;
//   layer 3: rgb = emission composited over black (added to the surface's own).
// Roughness and metalness are constants times an optional map (G and B, glTF layout);
// emission is a colour times the emission map, else the colour texture.
// Blending (src alpha, one minus src alpha for colour; one, one minus src alpha for alpha)
// layers decals in draw order, which follows their sort order.

struct Decal {
    // World to decal box space (the box is [-0.5, 0.5]^3, projected along -Z).
    world_to_box: mat4x4<f32>,
    // Box to world, for the projection axes.
    box_to_world: mat4x4<f32>,
    // Linear colour and opacity.
    color: vec4<f32>,
    // x: normal strength, y: angle fade start (cosine), z: has colour texture,
    // w: has normal texture.
    params: vec4<f32>,
    // x: fade over the last fraction of the depth, y: 1 when the colour layer is written,
    // z: cull mask (decal layer bits the decal paints).
    params2: vec4<f32>,
    // x: roughness, y: metalness, z: 1 when they are written, w: has a surface map.
    surface: vec4<f32>,
    // rgb: linear emission, w: has an emission map.
    emission: vec4<f32>,
};

@group(1) @binding(0) var t_depth: texture_2d<f32>;
@group(1) @binding(1) var t_normal: texture_2d<f32>;

@group(2) @binding(0) var<uniform> decal: Decal;
@group(2) @binding(1) var t_color: texture_2d<f32>;
@group(2) @binding(2) var t_decal_normal: texture_2d<f32>;
@group(2) @binding(3) var s_decal: sampler;
@group(2) @binding(4) var t_decal_surface: texture_2d<f32>;
@group(2) @binding(5) var t_decal_emission: texture_2d<f32>;

struct DecalOut {
    @builtin(position) clip: vec4<f32>,
};

// The 36 corners of the box's 12 triangles (counter-clockwise from outside).
fn cube_corner(i: u32) -> vec3<f32> {
    // Corner indices of the triangles; corner c has x = c & 1, y = (c >> 1) & 1,
    // z = (c >> 2) & 1.
    let corners = array<u32, 36>(
        0u, 4u, 6u, 0u, 6u, 2u, // -X
        1u, 3u, 7u, 1u, 7u, 5u, // +X
        0u, 1u, 5u, 0u, 5u, 4u, // -Y
        2u, 6u, 7u, 2u, 7u, 3u, // +Y
        0u, 2u, 3u, 0u, 3u, 1u, // -Z
        4u, 5u, 7u, 4u, 7u, 6u, // +Z
    );
    let c = corners[i];
    return vec3<f32>(f32(c & 1u), f32((c >> 1u) & 1u), f32((c >> 2u) & 1u)) - vec3<f32>(0.5);
}

@vertex
fn vs_decal(@builtin(vertex_index) vi: u32) -> DecalOut {
    let world = decal.box_to_world * vec4<f32>(cube_corner(vi), 1.0);
    var out: DecalOut;
    out.clip = view.view_proj * world;
    return out;
}

struct DecalTargets {
    @location(0) color: vec4<f32>,
    @location(1) normal: vec4<f32>,
    @location(2) surface: vec4<f32>,
    @location(3) emission: vec4<f32>,
};

@fragment
fn fs_decal(in: DecalOut) -> DecalTargets {
    let pixel = vec2<i32>(in.clip.xy);
    let depth = textureLoad(t_depth, pixel, 0).r;
    // Reversed Z: 0 is the far plane (nothing drawn there).
    if depth <= 0.0 {
        discard;
    }
    // The fragment position is already the pixel centre.
    let uv = in.clip.xy * view.viewport.zw;
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    let w = view.inv_view_proj * ndc;
    let world = w.xyz / w.w;
    let local = (decal.world_to_box * vec4<f32>(world, 1.0)).xyz;
    if any(abs(local) > vec3<f32>(0.5)) {
        discard;
    }
    // Projection axis (towards -Z of the box) and the surface's facing.
    let axis_x = normalize(decal.box_to_world[0].xyz);
    let axis_y = normalize(decal.box_to_world[1].xyz);
    let axis_z = normalize(decal.box_to_world[2].xyz);
    let packed = textureLoad(t_normal, pixel, 0);
    // Only surfaces on one of the decal's layers receive it.
    if (unpack_prepass_layers(packed) & u32(decal.params2.z)) == 0u {
        discard;
    }
    let view_normal = unpack_prepass_normal(packed);
    let surface_n = normalize((transpose(view.view) * vec4<f32>(view_normal, 0.0)).xyz);
    // Surfaces facing the projector (+Z of the box) receive it fully; steep ones fade.
    let facing = dot(surface_n, axis_z);
    let angle_fade = smoothstep(decal.params.y, min(decal.params.y + 0.25, 1.0), facing);
    // Fade over the last part of the box depth on both ends.
    let depth_fade = 1.0 - smoothstep(0.5 - max(decal.params2.x, 1e-4) * 0.5, 0.5, abs(local.z));
    let tex_uv = vec2<f32>(local.x + 0.5, 0.5 - local.y);
    // Derivatives of a projected UV jump at depth edges: sample the top mip level only.
    var color = decal.color;
    var texel = vec4<f32>(1.0);
    if decal.params.z > 0.5 {
        texel = textureSampleLevel(t_color, s_decal, tex_uv, 0.0);
        color = color * texel;
    }
    let alpha = clamp(color.a * angle_fade * depth_fade, 0.0, 1.0);
    if alpha <= 0.002 {
        discard;
    }
    var n = surface_n;
    var normal_weight = 0.0;
    if decal.params.w > 0.5 {
        let t = unpack_normal_map(textureSampleLevel(t_decal_normal, s_decal, tex_uv, 0.0));
        let strength = decal.params.x;
        let tn = normalize(vec3<f32>(t.xy * strength, max(t.z, 1e-3)));
        // Tangent frame of the projection: X right, Y up, Z towards the projector.
        n = normalize(axis_x * tn.x + axis_y * tn.y + surface_n * tn.z);
        normal_weight = alpha;
    }
    var out: DecalTargets;
    out.color = vec4<f32>(color.rgb, alpha * decal.params2.y);
    out.normal = vec4<f32>(n, normal_weight);
    var surface = decal.surface.xy;
    if decal.surface.w > 0.5 {
        surface = surface * textureSampleLevel(t_decal_surface, s_decal, tex_uv, 0.0).gb;
    }
    out.surface = vec4<f32>(surface, 0.0, alpha * decal.surface.z);
    // Emission takes its map's colour, else the colour texture's, never the decal's tint
    // (that is the paint).
    var glow_texel = texel.rgb;
    if decal.emission.w > 0.5 {
        glow_texel = textureSampleLevel(t_decal_emission, s_decal, tex_uv, 0.0).rgb;
    }
    let glow = decal.emission.rgb * glow_texel;
    out.emission = vec4<f32>(glow, select(0.0, alpha, any(glow > vec3<f32>(0.0))));
    return out;
}

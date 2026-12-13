// Mesh pipelines: depth/normal prepass, shadow casters and PBR forward shading, for rigid
// meshes (`vs_main`, `vs_shadow`) and skinned / morphed ones (`*_deformed`).

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
    @location(4) color: vec4<f32>,
    @builtin(instance_index) instance: u32,
    @builtin(vertex_index) vertex: u32,
};

struct VertexOut {
    @builtin(position) @invariant clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
    @location(4) @interpolate(flat) draw: u32,
    @location(5) color: vec4<f32>,
    // Sign of the determinant of the vertex's object-to-world transform (skinning included).
    @location(6) mirror: f32,
    // Lightmap texture coordinate on the draw's page (lightmapped draws only).
    @location(7) lightmap_uv: vec2<f32>,
};

// Lightmap UVs of every lightmapped mesh (`renderer/lightmaps.rs`), indexed by the draw's
// `lightmap.x` plus the vertex's index within its mesh.
@group(0) @binding(5) var<storage, read> lightmap_uvs: array<vec2<f32>>;

// The lightmap UV of a vertex of a rigid draw (zero when the draw has no lightmap).
// `vertex_index` counts from the mesh pool page's start, hence the base vertex `lightmap.y`.
fn lightmap_uv(draw_index: u32, vertex: u32) -> vec2<f32> {
    let lm = draws[draw_index].lightmap;
    if lm.x == NO_LIGHTMAP {
        return vec2<f32>(0.0);
    }
    return lightmap_uvs[lm.x + vertex - lm.y];
}

// World position of a vertex: the draw's transform, then the material's custom `vertex`
// function (custom shaders only; see `custom_shader.rs`). A displacement that is not finite
// keeps the undisplaced position.
fn displaced_world(draw_index: u32, position: vec3<f32>, normal: vec3<f32>, uv: vec2<f32>, color: vec4<f32>) -> vec4<f32> {
    let d = draws[draw_index];
    let world = d.model * vec4<f32>(position, 1.0);
    if !CUSTOM_VERTEX {
        return world;
    }
    let nm = mat3x3<f32>(d.normal_matrix[0].xyz, d.normal_matrix[1].xyz, d.normal_matrix[2].xyz);
    let wn = nm * normal;
    let n = select(vec3<f32>(0.0, 1.0, 0.0), wn / max(length(wn), 1e-12), dot(wn, wn) > 1e-24);
    let input = VertexInput(world.xyz, n, position, uv, color, d.model[3].xyz, view.time.x, material_params(draw_index));
    let p = custom_vertex(input);
    if !finite3(p) || any(abs(p) > vec3<f32>(1e30)) {
        return world;
    }
    return vec4<f32>(p, 1.0);
}

// Shared tail of the vertex shaders: object space to world and clip space. `skin_mirror` is
// -1 when the skinning matrix mirrors the vertex.
fn finish_vertex(draw_index: u32, position: vec3<f32>, normal: vec3<f32>, uv: vec2<f32>, tangent: vec4<f32>, color: vec4<f32>, skin_mirror: f32) -> VertexOut {
    let d = draws[draw_index];
    let world = displaced_world(draw_index, position, normal, uv, color);
    let nm = mat3x3<f32>(d.normal_matrix[0].xyz, d.normal_matrix[1].xyz, d.normal_matrix[2].xyz);
    let mm = mat3x3<f32>(d.model[0].xyz, d.model[1].xyz, d.model[2].xyz);
    var out: VertexOut;
    out.clip = view.view_proj * world;
    out.world_pos = world.xyz;
    out.normal = nm * normal;
    out.uv = uv;
    // Mirrored transforms flip the bitangent handedness.
    let mirror = select(1.0, -1.0, determinant(mm) < 0.0) * skin_mirror;
    out.tangent = vec4<f32>(mm * tangent.xyz, tangent.w * mirror);
    out.draw = draw_index;
    out.color = color;
    out.mirror = skin_mirror;
    out.lightmap_uv = vec2<f32>(0.0);
    return out;
}

// Whether the fragment shows the front of its surface. For draws flagged in `alpha.z`
// (culling disabled because their joints mix mirrored and unmirrored transforms) the
// rasterizer's winding is corrected by the vertex's mirror sign.
fn facing(in: VertexOut, front: bool) -> bool {
    if draws[in.draw].alpha.z > 0.5 && in.mirror < 0.0 {
        return !front;
    }
    return front;
}

@vertex
fn vs_main(in: VertexIn) -> VertexOut {
    let draw = instance_indices[in.instance];
    var out = finish_vertex(draw, in.position, in.normal, in.uv, in.tangent, in.color, 1.0);
    out.lightmap_uv = lightmap_uv(draw, in.vertex);
    return out;
}

// Wireframe lines: the regular vertex output pulled 0.2 % towards the camera in depth
// (reversed Z: larger is nearer) so edges win the depth test against their own faces.
@vertex
fn vs_wire(in: VertexIn) -> VertexOut {
    var out = finish_vertex(instance_indices[in.instance], in.position, in.normal, in.uv, in.tangent, in.color, 1.0);
    out.clip.z = min(out.clip.z * 1.002, out.clip.w);
    return out;
}

// Shadow casters: position only, depth-only pipeline.
@vertex
fn vs_shadow(in: VertexIn) -> @builtin(position) vec4<f32> {
    return view.view_proj * displaced_world(instance_indices[in.instance], in.position, in.normal, in.uv, in.color);
}

// The slim vertex stream (`SlimVertex`): what the prepass and shadow casters of opaque
// rigid meshes read with the built-in shader (no custom `vertex` hook), 20 bytes a vertex
// instead of 64.
struct SlimIn {
    @location(0) position: vec3<f32>,
    // Snorm16x4, w unused.
    @location(1) normal: vec4<f32>,
    @builtin(instance_index) instance: u32,
};

// Only the position of the slim stream (shadow casters).
struct SlimPositionIn {
    @location(0) position: vec3<f32>,
    @builtin(instance_index) instance: u32,
};

struct SlimOut {
    // Computed exactly as in `finish_vertex`, so the forward pass meets the same depth.
    @builtin(position) @invariant clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) @interpolate(flat) draw: u32,
};

@vertex
fn vs_prepass_slim(in: SlimIn) -> SlimOut {
    let draw = instance_indices[in.instance];
    let d = draws[draw];
    let world = displaced_world(draw, in.position, in.normal.xyz, vec2<f32>(0.0), vec4<f32>(1.0));
    let nm = mat3x3<f32>(d.normal_matrix[0].xyz, d.normal_matrix[1].xyz, d.normal_matrix[2].xyz);
    var out: SlimOut;
    out.clip = view.view_proj * world;
    out.normal = nm * in.normal.xyz;
    out.draw = draw;
    return out;
}

@vertex
fn vs_shadow_slim(in: SlimPositionIn) -> @builtin(position) vec4<f32> {
    let draw = instance_indices[in.instance];
    return view.view_proj * displaced_world(draw, in.position, vec3<f32>(0.0, 1.0, 0.0), vec2<f32>(0.0), vec4<f32>(1.0));
}

// ---------------------------------------------------------------------------------------------
// Skinning and morph targets.

// Morph-target deltas of the mesh, [vertex][target][position, normal] (w unused).
@group(3) @binding(0) var<storage, read> morph_deltas: array<vec4<f32>>;

struct DeformedIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
    @location(4) color: vec4<f32>,
    @location(5) joints: vec4<u32>,
    @location(6) weights: vec4<f32>,
    @builtin(instance_index) instance: u32,
    @builtin(vertex_index) vertex: u32,
};

struct Deformed {
    position: vec3<f32>,
    normal: vec3<f32>,
    tangent: vec3<f32>,
    // -1 when the skinning matrix mirrors the vertex.
    mirror: f32,
};

// Applies the draw's morph weights, then its joint palette (relative to the mesh, so the
// bind pose is the identity). Joint indices are clamped to the palette and weights are
// renormalized; a vertex without weight keeps its bind pose.
fn deform_vertex(in: DeformedIn, d: DrawData) -> Deformed {
    var p = in.position;
    var n = in.normal;
    var t = in.tangent.xyz;
    let targets = d.deform.w;
    if targets > 0u {
        let base = in.vertex * targets;
        for (var i = 0u; i < targets; i++) {
            let w = morph_weights[d.deform.z + i];
            if w != 0.0 {
                let o = (base + i) * 2u;
                p += w * morph_deltas[o].xyz;
                n += w * morph_deltas[o + 1u].xyz;
            }
        }
    }
    let count = d.deform.y;
    let total = in.weights.x + in.weights.y + in.weights.z + in.weights.w;
    var mirror = 1.0;
    if count > 0u && total > 1e-6 {
        let w = in.weights / total;
        let last = count - 1u;
        let o = d.deform.x;
        let m = joint_matrices[o + min(in.joints.x, last)] * w.x
            + joint_matrices[o + min(in.joints.y, last)] * w.y
            + joint_matrices[o + min(in.joints.z, last)] * w.z
            + joint_matrices[o + min(in.joints.w, last)] * w.w;
        // `m` holds the blended matrix's rows (see `joint_matrices`).
        p = vec4<f32>(p, 1.0) * m;
        let m3 = transpose(mat3x3<f32>(m[0].xyz, m[1].xyz, m[2].xyz));
        // Normals use the inverse transpose (the cofactor matrix, sign-corrected), exact
        // under non-uniform and mirrored joint scale.
        let det = determinant(m3);
        mirror = select(1.0, -1.0, det < 0.0);
        let cofactor = mat3x3<f32>(cross(m3[1], m3[2]), cross(m3[2], m3[0]), cross(m3[0], m3[1]));
        n = cofactor * n * mirror;
        t = m3 * t;
    }
    return Deformed(p, n, t, mirror);
}

@vertex
fn vs_main_deformed(in: DeformedIn) -> VertexOut {
    let draw_index = instance_indices[in.instance];
    let v = deform_vertex(in, draws[draw_index]);
    return finish_vertex(draw_index, v.position, v.normal, in.uv, vec4<f32>(v.tangent, in.tangent.w), in.color, v.mirror);
}

@vertex
fn vs_wire_deformed(in: DeformedIn) -> VertexOut {
    let draw_index = instance_indices[in.instance];
    let v = deform_vertex(in, draws[draw_index]);
    var out = finish_vertex(draw_index, v.position, v.normal, in.uv, vec4<f32>(v.tangent, in.tangent.w), in.color, v.mirror);
    out.clip.z = min(out.clip.z * 1.002, out.clip.w);
    return out;
}

@vertex
fn vs_shadow_deformed(in: DeformedIn) -> @builtin(position) vec4<f32> {
    let draw_index = instance_indices[in.instance];
    let v = deform_vertex(in, draws[draw_index]);
    return view.view_proj * displaced_world(draw_index, v.position, v.normal, in.uv, in.color);
}

// Inverted-hull outlines: back faces pushed out along the screen-space normal by the
// draw's outline width in pixels (constant on screen at any distance).
struct OutlineOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) @interpolate(flat) draw: u32,
};

fn outline_vertex(draw_index: u32, position: vec3<f32>, normal: vec3<f32>, uv: vec2<f32>, color: vec4<f32>) -> OutlineOut {
    let d = draws[draw_index];
    let world = displaced_world(draw_index, position, normal, uv, color);
    let nm = mat3x3<f32>(d.normal_matrix[0].xyz, d.normal_matrix[1].xyz, d.normal_matrix[2].xyz);
    var clip = view.view_proj * world;
    let clip_n = (view.view_proj * vec4<f32>(nm * normal, 0.0)).xy;
    let len = length(clip_n);
    if len > 1e-8 {
        clip = vec4<f32>(clip.xy + clip_n / len * d.outline.w * 2.0 * view.viewport.zw * clip.w, clip.zw);
    }
    var out: OutlineOut;
    out.clip = clip;
    out.world_pos = world.xyz;
    out.draw = draw_index;
    return out;
}

@vertex
fn vs_outline(in: VertexIn) -> OutlineOut {
    return outline_vertex(instance_indices[in.instance], in.position, in.normal, in.uv, in.color);
}

@vertex
fn vs_outline_deformed(in: DeformedIn) -> OutlineOut {
    let draw_index = instance_indices[in.instance];
    let v = deform_vertex(in, draws[draw_index]);
    return outline_vertex(draw_index, v.position, v.normal, in.uv, in.color);
}

// Depth + view-space normal prepass (feeds SSAO).
fn prepass_normal(in: VertexOut, front: bool) -> vec4<f32> {
    return pack_world_normal(in.normal, in.draw, front);
}

fn pack_world_normal(normal: vec3<f32>, draw: u32, front: bool) -> vec4<f32> {
    var n = normalize(normal);
    if !front {
        n = -n;
    }
    let vn = normalize((view.view * vec4<f32>(n, 0.0)).xyz);
    // Octahedral normal and the draw's decal layers (`normal_pack.wgsl`).
    return pack_prepass_normal(vn, u32(draws[draw].emissive.w));
}

@fragment
fn fs_prepass(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return prepass_normal(in, facing(in, front));
}

// The prepass of the slim stream. Rigid vertices are never mirrored by skinning, so the
// rasterizer's facing is the surface's (see `facing`).
@fragment
fn fs_prepass_slim(in: SlimOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return pack_world_normal(in.normal, in.draw, front);
}

// ---------------------------------------------------------------------------------------------
// Forward PBR shading.

@group(1) @binding(0) var t_base_color: texture_2d<f32>;
@group(1) @binding(1) var t_metallic_roughness: texture_2d<f32>;
@group(1) @binding(2) var t_normal: texture_2d<f32>;
@group(1) @binding(3) var t_occlusion: texture_2d<f32>;
@group(1) @binding(4) var t_emissive: texture_2d<f32>;
// One sampler per texture (glTF samplers and material slots choose filter and wrap per
// texture); `s_material` is the base colour's.
@group(1) @binding(5) var s_material: sampler;
// KHR_texture_transform rows per texture (base color, metallic-roughness, normal, occlusion,
// emissive): uv' = (dot(row0.xyz, (uv, 1)), dot(row1.xyz, (uv, 1))).
@group(1) @binding(6) var<uniform> uv_transforms: array<vec4<f32>, 10>;
@group(1) @binding(11) var s_metallic_roughness: sampler;
@group(1) @binding(12) var s_normal: sampler;
@group(1) @binding(13) var s_occlusion: sampler;
@group(1) @binding(14) var s_emissive: sampler;

fn material_uv(slot: u32, uv: vec2<f32>) -> vec2<f32> {
    let h = vec3<f32>(uv, 1.0);
    return vec2<f32>(dot(uv_transforms[slot * 2u].xyz, h), dot(uv_transforms[slot * 2u + 1u].xyz, h));
}

// How far apart texture atlas cells are in UV units (`TextureAtlas::SPAN`).
const ATLAS_SPAN: f32 = 1024.0;

// Samples texture slot `slot` of the material at mesh UV `uv`. Atlas materials (columns in
// `uv_transforms[0].w`, rows in `[1].w`, inset in `[2].w`) read the UV's cell and repeat
// within it, with the gradients of the unwrapped position so seams between repeats pick
// the mip level of their neighbours; the others apply the slot's UV transform.
//
// An atlas footprint is capped where the cell's margin shrinks to half a texel: past that
// mip level a texel would mix in the neighbouring cells (a far, densely repeated face then
// shows the cell's coarsest clean level instead of a blend of the whole atlas).
fn material_texel(t: texture_2d<f32>, s: sampler, slot: u32, uv: vec2<f32>) -> vec4<f32> {
    let grid = vec2<f32>(uv_transforms[0].w, uv_transforms[1].w);
    if grid.x < 0.5 {
        return textureSample(t, s, material_uv(slot, uv));
    }
    // Rounded with half a repeat to spare: multisampled edge pixels interpolate a little
    // outside the triangle, and a position just below 0 still belongs to its own cell
    // (`fract` wraps it to the far side of the repeat).
    let cell = floor((uv + vec2<f32>(0.5)) / ATLAS_SPAN);
    let local = uv - cell * ATLAS_SPAN;
    let inset = uv_transforms[2].w;
    let scale = (1.0 - 2.0 * inset) / grid;
    let at = (cell + vec2<f32>(inset)) / grid + fract(local) * scale;
    let dims = vec2<f32>(textureDimensions(t));
    let gx = dpdx(local) * scale;
    let gy = dpdy(local) * scale;
    let footprint = max(length(gx * dims), length(gy * dims));
    let cell_texels = min(dims.x / grid.x, dims.y / grid.y);
    let widest = max(cell_texels * 2.0 * inset, 1.0);
    let k = min(1.0, widest / max(footprint, 1e-8));
    return textureSampleGrad(t, s, at, gx * k, gy * k);
}

const MAX_LOCAL_LIGHTS: u32 = 128u;
const MAX_DIR_LIGHTS: u32 = 4u;
// Slightly below the largest half float (65504).
const MAX_HDR: f32 = 65000.0;
const MAX_CASCADES: u32 = 4u;

// Debug view ids (`DebugView::shader_id`).
const VIEW_LIT: u32 = 0u;
const VIEW_UNLIT: u32 = 1u;
const VIEW_LIGHTING_ONLY: u32 = 2u;
const VIEW_NORMALS: u32 = 3u;
const VIEW_ROUGHNESS: u32 = 4u;
const VIEW_METALLIC: u32 = 5u;
const VIEW_AO: u32 = 6u;
const VIEW_LIGHT_COMPLEXITY: u32 = 9u;
const VIEW_INDIRECT: u32 = 10u;
const VIEW_REFLECTIONS: u32 = 11u;
const VIEW_LIGHTMAP_DENSITY: u32 = 12u;

struct LocalLight {
    // xyz: position, w: range.
    position_range: vec4<f32>,
    // rgb: color * intensity, w: first shadow tile (-1: unshadowed).
    color_shadow: vec4<f32>,
    // xyz: spot axis, w: 0 point, 1 spot.
    direction_kind: vec4<f32>,
    // x: cone scale, y: cone offset (point lights: 0, 1), z: IES profile layer, w: cookie
    // layer (light textures, -1: none).
    cone: vec4<f32>,
    // xyz: right axis (profile 0° horizontal, cookie +u), w: 1 / tan(outer angle).
    basis: vec4<f32>,
};

struct DirLight {
    // xyz: unit vector towards the light.
    direction: vec4<f32>,
    // rgb: color * intensity.
    color: vec4<f32>,
};

struct ShadowTile {
    view_proj: mat4x4<f32>,
    // xy: atlas UV of the top-left corner, z: size in UV.
    rect: vec4<f32>,
    // x: texel world size at distance 1, y: depth bias (texels), z: normal bias (texels).
    params: vec4<f32>,
};

struct Lights {
    // xyz: unit vector towards the light, w: 1 when a sun is present.
    sun_direction: vec4<f32>,
    // rgb: color * intensity, w: 1 when sun shadows are enabled.
    sun_color: vec4<f32>,
    cascade_view_proj: array<mat4x4<f32>, 4>,
    // View-space far distance of each cascade.
    cascade_splits: vec4<f32>,
    // World-space texel size of each cascade.
    cascade_texel: vec4<f32>,
    // Depth bias (shadow clip space) of each cascade.
    cascade_bias: vec4<f32>,
    // x: normal bias (texels), y: PCF radius (texels), z: cascade count, w: 1 / resolution.
    shadow_params: vec4<f32>,
    // x: fade start distance, y: max shadow distance, z: 1 when cascades are picked by the
    // distance from the camera (a capture's omnidirectional cascades) instead of view depth.
    shadow_fade: vec4<f32>,
    // x: IBL intensity, y: max prefiltered mip, z: SSAO enabled, w: SSAO direct strength.
    env_params: vec4<f32>,
    // x, y: cos/sin of the environment rotation, z: debug view id.
    env_rotation: vec4<f32>,
    // rgb: environment (visible sky) tint, for the fog's sky colour.
    env_tint: vec4<f32>,
    // rgb: tint x intensity of the image-based light (sky tint x IBL tint x IBL intensity).
    ibl_tint: vec4<f32>,
    // rgb: flat ambient radiance added to every surface (diffuse and specular).
    ambient_light: vec4<f32>,
    // x: local light count, y: additional directional light count.
    counts: vec4<u32>,
    // x: local PCF radius (atlas texels), y: 1 / atlas size.
    local_shadow: vec4<f32>,
    // The primary sun's cookie: u = dot(world, xyz) + w, v likewise, x: layer (-1: none).
    sun_cookie_u: vec4<f32>,
    sun_cookie_v: vec4<f32>,
    sun_cookie: vec4<f32>,
    dir_lights: array<DirLight, 4>,
    local_lights: array<LocalLight, 128>,
    shadow_tiles: array<ShadowTile, 64>,
};

struct Fog {
    // rgb: color, w: mode (0 linear, 1 exp, 2 exp2).
    color_mode: vec4<f32>,
    // x: density, y: start, z: end, w: max opacity.
    params: vec4<f32>,
    // x: height fog enabled, y: reference height, z: density, w: falloff.
    height: vec4<f32>,
    // x: enabled, y: sky tint, z: sun scattering, w: sky amount.
    extra: vec4<f32>,
    // xyz: towards the sun, w: sun present.
    sun_direction: vec4<f32>,
    // rgb: sun color * intensity.
    sun_color: vec4<f32>,
};

@group(2) @binding(0) var<uniform> lights: Lights;
@group(2) @binding(1) var t_shadow: texture_depth_2d_array;
@group(2) @binding(2) var s_shadow: sampler_comparison;
@group(2) @binding(3) var t_irradiance: texture_cube<f32>;
@group(2) @binding(4) var t_prefiltered: texture_cube<f32>;
// Layer 0: split-sum BRDF (x = N.V, y = perceptual roughness); layers 1 and 2: the area
// lights' LTC tables (`area.wgsl`).
@group(2) @binding(5) var t_brdf_lut: texture_2d_array<f32>;
@group(2) @binding(6) var s_ibl: sampler;
@group(2) @binding(7) var t_ssao: texture_2d<f32>;
@group(2) @binding(8) var<uniform> fog: Fog;
@group(2) @binding(9) var t_local_shadow: texture_depth_2d;

struct Probe {
    // World to the unit box [-1, 1]^3.
    world_to_box: mat4x4<f32>,
    // xyz: capture position, w: highest prefiltered mip.
    capture_mips: vec4<f32>,
    // xyz: world half extents, w: blend distance.
    extents_blend: vec4<f32>,
    // x: intensity, y: 1 with box projection.
    params: vec4<f32>,
};

struct Probes {
    count: vec4<u32>,
    // MAX_FRAME_PROBES (effects.rs).
    probes: array<Probe, 8>,
};

@group(2) @binding(10) var<uniform> probes: Probes;
// Probe atlases: one cube per slot.
@group(2) @binding(11) var t_probe_spec: texture_cube_array<f32>;
@group(2) @binding(12) var t_probe_irr: texture_cube_array<f32>;

fn probe_specular(slot: u32, dir: vec3<f32>, lod: f32) -> vec3<f32> {
    return textureSampleLevel(t_probe_spec, s_ibl, dir, i32(slot), lod).rgb;
}

fn probe_irradiance(slot: u32, dir: vec3<f32>) -> vec3<f32> {
    return textureSampleLevel(t_probe_irr, s_ibl, dir, i32(slot), 0.0).rgb;
}

// Weight of a probe at a world point: 0 outside its box, fading in over the blend distance.
fn probe_weight(p: Probe, world_pos: vec3<f32>) -> f32 {
    let local = (p.world_to_box * vec4<f32>(world_pos, 1.0)).xyz;
    let a = abs(local);
    if any(a > vec3<f32>(1.0)) {
        return 0.0;
    }
    if p.extents_blend.w <= 1e-5 {
        return 1.0;
    }
    let inside = (vec3<f32>(1.0) - a) * p.extents_blend.xyz;
    let d = min(inside.x, min(inside.y, inside.z));
    return clamp(d / p.extents_blend.w, 0.0, 1.0);
}

// Parallax-corrected lookup direction: the reflection ray leaves the box at t (the same
// parameter in box and world space, the map is affine) and the cubemap is sampled towards
// that exit point as seen from the capture position.
fn probe_direction(p: Probe, world_pos: vec3<f32>, r: vec3<f32>) -> vec3<f32> {
    if p.params.y < 0.5 {
        return r;
    }
    let lp = (p.world_to_box * vec4<f32>(world_pos, 1.0)).xyz;
    let lr = (p.world_to_box * vec4<f32>(r, 0.0)).xyz;
    let safe = select(lr, vec3<f32>(1e-6), abs(lr) < vec3<f32>(1e-6));
    let exit = (select(vec3<f32>(-1.0), vec3<f32>(1.0), safe > vec3<f32>(0.0)) - lp) / safe;
    let t = max(min(exit.x, min(exit.y, exit.z)), 0.0);
    return world_pos + r * t - p.capture_mips.xyz;
}

// ---------------------------------------------------------------------------------------------
// Baked lightmaps (`lightmap/`, `renderer/lightmaps.rs`).

// Every page's texels: x irradiance / pi (RGB9E5), y mean light direction (RGBA8,
// xyz * 0.5 + 0.5). A storage buffer, filtered by hand: the fragment stage has no sampled
// texture left (see the lighting layout).
@group(2) @binding(25) var<storage, read> lightmap_texels: array<vec2<u32>>;

// The light the shaded fragment's lightmap gives (rgb), w 1 when it has one. Set by `shade`
// before the ambient light is looked up.
var<private> lightmap_light: vec4<f32>;

fn decode_rgb9e5(v: u32) -> vec3<f32> {
    let scale = exp2(f32(v >> 27u) - 24.0);
    return vec3<f32>(f32(v & 0x1ffu), f32((v >> 9u) & 0x1ffu), f32((v >> 18u) & 0x1ffu)) * scale;
}

// Irradiance (rgb) and mean light direction of a lightmap at `uv`, bilinearly filtered.
// `lm`: the draw's first UV, base vertex, first texel of its page and the page size.
fn sample_lightmap(lm: vec4<u32>, uv: vec2<f32>) -> array<vec3<f32>, 2> {
    let size = i32(max(lm.w, 1u));
    let p = uv * f32(size) - vec2<f32>(0.5);
    let base = vec2<i32>(floor(p));
    let f = p - floor(p);
    var light = vec3<f32>(0.0);
    var dir = vec3<f32>(0.0);
    for (var k = 0; k < 4; k++) {
        let o = vec2<i32>(k & 1, k >> 1u);
        let t = clamp(base + o, vec2<i32>(0), vec2<i32>(size - 1));
        let w = select(1.0 - f.x, f.x, o.x == 1) * select(1.0 - f.y, f.y, o.y == 1);
        let texel = lightmap_texels[lm.z + u32(t.y) * u32(size) + u32(t.x)];
        light += decode_rgb9e5(texel.x) * w;
        dir += (unpack4x8unorm(texel.y).xyz * 2.0 - vec3<f32>(1.0)) * w;
    }
    return array<vec3<f32>, 2>(light, dir);
}

// The lightmap's light for shading normal `n`: the baked light, re-weighted towards the
// direction it came from as `n` turns away from the normal it was baked for (`baked_n`),
// so normal maps keep their relief under baked light.
fn lightmap_irradiance(lm: vec4<u32>, uv: vec2<f32>, n: vec3<f32>, baked_n: vec3<f32>) -> vec3<f32> {
    let s = sample_lightmap(lm, uv);
    let shaded = max(dot(n, s[1]) + 0.5, 0.0);
    let baked = max(dot(baked_n, s[1]) + 0.5, 0.1);
    return s[0] * (shaded / baked);
}

// Image-based light from the probes covering a point, layered in slot order (highest
// priority, then smallest volume first: see `select_probes`), with the sky lighting the
// uncovered remainder.
struct Ambient {
    radiance: vec3<f32>,
    irradiance: vec3<f32>,
};

fn ambient_light(world_pos: vec3<f32>, n: vec3<f32>, r: vec3<f32>, perceptual_roughness: f32) -> Ambient {
    let tint = lights.ibl_tint.rgb;
    var remaining = 1.0;
    var radiance = vec3<f32>(0.0);
    var irradiance = vec3<f32>(0.0);
    let count = min(probes.count.x, 8u);
    for (var i = 0u; i < count; i++) {
        let p = probes.probes[i];
        let w = probe_weight(p, world_pos) * remaining;
        if w > 0.0 {
            let dir = probe_direction(p, world_pos, r);
            radiance += w * p.params.x * probe_specular(i, dir, perceptual_roughness * p.capture_mips.w);
            irradiance += w * p.params.x * probe_irradiance(i, n);
            remaining -= w;
        }
    }
    // Baked irradiance volumes replace the diffuse light of probes and sky inside them, and
    // a lightmapped surface's lightmap replaces all three.
    var gi_light = gi_irradiance(world_pos, n);
    if lightmap_light.w > 0.0 {
        gi_light = vec4<f32>(lightmap_light.rgb, 1.0);
    }
    if remaining > 0.0 {
        let lod = perceptual_roughness * lights.env_params.y;
        let sky_irradiance = textureSampleLevel(t_irradiance, s_ibl, env_dir(n), 0.0).rgb * tint;
        var sky_radiance = textureSampleLevel(t_prefiltered, s_ibl, env_dir(r), lod).rgb * tint;
        if gi_light.w > 0.0 {
            // Where the volume says little light arrives (indoors) the sky cannot be seen
            // in reflections either: scale the sky's specular by the same ratio.
            // gi_light.rgb is already weighted by w (the blend below applies w once).
            let lum = vec3<f32>(0.2126, 0.7152, 0.0722);
            let volume_light = gi_light.rgb / max(gi_light.w, 1e-4);
            let ratio = clamp(dot(volume_light, lum) / max(dot(sky_irradiance, lum), 1e-4), 0.0, 1.0);
            sky_radiance *= mix(1.0, ratio, gi_light.w);
        }
        radiance += remaining * sky_radiance;
        irradiance += remaining * sky_irradiance;
    }
    irradiance = gi_light.rgb + (1.0 - gi_light.w) * irradiance;
    // Flat ambient light: the same radiance from every direction, so it is both the
    // irradiance (cosine-weighted average) and the radiance of every reflection.
    let flat = lights.ambient_light.rgb;
    return Ambient(radiance + flat, irradiance + flat);
}

// Poisson disc for shadow filtering. The first four taps are the outermost, one per
// quadrant, and the fifth is next to the centre: when these five agree the kernel is
// treated as uniformly lit or shadowed (`shadow_early_out`).
var<private> POISSON: array<vec2<f32>, 16> = array<vec2<f32>, 16>(
    vec2<f32>(-0.94201624, -0.39906216), vec2<f32>(0.94558609, -0.76890725),
    vec2<f32>(0.97484398, 0.75648379), vec2<f32>(-0.81409955, 0.91437590),
    vec2<f32>(0.14383161, -0.14100790), vec2<f32>(-0.09418410, -0.92938870),
    vec2<f32>(0.34495938, 0.29387760), vec2<f32>(-0.91588581, 0.45771432),
    vec2<f32>(-0.81544232, -0.87912464), vec2<f32>(-0.38277543, 0.27676845),
    vec2<f32>(0.44323325, -0.97511554), vec2<f32>(0.53742981, -0.47373420),
    vec2<f32>(-0.26496911, -0.41893023), vec2<f32>(0.79197514, 0.19090188),
    vec2<f32>(-0.24188840, 0.99706507), vec2<f32>(0.19984126, 0.78641367),
);

fn d_ggx(n_dot_h: f32, a: f32) -> f32 {
    let a2 = a * a;
    let f = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * f * f);
}

fn v_smith_ggx_correlated(n_dot_v: f32, n_dot_l: f32, a: f32) -> f32 {
    let a2 = a * a;
    let gv = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    let gl = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / max(gv + gl, 1e-5);
}

fn f_schlick(v_dot_h: f32, f0: vec3<f32>) -> vec3<f32> {
    let f = pow(1.0 - v_dot_h, 5.0);
    return f0 + (vec3<f32>(1.0) - f0) * f;
}

// Cook-Torrance specular + Lambert diffuse for one light. Returns reflected radiance per unit
// incident irradiance (already multiplied by N.L).
fn brdf(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, diffuse_color: vec3<f32>, f0: vec3<f32>, a: f32) -> vec3<f32> {
    let h = normalize(v + l);
    let n_dot_l = clamp(dot(n, l), 0.0, 1.0);
    let n_dot_v = max(abs(dot(n, v)), 1e-4);
    let n_dot_h = clamp(dot(n, h), 0.0, 1.0);
    let v_dot_h = clamp(dot(v, h), 0.0, 1.0);
    let d = d_ggx(n_dot_h, a);
    let vis = v_smith_ggx_correlated(n_dot_v, n_dot_l, a);
    let f = f_schlick(v_dot_h, f0);
    let specular = d * vis * f;
    let diffuse = (vec3<f32>(1.0) - f) * diffuse_color / PI;
    return (diffuse + specular) * n_dot_l;
}

// Clearcoat, sheen and specular layers of a draw (`MaterialLayers::packed`).
struct Layers {
    // Specular strength (KHR_materials_specular), 1 for metals: scales the base layer's
    // Fresnel, so a dielectric with strength 0 reflects nothing even at grazing angles.
    spec_weight: f32,
    clearcoat: f32,
    // Clearcoat alpha (perceptual roughness squared).
    coat_a: f32,
    // Perceptual sheen roughness, kept off 0 where the Charlie lobe is singular.
    sheen_rough: f32,
    sheen: vec3<f32>,
}

// The layers of a draw at a pixel: specular strength and sheen roughness from the draw,
// clearcoat and sheen colour from the surface (the material's, or a custom `surface`'s).
fn draw_layers(d: DrawData, s: Surface, metallic: f32) -> Layers {
    let coat_rough = clamp(s.clearcoat_roughness, 0.03, 1.0);
    return Layers(
        mix(clamp(d.specular.w, 0.0, 1.0), 1.0, metallic),
        clamp(s.clearcoat, 0.0, 1.0),
        coat_rough * coat_rough,
        clamp(d.coat.z, 0.07, 1.0),
        clamp(s.sheen, vec3<f32>(0.0), vec3<f32>(1.0)),
    );
}

// Directional albedo of the sheen lobe, roughly (its average over view angles and
// roughness): how much light the sheen takes from the layers under it.
const SHEEN_ALBEDO: f32 = 0.157;

// "Charlie" sheen distribution (Estevez and Kulla, 2017).
fn d_charlie(n_dot_h: f32, rough: f32) -> f32 {
    let inv_a = 1.0 / (rough * rough);
    let sin2 = max(1.0 - n_dot_h * n_dot_h, 0.0078125);
    return (2.0 + inv_a) * pow(sin2, inv_a * 0.5) / (2.0 * PI);
}

// Neubelt and Pettineo's visibility term for the sheen lobe.
fn v_neubelt(n_dot_v: f32, n_dot_l: f32) -> f32 {
    return 1.0 / max(4.0 * (n_dot_l + n_dot_v - n_dot_l * n_dot_v), 1e-4);
}

// Kelemen's visibility term for the clearcoat lobe.
fn v_kelemen(l_dot_h: f32) -> f32 {
    return 0.25 / max(l_dot_h * l_dot_h, 1e-4);
}

// The clearcoat's Fresnel: a 4 % dielectric (IOR 1.5).
fn f_coat(cos_theta: f32, clearcoat: f32) -> f32 {
    return (0.04 + 0.96 * pow(1.0 - cos_theta, 5.0)) * clearcoat;
}

// How much of the layers under the sheen is left.
fn sheen_scaling(sheen: vec3<f32>) -> f32 {
    return 1.0 - max(sheen.r, max(sheen.g, sheen.b)) * SHEEN_ALBEDO;
}

// `brdf` with the material's layers: the base layer's Fresnel scaled by the specular
// strength, a sheen lobe that dims the base, and a clearcoat lobe on top that dims both
// where it reflects.
fn brdf_layers(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, diffuse_color: vec3<f32>, f0: vec3<f32>, a: f32, ly: Layers) -> vec3<f32> {
    let h = normalize(v + l);
    let n_dot_l = clamp(dot(n, l), 0.0, 1.0);
    let n_dot_v = max(abs(dot(n, v)), 1e-4);
    let n_dot_h = clamp(dot(n, h), 0.0, 1.0);
    let v_dot_h = clamp(dot(v, h), 0.0, 1.0);
    let f = f_schlick(v_dot_h, f0) * ly.spec_weight;
    let specular = d_ggx(n_dot_h, a) * v_smith_ggx_correlated(n_dot_v, n_dot_l, a) * f;
    let diffuse = (vec3<f32>(1.0) - f) * diffuse_color / PI;
    var c = diffuse + specular;
    if any(ly.sheen > vec3<f32>(0.0)) {
        c = c * sheen_scaling(ly.sheen) + ly.sheen * (d_charlie(n_dot_h, ly.sheen_rough) * v_neubelt(n_dot_v, n_dot_l));
    }
    if ly.clearcoat > 0.0 {
        let fc = f_coat(v_dot_h, ly.clearcoat);
        c = c * (1.0 - fc) + vec3<f32>(d_ggx(n_dot_h, ly.coat_a) * v_kelemen(v_dot_h) * fc);
    }
    return c * n_dot_l;
}

// World direction -> environment direction (the environment is rotated around +Y).
fn env_dir(d: vec3<f32>) -> vec3<f32> {
    let c = lights.env_rotation.x;
    let s = lights.env_rotation.y;
    return vec3<f32>(c * d.x - s * d.z, d.y, s * d.x + c * d.z);
}

// Shadow of the sun at a point from one cascade, filtered with `taps` Poisson samples (1:
// a single bilinear comparison, as volumetric fog uses).
fn shadow_cascade(world_pos: vec3<f32>, geo_normal: vec3<f32>, n_dot_l: f32, cascade: u32) -> f32 {
    return shadow_cascade_taps(world_pos, geo_normal, n_dot_l, cascade, 16u);
}

fn shadow_cascade_taps(world_pos: vec3<f32>, geo_normal: vec3<f32>, n_dot_l: f32, cascade: u32, taps: u32) -> f32 {
    let texel = lights.cascade_texel[cascade];
    // Normal offset grows at grazing angles where acne is worst.
    let offset_scale = lights.shadow_params.x * texel * (1.0 + 2.0 * (1.0 - n_dot_l));
    let p = world_pos + geo_normal * offset_scale;
    let clip = lights.cascade_view_proj[cascade] * vec4<f32>(p, 1.0);
    let ndc = clip.xyz / clip.w;
    let uv = ndc.xy * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
    let depth = ndc.z - lights.cascade_bias[cascade];
    if any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) || depth > 1.0 {
        return 1.0;
    }
    if taps <= 1u {
        return textureSampleCompareLevel(t_shadow, s_shadow, uv, i32(cascade), depth);
    }
    let radius = lights.shadow_params.y * lights.shadow_params.w;
    let n = min(taps, 16u);
    var sum = 0.0;
    for (var i = 0u; i < min(n, 5u); i++) {
        sum += textureSampleCompareLevel(t_shadow, s_shadow, uv + POISSON[i] * radius, i32(cascade), depth);
    }
    if shadow_early_out(sum, n) {
        return sum * 0.2;
    }
    for (var i = 5u; i < n; i++) {
        sum += textureSampleCompareLevel(t_shadow, s_shadow, uv + POISSON[i] * radius, i32(cascade), depth);
    }
    return sum / f32(n);
}

fn sun_shadow(world_pos: vec3<f32>, geo_normal: vec3<f32>, n_dot_l: f32, depth_in: f32) -> f32 {
    // Captures share omnidirectional cascades between their faces: spheres around the
    // capture point, picked by distance.
    let view_depth = select(depth_in, distance(world_pos, view.camera_pos.xyz), lights.shadow_fade.z > 0.5);
    if lights.sun_color.w < 0.5 || view_depth >= lights.shadow_fade.y {
        return 1.0;
    }
    let count = u32(lights.shadow_params.z);
    var cascade = count - 1u;
    for (var i = 0u; i < count; i++) {
        if view_depth < lights.cascade_splits[i] {
            cascade = i;
            break;
        }
    }
    var s = shadow_cascade(world_pos, geo_normal, n_dot_l, cascade);
    // Blend into the next cascade near the end of this one to hide the seam.
    if cascade + 1u < count {
        let split_end = lights.cascade_splits[cascade];
        let split_start = select(0.0, lights.cascade_splits[max(cascade, 1u) - 1u], cascade > 0u);
        let band = (split_end - split_start) * 0.1;
        let t = clamp((view_depth - (split_end - band)) / band, 0.0, 1.0);
        if t > 0.0 {
            s = mix(s, shadow_cascade(world_pos, geo_normal, n_dot_l, cascade + 1u), t);
        }
    }
    let fade = clamp((view_depth - lights.shadow_fade.x) / max(lights.shadow_fade.y - lights.shadow_fade.x, 1e-3), 0.0, 1.0);
    return mix(s, 1.0, fade);
}

// Early out of a 16-tap shadow filter after its first five taps (`sum` of their bilinear
// comparisons: four outer ones and one at the centre). When all five agree the fragment is
// away from shadow edges and the other eleven taps (inside the same disc) agree too; only
// penumbra fragments pay for the whole kernel, lit floors and shadowed walls take five
// taps. The centre tap keeps the shadow of a caster narrower than the kernel (a pole, a
// rope) that all four outer taps straddle; what is lost is the faint outer blur of such
// thin shadows.
fn shadow_early_out(sum: f32, taps: u32) -> bool {
    return taps > 5u && (sum < 1e-4 || sum > 5.0 - 1e-4);
}

// Shadow of a point or spot light from its atlas tile(s). Point lights pick the cube face by
// the major axis of the light-to-fragment vector.
fn local_shadow(light: LocalLight, world_pos: vec3<f32>, geo_n: vec3<f32>, l: vec3<f32>) -> f32 {
    return local_shadow_taps(light, world_pos, geo_n, l, 16u);
}

// `local_shadow` with `taps` Poisson samples (1: a single bilinear comparison).
fn local_shadow_taps(light: LocalLight, world_pos: vec3<f32>, geo_n: vec3<f32>, l: vec3<f32>, taps: u32) -> f32 {
    let first = light.color_shadow.w;
    if first < 0.0 {
        return 1.0;
    }
    var tile_index = u32(first);
    let to_frag = world_pos - light.position_range.xyz;
    var axis_dist = 0.0;
    if light.direction_kind.w > 0.5 {
        axis_dist = dot(to_frag, light.direction_kind.xyz);
    } else {
        let a = abs(to_frag);
        if a.x >= a.y && a.x >= a.z {
            tile_index += select(1u, 0u, to_frag.x > 0.0);
            axis_dist = a.x;
        } else if a.y >= a.z {
            tile_index += select(3u, 2u, to_frag.y > 0.0);
            axis_dist = a.y;
        } else {
            tile_index += select(5u, 4u, to_frag.z > 0.0);
            axis_dist = a.z;
        }
    }
    let tile = lights.shadow_tiles[min(tile_index, 63u)];
    let texel = tile.params.x * max(axis_dist, 1e-3);
    let n_dot_l = clamp(dot(geo_n, l), 0.0, 1.0);
    let p = world_pos
        + geo_n * (tile.params.z * texel * (1.0 + 2.0 * (1.0 - n_dot_l)))
        + l * (tile.params.y * texel);
    let clip = tile.view_proj * vec4<f32>(p, 1.0);
    if clip.w <= 1e-6 {
        return 1.0;
    }
    let ndc = clip.xyz / clip.w;
    if any(abs(ndc.xy) > vec2<f32>(1.0)) || ndc.z > 1.0 || ndc.z < 0.0 {
        return 1.0;
    }
    let uv = tile.rect.xy + (ndc.xy * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5)) * tile.rect.z;
    let half_texel = vec2<f32>(lights.local_shadow.y * 0.5);
    let lo = tile.rect.xy + half_texel;
    let hi = tile.rect.xy + vec2<f32>(tile.rect.z) - half_texel;
    if taps <= 1u {
        return textureSampleCompareLevel(t_local_shadow, s_shadow, clamp(uv, lo, hi), ndc.z);
    }
    let radius = lights.local_shadow.x * lights.local_shadow.y;
    let n = min(taps, 16u);
    var sum = 0.0;
    for (var i = 0u; i < min(n, 5u); i++) {
        sum += textureSampleCompareLevel(t_local_shadow, s_shadow, clamp(uv + POISSON[i] * radius, lo, hi), ndc.z);
    }
    if shadow_early_out(sum, n) {
        return sum * 0.2;
    }
    for (var i = 5u; i < n; i++) {
        sum += textureSampleCompareLevel(t_local_shadow, s_shadow, clamp(uv + POISSON[i] * radius, lo, hi), ndc.z);
    }
    return sum / f32(n);
}

// A custom light result made safe: non-finite light adds nothing, negative light is
// clamped away.
fn safe_light(c: vec3<f32>) -> vec3<f32> {
    if !finite3(c) {
        return vec3<f32>(0.0);
    }
    return clamp(c, vec3<f32>(0.0), vec3<f32>(MAX_HDR));
}

// Banded light ramp of toon materials: `bands` lit steps above the dark tone with edges
// softened by `smoothness`.
fn toon_ramp(x: f32, bands: f32, smoothness: f32) -> f32 {
    let t = clamp(x, 0.0, 1.0) * bands;
    let i = floor(t);
    let w = max(smoothness, 1e-3) * 0.5;
    return clamp((i + smoothstep(0.5 - w, 0.5 + w, t - i)) / bands, 0.0, 1.0);
}

// One light on a toon material: banded diffuse (shadowing and N.L share the ramp, so the
// shadow edge is a band edge too) plus a hard highlight. Radiance per unit light color.
fn toon_light(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, diffuse_color: vec3<f32>, highlight: vec3<f32>, a: f32, visibility: f32, toon: vec4<f32>) -> vec3<f32> {
    let lit = clamp(dot(n, l), 0.0, 1.0) * visibility;
    let ramp = toon_ramp(lit, toon.x, toon.y);
    var spec = vec3<f32>(0.0);
    if toon.z > 0.0 {
        let h = normalize(v + l);
        let gloss = 2.0 / max(a * a, 1e-3);
        let hl = pow(clamp(dot(n, h), 0.0, 1.0), gloss) * ramp;
        let w = max(toon.y, 0.02) * 0.5;
        spec = highlight * toon.z * smoothstep(0.5 - w, 0.5 + w, hl);
    }
    return diffuse_color / PI * ramp + spec;
}

fn range_attenuation(distance: f32, range: f32) -> f32 {
    let r = distance / max(range, 1e-4);
    let r4 = r * r * r * r;
    let w = clamp(1.0 - r4, 0.0, 1.0);
    return w * w / max(distance * distance, 1e-4);
}

// Spot cone factor (1 for point lights) times the light's IES profile.
fn cone_attenuation(light: LocalLight, l: vec3<f32>) -> f32 {
    let cd = dot(light.direction_kind.xyz, -l);
    let t = clamp(cd * light.cone.x + light.cone.y, 0.0, 1.0);
    var f = select(1.0, t * t, light.direction_kind.w > 0.5);
    if light.cone.z >= 0.0 && f > 0.0 {
        // Vertical angle from the nadir (the axis) along x, horizontal angle around it
        // from the right axis along y (`ies.rs`).
        let right = light.basis.xyz;
        let up = cross(right, light.direction_kind.xyz);
        let theta = acos(clamp(cd, -1.0, 1.0)) / PI;
        let phi = fract(atan2(dot(-l, up), dot(-l, right)) / (2.0 * PI));
        f *= light_texture(light.cone.z, vec2<f32>(theta, phi)).r;
    }
    return f;
}

// The light texture layers follow the split-sum and LTC tables in `t_brdf_lut`
// (`Renderer::set_light_textures`).
const LIGHT_TEXTURE_BASE: i32 = 3;

fn light_texture(layer: f32, uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(t_brdf_lut, s_ibl, uv, LIGHT_TEXTURE_BASE + i32(layer), 0.0);
}

// The colour a spot light's cookie lets through towards direction -l (1 without one).
fn light_cookie(light: LocalLight, l: vec3<f32>) -> vec3<f32> {
    if light.cone.w < 0.0 {
        return vec3<f32>(1.0);
    }
    let axis = light.direction_kind.xyz;
    let right = light.basis.xyz;
    // The image's up: +Y of a light looking along its -Z axis.
    let up = cross(right, axis);
    let d = -l;
    let z = dot(d, axis);
    if z <= 1e-4 {
        return vec3<f32>(0.0);
    }
    let uv = vec2<f32>(dot(d, right), -dot(d, up)) / z * light.basis.w * 0.5 + 0.5;
    return light_texture(light.cone.w, uv).rgb;
}

// The colour the primary sun's cookie lets through at world point p (1 without one).
fn sun_cookie(p: vec3<f32>) -> vec3<f32> {
    if lights.sun_cookie.x < 0.0 {
        return vec3<f32>(1.0);
    }
    let uv = vec2<f32>(
        dot(p, lights.sun_cookie_u.xyz) + lights.sun_cookie_u.w,
        dot(p, lights.sun_cookie_v.xyz) + lights.sun_cookie_v.w,
    );
    return light_texture(lights.sun_cookie.x, fract(uv)).rgb;
}

// ---------------------------------------------------------------------------------------------
// Fog.

fn distance_fog(d: f32) -> f32 {
    let mode = u32(fog.color_mode.w);
    let x = max(d - fog.params.y, 0.0);
    if mode == 0u {
        return clamp(x / max(fog.params.z - fog.params.y, 1e-4), 0.0, 1.0);
    }
    let k = fog.params.x * x;
    if mode == 1u {
        return 1.0 - exp(-k);
    }
    return 1.0 - exp(-k * k);
}

// Optical depth of exponential height fog along a segment of length `d` from height `y0`
// to height `y1` (closed-form integral of density * exp(-falloff * (y - base))).
fn height_optical_depth(y0: f32, y1: f32, d: f32) -> f32 {
    let k = max(fog.height.w, 1e-4);
    let base = fog.height.z * exp(clamp(-k * (y0 - fog.height.y), -80.0, 80.0));
    let x = clamp(k * (y1 - y0), -80.0, 80.0);
    var f = 1.0;
    if abs(x) > 1e-4 {
        f = (1.0 - exp(-x)) / x;
    }
    return base * d * f;
}

fn fog_color(view_dir: vec3<f32>) -> vec3<f32> {
    let env = textureSampleLevel(t_prefiltered, s_ibl, env_dir(view_dir), lights.env_params.y).rgb
        * lights.env_params.x * lights.env_tint.rgb;
    var c = mix(fog.color_mode.rgb, env, clamp(fog.extra.y, 0.0, 1.0));
    if fog.sun_direction.w > 0.5 && fog.extra.z > 0.0 {
        // Henyey-Greenstein forward scattering (g = 0.7), normalized to 1 at the sun.
        let g = 0.7;
        let cos_t = dot(view_dir, fog.sun_direction.xyz);
        let phase = (1.0 - g * g) / pow(max(1.0 + g * g - 2.0 * g * cos_t, 1e-4), 1.5);
        c += fog.sun_color.rgb * fog.extra.z * phase * (1.0 - g) * (1.0 - g) * (1.0 - g) / (1.0 - g * g);
    }
    return c;
}

// Fog opacity between the camera and a world point.
fn fog_opacity(world_pos: vec3<f32>) -> f32 {
    let offset = world_pos - view.camera_pos.xyz;
    var d = length(offset);
    if view.camera_pos.w < 0.5 {
        // Orthographic: distance along the view axis.
        d = max(-(view.view * vec4<f32>(world_pos, 1.0)).z, 0.0);
    }
    var transmittance = 1.0 - distance_fog(d);
    if fog.height.x > 0.5 {
        transmittance *= exp(-height_optical_depth(view.camera_pos.y, world_pos.y, d));
    }
    return clamp(1.0 - transmittance, 0.0, clamp(fog.params.w, 0.0, 1.0));
}

fn apply_fog(color: vec3<f32>, world_pos: vec3<f32>) -> vec3<f32> {
    if fog.extra.x < 0.5 {
        return color;
    }
    let f = fog_opacity(world_pos);
    if f <= 0.0 {
        return color;
    }
    let dir = normalize(world_pos - view.camera_pos.xyz + vec3<f32>(0.0, 0.0, 1e-6));
    return mix(color, fog_color(dir), f);
}

// ---------------------------------------------------------------------------------------------
// Fragment entry points.

// Alpha of a masked (alpha-tested) material at this fragment (`front`: the side being
// drawn, which a custom surface hook may cut differently).
fn coverage(in: VertexOut, front: bool) -> f32 {
    if CUSTOM_SURFACE {
        return surface_at(in, front).alpha;
    }
    let d = draws[in.draw];
    return d.base_color.a * in.color.a * material_texel(t_base_color, s_material, 0u, in.uv).a;
}

// Geometric normal and tangent of the side being shaded.
struct Frame {
    normal: vec3<f32>,
    // Unit tangent orthogonal to the normal (zero without a usable tangent).
    tangent: vec3<f32>,
};

fn geometric_frame(in: VertexOut, front: bool) -> Frame {
    var geo_n = normalize(in.normal);
    var t = in.tangent.xyz;
    if !front {
        geo_n = -geo_n;
        t = -t;
    }
    t = t - geo_n * dot(geo_n, t);
    let t_len = length(t);
    var unit_t = vec3<f32>(0.0);
    if t_len > 1e-6 {
        unit_t = t / t_len;
    }
    return Frame(geo_n, unit_t);
}

// Finiteness tests on the bit pattern (exponent all ones: infinity or NaN). Float
// comparisons are not enough: GPU compilers may assume floats are never NaN and fold
// `abs(x) < c` to true.
fn finite1(v: f32) -> bool {
    return (bitcast<u32>(v) & 0x7f800000u) != 0x7f800000u;
}

fn finite3(v: vec3<f32>) -> bool {
    return all((bitcast<vec3<u32>>(v) & vec3<u32>(0x7f800000u)) != vec3<u32>(0x7f800000u));
}

// A custom `surface` result made safe for shading: non-finite values fall back to the
// material's own, everything is clamped to its range.
fn sanitize_surface(s: Surface, fallback: Surface) -> Surface {
    var r = fallback;
    if finite3(s.base_color) {
        r.base_color = clamp(s.base_color, vec3<f32>(0.0), vec3<f32>(MAX_HDR));
    }
    if finite1(s.alpha) {
        r.alpha = clamp(s.alpha, 0.0, 1.0);
    }
    if finite1(s.metallic) {
        r.metallic = clamp(s.metallic, 0.0, 1.0);
    }
    if finite1(s.roughness) {
        r.roughness = clamp(s.roughness, 0.045, 1.0);
    }
    if finite3(s.normal) && dot(s.normal, s.normal) > 1e-12 {
        r.normal = normalize(s.normal);
    }
    if finite3(s.emissive) {
        r.emissive = clamp(s.emissive, vec3<f32>(0.0), vec3<f32>(MAX_HDR));
    }
    if finite1(s.occlusion) {
        r.occlusion = clamp(s.occlusion, 0.0, 1.0);
    }
    if finite1(s.clearcoat) {
        r.clearcoat = clamp(s.clearcoat, 0.0, 1.0);
    }
    if finite1(s.clearcoat_roughness) {
        r.clearcoat_roughness = clamp(s.clearcoat_roughness, 0.0, 1.0);
    }
    if finite3(s.sheen) {
        r.sheen = clamp(s.sheen, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return r;
}

// The material at a fragment: factors times textures, normal mapping, then the material's
// custom `surface` function (custom shaders only).
fn surface_at(in: VertexOut, front: bool) -> Surface {
    return surface_seen_from(in, front, view_dir_to_camera(in.world_pos));
}

// `surface_at` seen from the direction `view_dir` (unit, towards the viewer): what a custom
// `surface` function is told (surface captures see each probe's own).
fn surface_seen_from(in: VertexOut, front: bool, view_dir: vec3<f32>) -> Surface {
    let d = draws[in.draw];
    let base_tex = material_texel(t_base_color, s_material, 0u, in.uv);
    let mr_tex = material_texel(t_metallic_roughness, s_metallic_roughness, 1u, in.uv);
    let normal_tex = material_texel(t_normal, s_normal, 2u, in.uv);
    let occlusion_tex = material_texel(t_occlusion, s_occlusion, 3u, in.uv).r;
    let emissive_tex = material_texel(t_emissive, s_emissive, 4u, in.uv).rgb;
    let frame = geometric_frame(in, front);
    var n = frame.normal;
    if any(frame.tangent != vec3<f32>(0.0)) {
        let b = cross(frame.normal, frame.tangent) * in.tangent.w;
        var tn = unpack_normal_map(normal_tex);
        tn = vec3<f32>(tn.xy * d.params.z, tn.z);
        n = normalize(frame.tangent * tn.x + b * tn.y + frame.normal * max(tn.z, 1e-3));
    }
    var s = Surface(
        d.base_color.rgb * in.color.rgb * base_tex.rgb,
        clamp(d.base_color.a * in.color.a * base_tex.a, 0.0, 1.0),
        clamp(d.params.x * mr_tex.b, 0.0, 1.0),
        clamp(d.params.y * mr_tex.g, 0.045, 1.0),
        n,
        d.emissive.rgb * emissive_tex,
        1.0 + d.params.w * (occlusion_tex - 1.0),
        d.coat.x,
        d.coat.y,
        d.sheen.rgb,
    );
    if CUSTOM_SURFACE {
        let input = SurfaceInput(
            in.world_pos,
            frame.normal,
            vec4<f32>(frame.tangent, in.tangent.w),
            view_dir,
            in.uv,
            in.color,
            d.base_color,
            base_tex,
            d.params,
            d.emissive.rgb,
            d.model[3].xyz,
            in.clip.xy,
            view.time.x,
            front,
            distance(in.world_pos, view.camera_pos.xyz),
            material_params(in.draw),
        );
        s = sanitize_surface(custom_surface(input, s), s);
    }
    return s;
}

// Prepass for alpha-masked materials: discards fragments below the cutoff.
@fragment
fn fs_prepass_mask(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if !lod_fade_keeps(draws[in.draw].toon.w, in.clip.xy) || coverage(in, front) < draws[in.draw].alpha.x {
        discard;
    }
    return prepass_normal(in, facing(in, front));
}

// Shadow casters with alpha-masked materials (depth only, cut-out texels cast no shadow).
@fragment
fn fs_shadow_mask(in: VertexOut, @builtin(front_facing) front: bool) {
    if !lod_fade_keeps(draws[in.draw].toon.w, in.clip.xy) || coverage(in, front) < draws[in.draw].alpha.x {
        discard;
    }
}

// Opaque and masked materials.
@fragment
fn fs_main(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if !lod_fade_keeps(draws[in.draw].toon.w, in.clip.xy) {
        discard;
    }
    let is_front = facing(in, front);
    let c = shade(in, is_front, true);
    let d = draws[in.draw];
    if d.alpha.y > 0.5 && c.a < d.alpha.x {
        discard;
    }
    // Irradiance bakes render without culling and flag the back faces of one-sided
    // surfaces (alpha 0): probes that mostly see them are inside geometry.
    if gi.count.y == 1u && !is_front && d.alpha.w < 0.5 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(c.rgb, 1.0);
}

// Surface captures of dynamic irradiance volumes (`renderer/gi_surface.rs`): instead of
// its shading, the material at the fragment, packed for relighting (see gi.wgsl). Opaque
// and masked draws only, with every face like an irradiance bake's capture (back faces of
// one-sided surfaces are flagged, not shaded). The cube faces of many probes render in one
// pass into the tiles of an atlas (a probe per row, a face per column): each instance of a
// draw is one (draw, tile) pair that the CPU found in that face's frustum, its vertices
// projected with the face's camera and moved into the tile, and fragments outside the tile
// (of triangles reaching past the face's edge) are dropped.
struct SurfaceTile {
    view_proj: mat4x4<f32>,
    // xyz: the probe's position.
    eye: vec4<f32>,
    // Clip-space move into the tile: x' = x * scale.x + w * offset.x (likewise y).
    remap: vec4<f32>,
    // The tile's pixels: [min.xy, max.xy).
    rect: vec4<f32>,
};

@group(2) @binding(30) var<storage, read> surface_tiles: array<SurfaceTile>;
// Per instance: the draw and the tile.
@group(2) @binding(31) var<storage, read> surface_instances: array<vec2<u32>>;

struct SurfaceVertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
    @location(4) @interpolate(flat) draw: u32,
    @location(5) color: vec4<f32>,
    @location(6) mirror: f32,
    @location(7) @interpolate(flat) tile: u32,
};

fn surface_vertex(out: VertexOut, tile: u32) -> SurfaceVertexOut {
    let t = surface_tiles[tile];
    let c = t.view_proj * vec4<f32>(out.world_pos, 1.0);
    var s: SurfaceVertexOut;
    s.clip = vec4<f32>(c.xy * t.remap.xy + c.w * t.remap.zw, c.z, c.w);
    s.world_pos = out.world_pos;
    s.normal = out.normal;
    s.uv = out.uv;
    s.tangent = out.tangent;
    s.draw = out.draw;
    s.color = out.color;
    s.mirror = out.mirror;
    s.tile = tile;
    return s;
}

@vertex
fn vs_surface(in: VertexIn) -> SurfaceVertexOut {
    let pair = surface_instances[in.instance];
    let out = finish_vertex(pair.x, in.position, in.normal, in.uv, in.tangent, in.color, 1.0);
    return surface_vertex(out, pair.y);
}

@vertex
fn vs_surface_deformed(in: DeformedIn) -> SurfaceVertexOut {
    let pair = surface_instances[in.instance];
    let v = deform_vertex(in, draws[pair.x]);
    let out = finish_vertex(pair.x, v.position, v.normal, in.uv, vec4<f32>(v.tangent, in.tangent.w), in.color, v.mirror);
    return surface_vertex(out, pair.y);
}

@fragment
fn fs_surface(s: SurfaceVertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<u32> {
    let t = surface_tiles[s.tile];
    if any(s.clip.xy < t.rect.xy) || any(s.clip.xy >= t.rect.zw) {
        discard;
    }
    let in = VertexOut(s.clip, s.world_pos, s.normal, s.uv, s.tangent, s.draw, s.color, s.mirror, vec2<f32>(0.0));
    let d = draws[in.draw];
    if !lod_fade_keeps(d.toon.w, in.clip.xy) {
        discard;
    }
    let is_front = facing(in, front);
    let to_eye = t.eye.xyz - in.world_pos;
    let m = surface_seen_from(in, is_front, normalize(to_eye + vec3<f32>(0.0, 0.0, 1e-12)));
    if d.alpha.y > 0.5 && m.alpha < d.alpha.x {
        discard;
    }
    let back = !is_front && d.alpha.w < 0.5;
    // Interleaved gradient noise over the tile's texels: neighbours round differently.
    let p = floor(in.clip.xy - t.rect.xy);
    let dither = fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
    let w = gi_pack_surface(length(to_eye), back, m.normal, m.base_color, m.roughness, m.metallic, m.occlusion, m.emissive, dither);
    return vec4<u32>(w, 0u);
}

// Alpha-blended materials: premultiplied output, blended with One / OneMinusSrcAlpha. SSAO
// is skipped because the AO target describes the opaque surface behind the fragment, and
// the volumetric fog is applied here (the opaque scene gets it from the composite pass).
@fragment
fn fs_blend(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if !lod_fade_keeps(draws[in.draw].toon.w, in.clip.xy) {
        discard;
    }
    let c = shade(in, facing(in, front), false);
    return vec4<f32>(c.rgb * c.a, c.a);
}

// Outline color, fogged like the surface it outlines.
@fragment
fn fs_outline(in: OutlineOut) -> @location(0) vec4<f32> {
    let c = apply_fog(draws[in.draw].outline.rgb, in.world_pos);
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(MAX_HDR)), 1.0);
}

// Seeds of the screen-space outlines (open, masked and blended surfaces, see
// Half-float bits of a non-negative value, rounded to nearest (tiny values become zero).
// By hand: `pack2x16float` needs a shader capability not every device has.
fn seed_half_bits(v: f32) -> u32 {
    let b = bitcast<u32>(clamp(v, 0.0, 65504.0)) + 0x1000u;
    let e = i32(b >> 23u) - 112;
    if e <= 0 {
        return 0u;
    }
    return (u32(e) << 10u) | ((b >> 13u) & 0x3ffu);
}

// `renderer/outline_flood.rs`): the outline colour, fogged like the surface, its width and
// the surface's depth, packed as two half-float pairs, the depth's bits and a seed marker
// (the composite cannot read the seed pass's depth buffer: OpenGL's shading language has no
// loads from depth textures). Masked materials keep their cut-outs; blended ones seed where
// they are visible at all. Draws without an outline (batched with outlined ones) seed
// nothing.
@fragment
fn fs_outline_seed(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<u32> {
    let d = draws[in.draw];
    if d.outline.w <= 0.0 || !lod_fade_keeps(d.toon.w, in.clip.xy) {
        discard;
    }
    if d.alpha.y > 0.5 {
        let cut = select(0.02, d.alpha.x, d.alpha.y < 1.5);
        if coverage(in, front) < cut {
            discard;
        }
    }
    let c = clamp(apply_fog(d.outline.rgb, in.world_pos), vec3<f32>(0.0), vec3<f32>(MAX_HDR));
    return vec4<u32>(
        seed_half_bits(c.r) | (seed_half_bits(c.g) << 16u),
        seed_half_bits(c.b) | (seed_half_bits(d.outline.w) << 16u),
        bitcast<u32>(in.clip.z),
        1u,
    );
}

// Overdraw debug view: every fragment adds one (additive blending, no depth test). Masked
// materials still discard their cut-out texels.
@fragment
fn fs_overdraw(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let d = draws[in.draw];
    if d.alpha.y > 0.5 && d.alpha.y < 1.5 && coverage(in, front) < d.alpha.x {
        discard;
    }
    return vec4<f32>(1.0, 1.0, 1.0, 1.0);
}

// Wireframe debug overlay (triangle edges drawn as lines after tonemapping).
override WIRE_ENCODE_SRGB: bool = false;

@fragment
fn fs_wire(in: VertexOut) -> @location(0) vec4<f32> {
    var c = vec3<f32>(1.0, 0.62, 0.15);
    if WIRE_ENCODE_SRGB {
        c = srgb_encode(c);
    }
    return vec4<f32>(c, 0.85);
}

// Heat map for the counting debug views: blue (1) -> green (4) -> red (8+).
fn heat(count: f32) -> vec3<f32> {
    if count < 0.5 {
        return vec3<f32>(0.0);
    }
    let t = clamp((count - 1.0) / 7.0, 0.0, 1.0);
    let cold = vec3<f32>(0.1, 0.25, 1.0);
    let mid = vec3<f32>(0.1, 1.0, 0.2);
    let hot = vec3<f32>(1.0, 0.1, 0.05);
    return select(mix(mid, hot, (t - 0.43) / 0.57), mix(cold, mid, t / 0.43), t < 0.43);
}

// Full PBR shading, fog and debug views. Returns linear HDR radiance and the material alpha.
// `use_ssao` is set for opaque surfaces, which also get the volumetric fog from the composite
// pass; transparent ones skip SSAO and apply the volumetric fog themselves.
fn shade(in: VertexOut, front: bool, use_ssao: bool) -> vec4<f32> {
    let debug_view = u32(lights.env_rotation.z);
    let d = draws[in.draw];
    var s = surface_at(in, front);
    // Decals lie on the opaque surface of the prepass (`decal_apply.wgsl`).
    if use_ssao {
        s = apply_decals(in.clip.xy, s);
    }
    let alpha = s.alpha;
    var base_color = s.base_color;
    var metallic = s.metallic;
    let perceptual_roughness = s.roughness;
    let a = perceptual_roughness * perceptual_roughness;
    if debug_view == VIEW_UNLIT {
        return vec4<f32>(base_color, alpha);
    }
    if debug_view == VIEW_ROUGHNESS {
        return vec4<f32>(srgb_decode(vec3<f32>(perceptual_roughness)), alpha);
    }
    if debug_view == VIEW_METALLIC {
        return vec4<f32>(srgb_decode(vec3<f32>(metallic)), alpha);
    }
    if debug_view == VIEW_LIGHTING_ONLY || debug_view == VIEW_INDIRECT {
        base_color = vec3<f32>(0.6);
        metallic = 0.0;
    }
    let geo_n = geometric_frame(in, front).normal;
    let n = s.normal;
    let lm = d.lightmap;
    if lm.x != NO_LIGHTMAP {
        let vertex_n = normalize(select(-in.normal, in.normal, front));
        lightmap_light = vec4<f32>(lightmap_irradiance(lm, in.lightmap_uv, n, vertex_n), 1.0);
    }
    if debug_view == VIEW_LIGHTMAP_DENSITY {
        // A checker per lightmap texel; surfaces without a lightmap are dark red.
        if lm.x == NO_LIGHTMAP {
            return vec4<f32>(srgb_decode(vec3<f32>(0.35, 0.08, 0.08)), alpha);
        }
        let t = vec2<i32>(floor(in.lightmap_uv * f32(lm.w)));
        let odd = ((t.x + t.y) & 1) == 1;
        return vec4<f32>(srgb_decode(select(vec3<f32>(0.75, 0.85, 0.75), vec3<f32>(0.35, 0.5, 0.35), odd)), alpha);
    }
    if debug_view == VIEW_NORMALS {
        return vec4<f32>(srgb_decode(n * 0.5 + vec3<f32>(0.5)), alpha);
    }

    var ao = s.occlusion;
    var ssao = 1.0;
    // (With screen-space GI on, binding 7 holds its irradiance instead.)
    if use_ssao && lights.env_params.z > 0.5 && screen_fx.ssgi.x < 0.5 {
        ssao = textureLoad(t_ssao, vec2<i32>(in.clip.xy), 0).r;
        ao = min(ao, ssao);
    }
    if debug_view == VIEW_AO {
        return vec4<f32>(srgb_decode(vec3<f32>(ao)), alpha);
    }

    let v = view_dir_to_camera(in.world_pos);
    let n_dot_v = max(dot(n, v), 1e-4);
    let diffuse_color = base_color * (1.0 - metallic);
    // The dielectric's reflectance comes from its IOR and specular tint (0.04 by default).
    let f0 = mix(d.specular.rgb, base_color, metallic);
    let ly = draw_layers(d, s, metallic);
    let view_depth = -(view.view * vec4<f32>(in.world_pos, 1.0)).z;
    let toon = d.toon;
    let is_toon = toon.x > 0.5;
    let highlight = mix(vec3<f32>(1.0), base_color, metallic);

    var direct = vec3<f32>(0.0);

    // The light hook of custom shaders sees every light, lit side or not (ramps shade the
    // dark side too).
    let params = material_params(in.draw);
    var hook_surface = s;
    hook_surface.base_color = base_color;
    hook_surface.metallic = metallic;

    // Primary sun (cascaded shadows, cookie).
    if lights.sun_direction.w > 0.5 {
        let l = lights.sun_direction.xyz;
        let sun_color = lights.sun_color.rgb * sun_cookie(in.world_pos);
        let n_dot_l = dot(n, l);
        let geo_n_dot_l = dot(geo_n, l);
        if CUSTOM_LIGHT {
            var shadow = 0.0;
            if geo_n_dot_l > -0.2 {
                shadow = sun_shadow(in.world_pos, geo_n, clamp(geo_n_dot_l, 0.0, 1.0), view_depth);
            }
            direct += safe_light(custom_light(LightInput(l, sun_color, shadow, n, v, params), hook_surface));
        } else if n_dot_l > 0.0 && geo_n_dot_l > -0.2 {
            let shadow = sun_shadow(in.world_pos, geo_n, clamp(geo_n_dot_l, 0.0, 1.0), view_depth);
            if is_toon {
                direct += toon_light(n, v, l, diffuse_color, highlight, a, shadow, toon) * sun_color;
            } else {
                direct += brdf_layers(n, v, l, diffuse_color, f0, a, ly) * sun_color * shadow;
            }
        }
    }

    // Additional directional lights (unshadowed).
    let dir_count = min(lights.counts.y, MAX_DIR_LIGHTS);
    for (var i = 0u; i < dir_count; i++) {
        let dl = lights.dir_lights[i];
        if CUSTOM_LIGHT {
            direct += safe_light(custom_light(LightInput(dl.direction.xyz, dl.color.rgb, 1.0, n, v, params), hook_surface));
        } else if dot(n, dl.direction.xyz) > 0.0 {
            if is_toon {
                direct += toon_light(n, v, dl.direction.xyz, diffuse_color, highlight, a, 1.0, toon) * dl.color.rgb;
            } else {
                direct += brdf_layers(n, v, dl.direction.xyz, diffuse_color, f0, a, ly) * dl.color.rgb;
            }
        }
    }

    // Point and spot lights.
    let local_count = min(lights.counts.x, MAX_LOCAL_LIGHTS);
    var reaching = 0.0;
    for (var i = 0u; i < local_count; i++) {
        let ll = lights.local_lights[i];
        let to_light = ll.position_range.xyz - in.world_pos;
        let dist = length(to_light);
        if dist < ll.position_range.w && dist > 1e-5 {
            let l = to_light / dist;
            let cone = cone_attenuation(ll, l);
            if cone > 0.0 {
                reaching += 1.0;
                let color = ll.color_shadow.rgb * light_cookie(ll, l);
                if CUSTOM_LIGHT {
                    let shadow = local_shadow(ll, in.world_pos, geo_n, l);
                    let falloff = range_attenuation(dist, ll.position_range.w) * cone;
                    direct += safe_light(custom_light(LightInput(l, color * falloff, shadow, n, v, params), hook_surface));
                } else if dot(n, l) > 0.0 {
                    let shadow = local_shadow(ll, in.world_pos, geo_n, l);
                    let falloff = range_attenuation(dist, ll.position_range.w) * cone;
                    if is_toon {
                        direct += toon_light(n, v, l, diffuse_color, highlight, a, shadow, toon) * color * falloff;
                    } else {
                        direct += brdf_layers(n, v, l, diffuse_color, f0, a, ly) * color * (falloff * shadow);
                    }
                }
            }
        }
    }
    // Rectangle and disc lights.
    direct += area_lighting(in.world_pos, n, geo_n, in.clip.xy, v, diffuse_color, f0, a, ly, toon, highlight, &reaching);
    if debug_view == VIEW_LIGHT_COMPLEXITY {
        return vec4<f32>(srgb_decode(heat(reaching)), alpha);
    }
    // A fraction of the screen-space occlusion also darkens direct light (artistic control).
    direct *= mix(1.0, ssao, clamp(lights.env_params.w, 0.0, 1.0));

    // Image based lighting (split sum with multiple-scattering compensation).
    // Reflection probes replace the sky inside their volumes; screen-space reflections
    // replace both where their trace hits.
    let r = reflect(-v, n);
    let ambient = ambient_light(in.world_pos, n, r, perceptual_roughness);
    var radiance = ambient.radiance;
    let traced = ssr_trace(in.world_pos, r, perceptual_roughness, in.clip.xy);
    if traced.a > 0.0 {
        radiance = mix(radiance, traced.rgb, traced.a);
    }
    var irradiance = ambient.irradiance;
    if use_ssao && screen_fx.ssgi.x > 0.5 {
        // Screen-space GI (`ssgi_*.wgsl`) takes the SSAO slot: rgb is the light its rays
        // found on screen, a the fraction that missed, which the probes, volumes or sky
        // light instead.
        let gi = textureLoad(t_ssao, vec2<i32>(in.clip.xy), 0);
        let traced = gi.rgb + gi.a * irradiance;
        irradiance = mix(irradiance, traced, clamp(screen_fx.ssgi.y, 0.0, 1.0));
    }
    let f_ab = textureSampleLevel(t_brdf_lut, s_ibl, vec2<f32>(n_dot_v, perceptual_roughness), 0, 0.0).rg;
    let fr = max(vec3<f32>(1.0 - perceptual_roughness), f0) - f0;
    let k_s = f0 + fr * pow(1.0 - n_dot_v, 5.0);
    // The specular strength scales the single- and multiple-scattering terms alike.
    let fss_ess = (k_s * f_ab.x + f_ab.y) * ly.spec_weight;
    let ess = f_ab.x + f_ab.y;
    let ems = 1.0 - ess;
    let f_avg = f0 + (vec3<f32>(1.0) - f0) / 21.0;
    let fms = fss_ess * f_avg / (vec3<f32>(1.0) - ems * f_avg);
    let fms_ems = fms * ems;
    let k_d = diffuse_color * (vec3<f32>(1.0) - fss_ess - fms_ems);

    let specular_ao = clamp(pow(n_dot_v + ao, exp2(-16.0 * a - 1.0)) - 1.0 + ao, 0.0, 1.0);
    let indirect_diffuse = (fms_ems + k_d) * irradiance * ao;
    if debug_view == VIEW_INDIRECT {
        return vec4<f32>(clamp(indirect_diffuse, vec3<f32>(0.0), vec3<f32>(MAX_HDR)), alpha);
    }
    var reflected = (fss_ess * radiance) * specular_ao;
    var indirect = reflected + indirect_diffuse;
    if !is_toon {
        if any(ly.sheen > vec3<f32>(0.0)) {
            // The sheen reflects the surroundings softly, like a rough lobe.
            let scaling = sheen_scaling(ly.sheen);
            indirect = indirect * scaling + ly.sheen * (SHEEN_ALBEDO * ao) * irradiance;
            reflected *= scaling;
        }
        if ly.clearcoat > 0.0 {
            // The coat reflects the surroundings at its own (usually low) roughness, with
            // screen-space reflections where they hit, and dims what is under it.
            let coat_rough = sqrt(ly.coat_a);
            var coat_radiance = ambient_light(in.world_pos, n, r, coat_rough).radiance;
            let coat_traced = ssr_trace(in.world_pos, r, coat_rough, in.clip.xy);
            if coat_traced.a > 0.0 {
                coat_radiance = mix(coat_radiance, coat_traced.rgb, coat_traced.a);
            }
            let fc = f_coat(n_dot_v, ly.clearcoat);
            let coat_ao = clamp(pow(n_dot_v + ao, exp2(-16.0 * ly.coat_a - 1.0)) - 1.0 + ao, 0.0, 1.0);
            indirect = indirect * (1.0 - fc) + coat_radiance * (fc * coat_ao);
            reflected = reflected * (1.0 - fc) + coat_radiance * (fc * coat_ao);
        }
    }
    if debug_view == VIEW_REFLECTIONS {
        return vec4<f32>(clamp(reflected, vec3<f32>(0.0), vec3<f32>(MAX_HDR)), alpha);
    }
    var color = direct + indirect;

    if debug_view != VIEW_LIGHTING_ONLY {
        color += s.emissive;
    }
    // Rim (fresnel) light of stylised materials.
    if any(d.rim.rgb > vec3<f32>(0.0)) {
        color += d.rim.rgb * pow(1.0 - clamp(dot(n, v), 0.0, 1.0), d.rim.w);
    }
    color = apply_fog(color, in.world_pos);
    if !use_ssao {
        color = vfog_apply(color, in.clip.xy, view_depth);
    }
    // Keep the HDR target (half float) finite: inf would poison bloom and tonemapping.
    return vec4<f32>(clamp(color, vec3<f32>(0.0), vec3<f32>(MAX_HDR)), alpha);
}

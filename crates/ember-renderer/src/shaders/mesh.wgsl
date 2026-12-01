// Mesh pipelines: depth/normal prepass, shadow casters and PBR forward shading, for rigid
// meshes (`vs_main`, `vs_shadow`) and skinned / morphed ones (`*_deformed`).

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
    @location(4) color: vec4<f32>,
    @builtin(instance_index) instance: u32,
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
};

// Shared tail of the vertex shaders: object space to world and clip space. `skin_mirror` is
// -1 when the skinning matrix mirrors the vertex.
fn finish_vertex(draw_index: u32, position: vec3<f32>, normal: vec3<f32>, uv: vec2<f32>, tangent: vec4<f32>, color: vec4<f32>, skin_mirror: f32) -> VertexOut {
    let d = draws[draw_index];
    let world = d.model * vec4<f32>(position, 1.0);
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
    return finish_vertex(instance_indices[in.instance], in.position, in.normal, in.uv, in.tangent, in.color, 1.0);
}

// Shadow casters: position only, depth-only pipeline.
@vertex
fn vs_shadow(in: VertexIn) -> @builtin(position) vec4<f32> {
    let d = draws[instance_indices[in.instance]];
    return view.view_proj * (d.model * vec4<f32>(in.position, 1.0));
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
        p = (m * vec4<f32>(p, 1.0)).xyz;
        let m3 = mat3x3<f32>(m[0].xyz, m[1].xyz, m[2].xyz);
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
fn vs_shadow_deformed(in: DeformedIn) -> @builtin(position) vec4<f32> {
    let d = draws[instance_indices[in.instance]];
    let v = deform_vertex(in, d);
    return view.view_proj * (d.model * vec4<f32>(v.position, 1.0));
}

// Depth + view-space normal prepass (feeds SSAO).
fn prepass_normal(in: VertexOut, front: bool) -> vec4<f32> {
    var n = normalize(in.normal);
    if !front {
        n = -n;
    }
    let vn = normalize((view.view * vec4<f32>(n, 0.0)).xyz);
    return vec4<f32>(vn, 1.0);
}

@fragment
fn fs_prepass(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return prepass_normal(in, facing(in, front));
}

// ---------------------------------------------------------------------------------------------
// Forward PBR shading.

@group(1) @binding(0) var t_base_color: texture_2d<f32>;
@group(1) @binding(1) var t_metallic_roughness: texture_2d<f32>;
@group(1) @binding(2) var t_normal: texture_2d<f32>;
@group(1) @binding(3) var t_occlusion: texture_2d<f32>;
@group(1) @binding(4) var t_emissive: texture_2d<f32>;
@group(1) @binding(5) var s_material: sampler;
// KHR_texture_transform rows per texture (base color, metallic-roughness, normal, occlusion,
// emissive): uv' = (dot(row0.xyz, (uv, 1)), dot(row1.xyz, (uv, 1))).
@group(1) @binding(6) var<uniform> uv_transforms: array<vec4<f32>, 10>;

fn material_uv(slot: u32, uv: vec2<f32>) -> vec2<f32> {
    let h = vec3<f32>(uv, 1.0);
    return vec2<f32>(dot(uv_transforms[slot * 2u].xyz, h), dot(uv_transforms[slot * 2u + 1u].xyz, h));
}

const MAX_POINT_LIGHTS: u32 = 64u;
// Slightly below the largest half float (65504).
const MAX_HDR: f32 = 65000.0;
const MAX_CASCADES: u32 = 4u;

struct PointLight {
    // xyz: position, w: range.
    position_range: vec4<f32>,
    // rgb: color * intensity.
    color: vec4<f32>,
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
    // x: fade start distance, y: max shadow distance.
    shadow_fade: vec4<f32>,
    // x: IBL intensity, y: max prefiltered mip, z: SSAO enabled.
    env_params: vec4<f32>,
    // x: number of point lights.
    counts: vec4<u32>,
    points: array<PointLight, 64>,
};

@group(2) @binding(0) var<uniform> lights: Lights;
@group(2) @binding(1) var t_shadow: texture_depth_2d_array;
@group(2) @binding(2) var s_shadow: sampler_comparison;
@group(2) @binding(3) var t_irradiance: texture_cube<f32>;
@group(2) @binding(4) var t_prefiltered: texture_cube<f32>;
@group(2) @binding(5) var t_brdf_lut: texture_2d<f32>;
@group(2) @binding(6) var s_ibl: sampler;
@group(2) @binding(7) var t_ssao: texture_2d<f32>;

var<private> POISSON: array<vec2<f32>, 16> = array<vec2<f32>, 16>(
    vec2<f32>(-0.94201624, -0.39906216), vec2<f32>(0.94558609, -0.76890725),
    vec2<f32>(-0.09418410, -0.92938870), vec2<f32>(0.34495938, 0.29387760),
    vec2<f32>(-0.91588581, 0.45771432), vec2<f32>(-0.81544232, -0.87912464),
    vec2<f32>(-0.38277543, 0.27676845), vec2<f32>(0.97484398, 0.75648379),
    vec2<f32>(0.44323325, -0.97511554), vec2<f32>(0.53742981, -0.47373420),
    vec2<f32>(-0.26496911, -0.41893023), vec2<f32>(0.79197514, 0.19090188),
    vec2<f32>(-0.24188840, 0.99706507), vec2<f32>(-0.81409955, 0.91437590),
    vec2<f32>(0.19984126, 0.78641367), vec2<f32>(0.14383161, -0.14100790),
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

fn shadow_cascade(world_pos: vec3<f32>, geo_normal: vec3<f32>, n_dot_l: f32, cascade: u32) -> f32 {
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
    let radius = lights.shadow_params.y * lights.shadow_params.w;
    var sum = 0.0;
    for (var i = 0u; i < 16u; i++) {
        let o = POISSON[i] * radius;
        sum += textureSampleCompareLevel(t_shadow, s_shadow, uv + o, i32(cascade), depth);
    }
    return sum / 16.0;
}

fn sun_shadow(world_pos: vec3<f32>, geo_normal: vec3<f32>, n_dot_l: f32, view_depth: f32) -> f32 {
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

fn range_attenuation(distance: f32, range: f32) -> f32 {
    let r = distance / max(range, 1e-4);
    let r4 = r * r * r * r;
    let w = clamp(1.0 - r4, 0.0, 1.0);
    return w * w / max(distance * distance, 1e-4);
}

// Alpha of a masked (alpha-tested) material at this fragment.
fn coverage(in: VertexOut) -> f32 {
    let d = draws[in.draw];
    return d.base_color.a * in.color.a * textureSample(t_base_color, s_material, material_uv(0u, in.uv)).a;
}

// Prepass for alpha-masked materials: discards fragments below the cutoff.
@fragment
fn fs_prepass_mask(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if coverage(in) < draws[in.draw].alpha.x {
        discard;
    }
    return prepass_normal(in, facing(in, front));
}

// Shadow casters with alpha-masked materials (depth only, cut-out texels cast no shadow).
@fragment
fn fs_shadow_mask(in: VertexOut) {
    if coverage(in) < draws[in.draw].alpha.x {
        discard;
    }
}

// Opaque and masked materials.
@fragment
fn fs_main(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shade(in, facing(in, front), true);
    let d = draws[in.draw];
    if d.alpha.y > 0.5 && c.a < d.alpha.x {
        discard;
    }
    return vec4<f32>(c.rgb, 1.0);
}

// Alpha-blended materials: premultiplied output, blended with One / OneMinusSrcAlpha. SSAO
// is skipped because the AO target describes the opaque surface behind the fragment.
@fragment
fn fs_blend(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shade(in, facing(in, front), false);
    return vec4<f32>(c.rgb * c.a, c.a);
}

// Full PBR shading. Returns linear HDR radiance and the material alpha.
fn shade(in: VertexOut, front: bool, use_ssao: bool) -> vec4<f32> {
    let d = draws[in.draw];
    let base_tex = textureSample(t_base_color, s_material, material_uv(0u, in.uv));
    let mr_tex = textureSample(t_metallic_roughness, s_material, material_uv(1u, in.uv));
    let normal_tex = textureSample(t_normal, s_material, material_uv(2u, in.uv)).xyz;
    let occlusion_tex = textureSample(t_occlusion, s_material, material_uv(3u, in.uv)).r;
    let emissive_tex = textureSample(t_emissive, s_material, material_uv(4u, in.uv)).rgb;

    let base_color = d.base_color.rgb * in.color.rgb * base_tex.rgb;
    let metallic = clamp(d.params.x * mr_tex.b, 0.0, 1.0);
    let perceptual_roughness = clamp(d.params.y * mr_tex.g, 0.045, 1.0);
    let a = perceptual_roughness * perceptual_roughness;

    // Normal mapping.
    var geo_n = normalize(in.normal);
    var t = in.tangent.xyz;
    if !front {
        geo_n = -geo_n;
        t = -t;
    }
    t = t - geo_n * dot(geo_n, t);
    let t_len = length(t);
    var n = geo_n;
    if t_len > 1e-6 {
        t = t / t_len;
        let b = cross(geo_n, t) * in.tangent.w;
        var tn = normal_tex * 2.0 - vec3<f32>(1.0);
        tn = vec3<f32>(tn.xy * d.params.z, tn.z);
        n = normalize(t * tn.x + b * tn.y + geo_n * max(tn.z, 1e-3));
    }

    let v = normalize(view.camera_pos.xyz - in.world_pos);
    let n_dot_v = max(dot(n, v), 1e-4);
    let diffuse_color = base_color * (1.0 - metallic);
    let f0 = mix(vec3<f32>(0.04), base_color, metallic);
    let view_depth = -(view.view * vec4<f32>(in.world_pos, 1.0)).z;

    var color = vec3<f32>(0.0);

    // Sun.
    if lights.sun_direction.w > 0.5 {
        let l = lights.sun_direction.xyz;
        let n_dot_l = dot(n, l);
        let geo_n_dot_l = dot(geo_n, l);
        if n_dot_l > 0.0 && geo_n_dot_l > -0.2 {
            let shadow = sun_shadow(in.world_pos, geo_n, clamp(geo_n_dot_l, 0.0, 1.0), view_depth);
            color += brdf(n, v, l, diffuse_color, f0, a) * lights.sun_color.rgb * shadow;
        }
    }

    // Point lights.
    let point_count = min(lights.counts.x, MAX_POINT_LIGHTS);
    for (var i = 0u; i < point_count; i++) {
        let pl = lights.points[i];
        let to_light = pl.position_range.xyz - in.world_pos;
        let dist = length(to_light);
        if dist < pl.position_range.w && dist > 1e-5 {
            let l = to_light / dist;
            if dot(n, l) > 0.0 {
                color += brdf(n, v, l, diffuse_color, f0, a) * pl.color.rgb * range_attenuation(dist, pl.position_range.w);
            }
        }
    }

    // Image based lighting (split sum with multiple-scattering compensation).
    let ibl_intensity = lights.env_params.x;
    let r = reflect(-v, n);
    let lod = perceptual_roughness * lights.env_params.y;
    let radiance = textureSampleLevel(t_prefiltered, s_ibl, r, lod).rgb * ibl_intensity;
    let irradiance = textureSampleLevel(t_irradiance, s_ibl, n, 0.0).rgb * ibl_intensity;
    let f_ab = textureSampleLevel(t_brdf_lut, s_ibl, vec2<f32>(n_dot_v, perceptual_roughness), 0.0).rg;
    let fr = max(vec3<f32>(1.0 - perceptual_roughness), f0) - f0;
    let k_s = f0 + fr * pow(1.0 - n_dot_v, 5.0);
    let fss_ess = k_s * f_ab.x + f_ab.y;
    let ess = f_ab.x + f_ab.y;
    let ems = 1.0 - ess;
    let f_avg = f0 + (vec3<f32>(1.0) - f0) / 21.0;
    let fms = fss_ess * f_avg / (vec3<f32>(1.0) - ems * f_avg);
    let fms_ems = fms * ems;
    let k_d = diffuse_color * (vec3<f32>(1.0) - fss_ess - fms_ems);

    var ao = 1.0 + d.params.w * (occlusion_tex - 1.0);
    if use_ssao && lights.env_params.z > 0.5 {
        let ssao = textureLoad(t_ssao, vec2<i32>(in.clip.xy), 0).r;
        ao = min(ao, ssao);
    }
    let specular_ao = clamp(pow(n_dot_v + ao, exp2(-16.0 * a - 1.0)) - 1.0 + ao, 0.0, 1.0);
    color += (fss_ess * radiance) * specular_ao + (fms_ems + k_d) * irradiance * ao;

    color += d.emissive.rgb * emissive_tex;
    // Keep the HDR target (half float) finite: inf would poison bloom and tonemapping.
    let alpha = clamp(d.base_color.a * in.color.a * base_tex.a, 0.0, 1.0);
    return vec4<f32>(clamp(color, vec3<f32>(0.0), vec3<f32>(MAX_HDR)), alpha);
}

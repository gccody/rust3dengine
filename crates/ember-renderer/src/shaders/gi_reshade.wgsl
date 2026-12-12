// Dynamic irradiance volumes: relights probes from their surface caches (see gi.wgsl) and
// projects the light onto L1 spherical harmonics, one workgroup per probe. Appended to the
// mesh module, whose lighting group (group 2) it reads: the lights and shadow maps of the
// relight (one set for the whole volume, its sun cascades centred on the box), the sky and
// the irradiance volume being relit, bound to the light of the pass before.
//
// Each texel is shaded the way the forward shader shades a capture's pixel (`shade` in
// mesh.wgsl with a capture's settings: no screen-space occlusion, reflections, decals or
// volumetric fog), as seen from the probe, then fogged over the distance to the probe.
// Texels where the sky shows get the sky pass's colour. Custom light hooks, toon ramps and
// rim lights are not in the cache: those surfaces are relit as plain PBR. The projection
// is the bake's (`sh_project.wgsl`): solid-angle weighted sums reduced in workgroup memory,
// the share of back faces turned into the probe's validity.

struct ReshadeParams {
    // x: face size, y: first job of this dispatch.
    size: vec4<u32>,
    // x: sky intensity (IBL intensity x sky intensity), y: 1 when the sky shows (else the
    // clear colour does).
    sky: vec4<f32>,
    // rgb: sky tint.
    sky_tint: vec4<f32>,
    // rgb: clear colour (no skybox).
    clear: vec4<f32>,
    forward: array<vec4<f32>, 6>,
    up: array<vec4<f32>, 6>,
};

struct RelightJob {
    // x: probe index (output), y: surface cache slot.
    ids: vec4<u32>,
    // xyz: world position of the probe.
    position: vec4<f32>,
};

@group(1) @binding(20) var<uniform> rs: ReshadeParams;
@group(1) @binding(21) var<storage, read> rs_jobs: array<RelightJob>;
@group(1) @binding(22) var<storage, read> rs_surfaces: array<u32>;
// Per probe: [c0.rgb, validity], [cx.rgb, 0], [cy.rgb, 0], [cz.rgb, 0].
@group(1) @binding(23) var<storage, read_write> rs_out: array<vec4<f32>>;
// The environment the sky pass draws.
@group(1) @binding(24) var rs_sky: texture_cube<f32>;

const RS_THREADS: u32 = 64u;
var<workgroup> rs_partial: array<vec4<f32>, 320>;

// Whether `world_pos` lies inside sun cascade `c` with room for the lookup's normal offset
// and filter.
fn rs_in_cascade(world_pos: vec3<f32>, c: u32) -> bool {
    let clip = lights.cascade_view_proj[c] * vec4<f32>(world_pos, 1.0);
    let ndc = clip.xyz / clip.w;
    let texels = lights.shadow_params.y + 3.0 * lights.shadow_params.x + 2.0;
    let edge = 1.0 - 2.0 * texels * lights.shadow_params.w;
    return all(abs(ndc.xy) <= vec2<f32>(edge)) && ndc.z >= 0.0 && ndc.z <= 1.0;
}

// The first sun cascade from `c` on that holds `world_pos` (the last one otherwise).
fn rs_covering(world_pos: vec3<f32>, c: u32, count: u32) -> u32 {
    var k = c;
    while k + 1u < count && !rs_in_cascade(world_pos, k) {
        k += 1u;
    }
    return k;
}

// The sun's shadow at a point `probe_distance` from the probe that sees it: `sun_shadow` of
// a capture at the probe. The relight's cascades are a bake's (same splits, sizes and
// texel grid) centred on the box instead of the probe, so the cascade a bake of this probe
// picks by the distance reads the same depth texels wherever it holds the point; where it
// does not (the box is larger than the cascade), the next one that does.
fn rs_sun_shadow(world_pos: vec3<f32>, geo_normal: vec3<f32>, n_dot_l: f32, probe_distance: f32) -> f32 {
    if lights.sun_color.w < 0.5 || probe_distance >= lights.shadow_fade.y {
        return 1.0;
    }
    let count = u32(lights.shadow_params.z);
    var cascade = count - 1u;
    for (var i = 0u; i < count; i++) {
        if probe_distance < lights.cascade_splits[i] {
            cascade = i;
            break;
        }
    }
    let c = rs_covering(world_pos, cascade, count);
    var s = shadow_cascade(world_pos, geo_normal, n_dot_l, c);
    if c == cascade && cascade + 1u < count {
        let split_end = lights.cascade_splits[cascade];
        let split_start = select(0.0, lights.cascade_splits[max(cascade, 1u) - 1u], cascade > 0u);
        let band = (split_end - split_start) * 0.1;
        let t = clamp((probe_distance - (split_end - band)) / band, 0.0, 1.0);
        if t > 0.0 {
            let next = rs_covering(world_pos, cascade + 1u, count);
            s = mix(s, shadow_cascade(world_pos, geo_normal, n_dot_l, next), t);
        }
    }
    let fade = clamp((probe_distance - lights.shadow_fade.x) / max(lights.shadow_fade.y - lights.shadow_fade.x, 1e-3), 0.0, 1.0);
    return mix(s, 1.0, fade);
}

// `apply_fog` seen from `eye` (the probe) instead of the camera.
fn rs_fog(color: vec3<f32>, world_pos: vec3<f32>, eye: vec3<f32>) -> vec3<f32> {
    if fog.extra.x < 0.5 {
        return color;
    }
    let d = length(world_pos - eye);
    var transmittance = 1.0 - distance_fog(d);
    if fog.height.x > 0.5 {
        transmittance *= exp(-height_optical_depth(eye.y, world_pos.y, d));
    }
    let f = clamp(1.0 - transmittance, 0.0, clamp(fog.params.w, 0.0, 1.0));
    if f <= 0.0 {
        return color;
    }
    let dir = normalize(world_pos - eye + vec3<f32>(0.0, 0.0, 1e-6));
    return mix(color, fog_color(dir), f);
}

// What the sky pass draws in direction `dir` seen from `eye` (`fs_sky`).
fn rs_sky_color(dir: vec3<f32>, eye: vec3<f32>) -> vec3<f32> {
    if rs.sky.y < 0.5 {
        return rs.clear.rgb;
    }
    var c = textureSampleLevel(rs_sky, s_ibl, env_dir(dir), 0.0).rgb * rs.sky.x * rs.sky_tint.rgb;
    if fog.extra.x > 0.5 {
        // `sky_fog_opacity`: height fog integrated to infinity plus the distance fog's
        // share at infinity.
        let mode = u32(fog.color_mode.w);
        var distance_term = 1.0;
        if mode != 0u && fog.params.x <= 0.0 {
            distance_term = 0.0;
        }
        var transmittance = 1.0 - clamp(fog.extra.w, 0.0, 1.0) * distance_term;
        if fog.height.x > 0.5 {
            let k = max(fog.height.w, 1e-4);
            let base = fog.height.z * exp(clamp(-k * (eye.y - fog.height.y), -80.0, 80.0));
            transmittance *= exp(-min(base / (k * max(dir.y, 1e-3)), 80.0));
        }
        let f = clamp(1.0 - transmittance, 0.0, clamp(fog.params.w, 0.0, 1.0));
        if f > 0.0 {
            c = mix(c, fog_color(dir), f);
        }
    }
    return clamp(c, vec3<f32>(0.0), vec3<f32>(MAX_HDR));
}

// Radiance leaving a cached surface towards the probe at `eye` (`shade` of a capture).
fn rs_shade(world_pos: vec3<f32>, eye: vec3<f32>, base: u32, pixel: vec2<f32>) -> vec3<f32> {
    let n = gi_surface_normal(rs_surfaces[base]);
    let albedo = unpack4x8unorm(rs_surfaces[base + 1u]);
    let w2 = rs_surfaces[base + 2u];
    let emissive = gi_unpack_rgb6e5(w2);
    let base_color = srgb_decode(albedo.rgb);
    let perceptual_roughness = clamp(albedo.a, 0.045, 1.0);
    let metallic = f32((w2 >> 23u) & 15u) / 15.0;
    let ao = f32(w2 >> 27u) / 31.0;
    let a = perceptual_roughness * perceptual_roughness;
    let v = normalize(eye - world_pos);
    let n_dot_v = max(dot(n, v), 1e-4);
    let diffuse_color = base_color * (1.0 - metallic);
    let f0 = mix(vec3<f32>(0.04), base_color, metallic);
    let highlight = mix(vec3<f32>(1.0), base_color, metallic);
    var direct = vec3<f32>(0.0);
    if lights.sun_direction.w > 0.5 {
        let l = lights.sun_direction.xyz;
        let n_dot_l = dot(n, l);
        if n_dot_l > 0.0 {
            let shadow = rs_sun_shadow(world_pos, n, clamp(n_dot_l, 0.0, 1.0), distance(world_pos, eye));
            direct += brdf(n, v, l, diffuse_color, f0, a) * lights.sun_color.rgb * sun_cookie(world_pos) * shadow;
        }
    }
    let dir_count = min(lights.counts.y, MAX_DIR_LIGHTS);
    for (var i = 0u; i < dir_count; i++) {
        let dl = lights.dir_lights[i];
        if dot(n, dl.direction.xyz) > 0.0 {
            direct += brdf(n, v, dl.direction.xyz, diffuse_color, f0, a) * dl.color.rgb;
        }
    }
    let local_count = min(lights.counts.x, MAX_LOCAL_LIGHTS);
    var reaching = 0.0;
    for (var i = 0u; i < local_count; i++) {
        let ll = lights.local_lights[i];
        let to_light = ll.position_range.xyz - world_pos;
        let dist = length(to_light);
        if dist < ll.position_range.w && dist > 1e-5 {
            let l = to_light / dist;
            let cone = cone_attenuation(ll, l);
            if cone > 0.0 && dot(n, l) > 0.0 {
                let shadow = local_shadow(ll, world_pos, n, l);
                let falloff = range_attenuation(dist, ll.position_range.w) * cone;
                direct += brdf(n, v, l, diffuse_color, f0, a) * ll.color_shadow.rgb * light_cookie(ll, l) * (falloff * shadow);
            }
        }
    }
    direct += area_lighting(world_pos, n, n, pixel, v, diffuse_color, f0, a, Layers(1.0, 0.0, 1.0, 1.0, vec3<f32>(0.0)), vec4<f32>(0.0), highlight, &reaching);

    let r = reflect(-v, n);
    let ambient = ambient_light(world_pos, n, r, perceptual_roughness);
    let f_ab = textureSampleLevel(t_brdf_lut, s_ibl, vec2<f32>(n_dot_v, perceptual_roughness), 0, 0.0).rg;
    let fr = max(vec3<f32>(1.0 - perceptual_roughness), f0) - f0;
    let k_s = f0 + fr * pow(1.0 - n_dot_v, 5.0);
    let fss_ess = k_s * f_ab.x + f_ab.y;
    let ess = f_ab.x + f_ab.y;
    let ems = 1.0 - ess;
    let f_avg = f0 + (vec3<f32>(1.0) - f0) / 21.0;
    let fms = fss_ess * f_avg / (vec3<f32>(1.0) - ems * f_avg);
    let fms_ems = fms * ems;
    let k_d = diffuse_color * (vec3<f32>(1.0) - fss_ess - fms_ems);
    let specular_ao = clamp(pow(n_dot_v + ao, exp2(-16.0 * a - 1.0)) - 1.0 + ao, 0.0, 1.0);
    var color = direct + (fss_ess * ambient.radiance) * specular_ao
        + (fms_ems + k_d) * ambient.irradiance * ao + emissive;
    color = rs_fog(color, world_pos, eye);
    return clamp(color, vec3<f32>(0.0), vec3<f32>(MAX_HDR));
}

@compute @workgroup_size(64)
fn cs_reshade(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let job = rs_jobs[min(rs.size.y + wg.x, arrayLength(&rs_jobs) - 1u)];
    let eye = job.position.xyz;
    let size = max(rs.size.x, 1u);
    let per_face = size * size;
    let total = per_face * 6u;
    let first = job.ids.y * total;
    var s0 = vec3<f32>(0.0);
    var sx = vec3<f32>(0.0);
    var sy = vec3<f32>(0.0);
    var sz = vec3<f32>(0.0);
    var weight = 0.0;
    var back = 0.0;
    let inv = 1.0 / f32(size);
    for (var i = li; i < total; i += RS_THREADS) {
        let face = i / per_face;
        let rem = i % per_face;
        let x = rem % size;
        let y = rem / size;
        let u = (f32(x) + 0.5) * inv * 2.0 - 1.0;
        let v = 1.0 - (f32(y) + 0.5) * inv * 2.0;
        let forward = rs.forward[face].xyz;
        let up = rs.up[face].xyz;
        let right = normalize(cross(forward, up));
        let d = normalize(right * u + up * v + forward);
        let dw = 1.0 / pow(1.0 + u * u + v * v, 1.5);
        let base = (first + i) * GI_SURFACE_WORDS;
        var l = vec3<f32>(0.0);
        var is_back = false;
        if base + 2u < arrayLength(&rs_surfaces) {
            let hit = gi_surface_distance(rs_surfaces[base]);
            if hit.x <= 0.0 {
                l = rs_sky_color(d, eye);
            } else if hit.y > 0.5 {
                is_back = true;
            } else {
                l = rs_shade(eye + d * hit.x, eye, base, vec2<f32>(f32(x + face * size), f32(y)));
            }
        }
        s0 += l * dw;
        sx += l * (d.x * dw);
        sy += l * (d.y * dw);
        sz += l * (d.z * dw);
        weight += dw;
        back += select(0.0, dw, is_back);
    }
    let slot = li * 5u;
    rs_partial[slot] = vec4<f32>(s0, weight);
    rs_partial[slot + 1u] = vec4<f32>(sx, 0.0);
    rs_partial[slot + 2u] = vec4<f32>(sy, 0.0);
    rs_partial[slot + 3u] = vec4<f32>(sz, 0.0);
    rs_partial[slot + 4u] = vec4<f32>(back, 0.0, 0.0, 0.0);
    workgroupBarrier();
    for (var stride = RS_THREADS / 2u; stride > 0u; stride = stride / 2u) {
        if li < stride {
            let other = (li + stride) * 5u;
            for (var k = 0u; k < 5u; k++) {
                rs_partial[slot + k] += rs_partial[other + k];
            }
        }
        workgroupBarrier();
    }
    if li == 0u {
        let w = max(rs_partial[0].w, 1e-6);
        let c0 = rs_partial[0].rgb / w;
        let cx = rs_partial[1].rgb * (2.0 / w);
        let cy = rs_partial[2].rgb * (2.0 / w);
        let cz = rs_partial[3].rgb * (2.0 / w);
        let validity = clamp((0.3 - rs_partial[4].x / w) / 0.2, 0.0, 1.0);
        let o = job.ids.x * 4u;
        if o + 3u < arrayLength(&rs_out) {
            rs_out[o] = vec4<f32>(c0, validity);
            rs_out[o + 1u] = vec4<f32>(cx, 0.0);
            rs_out[o + 2u] = vec4<f32>(cy, 0.0);
            rs_out[o + 3u] = vec4<f32>(cz, 0.0);
        }
    }
}

// Volumetric fog, pass 1: light injection. Appended to common.wgsl, the lighting shaders
// and mesh.wgsl (whose lighting group, group 2, it reads: lights, shadow maps, sky and
// irradiance volumes) and vfog_common.wgsl.
//
// Every froxel evaluates the medium's density at one point (jittered in depth every frame
// when temporal) and the light scattered towards the camera there: the sun through its
// shadow cascades (light shafts), point and spot lights through their atlas shadows, area
// lights as points, and the ambient light. The result, rgb in-scattered radiance per unit
// length and a the extinction coefficient, is blended with the reprojected previous frame.

@group(1) @binding(9) var<uniform> vfog: Vfog;
@group(1) @binding(10) var vfog_out: texture_storage_3d<rgba16float, write>;
@group(1) @binding(11) var vfog_history: texture_3d<f32>;

// Henyey-Greenstein phase function (normalized over the sphere).
fn vfog_phase(cos_t: f32, g: f32) -> f32 {
    let g2 = g * g;
    return (1.0 - g2) / (4.0 * PI * pow(max(1.0 + g2 - 2.0 * g * cos_t, 1e-4), 1.5));
}

// Sun shadow at a point of the medium: the cascade of its view depth, one bilinear tap.
fn vfog_sun_shadow(p: vec3<f32>, view_depth: f32) -> f32 {
    if lights.sun_color.w < 0.5 || view_depth >= lights.shadow_fade.y {
        return 1.0;
    }
    let count = max(u32(lights.shadow_params.z), 1u);
    var cascade = count - 1u;
    for (var i = 0u; i < count; i++) {
        if view_depth < lights.cascade_splits[i] {
            cascade = i;
            break;
        }
    }
    let s = shadow_cascade_taps(p, lights.sun_direction.xyz, 1.0, cascade, 1u);
    let fade = clamp((view_depth - lights.shadow_fade.x) / max(lights.shadow_fade.y - lights.shadow_fade.x, 1e-3), 0.0, 1.0);
    return mix(s, 1.0, fade);
}

// Average ambient radiance at a point: irradiance volumes where they are, the sky
// elsewhere (up and down averaged: the medium scatters light from every direction).
fn vfog_ambient(p: vec3<f32>) -> vec3<f32> {
    let up = vec3<f32>(0.0, 1.0, 0.0);
    let tint = lights.ibl_tint.rgb;
    let sky = 0.5 * (textureSampleLevel(t_irradiance, s_ibl, env_dir(up), 0.0).rgb
        + textureSampleLevel(t_irradiance, s_ibl, env_dir(-up), 0.0).rgb) * tint;
    let gi_up = gi_irradiance(p, up);
    let gi_down = gi_irradiance(p, -up);
    return 0.5 * (gi_up.rgb + gi_down.rgb) + (1.0 - gi_up.w) * sky + lights.ambient_light.rgb;
}

@compute @workgroup_size(4, 4, 4)
fn cs_inject(@builtin(global_invocation_id) id: vec3<u32>) {
    let grid = vfog.grid.xyz;
    if any(id >= grid) {
        return;
    }
    let slices = f32(grid.z);
    let t = (f32(id.z) + vfog.screen.w) / slices;
    let depth = vfog_slice_depth(t);
    let uv = vfog_column_uv(vec2<f32>(id.xy) + vec2<f32>(0.5));
    let pv = vfog_view_point(uv, depth);
    let p = (vfog.inv_view * vec4<f32>(pv, 1.0)).xyz;
    let eye = (vfog.inv_view * vec4<f32>(0.0, 0.0, 0.0, 1.0)).xyz;
    let ray_world = p - eye;
    var ray = normalize((vfog.inv_view * vec4<f32>(pv, 0.0)).xyz);
    if length(ray_world) > 1e-5 {
        ray = normalize(ray_world);
    }

    // Exponential height fog: constant below the base height.
    let height = max(p.y - vfog.medium.w, 0.0);
    let extinction = vfog.medium.y * exp(-min(vfog.medium.z * height, 80.0));
    let scattering = extinction * vfog.albedo.rgb;
    let g = clamp(vfog.albedo.w, -0.95, 0.95);

    var light = vfog_ambient(p) * vfog.intensity.z;
    if lights.sun_direction.w > 0.5 && vfog.intensity.x > 0.0 {
        let l = lights.sun_direction.xyz;
        let shadow = vfog_sun_shadow(p, depth);
        light += lights.sun_color.rgb * sun_cookie(p) * (shadow * vfog_phase(dot(ray, l), g) * vfog.intensity.x);
    }
    if vfog.intensity.y > 0.0 {
        let local_count = min(lights.counts.x, MAX_LOCAL_LIGHTS);
        for (var i = 0u; i < local_count; i++) {
            let ll = lights.local_lights[i];
            let to_light = ll.position_range.xyz - p;
            let dist = length(to_light);
            if dist < ll.position_range.w && dist > 1e-4 {
                let l = to_light / dist;
                let cone = cone_attenuation(ll, l);
                if cone > 0.0 {
                    let shadow = local_shadow_taps(ll, p, l, l, 1u);
                    let falloff = range_attenuation(dist, ll.position_range.w) * cone;
                    light += ll.color_shadow.rgb * light_cookie(ll, l) * (falloff * shadow * vfog_phase(dot(ray, l), g) * vfog.intensity.y);
                }
            }
        }
        let area_count = min(area_lights.count.x, MAX_AREA);
        for (var i = 0u; i < area_count; i++) {
            let al = area_lights.lights[i];
            let to_light = al.position_range.xyz - p;
            let dist = length(to_light);
            if dist < al.position_range.w && dist > 1e-4 {
                let l = to_light / dist;
                let ln = cross(al.right.xyz, al.up.xyz);
                let ln_len = length(ln);
                var emit = dot(-l, ln / max(ln_len, 1e-8));
                emit = select(max(emit, 0.0), abs(emit), al.up.w > 0.5);
                // Far away an area light is a point of intensity radiance * area.
                let area = ln_len * select(4.0, PI, al.right.w > 0.5);
                let falloff = range_attenuation(dist, al.position_range.w) * emit * area;
                let shadow = area_shadow(al, p, l, area_front(al, p), vec2<f32>(0.0), false);
                light += al.radiance.rgb * (falloff * shadow * vfog_phase(dot(ray, l), g) * vfog.intensity.y);
            }
        }
    }
    var result = vec4<f32>(min(scattering * light, vec3<f32>(MAX_HDR)), extinction);

    // Temporal accumulation: the same world point in last frame's grid.
    if vfog.intensity.w > 0.0 {
        let prev_view = (vfog.prev_view * vec4<f32>(p, 1.0)).xyz;
        let prev_clip = vfog.prev_proj * vec4<f32>(prev_view, 1.0);
        if prev_clip.w > 1e-5 {
            let prev_uv = vec2<f32>(prev_clip.x / prev_clip.w * 0.5 + 0.5, 0.5 - prev_clip.y / prev_clip.w * 0.5);
            let prev_t = sqrt(max(-prev_view.z, 0.0) / max(vfog.medium.x, 1e-4));
            let coverage = vec2<f32>(grid.xy) * vfog.screen.z / vfog.screen.xy;
            let coord = vec3<f32>(prev_uv / coverage, prev_t);
            if all(coord >= vec3<f32>(0.0)) && all(coord <= vec3<f32>(1.0)) {
                let history = textureSampleLevel(vfog_history, s_ibl, coord, 0.0);
                result = mix(result, history, vfog.intensity.w);
            }
        }
    }
    textureStore(vfog_out, id, result);
}

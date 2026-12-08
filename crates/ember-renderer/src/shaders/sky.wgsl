// Skybox: samples the environment cubemap behind all geometry (depth 0 with reversed Z),
// rotated, tinted and fogged consistently with the forward pass.

struct SkyParams {
    // x: intensity, y, z: cos/sin of the environment rotation, w: 1 for data debug views.
    params: vec4<f32>,
    // rgb: tint.
    tint: vec4<f32>,
    // x: last mip of t_sky_prefiltered (GLSL ES has no textureNumLevels).
    mips: vec4<f32>,
};

struct SkyFog {
    // rgb: color, w: mode.
    color_mode: vec4<f32>,
    // x: density, y: start, z: end, w: max opacity.
    params: vec4<f32>,
    // x: height fog enabled, y: reference height, z: density, w: falloff.
    height: vec4<f32>,
    // x: enabled, y: sky tint, z: sun scattering, w: sky amount.
    extra: vec4<f32>,
    sun_direction: vec4<f32>,
    sun_color: vec4<f32>,
};

@group(1) @binding(0) var t_env: texture_cube<f32>;
@group(1) @binding(1) var s_env: sampler;
@group(1) @binding(2) var<uniform> sky: SkyParams;
@group(1) @binding(3) var<uniform> sky_fog: SkyFog;
@group(1) @binding(4) var t_sky_prefiltered: texture_cube<f32>;

fn sky_env_dir(d: vec3<f32>) -> vec3<f32> {
    let c = sky.params.y;
    let s = sky.params.z;
    return vec3<f32>(c * d.x - s * d.z, d.y, s * d.x + c * d.z);
}

// Fog opacity of the sky in direction `dir`: height fog integrated to infinity (the horizon
// fogs, the zenith clears) plus `sky amount` of the distance fog at infinity.
fn sky_fog_opacity(dir: vec3<f32>) -> f32 {
    let mode = u32(sky_fog.color_mode.w);
    var distance_term = 1.0;
    if mode != 0u && sky_fog.params.x <= 0.0 {
        distance_term = 0.0;
    }
    var transmittance = 1.0 - clamp(sky_fog.extra.w, 0.0, 1.0) * distance_term;
    if sky_fog.height.x > 0.5 {
        let k = max(sky_fog.height.w, 1e-4);
        let base = sky_fog.height.z
            * exp(clamp(-k * (view.camera_pos.y - sky_fog.height.y), -80.0, 80.0));
        let tau = base / (k * max(dir.y, 1e-3));
        transmittance *= exp(-min(tau, 80.0));
    }
    return clamp(1.0 - transmittance, 0.0, clamp(sky_fog.params.w, 0.0, 1.0));
}

@fragment
fn fs_sky(in: FullscreenOut) -> @location(0) vec4<f32> {
    if sky.params.w > 0.5 {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let ndc = vec2<f32>(in.uv.x * 2.0 - 1.0, 1.0 - in.uv.y * 2.0);
    // Two points on the pixel's view ray: works for perspective and orthographic cameras.
    let a = view.inv_view_proj * vec4<f32>(ndc, 0.75, 1.0);
    let b = view.inv_view_proj * vec4<f32>(ndc, 0.25, 1.0);
    let dir = normalize(b.xyz / b.w - a.xyz / a.w);
    var c = textureSampleLevel(t_env, s_env, sky_env_dir(dir), 0.0).rgb * sky.params.x * sky.tint.rgb;
    if sky_fog.extra.x > 0.5 {
        let f = sky_fog_opacity(dir);
        if f > 0.0 {
            let env = textureSampleLevel(t_sky_prefiltered, s_env, sky_env_dir(dir), sky.mips.x).rgb
                * sky.tint.rgb * sky.tint.w;
            var fc = mix(sky_fog.color_mode.rgb, env, clamp(sky_fog.extra.y, 0.0, 1.0));
            if sky_fog.sun_direction.w > 0.5 && sky_fog.extra.z > 0.0 {
                let g = 0.7;
                let cos_t = dot(dir, sky_fog.sun_direction.xyz);
                let phase = (1.0 - g * g) / pow(max(1.0 + g * g - 2.0 * g * cos_t, 1e-4), 1.5);
                fc += sky_fog.sun_color.rgb * sky_fog.extra.z * phase * (1.0 - g) * (1.0 - g) * (1.0 - g) / (1.0 - g * g);
            }
            c = mix(c, fc, f);
        }
    }
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(65000.0)), 1.0);
}

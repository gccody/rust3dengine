// GGX specular prefiltering (one roughness per mip) with filtered importance sampling.

struct ConvolveParams {
    // x: perceptual roughness, y: source face size, z: sample count, w: source mip count.
    params: vec4<f32>,
    // x: maximum radiance used for lighting (sun clamping).
    limits: vec4<f32>,
};

@group(0) @binding(0) var t_env: texture_cube<f32>;
@group(0) @binding(1) var s_env: sampler;
@group(0) @binding(2) var t_out: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(3) var<uniform> convolve: ConvolveParams;

fn d_ggx(n_dot_h: f32, a: f32) -> f32 {
    let a2 = a * a;
    let f = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * f * f);
}

@compute @workgroup_size(8, 8, 1)
fn cs_prefilter(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(t_out).x;
    if id.x >= size || id.y >= size || id.z >= 6u {
        return;
    }
    let n = texel_dir(id, size);
    let roughness = convolve.params.x;
    // Source mip whose texel density matches this output level (avoids aliasing when the
    // environment cubemap is larger than the prefiltered one).
    let base_lod = clamp(log2(convolve.params.y / f32(size)), 0.0, convolve.params.w - 1.0);
    if roughness <= 0.0 {
        let c = min(textureSampleLevel(t_env, s_env, n, base_lod).rgb, vec3<f32>(convolve.limits.x));
        textureStore(t_out, vec2<i32>(id.xy), i32(id.z), vec4<f32>(c, 1.0));
        return;
    }
    let a = roughness * roughness;
    let src_size = convolve.params.y;
    let sample_count = u32(convolve.params.z);
    let max_lod = convolve.params.w - 1.0;
    let sa_texel = 4.0 * PI / (6.0 * src_size * src_size);
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    for (var i = 0u; i < sample_count; i++) {
        let xi = hammersley(i, sample_count);
        let h = importance_sample_ggx(xi, n, a);
        let l = normalize(2.0 * dot(n, h) * h - n);
        let n_dot_l = dot(n, l);
        if n_dot_l > 0.0 {
            let n_dot_h = clamp(dot(n, h), 0.0, 1.0);
            // With N = V, the pdf of L is D * NoH / (4 * VoH) and VoH == NoH.
            let pdf = d_ggx(n_dot_h, a) * 0.25 + 1e-4;
            let sa_sample = 1.0 / (f32(sample_count) * pdf);
            let lod = clamp(0.5 * log2(sa_sample / sa_texel) + 1.0, base_lod, max_lod);
            sum += min(textureSampleLevel(t_env, s_env, l, lod).rgb, vec3<f32>(convolve.limits.x)) * n_dot_l;
            weight += n_dot_l;
        }
    }
    textureStore(t_out, vec2<i32>(id.xy), i32(id.z), vec4<f32>(sum / max(weight, 1e-4), 1.0));
}

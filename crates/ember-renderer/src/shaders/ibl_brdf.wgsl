// Split-sum environment BRDF lookup table: x = N.V, y = perceptual roughness,
// output rg = (scale, bias) applied to F0.

@group(0) @binding(0) var t_out: texture_storage_2d<rgba16float, write>;

fn g_schlick_ggx(n_dot_x: f32, k: f32) -> f32 {
    return n_dot_x / (n_dot_x * (1.0 - k) + k);
}

@compute @workgroup_size(8, 8, 1)
fn cs_brdf_lut(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(t_out);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let n_dot_v = max((f32(id.x) + 0.5) / f32(size.x), 1e-3);
    let roughness = (f32(id.y) + 0.5) / f32(size.y);
    let a = roughness * roughness;
    let k = a * 0.5;
    let v = vec3<f32>(sqrt(1.0 - n_dot_v * n_dot_v), 0.0, n_dot_v);
    let n = vec3<f32>(0.0, 0.0, 1.0);
    let sample_count = 1024u;
    var sum = vec2<f32>(0.0);
    for (var i = 0u; i < sample_count; i++) {
        let h = importance_sample_ggx(hammersley(i, sample_count), n, a);
        let l = normalize(2.0 * dot(v, h) * h - v);
        let n_dot_l = clamp(l.z, 0.0, 1.0);
        let n_dot_h = clamp(h.z, 0.0, 1.0);
        let v_dot_h = clamp(dot(v, h), 0.0, 1.0);
        if n_dot_l > 0.0 {
            let g = g_schlick_ggx(n_dot_v, k) * g_schlick_ggx(n_dot_l, k);
            let g_vis = g * v_dot_h / max(n_dot_h * n_dot_v, 1e-5);
            let fc = pow(1.0 - v_dot_h, 5.0);
            sum += vec2<f32>((1.0 - fc) * g_vis, fc * g_vis);
        }
    }
    let r = sum / f32(sample_count);
    textureStore(t_out, vec2<i32>(id.xy), vec4<f32>(r, 0.0, 1.0));
}

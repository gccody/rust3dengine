// Separable bilateral blur (and upsampling) of the raw half-resolution SSAO term: a 9-tap Gaussian per direction whose
// weights fall off with the difference in linear depth and in normal, so the noise of the
// rotated sample spiral disappears without occlusion bleeding across silhouettes or creases.

// Prefix of the SSAO parameter block (the same buffer is bound).
struct BlurParams {
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
};

@group(0) @binding(0) var t_ao: texture_2d<f32>;
@group(0) @binding(1) var t_blur_depth: texture_depth_2d;
@group(0) @binding(2) var<uniform> blur_proj: BlurParams;
@group(0) @binding(3) var t_blur_normal: texture_2d<f32>;

fn linear_depth(depth: f32) -> f32 {
    let p = blur_proj.inv_proj * vec4<f32>(0.0, 0.0, depth, 1.0);
    return -p.z / p.w;
}

// Blurs the half-resolution AO around `ao_px` along `step`, weighting each tap by its depth and
// normal (read at full resolution) against those of the full-resolution pixel `center_px`.
// The horizontal pass runs at half resolution; the vertical pass writes full resolution, so
// it also upsamples without bleeding occlusion across edges.
fn blur(center_px: vec2<i32>, ao_px: vec2<i32>, step: vec2<i32>) -> f32 {
    let ao_size = vec2<i32>(textureDimensions(t_ao));
    let full = vec2<i32>(textureDimensions(t_blur_depth)) - vec2<i32>(1);
    let center_depth = textureLoad(t_blur_depth, center_px, 0);
    if center_depth <= 0.0 {
        return 1.0;
    }
    let center_z = linear_depth(center_depth);
    let center_n = textureLoad(t_blur_normal, center_px, 0).xyz;
    var sum = 0.0;
    var weight = 0.0;
    for (var i = -3; i <= 3; i++) {
        let q = clamp(ao_px + step * i, vec2<i32>(0), ao_size - vec2<i32>(1));
        let dq = min(q * 2, full);
        let d = textureLoad(t_blur_depth, dq, 0);
        if d <= 0.0 {
            continue;
        }
        let z = linear_depth(d);
        let fi = f32(i);
        let spatial = exp(-fi * fi / 8.0);
        let depth_w = exp(-abs(z - center_z) / (0.02 * center_z + 0.01) * 0.5);
        let normal_w = pow(clamp(dot(textureLoad(t_blur_normal, dq, 0).xyz, center_n), 0.0, 1.0), 8.0);
        let w = spatial * depth_w * normal_w;
        sum += textureLoad(t_ao, q, 0).r * w;
        weight += w;
    }
    let own = clamp(ao_px, vec2<i32>(0), ao_size - vec2<i32>(1));
    return select(textureLoad(t_ao, own, 0).r, sum / weight, weight > 1e-4);
}

@fragment
fn fs_blur_h(in: FullscreenOut) -> @location(0) vec4<f32> {
    let px = vec2<i32>(in.position.xy);
    let full = vec2<i32>(textureDimensions(t_blur_depth)) - vec2<i32>(1);
    return vec4<f32>(blur(min(px * 2, full), px, vec2<i32>(1, 0)));
}

@fragment
fn fs_blur_v(in: FullscreenOut) -> @location(0) vec4<f32> {
    let px = vec2<i32>(in.position.xy);
    return vec4<f32>(blur(px, px / 2, vec2<i32>(0, 1)));
}

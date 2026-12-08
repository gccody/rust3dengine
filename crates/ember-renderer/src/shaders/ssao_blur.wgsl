// Separable bilateral blur (and upsampling) of the raw half-resolution SSAO term: a 9-tap Gaussian per direction whose
// weights fall off with the difference in linear depth and in normal, so the noise of the
// rotated sample spiral disappears without occlusion bleeding across silhouettes or creases.

// Prefix of the SSAO parameter block (the same buffer is bound).
struct BlurParams {
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
};

@group(0) @binding(0) var t_ao: texture_2d<f32>;
// Half resolution, from `ssao_prepare.wgsl`: xyz normal, w linear view depth (0: sky).
@group(0) @binding(1) var t_input: texture_2d<f32>;
@group(0) @binding(2) var<uniform> blur_proj: BlurParams;
@group(0) @binding(3) var t_blur_depth: texture_2d<f32>;
@group(0) @binding(4) var t_blur_normal: texture_2d<f32>;

fn linear_depth(depth: f32) -> f32 {
    let p = blur_proj.inv_proj * vec4<f32>(0.0, 0.0, depth, 1.0);
    return -p.z / p.w;
}

// Blurs the half-resolution AO around `ao_px` along `step`, weighting each tap by its depth and
// normal (from the packed half-resolution input) against `center_z` and `center_n`, those of
// the pixel being written. The horizontal pass runs at half resolution; the vertical pass
// writes full resolution (its centre read from the full-resolution targets), so it also
// upsamples without bleeding occlusion across edges.
fn blur(center_z: f32, center_n: vec3<f32>, ao_px: vec2<i32>, step: vec2<i32>) -> f32 {
    let ao_size = vec2<i32>(textureDimensions(t_ao));
    var sum = 0.0;
    var weight = 0.0;
    for (var i = -3; i <= 3; i++) {
        let q = clamp(ao_px + step * i, vec2<i32>(0), ao_size - vec2<i32>(1));
        let tap = textureLoad(t_input, q, 0);
        if tap.w <= 0.0 {
            continue;
        }
        let fi = f32(i);
        let spatial = exp(-fi * fi / 8.0);
        let depth_w = exp(-abs(tap.w - center_z) / (0.02 * center_z + 0.01) * 0.5);
        let normal_w = pow(clamp(dot(tap.xyz, center_n), 0.0, 1.0), 8.0);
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
    let center = textureLoad(t_input, px, 0);
    if center.w <= 0.0 {
        return vec4<f32>(1.0);
    }
    return vec4<f32>(blur(center.w, center.xyz, px, vec2<i32>(1, 0)));
}

@fragment
fn fs_blur_v(in: FullscreenOut) -> @location(0) vec4<f32> {
    let px = vec2<i32>(in.position.xy);
    let depth = textureLoad(t_blur_depth, px, 0).r;
    if depth <= 0.0 {
        return vec4<f32>(1.0);
    }
    // The normal target stores `n * 0.5 + 0.5`.
    let n = textureLoad(t_blur_normal, px, 0).xyz * 2.0 - vec3<f32>(1.0);
    let z = linear_depth(depth);
    // A half-resolution texel holds the top-left pixel of its 2×2 block. A pixel in the right
    // column may lie on another surface than that one (a silhouette between them): blur the
    // next block's column instead when its depth is closer, or every tap would be rejected and
    // the other surface's occlusion would bleed in.
    var ao_px = px / 2;
    if (px.x & 1) == 1 {
        let next = vec2<i32>(min(ao_px.x + 1, i32(textureDimensions(t_input).x) - 1), ao_px.y);
        let own_z = textureLoad(t_input, ao_px, 0).w;
        let next_z = textureLoad(t_input, next, 0).w;
        if abs(next_z - z) < abs(own_z - z) {
            ao_px = next;
        }
    }
    return vec4<f32>(blur(z, n, ao_px, vec2<i32>(0, 1)));
}

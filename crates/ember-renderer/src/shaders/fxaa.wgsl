// FXAA (Timothy Lottes' FXAA "console" variant) on the tonemapped, sRGB-encoded image.

// True when the output target has an sRGB format: hardware encodes, so decode here.
override OUTPUT_IS_SRGB: bool = false;

@group(0) @binding(0) var t_ldr: texture_2d<f32>;
@group(0) @binding(1) var s_ldr: sampler;

const REDUCE_MIN: f32 = 1.0 / 128.0;
const REDUCE_MUL: f32 = 1.0 / 8.0;
const SPAN_MAX: f32 = 8.0;

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

fn sample_rgb(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(t_ldr, s_ldr, uv, 0.0).rgb;
}

@fragment
fn fs_fxaa(in: FullscreenOut) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(t_ldr));
    let uv = in.position.xy * texel;
    let luma_weights = vec3<f32>(0.299, 0.587, 0.114);
    let rgb_m = sample_rgb(uv);
    let luma_nw = dot(sample_rgb(uv + vec2<f32>(-1.0, -1.0) * texel), luma_weights);
    let luma_ne = dot(sample_rgb(uv + vec2<f32>(1.0, -1.0) * texel), luma_weights);
    let luma_sw = dot(sample_rgb(uv + vec2<f32>(-1.0, 1.0) * texel), luma_weights);
    let luma_se = dot(sample_rgb(uv + vec2<f32>(1.0, 1.0) * texel), luma_weights);
    let luma_m = dot(rgb_m, luma_weights);
    let luma_min = min(luma_m, min(min(luma_nw, luma_ne), min(luma_sw, luma_se)));
    let luma_max = max(luma_m, max(max(luma_nw, luma_ne), max(luma_sw, luma_se)));

    var color = rgb_m;
    if luma_max - luma_min > max(0.0312, luma_max * 0.125) {
        var dir = vec2<f32>(-((luma_nw + luma_ne) - (luma_sw + luma_se)), (luma_nw + luma_sw) - (luma_ne + luma_se));
        let dir_reduce = max((luma_nw + luma_ne + luma_sw + luma_se) * (0.25 * REDUCE_MUL), REDUCE_MIN);
        let rcp_dir_min = 1.0 / (min(abs(dir.x), abs(dir.y)) + dir_reduce);
        dir = clamp(dir * rcp_dir_min, vec2<f32>(-SPAN_MAX), vec2<f32>(SPAN_MAX)) * texel;
        let rgb_a = 0.5 * (sample_rgb(uv + dir * (1.0 / 3.0 - 0.5)) + sample_rgb(uv + dir * (2.0 / 3.0 - 0.5)));
        let rgb_b = rgb_a * 0.5 + 0.25 * (sample_rgb(uv - dir * 0.5) + sample_rgb(uv + dir * 0.5));
        let luma_b = dot(rgb_b, luma_weights);
        color = select(rgb_b, rgb_a, luma_b < luma_min || luma_b > luma_max);
    }
    if OUTPUT_IS_SRGB {
        color = srgb_to_linear(color);
    }
    return vec4<f32>(color, 1.0);
}

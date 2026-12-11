// Bloom: thresholded 13-tap downsample chain (Call of Duty: Advanced Warfare style) followed by
// 9-tap tent upsampling with additive blending.

struct BloomParams {
    // x: threshold, y: knee, z: upsample radius (texels), w: exposure.
    params: vec4<f32>,
    // x: eye adaptation enabled, y: spread (weight of each coarser level).
    auto_exposure: vec4<f32>,
};

@group(0) @binding(0) var t_src: texture_2d<f32>;
@group(0) @binding(1) var s_src: sampler;
@group(0) @binding(2) var<uniform> bloom: BloomParams;
// x: adapted EV (eye adaptation).
@group(0) @binding(3) var<storage, read> bloom_exposure: array<f32, 4>;

const MAX_BLOOM: f32 = 8192.0;

fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn karis_weight(c: vec3<f32>) -> f32 {
    return 1.0 / (1.0 + luminance(c));
}

fn sample13(uv: vec2<f32>, karis: bool) -> vec3<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(t_src));
    let a = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(-2.0, -2.0), 0.0).rgb;
    let b = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(0.0, -2.0), 0.0).rgb;
    let c = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(2.0, -2.0), 0.0).rgb;
    let d = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(-2.0, 0.0), 0.0).rgb;
    let e = textureSampleLevel(t_src, s_src, uv, 0.0).rgb;
    let f = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(2.0, 0.0), 0.0).rgb;
    let g = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(-2.0, 2.0), 0.0).rgb;
    let h = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(0.0, 2.0), 0.0).rgb;
    let i = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(2.0, 2.0), 0.0).rgb;
    let j = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(-1.0, -1.0), 0.0).rgb;
    let k = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(1.0, -1.0), 0.0).rgb;
    let l = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(-1.0, 1.0), 0.0).rgb;
    let m = textureSampleLevel(t_src, s_src, uv + t * vec2<f32>(1.0, 1.0), 0.0).rgb;
    let g0 = (a + b + d + e) * 0.25;
    let g1 = (b + c + e + f) * 0.25;
    let g2 = (d + e + g + h) * 0.25;
    let g3 = (e + f + h + i) * 0.25;
    let g4 = (j + k + l + m) * 0.25;
    if karis {
        // Karis average on each group suppresses fireflies from tiny very bright pixels.
        let w0 = karis_weight(g0);
        let w1 = karis_weight(g1);
        let w2 = karis_weight(g2);
        let w3 = karis_weight(g3);
        let w4 = karis_weight(g4);
        let sum = g0 * w0 * 0.125 + g1 * w1 * 0.125 + g2 * w2 * 0.125 + g3 * w3 * 0.125 + g4 * w4 * 0.5;
        let wsum = w0 * 0.125 + w1 * 0.125 + w2 * 0.125 + w3 * 0.125 + w4 * 0.5;
        return sum / max(wsum, 1e-6);
    }
    return (g0 + g1 + g2 + g3) * 0.125 + g4 * 0.5;
}

@fragment
fn fs_prefilter(in: FullscreenOut) -> @location(0) vec4<f32> {
    var exposure = bloom.params.w;
    if bloom.auto_exposure.x > 0.5 {
        exposure *= exp2(-bloom_exposure[0]);
    }
    let c = sample13(in.uv, true) * exposure;
    // Quadratic soft threshold.
    let threshold = bloom.params.x;
    let knee = max(threshold * bloom.params.y, 1e-5);
    let br = max(max(c.r, c.g), c.b);
    var rq = clamp(br - threshold + knee, 0.0, 2.0 * knee);
    rq = rq * rq / (4.0 * knee);
    let contribution = max(rq, br - threshold) / max(br, 1e-5);
    // Bounded so the additive upsample chain (up to 6 levels) cannot overflow half floats.
    return vec4<f32>(clamp(c * contribution, vec3<f32>(0.0), vec3<f32>(MAX_BLOOM)), 1.0);
}

@fragment
fn fs_downsample(in: FullscreenOut) -> @location(0) vec4<f32> {
    return vec4<f32>(sample13(in.uv, false), 1.0);
}

@fragment
fn fs_upsample(in: FullscreenOut) -> @location(0) vec4<f32> {
    let t = bloom.params.z / vec2<f32>(textureDimensions(t_src));
    var c = textureSampleLevel(t_src, s_src, in.uv, 0.0).rgb * 4.0;
    c += textureSampleLevel(t_src, s_src, in.uv + vec2<f32>(-t.x, 0.0), 0.0).rgb * 2.0;
    c += textureSampleLevel(t_src, s_src, in.uv + vec2<f32>(t.x, 0.0), 0.0).rgb * 2.0;
    c += textureSampleLevel(t_src, s_src, in.uv + vec2<f32>(0.0, -t.y), 0.0).rgb * 2.0;
    c += textureSampleLevel(t_src, s_src, in.uv + vec2<f32>(0.0, t.y), 0.0).rgb * 2.0;
    c += textureSampleLevel(t_src, s_src, in.uv + vec2<f32>(-t.x, -t.y), 0.0).rgb;
    c += textureSampleLevel(t_src, s_src, in.uv + vec2<f32>(t.x, -t.y), 0.0).rgb;
    c += textureSampleLevel(t_src, s_src, in.uv + vec2<f32>(-t.x, t.y), 0.0).rgb;
    c += textureSampleLevel(t_src, s_src, in.uv + vec2<f32>(t.x, t.y), 0.0).rgb;
    // Added onto the finer level: the spread weighs each wider level against it.
    return vec4<f32>(c / 16.0 * bloom.auto_exposure.y, 1.0);
}

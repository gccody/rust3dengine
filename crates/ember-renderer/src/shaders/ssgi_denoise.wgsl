// SSGI pass 3 (half resolution, run twice with steps 1 and 2): an edge-aware à-trous
// filter (5 × 5 B3-spline taps spread `step` texels apart). Taps on another surface (depth
// or normal disagree) get no weight, so light does not bleed across edges; two passes
// cover a 13 × 13 texel footprint (26 full-resolution pixels) for 50 taps.

struct Step {
    step: vec4<u32>,
};

@group(0) @binding(1) var<storage, read> src: array<vec2<u32>>;
@group(0) @binding(2) var<storage, read> depth_now: array<f32>;
@group(0) @binding(3) var t_normal: texture_2d<f32>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec2<u32>>;
@group(0) @binding(5) var<uniform> pass_step: Step;

fn half_normal(q: vec2<u32>) -> vec3<f32> {
    let full = ssgi_full();
    let px = min(q * 2u, full - vec2<u32>(1u));
    return unpack_prepass_normal(textureLoad(t_normal, vec2<i32>(px), 0));
}

@compute @workgroup_size(8, 8)
fn cs_denoise(@builtin(global_invocation_id) id: vec3<u32>) {
    let half = ssgi_half();
    if id.x >= half.x || id.y >= half.y {
        return;
    }
    let index = half_index(id.xy);
    let dc = depth_now[index];
    let centre = unpack_rgba(src[index]);
    if dc >= FX_FAR_DEPTH * 0.5 {
        dst[index] = pack_rgba(centre);
        return;
    }
    let nc = half_normal(id.xy);
    var kernel = array<f32, 5>(0.0625, 0.25, 0.375, 0.25, 0.0625);
    let step = i32(max(pass_step.step.x, 1u));
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            let q = vec2<i32>(id.xy) + vec2<i32>(x, y) * step;
            if any(q < vec2<i32>(0)) || any(q >= vec2<i32>(half)) {
                continue;
            }
            let k = half_index(vec2<u32>(q));
            let d = depth_now[k];
            if d >= FX_FAR_DEPTH * 0.5 {
                continue;
            }
            let wd = exp(-abs(d - dc) / (0.02 * dc + 0.02));
            let wn = pow(max(dot(half_normal(vec2<u32>(q)), nc), 0.0), 8.0);
            let w = kernel[x + 2] * kernel[y + 2] * wd * wn;
            sum += unpack_rgba(src[k]) * w;
            total += w;
        }
    }
    dst[index] = pack_rgba(select(centre, sum / total, total > 1e-5));
}

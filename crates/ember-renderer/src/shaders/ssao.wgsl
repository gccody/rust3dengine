// Screen-space ambient occlusion (normal-oriented hemisphere kernel) and depth-aware blur.

const KERNEL_SIZE: u32 = 32u;

struct SsaoParams {
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
    kernel: array<vec4<f32>, 32>,
    // x: radius, y: bias, z: intensity, w: sample count.
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> ssao: SsaoParams;
@group(0) @binding(1) var t_depth: texture_depth_2d;
@group(0) @binding(2) var t_normal: texture_2d<f32>;
@group(0) @binding(3) var t_noise: texture_2d<f32>;

fn view_pos(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    let p = ssao.inv_proj * ndc;
    return p.xyz / p.w;
}

@fragment
fn fs_ssao(in: FullscreenOut) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(t_depth));
    let px = vec2<i32>(in.position.xy);
    let depth = textureLoad(t_depth, px, 0);
    if depth <= 0.0 {
        // Sky (reversed Z far plane): no occlusion.
        return vec4<f32>(1.0);
    }
    let uv = (vec2<f32>(px) + vec2<f32>(0.5)) / vec2<f32>(size);
    let p = view_pos(uv, depth);
    let n = normalize(textureLoad(t_normal, px, 0).xyz);
    let noise = textureLoad(t_noise, px % vec2<i32>(4), 0).xyz;
    var t = noise - n * dot(noise, n);
    if length(t) < 1e-4 {
        t = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.x) > 0.9);
        t = t - n * dot(t, n);
    }
    t = normalize(t);
    let b = cross(n, t);
    let tbn = mat3x3<f32>(t, b, n);

    let radius = ssao.params.x;
    let bias = ssao.params.y;
    let count = min(u32(ssao.params.w), KERNEL_SIZE);
    var occlusion = 0.0;
    for (var i = 0u; i < count; i++) {
        // Project a hemisphere sample to find which surface is visible in that direction.
        let s = p + (tbn * ssao.kernel[i].xyz) * radius;
        let clip = ssao.proj * vec4<f32>(s, 1.0);
        if clip.w <= 1e-5 {
            continue;
        }
        let ndc = clip.xy / clip.w;
        let suv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
        if any(suv < vec2<f32>(0.0)) || any(suv >= vec2<f32>(1.0)) {
            continue;
        }
        let spx = vec2<i32>(suv * vec2<f32>(size));
        let sd = textureLoad(t_depth, spx, 0);
        if sd <= 0.0 {
            continue;
        }
        // Occlusion is measured from the visible surface point itself (normal-oriented,
        // Alchemy-style): points lying on the receiver's tangent plane never occlude, which
        // keeps flat surfaces free of self-occlusion banding at grazing angles.
        let q = view_pos((vec2<f32>(spx) + vec2<f32>(0.5)) / vec2<f32>(size), sd);
        let v = q - p;
        let d = length(v);
        if d > 1e-4 {
            let height = (dot(n, v) - bias) / d;
            let falloff = clamp(1.0 - (d * d) / (4.0 * radius * radius), 0.0, 1.0);
            occlusion += max(height, 0.0) * falloff;
        }
    }
    let ao = 1.0 - 2.0 * occlusion / f32(max(count, 1u));
    return vec4<f32>(pow(clamp(ao, 0.0, 1.0), ssao.params.z));
}


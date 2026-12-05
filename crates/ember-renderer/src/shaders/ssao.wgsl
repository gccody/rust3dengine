// Screen-space ambient occlusion, at half resolution.
//
// For each pixel the view-space position and normal are reconstructed, and N samples are
// taken on a golden-angle spiral inside the projection of a view-space sphere of `radius`
// (so the effect keeps its world size at every distance). Each sample is the visible surface
// point at that pixel; it occludes by how far it rises above the receiver's tangent plane
// (Alchemy / McGuire 2011: max(0, n·v − bias) / (v·v + ε), with a smooth range falloff).
// The spiral is rotated per pixel with interleaved gradient noise, and the bilateral blur
// that follows removes the noise without bleeding across depth or normal edges.

struct SsaoParams {
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
    // x: radius, y: bias, z: intensity (power), w: sample count.
    params: vec4<f32>,
    // x, y: target size, z, w: reciprocal size.
    screen: vec4<f32>,
};

@group(0) @binding(0) var<uniform> ssao: SsaoParams;
@group(0) @binding(1) var t_depth: texture_depth_2d;
@group(0) @binding(2) var t_normal: texture_2d<f32>;

fn view_pos(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    let p = ssao.inv_proj * ndc;
    return p.xyz / p.w;
}

// Jimenez's interleaved gradient noise in [0, 1).
fn ign(px: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(px, vec2<f32>(0.06711056, 0.00583715))));
}

@fragment
fn fs_ssao(in: FullscreenOut) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(t_depth));
    // Rendered at half resolution: each output pixel takes the top-left full-resolution pixel
    // of its 2×2 block (sample offsets below are in full-resolution pixels).
    let px = min(vec2<i32>(in.position.xy) * 2, size - vec2<i32>(1));
    let depth = textureLoad(t_depth, px, 0);
    if depth <= 0.0 {
        // Sky (reversed Z far plane): no occlusion.
        return vec4<f32>(1.0);
    }
    let uv = (vec2<f32>(px) + vec2<f32>(0.5)) * ssao.screen.zw;
    let p = view_pos(uv, depth);
    let n = normalize(textureLoad(t_normal, px, 0).xyz);
    let radius = ssao.params.x;
    let bias = ssao.params.y;
    let count = u32(ssao.params.w);

    // Screen-space radius of the view-space sphere (works for perspective and orthographic
    // projections: clip.w is the view depth or 1).
    let clip = ssao.proj * vec4<f32>(p, 1.0);
    let radius_px = radius * ssao.proj[1][1] * 0.5 * ssao.screen.y / max(clip.w, 1e-4);
    if radius_px < 1.0 {
        return vec4<f32>(1.0);
    }
    let max_px = min(radius_px, ssao.screen.y * 0.25);

    let rotation = ign(vec2<f32>(px)) * 6.2831853;
    var occlusion = 0.0;
    let r2 = radius * radius;
    // Depth precision drops with distance: grow the bias with it.
    let bias_eff = bias * max(1.0, length(p) * 0.1);
    for (var i = 0u; i < count; i++) {
        let fi = f32(i);
        // Golden-angle spiral with linear radial spacing: samples concentrate near the
        // center, where contact occlusion lives, while still reaching the full radius.
        let t = (fi + 0.5) / f32(count);
        let angle = fi * 2.39996323 + rotation;
        let offset = vec2<f32>(cos(angle), sin(angle)) * (t * max_px);
        let spx = clamp(vec2<i32>(vec2<f32>(px) + offset), vec2<i32>(0), size - vec2<i32>(1));
        let sd = textureLoad(t_depth, spx, 0);
        if sd <= 0.0 {
            continue;
        }
        let q = view_pos((vec2<f32>(spx) + vec2<f32>(0.5)) * ssao.screen.zw, sd);
        let v = q - p;
        let vv = dot(v, v);
        // Full weight inside the radius, fading out to sqrt(2) · radius (far surfaces that
        // merely project into the disk, e.g. a background wall, do not occlude).
        let falloff = clamp(2.0 - vv / r2, 0.0, 1.0);
        // Sine of the sample's elevation above the tangent plane: 1 straight above, 0 on
        // the plane. Weighted by a smooth range falloff.
        occlusion += max(dot(n, v) - bias_eff, 0.0) * inverseSqrt(vv + 1e-6 * r2) * falloff;
    }
    // Calibrated so the floor next to a 90° crease reads ~0.5 after the blur (half of the
    // cosine-weighted hemisphere is blocked there); flat surfaces stay at exactly 1.
    let ao = clamp(1.0 - 2.8 * occlusion / f32(max(count, 1u)), 0.0, 1.0);
    return vec4<f32>(pow(ao, ssao.params.z));
}

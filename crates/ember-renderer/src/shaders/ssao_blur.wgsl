// Depth-aware 4x4 blur of the raw SSAO term.

// Prefix of the SSAO parameter block (the same buffer is bound).
struct BlurParams {
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
};

// 4x4 depth-aware blur matching the 4x4 rotation noise tile.
@group(0) @binding(0) var t_ao: texture_2d<f32>;
@group(0) @binding(1) var t_blur_depth: texture_depth_2d;
@group(0) @binding(2) var<uniform> blur_proj: BlurParams;

fn linear_depth(depth: f32) -> f32 {
    let p = blur_proj.inv_proj * vec4<f32>(0.0, 0.0, depth, 1.0);
    return -p.z / p.w;
}

@fragment
fn fs_blur(in: FullscreenOut) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(t_ao));
    let px = vec2<i32>(in.position.xy);
    let center_depth = textureLoad(t_blur_depth, px, 0);
    if center_depth <= 0.0 {
        return vec4<f32>(1.0);
    }
    let center_z = linear_depth(center_depth);
    var sum = 0.0;
    var weight = 0.0;
    for (var y = -2; y < 2; y++) {
        for (var x = -2; x < 2; x++) {
            let q = clamp(px + vec2<i32>(x, y), vec2<i32>(0), size - vec2<i32>(1));
            let z = linear_depth(textureLoad(t_blur_depth, q, 0));
            let w = select(0.0, 1.0, abs(z - center_z) <= 0.05 * center_z + 0.02);
            sum += textureLoad(t_ao, q, 0).r * w;
            weight += w;
        }
    }
    return vec4<f32>(select(1.0, sum / weight, weight > 0.0));
}

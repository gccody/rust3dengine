// Depth of field: a scatter-as-gather disk blur of the HDR image driven by a thin-lens
// circle of confusion (CoC) computed from the scene depth.
//
// Every pixel gathers samples on a golden-angle spiral out to the largest blur radius. A
// sample contributes when its own CoC reaches the centre pixel (so blurred foreground spills
// over sharp background, as a real lens does), but a sample *behind* the centre is limited to
// the centre's CoC, so a sharp foreground object never gets smeared by the blurred
// background behind it.

struct DofParams {
    inv_proj: mat4x4<f32>,
    // x: CoC scale in pixels, y: focus distance, z: max radius in pixels, w: sample count.
    params: vec4<f32>,
    // x, y: size in pixels, z, w: reciprocals.
    screen: vec4<f32>,
};

@group(0) @binding(0) var t_color: texture_2d<f32>;
@group(0) @binding(1) var t_depth: texture_depth_2d;
@group(0) @binding(2) var<uniform> dof: DofParams;

// Distance from the camera plane of a reversed-Z depth value.
fn dof_linear_depth(px: vec2<i32>) -> f32 {
    let d = textureLoad(t_depth, px, 0);
    let v = dof.inv_proj * vec4<f32>(0.0, 0.0, d, 1.0);
    let w = select(v.w, 1e-8, abs(v.w) < 1e-8);
    return max(-v.z / w, 1e-4);
}

// Signed CoC radius in pixels (negative in front of the focus plane).
fn dof_coc(depth: f32) -> f32 {
    let c = dof.params.x * (depth - dof.params.y) / depth;
    return clamp(c, -dof.params.z, dof.params.z);
}

@fragment
fn fs_dof(in: FullscreenOut) -> @location(0) vec4<f32> {
    let size = vec2<i32>(dof.screen.xy);
    let px = vec2<i32>(in.position.xy);
    let center = textureLoad(t_color, px, 0).rgb;
    let center_depth = dof_linear_depth(px);
    let center_coc = abs(dof_coc(center_depth));
    let radius = dof.params.z;
    if radius < 0.5 {
        return vec4<f32>(center, 1.0);
    }
    let count = u32(dof.params.w);
    var sum = center;
    var weight = 1.0;
    for (var i = 0u; i < count; i++) {
        let fi = f32(i) + 0.5;
        let r = sqrt(fi / f32(count)) * radius;
        let angle = fi * 2.39996323;
        let offset = vec2<f32>(cos(angle), sin(angle)) * r;
        let spx = clamp(px + vec2<i32>(round(offset)), vec2<i32>(0), size - vec2<i32>(1));
        let sample_depth = dof_linear_depth(spx);
        var coc = abs(dof_coc(sample_depth));
        if sample_depth > center_depth {
            coc = min(coc, center_coc);
        }
        let w = clamp(coc - r + 1.0, 0.0, 1.0);
        sum += textureLoad(t_color, spx, 0).rgb * w;
        weight += w;
    }
    return vec4<f32>(min(sum / weight, vec3<f32>(65000.0)), 1.0);
}

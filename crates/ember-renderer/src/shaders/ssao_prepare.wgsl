// First SSAO pass: packs what the occlusion and blur passes read per tap (the normal and the
// linear view depth of the top-left full-resolution pixel of each 2×2 block) into one
// half-resolution Rgba16Float texel. The occlusion spiral and the blurs then make one small
// fetch per tap instead of a depth and a normal fetch scattered over full-resolution
// targets (a quarter of the memory, which stays in cache), and depth is unprojected once per
// pixel instead of once per tap. Sky pixels store w = 0.

// Prefix of the SSAO parameter block (the same buffer is bound).
struct PrepareParams {
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> prep: PrepareParams;
@group(0) @binding(1) var t_depth: texture_2d<f32>;
@group(0) @binding(2) var t_normal: texture_2d<f32>;

@fragment
fn fs_prepare(in: FullscreenOut) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(t_depth));
    let px = min(vec2<i32>(in.position.xy) * 2, size - vec2<i32>(1));
    let depth = textureLoad(t_depth, px, 0).r;
    if depth <= 0.0 {
        // Sky (reversed Z far plane).
        return vec4<f32>(0.0);
    }
    let p = prep.inv_proj * vec4<f32>(0.0, 0.0, depth, 1.0);
    // The normal target stores `n * 0.5 + 0.5`.
    let n = textureLoad(t_normal, px, 0).xyz * 2.0 - vec3<f32>(1.0);
    return vec4<f32>(n, max(-p.z / p.w, 1e-4));
}

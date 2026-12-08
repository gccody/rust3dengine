// Resolves the multisampled prepass (depth + view-space normals) to single-sample targets for
// SSAO, its blur, fog-free depth tests of debug lines and the wireframe overlay. Hardware
// depth resolve is not portable, so every pixel keeps its nearest sample (reversed Z: the
// largest depth) and that sample's normal, which keeps silhouettes of the front surface.

// Samples per pixel (GLSL ES has no textureNumSamples).
override SAMPLES: i32 = 4;

@group(0) @binding(0) var t_ms_depth: texture_multisampled_2d<f32>;
@group(0) @binding(1) var t_ms_normal: texture_multisampled_2d<f32>;

struct ResolveOut {
    @location(0) normal: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_resolve(in: FullscreenOut) -> ResolveOut {
    let px = vec2<i32>(in.position.xy);
    let samples = SAMPLES;
    var best = 0;
    var depth = textureLoad(t_ms_depth, px, 0).r;
    for (var s = 1; s < samples; s++) {
        let d = textureLoad(t_ms_depth, px, s).r;
        if d > depth {
            depth = d;
            best = s;
        }
    }
    var out: ResolveOut;
    out.depth = depth;
    out.normal = textureLoad(t_ms_normal, px, best);
    return out;
}

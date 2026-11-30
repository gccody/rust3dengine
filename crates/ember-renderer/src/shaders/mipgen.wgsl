// Mipmap generation by bilinear downsampling of the previous level.

@group(0) @binding(0) var t_src: texture_2d<f32>;
@group(0) @binding(1) var s_src: sampler;

@fragment
fn fs_blit(in: FullscreenOut) -> @location(0) vec4<f32> {
    return textureSampleLevel(t_src, s_src, in.uv, 0.0);
}

// Render scale: resamples the finished frame, rendered at a fraction or multiple of the
// output size (`Renderer::set_render_scale`), to the output target.
//
// Upscaling uses a Catmull-Rom (bicubic, B = 0, C = 0.5) filter in nine bilinear taps
// (the separable weights of the 4x4 footprint folded into the hardware filter): sharper
// than bilinear without its blur, at the cost of a slight overshoot at hard edges, which is
// clamped. Downscaling (supersampling) uses one bilinear tap: at a scale of 2 the tap lands
// on the corner of four source texels, an exact 2x2 box filter.

@group(0) @binding(0) var t_src: texture_2d<f32>;
@group(0) @binding(1) var s_src: sampler;

@fragment
fn fs_upscale_bilinear(in: FullscreenOut) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSampleLevel(t_src, s_src, in.uv, 0.0).rgb, 1.0);
}

@fragment
fn fs_upscale_bicubic(in: FullscreenOut) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(t_src));
    let inv = 1.0 / size;
    // The texel whose center is at or left/above the sample, and the offset from it.
    let pos = in.uv * size;
    let center = floor(pos - 0.5) + 0.5;
    let f = pos - center;
    // Catmull-Rom weights of the four texels on each axis.
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    // The two middle texels share one bilinear tap placed by their weights.
    let w12 = w1 + w2;
    let o12 = w2 / w12;
    let t0 = (center - 1.0) * inv;
    let t3 = (center + 2.0) * inv;
    let t12 = (center + o12) * inv;
    var c = vec3<f32>(0.0);
    c += textureSampleLevel(t_src, s_src, vec2<f32>(t0.x, t0.y), 0.0).rgb * (w0.x * w0.y);
    c += textureSampleLevel(t_src, s_src, vec2<f32>(t12.x, t0.y), 0.0).rgb * (w12.x * w0.y);
    c += textureSampleLevel(t_src, s_src, vec2<f32>(t3.x, t0.y), 0.0).rgb * (w3.x * w0.y);
    c += textureSampleLevel(t_src, s_src, vec2<f32>(t0.x, t12.y), 0.0).rgb * (w0.x * w12.y);
    c += textureSampleLevel(t_src, s_src, vec2<f32>(t12.x, t12.y), 0.0).rgb * (w12.x * w12.y);
    c += textureSampleLevel(t_src, s_src, vec2<f32>(t3.x, t12.y), 0.0).rgb * (w3.x * w12.y);
    c += textureSampleLevel(t_src, s_src, vec2<f32>(t0.x, t3.y), 0.0).rgb * (w0.x * w3.y);
    c += textureSampleLevel(t_src, s_src, vec2<f32>(t12.x, t3.y), 0.0).rgb * (w12.x * w3.y);
    c += textureSampleLevel(t_src, s_src, vec2<f32>(t3.x, t3.y), 0.0).rgb * (w3.x * w3.y);
    // The negative lobes overshoot at hard edges; the frame is display-referred here.
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

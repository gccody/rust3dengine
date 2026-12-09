// Depth-tested game UI: egui's vertex format, colors and blending, plus a per-pixel test of
// the canvas plane's depth against the scene's (reverse-Z) depth buffer. The color math
// mirrors egui-wgpu's egui.wgsl so depth-tested and plain UI look the same.

struct VertexOutput {
    @location(0) tex_coord: vec2<f32>,
    @location(1) color: vec4<f32>, // gamma 0-1, premultiplied
    @builtin(position) position: vec4<f32>,
};

struct Locals {
    screen_size: vec2<f32>,
    dithering: u32,
    _pad: u32,
    // Plane depth at pixel (x, y): plane.x * x + plane.y * y + plane.z.
    plane: vec4<f32>,
};
@group(0) @binding(0) var<uniform> r_locals: Locals;
@group(0) @binding(1) var r_depth: texture_depth_2d;

@group(1) @binding(0) var r_tex_color: texture_2d<f32>;
@group(1) @binding(1) var r_tex_sampler: sampler;

fn interleaved_gradient_noise(n: vec2<f32>) -> f32 {
    let f = 0.06711056 * n.x + 0.00583715 * n.y;
    return fract(52.9829189 * fract(f));
}

fn dither_interleaved(rgb: vec3<f32>, levels: f32, frag_coord: vec4<f32>) -> vec3<f32> {
    var noise = interleaved_gradient_noise(frag_coord.xy);
    noise = (noise - 0.5) * 0.95;
    return rgb + noise / (levels - 1.0);
}

fn linear_from_gamma_rgb(srgb: vec3<f32>) -> vec3<f32> {
    let cutoff = srgb < vec3<f32>(0.04045);
    let lower = srgb / vec3<f32>(12.92);
    let higher = pow((srgb + vec3<f32>(0.055)) / vec3<f32>(1.055), vec3<f32>(2.4));
    return select(higher, lower, cutoff);
}

fn unpack_color(color: u32) -> vec4<f32> {
    return vec4<f32>(
        f32(color & 255u),
        f32((color >> 8u) & 255u),
        f32((color >> 16u) & 255u),
        f32((color >> 24u) & 255u),
    ) / 255.0;
}

@vertex
fn vs_main(
    @location(0) a_pos: vec2<f32>,
    @location(1) a_tex_coord: vec2<f32>,
    @location(2) a_color: u32,
) -> VertexOutput {
    var out: VertexOutput;
    out.tex_coord = a_tex_coord;
    out.color = unpack_color(a_color);
    out.position = vec4<f32>(
        2.0 * a_pos.x / r_locals.screen_size.x - 1.0,
        1.0 - 2.0 * a_pos.y / r_locals.screen_size.y,
        0.0,
        1.0,
    );
    return out;
}

// The UI color in gamma space, or `discard` where the scene is in front of the canvas.
fn shade(in: VertexOutput) -> vec4<f32> {
    let tex_gamma = textureSample(r_tex_color, r_tex_sampler, in.tex_coord);
    // The scene may be rendered at a render scale: map the UI pixel onto the depth buffer.
    let dims = vec2<i32>(textureDimensions(r_depth));
    let at = in.position.xy * vec2<f32>(dims) / r_locals.screen_size;
    let texel = clamp(vec2<i32>(at), vec2<i32>(0, 0), dims - vec2<i32>(1, 1));
    let scene = textureLoad(r_depth, texel, 0);
    let ui = dot(r_locals.plane.xy, in.position.xy) + r_locals.plane.z;
    // Reverse Z: larger is nearer. The tolerance (0.1% of the distance) keeps UI lying on a
    // surface from flickering against it.
    if scene > ui * 1.001 {
        discard;
    }
    var out_color_gamma = in.color * tex_gamma;
    if r_locals.dithering == 1u {
        let rgb = dither_interleaved(out_color_gamma.rgb, 256.0, in.position);
        out_color_gamma = vec4<f32>(rgb, out_color_gamma.a);
    }
    return out_color_gamma;
}

@fragment
fn fs_main_linear_framebuffer(in: VertexOutput) -> @location(0) vec4<f32> {
    let c = shade(in);
    return vec4<f32>(linear_from_gamma_rgb(c.rgb), c.a);
}

@fragment
fn fs_main_gamma_framebuffer(in: VertexOutput) -> @location(0) vec4<f32> {
    return shade(in);
}

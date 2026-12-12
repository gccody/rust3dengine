// Screen-space global illumination: declarations shared by its four compute passes (trace,
// temporal accumulation, denoise, resolve; see `renderer/ssgi.rs`). Appended after
// fx_common.wgsl (FX_FAR_DEPTH, fx_noise) and normal_pack.wgsl (unpack_prepass_normal).
//
// The trace, the accumulation and the denoiser work at half resolution: half texel k
// stands for the full-resolution pixel 2k (the top-left one of its 2×2 block), whose linear
// depth and normal it uses. Half-resolution images are storage buffers of RGBA16F packed
// into two words (by hand, see `ssgi_half_bits`), row by row, so they need no storage texture format
// beyond the core ones and cost 8 bytes per texel.

struct Ssgi {
    // View space -> clip space of this frame.
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
    // View space of this frame -> clip space of the previous frame (history lookups).
    reproject: mat4x4<f32>,
    // View space of this frame -> view space of the previous frame (disocclusion test).
    to_prev_view: mat4x4<f32>,
    // Full width and height, half width and height.
    size: vec4<u32>,
    // x: max ray length, y: thickness, z: history weight (0: no usable history), w: highest
    // mip of the previous frame's HDR image.
    params: vec4<f32>,
    // x: rays per pixel, y: steps per ray, z: noise offset of this frame, w: 1 when the
    // previous frame's HDR image can be read.
    params2: vec4<f32>,
};

@group(0) @binding(0) var<uniform> ssgi: Ssgi;

fn ssgi_full() -> vec2<u32> {
    return ssgi.size.xy;
}

fn ssgi_half() -> vec2<u32> {
    return ssgi.size.zw;
}

fn half_index(p: vec2<u32>) -> u32 {
    return p.y * ssgi.size.z + p.x;
}

// Half-float bits of `v` clamped to 0..65000, rounded to nearest; values below the
// smallest normal half are 0. By hand, like `gi_half_bits` in gi.wgsl: Apple's Metal
// compiler miscompiles the packing builtins and some devices lack them.
fn ssgi_half_bits(v: f32) -> u32 {
    let c = clamp(v, 0.0, 65000.0);
    if c < 6.1035156e-5 {
        return 0u;
    }
    let b = bitcast<u32>(c) + 0x1000u;
    let e = u32(i32(b >> 23u) - 112);
    return (e << 10u) | ((b >> 13u) & 0x3ffu);
}

// The value of the (positive, normal or zero) half-float bits `h`.
fn ssgi_half_value(h: u32) -> f32 {
    let e = (h >> 10u) & 31u;
    if e == 0u {
        return 0.0;
    }
    return bitcast<f32>(((e + 112u) << 23u) | ((h & 0x3ffu) << 13u));
}

fn pack_rgba(v: vec4<f32>) -> vec2<u32> {
    return vec2<u32>(
        ssgi_half_bits(v.x) | (ssgi_half_bits(v.y) << 16u),
        ssgi_half_bits(v.z) | (ssgi_half_bits(v.w) << 16u),
    );
}

fn unpack_rgba(w: vec2<u32>) -> vec4<f32> {
    return vec4<f32>(
        ssgi_half_value(w.x & 0xffffu),
        ssgi_half_value(w.x >> 16u),
        ssgi_half_value(w.y & 0xffffu),
        ssgi_half_value(w.y >> 16u),
    );
}

fn is_orthographic() -> bool {
    return ssgi.proj[3].w > 0.5;
}

// View-space position of the surface at full-resolution pixel position `pixel` (a pixel
// centre is at k + 0.5) with linear view depth `depth`.
fn ssgi_view_pos(pixel: vec2<f32>, depth: f32) -> vec3<f32> {
    let full = vec2<f32>(ssgi_full());
    let ndc = vec2<f32>(pixel.x / full.x * 2.0 - 1.0, 1.0 - pixel.y / full.y * 2.0);
    let q = ssgi.inv_proj * vec4<f32>(ndc, 0.5, 1.0);
    let p = q.xyz / q.w;
    if is_orthographic() {
        return vec3<f32>(p.xy, -depth);
    }
    return p * (depth / max(-p.z, 1e-6));
}

// Pixel position (xy) and clip w (z) of a view-space point in this frame.
fn ssgi_screen(p: vec3<f32>) -> vec3<f32> {
    let clip = ssgi.proj * vec4<f32>(p, 1.0);
    let w = select(clip.w, 1e-6, abs(clip.w) < 1e-6);
    let ndc = clip.xy / w;
    let full = vec2<f32>(ssgi_full());
    return vec3<f32>((ndc.x * 0.5 + 0.5) * full.x, (0.5 - ndc.y * 0.5) * full.y, w);
}

// Texture coordinate of a view-space point of this frame in the previous frame (outside
// 0..1 when it was off screen or behind the camera).
fn ssgi_prev_uv(p: vec3<f32>) -> vec2<f32> {
    let prev = ssgi.reproject * vec4<f32>(p, 1.0);
    if prev.w <= 1e-5 {
        return vec2<f32>(-1.0);
    }
    return vec2<f32>(prev.x / prev.w * 0.5 + 0.5, 0.5 - prev.y / prev.w * 0.5);
}

// Whether two linear depths belong to the same surface (relative tolerance).
fn same_surface(a: f32, b: f32, tolerance: f32) -> bool {
    return abs(a - b) <= tolerance * max(a, b) + 0.02;
}

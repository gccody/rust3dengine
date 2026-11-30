// Final composite: exposure, bloom, tonemapping (ACES fitted / AgX / clamp) and optional sRGB
// encoding for non-sRGB output formats.

override ENCODE_SRGB: bool = false;

struct TonemapParams {
    // x: exposure, y: tonemapper (0 ACES, 1 AgX, 2 none), z: bloom intensity divided by the
    // number of bloom mips (the upsample chain sums all levels), w: bloom enabled.
    params: vec4<f32>,
};

@group(0) @binding(0) var t_hdr: texture_2d<f32>;
@group(0) @binding(1) var t_bloom: texture_2d<f32>;
@group(0) @binding(2) var s_linear: sampler;
@group(0) @binding(3) var<uniform> tonemap: TonemapParams;

// Stephen Hill's fitted ACES RRT + ODT (sRGB primaries).
fn aces_fitted(color: vec3<f32>) -> vec3<f32> {
    let input_mat = mat3x3<f32>(
        vec3<f32>(0.59719, 0.07600, 0.02840),
        vec3<f32>(0.35458, 0.90834, 0.13383),
        vec3<f32>(0.04823, 0.01566, 0.83777),
    );
    let output_mat = mat3x3<f32>(
        vec3<f32>(1.60475, -0.10208, -0.00327),
        vec3<f32>(-0.53108, 1.10813, -0.07276),
        vec3<f32>(-0.07367, -0.00605, 1.07602),
    );
    let v = input_mat * color;
    let a = v * (v + 0.0245786) - 0.000090537;
    let b = v * (0.983729 * v + 0.4329510) + 0.238081;
    return clamp(output_mat * (a / b), vec3<f32>(0.0), vec3<f32>(1.0));
}

// AgX base (Troy Sobotka) with Benjamin Wrensch's polynomial sigmoid approximation.
fn agx_contrast(x: vec3<f32>) -> vec3<f32> {
    let x2 = x * x;
    let x4 = x2 * x2;
    return 15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x - 0.00232;
}

fn agx(color: vec3<f32>) -> vec3<f32> {
    let agx_mat = mat3x3<f32>(
        0.842479062253094, 0.0423282422610123, 0.0423756549057051,
        0.0784335999999992, 0.878468636469772, 0.0784336,
        0.0792237451477643, 0.0791661274605434, 0.879142973793104,
    );
    let agx_mat_inv = mat3x3<f32>(
        1.19687900512017, -0.0528968517574562, -0.0529716355144438,
        -0.0980208811401368, 1.15190312990417, -0.0980434501171241,
        -0.0990297440797205, -0.0989611768448433, 1.15107367264116,
    );
    let min_ev = -12.47393;
    let max_ev = 4.026069;
    var v = agx_mat * max(color, vec3<f32>(1e-10));
    v = clamp(log2(v), vec3<f32>(min_ev), vec3<f32>(max_ev));
    v = (v - min_ev) / (max_ev - min_ev);
    v = agx_contrast(v);
    v = agx_mat_inv * v;
    // The AgX base look is display encoded (~2.2 gamma); return linear values.
    return pow(clamp(v, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.2));
}

@fragment
fn fs_tonemap(in: FullscreenOut) -> @location(0) vec4<f32> {
    let px = vec2<i32>(in.position.xy);
    var c = textureLoad(t_hdr, px, 0).rgb * tonemap.params.x;
    if tonemap.params.w > 0.5 {
        c += textureSampleLevel(t_bloom, s_linear, in.uv, 0.0).rgb * tonemap.params.z;
    }
    c = clamp(c, vec3<f32>(0.0), vec3<f32>(65504.0));
    let mode = u32(tonemap.params.y);
    if mode == 0u {
        c = aces_fitted(c);
    } else if mode == 1u {
        c = agx(c);
    } else {
        c = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if ENCODE_SRGB {
        c = linear_to_srgb(c);
    }
    return vec4<f32>(c, 1.0);
}

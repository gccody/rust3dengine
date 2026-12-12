// Final composite: chromatic aberration, exposure (manual, compensation and eye
// adaptation), bloom, white balance, contrast, saturation, tonemapping (ACES fitted / AgX /
// hue-preserving / Tony McMapface / clamp, or an HDR LUT in ACEScct), lift/gamma/gain,
// display 3D LUT, vignette, film grain and optional sRGB encoding for non-sRGB output
// formats. Debug views bypass everything but the encoding.

override ENCODE_SRGB: bool = false;

struct TonemapParams {
    // x: exposure, y: tonemapper (0 ACES, 1 AgX, 2 none, 3 probe capture, 4 hue-preserving,
    // 5 Tony McMapface), z: bloom intensity divided by the weight of the bloom chain
    // (the upsample sums all levels, each coarser one times the spread), w: bloom enabled.
    params: vec4<f32>,
    // Columns of the white balance matrix.
    wb0: vec4<f32>,
    wb1: vec4<f32>,
    wb2: vec4<f32>,
    // x: contrast, y: saturation, z: LUT strength, w: LUT size.
    grade: vec4<f32>,
    // rgb: lift, w: vignette intensity.
    lift: vec4<f32>,
    // rgb: 1 / gamma, w: vignette smoothness.
    inv_gamma: vec4<f32>,
    // rgb: gain, w: chromatic aberration.
    gain: vec4<f32>,
    // x: grain intensity, y: frame seed, z: auto exposure, w: debug view id.
    misc: vec4<f32>,
    // rgb: LUT domain minimum, w: LUT input (0 display values, 1 ACEScct scene values).
    lut_min: vec4<f32>,
    // rgb: 1 / LUT domain size, w: lens dirt intensity (0 without dirt).
    lut_scale: vec4<f32>,
};

@group(0) @binding(0) var t_hdr: texture_2d<f32>;
@group(0) @binding(1) var t_bloom: texture_2d<f32>;
@group(0) @binding(2) var s_linear: sampler;
@group(0) @binding(3) var<uniform> tonemap: TonemapParams;
@group(0) @binding(4) var t_lut: texture_3d<f32>;
// x: adapted EV (eye adaptation).
@group(0) @binding(5) var<storage, read> exposure_state: array<f32, 4>;
// Tony McMapface's 48³ LUT (a 2³ placeholder until the tone mapper is first used).
@group(0) @binding(6) var t_tony: texture_3d<f32>;
// Lens dirt (black without one), stretched over the view, multiplying the bloom glow.
@group(0) @binding(7) var t_dirt: texture_2d<f32>;

const VIEW_OVERDRAW: u32 = 8u;
const VIEW_FALSE_COLOR: u32 = 13u;

// False colour: the exposed brightness of a pixel in stops from middle grey (0.18), in
// bands like a cinema camera's exposure tool. Under-exposed stops are cold, middle grey is
// green, highlights warm and clipping red; each band keeps a little of the image's own
// brightness so shapes stay readable.
fn false_color(c: vec3<f32>) -> vec3<f32> {
    let luma = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    let stops = log2(max(luma, 1e-8) / 0.18);
    var band = vec3<f32>(0.0);
    if stops < -6.0 {
        band = vec3<f32>(0.05, 0.0, 0.1);
    } else if stops < -4.0 {
        band = vec3<f32>(0.35, 0.05, 0.55);
    } else if stops < -2.5 {
        band = vec3<f32>(0.05, 0.15, 0.75);
    } else if stops < -1.0 {
        band = vec3<f32>(0.0, 0.5, 0.6);
    } else if stops < -0.5 {
        band = vec3<f32>(0.35, 0.35, 0.35);
    } else if stops < 0.5 {
        band = vec3<f32>(0.1, 0.65, 0.15);
    } else if stops < 1.5 {
        band = vec3<f32>(0.6, 0.6, 0.6);
    } else if stops < 2.5 {
        band = vec3<f32>(0.95, 0.55, 0.7);
    } else if stops < 3.5 {
        band = vec3<f32>(0.95, 0.9, 0.1);
    } else if stops < 4.5 {
        band = vec3<f32>(1.0, 0.5, 0.0);
    } else {
        band = vec3<f32>(1.0, 0.0, 0.0);
    }
    let shade = 0.8 + 0.2 * clamp(luma / (1.0 + luma), 0.0, 1.0);
    return tm_srgb_decode(band * shade);
}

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


// Hue-preserving: the ACES curve on the brightest channel, the colour scaled with it, so
// saturated highlights keep their hue; past a peak of 4 the colour blends gently (at most
// half way) towards white. Mirrors `color::hue_preserving_tonemap`.
fn hue_preserving(color: vec3<f32>) -> vec3<f32> {
    let c = max(color, vec3<f32>(0.0));
    let peak = max(c.r, max(c.g, c.b));
    if peak <= 1e-6 {
        return vec3<f32>(0.0);
    }
    let mapped = aces_fitted(vec3<f32>(peak)).g;
    let white = 1.0 - exp(-max(peak - 4.0, 0.0) / 64.0);
    let ratio = mix(c / peak, vec3<f32>(1.0), white * 0.5);
    return clamp(ratio * mapped, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Tony McMapface (Tomasz Stachowiak): the 48³ LUT indexed by x / (x + 1) of the exposed
// scene-linear color, display-linear output. Mirrors `color::tony_mc_mapface`.
fn tony_mc_mapface(color: vec3<f32>) -> vec3<f32> {
    let c = max(color, vec3<f32>(0.0));
    let encoded = c / (c + vec3<f32>(1.0));
    let n = 48.0;
    return textureSampleLevel(t_tony, s_linear, encoded * ((n - 1.0) / n) + vec3<f32>(0.5 / n), 0.0).rgb;
}

// ACEScct of a linear Rec.709 color: AP1 primaries (Bradford D65 -> D60), log encoding.
// Mirrors `lut::acescct_from_linear`.
fn acescct(color: vec3<f32>) -> vec3<f32> {
    let rec709_to_ap1 = mat3x3<f32>(
        vec3<f32>(0.6130974024, 0.0701937225, 0.0206155929),
        vec3<f32>(0.3395231462, 0.9163538791, 0.1095697729),
        vec3<f32>(0.0473794514, 0.0134523985, 0.8698146342),
    );
    let ap1 = max(rec709_to_ap1 * color, vec3<f32>(0.0));
    let toe = 10.5402377416545 * ap1 + vec3<f32>(0.0729055341958355);
    let lg = (log2(max(ap1, vec3<f32>(1e-10))) + vec3<f32>(9.72)) / 17.52;
    return select(lg, toe, ap1 <= vec3<f32>(0.0078125));
}

// The grading LUT at `coord` (in its domain), with texel-center addressing.
fn sample_grading_lut(coord: vec3<f32>) -> vec3<f32> {
    let n = tonemap.grade.w;
    let uvw = clamp((coord - tonemap.lut_min.xyz) * tonemap.lut_scale.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
    return textureSampleLevel(t_lut, s_linear, uvw * ((n - 1.0) / n) + vec3<f32>(0.5 / n), 0.0).rgb;
}

fn tm_srgb_decode(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = x / 12.92;
    let hi = pow((x + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, x <= vec3<f32>(0.04045));
}

fn heat_map(count: f32) -> vec3<f32> {
    if count < 0.5 {
        return vec3<f32>(0.0);
    }
    let t = clamp((count - 1.0) / 7.0, 0.0, 1.0);
    let cold = vec3<f32>(0.1, 0.25, 1.0);
    let mid = vec3<f32>(0.1, 1.0, 0.2);
    let hot = vec3<f32>(1.0, 0.1, 0.05);
    return select(mix(mid, hot, (t - 0.43) / 0.57), mix(cold, mid, t / 0.43), t < 0.43);
}

// Interleaved gradient noise in [0, 1).
fn grain_noise(px: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(px, vec2<f32>(0.06711056, 0.00583715))));
}

fn output(c: vec3<f32>) -> vec4<f32> {
    var o = c;
    if ENCODE_SRGB {
        o = linear_to_srgb(o);
    }
    return vec4<f32>(o, 1.0);
}

@fragment
fn fs_tonemap(in: FullscreenOut) -> @location(0) vec4<f32> {
    let px = vec2<i32>(in.position.xy);
    let debug_view = u32(tonemap.misc.w);
    if debug_view == VIEW_OVERDRAW {
        return output(tm_srgb_decode(heat_map(textureLoad(t_hdr, px, 0).r)));
    }
    // Lit (0), lighting only (2), wireframe (7), indirect lighting (10), reflections (11)
    // and false colour (13) are HDR radiance and tonemapped; every other view is data.
    if debug_view != 0u && debug_view != 2u && debug_view != 7u && debug_view != 10u && debug_view != 11u && debug_view != VIEW_FALSE_COLOR {
        // Data views wrote display values already.
        return output(clamp(textureLoad(t_hdr, px, 0).rgb, vec3<f32>(0.0), vec3<f32>(1.0)));
    }

    let hdr_texel = textureLoad(t_hdr, px, 0);
    var hdr = hdr_texel.rgb;
    let mode = u32(tonemap.params.y);
    if mode == 3u {
        // Probe capture: raw scene radiance (no exposure, grading or encoding). Alpha is 0
        // where an irradiance bake saw the back of a one-sided surface.
        return vec4<f32>(clamp(hdr, vec3<f32>(0.0), vec3<f32>(65000.0)), clamp(hdr_texel.a, 0.0, 1.0));
    }
    let ca = tonemap.gain.w;
    if ca > 0.0 {
        // Lateral chromatic aberration: red and blue sampled at radially offset positions.
        let offset = (in.uv - vec2<f32>(0.5)) * (ca * 0.02);
        hdr.r = textureSampleLevel(t_hdr, s_linear, in.uv - offset, 0.0).r;
        hdr.b = textureSampleLevel(t_hdr, s_linear, in.uv + offset, 0.0).b;
    }
    var exposure = tonemap.params.x;
    if tonemap.misc.z > 0.5 {
        exposure *= exp2(-exposure_state[0]);
    }
    var c = hdr * exposure;
    if tonemap.params.w > 0.5 {
        // The bloom chain is already exposed (its prefilter applies the same exposure).
        let glow = textureSampleLevel(t_bloom, s_linear, in.uv, 0.0).rgb * tonemap.params.z;
        let dirt = textureSampleLevel(t_dirt, s_linear, in.uv, 0.0).rgb;
        c += glow * (vec3<f32>(1.0) + dirt * tonemap.lut_scale.w);
    }
    c = clamp(c, vec3<f32>(0.0), vec3<f32>(65504.0));
    if debug_view == VIEW_FALSE_COLOR {
        return output(false_color(c));
    }

    // Scene-linear grading: white balance, contrast around middle grey, saturation.
    c = max(mat3x3<f32>(tonemap.wb0.xyz, tonemap.wb1.xyz, tonemap.wb2.xyz) * c, vec3<f32>(0.0));
    let contrast = tonemap.grade.x;
    if contrast != 1.0 {
        let grey = 0.18;
        c = grey * pow(max(c, vec3<f32>(1e-6)) / grey, vec3<f32>(contrast));
    }
    let luma = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    c = max(vec3<f32>(luma) + (c - vec3<f32>(luma)) * tonemap.grade.y, vec3<f32>(0.0));

    let lut_strength = clamp(tonemap.grade.z, 0.0, 1.0);
    let hdr_lut = lut_strength > 0.0 && tonemap.lut_min.w > 0.5;
    let scene = c;
    if mode == 0u {
        c = aces_fitted(c);
    } else if mode == 1u {
        c = agx(c);
    } else if mode == 4u {
        c = hue_preserving(c);
    } else if mode == 5u {
        c = tony_mc_mapface(c);
    } else {
        c = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if hdr_lut {
        // An HDR LUT maps the scene (in ACEScct) to sRGB-encoded display values, replacing
        // the tone mapper (blended with it by the strength).
        let graded = sample_grading_lut(acescct(scene));
        c = tm_srgb_decode(mix(linear_to_srgb(c), graded, lut_strength));
    }

    // Display-linear lift / gamma / gain.
    c = gain_lift(c);
    c = pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), tonemap.inv_gamma.xyz);

    // Display LUT on sRGB-encoded values.
    if lut_strength > 0.0 && !hdr_lut {
        let enc = linear_to_srgb(c);
        c = tm_srgb_decode(mix(enc, sample_grading_lut(enc), lut_strength));
    }

    // Vignette: corners darken by `intensity`, the falloff width is the smoothness.
    let vignette = tonemap.lift.w;
    if vignette > 0.0 {
        let dims = vec2<f32>(textureDimensions(t_hdr));
        let aspect = dims.x / dims.y;
        let p = (in.uv - vec2<f32>(0.5)) * vec2<f32>(aspect, 1.0);
        let corner = length(vec2<f32>(aspect, 1.0) * 0.5);
        let dist = length(p) / corner;
        let smoothness = clamp(tonemap.inv_gamma.w, 0.01, 1.0);
        let f = smoothstep(1.0 - smoothness, 1.0, dist);
        c *= 1.0 - clamp(vignette, 0.0, 1.0) * f;
    }

    // Animated film grain, strongest in the mid-tones.
    let grain = tonemap.misc.x;
    if grain > 0.0 {
        let noise = grain_noise(vec2<f32>(px) + vec2<f32>(tonemap.misc.y * 5.588238, tonemap.misc.y * 3.141592)) - 0.5;
        let l = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
        let response = 1.0 - abs(sqrt(clamp(l, 0.0, 1.0)) * 2.0 - 1.0) * 0.5;
        c = max(c + c * noise * grain * response, vec3<f32>(0.0));
    }
    return output(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)));
}

// Lift raises the blacks towards the lift color, gain scales the whites.
fn gain_lift(c: vec3<f32>) -> vec3<f32> {
    return tonemap.gain.xyz * (c + tonemap.lift.xyz * (vec3<f32>(1.0) - c));
}

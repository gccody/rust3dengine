// Rectangle and disc area lights. Appended to mesh.wgsl.
//
// Both terms integrate the light's polygon (a disc is an octagon of the same area) edge by
// edge (Lambert's formula for the vector form factor), with linearly transformed cosines
// (Heitz, Dupuy, Hill and Neubelt, SIGGRAPH 2016; tables in `ltc.rs`):
//
// * Diffuse light is the polygon's form factor seen from the surface.
// * Specular light is the GGX lobe's integral over the polygon: the polygon is moved into
//   the frame of the normal and the view direction and transformed by the fitted inverse
//   matrix for the roughness and view angle, which turns the lobe into a clamped cosine, so
//   the integral becomes the transformed polygon's form factor; the fit's magnitude and
//   Fresnel terms scale it.
//
// The part of the polygon below the horizon is removed with the fit's sphere table
// ("clipless" variant: the polygon is replaced by the sphere cap with the same vector form
// factor). A light's range is measured from the nearest point of its shape, so long strips
// light their whole length.
//
// Shadowed lights have a perspective tile in the local shadow atlas per emitting face,
// rendered from the light's centre, or for strips one per segment along the strip from the
// segment's centre (`lights.rs`). `area_shadow` filters each with percentage-closer soft
// shadows (Fernando, 2005): a blocker search finds how far the casters between the point
// and the light (segment) are (their median, by bisection over depth comparisons), similar
// triangles give the penumbra that a light of this size casts from there, and a PCF kernel
// of that width, stretched to the light's (segment's) shape, does the filtering; segments
// are weighted by how much light they bring. One depth map per centre cannot see around
// casters as the light's edges do, so wide penumbrae of large lights are approximate (they
// spread around the hard shadow's edge, inwards as well as outwards); on the strips and
// casters of `tests/lighting.rs` they stay within 0.07 of ray-cast visibility.

struct AreaLight {
    // xyz: centre, w: range.
    position_range: vec4<f32>,
    // xyz: half-width vector, w: shape (0 rectangle, 1 disc).
    right: vec4<f32>,
    // xyz: half-height vector, w: 1 when two-sided.
    up: vec4<f32>,
    // rgb: emitted radiance, w: first shadow tile (negative: unshadowed).
    radiance: vec4<f32>,
};

struct AreaLights {
    count: vec4<u32>,
    lights: array<AreaLight, 16>,
};

@group(2) @binding(19) var<uniform> area_lights: AreaLights;

const MAX_AREA: u32 = 16u;
// An octagon with the area of the unit disc has this circumradius: sqrt(pi / (2 sqrt 2)).
const DISC_OCTAGON_RADIUS: f32 = 1.0539;

// Corner `i` of the light's polygon (4 for rectangles, 8 for discs), counter-clockwise
// seen from the emitting side.
fn area_corner(light: AreaLight, i: u32) -> vec3<f32> {
    let c = light.position_range.xyz;
    if light.right.w > 0.5 {
        let a = f32(i) * (PI / 4.0);
        return c + (light.right.xyz * cos(a) + light.up.xyz * sin(a)) * DISC_OCTAGON_RADIUS;
    }
    let sx = select(-1.0, 1.0, i == 1u || i == 2u);
    let sy = select(-1.0, 1.0, i >= 2u);
    return c + light.right.xyz * sx + light.up.xyz * sy;
}

// Integral of the cosine lobe over one polygon edge, as a vector (Lambert): the edge's
// normal `cross(a, b)` times theta / sin(theta). The ratio is Hill's rational fit in
// cos(theta) (from the LTC paper's code, within 0.001 %), which needs no inverse
// trigonometry; it tends to 1 as the edge vanishes, so tiny edges (thin strips, far
// lights) keep their weight, where a clamped acos would have a floor.
fn area_edge(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    let x = dot(a, b);
    let y = abs(x);
    let fit = (5.3683 + (3.1197 + 0.09124 * y) * y) / (3.4175940 + (4.1616724 + y) * y);
    let k = select(PI * inverseSqrt(max(1.0 - x * x, 1e-7)) - fit, fit, x > 0.0);
    return cross(a, b) * k;
}

// Edge length of the LTC tables in the BRDF lookup texture (layers 1 and 2).
const LTC_LUT_SIZE: f32 = 256.0;

// Texture coordinates of the parameters `x` (along the table's rows) and `y` in 0..1:
// texel centres hold the ends of the range.
fn ltc_uv(x: f32, y: f32) -> vec2<f32> {
    return vec2<f32>(x, y) * ((LTC_LUT_SIZE - 1.0) / LTC_LUT_SIZE) + vec2<f32>(0.5 / LTC_LUT_SIZE);
}

// `v` normalized; zero for a zero vector (a corner exactly at the shaded point).
fn area_dir(v: vec3<f32>) -> vec3<f32> {
    return v * inverseSqrt(max(dot(v, v), 1e-24));
}

// Vector form factor of the light's polygon after the linear map `m` (the identity for
// diffuse light), seen from `p`, oriented towards the polygon: its length is the polygon's
// projected solid angle / pi along its own direction. The corners wind counter-clockwise
// seen from the emitting side, so the summed vector points away from the light there and is
// flipped (`front`); a positive determinant (true of every fitted matrix) keeps the winding.
fn area_form_factor(light: AreaLight, p: vec3<f32>, m: mat3x3<f32>, front: bool) -> vec3<f32> {
    let corners = select(4u, 8u, light.right.w > 0.5);
    var sum = vec3<f32>(0.0);
    let first = area_dir(m * (area_corner(light, 0u) - p));
    var prev = first;
    for (var i = 1u; i < corners; i++) {
        let v = area_dir(m * (area_corner(light, i) - p));
        sum += area_edge(prev, v);
        prev = v;
    }
    sum += area_edge(prev, first);
    let f = sum / (2.0 * PI);
    return select(f, -f, front);
}

// Horizon-clipped form factor of a polygon with vector form factor `f` above a surface
// whose normal is `n`: the form factor of the sphere cap with the same vector form factor,
// cut at the horizon (the LTC fit's tabulated `len · scale(cos, len)`).
fn area_clipped(f: vec3<f32>, n: vec3<f32>) -> f32 {
    let len = length(f);
    if len < 1e-7 {
        return 0.0;
    }
    let z = clamp(dot(f, n) / len, -1.0, 1.0);
    let uv = ltc_uv(z * 0.5 + 0.5, clamp(len, 0.0, 1.0));
    return len * textureSampleLevel(t_brdf_lut, s_ibl, uv, 2, 0.0).w;
}

// World to the LTC space of a GGX lobe: the frame of the normal `n` and the view direction
// `v` (tangent towards v, normal along z), then the fitted inverse matrix for perceptual
// roughness `roughness`. Also returns the lobe's magnitude and Fresnel weight (`t2.xy`).
struct LtcFrame {
    m: mat3x3<f32>,
    magnitude_fresnel: vec2<f32>,
};

fn ltc_frame(n: vec3<f32>, v: vec3<f32>, roughness: f32) -> LtcFrame {
    let n_dot_v = clamp(dot(n, v), 0.0, 1.0);
    let uv = ltc_uv(roughness, sqrt(1.0 - n_dot_v));
    let t1 = textureSampleLevel(t_brdf_lut, s_ibl, uv, 1, 0.0);
    let t2 = textureSampleLevel(t_brdf_lut, s_ibl, uv, 2, 0.0);
    // The table's matrix is scaled to fit half floats; its middle entry travels in t2.z.
    let m_inv = mat3x3<f32>(
        vec3<f32>(t1.x, 0.0, t1.y),
        vec3<f32>(0.0, t2.z, 0.0),
        vec3<f32>(t1.z, 0.0, t1.w),
    );
    // Looking straight down the normal the lobe is round: any tangent does.
    var t = v - n * dot(v, n);
    if dot(t, t) < 1e-8 {
        t = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.x) > 0.9);
        t = t - n * dot(t, n);
    }
    let t_1 = normalize(t);
    let t_2 = cross(n, t_1);
    // Rows t_1, t_2, n: world to the right-handed frame (t_1 × t_2 = n).
    let to_frame = transpose(mat3x3<f32>(t_1, t_2, n));
    return LtcFrame(m_inv * to_frame, t2.xy);
}

// `hit` (a point of the light's plane) moved onto the light's shape.
fn area_clamp_to_shape(light: AreaLight, hit: vec3<f32>) -> vec3<f32> {
    let c = light.position_range.xyz;
    let rl = length(light.right.xyz);
    let ul = length(light.up.xyz);
    let rd = light.right.xyz / max(rl, 1e-6);
    let ud = light.up.xyz / max(ul, 1e-6);
    var local = vec2<f32>(dot(hit - c, rd), dot(hit - c, ud));
    if light.right.w > 0.5 {
        let e = local / vec2<f32>(max(rl, 1e-6), max(ul, 1e-6));
        let el = length(e);
        if el > 1.0 {
            local = local / el;
        }
    } else {
        local = clamp(local, vec2<f32>(-rl, -ul), vec2<f32>(rl, ul));
    }
    return c + rd * local.x + ud * local.y;
}

// Smooth range window of an area light: 1 at the light, 0 at its range, measured from the
// nearest point of its shape (a point under the end of a long strip is as lit as one
// under its middle).
fn area_window(light: AreaLight, p: vec3<f32>) -> f32 {
    let range = light.position_range.w;
    let ln = normalize(cross(light.right.xyz, light.up.xyz));
    let on_plane = p - ln * dot(p - light.position_range.xyz, ln);
    let d = length(p - area_clamp_to_shape(light, on_plane));
    let r = d / max(range, 1e-4);
    let w = clamp(1.0 - r * r * r * r, 0.0, 1.0);
    return w * w;
}

// Whether `p` is in front of the light (the side its corners wind counter-clockwise on).
fn area_front(light: AreaLight, p: vec3<f32>) -> bool {
    let ln = cross(light.right.xyz, light.up.xyz);
    return dot(p - light.position_range.xyz, ln) > 0.0;
}

// Widest penumbra of an area light shadow, in atlas texels (the kernel stays inside a
// small tile; larger penumbrae are clamped, so very soft shadows get no softer).
const AREA_MAX_PENUMBRA: f32 = 24.0;

// Blocker search of area light shadows: taps over the search region, and bisection steps
// for the blockers' distance (the penumbra to within 1/32 of the widest; see
// `area_shadow`).
const AREA_SEARCH_TAPS: u32 = 8u;
const AREA_SEARCH_STEPS: u32 = 4u;

// Vector form factor of the rectangle with centre `c` and half vectors `hr`, `hu` (wound as
// the light's corners) seen from `p`, oriented towards it (see `area_form_factor`).
fn area_rect_form_factor(c: vec3<f32>, hr: vec3<f32>, hu: vec3<f32>, p: vec3<f32>, front: bool) -> vec3<f32> {
    let a = area_dir(c - hr - hu - p);
    let b = area_dir(c + hr - hu - p);
    let d = area_dir(c + hr + hu - p);
    let e = area_dir(c - hr + hu - p);
    let f = (area_edge(a, b) + area_edge(b, d) + area_edge(d, e) + area_edge(e, a)) / (2.0 * PI);
    return select(f, -f, front);
}

// Most segments of a strip light (`lights.rs`, AREA_MAX_SEGMENTS).
const AREA_MAX_SEGMENTS: u32 = 4u;

// Visibility (0..1) of area light `light` from `p` (on the side `front` says), with the
// geometric normal `geo_n`: 1 for unshadowed lights and points outside the tiles' views.
//
// A strip light is cut into segments along its length, each with its own tile from its own
// centre (`lights.rs`; the count travels in the light's first tile index as
// `first + 64 · (segments − 1)`). Each segment's visibility is filtered on its own and
// weighted by how much of the light it is from `p` (its form factor along the normal), so
// a caster near one end darkens what that end lights, and the shadow stretches along the
// strip as far as the strip reaches. Segments that bring less than 2 % of the light are
// skipped (taken as visible as the others). Without `soft` (the volumetric fog's light
// shafts) every segment counts the same with one comparison.
fn area_shadow(light: AreaLight, p: vec3<f32>, geo_n: vec3<f32>, front: bool, pixel: vec2<f32>, soft: bool) -> f32 {
    let code = light.radiance.w;
    if code < 0.0 {
        return 1.0;
    }
    let packed = u32(code + 0.5);
    let first = packed % 64u;
    let segments = min(packed / 64u + 1u, AREA_MAX_SEGMENTS);
    // Two-sided lights render their back faces' views after the front ones.
    let base = first + select(segments, 0u, front);
    let r = light.right.xyz;
    let u = light.up.xyz;
    let along_right = dot(r, r) >= dot(u, u);
    let long = select(u, r, along_right) / f32(segments);
    let hr = select(r, long, along_right);
    let hu = select(long, u, along_right);
    var weights = array<f32, AREA_MAX_SEGMENTS>(1.0, 1.0, 1.0, 1.0);
    var total = f32(segments);
    if soft && segments > 1u {
        total = 0.0;
        for (var i = 0u; i < segments; i++) {
            let c = light.position_range.xyz + long * (f32(2u * i + 1u) - f32(segments));
            weights[i] = max(dot(area_rect_form_factor(c, hr, hu, p, front), geo_n), 0.0);
            total += weights[i];
        }
    }
    // Segmented lights filter each segment with half the taps: the segments' patterns
    // average out to as many samples as one view's, at about the same cost.
    let stride = select(1u, 2u, segments > 1u);
    var sum = 0.0;
    var used = 0.0;
    for (var i = 0u; i < segments; i++) {
        if weights[i] <= total * 0.02 {
            continue;
        }
        let c = light.position_range.xyz + long * (f32(2u * i + 1u) - f32(segments));
        let tile = lights.shadow_tiles[min(base + i, 63u)];
        sum += weights[i] * area_shadow_view(light, tile, c, hr, hu, p, geo_n, front, pixel, soft, stride);
        used += weights[i];
    }
    return select(1.0, sum / used, used > 0.0);
}

// Visibility of the part of an area light with centre `centre` and half vectors `hr`, `hu`
// (a segment, or the whole light) through its shadow tile `tile`, whose x and y axes follow
// `hr` and `hu`. The sample pattern is turned by a noise angle of the framebuffer position
// `pixel`: wide kernels of a fixed pattern would show as copies of the hard shadow, a
// turned one as fine noise. Without `soft`, one bilinear comparison. `stride` 2 (segmented
// lights) halves the blocker search's taps, its bisection by a step, and the kernel's taps.
fn area_shadow_view(light: AreaLight, tile: ShadowTile, centre: vec3<f32>, hr: vec3<f32>, hu: vec3<f32>, p: vec3<f32>, geo_n: vec3<f32>, front: bool, pixel: vec2<f32>, soft: bool, stride: u32) -> f32 {
    let ln = normalize(cross(light.right.xyz, light.up.xyz));
    let axis = select(-ln, ln, front);
    let to_frag = p - centre;
    let axis_dist = dot(to_frag, axis);
    if axis_dist <= 1e-4 {
        return 1.0;
    }
    // Biased like the point and spot lights' shadows, towards the view's centre.
    let l = -to_frag * inverseSqrt(max(dot(to_frag, to_frag), 1e-12));
    let texel = tile.params.x * axis_dist;
    let n_dot_l = clamp(dot(geo_n, l), 0.0, 1.0);
    let biased = p
        + geo_n * (tile.params.z * texel * (1.0 + 2.0 * (1.0 - n_dot_l)))
        + l * (tile.params.y * texel);
    let clip = tile.view_proj * vec4<f32>(biased, 1.0);
    if clip.w <= 1e-6 {
        return 1.0;
    }
    let ndc = clip.xyz / clip.w;
    if any(abs(ndc.xy) > vec2<f32>(1.0)) || ndc.z > 1.0 || ndc.z < 0.0 {
        return 1.0;
    }
    let uv = tile.rect.xy + (ndc.xy * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5)) * tile.rect.z;
    let atlas_texel = lights.local_shadow.y;
    let lo = tile.rect.xy + vec2<f32>(atlas_texel * 0.5);
    let hi = tile.rect.xy + vec2<f32>(tile.rect.z - atlas_texel * 0.5);
    if !soft {
        return textureSampleCompareLevel(t_local_shadow, s_shadow, clamp(uv, lo, hi), ndc.z);
    }
    let near = tile.params.w;
    let far = tile.rect.w;
    let z_r = clip.w;
    // A world length `s` across the view at depth `z` covers `s * k / z` of the atlas.
    let k = atlas_texel / max(tile.params.x, 1e-9);
    // The penumbra is the light's shape seen through the blocker's edge: as wide along the
    // tile's x as the light (segment) is wide, as tall along y as it is tall. `size` is the
    // larger, `shape` scales it to each axis.
    let half = vec2<f32>(length(hr), length(hu));
    let size = max(max(half.x, half.y), 1e-6);
    let shape = half / size;
    let min_radius = lights.local_shadow.x * atlas_texel;
    let max_radius = AREA_MAX_PENUMBRA * atlas_texel;

    // Blocker search over the region where casters can hide part of the light: the light
    // seen from the point, met halfway to it. Depth maps cannot be read (`textureLoad` from
    // depth textures does not translate to OpenGL), only compared, so the search bisects
    // for the blockers' median distance: how much of the region is blocked closer to the
    // light than a trial depth. The projection's depth is affine in 1 / distance (`ndc =
    // a - b / z`) and so is the penumbra (similar triangles: radius `size * k * (1 / z_b -
    // 1 / z_r)`), so the bisection runs over the penumbra's width, from the narrowest kernel
    // to the widest.
    let search = clamp(half * (k / z_r), vec2<f32>(min_radius), vec2<f32>(max_radius));
    let angle = 2.0 * PI * fx_noise(pixel);
    let turn = mat2x2<f32>(cos(angle), sin(angle), -sin(angle), cos(angle));
    let search_taps = AREA_SEARCH_TAPS / stride;
    var taps: array<vec2<f32>, AREA_SEARCH_TAPS>;
    var blocked = 0.0;
    for (var i = 0u; i < search_taps; i++) {
        // Every other point of the pattern, or (halved) the first four, one per quadrant.
        taps[i] = clamp(uv + (turn * POISSON[select(i * 2u, i, stride > 1u)]) * search, lo, hi);
        blocked += 1.0 - textureSampleCompareLevel(t_local_shadow, s_shadow, taps[i], ndc.z);
    }
    if blocked <= 0.0 {
        return 1.0;
    }
    // ndc depth per unit of penumbra (0: the narrowest kernel, 1: the widest).
    let depth_per_width = far * near / max(far - near, 1e-6) * (max_radius - min_radius) / max(size * k, 1e-12);
    var narrow = 0.0;
    var wide = 1.0;
    for (var step = stride - 1u; step < AREA_SEARCH_STEPS; step++) {
        let mid = 0.5 * (narrow + wide);
        let t = ndc.z - depth_per_width * mid;
        var nearer = 0.0;
        for (var i = 0u; i < search_taps; i++) {
            nearer += 1.0 - textureSampleCompareLevel(t_local_shadow, s_shadow, taps[i], t);
        }
        if nearer * 2.0 >= blocked {
            narrow = mid;
        } else {
            wide = mid;
        }
    }
    // The penumbra along the larger side, then per axis.
    let widest = mix(min_radius, max_radius, 0.5 * (narrow + wide));
    let radius = clamp(shape * widest, vec2<f32>(min_radius), vec2<f32>(max_radius));
    let kernel = 16u / stride;
    var sum = 0.0;
    for (var i = 0u; i < 5u; i++) {
        sum += textureSampleCompareLevel(t_local_shadow, s_shadow, clamp(uv + (turn * POISSON[i]) * radius, lo, hi), ndc.z);
    }
    if shadow_early_out(sum, kernel) {
        return sum * 0.2;
    }
    for (var i = 5u; i < kernel; i++) {
        sum += textureSampleCompareLevel(t_local_shadow, s_shadow, clamp(uv + (turn * POISSON[i]) * radius, lo, hi), ndc.z);
    }
    return sum / f32(kernel);
}

// Reflected radiance of all area lights at a surface point (PBR materials) with shading
// normal `n` and geometric normal `geo_n`, drawn at framebuffer position `pixel`. `count`
// is incremented for every light reaching the point (light complexity view).
fn area_lighting(p: vec3<f32>, n: vec3<f32>, geo_n: vec3<f32>, pixel: vec2<f32>, v: vec3<f32>, diffuse_color: vec3<f32>, f0: vec3<f32>, a: f32, ly: Layers, toon: vec4<f32>, highlight: vec3<f32>, count: ptr<function, f32>) -> vec3<f32> {
    var out = vec3<f32>(0.0);
    let lights = min(area_lights.count.x, MAX_AREA);
    if lights == 0u {
        return out;
    }
    // The lobe's frame depends only on the surface: one lookup for all lights.
    let ltc = ltc_frame(n, v, sqrt(a));
    let identity = mat3x3<f32>(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 0.0, 1.0));
    let n_dot_v = clamp(dot(n, v), 0.0, 1.0);
    let k_f = f_schlick(n_dot_v, f0) * ly.spec_weight;
    let spec_color = (f0 * ltc.magnitude_fresnel.x + (vec3<f32>(1.0) - f0) * ltc.magnitude_fresnel.y) * ly.spec_weight;
    // Layers: the sheen as a soft lobe lit like the diffuse term, the clearcoat as a second
    // LTC lobe at its own roughness (a second frame lookup only for coated materials).
    let has_sheen = any(ly.sheen > vec3<f32>(0.0));
    let base_scale = select(1.0, sheen_scaling(ly.sheen), has_sheen);
    var coat = ltc;
    var fc = 0.0;
    var coat_color = 0.0;
    if ly.clearcoat > 0.0 {
        coat = ltc_frame(n, v, sqrt(ly.coat_a));
        fc = f_coat(n_dot_v, ly.clearcoat);
        coat_color = (0.04 * coat.magnitude_fresnel.x + 0.96 * coat.magnitude_fresnel.y) * ly.clearcoat;
    }
    for (var i = 0u; i < lights; i++) {
        let light = area_lights.lights[i];
        let window = area_window(light, p);
        let front = area_front(light, p);
        // One-sided lights emit in front only.
        if window <= 0.0 || !(front || light.up.w > 0.5) {
            continue;
        }
        *count += 1.0;
        let shadow = area_shadow(light, p, geo_n, front, pixel, true);
        if shadow <= 0.0 {
            continue;
        }
        let f = area_form_factor(light, p, identity, front);
        let radiance = light.radiance.rgb * (window * shadow);
        if toon.x > 0.5 {
            // Toon materials: the light as a directional source of the same strength.
            let l = normalize(f + vec3<f32>(0.0, 1e-7, 0.0));
            out += toon_light(n, v, l, diffuse_color, highlight, a, 1.0, toon) * radiance * (PI * length(f));
            continue;
        }
        // Diffuse: (albedo / pi) * L * (pi * form factor).
        let diffuse_ff = area_clipped(f, n);
        var lit = (vec3<f32>(1.0) - k_f) * diffuse_color * radiance * diffuse_ff;
        // Specular: the form factor of the polygon in the lobe's cosine space, whose
        // normal is z.
        let f_spec = area_form_factor(light, p, ltc.m, front);
        lit += spec_color * radiance * area_clipped(f_spec, vec3<f32>(0.0, 0.0, 1.0));
        if has_sheen {
            lit = lit * base_scale + ly.sheen * (SHEEN_ALBEDO * diffuse_ff) * radiance;
        }
        if ly.clearcoat > 0.0 {
            let f_coat_ff = area_form_factor(light, p, coat.m, front);
            lit = lit * (1.0 - fc) + coat_color * radiance * area_clipped(f_coat_ff, vec3<f32>(0.0, 0.0, 1.0));
        }
        out += lit;
    }
    return out;
}

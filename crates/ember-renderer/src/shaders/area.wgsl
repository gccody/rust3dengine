// Rectangle and disc area lights. Appended to mesh.wgsl.
//
// Diffuse light is the exact form factor of the light's polygon (a disc is an octagon of
// the same area), integrated edge by edge (Lambert's formula) with the part below the
// surface's horizon removed by the sphere approximation of the clipped form factor.
// Specular light uses the representative point: the point of the shape closest to the
// reflection ray is lit like a point light, and the highlight is renormalized by the
// ratio of the GGX lobe to the lobe widened by the light's size (Karis 2013), so it keeps
// its energy. Both need no lookup tables. A light's range is measured from the nearest
// point of its shape, so long strips light their whole length.

struct AreaLight {
    // xyz: centre, w: range.
    position_range: vec4<f32>,
    // xyz: half-width vector, w: shape (0 rectangle, 1 disc).
    right: vec4<f32>,
    // xyz: half-height vector, w: 1 when two-sided.
    up: vec4<f32>,
    // rgb: emitted radiance.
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

// Integral of the cosine lobe over one polygon edge, as a vector (Lambert). The angle
// comes from atan2 of the same cross product whose length divides it, so tiny edges (thin
// strips, far lights) keep the ratio theta / len -> 1 instead of a clamped acos's floor.
fn area_edge(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    let c = cross(a, b);
    let len = length(c);
    let theta = atan2(len, dot(a, b));
    // theta / len tends to 1 as the edge vanishes.
    let k = select(theta / len, 1.0, len < 1e-12);
    return c * k;
}

// Vector form factor of the polygon seen from `p`, oriented towards the light: its length
// is the light's projected solid angle / pi along its own direction.
fn area_form_factor(light: AreaLight, p: vec3<f32>) -> vec3<f32> {
    let corners = select(4u, 8u, light.right.w > 0.5);
    var sum = vec3<f32>(0.0);
    var first = normalize(area_corner(light, 0u) - p);
    var prev = first;
    for (var i = 1u; i < corners; i++) {
        let v = normalize(area_corner(light, i) - p);
        sum += area_edge(prev, v);
        prev = v;
    }
    sum += area_edge(prev, first);
    let f = sum / (2.0 * PI);
    // The winding's sign depends on the side the point is on: point it at the light.
    return select(-f, f, dot(f, light.position_range.xyz - p) >= 0.0);
}

// Horizon-clipped form factor for a surface with normal n (sphere approximation).
fn area_clipped(f: vec3<f32>, n: vec3<f32>) -> f32 {
    let len = length(f);
    if len < 1e-7 {
        return 0.0;
    }
    return max((len * len + dot(f, n)) / (len + 1.0), 0.0);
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

// Closest point of the light's shape to the ray from `p` along `r`.
fn area_representative(light: AreaLight, p: vec3<f32>, r: vec3<f32>) -> vec3<f32> {
    let c = light.position_range.xyz;
    let ln = normalize(cross(light.right.xyz, light.up.xyz));
    let denom = dot(r, ln);
    var hit = c;
    let t = dot(c - p, ln) / select(denom, 1e-6, abs(denom) < 1e-6);
    if t > 0.0 {
        hit = p + r * t;
    } else {
        // The ray leaves the light's plane: aim at the point the ray passes closest to the
        // centre, projected onto the plane.
        hit = p + r * max(dot(c - p, r), 0.0);
    }
    return area_clamp_to_shape(light, hit);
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

// Whether `p` is on an emitting side of the light.
fn area_faces(light: AreaLight, p: vec3<f32>) -> bool {
    let ln = cross(light.right.xyz, light.up.xyz);
    return light.up.w > 0.5 || dot(p - light.position_range.xyz, ln) > 0.0;
}

// Reflected radiance of all area lights at a surface point (PBR materials). `count` is
// incremented for every light reaching the point (light complexity view).
fn area_lighting(p: vec3<f32>, n: vec3<f32>, v: vec3<f32>, diffuse_color: vec3<f32>, f0: vec3<f32>, a: f32, toon: vec4<f32>, highlight: vec3<f32>, count: ptr<function, f32>) -> vec3<f32> {
    var out = vec3<f32>(0.0);
    let lights = min(area_lights.count.x, MAX_AREA);
    let n_dot_v = max(abs(dot(n, v)), 1e-4);
    for (var i = 0u; i < lights; i++) {
        let light = area_lights.lights[i];
        let window = area_window(light, p);
        if window <= 0.0 || !area_faces(light, p) {
            continue;
        }
        *count += 1.0;
        let f = area_form_factor(light, p);
        let ff = area_clipped(f, n);
        let radiance = light.radiance.rgb * window;
        if toon.x > 0.5 {
            // Toon materials: the light as a directional source of the same strength.
            let l = normalize(f + vec3<f32>(0.0, 1e-7, 0.0));
            out += toon_light(n, v, l, diffuse_color, highlight, a, 1.0, toon) * radiance * (PI * length(f));
            continue;
        }
        // Diffuse: (albedo / pi) * L * (pi * form factor).
        let k_f = f_schlick(clamp(dot(n, v), 0.0, 1.0), f0);
        out += (vec3<f32>(1.0) - k_f) * diffuse_color * radiance * ff;
        // Specular: GGX towards the representative point.
        let r = reflect(-v, n);
        let rp = area_representative(light, p, r);
        let to_l = rp - p;
        let dist = length(to_l);
        if dist < 1e-5 {
            continue;
        }
        let l = to_l / dist;
        let n_dot_l = dot(n, l);
        if n_dot_l <= 0.0 {
            continue;
        }
        let size = max(length(light.right.xyz), length(light.up.xyz));
        let a_wide = clamp(a + size / (2.0 * dist), a, 1.0);
        let norm = (a / a_wide) * (a / a_wide);
        let h = normalize(v + l);
        // The lobe at the representative point is the material's own; `norm` accounts
        // for the light's size (widening the lobe as well would count it twice).
        let d = d_ggx(clamp(dot(n, h), 0.0, 1.0), a);
        let vis = v_smith_ggx_correlated(n_dot_v, n_dot_l, a);
        let fr = f_schlick(clamp(dot(v, h), 0.0, 1.0), f0);
        // Solid angle of the light seen from the point (pi * |form factor vector|).
        let solid = PI * length(f);
        out += d * vis * fr * n_dot_l * norm * radiance * solid;
    }
    return out;
}

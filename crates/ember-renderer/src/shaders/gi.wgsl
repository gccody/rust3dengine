// Baked irradiance volumes (indirect diffuse light). Appended to mesh.wgsl: grids of L1
// spherical-harmonics probes, interpolated per pixel and weighted against probes behind the
// surface or inside geometry, replace the sky's diffuse light inside their boxes.

struct GiVolume {
    // World to the unit box [-1, 1]^3, and back.
    world_to_box: mat4x4<f32>,
    box_to_world: mat4x4<f32>,
    // x, y, z: probe counts, w: index of the first probe in `gi_probes` (4 vec4 each).
    counts_offset: vec4<u32>,
    // x: intensity, y: blend distance (world), z: normal bias (world).
    params: vec4<f32>,
    // xyz: world half extents.
    extents: vec4<f32>,
};

struct Gi {
    // x: volume count, y: 1 while baking (back faces of one-sided surfaces are flagged).
    count: vec4<u32>,
    volumes: array<GiVolume, 4>,
};

@group(2) @binding(13) var<uniform> gi: Gi;
// Per probe: [c0.rgb, validity], [cx.rgb, 0], [cy.rgb, 0], [cz.rgb, 0].
@group(2) @binding(14) var<storage, read> gi_probes: array<vec4<f32>>;

// Diffuse light (outgoing radiance of a white Lambertian surface) of probe `index` for the
// unit normal `n`, and the probe's validity in w.
fn gi_probe(index: u32, n: vec3<f32>) -> vec4<f32> {
    let base = index * 4u;
    let c0 = gi_probes[base];
    let irr = c0.rgb + gi_probes[base + 1u].rgb * n.x + gi_probes[base + 2u].rgb * n.y
        + gi_probes[base + 3u].rgb * n.z;
    return vec4<f32>(max(irr, vec3<f32>(0.0)), c0.w);
}

// Weight of a volume at a world point: 1 inside its box, fading to 0 over the blend
// distance outside it. Fading outside (like post-process volumes) keeps the box's faces at
// full weight, so the walls of a room the box is fitted to never get the sky's light back.
fn gi_box_weight(v: GiVolume, local: vec3<f32>) -> f32 {
    let a = abs(local);
    if all(a <= vec3<f32>(1.0)) {
        return 1.0;
    }
    if v.params.y <= 1e-5 {
        return 0.0;
    }
    let outside = max(a - vec3<f32>(1.0), vec3<f32>(0.0)) * v.extents.xyz;
    return clamp(1.0 - length(outside) / v.params.y, 0.0, 1.0);
}

// Interpolated light of one volume at `world_pos` with normal `n`: trilinear over the
// eight surrounding probes, each also weighted by how much it faces the surface (probes
// behind a wall see the other side) and by its validity (probes inside geometry).
fn gi_volume_light(v: GiVolume, world_pos: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let counts = vec3<f32>(v.counts_offset.xyz);
    let biased = world_pos + n * v.params.z;
    let local = (v.world_to_box * vec4<f32>(biased, 1.0)).xyz;
    let g = clamp((local * 0.5 + vec3<f32>(0.5)) * counts - vec3<f32>(0.5), vec3<f32>(0.0), counts - vec3<f32>(1.0));
    let base = min(floor(g), max(counts - vec3<f32>(2.0), vec3<f32>(0.0)));
    let f = g - base;
    let nx = v.counts_offset.x;
    let ny = v.counts_offset.y;
    var sum = vec3<f32>(0.0);
    var weights = 0.0;
    var plain = vec3<f32>(0.0);
    for (var corner = 0u; corner < 8u; corner++) {
        let o = vec3<f32>(f32(corner & 1u), f32((corner >> 1u) & 1u), f32((corner >> 2u) & 1u));
        let idx = min(base + o, counts - vec3<f32>(1.0));
        let tri3 = (vec3<f32>(1.0) - f) * (vec3<f32>(1.0) - o) + f * o;
        let tri = tri3.x * tri3.y * tri3.z;
        let i = vec3<u32>(idx);
        let probe_local = (vec3<f32>(idx) * 2.0 + vec3<f32>(1.0)) / counts - vec3<f32>(1.0);
        let probe_world = (v.box_to_world * vec4<f32>(probe_local, 1.0)).xyz;
        let to_probe = probe_world - world_pos;
        let len = length(to_probe);
        var facing = 1.0;
        if len > 1e-4 {
            let c = (dot(to_probe / len, n) + 1.0) * 0.5;
            facing = c * c + 0.05;
        }
        let p = gi_probe(v.counts_offset.w + i.x + nx * (i.y + ny * i.z), n);
        let w = tri * facing * p.w;
        sum += p.rgb * w;
        weights += w;
        plain += p.rgb * tri;
    }
    if weights > 1e-5 {
        return sum / weights;
    }
    // Every neighbour is invalid or behind the surface: plain trilinear.
    return plain;
}

// Indirect diffuse light of the frame's volumes at a point: rgb light, w the total weight
// (0 outside every volume). Volumes are layered like reflection probes (slot order).
fn gi_irradiance(world_pos: vec3<f32>, n: vec3<f32>) -> vec4<f32> {
    var remaining = 1.0;
    var light = vec3<f32>(0.0);
    let count = min(gi.count.x, 4u);
    for (var i = 0u; i < count; i++) {
        let v = gi.volumes[i];
        // Biased along the normal like the lookup, so surfaces on the box's faces (the
        // walls of a room the box fits) count as inside.
        let local = (v.world_to_box * vec4<f32>(world_pos + n * v.params.z, 1.0)).xyz;
        let w = gi_box_weight(v, local) * remaining;
        if w > 0.0 {
            light += w * v.params.x * gi_volume_light(v, world_pos, n);
            remaining -= w;
        }
    }
    return vec4<f32>(light, 1.0 - remaining);
}

// ---------------------------------------------------------------------------------------------
// Surface captures of dynamic volumes (`renderer/gi_surface.rs`): each probe's six faces are
// captured once as the materials they show (`fs_surface`), three words a texel, and relit from
// that as often as the lights change (`gi_reshade.wgsl`).
//
//   0: distance from the probe as a half float (bits 0..15; its sign bit flags the back of a
//      one-sided surface, like the bake's alpha 0: inside geometry; 0 where the sky shows),
//      world shading normal, octahedral, two unorm8 (bits 16..31)
//   1: base colour (sRGB-encoded unorm8 x 3) and perceptual roughness (unorm8)
//   2: emissive light (6-bit mantissas and a shared 5-bit exponent, bits 0..22), metallic
//      (4 bits from 23), occlusion (5 bits from 27)
//
// The coarse channels are rounded with a per-texel dither, so the error averages out over
// the thousands of texels a probe's harmonics sum (see `docs/renderer.md`, *Dynamic volumes*).

const GI_SURFACE_WORDS: u32 = 3u;
// The sign bit of word 0's half float.
const GI_SURFACE_BACK: u32 = 0x8000u;
// Largest half float below infinity: farther surfaces are stored at this distance.
const GI_SURFACE_MAX_DISTANCE: f32 = 65504.0;

// Packs a captured texel (`dither` in [0, 1) decorrelates the rounding of neighbours).
// Half-float bits of a positive value, rounded to nearest, clamped to the normal range
// (never 0, which reads as sky). By hand, like `seed_half_bits`: `pack2x16float` needs a
// shader capability not every device has.
fn gi_half_bits(v: f32) -> u32 {
    let b = bitcast<u32>(clamp(v, 6.1035156e-5, GI_SURFACE_MAX_DISTANCE)) + 0x1000u;
    let e = max(i32(b >> 23u) - 112, 1);
    return (u32(e) << 10u) | ((b >> 13u) & 0x3ffu);
}

// The value of half-float bits `h` (sign and infinities aside: callers check them).
fn gi_half_value(h: u32) -> f32 {
    let e = (h >> 10u) & 31u;
    let m = h & 0x3ffu;
    if e == 0u {
        return f32(m) * exp2(-24.0);
    }
    return bitcast<f32>(((e + 112u) << 23u) | (m << 13u));
}

// `pack4x8unorm` by hand, rounded as WGSL specifies (`floor(0.5 + 255 * clamp(v, 0, 1))`).
// The builtins `pack4x8unorm`, `pack4x8snorm` and `pack2x16unorm` are miscompiled by
// Apple's Metal compiler (M1, macOS 27.2) when their result lands in a `vec4<u32>` next to
// other components, as in the surface capture's `vec4<u32>(w0, w1, w2, 0)`: the texel came
// out with zero words and the constants shuffled, so relit surfaces were black. Naga's
// MSL (`metal::pack_float_to_unorm4x8`) is correct; integer arithmetic is not affected.
fn gi_pack_unorm4x8(v: vec4<f32>) -> u32 {
    let q = vec4<u32>(floor(clamp(v, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0 + 0.5));
    return q.x | (q.y << 8u) | (q.z << 16u) | (q.w << 24u);
}

fn gi_pack_surface(distance: f32, back: bool, n: vec3<f32>, base_color: vec3<f32>, roughness: f32, metallic: f32, occlusion: f32, emissive: vec3<f32>, dither: f32) -> vec3<u32> {
    let half = gi_half_bits(distance);
    let oct = gi_pack_unorm4x8(vec4<f32>(gi_oct_encode(n) * 0.5 + 0.5, 0.0, 0.0));
    let w0 = half | select(0u, GI_SURFACE_BACK, back) | (oct << 16u);
    let w1 = gi_pack_unorm4x8(vec4<f32>(srgb_encode(clamp(base_color, vec3<f32>(0.0), vec3<f32>(1.0))), roughness));
    let m = u32(clamp(floor(clamp(metallic, 0.0, 1.0) * 15.0 + dither), 0.0, 15.0));
    let o = u32(clamp(floor(clamp(occlusion, 0.0, 1.0) * 31.0 + dither), 0.0, 31.0));
    let w2 = gi_pack_rgb6e5(emissive, dither) | (m << 23u) | (o << 27u);
    return vec3<u32>(w0, w1, w2);
}

// The distance word of a texel: x = distance (0 for the sky), y = 1 on the back of a
// one-sided surface. Distances that are not finite read as sky.
fn gi_surface_distance(w0: u32) -> vec2<f32> {
    let half = w0 & 0x7fffu;
    if half == 0u || (half & 0x7c00u) == 0x7c00u {
        return vec2<f32>(0.0);
    }
    return vec2<f32>(gi_half_value(half), select(0.0, 1.0, (w0 & GI_SURFACE_BACK) != 0u));
}

fn gi_surface_normal(w0: u32) -> vec3<f32> {
    return gi_oct_decode(unpack4x8unorm(w0 >> 16u).xy * 2.0 - 1.0);
}

// Shared-exponent packing of a non-negative colour with 6-bit mantissas and a 5-bit
// exponent (23 bits: up to 64512, down to about 5e-7), rounded with `dither`.
fn gi_pack_rgb6e5(c: vec3<f32>, dither: f32) -> u32 {
    let m = clamp(c, vec3<f32>(0.0), vec3<f32>(64512.0));
    let top = max(m.x, max(m.y, m.z));
    if !(top > 4.8e-7) {
        return 0u;
    }
    var e = clamp(i32(floor(log2(top))) + 16, 0, 31);
    var scale = exp2(f32(e - 21));
    if top / scale >= 63.0 && e < 31 {
        e += 1;
        scale *= 2.0;
    }
    let q = min(vec3<u32>(floor(m / scale + vec3<f32>(dither))), vec3<u32>(63u));
    return q.x | (q.y << 6u) | (q.z << 12u) | (u32(e) << 18u);
}

fn gi_unpack_rgb6e5(v: u32) -> vec3<f32> {
    let scale = exp2(f32((v >> 18u) & 31u) - 21.0);
    return vec3<f32>(f32(v & 63u), f32((v >> 6u) & 63u), f32((v >> 12u) & 63u)) * scale;
}

// Octahedral encoding of a unit vector into [-1, 1]^2 and back (`oct_wrap`: normal_pack.wgsl).
fn gi_oct_encode(n: vec3<f32>) -> vec2<f32> {
    let m = n / max(abs(n.x) + abs(n.y) + abs(n.z), 1e-6);
    if m.z < 0.0 {
        return oct_wrap(m.xy);
    }
    return m.xy;
}

fn gi_oct_decode(e: vec2<f32>) -> vec3<f32> {
    var n = vec3<f32>(e, 1.0 - abs(e.x) - abs(e.y));
    if n.z < 0.0 {
        n = vec3<f32>(oct_wrap(e), n.z);
    }
    return normalize(n);
}

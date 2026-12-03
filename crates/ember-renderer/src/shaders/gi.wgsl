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

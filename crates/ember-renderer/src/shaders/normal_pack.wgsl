// Packing of the prepass normal target (`NORMAL_FORMAT`, Rgb10a2Unorm). The view-space
// normal is stored octahedrally in red and green (ten bits each, well under a degree of
// error, plenty for SSAO and decals), which frees blue for the surface's decal layers (the
// low eight of its ten bits). Alpha is 1 wherever a surface was drawn.

// Octahedral encoding of a unit vector into [-1, 1]^2.
fn oct_wrap(v: vec2<f32>) -> vec2<f32> {
    let s = select(vec2<f32>(-1.0), vec2<f32>(1.0), v >= vec2<f32>(0.0));
    return (vec2<f32>(1.0) - abs(v.yx)) * s;
}

// The texel the prepass writes for view-space normal `n` and decal layers `layers`.
fn pack_prepass_normal(n: vec3<f32>, layers: u32) -> vec4<f32> {
    let m = n / max(abs(n.x) + abs(n.y) + abs(n.z), 1e-6);
    var e = m.xy;
    if m.z < 0.0 {
        e = oct_wrap(m.xy);
    }
    return vec4<f32>(e * 0.5 + vec2<f32>(0.5), f32(layers & 0xffu) / 1023.0, 1.0);
}

// The unit view-space normal of a prepass texel.
fn unpack_prepass_normal(t: vec4<f32>) -> vec3<f32> {
    let e = t.xy * 2.0 - vec2<f32>(1.0);
    var n = vec3<f32>(e, 1.0 - abs(e.x) - abs(e.y));
    if n.z < 0.0 {
        n = vec3<f32>(oct_wrap(e), n.z);
    }
    return normalize(n);
}

// The decal layer bits of a prepass texel (0 where nothing was drawn).
fn unpack_prepass_layers(t: vec4<f32>) -> u32 {
    return u32(round(t.z * 1023.0));
}

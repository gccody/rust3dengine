// @description Triplanar mapping: projects all of the material's textures (base colour, normal, metallic-roughness, occlusion, emissive) along the three world axes, so rocks, cliffs, terrain and scaled blocks need no UVs and textures never stretch.
// @param scale: float = 0.5 [0.01, 4] Texture scale (repeats per metre)
// @param sharpness: float = 4.0 [1, 16] Projection blend sharpness
// @param normal_strength: float = 1.0 [0, 1] Normal map strength

// The three projections of one material texture, blended by `w`. Textures stand upright on
// walls: image up is world +Y on the sides, and world +Z seen from above.
fn tri_sample(slot: u32, p: vec3<f32>, w: vec3<f32>) -> vec4<f32> {
    return sample_material(slot, vec2<f32>(p.z, -p.y)) * w.x
        + sample_material(slot, vec2<f32>(p.x, -p.z)) * w.y
        + sample_material(slot, vec2<f32>(p.x, -p.y)) * w.z;
}

fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let p = input.position * input.params.scale;
    let n = input.normal;
    let w = triplanar_weights(n, input.params.sharpness);

    let albedo = tri_sample(SLOT_BASE_COLOR, p, w);
    out.base_color = input.tint.rgb * input.color.rgb * albedo.rgb;
    // Metallic (B) and roughness (G), occlusion (R) and emission, times the material's
    // factors exactly as the UV-mapped path applies them.
    let mr = tri_sample(SLOT_METALLIC_ROUGHNESS, p, w);
    out.metallic = input.factors.x * mr.b;
    out.roughness = input.factors.y * mr.g;
    out.occlusion = 1.0 + input.factors.w * (tri_sample(SLOT_OCCLUSION, p, w).r - 1.0);
    out.emissive = input.emissive_factor * tri_sample(SLOT_EMISSIVE, p, w).rgb;

    // Whiteout-blended triplanar normal mapping: each projection's tangent-space normal
    // (OpenGL convention: green is image up) is reoriented onto its axis, then blended like
    // the colours.
    let k = vec3<f32>(input.factors.z, input.factors.z, 1.0);
    let tx = unpack_normal_map(sample_material(SLOT_NORMAL, vec2<f32>(p.z, -p.y))) * k;
    let ty = unpack_normal_map(sample_material(SLOT_NORMAL, vec2<f32>(p.x, -p.z))) * k;
    let tz = unpack_normal_map(sample_material(SLOT_NORMAL, vec2<f32>(p.x, -p.y))) * k;
    let nx = vec3<f32>(tx.xy + n.zy, abs(tx.z) * n.x);
    let ny = vec3<f32>(ty.xy + n.xz, abs(ty.z) * n.y);
    let nz = vec3<f32>(tz.xy + n.xy, abs(tz.z) * n.z);
    let mapped = normalize(nx.zyx * w.x + ny.xzy * w.y + nz.xyz * w.z);
    out.normal = normalize(mix(n, mapped, clamp(input.params.normal_strength, 0.0, 1.0)));
    return out;
}

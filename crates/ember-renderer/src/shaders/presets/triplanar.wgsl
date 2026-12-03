// @description Triplanar mapping: projects the material's base colour and normal textures along the three world axes, so rocks, cliffs and terrain need no UVs and textures never stretch.
// @param scale: float = 0.5 [0.01, 4] Texture scale (repeats per metre)
// @param sharpness: float = 4.0 [1, 16] Projection blend sharpness
// @param normal_strength: float = 1.0 [0, 1] Normal map strength

fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let p = input.position * input.params.scale;
    let n = input.normal;
    let w = triplanar_weights(n, input.params.sharpness);

    let albedo = sample_material(SLOT_BASE_COLOR, p.zy) * w.x
        + sample_material(SLOT_BASE_COLOR, p.xz) * w.y
        + sample_material(SLOT_BASE_COLOR, p.xy) * w.z;
    out.base_color = input.tint.rgb * input.color.rgb * albedo.rgb;

    // Whiteout-blended triplanar normal mapping: each projection's tangent-space normal is
    // reoriented onto its axis, then blended like the colours.
    let tx = sample_material(SLOT_NORMAL, p.zy).xyz * 2.0 - vec3<f32>(1.0);
    let ty = sample_material(SLOT_NORMAL, p.xz).xyz * 2.0 - vec3<f32>(1.0);
    let tz = sample_material(SLOT_NORMAL, p.xy).xyz * 2.0 - vec3<f32>(1.0);
    let nx = vec3<f32>(tx.xy + n.zy, abs(tx.z) * n.x);
    let ny = vec3<f32>(ty.xy + n.xz, abs(ty.z) * n.y);
    let nz = vec3<f32>(tz.xy + n.xy, abs(tz.z) * n.z);
    let mapped = normalize(nx.zyx * w.x + ny.xzy * w.y + nz.xyz * w.z);
    out.normal = normalize(mix(n, mapped, clamp(input.params.normal_strength, 0.0, 1.0)));
    return out;
}

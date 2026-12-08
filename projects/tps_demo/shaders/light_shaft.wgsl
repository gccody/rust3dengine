// @description Light shafts of the TPS demo (Godot: level/geometry/models/light_shafts.tres). Unlit; the texture's red channel shapes the beam and it fades where the shaft is seen edge-on.
// @param color: color4 = 1.0, 1.0, 1.0, 0.223529 Colour and opacity
// @param curve: float = 5.87 [0.1, 16] Texture contrast (exponent)
// @param dp_curve: float = 0.56 [0.01, 8] Edge fade exponent

fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let p = input.params;
    // Godot: pow(max(0, dot(NORMAL, vec3(0, 0, 0.1))), dp_curve) with a
    // view-space normal, i.e. the cosine to the camera scaled by 0.1.
    let facing = max(dot(input.normal, input.view_dir), 0.0) * 0.1;
    out.base_color = vec3<f32>(0.0);
    out.emissive = p.color.rgb;
    out.alpha = pow(input.base_texture.r, p.curve) * p.color.a * pow(facing, p.dp_curve);
    out.metallic = 0.0;
    out.roughness = 1.0;
    return out;
}

fn light(input: LightInput, s: Surface) -> vec3<f32> {
    return vec3<f32>(0.0);
}

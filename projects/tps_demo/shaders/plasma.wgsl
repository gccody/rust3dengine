// @description The reactor's plasma ball (Godot: the ShaderMaterial of level/geometry/scenes/core.tscn's Plasma). Unlit: an animated noise texture, a rim and a hot core; scripts/billboard.spk keeps the quad facing the camera.
// @param rim_color: color = 1.0, 0.429, 0.0 Rim colour
// @param inner_color: color = 0.231, 0.0015, 0.0395 Inner colour
// @param core_color: color = 1.0, 0.0, 0.0 Core colour
// @param rim_pow: float = 1.167 [0.1, 8] Rim exponent
// @param core_radius: float = 0.294 [0.01, 1] Core radius (UV units)
// @param time_scale_1: float = 0.288 [-4, 4] Scroll speed
// @param time_scale_2: float = -0.31 [-4, 4] Wobble speed

fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let p = input.params;
    let wobble = noise3(vec3<f32>((input.uv.x + input.time * p.time_scale_2) * 8.0, 0.0, 0.0)) * 0.2;
    let uv = input.uv + vec2<f32>(wobble + input.time * p.time_scale_1, 0.0);
    let col2 = sample_material(SLOT_BASE_COLOR, uv).r;
    let fresnel = pow(1.0 - abs(dot(input.view_dir, input.normal)), p.rim_pow);
    let fac = max(min(1.0, col2), fresnel);
    let d = input.uv - vec2<f32>(0.5);
    let angle = atan2(d.y, d.x);
    let edge = noise3(vec3<f32>(angle * 3.14 + input.time, input.time, 0.0)) * 0.05;
    var dist = length(d) / (p.core_radius + edge);
    dist = clamp(1.0 - pow(1.0 - dist, 3.0), 0.0, 1.0);
    let base = mix(p.inner_color, p.core_color, 1.0 - dist);
    out.base_color = vec3<f32>(0.0);
    out.emissive = mix(base, p.rim_color, fac);
    out.metallic = 0.0;
    out.roughness = 1.0;
    return out;
}

fn light(input: LightInput, s: Surface) -> vec3<f32> {
    return vec3<f32>(0.0);
}

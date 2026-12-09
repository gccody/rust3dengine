// Placeholder bodies of `custom_bind.wgsl` for validating a user shader in isolation:
// same signatures, no engine bindings. Bodies keep the uniformity requirements of the real
// functions (derivatives in `sample_material`), so misuse is reported on the user's line.

fn sample_material(slot: u32, uv: vec2<f32>) -> vec4<f32> {
    let dx = dpdx(uv);
    let dy = dpdy(uv);
    return sample_material_grad(slot, uv, dx, dy);
}

fn sample_material_grad(slot: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(f32(slot), uv.x + dx.x + dy.x, uv.y + dx.y + dy.y, 1.0) * 0.0;
}

fn sample_material_level(slot: u32, uv: vec2<f32>, level: f32) -> vec4<f32> {
    return vec4<f32>(f32(slot), uv, level) * 0.0;
}

fn sample_triplanar(slot: u32, position: vec3<f32>, normal: vec3<f32>, scale: f32, sharpness: f32) -> vec4<f32> {
    let w = triplanar_weights(normal, sharpness);
    return sample_material(slot, position.xy * scale) * (w.x + w.y + w.z);
}

fn pbr_light(light: LightInput, s: Surface) -> vec3<f32> {
    return light.color * light.shadow * s.base_color * 0.0;
}

// The engine's `unpack_normal_map` lives in `common.wgsl`, which the sandbox does not
// include: the same function, so user code validates against it.
fn unpack_normal_map(texel: vec4<f32>) -> vec3<f32> {
    let xy = texel.xy * 2.0 - vec2<f32>(1.0);
    return vec3<f32>(xy, sqrt(max(1.0 - dot(xy, xy), 0.0)));
}

fn tangent_to_world(input: SurfaceInput, tangent_normal: vec3<f32>) -> vec3<f32> {
    return normalize(input.normal + tangent_normal * 0.0);
}

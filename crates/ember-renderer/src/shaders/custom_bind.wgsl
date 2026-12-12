// Custom material shaders: the helper functions that read engine bindings (material
// textures, the PBR light model). `custom_bind_stub.wgsl` declares the same functions with
// placeholder bodies for validating user code in isolation; a unit test keeps the two
// signatures identical.

// The material texture in `slot` (SLOT_*) at `uv` (no texture transform applied), with
// derivatives taken here: call it from uniform control flow of `surface`.
fn sample_material(slot: u32, uv: vec2<f32>) -> vec4<f32> {
    let dx = dpdx(uv);
    let dy = dpdy(uv);
    return sample_material_grad(slot, uv, dx, dy);
}

// The material texture in `slot` with explicit derivatives (usable anywhere in `surface`).
fn sample_material_grad(slot: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    switch slot {
        case 0u: {
            return textureSampleGrad(t_base_color, s_material, uv, dx, dy);
        }
        case 1u: {
            return textureSampleGrad(t_metallic_roughness, s_metallic_roughness, uv, dx, dy);
        }
        case 2u: {
            return textureSampleGrad(t_normal, s_normal, uv, dx, dy);
        }
        case 3u: {
            return textureSampleGrad(t_occlusion, s_occlusion, uv, dx, dy);
        }
        case 4u: {
            return textureSampleGrad(t_emissive, s_emissive, uv, dx, dy);
        }
        default: {
            return vec4<f32>(0.0);
        }
    }
}

// The material texture in `slot` at an explicit mip level (works in `vertex` too).
fn sample_material_level(slot: u32, uv: vec2<f32>, level: f32) -> vec4<f32> {
    let lod = clamp(level, 0.0, 16.0);
    switch slot {
        case 0u: {
            return textureSampleLevel(t_base_color, s_material, uv, lod);
        }
        case 1u: {
            return textureSampleLevel(t_metallic_roughness, s_metallic_roughness, uv, lod);
        }
        case 2u: {
            return textureSampleLevel(t_normal, s_normal, uv, lod);
        }
        case 3u: {
            return textureSampleLevel(t_occlusion, s_occlusion, uv, lod);
        }
        case 4u: {
            return textureSampleLevel(t_emissive, s_emissive, uv, lod);
        }
        default: {
            return vec4<f32>(0.0);
        }
    }
}

// Triplanar lookup of the texture in `slot`: three planar projections of `position`
// (scaled by `scale`), blended by `normal` with `triplanar_weights(normal, sharpness)`.
fn sample_triplanar(slot: u32, position: vec3<f32>, normal: vec3<f32>, scale: f32, sharpness: f32) -> vec4<f32> {
    let p = position * scale;
    let w = triplanar_weights(normal, sharpness);
    // Image up is world +Y on the sides and world +Z seen from above, so textures stand
    // upright on walls (the built-in triplanar shader projects the same way).
    let x = sample_material(slot, vec2<f32>(p.z, -p.y));
    let y = sample_material(slot, vec2<f32>(p.x, -p.z));
    let z = sample_material(slot, vec2<f32>(p.x, -p.y));
    return x * w.x + y * w.y + z * w.z;
}

// The engine's PBR response to one light (what a material without `light` gets), for
// shaders that want to modify it rather than replace it.
fn pbr_light(light: LightInput, s: Surface) -> vec3<f32> {
    let metallic = clamp(s.metallic, 0.0, 1.0);
    let roughness = clamp(s.roughness, 0.045, 1.0);
    let diffuse_color = s.base_color * (1.0 - metallic);
    let f0 = mix(vec3<f32>(0.04), s.base_color, metallic);
    return brdf(light.normal, light.view_dir, light.direction, diffuse_color, f0, roughness * roughness)
        * light.color * light.shadow;
}

// Tangent-space normal (e.g. from a normal map, in [-1, 1]) to world space, using the
// surface's tangent frame; falls back to the geometric normal without tangents.
fn tangent_to_world(input: SurfaceInput, tangent_normal: vec3<f32>) -> vec3<f32> {
    let n = input.normal;
    var t = input.tangent.xyz - n * dot(n, input.tangent.xyz);
    let len = length(t);
    if len < 1e-6 {
        return n;
    }
    t = t / len;
    let b = cross(n, t) * input.tangent.w;
    return normalize(t * tangent_normal.x + b * tangent_normal.y + n * max(tangent_normal.z, 1e-3));
}

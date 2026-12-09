// Projected decals, read by the opaque forward pass (composed into the mesh module before
// mesh.wgsl). The decal pass (decal.wgsl) wrote the decals of every pixel into a four-layer
// screen buffer after the depth prepass; here they are layered over the surface's own
// material before lighting, so decals are lit, shadowed and fogged like the surface.
// Binding 24 keeps clear of the lighting bindings below it.

@group(2) @binding(24) var t_decals: texture_2d_array<f32>;

// The surface with the decals of `pixel` on top: colour composited over the base colour,
// normals, roughness and metalness blended by their weights, emission added.
fn apply_decals(pixel: vec2<f32>, s: Surface) -> Surface {
    let size = textureDimensions(t_decals);
    let p = vec2<i32>(pixel);
    // The placeholder buffer (no decals this frame) is 1x1.
    if size.x < 2u || p.x >= i32(size.x) || p.y >= i32(size.y) {
        return s;
    }
    let color = textureLoad(t_decals, p, 0, 0);
    let normal = textureLoad(t_decals, p, 1, 0);
    var out = s;
    let coverage = clamp(color.a, 0.0, 1.0);
    out.base_color = color.rgb + s.base_color * (1.0 - coverage);
    let surface = textureLoad(t_decals, p, 2, 0);
    let surface_weight = clamp(surface.a, 0.0, 1.0);
    out.roughness = surface.r + s.roughness * (1.0 - surface_weight);
    out.metallic = surface.g + s.metallic * (1.0 - surface_weight);
    out.emissive = s.emissive + max(textureLoad(t_decals, p, 3, 0).rgb, vec3<f32>(0.0));
    let weight = clamp(normal.a, 0.0, 1.0);
    if weight > 0.0 {
        let n = normal.xyz + s.normal * (1.0 - weight);
        let len = length(n);
        if len > 1e-4 {
            out.normal = n / len;
        }
    }
    return out;
}

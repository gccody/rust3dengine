// One face of a cubemap mip level: the 2x2 box average of the level above, read from a
// staging 2D array (one layer per face) and written both to the cube and to the next
// staging level.
//
// The chain does not read the cube it writes: wgpu's OpenGL backend narrows a texture's
// base/max mip level to the view it last sampled, and GL drops image writes to levels
// outside that range, so an in-place mip chain stays black there. Each level gets its own
// small staging texture instead.

@group(0) @binding(0) var t_src: texture_2d_array<f32>;
@group(0) @binding(1) var t_out: texture_storage_2d<rgba16float, write>;
@group(0) @binding(2) var t_next: texture_storage_2d<rgba16float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_cube_mip(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(t_out).x;
    if id.x >= size || id.y >= size {
        return;
    }
    let src = vec2<i32>(id.xy) * 2;
    let face = i32(ibl_face.x);
    let c = (textureLoad(t_src, src, face, 0) + textureLoad(t_src, src + vec2<i32>(1, 0), face, 0)
        + textureLoad(t_src, src + vec2<i32>(0, 1), face, 0)
        + textureLoad(t_src, src + vec2<i32>(1, 1), face, 0)) * 0.25;
    textureStore(t_out, vec2<i32>(id.xy), c);
    textureStore(t_next, vec2<i32>(id.xy), c);
}

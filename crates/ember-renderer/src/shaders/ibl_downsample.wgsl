// 2x2 box downsample of one cubemap mip level into the next.

@group(0) @binding(0) var t_src: texture_2d_array<f32>;
@group(0) @binding(1) var t_out: texture_storage_2d_array<rgba16float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_downsample(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(t_out).x;
    if id.x >= size || id.y >= size || id.z >= 6u {
        return;
    }
    let src = vec2<i32>(id.xy) * 2;
    let layer = i32(id.z);
    let c = textureLoad(t_src, src, layer, 0) + textureLoad(t_src, src + vec2<i32>(1, 0), layer, 0)
        + textureLoad(t_src, src + vec2<i32>(0, 1), layer, 0) + textureLoad(t_src, src + vec2<i32>(1, 1), layer, 0);
    textureStore(t_out, vec2<i32>(id.xy), layer, c * 0.25);
}

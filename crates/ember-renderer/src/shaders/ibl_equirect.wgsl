// Equirectangular (lat-long) radiance map -> cubemap face texels (mip 0).

@group(0) @binding(0) var t_equirect: texture_2d<f32>;
@group(0) @binding(1) var t_out: texture_storage_2d_array<rgba16float, write>;

fn load_wrapped(p: vec2<i32>, size: vec2<i32>) -> vec3<f32> {
    let x = ((p.x % size.x) + size.x) % size.x;
    let y = clamp(p.y, 0, size.y - 1);
    return textureLoad(t_equirect, vec2<i32>(x, y), 0).rgb;
}

@compute @workgroup_size(8, 8, 1)
fn cs_equirect_to_cube(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(t_out).x;
    if id.x >= size || id.y >= size || id.z >= 6u {
        return;
    }
    let d = texel_dir(id, size);
    let src_size = vec2<i32>(textureDimensions(t_equirect));
    let u = atan2(d.z, d.x) / (2.0 * PI) + 0.5;
    let v = acos(clamp(d.y, -1.0, 1.0)) / PI;
    // Manual bilinear filtering (RGBA32F is not filterable on every device).
    let p = vec2<f32>(u, v) * vec2<f32>(src_size) - vec2<f32>(0.5);
    let p0 = vec2<i32>(floor(p));
    let f = p - floor(p);
    let c00 = load_wrapped(p0, src_size);
    let c10 = load_wrapped(p0 + vec2<i32>(1, 0), src_size);
    let c01 = load_wrapped(p0 + vec2<i32>(0, 1), src_size);
    let c11 = load_wrapped(p0 + vec2<i32>(1, 1), src_size);
    let c = mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
    textureStore(t_out, vec2<i32>(id.xy), i32(id.z), vec4<f32>(min(c, vec3<f32>(65000.0)), 1.0));
}

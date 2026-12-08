// Six rendered probe capture faces -> cubemap texels (mip 0), on the GPU.
//
// The capture cameras are ordinary right-handed cameras (see `cube_face_basis`), while
// cubemap faces follow the left-handed Vulkan/Metal/D3D orientation, so each face is
// mirrored or rotated on the way in. Both have the same size, so every cube texel maps to
// exactly one rendered pixel.

@group(0) @binding(0) var t_faces: texture_2d_array<f32>;
// One face of the cube's mip 0, and the same face of the mip chain's staging array.
@group(0) @binding(1) var t_out: texture_storage_2d<rgba16float, write>;
@group(0) @binding(2) var t_stage: texture_storage_2d<rgba16float, write>;

// Forward and up of the capture camera of `face` (+X, -X, +Y, -Y, +Z, -Z).
fn capture_basis(face: u32) -> array<vec3<f32>, 2> {
    switch face {
        case 0u: { return array<vec3<f32>, 2>(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0)); }
        case 1u: { return array<vec3<f32>, 2>(vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0)); }
        case 2u: { return array<vec3<f32>, 2>(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 0.0, 1.0)); }
        case 3u: { return array<vec3<f32>, 2>(vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, 0.0, 1.0)); }
        case 4u: { return array<vec3<f32>, 2>(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 1.0, 0.0)); }
        default: { return array<vec3<f32>, 2>(vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 1.0, 0.0)); }
    }
}

@compute @workgroup_size(8, 8, 1)
fn cs_faces_to_cube(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(t_out).x;
    if id.x >= size || id.y >= size {
        return;
    }
    let d = texel_dir(id.xy, size);
    let basis = capture_basis(ibl_face.x);
    let forward = basis[0];
    let right = normalize(cross(forward, basis[1]));
    let up = cross(right, forward);
    let depth = max(dot(d, forward), 1e-6);
    // Rendered images have their top row at +up.
    let xy = vec2<f32>(dot(d, right), -dot(d, up)) / depth;
    let px = clamp(vec2<i32>(floor((xy * 0.5 + vec2<f32>(0.5)) * f32(size))), vec2<i32>(0), vec2<i32>(i32(size) - 1));
    let c = textureLoad(t_faces, px, i32(ibl_face.x), 0).rgb;
    let texel = vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(65000.0)), 1.0);
    textureStore(t_out, vec2<i32>(id.xy), texel);
    textureStore(t_stage, vec2<i32>(id.xy), texel);
}

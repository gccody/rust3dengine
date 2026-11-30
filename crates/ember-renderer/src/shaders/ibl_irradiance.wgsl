// Diffuse irradiance convolution: stores (1/pi) * integral of L(w) cos(theta) dw, i.e. the
// outgoing radiance of a white Lambertian surface.

struct ConvolveParams {
    // x: roughness (prefilter only), y: source face size, z: sample count, w: source mip count.
    params: vec4<f32>,
    // x: maximum radiance used for lighting (sun clamping).
    limits: vec4<f32>,
};

@group(0) @binding(0) var t_env: texture_cube<f32>;
@group(0) @binding(1) var s_env: sampler;
@group(0) @binding(2) var t_out: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(3) var<uniform> convolve: ConvolveParams;

@compute @workgroup_size(8, 8, 1)
fn cs_irradiance(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(t_out).x;
    if id.x >= size || id.y >= size || id.z >= 6u {
        return;
    }
    let n = texel_dir(id, size);
    let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.y) < 0.999);
    let right = normalize(cross(up, n));
    let up2 = cross(n, right);
    // Sample a mip whose texels roughly match the angular step to avoid aliasing.
    let src_size = convolve.params.y;
    let lod = clamp(log2(src_size / 32.0), 0.0, convolve.params.w - 1.0);
    let delta = 0.025;
    var sum = vec3<f32>(0.0);
    var count = 0.0;
    for (var phi = 0.0; phi < 2.0 * PI; phi += delta) {
        for (var theta = 0.0; theta < 0.5 * PI; theta += delta) {
            let t = vec3<f32>(sin(theta) * cos(phi), sin(theta) * sin(phi), cos(theta));
            let dir = t.x * right + t.y * up2 + t.z * n;
            sum += min(textureSampleLevel(t_env, s_env, dir, lod).rgb, vec3<f32>(convolve.limits.x)) * cos(theta) * sin(theta);
            count += 1.0;
        }
    }
    let irradiance = PI * sum / count;
    textureStore(t_out, vec2<i32>(id.xy), i32(id.z), vec4<f32>(irradiance, 1.0));
}

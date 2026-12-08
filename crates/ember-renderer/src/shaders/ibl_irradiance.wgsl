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
@group(0) @binding(2) var t_out: texture_storage_2d<rgba16float, write>;
@group(0) @binding(3) var<uniform> convolve: ConvolveParams;

@compute @workgroup_size(8, 8, 1)
fn cs_irradiance(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(t_out).x;
    if id.x >= size || id.y >= size {
        return;
    }
    let n = texel_dir(id.xy, size);
    let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.y) < 0.999);
    let right = normalize(cross(up, n));
    let up2 = cross(n, right);
    // Cosine-weighted importance sampling: with pdf cos(theta) / pi the estimator of
    // (1/pi) * integral of L cos(theta) dw is the plain mean of the samples. Each sample reads
    // the source mip whose texels match its share of the hemisphere (filtered importance
    // sampling), so a thousand samples integrate as smoothly as a dense grid. The dense grid
    // this replaces (16 000 taps per texel, 15x the work) came out black on Mesa's OpenGL
    // driver, and one dispatch that long risks the GPU watchdog (Windows TDR) on weak GPUs.
    let src_size = convolve.params.y;
    let sample_count = max(u32(convolve.params.z), 1u);
    let max_lod = convolve.params.w - 1.0;
    let sa_texel = 4.0 * PI / (6.0 * src_size * src_size);
    var sum = vec3<f32>(0.0);
    for (var i = 0u; i < sample_count; i++) {
        let xi = hammersley(i, sample_count);
        let phi = 2.0 * PI * xi.x;
        let cos_theta = sqrt(1.0 - xi.y);
        let sin_theta = sqrt(xi.y);
        let dir = sin_theta * cos(phi) * right + sin_theta * sin(phi) * up2 + cos_theta * n;
        let pdf = max(cos_theta, 1e-3) / PI;
        let sa_sample = 1.0 / (f32(sample_count) * pdf);
        let lod = clamp(0.5 * log2(sa_sample / sa_texel) + 1.0, 0.0, max_lod);
        sum += min(textureSampleLevel(t_env, s_env, dir, lod).rgb, vec3<f32>(convolve.limits.x));
    }
    let irradiance = sum / f32(sample_count);
    textureStore(t_out, vec2<i32>(id.xy), vec4<f32>(irradiance, 1.0));
}

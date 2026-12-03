// Irradiance bake: projects one probe's captured cube faces onto L1 spherical harmonics,
// convolved with the cosine lobe, and measures how much of the probe's view is the back of
// one-sided surfaces (alpha 0 in the capture), which marks probes inside geometry.
//
// One workgroup per probe: every invocation accumulates a strided share of the texels
// (weighted by their solid angle), then a tree reduction in workgroup memory sums them.

struct ShParams {
    // x: probe index, y: face size.
    probe: vec4<u32>,
    forward: array<vec4<f32>, 6>,
    up: array<vec4<f32>, 6>,
};

@group(0) @binding(0) var<uniform> sh: ShParams;
@group(0) @binding(1) var sh_faces: texture_2d_array<f32>;
// Per probe: [c0.rgb, validity], [cx.rgb, 0], [cy.rgb, 0], [cz.rgb, 0].
@group(0) @binding(2) var<storage, read_write> sh_out: array<vec4<f32>>;

const SH_THREADS: u32 = 64u;
// Per invocation: radiance-weighted sums of 1, x, y, z (rgb) with the solid angle in w of
// the first, and the back-face solid angle.
var<workgroup> partial: array<vec4<f32>, 320>;

@compute @workgroup_size(64)
fn cs_project(@builtin(local_invocation_index) li: u32) {
    let size = max(sh.probe.y, 1u);
    let per_face = size * size;
    let total = per_face * 6u;
    var s0 = vec3<f32>(0.0);
    var sx = vec3<f32>(0.0);
    var sy = vec3<f32>(0.0);
    var sz = vec3<f32>(0.0);
    var weight = 0.0;
    var back = 0.0;
    let inv = 1.0 / f32(size);
    for (var i = li; i < total; i += SH_THREADS) {
        let face = i / per_face;
        let rem = i % per_face;
        let x = rem % size;
        let y = rem / size;
        let u = (f32(x) + 0.5) * inv * 2.0 - 1.0;
        let v = 1.0 - (f32(y) + 0.5) * inv * 2.0;
        let forward = sh.forward[face].xyz;
        let up = sh.up[face].xyz;
        let right = normalize(cross(forward, up));
        let d = normalize(right * u + up * v + forward);
        // Solid angle of the texel, up to the constant (2 / size)^2.
        let dw = 1.0 / pow(1.0 + u * u + v * v, 1.5);
        let texel = textureLoad(sh_faces, vec2<u32>(x, y), face, 0);
        let is_back = texel.a < 0.5;
        let l = select(max(texel.rgb, vec3<f32>(0.0)), vec3<f32>(0.0), is_back);
        s0 += l * dw;
        sx += l * (d.x * dw);
        sy += l * (d.y * dw);
        sz += l * (d.z * dw);
        weight += dw;
        back += select(0.0, dw, is_back);
    }
    let base = li * 5u;
    partial[base] = vec4<f32>(s0, weight);
    partial[base + 1u] = vec4<f32>(sx, 0.0);
    partial[base + 2u] = vec4<f32>(sy, 0.0);
    partial[base + 3u] = vec4<f32>(sz, 0.0);
    partial[base + 4u] = vec4<f32>(back, 0.0, 0.0, 0.0);
    workgroupBarrier();
    for (var stride = SH_THREADS / 2u; stride > 0u; stride = stride / 2u) {
        if li < stride {
            let other = (li + stride) * 5u;
            for (var k = 0u; k < 5u; k++) {
                partial[base + k] += partial[other + k];
            }
        }
        workgroupBarrier();
    }
    if li == 0u {
        let w = max(partial[0].w, 1e-6);
        // Radiance L1 SH convolved with the clamped cosine, divided by pi (the renderer's
        // irradiance convention): c0 = mean radiance, c1 = 2 * radiance-weighted mean
        // direction (integrals over the sphere: S0 / 4pi and S1 / 2pi).
        let c0 = partial[0].rgb / w;
        let cx = partial[1].rgb * (2.0 / w);
        let cy = partial[2].rgb * (2.0 / w);
        let cz = partial[3].rgb * (2.0 / w);
        let back_fraction = partial[4].x / w;
        let validity = clamp((0.3 - back_fraction) / 0.2, 0.0, 1.0);
        let o = sh.probe.x * 4u;
        sh_out[o] = vec4<f32>(c0, validity);
        sh_out[o + 1u] = vec4<f32>(cx, 0.0);
        sh_out[o + 2u] = vec4<f32>(cy, 0.0);
        sh_out[o + 3u] = vec4<f32>(cz, 0.0);
    }
}

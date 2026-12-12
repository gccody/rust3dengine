// SSGI pass 4 (full resolution): upsamples the half-resolution result guided by depth (the
// bilinear taps that show this pixel's surface, else the nearest one) into the RGBA16F
// image the forward shader reads in place of the SSAO target: rgb the light of the rays
// that hit, a the fraction that missed (they get the probe or sky light there).

@group(0) @binding(1) var<storage, read> src: array<vec2<u32>>;
@group(0) @binding(2) var<storage, read> depth_half: array<f32>;
@group(0) @binding(3) var<storage, read> linear_depth: array<f32>;
@group(0) @binding(4) var out_gi: texture_storage_2d<rgba16float, write>;

@compute @workgroup_size(8, 8)
fn cs_resolve(@builtin(global_invocation_id) id: vec3<u32>) {
    let full = ssgi_full();
    if id.x >= full.x || id.y >= full.y {
        return;
    }
    let depth = linear_depth[min(id.y * full.x + id.x, arrayLength(&linear_depth) - 1u)];
    if depth >= FX_FAR_DEPTH * 0.5 {
        textureStore(out_gi, vec2<i32>(id.xy), vec4<f32>(0.0, 0.0, 0.0, 1.0));
        return;
    }
    let half = ssgi_half();
    // Half texel k sits on full pixel 2k.
    let f = vec2<f32>(id.xy) * 0.5;
    let base = vec2<u32>(floor(f));
    let frac = f - floor(f);
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    var nearest = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    var nearest_gap = 1e30;
    for (var j = 0u; j < 4u; j++) {
        let o = vec2<u32>(j & 1u, j >> 1u);
        let q = min(base + o, half - vec2<u32>(1u));
        let k = half_index(q);
        let d = depth_half[k];
        if d >= FX_FAR_DEPTH * 0.5 {
            continue;
        }
        let v = unpack_rgba(src[k]);
        let gap = abs(d - depth);
        if gap < nearest_gap {
            nearest_gap = gap;
            nearest = v;
        }
        let off = vec2<f32>(o);
        let w = mix(1.0 - frac.x, frac.x, off.x) * mix(1.0 - frac.y, frac.y, off.y)
            * exp(-gap / (0.03 * depth + 0.02));
        sum += v * w;
        total += w;
    }
    let gi = select(nearest, sum / total, total > 1e-4);
    textureStore(out_gi, vec2<i32>(id.xy), gi);
}

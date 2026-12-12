// SSGI pass 2 (half resolution): temporal accumulation. Each texel finds where its surface
// was in the previous frame (reprojected through both cameras), reads the accumulated
// result there with bilinear weights over the taps that show the same surface (their depth
// agrees with where this surface was), and blends this frame's rays in: an exponential
// average over about 1 / (1 - weight) frames. Where the surface was hidden or off screen,
// the frame's own rays stand alone.

@group(0) @binding(1) var<storage, read> raw: array<vec2<u32>>;
@group(0) @binding(2) var<storage, read> depth_now: array<f32>;
@group(0) @binding(3) var<storage, read> history: array<vec2<u32>>;
@group(0) @binding(4) var<storage, read> depth_before: array<f32>;
@group(0) @binding(5) var<storage, read_write> out_accum: array<vec2<u32>>;

@compute @workgroup_size(8, 8)
fn cs_temporal(@builtin(global_invocation_id) id: vec3<u32>) {
    let half = ssgi_half();
    if id.x >= half.x || id.y >= half.y {
        return;
    }
    let index = half_index(id.xy);
    let now = unpack_rgba(raw[index]);
    let depth = depth_now[index];
    let weight = ssgi.params.z;
    if weight <= 0.0 || depth >= FX_FAR_DEPTH * 0.5 {
        out_accum[index] = pack_rgba(now);
        return;
    }
    let p = ssgi_view_pos(vec2<f32>(id.xy * 2u) + vec2<f32>(0.5), depth);
    let uv = ssgi_prev_uv(p);
    let expected = -(ssgi.to_prev_view * vec4<f32>(p, 1.0)).z;
    if any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) || expected <= 0.0 {
        out_accum[index] = pack_rgba(now);
        return;
    }
    // Half texel k shows full pixel 2k, whose centre is at 2k + 0.5.
    let full = vec2<f32>(ssgi_full());
    let f = (uv * full - vec2<f32>(0.5)) * 0.5;
    let base = floor(f);
    let frac = f - base;
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var j = 0; j < 4; j++) {
        let o = vec2<f32>(f32(j & 1), f32(j >> 1u));
        let q = base + o;
        if any(q < vec2<f32>(0.0)) || any(q >= vec2<f32>(half)) {
            continue;
        }
        let w = mix(1.0 - frac.x, frac.x, o.x) * mix(1.0 - frac.y, frac.y, o.y);
        let k = half_index(vec2<u32>(q));
        if w > 0.0 && same_surface(depth_before[k], expected, 0.05) {
            sum += unpack_rgba(history[k]) * w;
            total += w;
        }
    }
    if total < 0.05 {
        out_accum[index] = pack_rgba(now);
        return;
    }
    // Partly valid footprints trust the history less.
    let h = weight * clamp(total, 0.0, 1.0);
    out_accum[index] = pack_rgba(mix(now, sum / total, h));
}

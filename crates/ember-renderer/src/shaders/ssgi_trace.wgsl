// SSGI pass 1 (half resolution): a few cosine-weighted rays per pixel marched through the
// linear depth buffer. A ray that hits takes the colour of what it hit from the previous
// frame's HDR image (reprojected, from a blurred mip: diffuse light is smooth); a ray that
// leaves the screen, passes behind everything or ends within `max distance` without a hit
// is a miss, and the forward shader gives it the probe, volume or sky light instead. The
// result is rgb = the hits' light averaged over all rays (misses count as black), a = the
// fraction of rays that missed. The linear depth of each half texel is written alongside
// (this frame's depth for the accumulation and the denoiser).

@group(0) @binding(1) var<storage, read> linear_depth: array<f32>;
@group(0) @binding(2) var t_normal: texture_2d<f32>;
@group(0) @binding(3) var t_history: texture_2d<f32>;
@group(0) @binding(4) var s_linear: sampler;
@group(0) @binding(5) var<storage, read_write> out_raw: array<vec2<u32>>;
@group(0) @binding(6) var<storage, read_write> out_depth: array<f32>;

const PI: f32 = 3.14159265;

fn scene_depth(pixel: vec2<f32>) -> f32 {
    let full = ssgi_full();
    let p = vec2<u32>(clamp(pixel, vec2<f32>(0.0), vec2<f32>(full) - vec2<f32>(1.0)));
    let index = p.y * full.x + p.x;
    return linear_depth[min(index, arrayLength(&linear_depth) - 1u)];
}

// White noise in 0..1 for a texel and a frame (a 32-bit integer hash).
fn hash01(p: vec2<u32>, frame: u32) -> f32 {
    var v = p.x * 1973u + p.y * 9277u + frame * 26699u;
    v = (v ^ 61u) ^ (v >> 16u);
    v = v * 9u;
    v = v ^ (v >> 4u);
    v = v * 0x27d4eb2du;
    v = v ^ (v >> 15u);
    return f32(v >> 8u) / 16777216.0;
}

// An orthonormal frame around unit `n` (Duff et al. 2017), applied to `v` (z along n).
fn around(n: vec3<f32>, v: vec3<f32>) -> vec3<f32> {
    let sign = select(-1.0, 1.0, n.z >= 0.0);
    let a = -1.0 / (sign + n.z);
    let b = n.x * n.y * a;
    let t = vec3<f32>(1.0 + sign * n.x * n.x * a, sign * b, -sign * n.x);
    let bt = vec3<f32>(b, sign + n.y * n.y * a, -n.y);
    return t * v.x + bt * v.y + n * v.z;
}

// Light along one ray: rgb the colour it hit times its confidence, a the confidence (0: a
// miss).
fn trace(start: vec3<f32>, dir: vec3<f32>, jitter: f32) -> vec4<f32> {
    var len = ssgi.params.x;
    if !is_orthographic() && dir.z > 1e-4 {
        // Towards the camera: stop just in front of the near plane.
        len = min(len, max((-start.z - 0.05) / dir.z, 0.0));
    }
    if len <= 1e-3 {
        return vec4<f32>(0.0);
    }
    let end = start + dir * len;
    let s0 = ssgi_screen(start);
    let s1 = ssgi_screen(end);
    let k0 = 1.0 / s0.z;
    let k1 = 1.0 / s1.z;
    let q0 = start * k0;
    let q1 = end * k1;
    let travel = length(s1.xy - s0.xy);
    if travel < 1.0 {
        return vec4<f32>(0.0);
    }
    let steps = max(ssgi.params2.y, 1.0);
    let full = vec2<f32>(ssgi_full());
    let thickness = ssgi.params.y;
    // Start past the surface's own pixels; steps are denser near the start (contact light
    // matters most), t = u².
    let t_min = min(2.0 / travel, 0.5);
    var prev_t = t_min;
    var hit_t = -1.0;
    for (var i = 0.0; i < steps; i += 1.0) {
        let u = (i + jitter) / steps;
        let t = mix(t_min, 1.0, u * u);
        let s = mix(s0.xy, s1.xy, t);
        if any(s < vec2<f32>(0.0)) || any(s >= full) {
            break;
        }
        let ray_depth = -mix(q0.z, q1.z, t) / mix(k0, k1, t);
        let diff = ray_depth - scene_depth(s);
        if diff > 0.0 && diff < thickness * (1.0 + ray_depth * 0.02) {
            hit_t = t;
            break;
        }
        prev_t = t;
    }
    if hit_t < 0.0 {
        return vec4<f32>(0.0);
    }
    var lo = prev_t;
    var hi = hit_t;
    for (var j = 0; j < 4; j++) {
        let mid = 0.5 * (lo + hi);
        let s = mix(s0.xy, s1.xy, mid);
        let ray_depth = -mix(q0.z, q1.z, mid) / mix(k0, k1, mid);
        if ray_depth > scene_depth(s) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let hit_view = mix(q0, q1, hi) / mix(k0, k1, hi);
    let uv = ssgi_prev_uv(hit_view);
    if any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) {
        // Not seen last frame: the probes stand in.
        return vec4<f32>(0.0);
    }
    // Diffuse light is smooth: read a blurred mip, blurrier for far hits.
    let hit_px = mix(s0.xy, s1.xy, hi);
    let lod = clamp(log2(max(length(hit_px - s0.xy) * 0.25, 2.0)), 1.0, ssgi.params.w);
    let color = textureSampleLevel(t_history, s_linear, uv, lod).rgb;
    let edge2 = min(uv, vec2<f32>(1.0) - uv) * 20.0;
    let confidence = clamp(min(edge2.x, edge2.y), 0.0, 1.0);
    return vec4<f32>(color * confidence, confidence);
}

@compute @workgroup_size(8, 8)
fn cs_trace(@builtin(global_invocation_id) id: vec3<u32>) {
    let half = ssgi_half();
    if id.x >= half.x || id.y >= half.y {
        return;
    }
    let index = half_index(id.xy);
    let full = ssgi_full();
    let px = min(id.xy * 2u, full - vec2<u32>(1u));
    let depth = linear_depth[min(px.y * full.x + px.x, arrayLength(&linear_depth) - 1u)];
    out_depth[index] = depth;
    if depth >= FX_FAR_DEPTH * 0.5 || ssgi.params2.w < 0.5 {
        // Sky, or no previous frame to take light from: every ray is a miss.
        out_raw[index] = pack_rgba(vec4<f32>(0.0, 0.0, 0.0, 1.0));
        return;
    }
    let pixel = vec2<f32>(px) + vec2<f32>(0.5);
    let p = ssgi_view_pos(pixel, depth);
    let n = unpack_prepass_normal(textureLoad(t_normal, vec2<i32>(px), 0));
    // Off the surface a little, more far away (depth precision).
    let start = p + n * (0.01 + 0.002 * depth);
    let rays = max(ssgi.params2.x, 1.0);
    let offset = ssgi.params2.z;
    // Interleaved gradient noise over the half-resolution texels (over the full-resolution
    // pixels it would see only even coordinates, where it varies slowly and leaves bands),
    // and a hash for the second dimension (uncorrelated with the first).
    let n0 = fx_noise(vec2<f32>(id.xy) + vec2<f32>(offset * 5.588238, offset * 3.712));
    let n1 = hash01(id.xy, u32(offset));
    var sum = vec3<f32>(0.0);
    var hits = 0.0;
    for (var r = 0.0; r < rays; r += 1.0) {
        // Stratified over the rays in the polar direction, golden-ratio steps around.
        let u1 = fract(n0 + (r + 0.5) / rays);
        let u2 = fract(n1 + r * 0.618034);
        let radius = sqrt(u1);
        let phi = 2.0 * PI * u2;
        let local = vec3<f32>(radius * cos(phi), radius * sin(phi), sqrt(max(1.0 - u1, 0.0)));
        let dir = normalize(around(n, local));
        let jitter = fract(n0 * 7.0 + r * 0.381966);
        let hit = trace(start, dir, jitter);
        sum += hit.rgb;
        hits += hit.a;
    }
    out_raw[index] = pack_rgba(vec4<f32>(sum / rays, 1.0 - hits / rays));
}

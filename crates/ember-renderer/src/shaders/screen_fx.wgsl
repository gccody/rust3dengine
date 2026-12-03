// Screen-space reflections and the application of volumetric fog. Appended to mesh.wgsl.
//
// Reflections are traced in the forward pass itself: the depth prepass has already filled
// the depth buffer (converted to a linear-depth buffer), and the colour of whatever the ray
// hits comes from the previous frame's HDR image, reprojected. This keeps the material
// data (roughness, F0, the probe fallback) where it is computed instead of a G-buffer.

@group(2) @binding(15) var<uniform> screen_fx: ScreenFx;
// Integrated volumetric fog: rgb in-scattered light, a transmittance, from the camera to
// the far edge of each depth slice.
@group(2) @binding(16) var t_vfog: texture_3d<f32>;
// Linear view depth of the opaque scene (this frame): one f32 per pixel, rows of
// `fx_width(screen_fx)` (a buffer: the fragment stage has no sampled-texture slot to spare).
@group(2) @binding(17) var<storage, read> fx_linear_depth: array<f32>;
// The previous frame's HDR image with a mip chain (glossy reflections).
@group(2) @binding(18) var t_ssr_history: texture_2d<f32>;

// In-scattered light and transmittance of the volumetric fog between the camera and the
// view depth `view_depth` at pixel `pixel` (rgb 0, a 1 when the fog is off).
fn vfog_sample(pixel: vec2<f32>, view_depth: f32) -> vec4<f32> {
    if screen_fx.vfog.x < 0.5 {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let c = vfog_coord(screen_fx, pixel, view_depth);
    let s = textureSampleLevel(t_vfog, s_ibl, c.xyz, 0.0);
    return mix(vec4<f32>(0.0, 0.0, 0.0, 1.0), s, c.w);
}

fn vfog_apply(color: vec3<f32>, pixel: vec2<f32>, view_depth: f32) -> vec3<f32> {
    let s = vfog_sample(pixel, view_depth);
    return color * s.a + s.rgb;
}

// Pixel position and homogeneous w of a view-space point.
fn ssr_screen(p: vec3<f32>) -> vec3<f32> {
    let clip = view.proj * vec4<f32>(p, 1.0);
    let w = select(clip.w, 1e-6, abs(clip.w) < 1e-6);
    let ndc = clip.xy / w;
    return vec3<f32>((ndc.x * 0.5 + 0.5) * view.viewport.x, (0.5 - ndc.y * 0.5) * view.viewport.y, w);
}

// Linear depth of the opaque scene at a pixel position (clamped to the frame).
fn ssr_scene_depth(pixel: vec2<f32>) -> f32 {
    let p = vec2<u32>(clamp(pixel, vec2<f32>(0.0), view.viewport.xy - vec2<f32>(1.0)));
    let index = p.y * fx_width(screen_fx) + p.x;
    return fx_linear_depth[min(index, arrayLength(&fx_linear_depth) - 1u)];
}

// Screen-space reflection of the ray leaving `world_pos` in direction `r` (unit, world):
// rgb the reflected radiance, a the confidence (0 where the trace missed, fading towards
// the screen edges, the end of the ray and the roughness cut-off).
fn ssr_trace(world_pos: vec3<f32>, r: vec3<f32>, roughness: f32, pixel: vec2<f32>) -> vec4<f32> {
    let max_rough = screen_fx.ssr.y;
    if screen_fx.ssr.x < 0.5 || roughness >= max_rough {
        return vec4<f32>(0.0);
    }
    let start = (view.view * vec4<f32>(world_pos, 1.0)).xyz;
    let dir = normalize((view.view * vec4<f32>(r, 0.0)).xyz);
    var len = screen_fx.ssr.w;
    if view.camera_pos.w > 0.5 && dir.z > 1e-4 {
        // Towards the camera: stop just in front of the near plane.
        let near = 0.05;
        len = min(len, max((-start.z - near) / dir.z, 0.0));
    }
    if len <= 1e-3 {
        return vec4<f32>(0.0);
    }
    let end = start + dir * len;
    let s0 = ssr_screen(start);
    let s1 = ssr_screen(end);
    // Perspective-correct interpolation: 1/w and p/w are linear in screen space.
    let k0 = 1.0 / s0.z;
    let k1 = 1.0 / s1.z;
    let q0 = start * k0;
    let q1 = end * k1;
    let travel_px = length(s1.xy - s0.xy);
    if travel_px < 1.0 {
        return vec4<f32>(0.0);
    }
    let steps = max(screen_fx.ssr2.x, 1.0);
    let jitter = fx_noise(pixel + vec2<f32>(screen_fx.ssr2.w));
    // Skip the first couple of pixels (the surface itself).
    let t_min = min(2.0 / travel_px, 0.5);
    let thickness = screen_fx.ssr.z;
    var prev_t = t_min;
    var hit_t = -1.0;
    for (var i = 0.0; i < steps; i += 1.0) {
        let t = mix(t_min, 1.0, (i + jitter) / steps);
        let s = mix(s0.xy, s1.xy, t);
        if any(s < vec2<f32>(0.0)) || any(s >= view.viewport.xy) {
            break;
        }
        let ray_depth = -mix(q0.z, q1.z, t) / mix(k0, k1, t);
        let scene_depth = ssr_scene_depth(s);
        let diff = ray_depth - scene_depth;
        if diff > 0.0 && diff < thickness * (1.0 + ray_depth * 0.02) {
            hit_t = t;
            break;
        }
        prev_t = t;
    }
    if hit_t < 0.0 {
        return vec4<f32>(0.0);
    }
    // Refine between the last step in front of the surface and the hit.
    var lo = prev_t;
    var hi = hit_t;
    for (var j = 0; j < 5; j++) {
        let mid = 0.5 * (lo + hi);
        let s = mix(s0.xy, s1.xy, mid);
        let ray_depth = -mix(q0.z, q1.z, mid) / mix(k0, k1, mid);
        let scene_depth = ssr_scene_depth(s);
        if ray_depth > scene_depth {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let hit_view = mix(q0, q1, hi) / mix(k0, k1, hi);
    let prev = screen_fx.reproject * vec4<f32>(hit_view, 1.0);
    if prev.w <= 1e-5 {
        return vec4<f32>(0.0);
    }
    let prev_uv = vec2<f32>(prev.x / prev.w * 0.5 + 0.5, 0.5 - prev.y / prev.w * 0.5);
    if any(prev_uv < vec2<f32>(0.0)) || any(prev_uv > vec2<f32>(1.0)) {
        return vec4<f32>(0.0);
    }
    // Rough surfaces read a blurrier mip: the reflection cone's footprint in pixels.
    let hit_px = mix(s0.xy, s1.xy, hi);
    let a = roughness * roughness;
    let footprint = length(hit_px - s0.xy) * a;
    let lod = clamp(log2(max(footprint, 1.0)), 0.0, screen_fx.ssr2.z);
    let color = textureSampleLevel(t_ssr_history, s_ibl, prev_uv, lod).rgb;
    let uv = hit_px * view.viewport.zw;
    let edge2 = min(uv, vec2<f32>(1.0) - uv) * 10.0;
    let prev2 = min(prev_uv, vec2<f32>(1.0) - prev_uv) * 10.0;
    let edge = clamp(min(min(edge2.x, edge2.y), min(prev2.x, prev2.y)), 0.0, 1.0);
    let rough_fade = 1.0 - smoothstep(max_rough * 0.6, max_rough, roughness);
    let end_fade = 1.0 - smoothstep(0.8, 1.0, hi);
    let confidence = edge * rough_fade * end_fade * clamp(screen_fx.ssr2.y, 0.0, 1.0);
    return vec4<f32>(clamp(color, vec3<f32>(0.0), vec3<f32>(MAX_HDR)), confidence);
}

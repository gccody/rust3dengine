// Small passes of the screen effects (appended to fullscreen.wgsl and fx_common.wgsl): the
// linear view depth that reflections and fog read, and the volumetric fog composite over
// the opaque scene and the sky.
//
// The linear depth is a storage buffer (one f32 per pixel, rows of `fx_width(fx)`), not a
// texture: the forward pass reads it for reflections, and its fragment stage has no
// sampled-texture slot to spare (WebGPU allows 16).

@group(0) @binding(0) var<uniform> fx: ScreenFx;
// Linear depth pass: the single-sample (resolved) scene depth and the output.
@group(0) @binding(1) var t_scene_depth: texture_2d<f32>;
@group(0) @binding(5) var<storage, read_write> linear_depth_out: array<f32>;
// Composite pass (inside the forward pass, so it cannot read the depth attachment): the
// integrated fog volume, the linear depth and a linear sampler.
@group(0) @binding(2) var t_fog_volume: texture_3d<f32>;
@group(0) @binding(3) var<storage, read> linear_depth: array<f32>;
@group(0) @binding(4) var s_fog: sampler;

// Positive view-space depth of every pixel (FX_FAR_DEPTH where nothing was drawn). Works
// for perspective and orthographic projections alike.
@compute @workgroup_size(8, 8, 1)
fn cs_linear_depth(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(t_scene_depth);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let index = id.y * size.x + id.x;
    if index >= arrayLength(&linear_depth_out) {
        return;
    }
    let d = textureLoad(t_scene_depth, vec2<i32>(id.xy), 0).r;
    if d <= 0.0 {
        linear_depth_out[index] = FX_FAR_DEPTH;
        return;
    }
    let uv = (vec2<f32>(id.xy) + vec2<f32>(0.5)) / vec2<f32>(size);
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    let p = fx.inv_proj * ndc;
    linear_depth_out[index] = max(-p.z / p.w, 0.0);
}

// In-scattered light (rgb) and transmittance (alpha) between the camera and the surface
// behind the pixel, blended as `dst * src.a + src.rgb`.
@fragment
fn fs_fog_composite(in: FullscreenOut) -> @location(0) vec4<f32> {
    let px = vec2<u32>(in.position.xy);
    let index = min(px.y * fx_width(fx) + px.x, arrayLength(&linear_depth) - 1u);
    let depth = linear_depth[index];
    let c = vfog_coord(fx, in.position.xy, depth);
    let s = textureSampleLevel(t_fog_volume, s_fog, c.xyz, 0.0);
    let fog = mix(vec4<f32>(0.0, 0.0, 0.0, 1.0), s, c.w);
    return vec4<f32>(clamp(fog.rgb, vec3<f32>(0.0), vec3<f32>(65000.0)), clamp(fog.a, 0.0, 1.0));
}

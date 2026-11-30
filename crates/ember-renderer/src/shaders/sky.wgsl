// Skybox: samples the environment cubemap behind all geometry (depth 0 with reversed Z).

struct SkyParams {
    // x: intensity.
    params: vec4<f32>,
};

@group(1) @binding(0) var t_env: texture_cube<f32>;
@group(1) @binding(1) var s_env: sampler;
@group(1) @binding(2) var<uniform> sky: SkyParams;

@fragment
fn fs_sky(in: FullscreenOut) -> @location(0) vec4<f32> {
    let ndc = vec2<f32>(in.uv.x * 2.0 - 1.0, 1.0 - in.uv.y * 2.0);
    let world = view.inv_view_proj * vec4<f32>(ndc, 0.5, 1.0);
    let dir = normalize(world.xyz / world.w - view.camera_pos.xyz);
    let c = textureSampleLevel(t_env, s_env, dir, 0.0).rgb * sky.params.x;
    return vec4<f32>(c, 1.0);
}

// Volumetric fog: the froxel grid's parameters, shared by the injection and integration
// passes. Each pass declares `vfog` (a `Vfog` uniform) in its own bind group.
//
// The grid is aligned with the camera: x and y are screen tiles, z slices the view depth
// from 0 to `distance` quadratically (fine near the camera where detail is visible).

struct Vfog {
    inv_proj: mat4x4<f32>,
    // View to world (the camera transform).
    inv_view: mat4x4<f32>,
    // World to the previous frame's view, and its projection.
    prev_view: mat4x4<f32>,
    prev_proj: mat4x4<f32>,
    // x, y: froxel columns and rows, z: depth slices, w: frame index.
    grid: vec4<u32>,
    // x: distance, y: density, z: height falloff, w: base height.
    medium: vec4<f32>,
    // rgb: albedo, w: anisotropy.
    albedo: vec4<f32>,
    // x: sun, y: local lights, z: ambient intensity, w: history weight (0: no history).
    intensity: vec4<f32>,
    // x, y: viewport size, z: tile size in pixels, w: depth jitter (0..1).
    screen: vec4<f32>,
};

// Screen UV (0..1, top-left origin) of a froxel column.
fn vfog_column_uv(xy: vec2<f32>) -> vec2<f32> {
    return clamp(xy * vfog.screen.z / vfog.screen.xy, vec2<f32>(0.0), vec2<f32>(1.0));
}

// View-space point of screen UV `uv` at positive view depth `depth` (perspective and
// orthographic projections alike: two points of the pixel's ray, then along it).
fn vfog_view_point(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let a4 = vfog.inv_proj * vec4<f32>(ndc, 0.75, 1.0);
    let b4 = vfog.inv_proj * vec4<f32>(ndc, 0.25, 1.0);
    let a = a4.xyz / a4.w;
    let b = b4.xyz / b4.w;
    let dz = b.z - a.z;
    let t = select((-depth - a.z) / dz, 0.0, abs(dz) < 1e-12);
    return a + (b - a) * t;
}

// View depth at slice coordinate `t` (0..1).
fn vfog_slice_depth(t: f32) -> f32 {
    return vfog.medium.x * t * t;
}

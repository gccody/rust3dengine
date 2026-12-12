// Declarations shared by the forward shader and the screen-space passes (linear depth,
// volumetric fog composite): the screen effects' parameters and helpers.

struct ScreenFx {
    // View space of this frame -> clip space of the previous frame (history lookups).
    reproject: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
    // x: 1 when reflections are traced, y: max roughness, z: thickness, w: max distance.
    ssr: vec4<f32>,
    // x: steps, y: intensity, z: highest history mip, w: noise offset (0: the trace noise
    // is fixed per pixel, so still frames are stable).
    ssr2: vec4<f32>,
    // x: 1 when volumetric fog applies, y: distance, z: depth slices.
    vfog: vec4<f32>,
    // xy: 1 / froxel grid size in pixels, z: frame width in pixels (the row length of the
    // linear depth buffer).
    vfog_grid: vec4<f32>,
    // x: 1 when screen-space GI replaces SSAO (binding 7 holds its irradiance), y: intensity.
    ssgi: vec4<f32>,
};

// Row length of the linear depth buffer.
fn fx_width(fx: ScreenFx) -> u32 {
    return u32(max(fx.vfog_grid.z, 1.0));
}

// Linear view depth written for pixels that show the sky (no geometry).
const FX_FAR_DEPTH: f32 = 1e9;

// Interleaved gradient noise (Jimenez 2014).
fn fx_noise(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

// Texture coordinate of the integrated fog volume for a pixel and a linear view depth, and
// in w how much of the first slice lies in front of the depth (fog fades in from nothing
// there). Slice k stores the light between the camera and its far edge, at view depth
// distance * ((k + 1) / slices)^2.
fn vfog_coord(fx: ScreenFx, pixel: vec2<f32>, view_depth: f32) -> vec4<f32> {
    let slices = fx.vfog.z;
    let t = sqrt(clamp(view_depth / max(fx.vfog.y, 1e-4), 0.0, 1.0));
    let uv = pixel * fx.vfog_grid.xy;
    return vec4<f32>(uv, max(t - 0.5 / slices, 0.0), clamp(t * slices, 0.0, 1.0));
}

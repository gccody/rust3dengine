// Custom material shaders: the types and pure helper functions a user shader may use
// (see `custom_shader.rs` and docs/custom-shaders.md). This file is part of both the
// sandbox a user shader is validated in and the real mesh module, so it must only contain
// code that touches no engine bindings. `Params` is generated per shader from its
// `// @param` lines.

// Material texture slots for `sample_material*`.
const SLOT_BASE_COLOR: u32 = 0u;
const SLOT_METALLIC_ROUGHNESS: u32 = 1u;
const SLOT_NORMAL: u32 = 2u;
const SLOT_OCCLUSION: u32 = 3u;
const SLOT_EMISSIVE: u32 = 4u;

// What `vertex` sees. It returns the vertex's new world position.
struct VertexInput {
    // World-space position (after the entity transform and skinning).
    position: vec3<f32>,
    // World-space unit normal.
    normal: vec3<f32>,
    // Object-space position (before the entity transform).
    local_position: vec3<f32>,
    uv: vec2<f32>,
    // Vertex colour (white without COLOR_0).
    color: vec4<f32>,
    // World position of the entity's origin.
    origin: vec3<f32>,
    // Seconds since the game (or the editor preview) started.
    time: f32,
    params: Params,
};

// What `surface` sees about the pixel being shaded.
struct SurfaceInput {
    // World-space position.
    position: vec3<f32>,
    // Geometric world-space unit normal of the side being shaded.
    normal: vec3<f32>,
    // World-space tangent (xyz) and bitangent sign (w); zero when the mesh has no UVs.
    tangent: vec4<f32>,
    // Unit vector from the surface towards the camera.
    view_dir: vec3<f32>,
    uv: vec2<f32>,
    // Vertex colour.
    color: vec4<f32>,
    // The material's base colour factor (what the base colour texture is multiplied with,
    // besides the vertex colour).
    tint: vec4<f32>,
    // The base colour texture at `uv` (with the material's texture transform).
    base_texture: vec4<f32>,
    // The material's metallic, roughness, normal-scale and occlusion-strength factors: what
    // `s` multiplied the textures at `uv` by, for shaders that sample the textures
    // themselves (triplanar mapping, for example).
    factors: vec4<f32>,
    // The material's emissive colour times its strength (what `s.emissive` multiplied the
    // emissive texture by).
    emissive_factor: vec3<f32>,
    origin: vec3<f32>,
    // Pixel coordinates in the render target.
    pixel: vec2<f32>,
    time: f32,
    front_facing: bool,
    // Distance from the camera to the pixel (world units).
    camera_distance: f32,
    params: Params,
};

// The material at a pixel. `surface` receives it filled from the material's values and
// textures and returns it changed. Colours are linear.
struct Surface {
    base_color: vec3<f32>,
    // Used by alpha-tested (mask) and blended materials, and by shaders with
    // `// @alpha_clip`.
    alpha: f32,
    metallic: f32,
    // Perceptual roughness (0 mirror … 1 rough).
    roughness: f32,
    // World-space unit shading normal (normal map applied).
    normal: vec3<f32>,
    // Emitted light (HDR, added after lighting).
    emissive: vec3<f32>,
    // Ambient occlusion (1 = none).
    occlusion: f32,
    // Clearcoat layer strength (0 none … 1 full lacquer) and its perceptual roughness.
    clearcoat: f32,
    clearcoat_roughness: f32,
    // Sheen colour (0 none; cloth and velvet use a dim tint).
    sheen: vec3<f32>,
};

// One direct light arriving at a pixel, for `light`.
struct LightInput {
    // Unit vector towards the light.
    direction: vec3<f32>,
    // Arriving light: colour × intensity × distance and cone falloff (not shadowed).
    color: vec3<f32>,
    // Shadowing: 0 fully shadowed … 1 lit.
    shadow: f32,
    // The surface's shading normal and the direction towards the camera.
    normal: vec3<f32>,
    view_dir: vec3<f32>,
    params: Params,
};

// Pseudo-random value in [0, 1) for a 3D point (stable, no texture).
fn hash13(p: vec3<f32>) -> f32 {
    var q = fract(p * 0.1031);
    q += dot(q, q.zyx + 31.32);
    return fract((q.x + q.y) * q.z);
}

// Smooth value noise in [0, 1].
fn noise3(p: vec3<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = mix(hash13(i), hash13(i + vec3<f32>(1.0, 0.0, 0.0)), u.x);
    let b = mix(hash13(i + vec3<f32>(0.0, 1.0, 0.0)), hash13(i + vec3<f32>(1.0, 1.0, 0.0)), u.x);
    let c = mix(hash13(i + vec3<f32>(0.0, 0.0, 1.0)), hash13(i + vec3<f32>(1.0, 0.0, 1.0)), u.x);
    let d = mix(hash13(i + vec3<f32>(0.0, 1.0, 1.0)), hash13(i + vec3<f32>(1.0, 1.0, 1.0)), u.x);
    return mix(mix(a, b, u.y), mix(c, d, u.y), u.z);
}

// Four octaves of value noise in [0, 1] (cloudy, organic patterns).
fn fbm3(p: vec3<f32>) -> f32 {
    var sum = 0.0;
    var amplitude = 0.5;
    var q = p;
    for (var i = 0; i < 4; i++) {
        sum += amplitude * noise3(q);
        q = q * 2.03 + vec3<f32>(17.1, 3.7, 9.2);
        amplitude *= 0.5;
    }
    return sum / 0.9375;
}

// Relative luminance of a linear colour.
fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// Maps `x` from [in_lo, in_hi] to [out_lo, out_hi] (not clamped).
fn remap(x: f32, in_lo: f32, in_hi: f32, out_lo: f32, out_hi: f32) -> f32 {
    let span = select(in_hi - in_lo, 1e-6, abs(in_hi - in_lo) < 1e-6);
    return out_lo + (x - in_lo) / span * (out_hi - out_lo);
}

// Blend weights of the three axis projections of triplanar mapping (sum 1). Higher
// `sharpness` gives harder transitions between the projections.
fn triplanar_weights(normal: vec3<f32>, sharpness: f32) -> vec3<f32> {
    let w = pow(abs(normal) + vec3<f32>(1e-4), vec3<f32>(max(sharpness, 0.01)));
    return w / (w.x + w.y + w.z);
}

// Three-colour ramp: `low` below `edge1`, `mid` between the edges, `high` above `edge2`,
// with transitions `softness` wide.
fn ramp3(x: f32, low: vec3<f32>, mid: vec3<f32>, high: vec3<f32>, edge1: f32, edge2: f32, softness: f32) -> vec3<f32> {
    let w = max(softness, 1e-4) * 0.5;
    let a = smoothstep(edge1 - w, edge1 + w, x);
    let b = smoothstep(edge2 - w, edge2 + w, x);
    return mix(mix(low, mid, a), high, b);
}

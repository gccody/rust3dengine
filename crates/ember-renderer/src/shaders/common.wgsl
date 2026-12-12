// Shared scene bindings (group 0) used by every mesh, sky and debug-line pipeline.

const PI: f32 = 3.14159265358979;

struct View {
    view_proj: mat4x4<f32>,
    view: mat4x4<f32>,
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    // xyz: camera world position, w: 1 perspective, 0 orthographic.
    camera_pos: vec4<f32>,
    // width, height, 1 / width, 1 / height.
    viewport: vec4<f32>,
    // x: seconds (`FrameDesc::time`, read by custom material shaders).
    time: vec4<f32>,
};

struct DrawData {
    model: mat4x4<f32>,
    // Inverse transpose of the model matrix (upper 3x3 used).
    normal_matrix: mat4x4<f32>,
    base_color: vec4<f32>,
    // rgb: emissive * strength, w: decal layer bits (written by the prepass).
    emissive: vec4<f32>,
    // metallic, roughness, normal scale, occlusion strength.
    params: vec4<f32>,
    // x: alpha cutoff (mask mode), y: alpha mode (0 opaque, 1 mask, 2 blend), z: 1 when facing
    // must be decided per vertex (skinned draws whose joints mix mirrored and unmirrored),
    // w: 1 for double-sided materials.
    alpha: vec4<f32>,
    // Deformed draws: x first joint matrix, y joint count (0: not skinned), z first morph
    // weight, w morph target count (0: not morphed).
    deform: vec4<u32>,
    // Toon shading: x bands (0 = PBR), y band smoothness, z highlight strength; w: the
    // level-of-detail cross-fade (`lod_fade_keeps`).
    toon: vec4<f32>,
    // Rim light: rgb color * strength, w falloff power.
    rim: vec4<f32>,
    // Outline: rgb color, w width in pixels (0 = none).
    outline: vec4<f32>,
    // Parameters of the material's custom shader (packed by `CustomShaderInfo::pack`).
    custom: array<vec4<f32>, 4>,
    // Layers (`MaterialLayers::packed`): x clearcoat, y clearcoat roughness, z sheen roughness.
    coat: vec4<f32>,
    // rgb: sheen color.
    sheen: vec4<f32>,
    // rgb: dielectric head-on reflectance (0.04 for IOR 1.5), w: specular strength.
    specular: vec4<f32>,
    // Lightmap (`NO_LIGHTMAP` in x: none): x first lightmap UV, y the mesh's base vertex, z
    // first texel of its page, w page size.
    lightmap: vec4<u32>,
};

const NO_LIGHTMAP: u32 = 0xffffffffu;

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<storage, read> draws: array<DrawData>;
@group(0) @binding(2) var<storage, read> instance_indices: array<u32>;
// Joint palettes (`JointMatrix`): the top three rows of each affine matrix, one per
// "column" of the mat3x4, so `vec4(p, 1.0) * m` transforms a point.
@group(0) @binding(3) var<storage, read> joint_matrices: array<mat3x4<f32>>;
@group(0) @binding(4) var<storage, read> morph_weights: array<f32>;

// Level-of-detail cross-fade (`DrawItem::fade`): whether a draw fading by `fade` covers the
// pixel at `frag` (framebuffer coordinates). Interleaved gradient noise spreads the kept
// pixels evenly; a level fading in at t keeps the pixels below t and the one fading out
// (-t) the others, so together they cover every pixel exactly once.
fn lod_fade_keeps(fade: f32, frag: vec2<f32>) -> bool {
    if fade == 0.0 {
        return true;
    }
    let p = floor(frag);
    let noise = fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
    if fade > 0.0 {
        return noise < fade;
    }
    return noise >= -fade;
}

// Direction from a world point towards the viewer. Orthographic cameras (camera_pos.w = 0)
// have parallel view rays along the camera's forward axis.
fn view_dir_to_camera(world_pos: vec3<f32>) -> vec3<f32> {
    if view.camera_pos.w > 0.5 {
        return normalize(view.camera_pos.xyz - world_pos);
    }
    return normalize(vec3<f32>(view.view[0].z, view.view[1].z, view.view[2].z));
}

// sRGB transfer function (display encoding) and its inverse, for values in [0, 1].
fn srgb_encode(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = x * 12.92;
    let hi = 1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, x <= vec3<f32>(0.0031308));
}

fn srgb_decode(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = x / 12.92;
    let hi = pow((x + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, x <= vec3<f32>(0.04045));
}

// A tangent-space normal from a normal-map texel: x and y from red and green, z rebuilt from
// them. Normal maps may be stored block-compressed as two channels (BC5, whose blue reads 0),
// so the third channel is never read.
fn unpack_normal_map(texel: vec4<f32>) -> vec3<f32> {
    let xy = texel.xy * 2.0 - vec2<f32>(1.0);
    return vec3<f32>(xy, sqrt(max(1.0 - dot(xy, xy), 0.0)));
}

// Shared scene bindings (group 0) used by every mesh, sky and debug-line pipeline.

const PI: f32 = 3.14159265358979;

struct View {
    view_proj: mat4x4<f32>,
    view: mat4x4<f32>,
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    // xyz: camera world position.
    camera_pos: vec4<f32>,
    // width, height, 1 / width, 1 / height.
    viewport: vec4<f32>,
};

struct DrawData {
    model: mat4x4<f32>,
    // Inverse transpose of the model matrix (upper 3x3 used).
    normal_matrix: mat4x4<f32>,
    base_color: vec4<f32>,
    // rgb: emissive * strength.
    emissive: vec4<f32>,
    // metallic, roughness, normal scale, occlusion strength.
    params: vec4<f32>,
    // x: alpha cutoff (mask mode), y: alpha mode (0 opaque, 1 mask, 2 blend), z: 1 when facing
    // must be decided per vertex (skinned draws whose joints mix mirrored and unmirrored).
    alpha: vec4<f32>,
    // Deformed draws: x first joint matrix, y joint count (0: not skinned), z first morph
    // weight, w morph target count (0: not morphed).
    deform: vec4<u32>,
};

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<storage, read> draws: array<DrawData>;
@group(0) @binding(2) var<storage, read> instance_indices: array<u32>;
@group(0) @binding(3) var<storage, read> joint_matrices: array<mat4x4<f32>>;
@group(0) @binding(4) var<storage, read> morph_weights: array<f32>;

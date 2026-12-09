//! Procedurally generated sample assets.
//!
//! [`crate_glb`] builds the textured crate model shipped as
//! `projects/sandbox/assets/models/textured_crate.glb`, [`rigged_arm_glb`] the skinned,
//! animated arm and [`morph_cube_glb`] the blend-shape cube shipped next to it (all written by
//! the `generate_sample_assets` example). Everything is generated from code, so the assets have
//! no third-party provenance or license restrictions. [`lod_rock_glb`] (three `_LOD<n>` meshes)
//! and [`smoke_flipbook_png`] (a particle flipbook sheet) exercise level of detail and particles. The animated samples double as test
//! fixtures for skinning, morph targets, vertex colors and every animation interpolation mode.
//! [`physics_yard_glb`] carries its collision in the glTF physics extensions
//! (`OMI_physics_body`, `OMI_physics_shape`), as Godot exports it.

use glam::{Mat4, Quat, Vec2, Vec3};

use crate::error::RenderError;
use crate::glb::{GlbBuilder, GlbChannel, GlbMaterial, GlbNode, PrimitiveAttributes, encode_png};
use crate::gltf_import::{GltfAnimationPath, GltfInterpolation};
use crate::mesh::{MeshData, MorphTarget, SkinVertex, Vertex};

/// Edge length of the generated crate textures.
pub const CRATE_TEXTURE_SIZE: u32 = 256;

/// Deterministic hash noise in `[0, 1)`.
fn hash(x: u32, y: u32, seed: u32) -> f32 {
    let mut h =
        x.wrapping_mul(0x8da6_b343) ^ y.wrapping_mul(0xd816_3841) ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^= h >> 15;
    (h & 0x00ff_ffff) as f32 / 16_777_216.0
}

/// Smooth value noise.
fn value_noise(x: f32, y: f32, seed: u32) -> f32 {
    let (xi, yi) = (x.floor(), y.floor());
    let (fx, fy) = (x - xi, y - yi);
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (x0, y0) = (xi as i32 as u32, yi as i32 as u32);
    let v00 = hash(x0, y0, seed);
    let v10 = hash(x0.wrapping_add(1), y0, seed);
    let v01 = hash(x0, y0.wrapping_add(1), seed);
    let v11 = hash(x0.wrapping_add(1), y0.wrapping_add(1), seed);
    let a = v00 + (v10 - v00) * sx;
    let b = v01 + (v11 - v01) * sx;
    a + (b - a) * sy
}

/// Per-texel crate surface description.
struct CrateTexel {
    height: f32,
    albedo: Vec3,
    roughness: f32,
    metallic: f32,
    occlusion: f32,
}

fn crate_texel(u: f32, v: f32) -> CrateTexel {
    let border = 0.11;
    let bracket = 0.16;
    let edge = u.min(v).min(1.0 - u).min(1.0 - v);
    let in_frame = edge < border;
    let corner = (u < bracket || u > 1.0 - bracket) && (v < bracket || v > 1.0 - bracket);
    // Diagonal brace from bottom-left to top-right.
    let diag = (u - (1.0 - v)).abs() < 0.07 && !in_frame;
    let wood_grain = |x: f32, y: f32, seed: u32| {
        let n = value_noise(x * 6.0, y * 60.0, seed) * 0.6
            + value_noise(x * 20.0, y * 200.0, seed + 1) * 0.4;
        0.75 + 0.25 * n
    };
    if corner {
        // Metal bracket with rivet.
        let cu = if u < 0.5 {
            bracket * 0.5
        } else {
            1.0 - bracket * 0.5
        };
        let cv = if v < 0.5 {
            bracket * 0.5
        } else {
            1.0 - bracket * 0.5
        };
        let d = Vec2::new(u - cu, v - cv).length();
        let rivet = (1.0 - (d / 0.03).min(1.0)).powf(0.5);
        let scratch = value_noise(u * 80.0, v * 80.0, 7);
        return CrateTexel {
            height: 0.9 + 0.1 * rivet,
            albedo: Vec3::new(0.56, 0.57, 0.58) * (0.85 + 0.15 * scratch),
            roughness: 0.3 + 0.25 * scratch,
            metallic: 1.0,
            occlusion: 1.0,
        };
    }
    if in_frame || diag {
        let horizontal = (v < border || v > 1.0 - border) && !diag;
        let (gx, gy) = if horizontal { (v, u) } else { (u, v) };
        let g = wood_grain(gx, gy, if diag { 3 } else { 2 });
        return CrateTexel {
            height: 0.7,
            albedo: Vec3::new(0.42, 0.26, 0.13) * g,
            roughness: 0.62,
            metallic: 0.0,
            occlusion: 1.0,
        };
    }
    // Inner planks (vertical), separated by grooves.
    let planks = 4.0;
    let p = (u - border) / (1.0 - 2.0 * border) * planks;
    let plank = p.floor();
    let f = p - plank;
    let groove = (f.min(1.0 - f) / 0.04).min(1.0);
    let g = wood_grain(u, v + plank * 0.37, 11 + plank as u32);
    let tint = 0.9 + 0.2 * hash(plank as u32, 0, 5);
    CrateTexel {
        height: 0.45 * groove,
        albedo: Vec3::new(0.55, 0.36, 0.18) * g * tint,
        roughness: 0.72,
        metallic: 0.0,
        occlusion: 0.55 + 0.45 * groove,
    }
}

/// The crate's texture set as RGBA8 images: `(base color sRGB, metallic-roughness, normal,
/// occlusion)`.
#[must_use]
pub fn crate_textures(size: u32) -> [Vec<u8>; 4] {
    let size = size.max(4);
    let n = size as usize;
    let texels: Vec<CrateTexel> = (0..n * n)
        .map(|i| {
            let (x, y) = (i % n, i / n);
            crate_texel(
                (x as f32 + 0.5) / size as f32,
                (y as f32 + 0.5) / size as f32,
            )
        })
        .collect();
    let to_srgb = |c: f32| {
        let c = c.clamp(0.0, 1.0);
        let s = if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (s * 255.0).round() as u8
    };
    let unorm = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut base = Vec::with_capacity(n * n * 4);
    let mut mr = Vec::with_capacity(n * n * 4);
    let mut normal = Vec::with_capacity(n * n * 4);
    let mut ao = Vec::with_capacity(n * n * 4);
    let height = |x: i64, y: i64| {
        let x = x.clamp(0, n as i64 - 1) as usize;
        let y = y.clamp(0, n as i64 - 1) as usize;
        texels[y * n + x].height
    };
    let strength = size as f32 / 64.0;
    for (i, t) in texels.iter().enumerate() {
        let (x, y) = ((i % n) as i64, (i / n) as i64);
        base.extend_from_slice(&[
            to_srgb(t.albedo.x),
            to_srgb(t.albedo.y),
            to_srgb(t.albedo.z),
            255,
        ]);
        mr.extend_from_slice(&[255, unorm(t.roughness), unorm(t.metallic), 255]);
        // Tangent space: +X = +u, +Y = image up (-v).
        let dhdx = (height(x + 1, y) - height(x - 1, y)) * 0.5 * strength;
        let dhdy_down = (height(x, y + 1) - height(x, y - 1)) * 0.5 * strength;
        let nrm = Vec3::new(-dhdx, dhdy_down, 1.0).normalize();
        normal.extend_from_slice(&[
            unorm(nrm.x * 0.5 + 0.5),
            unorm(nrm.y * 0.5 + 0.5),
            unorm(nrm.z * 0.5 + 0.5),
            255,
        ]);
        let o = unorm(t.occlusion);
        ao.extend_from_slice(&[o, o, o, 255]);
    }
    [base, mr, normal, ao]
}

/// Builds the sample "textured crate" GLB: a `CrateStack` root node with two crate children
/// sharing one cube mesh and a full PBR texture set (base color, metallic-roughness, normal and
/// occlusion maps).
pub fn crate_glb() -> Result<Vec<u8>, RenderError> {
    let size = CRATE_TEXTURE_SIZE;
    let [base, mr, normal, ao] = crate_textures(size);
    let mut b = GlbBuilder::new();
    let base_tex = b.add_png_image(encode_png(size, size, &base)?);
    let mr_tex = b.add_png_image(encode_png(size, size, &mr)?);
    let normal_tex = b.add_png_image(encode_png(size, size, &normal)?);
    let ao_tex = b.add_png_image(encode_png(size, size, &ao)?);
    let material = b.add_material(GlbMaterial {
        name: "CrateWood".into(),
        base_color: [1.0; 4],
        metallic: 1.0,
        roughness: 1.0,
        base_color_texture: Some(base_tex),
        metallic_roughness_texture: Some(mr_tex),
        normal_texture: Some(normal_tex),
        occlusion_texture: Some(ao_tex),
        ..GlbMaterial::default()
    });
    let mesh = b.add_mesh(
        "Crate",
        &[(
            &MeshData::cube(1.0),
            Some(material),
            PrimitiveAttributes {
                tangents: true,
                ..PrimitiveAttributes::default()
            },
        )],
    );
    let big = b.add_node(GlbNode {
        name: "CrateLarge".into(),
        mesh: Some(mesh),
        translation: [0.0, 0.5, 0.0],
        ..GlbNode::default()
    });
    let small = b.add_node(GlbNode {
        name: "CrateSmall".into(),
        mesh: Some(mesh),
        translation: [0.15, 1.3, 0.1],
        // 30 degrees around +Y.
        rotation: [0.0, 0.258_819, 0.0, 0.965_926],
        scale: [0.6, 0.6, 0.6],
        ..GlbNode::default()
    });
    let root = b.add_node(GlbNode {
        name: "CrateStack".into(),
        children: vec![big, small],
        ..GlbNode::default()
    });
    b.set_scene_roots(vec![root]);
    b.to_glb()
}

/// Height of one bone of the sample arm.
pub const ARM_BONE_LENGTH: f32 = 1.0;
/// Number of bones (joints) of the sample arm.
pub const ARM_BONES: usize = 3;

/// The skinned sample arm mesh: a square column `ARM_BONES` bones tall (bottom at the origin,
/// growing along +Y), with vertex colors fading from orange at the base to blue at the tip.
/// Each vertex is weighted to the bone it lies on, blended half-and-half at the joints.
#[must_use]
pub fn arm_mesh() -> MeshData {
    const HALF: f32 = 0.2;
    const SEGMENTS_PER_BONE: usize = 4;
    let segments = SEGMENTS_PER_BONE * ARM_BONES;
    let height = ARM_BONE_LENGTH * ARM_BONES as f32;
    let color = |y: f32| {
        let t = (y / height).clamp(0.0, 1.0);
        [1.0 - 0.8 * t, 0.45, 0.1 + 0.9 * t, 1.0]
    };
    let skin_at = |y: f32| {
        let pos = y / ARM_BONE_LENGTH;
        let bone = (pos.floor() as usize).min(ARM_BONES - 1);
        let frac = pos - bone as f32;
        // Exactly on an inner joint: shared between the two bones.
        if frac.abs() < 1e-4 && bone > 0 {
            SkinVertex {
                joints: [bone as u16 - 1, bone as u16, 0, 0],
                weights: [0.5, 0.5, 0.0, 0.0],
            }
        } else {
            SkinVertex::single(bone as u16)
        }
    };
    let mut vertices = Vec::new();
    let mut skin = Vec::new();
    let mut indices = Vec::new();
    // Four sides: (normal, tangent direction along the face).
    let sides = [
        (Vec3::Z, Vec3::X),
        (Vec3::X, Vec3::NEG_Z),
        (Vec3::NEG_Z, Vec3::NEG_X),
        (Vec3::NEG_X, Vec3::Z),
    ];
    for (normal, across) in sides {
        let base = vertices.len() as u32;
        for row in 0..=segments {
            let y = height * row as f32 / segments as f32;
            for col in 0..2 {
                let side = if col == 0 { -1.0 } else { 1.0 };
                let p = normal * HALF + across * HALF * side + Vec3::Y * y;
                let mut v = Vertex::new(p, normal, Vec2::new(col as f32, 1.0 - y / height));
                v.color = color(y);
                vertices.push(v);
                skin.push(skin_at(y));
            }
        }
        for row in 0..segments as u32 {
            let a = base + row * 2;
            indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    }
    // Caps.
    for (y, normal) in [(0.0, Vec3::NEG_Y), (height, Vec3::Y)] {
        let base = vertices.len() as u32;
        for (x, z) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let mut v = Vertex::new(
                Vec3::new(x * HALF, y, z * HALF),
                normal,
                Vec2::new((x + 1.0) * 0.5, (z + 1.0) * 0.5),
            );
            v.color = color(y);
            vertices.push(v);
            skin.push(skin_at(y));
        }
        if normal.y > 0.0 {
            indices.extend_from_slice(&[base, base + 2, base + 1, base, base + 3, base + 2]);
        } else {
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }
    let mut mesh = MeshData::new(vertices, indices);
    mesh.generate_tangents();
    mesh.skin = Some(skin);
    mesh
}

/// Node indices of [`rigged_arm_glb`]: the three bones (base first), the skinned mesh node
/// and the root.
pub const ARM_NODES: ([usize; ARM_BONES], usize, usize) = ([2, 1, 0], 3, 4);

fn rotation_z_keys(angles_deg: &[f32]) -> Vec<f32> {
    angles_deg
        .iter()
        .flat_map(|a| Quat::from_rotation_z(a.to_radians()).to_array())
        .collect()
}

/// Builds the sample "rigged arm" GLB: a three-bone column (`Bone0` → `Bone1` → `Bone2`,
/// one unit apart along +Y) skinning the [`arm_mesh`], under an `Arm` root. Clips:
///
/// * `wave` (2 s, LINEAR): `Bone1` and `Bone2` rotate about Z, 0° → 45° → 0°, and `Bone2`
///   scales with STEP keys.
/// * `bend` (1 s, CUBICSPLINE): `Bone1` bends to 90° and back.
/// * `walk` (1 s, LINEAR): `Bone0` travels 2 units along +Z (a root-motion clip), bobbing.
pub fn rigged_arm_glb() -> Result<Vec<u8>, RenderError> {
    let mut b = GlbBuilder::new();
    let material = b.add_material(GlbMaterial {
        name: "ArmPaint".into(),
        roughness: 0.6,
        ..GlbMaterial::default()
    });
    let mesh = b.add_mesh(
        "ArmMesh",
        &[(
            &arm_mesh(),
            Some(material),
            PrimitiveAttributes {
                tangents: true,
                ..PrimitiveAttributes::default()
            },
        )],
    );
    let bone2 = b.add_node(GlbNode {
        name: "Bone2".into(),
        translation: [0.0, ARM_BONE_LENGTH, 0.0],
        ..GlbNode::default()
    });
    let bone1 = b.add_node(GlbNode {
        name: "Bone1".into(),
        translation: [0.0, ARM_BONE_LENGTH, 0.0],
        children: vec![bone2],
        ..GlbNode::default()
    });
    let bone0 = b.add_node(GlbNode {
        name: "Bone0".into(),
        children: vec![bone1],
        ..GlbNode::default()
    });
    let joints = [bone0, bone1, bone2];
    let binds: Vec<Mat4> = (0..ARM_BONES)
        .map(|i| Mat4::from_translation(Vec3::new(0.0, -ARM_BONE_LENGTH * i as f32, 0.0)))
        .collect();
    let skin = b.add_skin(&joints, &binds);
    let mesh_node = b.add_node(GlbNode {
        name: "ArmMesh".into(),
        mesh: Some(mesh),
        skin: Some(skin),
        ..GlbNode::default()
    });
    let root = b.add_node(GlbNode {
        name: "Arm".into(),
        children: vec![bone0, mesh_node],
        ..GlbNode::default()
    });
    debug_assert_eq!((joints, mesh_node, root), ARM_NODES);
    b.set_scene_roots(vec![root]);

    let linear = GltfInterpolation::Linear;
    b.add_animation(
        "wave",
        &[
            GlbChannel {
                node: bone1,
                path: GltfAnimationPath::Rotation,
                interpolation: linear,
                times: vec![0.0, 1.0, 2.0],
                values: rotation_z_keys(&[0.0, 45.0, 0.0]),
            },
            GlbChannel {
                node: bone2,
                path: GltfAnimationPath::Rotation,
                interpolation: linear,
                times: vec![0.0, 1.0, 2.0],
                values: rotation_z_keys(&[0.0, 45.0, 0.0]),
            },
            GlbChannel {
                node: bone2,
                path: GltfAnimationPath::Scale,
                interpolation: GltfInterpolation::Step,
                times: vec![0.0, 1.0],
                values: vec![1.0, 1.0, 1.0, 1.2, 1.2, 1.2],
            },
        ],
    );
    // Cubic spline: (in-tangent, value, out-tangent) per key; zero tangents ease in and out.
    let zero = [0.0; 4];
    let bend: Vec<f32> = [0.0f32, 90.0, 0.0]
        .iter()
        .flat_map(|a| {
            let q = Quat::from_rotation_z(a.to_radians()).to_array();
            [zero, q, zero].into_iter().flatten()
        })
        .collect();
    b.add_animation(
        "bend",
        &[GlbChannel {
            node: bone1,
            path: GltfAnimationPath::Rotation,
            interpolation: GltfInterpolation::CubicSpline,
            times: vec![0.0, 0.5, 1.0],
            values: bend,
        }],
    );
    b.add_animation(
        "walk",
        &[GlbChannel {
            node: bone0,
            path: GltfAnimationPath::Translation,
            interpolation: linear,
            times: vec![0.0, 0.5, 1.0],
            values: vec![0.0, 0.0, 0.0, 0.0, 0.1, 1.0, 0.0, 0.0, 2.0],
        }],
    );
    b.to_glb()
}

/// The sample blend-shape cube: a unit cube with two morph targets, `inflate` (every face
/// pushed 0.25 outwards along its normal) and `stretch` (the top face raised by 0.5).
#[must_use]
pub fn morph_cube_mesh() -> MeshData {
    let mut mesh = MeshData::cube(1.0);
    let inflate = MorphTarget {
        positions: mesh
            .vertices
            .iter()
            .map(|v| (Vec3::from(v.normal) * 0.25).to_array())
            .collect(),
        normals: Vec::new(),
    };
    let stretch = MorphTarget {
        positions: mesh
            .vertices
            .iter()
            .map(|v| {
                if v.position[1] > 0.0 {
                    [0.0, 0.5, 0.0]
                } else {
                    [0.0; 3]
                }
            })
            .collect(),
        normals: Vec::new(),
    };
    for v in &mut mesh.vertices {
        v.color = [0.3, 0.8, 0.4, 1.0];
    }
    mesh.morph_targets = vec![inflate, stretch];
    mesh
}

/// Builds the sample "morph cube" GLB: one `MorphCube` node with [`morph_cube_mesh`] and a
/// `pulse` clip (1 s, LINEAR weights 0,0 → 1,0.5 → 0,0).
pub fn morph_cube_glb() -> Result<Vec<u8>, RenderError> {
    let mut b = GlbBuilder::new();
    let material = b.add_material(GlbMaterial {
        name: "Jelly".into(),
        roughness: 0.3,
        ..GlbMaterial::default()
    });
    let mesh = b.add_mesh(
        "MorphCube",
        &[(
            &morph_cube_mesh(),
            Some(material),
            PrimitiveAttributes::default(),
        )],
    );
    let node = b.add_node(GlbNode {
        name: "MorphCube".into(),
        mesh: Some(mesh),
        weights: vec![0.0, 0.0],
        ..GlbNode::default()
    });
    b.set_scene_roots(vec![node]);
    b.add_animation(
        "pulse",
        &[GlbChannel {
            node,
            path: GltfAnimationPath::Weights,
            interpolation: GltfInterpolation::Linear,
            times: vec![0.0, 0.5, 1.0],
            values: vec![0.0, 0.0, 1.0, 0.5, 0.0, 0.0],
        }],
    );
    b.to_glb()
}

/// Number of detail levels of the sample LOD rock.
pub const LOD_ROCK_LEVELS: usize = 3;

/// Builds the sample level-of-detail rock GLB: a `Rock` root with children `Rock_LOD0`,
/// `Rock_LOD1` and `Rock_LOD2`, lumpy spheres of decreasing tessellation tinted red, green and
/// blue (so the level drawn is obvious in screenshots and tests). The runtime turns the three
/// siblings into one entity with a `Lod` component.
pub fn lod_rock_glb() -> Result<Vec<u8>, RenderError> {
    let mut b = GlbBuilder::new();
    let levels: [(&str, u32, u32, [f32; 4]); LOD_ROCK_LEVELS] = [
        ("Rock_LOD0", 48, 24, [0.85, 0.3, 0.25, 1.0]),
        ("Rock_LOD1", 16, 8, [0.3, 0.8, 0.3, 1.0]),
        ("Rock_LOD2", 6, 4, [0.3, 0.45, 0.9, 1.0]),
    ];
    let mut children = Vec::with_capacity(levels.len());
    for (name, sectors, stacks, color) in levels {
        let material = b.add_material(GlbMaterial {
            name: format!("{name}_Material"),
            base_color: color,
            roughness: 0.85,
            ..GlbMaterial::default()
        });
        let mesh = b.add_mesh(
            name,
            &[(
                &rock_mesh(sectors, stacks),
                Some(material),
                PrimitiveAttributes::default(),
            )],
        );
        children.push(b.add_node(GlbNode {
            name: name.into(),
            mesh: Some(mesh),
            ..GlbNode::default()
        }));
    }
    let root = b.add_node(GlbNode {
        name: "Rock".into(),
        children,
        translation: [0.0, 0.5, 0.0],
        ..GlbNode::default()
    });
    b.set_scene_roots(vec![root]);
    b.to_glb()
}

/// A unit-ish sphere displaced by value noise (the same lumps at every tessellation, so the
/// levels line up) with recomputed normals.
fn rock_mesh(sectors: u32, stacks: u32) -> MeshData {
    let mut mesh = MeshData::uv_sphere(0.5, sectors, stacks);
    for v in &mut mesh.vertices {
        let p = Vec3::from(v.position);
        let n = p.normalize_or(Vec3::Y);
        let lump = value_noise(n.x * 2.5 + 7.0, n.y * 2.5 + n.z * 1.7 + 3.0, 11);
        v.position = (n * (0.42 + 0.16 * lump)).to_array();
    }
    mesh.generate_smooth_normals();
    mesh
}

/// Edge length of one frame of the sample smoke flipbook.
pub const SMOKE_FRAME_SIZE: u32 = 64;
/// Columns and rows of the sample smoke flipbook.
pub const SMOKE_FLIPBOOK_GRID: u32 = 4;

/// RGBA8 pixels of the sample smoke flipbook: a `SMOKE_FLIPBOOK_GRID`² sheet of
/// `SMOKE_FRAME_SIZE` frames showing a soft, noisy puff that billows out and thins over the
/// animation (white, so emitters tint it with their colour). Frames are row-major from the top
/// left, as particle flipbooks expect.
#[must_use]
pub fn smoke_flipbook_pixels() -> (u32, u32, Vec<u8>) {
    let frame = SMOKE_FRAME_SIZE;
    let grid = SMOKE_FLIPBOOK_GRID;
    let size = frame * grid;
    let frames = (grid * grid) as f32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let index = (y / frame) * grid + x / frame;
            let t = index as f32 / (frames - 1.0);
            let u = (x % frame) as f32 / frame as f32 * 2.0 - 1.0;
            let v = (y % frame) as f32 / frame as f32 * 2.0 - 1.0;
            let radius = 0.55 + 0.35 * t;
            let swirl = value_noise(u * 3.0 + t * 2.0, v * 3.0 - t * 1.5, 5);
            let detail = value_noise(u * 7.0 - t, v * 7.0 + t * 3.0, 9);
            let d = (u * u + v * v).sqrt() / radius + (swirl - 0.5) * 0.45;
            let body = (1.0 - d).clamp(0.0, 1.0);
            let density = body * body * (3.0 - 2.0 * body) * (0.65 + 0.35 * detail);
            let alpha = density * (1.0 - 0.6 * t);
            let shade = 0.78 + 0.22 * detail;
            let i = ((y * size + x) * 4) as usize;
            rgba[i] = (shade * 255.0) as u8;
            rgba[i + 1] = (shade * 255.0) as u8;
            rgba[i + 2] = (shade * 255.0) as u8;
            rgba[i + 3] = (alpha.clamp(0.0, 1.0) * 255.0) as u8;
        }
    }
    (size, size, rgba)
}

/// The sample smoke flipbook ([`smoke_flipbook_pixels`]) encoded as PNG.
pub fn smoke_flipbook_png() -> Result<Vec<u8>, RenderError> {
    let (w, h, rgba) = smoke_flipbook_pixels();
    encode_png(w, h, &rgba)
}

/// Node names of [`physics_yard_glb`], in node order.
pub const YARD_NODES: [&str; 6] = [
    "GroundVisual",
    "GroundCollider",
    "Terrain",
    "CrateCollider",
    "Crate",
    "Zone",
];

/// A yard whose collision comes from the glTF physics extensions: a static `Terrain` drawn by
/// a 10 m plane (`GroundVisual`) but colliding with a separate 40 m collision plane that no
/// node draws (`GroundCollider`, a trimesh shape of mesh 1); a dynamic 2 kg `Crate` at
/// (12, 3, 0) whose `CrateCollider` child is the convex hull of a unit cube (mesh 2); and a
/// 2 m trigger box `Zone` at (-5, 1, 0). Node order is [`YARD_NODES`].
pub fn physics_yard_glb() -> Result<Vec<u8>, RenderError> {
    use gltf::json::Value;
    let obj = |s: &str| -> Result<Value, RenderError> {
        gltf::json::deserialize::from_str(s).map_err(|e| RenderError::Gltf(e.to_string()))
    };
    let mut b = GlbBuilder::new();
    let attrs = PrimitiveAttributes::default();
    let visual = b.add_mesh(
        "GroundVisual",
        &[(&MeshData::plane(Vec2::splat(10.0), 1), None, attrs)],
    );
    b.add_mesh(
        "GroundCollision",
        &[(&MeshData::plane(Vec2::splat(40.0), 1), None, attrs)],
    );
    b.add_mesh("CrateCollision", &[(&MeshData::cube(1.0), None, attrs)]);
    let ground_visual = b.add_node(GlbNode {
        name: "GroundVisual".into(),
        mesh: Some(visual),
        ..GlbNode::default()
    });
    let ground_collider = b.add_node(GlbNode {
        name: "GroundCollider".into(),
        ..GlbNode::default()
    });
    let terrain = b.add_node(GlbNode {
        name: "Terrain".into(),
        children: vec![ground_visual, ground_collider],
        ..GlbNode::default()
    });
    let crate_collider = b.add_node(GlbNode {
        name: "CrateCollider".into(),
        ..GlbNode::default()
    });
    let crate_body = b.add_node(GlbNode {
        name: "Crate".into(),
        translation: [12.0, 3.0, 0.0],
        children: vec![crate_collider],
        ..GlbNode::default()
    });
    let zone = b.add_node(GlbNode {
        name: "Zone".into(),
        translation: [-5.0, 1.0, 0.0],
        ..GlbNode::default()
    });
    b.set_scene_roots(vec![terrain, crate_body, zone]);
    b.add_extension(
        "OMI_physics_shape",
        obj(r#"{"shapes": [
            {"type": "trimesh", "trimesh": {"mesh": 1}},
            {"type": "convex", "convex": {"mesh": 2}},
            {"type": "box", "box": {"size": [2, 2, 2]}}
        ]}"#)?,
    );
    let body = "OMI_physics_body";
    b.add_node_extension(terrain, body, obj(r#"{"motion": {"type": "static"}}"#)?);
    b.add_node_extension(ground_collider, body, obj(r#"{"collider": {"shape": 0}}"#)?);
    b.add_node_extension(
        crate_body,
        body,
        obj(r#"{"motion": {"type": "dynamic", "mass": 2.0}}"#)?,
    );
    b.add_node_extension(crate_collider, body, obj(r#"{"collider": {"shape": 1}}"#)?);
    b.add_node_extension(zone, body, obj(r#"{"trigger": {"shape": 2}}"#)?);
    b.to_glb()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gltf_import::parse_gltf;

    #[test]
    fn crate_textures_are_sane() {
        let [base, mr, normal, ao] = crate_textures(64);
        for t in [&base, &mr, &normal, &ao] {
            assert_eq!(t.len(), 64 * 64 * 4);
        }
        // Normals point outwards (blue channel dominant) everywhere.
        assert!(normal.chunks(4).all(|p| p[2] >= 128));
        // Metal corners exist.
        assert!(mr.chunks(4).any(|p| p[2] == 255));
        assert!(mr.chunks(4).any(|p| p[2] == 0));
    }

    #[test]
    fn crate_glb_imports() {
        let glb = crate_glb().unwrap();
        let scene = parse_gltf(&glb, &|_| None).unwrap();
        assert_eq!(scene.nodes.len(), 3);
        assert_eq!(scene.nodes[2].name, "CrateStack");
        assert_eq!(scene.nodes[0].parent, Some(2));
        assert_eq!(scene.nodes[1].parent, Some(2));
        assert_eq!(scene.textures.len(), 4);
        let m = &scene.materials[0];
        assert!(m.base_color_texture.is_some() && m.normal_texture.is_some());
        assert!(m.occlusion_texture.is_some() && m.metallic_roughness_texture.is_some());
    }

    #[test]
    fn shipped_sample_matches_generator() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../projects/sandbox/assets/models/textured_crate.glb"
        );
        let shipped = std::fs::read(path).expect(
            "sandbox crate model missing: run `cargo run -p ember-renderer --example generate_sample_assets`",
        );
        assert_eq!(shipped, crate_glb().unwrap(), "regenerate the sample asset");
        let smoke = format!(
            "{}/../../projects/sandbox/assets/textures/smoke_flipbook.png",
            env!("CARGO_MANIFEST_DIR")
        );
        assert_eq!(
            std::fs::read(&smoke)
                .expect("sandbox smoke flipbook missing: run generate_sample_assets"),
            smoke_flipbook_png().unwrap(),
            "regenerate smoke_flipbook.png"
        );
        for (name, generated) in [
            ("rigged_arm.glb", rigged_arm_glb().unwrap()),
            ("morph_cube.glb", morph_cube_glb().unwrap()),
            ("lod_rock.glb", lod_rock_glb().unwrap()),
        ] {
            let path = format!(
                "{}/../../projects/sandbox/assets/models/{name}",
                env!("CARGO_MANIFEST_DIR")
            );
            let shipped = std::fs::read(&path).expect(
                "sandbox animated model missing: run `cargo run -p ember-renderer --example generate_sample_assets`",
            );
            assert_same_model(&shipped, &generated, name);
        }
    }

    /// The shipped model is the generated one. Bytes may differ in the last bit of a
    /// float: the generators call `sin`/`cos`, which the C libraries of Windows and macOS
    /// round differently from Linux (where the assets are generated). Anything beyond
    /// that rounding means the asset needs regenerating.
    fn assert_same_model(shipped: &[u8], generated: &[u8], name: &str) {
        if shipped == generated {
            return;
        }
        let a = parse_gltf(shipped, &|_| None).unwrap();
        let b = parse_gltf(generated, &|_| None).unwrap();
        let names = |s: &crate::gltf_import::GltfScene| {
            s.nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(names(&a), names(&b), "regenerate {name}");
        assert_eq!(a.meshes.len(), b.meshes.len(), "regenerate {name}");
        let close = |x: &[f32], y: &[f32]| x.iter().zip(y).all(|(p, q)| (p - q).abs() <= 1e-4);
        for (ma, mb) in a.meshes.iter().zip(&b.meshes) {
            assert_eq!(ma.len(), mb.len(), "regenerate {name}");
            for (pa, pb) in ma.iter().zip(mb) {
                let (va, vb) = (&pa.mesh.vertices, &pb.mesh.vertices);
                assert_eq!(pa.mesh.indices, pb.mesh.indices, "regenerate {name}");
                assert_eq!(va.len(), vb.len(), "regenerate {name}");
                for (x, y) in va.iter().zip(vb) {
                    assert!(
                        close(&x.position, &y.position)
                            && close(&x.normal, &y.normal)
                            && close(&x.uv, &y.uv)
                            && close(&x.tangent, &y.tangent)
                            && close(&x.color, &y.color),
                        "regenerate {name}: {x:?} vs {y:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn lod_rock_has_three_named_levels() {
        let glb = lod_rock_glb().unwrap();
        let scene = parse_gltf(&glb, &|_| None).unwrap();
        let names: Vec<&str> = scene.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Rock_LOD0", "Rock_LOD1", "Rock_LOD2", "Rock"]);
        assert!(scene.nodes[..3].iter().all(|n| n.parent == Some(3)));
        let counts: Vec<usize> = scene
            .meshes
            .iter()
            .map(|m| m[0].mesh.vertices.len())
            .collect();
        assert!(counts[0] > counts[1] && counts[1] > counts[2], "{counts:?}");
        for m in &scene.meshes {
            m[0].mesh.validate().unwrap();
        }
    }

    #[test]
    fn smoke_flipbook_thins_out() {
        let (w, h, rgba) = smoke_flipbook_pixels();
        assert_eq!((w, h), (256, 256));
        assert_eq!(rgba.len(), 256 * 256 * 4);
        let peak_alpha = |fx: u32, fy: u32| -> u8 {
            let mut peak = 0u8;
            for y in fy * SMOKE_FRAME_SIZE..(fy + 1) * SMOKE_FRAME_SIZE {
                for x in fx * SMOKE_FRAME_SIZE..(fx + 1) * SMOKE_FRAME_SIZE {
                    peak = peak.max(rgba[((y * w + x) * 4 + 3) as usize]);
                }
            }
            peak
        };
        assert!(
            peak_alpha(0, 0) > peak_alpha(3, 3),
            "the last frame is thinner"
        );
        // Frame borders are transparent so frames never bleed into each other.
        assert_eq!(rgba[3], 0);
        assert!(!smoke_flipbook_png().unwrap().is_empty());
    }

    #[test]
    fn arm_mesh_is_valid_and_weighted() {
        let mesh = arm_mesh();
        mesh.validate().unwrap();
        let skin = mesh.skin.as_ref().unwrap();
        for (v, s) in mesh.vertices.iter().zip(skin) {
            let total: f32 = s.weights.iter().sum();
            assert!((total - 1.0).abs() < 1e-6);
            let expected = (v.position[1] / ARM_BONE_LENGTH).floor().min(2.0) as u16;
            assert!(s.joints.contains(&expected));
        }
        assert!(mesh.vertices[0].color != mesh.vertices.last().unwrap().color);
        let (boxes, unbound) = mesh.joint_bounds();
        assert_eq!(boxes.len(), ARM_BONES);
        assert!(unbound.is_none());
        morph_cube_mesh().validate().unwrap();
    }
}

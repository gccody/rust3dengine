//! Procedurally generated sample assets.
//!
//! [`crate_glb`] builds the textured crate model shipped as
//! `projects/sandbox/assets/models/textured_crate.glb` (written by the
//! `generate_sample_assets` example). Everything is generated from code, so the asset has no
//! third-party provenance or license restrictions.

use glam::{Vec2, Vec3};

use crate::error::RenderError;
use crate::glb::{GlbBuilder, GlbMaterial, GlbNode, PrimitiveAttributes, encode_png};
use crate::mesh::MeshData;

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
    }
}

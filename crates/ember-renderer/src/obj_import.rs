//! Wavefront OBJ models (with their MTL materials and textures) converted to glTF binary.
//!
//! OBJ is still what many asset stores, scanners and older tools hand out, but the engine's
//! whole model pipeline (levels of detail, material extraction, previews, physics meshes,
//! bundles) works on glTF. Rather than teaching every step a second format, an OBJ is
//! converted once, when it is imported: each object or group becomes a node with one
//! primitive per material, MTL materials become PBR materials, and their textures are
//! embedded. The result is an ordinary `.glb` the rest of the engine already understands.
//!
//! MTL is a Phong-era format, so the material translation is an approximation: `Kd` (and
//! `map_Kd`) become the base colour, `d`/`Tr` the opacity (blended below 1), `Ns` the
//! roughness (`sqrt(2 / (Ns + 2))`, the usual Blinn-Phong to GGX mapping) unless the PBR
//! extension's `Pr` gives one, `Pm` the metalness, `Ke`/`map_Ke` the emission and `norm`
//! (or a `bump` map that holds a normal map, not a height map) the normal map. Texture
//! options (`-bm 0.5 file.png`) are skipped; files are read through a callback, so the
//! caller decides which files may be read (the importer keeps them inside the model's
//! folder).

use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;

use crate::error::RenderError;
use crate::glb::{GlbBuilder, GlbMaterial, GlbNode, PrimitiveAttributes};
use crate::mesh::{MeshData, Vertex};

/// Largest `.mtl` file read.
pub const MAX_MTL_BYTES: usize = 16 * 1024 * 1024;
/// Largest texture file embedded.
pub const MAX_TEXTURE_BYTES: usize = 256 * 1024 * 1024;
/// Most vertices of one converted model (positions after splitting by UV and normal).
pub const MAX_VERTICES: usize = 50_000_000;

/// What converting an OBJ gave.
#[derive(Debug, Default)]
pub struct ObjConversion {
    /// The model as glTF binary.
    pub glb: Vec<u8>,
    /// Material libraries and textures that were read, as the files name them.
    pub files: Vec<String>,
    /// Problems that did not stop the conversion (missing files, skipped maps).
    pub warnings: Vec<String>,
    /// Meshes (objects and groups) written.
    pub meshes: usize,
    /// Materials written.
    pub materials: usize,
}

/// Reads a file the OBJ or MTL refers to (a relative path as written in the file).
pub type ReadFile<'a> = dyn FnMut(&str) -> Result<Vec<u8>, String> + 'a;

/// Converts an OBJ document to glTF binary (see the module docs). `read` returns the bytes
/// of the material libraries and textures it names.
///
/// # Errors
/// The OBJ cannot be parsed or has no faces.
pub fn obj_to_glb(obj: &[u8], read: &mut ReadFile<'_>) -> Result<ObjConversion, RenderError> {
    let mut out = ObjConversion::default();
    // Material libraries are read up front: the parser's loader cannot call back out.
    let mut libraries: HashMap<String, Vec<u8>> = HashMap::new();
    for line in obj.split(|b| *b == b'\n') {
        let line = String::from_utf8_lossy(line);
        let line = line.trim();
        let Some(("mtllib", name)) = line.split_once(' ') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || libraries.contains_key(name) {
            continue;
        }
        match read(name) {
            Ok(bytes) if bytes.len() <= MAX_MTL_BYTES => {
                out.files.push(name.to_string());
                libraries.insert(name.to_string(), bytes);
            }
            Ok(_) => out.warnings.push(format!("{name}: too large, skipped")),
            Err(e) => out.warnings.push(format!("{name}: {e}")),
        }
    }
    let options = tobj::LoadOptions {
        single_index: true,
        triangulate: true,
        ignore_points: true,
        ignore_lines: true,
    };
    let (models, materials) = tobj::load_obj_buf(&mut Cursor::new(obj), &options, |path| {
        let bytes = path
            .to_str()
            .and_then(|p| libraries.get(p))
            .ok_or(tobj::LoadError::OpenFileFailed)?;
        tobj::load_mtl_buf(&mut Cursor::new(bytes))
    })
    .map_err(|e| RenderError::InvalidInput(format!("OBJ: {e}")))?;
    let materials = materials.unwrap_or_else(|e| {
        if !libraries.is_empty() {
            out.warnings.push(format!("materials not read: {e}"));
        }
        Vec::new()
    });

    let mut builder = GlbBuilder::new();
    let mut textures: HashMap<String, Option<usize>> = HashMap::new();
    let mut material_index: HashMap<usize, usize> = HashMap::new();
    let mut roots = Vec::new();
    let mut vertices_total = 0usize;
    // Consecutive models of the same name are one object split by material: one node with
    // a primitive per material.
    let mut i = 0;
    while i < models.len() {
        let name = models[i].name.clone();
        let mut j = i;
        let mut primitives: Vec<(MeshData, Option<usize>, PrimitiveAttributes)> = Vec::new();
        while j < models.len() && models[j].name == name {
            let mesh = &models[j].mesh;
            j += 1;
            let Some(data) = mesh_data(mesh) else {
                continue;
            };
            vertices_total += data.vertices.len();
            if vertices_total > MAX_VERTICES {
                return Err(RenderError::LimitExceeded(format!(
                    "OBJ has more than {MAX_VERTICES} vertices"
                )));
            }
            let material = mesh
                .material_id
                .and_then(|m| materials.get(m).map(|x| (m, x)))
                .map(|(m, mtl)| match material_index.get(&m) {
                    Some(&index) => index,
                    None => {
                        let gm = convert_material(mtl, &mut builder, &mut textures, read, &mut out);
                        let index = builder.add_material(gm);
                        material_index.insert(m, index);
                        index
                    }
                });
            let attrs = PrimitiveAttributes {
                normals: true,
                tangents: false,
                uvs: !mesh.texcoords.is_empty(),
                indices: true,
            };
            primitives.push((data, material, attrs));
        }
        i = j;
        if primitives.is_empty() {
            continue;
        }
        let refs: Vec<(&MeshData, Option<usize>, PrimitiveAttributes)> =
            primitives.iter().map(|(m, mat, a)| (m, *mat, *a)).collect();
        let node_name = if name.is_empty() || name == "unnamed_object" {
            format!("mesh{}", roots.len())
        } else {
            name
        };
        let mesh = builder.add_mesh(&node_name, &refs);
        roots.push(builder.add_node(GlbNode {
            name: node_name,
            mesh: Some(mesh),
            ..GlbNode::default()
        }));
    }
    if roots.is_empty() {
        return Err(RenderError::InvalidInput("the OBJ has no faces".into()));
    }
    out.meshes = roots.len();
    out.materials = material_index.len();
    builder.set_scene_roots(roots);
    out.glb = builder.to_glb()?;
    Ok(out)
}

/// The triangles of one parsed OBJ mesh (`None` when it has none). Missing normals are
/// generated smooth; texture coordinates are flipped to glTF's top-left origin.
fn mesh_data(mesh: &tobj::Mesh) -> Option<MeshData> {
    let count = mesh.positions.len() / 3;
    if count == 0 || mesh.indices.len() < 3 {
        return None;
    }
    let has_normals = mesh.normals.len() == count * 3;
    let has_uvs = mesh.texcoords.len() == count * 2;
    let has_colors = mesh.vertex_color.len() == count * 3;
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    let vertices: Vec<Vertex> = (0..count)
        .map(|v| {
            let p = |a: &[f32], n: usize, k: usize| finite(a[v * n + k]);
            Vertex {
                position: [
                    p(&mesh.positions, 3, 0),
                    p(&mesh.positions, 3, 1),
                    p(&mesh.positions, 3, 2),
                ],
                normal: if has_normals {
                    [
                        p(&mesh.normals, 3, 0),
                        p(&mesh.normals, 3, 1),
                        p(&mesh.normals, 3, 2),
                    ]
                } else {
                    [0.0; 3]
                },
                uv: if has_uvs {
                    [p(&mesh.texcoords, 2, 0), 1.0 - p(&mesh.texcoords, 2, 1)]
                } else {
                    [0.0; 2]
                },
                color: if has_colors {
                    [
                        p(&mesh.vertex_color, 3, 0),
                        p(&mesh.vertex_color, 3, 1),
                        p(&mesh.vertex_color, 3, 2),
                        1.0,
                    ]
                } else {
                    [1.0; 4]
                },
                ..Vertex::default()
            }
        })
        .collect();
    let indices: Vec<u32> = mesh
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|t| t.iter().all(|&i| (i as usize) < count))
        .flatten()
        .copied()
        .collect();
    if indices.is_empty() {
        return None;
    }
    let mut data = MeshData::new(vertices, indices);
    let normals_ok = has_normals
        && data
            .vertices
            .iter()
            .all(|v| glam::Vec3::from(v.normal).length_squared() > 1e-12);
    if normals_ok {
        for v in &mut data.vertices {
            v.normal = glam::Vec3::from(v.normal).normalize().to_array();
        }
    } else {
        data.generate_smooth_normals();
    }
    Some(data)
}

/// A float parameter of the MTL PBR extension (`Pr`, `Pm`) kept by the parser as text.
fn pbr_param(mtl: &tobj::Material, key: &str) -> Option<f32> {
    mtl.unknown_param
        .get(key)
        .and_then(|v| v.split_whitespace().next()?.parse::<f32>().ok())
        .filter(|v| v.is_finite())
}

/// A texture statement's file: the last word (options such as `-bm 0.5` come first) unless
/// the whole text names the file.
fn texture_file(spec: &str, read: &mut ReadFile<'_>) -> Result<(String, Vec<u8>), String> {
    let spec = spec.trim();
    let mut candidates = vec![spec.to_string()];
    if let Some(last) = spec.split_whitespace().last()
        && last != spec
    {
        candidates.push(last.to_string());
    }
    let mut error = String::from("not found");
    for c in candidates {
        // Windows exports write backslashes.
        let c = c.replace('\\', "/");
        match read(&c) {
            Ok(bytes) if bytes.len() <= MAX_TEXTURE_BYTES => return Ok((c, bytes)),
            Ok(_) => return Err(format!("{c}: too large")),
            Err(e) => error = format!("{c}: {e}"),
        }
    }
    Err(error)
}

/// The embedded texture for a texture statement (read, converted to PNG unless it already
/// is PNG or JPEG, and added once per file). `check` can refuse the decoded image.
fn texture(
    spec: &str,
    builder: &mut GlbBuilder,
    textures: &mut HashMap<String, Option<usize>>,
    read: &mut ReadFile<'_>,
    out: &mut ObjConversion,
    check: Option<fn(&image::RgbaImage) -> bool>,
) -> Option<usize> {
    let key = format!("{spec}#{}", check.is_some());
    if let Some(t) = textures.get(&key) {
        return *t;
    }
    let result = (|| -> Result<usize, String> {
        let (name, bytes) = texture_file(spec, read)?;
        if !out.files.contains(&name) {
            out.files.push(name.clone());
        }
        let format = image::guess_format(&bytes).map_err(|e| format!("{name}: {e}"))?;
        let decoded = || image::load_from_memory(&bytes).map_err(|e| format!("{name}: {e}"));
        if let Some(check) = check
            && !check(&decoded()?.to_rgba8())
        {
            return Err(format!("{name}: not a normal map (a height map?), skipped"));
        }
        Ok(match format {
            image::ImageFormat::Png => builder.add_image(&bytes, "image/png"),
            image::ImageFormat::Jpeg => builder.add_image(&bytes, "image/jpeg"),
            _ => {
                let rgba = decoded()?.to_rgba8();
                let png = crate::glb::encode_png(rgba.width(), rgba.height(), rgba.as_raw())
                    .map_err(|e| format!("{name}: {e}"))?;
                builder.add_png_image(png)
            }
        })
    })();
    let t = match result {
        Ok(t) => Some(t),
        Err(e) => {
            out.warnings.push(e);
            None
        }
    };
    textures.insert(key, t);
    t
}

/// Whether an image looks like a tangent-space normal map (bluish: z points out of the
/// surface) rather than a grey height map.
fn looks_like_normal_map(image: &image::RgbaImage) -> bool {
    let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
    for p in image
        .pixels()
        .step_by(((image.width() * image.height()) / 4096).max(1) as usize)
    {
        r += u64::from(p[0]);
        g += u64::from(p[1]);
        b += u64::from(p[2]);
        n += 1;
    }
    n > 0 && b > r + n * 20 && b > g + n * 20 && b > n * 160
}

/// The PBR material for an MTL material (see the module docs).
fn convert_material(
    mtl: &tobj::Material,
    builder: &mut GlbBuilder,
    textures: &mut HashMap<String, Option<usize>>,
    read: &mut ReadFile<'_>,
    out: &mut ObjConversion,
) -> GlbMaterial {
    let unit = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let kd = mtl.diffuse.unwrap_or([0.8; 3]).map(unit);
    let opacity = mtl
        .dissolve
        .or_else(|| pbr_param(mtl, "Tr").map(|t| 1.0 - t))
        .map_or(1.0, unit);
    let roughness = pbr_param(mtl, "Pr").map(unit).unwrap_or_else(|| {
        let ns = mtl
            .shininess
            .filter(|s| s.is_finite())
            .unwrap_or(32.0)
            .max(0.0);
        unit((2.0 / (ns + 2.0)).sqrt())
    });
    let metallic = pbr_param(mtl, "Pm").map_or(0.0, unit);
    let emissive = mtl
        .emissive
        .or_else(|| {
            let v: Vec<f32> = mtl
                .unknown_param
                .get("Ke")?
                .split_whitespace()
                .filter_map(|x| x.parse().ok())
                .collect();
            (v.len() == 3).then(|| [v[0], v[1], v[2]])
        })
        .unwrap_or([0.0; 3])
        .map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let mut tex = |spec: Option<&String>, check| {
        spec.and_then(|s| texture(s, builder, textures, read, out, check))
    };
    let base_color_texture = tex(mtl.diffuse_texture.as_ref(), None);
    let normal_texture = match mtl.unknown_param.get("norm") {
        Some(norm) => tex(Some(norm), None),
        None => tex(
            mtl.normal_texture.as_ref(),
            Some(looks_like_normal_map as fn(&image::RgbaImage) -> bool),
        ),
    };
    let emissive_texture = tex(mtl.unknown_param.get("map_Ke"), None);
    for key in ["map_Pr", "map_Pm", "map_Ks", "map_Ns"] {
        if mtl.unknown_param.contains_key(key)
            || (key == "map_Ks" && mtl.specular_texture.is_some())
            || (key == "map_Ns" && mtl.shininess_texture.is_some())
        {
            out.warnings.push(format!(
                "material {}: {key} has no glTF equivalent here, skipped",
                mtl.name
            ));
        }
    }
    let emissive = if emissive_texture.is_some() && emissive == [0.0; 3] {
        [1.0; 3]
    } else {
        emissive
    };
    GlbMaterial {
        name: mtl.name.clone(),
        base_color: [kd[0], kd[1], kd[2], opacity],
        metallic,
        roughness,
        emissive,
        base_color_texture,
        normal_texture,
        emissive_texture,
        alpha_mode: if opacity < 0.999 {
            crate::frame::AlphaMode::Blend
        } else {
            crate::frame::AlphaMode::Opaque
        },
        ..GlbMaterial::default()
    }
}

/// Whether `path` names an OBJ file.
pub fn is_obj_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("obj"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import_gltf_scene(glb: &[u8]) -> Result<crate::gltf_import::GltfScene, RenderError> {
        crate::gltf_import::parse_gltf(glb, &|_| None)
    }

    const CUBE: &str = "mtllib cube.mtl\n\
        o Box\n\
        v -1 -1 -1\nv 1 -1 -1\nv 1 1 -1\nv -1 1 -1\n\
        v -1 -1 1\nv 1 -1 1\nv 1 1 1\nv -1 1 1\n\
        vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\n\
        usemtl red\n\
        f 1/1 2/2 3/3 4/4\n\
        f 5/1 8/4 7/3 6/2\n\
        usemtl tiles\n\
        f 1/1 5/2 6/3 2/4\n\
        f 4/1 3/2 7/3 8/4\n\
        g Lid\n\
        f 1 4 8 5\n\
        f 2 6 7 3\n";

    const MTL: &str = "newmtl red\nKd 0.9 0.1 0.1\nNs 900\nd 0.5\n\
        newmtl tiles\nKd 1 1 1\nmap_Kd -bm 1 tex/tiles.png\nPm 1\nPr 0.25\nKe 0 0 0\n";

    fn files(name: &str) -> Result<Vec<u8>, String> {
        match name {
            "cube.mtl" => Ok(MTL.as_bytes().to_vec()),
            "tex/tiles.png" => crate::glb::encode_png(2, 2, &[255; 16]).map_err(|e| e.to_string()),
            other => Err(format!("{other} missing")),
        }
    }

    #[test]
    fn objects_materials_and_textures_convert() {
        let out = obj_to_glb(CUBE.as_bytes(), &mut files).unwrap();
        assert_eq!(out.meshes, 2, "Box and Lid");
        assert_eq!(out.materials, 2);
        assert_eq!(out.files, ["cube.mtl", "tex/tiles.png"]);
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        let scene = import_gltf_scene(&out.glb).unwrap();
        let names: Vec<&str> = scene.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Box", "Lid"]);
        let box_mesh = &scene.meshes[scene.nodes[0].mesh.unwrap()];
        assert_eq!(box_mesh.len(), 2, "one primitive per material");
        let red = &scene.materials[box_mesh[0].material.unwrap()];
        assert_eq!(red.name, "red");
        assert!((red.base_color.x - 0.9).abs() < 1e-6 && (red.base_color.w - 0.5).abs() < 1e-6);
        assert!(red.roughness < 0.1, "shiny: {}", red.roughness);
        let tiles = &scene.materials[box_mesh[1].material.unwrap()];
        assert_eq!((tiles.metallic, tiles.roughness), (1.0, 0.25));
        assert!(tiles.base_color_texture.is_some());
        // UVs flipped to the top-left origin; quads triangulated; normals generated.
        let first = &box_mesh[0].mesh;
        assert_eq!(first.triangle_count(), 4);
        assert!(first.vertices.iter().any(|v| v.uv == [0.0, 1.0]));
        assert!(
            first
                .vertices
                .iter()
                .all(|v| (glam::Vec3::from(v.normal).length() - 1.0).abs() < 1e-3)
        );
        let lid = &scene.meshes[scene.nodes[1].mesh.unwrap()];
        assert_eq!(
            lid[0].material, box_mesh[1].material,
            "`usemtl` carries over `g`"
        );
    }

    #[test]
    fn missing_files_are_warnings_and_bad_input_errors() {
        let out = obj_to_glb(CUBE.as_bytes(), &mut |_: &str| Err("nope".to_string())).unwrap();
        assert_eq!(out.materials, 0);
        assert!(out.warnings.iter().any(|w| w.contains("cube.mtl")));
        assert!(
            obj_to_glb(b"v 0 0 0\nv 1 0 0\n", &mut files).is_err(),
            "no faces"
        );
        assert!(obj_to_glb(b"f 1 2 3\n", &mut files).is_err(), "no vertices");
        assert!(is_obj_path("a/b.OBJ") && !is_obj_path("a.objx"));
    }

    #[test]
    fn grey_bump_maps_are_not_normal_maps() {
        let grey = image::RgbaImage::from_pixel(8, 8, image::Rgba([128, 128, 128, 255]));
        let normal = image::RgbaImage::from_pixel(8, 8, image::Rgba([128, 128, 255, 255]));
        assert!(!looks_like_normal_map(&grey));
        assert!(looks_like_normal_map(&normal));
    }

    /// Conversion time of a large OBJ (a 1000×1000 quad grid, two million triangles):
    /// `cargo test --release -p ember-renderer --lib obj_conversion_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    #[allow(clippy::print_stdout)]
    fn obj_conversion_timing() {
        use std::fmt::Write as _;
        let n = 1000;
        let mut obj = String::from("o grid\n");
        for y in 0..=n {
            for x in 0..=n {
                let _ = writeln!(
                    obj,
                    "v {x} 0 {y}\nvt {} {}",
                    x as f32 / n as f32,
                    y as f32 / n as f32
                );
            }
        }
        obj.push_str("vn 0 1 0\n");
        for y in 0..n {
            for x in 0..n {
                let i = |x: usize, y: usize| y * (n + 1) + x + 1;
                let (a, b, c, d) = (i(x, y), i(x + 1, y), i(x + 1, y + 1), i(x, y + 1));
                let _ = writeln!(obj, "f {a}/{a}/1 {d}/{d}/1 {c}/{c}/1 {b}/{b}/1");
            }
        }
        let t = std::time::Instant::now();
        let out = obj_to_glb(obj.as_bytes(), &mut |_| Err("none".into())).unwrap();
        println!(
            "{} MB OBJ ({} quads) to a {} MB GLB in {:?}",
            obj.len() / 1_000_000,
            n * n,
            out.glb.len() / 1_000_000,
            t.elapsed()
        );
    }
}

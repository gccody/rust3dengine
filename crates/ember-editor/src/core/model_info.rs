//! What the editor tells an artist about a model's size and layout before and after import:
//! its dimensions at the chosen import scale, a suggested scale when the size is implausible
//! (a centimetre file read as metres comes in a hundred times too big), and its top-level
//! parts, so a file that holds several separate models stacked at the origin (a vehicle kit)
//! can be split into one placeable asset per part, or a placed instance of it spread apart
//! in the scene ([`EditorCore::spread_model_parts`]).
//!
//! glTF has no unit field (metres by specification), so units can only be guessed from
//! size. The guess is a suggestion the user applies with one click, never automatic: level
//! geometry is legitimately hundreds of metres long.

use std::path::Path;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Mat4, Vec3};
use ember_runtime::core::{EntityId, MeshRenderer, MeshSource, Transform, World};
use ember_runtime::renderer::gltf_import::{
    GltfScene, ParseOptions, node_world_matrices, parse_gltf_with_options,
};
use ember_runtime::renderer::mesh_process::MeshProcessing;
use serde::Serialize;

use super::import::ModelImportSettings;
use super::{EditorCore, EditorResult, invalid};

/// Largest side above which a model is called implausibly large (a warning).
pub const IMPLAUSIBLY_LARGE: f32 = 50.0;
/// Largest side above which a model gets a gentler hint (a scale is suggested, but large
/// props and buildings are common).
pub const LARGE: f32 = 10.0;
/// Largest side below which a model is called implausibly small.
pub const IMPLAUSIBLY_SMALL: f32 = 0.01;

/// One top-level part of a model: a root node with geometry below it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelPart {
    /// The root node's index.
    pub node: usize,
    /// The root node's name.
    pub name: String,
    /// Bounds in the file's units (scale 1, as authored).
    pub min: Vec3,
    /// Bounds in the file's units.
    pub max: Vec3,
    /// The nodes with a mesh in this part (the root and its descendants), ascending: how a
    /// placed instance's entities are matched to their part ([`kit_parts`]).
    #[serde(skip)]
    pub mesh_nodes: Vec<usize>,
    /// The root node's own translation as authored: where a placed part stands when nobody
    /// moved it.
    #[serde(skip)]
    pub translation: Vec3,
}

/// A model's size and parts as authored (import scale 1, no up-axis fix).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelDimensions {
    /// Bounds of the whole model in the file's units.
    pub min: Vec3,
    /// Bounds of the whole model in the file's units.
    pub max: Vec3,
    /// Top-level parts with geometry, in document order.
    pub parts: Vec<ModelPart>,
}

/// A scale suggestion for a model whose size looks wrong.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScaleSuggestion {
    /// The suggested import scale.
    pub scale: f32,
    /// What looks wrong and what the suggestion gives ("This model is 94 m tall: import at
    /// 0.01 (0.94 m)?").
    pub message: String,
    /// Implausible (a warning) rather than merely large.
    pub severe: bool,
}

impl ModelDimensions {
    /// The dimensions of a parsed (unprocessed, unbaked) document; `None` without geometry.
    #[must_use]
    pub fn of_scene(scene: &GltfScene) -> Option<Self> {
        let parents: Vec<Option<usize>> = scene.nodes.iter().map(|n| n.parent).collect();
        let locals: Vec<Mat4> = scene
            .nodes
            .iter()
            .map(|n| Mat4::from_scale_rotation_translation(n.scale, n.rotation, n.translation))
            .collect();
        let worlds = node_world_matrices(&parents, &locals);
        let n = scene.nodes.len();
        let root_of = |mut i: usize| {
            let mut steps = 0;
            while let Some(p) = parents[i].filter(|&p| p < n && p != i) {
                i = p;
                steps += 1;
                if steps > n {
                    break;
                }
            }
            i
        };
        let mut parts: Vec<ModelPart> = Vec::new();
        for (i, node) in scene.nodes.iter().enumerate() {
            let Some(prims) = node.mesh.and_then(|m| scene.meshes.get(m)) else {
                continue;
            };
            for prim in prims {
                let Some(aabb) = prim.mesh.aabb() else {
                    continue;
                };
                let b = aabb.transformed(&worlds[i]);
                if !(b.min.is_finite() && b.max.is_finite()) {
                    continue;
                }
                let root = root_of(i);
                match parts.iter_mut().find(|p| p.node == root) {
                    Some(p) => {
                        p.min = p.min.min(b.min);
                        p.max = p.max.max(b.max);
                        if p.mesh_nodes.last() != Some(&i) {
                            p.mesh_nodes.push(i);
                        }
                    }
                    None => parts.push(ModelPart {
                        node: root,
                        name: scene.nodes[root].name.clone(),
                        min: b.min,
                        max: b.max,
                        mesh_nodes: vec![i],
                        translation: scene.nodes[root].translation,
                    }),
                }
            }
        }
        parts.sort_by_key(|p| p.node);
        let min = parts.iter().map(|p| p.min).reduce(Vec3::min)?;
        let max = parts.iter().map(|p| p.max).reduce(Vec3::max)?;
        Some(Self { min, max, parts })
    }

    /// The model's size in metres with `settings`' scale and up axis.
    #[must_use]
    pub fn size(&self, settings: &ModelImportSettings) -> Vec3 {
        let m = Mat4::from_scale_rotation_translation(
            Vec3::splat(settings.scale),
            settings.rotation(),
            Vec3::ZERO,
        );
        let b = ember_runtime::renderer::Aabb::new(self.min, self.max).transformed(&m);
        (b.max - b.min).abs()
    }

    /// A better scale when the model is implausibly large or small at `settings`' scale.
    #[must_use]
    pub fn suggestion(&self, settings: &ModelImportSettings) -> Option<ScaleSuggestion> {
        let size = self.size(settings);
        let largest = size.max_element();
        if !largest.is_finite() || largest <= 0.0 {
            return None;
        }
        let (severe, factors): (bool, &[f32]) = if largest > IMPLAUSIBLY_LARGE {
            (true, &[0.01, 0.001, 0.0254, 0.1])
        } else if largest > LARGE {
            (false, &[0.1, 0.01])
        } else if largest < IMPLAUSIBLY_SMALL {
            (true, &[100.0, 1000.0, 10.0])
        } else {
            return None;
        };
        // The factor that lands closest to human scale (about 1.5 m, compared in log
        // space so 0.15 m and 15 m are equally far).
        let target = 1.5f32.ln();
        let factor = factors.iter().copied().min_by(|a, b| {
            let da = ((largest * a).ln() - target).abs();
            let db = ((largest * b).ln() - target).abs();
            da.total_cmp(&db)
        })?;
        let (lo, hi) = ModelImportSettings::SCALE_RANGE;
        let scale = round_scale(settings.scale * factor).clamp(lo, hi);
        let axis = if size.y >= size.x && size.y >= size.z {
            "tall"
        } else if size.x >= size.z {
            "wide"
        } else {
            "long"
        };
        let after = largest * scale / settings.scale;
        let message = format!(
            "This model is {} {axis}. Import at {} ({})?{}",
            metres(largest),
            trim_float(scale),
            metres(after),
            if severe {
                ""
            } else {
                " Ignore this for buildings and level geometry."
            }
        );
        Some(ScaleSuggestion {
            scale,
            message,
            severe,
        })
    }

    /// Whether several top-level parts of similar size overlap each other: a file that
    /// holds separate models all authored at the origin (a kit), which placed as one model
    /// shows them stacked.
    #[must_use]
    pub fn stacked(&self) -> bool {
        let volume = |p: &ModelPart| {
            let s = (p.max - p.min).max(Vec3::splat(1e-6));
            s.x * s.y * s.z
        };
        self.parts.iter().enumerate().any(|(i, a)| {
            self.parts[i + 1..].iter().any(|b| {
                let lo = a.min.max(b.min);
                let hi = a.max.min(b.max);
                if hi.cmple(lo).any() {
                    return false;
                }
                let s = hi - lo;
                let overlap = s.x * s.y * s.z;
                let (va, vb) = (volume(a), volume(b));
                // Each covers most of the smaller one, and neither is a small detail of the
                // other (a wheel inside a car).
                overlap > 0.5 * va.min(vb) && va.min(vb) > 0.2 * va.max(vb)
            })
        })
    }
}

/// A scale rounded to three significant digits (0.0254, 0.01, 1.25).
fn round_scale(s: f32) -> f32 {
    if !(s.is_finite() && s > 0.0) {
        return 1.0;
    }
    let digits = 2 - s.log10().floor() as i32;
    let m = 10f32.powi(digits);
    (s * m).round() / m
}

/// A float without trailing zeros (`0.01`, `2`, `0.0254`).
fn trim_float(v: f32) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

/// A length for messages: `94 m`, `2.1 m`, `35 cm`, `4 mm`.
#[must_use]
pub fn metres(v: f32) -> String {
    if v >= 10.0 {
        format!("{v:.0} m")
    } else if v >= 1.0 {
        format!("{v:.1} m")
    } else if v >= 0.01 {
        format!("{:.0} cm", v * 100.0)
    } else {
        format!("{:.1} mm", v * 1000.0)
    }
}

/// Parse options that read the node layout and the file's meshes only.
fn layout_options() -> ParseOptions {
    ParseOptions {
        decode_textures: false,
        processing: MeshProcessing::default().layout_only(),
    }
}

/// The dimensions of a model file outside the project (before it is imported); buffers and
/// images of a `.gltf` are read beside it.
///
/// # Errors
/// The file cannot be read or parsed, or has no geometry.
pub fn file_dimensions(path: &Path) -> Result<ModelDimensions, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > super::import::MAX_IMPORT_BYTES {
        return Err("the file is too large".into());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let loader = |uri: &str| super::import::read_beside(&dir, uri).ok();
    let scene =
        parse_gltf_with_options(&bytes, &loader, layout_options()).map_err(|e| e.to_string())?;
    ModelDimensions::of_scene(&scene).ok_or_else(|| "the model has no geometry".into())
}

impl EditorCore {
    /// The size and top-level parts of a project model as authored (see
    /// [`ModelDimensions`]); combine with its import settings for the size it loads at and
    /// a scale suggestion.
    ///
    /// # Errors
    /// Not a model, or it cannot be read or parsed, or has no geometry.
    pub fn model_dimensions(&self, model: &str) -> EditorResult<ModelDimensions> {
        let model = ember_runtime::core::assets::normalize_path(model)
            .map_err(|e| invalid(e.to_string()))?;
        if !super::is_model_path(&model) {
            return Err(invalid(format!("`{model}` is not a .glb or .gltf model")));
        }
        let assets: &dyn AssetSource = self.assets.as_ref();
        let bytes = assets
            .read(&model)
            .map_err(|e| invalid(format!("{model}: {e}")))?;
        let loader = |uri: &str| {
            let p = ember_runtime::core::assets::resolve_relative(&model, uri).ok()?;
            assets.read(&p).ok()
        };
        let scene = parse_gltf_with_options(&bytes, &loader, layout_options())
            .map_err(|e| invalid(format!("{model}: {e}")))?;
        ModelDimensions::of_scene(&scene).ok_or_else(|| invalid(format!("{model} has no geometry")))
    }
}

impl EditorCore {
    /// Splits a model whose top-level parts are separate objects (a kit of vehicles, props
    /// or modules authored in one file) into one prefab per part, so each can be placed on
    /// its own. Each prefab holds that part's node hierarchy exactly as placing the whole
    /// model would create it (its authored transform, meshes, colliders from the import
    /// settings); the meshes still come from the model, so its import settings (scale,
    /// materials, geometry) keep applying to every part. The prefabs go into `out_dir`, by
    /// default a `<model>_parts` folder next to the model; existing files are never
    /// overwritten (new names are numbered). Returns the prefab paths in part order.
    ///
    /// # Errors
    /// Not a model, a model with fewer than two parts with geometry, an animated model
    /// (its animator drives all parts together), or a file that cannot be written.
    pub fn split_model(&mut self, model: &str, out_dir: Option<&str>) -> EditorResult<Vec<String>> {
        let model = ember_runtime::core::assets::normalize_path(model)
            .map_err(|e| invalid(e.to_string()))?;
        let dims = self.model_dimensions(&model)?;
        if dims.parts.len() < 2 {
            return Err(invalid(format!(
                "{model} has a single top-level part; there is nothing to split"
            )));
        }
        let plan = self.model_import_plan(&model)?;
        if !plan.layout.animations.is_empty() {
            return Err(invalid(format!(
                "{model} is animated: its animation drives all of its parts together, so it is kept whole"
            )));
        }
        let dir = match out_dir.map(str::trim).filter(|d| !d.is_empty()) {
            Some(d) => ember_runtime::core::assets::normalize_path(d)
                .map_err(|e| invalid(e.to_string()))?,
            None => {
                let (parent, file) = model.rsplit_once('/').unwrap_or(("", model.as_str()));
                let stem = super::import::file_stem(file);
                if parent.is_empty() {
                    format!("{stem}_parts")
                } else {
                    format!("{parent}/{stem}_parts")
                }
            }
        };
        let mut taken = std::collections::BTreeSet::new();
        let mut written = Vec::new();
        for part in &dims.parts {
            let mut w = World::new();
            let (root, ids) = plan.instantiate_nodes(&mut w, None);
            let Some(&entity) = ids.get(part.node).filter(|e| e.is_valid()) else {
                continue;
            };
            w.set_parent(entity, None)
                .map_err(|e| invalid(e.to_string()))?;
            let _ = w.despawn(root);
            let name = if part.name.trim().is_empty() {
                format!("part{}", part.node)
            } else {
                part.name.clone()
            };
            let path = super::import::free_path(self, &dir, &format!("{name}.prefab.ron"), &taken)?;
            taken.insert(path.clone());
            let created = self
                .prefabs
                .create_prefab(&mut w, entity, &path)
                .map_err(super::prefabs::prefab_error)?;
            self.write_asset_text(&path, &created.text)?;
            self.prefabs.invalidate(&path);
            written.push(path);
        }
        self.log.info(
            "editor",
            format!("split {model} into {} prefab(s) in {dir}", written.len()),
        );
        Ok(written)
    }
}

/// The model a placed instance comes from: the one `.glb`/`.gltf` every mesh below `root`
/// draws. `None` when `root` draws a mesh itself (a part, not the instance), or when its
/// descendants draw no model or several.
#[must_use]
pub fn instance_model(world: &World, root: EntityId) -> Option<String> {
    if world.has::<MeshRenderer>(root) {
        return None;
    }
    let mut model: Option<String> = None;
    for e in world.descendants(root) {
        if let Some(mr) = world.get::<MeshRenderer>(e)
            && let MeshSource::Gltf { path, .. } = &mr.mesh
        {
            match &model {
                Some(m) if m != path => return None,
                Some(_) => {}
                None => model = Some(path.clone()),
            }
        }
    }
    model
}

/// The entities of a placed instance of `model` (below `root`) matched to the model's
/// top-level parts: each direct child of `root` whose meshes all belong to one part, in
/// part order. A child that draws meshes of several parts (the user regrouped them) or
/// none is left out.
#[must_use]
pub fn kit_parts<'a>(
    world: &World,
    root: EntityId,
    model: &str,
    dims: &'a ModelDimensions,
) -> Vec<(EntityId, &'a ModelPart)> {
    let mut out: Vec<(EntityId, &ModelPart)> = Vec::new();
    for child in world.children(root) {
        let mut part: Option<usize> = None;
        let mut mixed = false;
        let mut subtree = vec![child];
        subtree.extend(world.descendants(child));
        for e in subtree {
            let Some(mr) = world.get::<MeshRenderer>(e) else {
                continue;
            };
            let MeshSource::Gltf { path, node } = &mr.mesh else {
                continue;
            };
            if path != model {
                continue;
            }
            let Some(i) = dims
                .parts
                .iter()
                .position(|p| p.mesh_nodes.binary_search(node).is_ok())
            else {
                continue;
            };
            match part {
                Some(p) if p != i => mixed = true,
                _ => part = Some(i),
            }
        }
        if let (Some(i), false) = (part, mixed)
            && !out.iter().any(|(_, p)| p.node == dims.parts[i].node)
        {
            out.push((child, &dims.parts[i]));
        }
    }
    out.sort_by_key(|(_, p)| p.node);
    out
}

/// Whether the parts of a placed kit still stand stacked in the scene: the model's
/// [`ModelDimensions::stacked`] test on the parts where they are now (each moved by how far
/// its entity was moved from the authored spot). `Some(parts)` while they overlap, `None`
/// once spread apart, or when `root` is not a kit.
#[must_use]
pub fn placed_kit_stacked(
    world: &World,
    root: EntityId,
    model: &str,
    dims: &ModelDimensions,
) -> Option<usize> {
    let parts: Vec<ModelPart> = kit_parts(world, root, model, dims)
        .into_iter()
        .map(|(e, p)| {
            let at = world
                .get::<Transform>(e)
                .map_or(p.translation, |t| t.translation);
            let shift = at - p.translation;
            ModelPart {
                min: p.min + shift,
                max: p.max + shift,
                ..p.clone()
            }
        })
        .collect();
    if parts.len() < 2 {
        return None;
    }
    let n = parts.len();
    let placed = ModelDimensions {
        min: dims.min,
        max: dims.max,
        parts,
    };
    placed.stacked().then_some(n)
}

/// Where each part of a kit goes when spread apart: the translation (file units, in the
/// instance's space) that lines the parts up in a row along X, in part order, centred on
/// the instance, with a gap of a quarter of the widest part between neighbours. Y and Z
/// are kept, so parts stay on the ground they were authored on.
#[must_use]
pub fn spread_offsets(parts: &[&ModelPart]) -> Vec<Vec3> {
    let widths: Vec<f32> = parts.iter().map(|p| (p.max.x - p.min.x).max(0.0)).collect();
    let widest = widths.iter().copied().fold(0.0f32, f32::max);
    let gap = (widest * 0.25).max(1e-3);
    let total = widths.iter().sum::<f32>() + gap * parts.len().saturating_sub(1) as f32;
    let mut x = -total * 0.5;
    parts
        .iter()
        .zip(&widths)
        .map(|(p, w)| {
            let centre = x + w * 0.5;
            x += w + gap;
            Vec3::new(centre - (p.min.x + p.max.x) * 0.5, 0.0, 0.0)
        })
        .collect()
}

impl EditorCore {
    /// Lines up the parts of a placed kit (a model whose separate objects were all authored
    /// at the origin, so they land stacked) side by side along X, centred where the
    /// instance is, as one undo step. Each part's own transform moves; the instance keeps
    /// its transform and its link to the model. Returns how many parts moved.
    ///
    /// # Errors
    /// `root` is not a placed model with at least two separate parts, or the model cannot
    /// be read.
    pub fn spread_model_parts(&mut self, root: EntityId) -> EditorResult<usize> {
        let world = self.active_world();
        if !world.contains(root) {
            return Err(invalid(format!("entity {root} does not exist")));
        }
        let model = instance_model(world, root).ok_or_else(|| {
            invalid(format!(
                "entity {root} is not a placed model (select the model's root object)"
            ))
        })?;
        let dims = self.model_dimensions(&model)?;
        let parts = kit_parts(self.active_world(), root, &model, &dims);
        if parts.len() < 2 {
            return Err(invalid(format!(
                "{model} has a single part here; there is nothing to spread apart"
            )));
        }
        let offsets = spread_offsets(&parts.iter().map(|(_, p)| *p).collect::<Vec<_>>());
        let moves: Vec<(EntityId, Vec3)> = parts.iter().map(|(e, _)| *e).zip(offsets).collect();
        let n = moves.len();
        self.edit("Spread apart model parts", |w, _| {
            for (e, offset) in &moves {
                let mut t = w.get::<Transform>(*e).map(|t| *t).unwrap_or_default();
                t.translation += *offset;
                w.insert(*e, t).map_err(|err| invalid(err.to_string()))?;
            }
            Ok(())
        })?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::UpAxis;
    use ember_runtime::core::glam::Quat;

    fn dims(parts: &[(&str, Vec3, Vec3)]) -> ModelDimensions {
        let parts: Vec<ModelPart> = parts
            .iter()
            .enumerate()
            .map(|(i, (name, min, max))| ModelPart {
                node: i,
                name: (*name).into(),
                min: *min,
                max: *max,
                mesh_nodes: vec![i],
                translation: Vec3::ZERO,
            })
            .collect();
        ModelDimensions {
            min: parts.iter().map(|p| p.min).reduce(Vec3::min).unwrap(),
            max: parts.iter().map(|p| p.max).reduce(Vec3::max).unwrap(),
            parts,
        }
    }

    #[test]
    fn implausible_sizes_get_a_suggestion() {
        let s = ModelImportSettings::default();
        // A fox authored in centimetres.
        let fox = dims(&[(
            "fox",
            Vec3::new(-12.0, 0.0, -88.0),
            Vec3::new(12.0, 79.0, 66.0),
        )]);
        let sug = fox.suggestion(&s).unwrap();
        assert_eq!(sug.scale, 0.01);
        assert!(sug.severe);
        assert!(sug.message.contains("154 m long"), "{}", sug.message);
        assert!(sug.message.contains("0.01"), "{}", sug.message);
        // Applying it: plausible, no more suggestion.
        let fixed = ModelImportSettings {
            scale: 0.01,
            ..s.clone()
        };
        assert!(fox.suggestion(&fixed).is_none());
        assert!((fox.size(&fixed).z - 1.54).abs() < 1e-3);
        // A 20 m "head": a gentle hint at 0.1.
        let head = dims(&[("head", Vec3::splat(-10.0), Vec3::new(10.0, 6.0, 9.0))]);
        let sug = head.suggestion(&s).unwrap();
        assert_eq!(sug.scale, 0.1);
        assert!(!sug.severe);
        // A 2 mm model read as metres: scaled up.
        let tiny = dims(&[("t", Vec3::ZERO, Vec3::splat(0.002))]);
        assert_eq!(tiny.suggestion(&s).unwrap().scale, 1000.0);
        // A chair: fine.
        let chair = dims(&[("c", Vec3::ZERO, Vec3::new(0.75, 1.2, 0.75))]);
        assert!(chair.suggestion(&s).is_none());
    }

    #[test]
    fn up_axis_turns_the_size() {
        let tall_in_z = dims(&[("a", Vec3::ZERO, Vec3::new(1.0, 2.0, 3.0))]);
        let z = ModelImportSettings {
            up_axis: UpAxis::Z,
            scale: 2.0,
            ..ModelImportSettings::default()
        };
        let size = tall_in_z.size(&z);
        assert!((size - Vec3::new(2.0, 6.0, 4.0)).length() < 1e-4, "{size}");
    }

    #[test]
    fn kits_stacked_at_the_origin_are_recognised() {
        let car = (Vec3::new(-0.65, 0.0, -1.2), Vec3::new(0.65, 1.05, 1.4));
        let kit = dims(&[
            ("TruckCab", car.0, car.1),
            ("Minivan", car.0, car.1 + Vec3::Y * 0.02),
        ]);
        assert!(kit.stacked());
        // A car with a wheel inside its bounds is one model.
        let car_and_wheel = dims(&[
            ("Body", car.0, car.1),
            ("Wheel", Vec3::splat(-0.2), Vec3::splat(0.2)),
        ]);
        assert!(!car_and_wheel.stacked());
        // Parts side by side.
        let row = dims(&[
            ("A", Vec3::ZERO, Vec3::ONE),
            ("B", Vec3::X * 2.0, Vec3::X * 2.0 + Vec3::ONE),
        ]);
        assert!(!row.stacked());
    }

    #[test]
    fn sizes_and_scales_print_plainly() {
        assert_eq!(metres(94.2), "94 m");
        assert_eq!(metres(2.14), "2.1 m");
        assert_eq!(metres(0.35), "35 cm");
        assert_eq!(metres(0.004), "4.0 mm");
        assert_eq!(trim_float(0.01), "0.01");
        assert_eq!(trim_float(2.0), "2");
        assert_eq!(round_scale(0.025_400_001), 0.0254);
    }

    /// A kit like vehicles.glb: two cars authored at the origin, one material each, 100x
    /// too big (a centimetre file).
    fn kit_glb() -> Vec<u8> {
        use ember_runtime::renderer::MeshData;
        use ember_runtime::renderer::glb::{GlbBuilder, GlbMaterial, GlbNode, PrimitiveAttributes};
        let mut b = GlbBuilder::new();
        let paint = b.add_material(GlbMaterial {
            name: "paint".into(),
            ..GlbMaterial::default()
        });
        let body = MeshData::cuboid(Vec3::new(130.0, 100.0, 260.0));
        let mut roots = Vec::new();
        for name in ["Cab", "Minivan"] {
            let mesh = b.add_mesh(
                name,
                &[(&body, Some(paint), PrimitiveAttributes::default())],
            );
            roots.push(b.add_node(GlbNode {
                name: name.into(),
                mesh: Some(mesh),
                translation: [0.0, 50.0, 0.0],
                ..GlbNode::default()
            }));
        }
        b.set_scene_roots(roots);
        b.to_glb().unwrap()
    }

    fn kit_project() -> (tempfile::TempDir, EditorCore, String) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/a.scene.ron", "A").unwrap();
        let model = "models/kit.glb".to_string();
        core.write_asset_bytes(&model, &kit_glb()).unwrap();
        (dir, core, model)
    }

    fn global_scale(core: &EditorCore, id: EntityId) -> Vec3 {
        let w = core.active_world();
        let mut m = Mat4::IDENTITY;
        let mut at = Some(id);
        while let Some(e) = at {
            let t = w.get::<Transform>(e).map(|t| *t).unwrap_or_default();
            m = Mat4::from_scale_rotation_translation(t.scale, t.rotation, t.translation) * m;
            at = w.parent(e);
        }
        m.to_scale_rotation_translation().0
    }

    /// Item: the import scale is part of the asset. Instances placed before and after a
    /// change show the model at its import size with a root scale of 1, in the open scene
    /// and in scenes on disk; parts moved by hand keep their offset.
    #[test]
    fn import_scale_resizes_every_instance() {
        let (_d, mut core, model) = kit_project();
        let dims = core.model_dimensions(&model).unwrap();
        let s = core.model_import_settings(&model).unwrap();
        assert!((dims.size(&s).z - 260.0).abs() < 1e-3);
        let sug = dims.suggestion(&s).unwrap();
        assert_eq!(sug.scale, 0.01);
        assert!(dims.stacked() && dims.parts.len() == 2);
        // Placed before the change; another scene on disk holds one too.
        let before = core.import_model(&model, None, None).unwrap();
        let part = core.active_world().children(before)[0];
        core.save_scene(None).unwrap();
        core.new_scene("scenes/b.scene.ron", "B").unwrap();
        let first = core.import_model(&model, None, None).unwrap();
        let moved = core.active_world().children(first)[1];
        core.edit("move", |w, _| {
            let mut t = *w.get::<Transform>(moved).unwrap();
            t.translation.x += 300.0;
            w.insert(moved, t).map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        core.save_scene(None).unwrap();
        core.open_scene("scenes/a.scene.ron").unwrap();
        core.set_model_import_settings(
            &model,
            ModelImportSettings {
                scale: sug.scale,
                ..s.clone()
            },
        )
        .unwrap();
        assert!((global_scale(&core, part) - Vec3::splat(0.01)).length() < 1e-6);
        assert_eq!(
            core.active_world().get::<Transform>(before).unwrap().scale,
            Vec3::ONE,
            "the instance root keeps a scale of 1"
        );
        let t = *core.active_world().get::<Transform>(part).unwrap();
        assert!((t.translation.y - 0.5).abs() < 1e-5, "{}", t.translation);
        // One undo step puts the open scene back.
        let undo = core.history.undo_label().map(str::to_string);
        assert!(undo.is_some_and(|l| l.starts_with("Rescale instances")));
        // Placed after the change: the same size, root scale 1.
        let after = core.import_model(&model, None, None).unwrap();
        let new_part = core.active_world().children(after)[0];
        assert!((global_scale(&core, new_part) - Vec3::splat(0.01)).length() < 1e-6);
        // The loaded model itself is small now (what every renderer, physics and preview
        // read).
        let parsed = ember_runtime::asset_import::parse_model(
            core.assets.as_ref(),
            &model,
            ember_runtime::asset_import::ModelDetail::Layout,
        )
        .unwrap();
        let (lo, hi) = parsed.scene.bounds().unwrap();
        assert!(((hi - lo).z - 2.6).abs() < 1e-4);
        // The scene on disk was rewritten; the hand-moved part kept its offset (scaled).
        core.open_scene("scenes/b.scene.ron").unwrap();
        let t = *core.active_world().get::<Transform>(moved).unwrap();
        assert!((t.translation.x - 3.0).abs() < 1e-4, "{}", t.translation);
        assert!((t.scale - Vec3::splat(0.01)).length() < 1e-6);
        let dims = core.model_dimensions(&model).unwrap();
        let s = core.model_import_settings(&model).unwrap();
        assert!(s.baked);
        assert!(dims.suggestion(&s).is_none());
    }

    /// A scene of separate objects whose nodes are placed apart (a street of three
    /// vehicles), the middle one an empty group whose mesh is its child, rotated and
    /// offset: placing it keeps every node's transform, so nothing lands stacked.
    fn spread_glb() -> Vec<u8> {
        use ember_runtime::renderer::MeshData;
        use ember_runtime::renderer::glb::{GlbBuilder, GlbNode, PrimitiveAttributes};
        let mut b = GlbBuilder::new();
        let body = MeshData::cuboid(Vec3::new(1.8, 1.4, 4.2));
        let mesh = b.add_mesh("body", &[(&body, None, PrimitiveAttributes::default())]);
        let truck = b.add_node(GlbNode {
            name: "Truck".into(),
            mesh: Some(mesh),
            translation: [-6.0, 0.7, 0.0],
            ..GlbNode::default()
        });
        let van_body = b.add_node(GlbNode {
            name: "VanBody".into(),
            mesh: Some(mesh),
            translation: [0.0, 0.7, 1.5],
            ..GlbNode::default()
        });
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let van = b.add_node(GlbNode {
            name: "Van".into(),
            translation: [0.0, 0.0, -2.0],
            rotation: [0.0, half, 0.0, half],
            children: vec![van_body],
            ..GlbNode::default()
        });
        let car = b.add_node(GlbNode {
            name: "Car".into(),
            mesh: Some(mesh),
            translation: [6.0, 0.7, 3.0],
            scale: [1.0, 1.0, 0.9],
            ..GlbNode::default()
        });
        b.set_scene_roots(vec![truck, van, car]);
        b.to_glb().unwrap()
    }

    /// Regression (vehicles.glb review): a multi-node model keeps every node's
    /// translation, rotation and scale when placed, nested nodes included, and is not
    /// called a stacked kit.
    #[test]
    fn placing_a_multi_node_model_keeps_its_node_transforms() {
        let (_d, mut core, _) = kit_project();
        let model = "models/street.glb";
        core.write_asset_bytes(model, &spread_glb()).unwrap();
        let dims = core.model_dimensions(model).unwrap();
        assert_eq!(dims.parts.len(), 3);
        assert!(!dims.stacked(), "{:?}", dims.parts);
        let parts = &dims.parts;
        assert_eq!(parts[1].name, "Van");
        assert_eq!(
            parts[1].mesh_nodes,
            vec![1],
            "the van's mesh is its child node"
        );
        let root = core.import_model(model, None, None).unwrap();
        let w = core.active_world();
        let by_name = |n: &str| {
            w.descendants(root)
                .into_iter()
                .find(|&e| {
                    w.get::<ember_runtime::core::Name>(e)
                        .is_some_and(|x| x.0 == n)
                })
                .unwrap()
        };
        let t = |e| *w.get::<Transform>(e).unwrap();
        assert_eq!(t(by_name("Truck")).translation, Vec3::new(-6.0, 0.7, 0.0));
        assert_eq!(t(by_name("Car")).translation, Vec3::new(6.0, 0.7, 3.0));
        assert_eq!(t(by_name("Car")).scale, Vec3::new(1.0, 1.0, 0.9));
        let van = by_name("Van");
        assert_eq!(t(van).translation, Vec3::new(0.0, 0.0, -2.0));
        assert!(
            t(van)
                .rotation
                .angle_between(Quat::from_rotation_y(std::f32::consts::FRAC_PI_2))
                < 1e-4
        );
        let body = by_name("VanBody");
        assert_eq!(w.parent(body), Some(van));
        // The nested body's world position composes both transforms: the van's quarter
        // turn about Y carries its local +Z (1.5) onto world +X.
        let g = w
            .get::<ember_runtime::core::GlobalTransform>(body)
            .unwrap()
            .0
            .to_scale_rotation_translation()
            .2;
        assert!((g - Vec3::new(1.5, 0.7, -2.0)).length() < 1e-4, "{g}");
        // Not a kit: nothing to spread.
        assert!(core.spread_model_parts(root).is_ok());
    }

    /// Item (vehicles.glb review): a kit whose parts were all authored at the origin is
    /// recognised on the placed instance and spread apart side by side as one undo step,
    /// the instance keeping its transform.
    #[test]
    fn a_placed_kit_spreads_apart_in_one_step() {
        let (_d, mut core, model) = kit_project();
        let root = core.import_model(&model, None, None).unwrap();
        let w = core.active_world();
        assert_eq!(instance_model(w, root).as_deref(), Some(model.as_str()));
        let part = w.children(root)[0];
        assert_eq!(instance_model(w, part), None, "a part is not the instance");
        let dims = core.model_dimensions(&model).unwrap();
        assert!(dims.stacked());
        assert_eq!(kit_parts(core.active_world(), root, &model, &dims).len(), 2);
        assert_eq!(
            placed_kit_stacked(core.active_world(), root, &model, &dims),
            Some(2)
        );
        let root_before = *core.active_world().get::<Transform>(root).unwrap();
        let moved = core.spread_model_parts(root).unwrap();
        assert_eq!(moved, 2);
        assert_eq!(core.history.undo_label(), Some("Spread apart model parts"));
        let w = core.active_world();
        assert_eq!(*w.get::<Transform>(root).unwrap(), root_before);
        let xs: Vec<f32> = w
            .children(root)
            .iter()
            .map(|&e| w.get::<Transform>(e).unwrap().translation.x)
            .collect();
        // Two 130-wide cars with a 32.5 gap, centred on the instance.
        assert!(
            (xs[0] + 81.25).abs() < 1e-3 && (xs[1] - 81.25).abs() < 1e-3,
            "{xs:?}"
        );
        // Their bounds no longer overlap, so the inspector stops calling them stacked.
        assert!(xs[1] - xs[0] > 130.0);
        assert_eq!(placed_kit_stacked(w, root, &model, &dims), None);
        core.undo().unwrap();
        let w = core.active_world();
        assert!(
            w.children(root)
                .iter()
                .all(|&e| w.get::<Transform>(e).unwrap().translation.x == 0.0)
        );
        // Not a placed model: a clear error.
        let lone = core.create_entity("Lone", None, None).unwrap();
        let err = core.spread_model_parts(lone).unwrap_err().to_string();
        assert!(err.contains("not a placed model"), "{err}");
    }

    /// Settings written before the scale was baked kept it on the instance roots; saving
    /// them moves it onto the root nodes without changing the size.
    #[test]
    fn older_settings_move_their_scale_off_the_instance_roots() {
        let (_d, mut core, model) = kit_project();
        core.write_asset_text(&crate::core::import_settings_path(&model), "(scale: 0.01)")
            .unwrap();
        let s = core.model_import_settings(&model).unwrap();
        assert!(!s.baked && s.placement_transform().is_some());
        let root = core.import_model(&model, None, None).unwrap();
        let part = core.active_world().children(root)[0];
        assert!((global_scale(&core, part) - Vec3::splat(0.01)).length() < 1e-6);
        core.set_model_import_settings(&model, s).unwrap();
        assert!(core.model_import_settings(&model).unwrap().baked);
        assert!((global_scale(&core, part) - Vec3::splat(0.01)).length() < 1e-6);
        let root_scale = core.active_world().get::<Transform>(root).unwrap().scale;
        assert!((root_scale - Vec3::ONE).length() < 1e-5, "{root_scale}");
    }

    /// Item: materials bound in the import settings reach every instance, placed before or
    /// after, while an instance can still override a slot.
    #[test]
    fn model_materials_apply_to_every_instance() {
        let (_d, mut core, model) = kit_project();
        let old = core.import_model(&model, None, None).unwrap();
        let mesh = core.active_world().children(old)[0];
        let (extracted, assigned) = core
            .extract_and_assign_materials(&model, None, false, None)
            .unwrap();
        assert!(assigned.is_empty(), "no instance is edited");
        let effective = core.effective_materials(mesh).unwrap();
        assert_eq!(effective[0].source, crate::core::MaterialSource::Remap);
        assert_eq!(effective[0].label, extracted.materials[0]);
        assert!(
            core.active_world()
                .get::<MeshRenderer>(mesh)
                .unwrap()
                .material_slots
                .is_empty()
        );
        // A different material for the model: every instance follows.
        let gold = "materials/gold.material.ron";
        core.create_material(gold, None, false).unwrap();
        let mut s = core.model_import_settings(&model).unwrap();
        s.materials = vec![Some(gold.to_string())];
        core.set_model_import_settings(&model, s).unwrap();
        assert_eq!(core.effective_materials(mesh).unwrap()[0].label, gold);
        // A per-instance slot still wins.
        let red = "materials/red.material.ron";
        core.create_material(red, None, false).unwrap();
        core.assign_material_slot(mesh, 0, red).unwrap();
        assert_eq!(core.effective_materials(mesh).unwrap()[0].label, red);
        let other = core.active_world().children(old)[1];
        assert_eq!(core.effective_materials(other).unwrap()[0].label, gold);
    }

    /// Item: a kit splits into one prefab per part.
    #[test]
    fn kits_split_into_prefabs() {
        let (_d, mut core, model) = kit_project();
        let prefabs = core.split_model(&model, None).unwrap();
        assert_eq!(
            prefabs,
            [
                "models/kit_parts/Cab.prefab.ron",
                "models/kit_parts/Minivan.prefab.ron"
            ]
        );
        let root = core.instantiate_prefab(&prefabs[1], None, None).unwrap();
        assert_eq!(core.active_world().name(root), "Minivan");
        assert_eq!(
            core.active_world().get::<MeshRenderer>(root).unwrap().mesh,
            MeshSource::Gltf {
                path: model.clone(),
                node: 1
            }
        );
        // Splitting again never overwrites.
        let again = core.split_model(&model, None).unwrap();
        assert_eq!(again[0], "models/kit_parts/Cab (2).prefab.ron");
        // A single-part model has nothing to split.
        core.write_asset_bytes(
            "models/one.glb",
            &std::fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../projects/sandbox/assets/models/textured_crate.glb"),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(core.split_model("models/one.glb", None).is_err());
    }
}

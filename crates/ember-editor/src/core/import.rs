//! Importing files from outside the project (File → Import, files dragged in from the OS
//! file manager, `asset.import` over RPC) and the per-model import settings.
//!
//! An import copies each file into the project, choosing a sensible folder by type when no
//! destination is given and a free name on collision. A `.gltf` keeps working after the
//! copy: the buffers and images it references by relative URI are copied along, into a
//! folder of their own so two models with a `texture.png` each never clash. Unsafe URIs
//! (absolute, or leaving the model's folder) are skipped with a warning rather than
//! followed.
//!
//! A folder imports everything below it (hidden files and symbolic links aside) with its
//! layout kept, into a new folder of the same name (under the destination, or `assets/`),
//! so a model kit's `.gltf` files, textures and sub-folders keep finding each other. A
//! Wavefront `.obj` is converted to a `.glb` on the way in
//! ([`ember_runtime::renderer::obj_import`]), with its `.mtl` materials and their textures
//! embedded; FBX is not supported (see `docs/renderer.md`, *Model formats*).
//!
//! Models get *import settings* stored next to them in `<model>.import.ron`: a uniform
//! scale (centimetre models), the source's up axis (Z-up exports from CAD and some DCC
//! tools) and the material assets extracted from the model. The file is the model's memory:
//! every later placement of the model in a scene (drag and drop, `model.import`) applies
//! the scale and axis fix to the instance's root and assigns the extracted materials to its
//! primitives, so the settings are chosen once, at import time, not every time it is
//! placed. The asset browser hides these files and moves or deletes them with their model.
//!
//! Geometry settings apply on every load, but placed instances store their generated levels
//! of detail in a [`Lod`] component, by node index. Saving a model's settings therefore
//! rewrites the `Lod` of its instances in the open scene (one undo step) to the new layout,
//! levels added, dropped or removed with the setting, and does the same in the project's
//! other scene and prefab files on disk (instances there would otherwise keep levels that no
//! longer exist until placed again).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use ember_runtime::core::assets::{AssetSource, normalize_path, resolve_relative};
use ember_runtime::core::fsutil::atomic_create_with;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::lookdev;
use ember_runtime::core::scene::{Prefab, SceneFile};
use ember_runtime::core::{EntityId, Lod, MeshRenderer, MeshSource};
use serde::Serialize;

use super::{EditorCore, EditorError, EditorResult, invalid};

pub use ember_runtime::core::import_settings::{
    CollisionImport, ColorSpace, IMPORT_SUFFIX, ModelImportSettings, NormalsImport, TEXTURE_SIZES,
    TangentsImport, TextureCompression, TextureImportSettings, UpAxis, has_import_settings,
    is_import_settings, is_model_path, is_texture_path, settings_path,
};

/// Largest file accepted by an import.
pub const MAX_IMPORT_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Most files one import accepts (dependencies of `.gltf` files not counted).
pub const MAX_IMPORT_FILES: usize = 256;
/// Most external files a `.gltf` may pull in.
const MAX_DEPENDENCIES: usize = 512;
/// Largest `.gltf` JSON parsed for its dependencies.
const MAX_GLTF_JSON_BYTES: u64 = 256 * 1024 * 1024;

/// Options of one import.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportOptions {
    /// Destination folder (project path); `None` picks a folder per file type.
    pub dest_dir: Option<String>,
    /// Scale stored in imported models' settings.
    pub scale: f32,
    /// Up axis stored in imported models' settings.
    pub up_axis: UpAxis,
    /// Extract imported models' materials (and textures) into material assets.
    pub extract_materials: bool,
    /// Extracted materials use the project's material of the same name (or an
    /// identical one, for exporter default names) instead of new copies; see
    /// [`EditorCore::extract_gltf_materials_with`]. On by default.
    pub reuse_materials: bool,
    /// Folders whose layout is kept: files below one of them import into a new folder of
    /// its name with their sub-folders (folders given as sources are added on their own).
    pub folders: Vec<PathBuf>,
    /// Per-file exceptions to `scale`, `up_axis` and `extract_materials`, by source path:
    /// a batch of models from different tools (one in centimetres, one Z-up) imports in
    /// one go with the right settings for each.
    pub per_file: BTreeMap<PathBuf, ImportFileOverride>,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            dest_dir: None,
            scale: 1.0,
            up_axis: UpAxis::Y,
            extract_materials: false,
            reuse_materials: true,
            folders: Vec::new(),
            per_file: BTreeMap::new(),
        }
    }
}

/// One file's exceptions to the import's model options (`None`: the import's value).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImportFileOverride {
    /// Scale of this model.
    pub scale: Option<f32>,
    /// Up axis of this model.
    pub up_axis: Option<UpAxis>,
    /// Whether this model's materials are extracted.
    pub extract_materials: Option<bool>,
}

impl ImportFileOverride {
    /// Whether it changes nothing.
    pub fn is_empty(&self) -> bool {
        self.scale.is_none() && self.up_axis.is_none() && self.extract_materials.is_none()
    }
}

/// The model options one file imports with (the import's, with the file's exceptions).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelImportOptions {
    /// Import scale (clamped to [`ModelImportSettings::SCALE_RANGE`]).
    pub scale: f32,
    /// Up axis.
    pub up_axis: UpAxis,
    /// Extract the materials into material assets.
    pub extract_materials: bool,
    /// Use the project's existing materials (see [`ImportOptions::reuse_materials`]).
    pub reuse_materials: bool,
}

impl ImportOptions {
    /// The model options `src` imports with: its exceptions over the import's values. A
    /// scale that is not finite or not positive falls back to 1; others are clamped.
    pub fn for_file(&self, src: &Path) -> ModelImportOptions {
        let o = self.per_file.get(src).copied().unwrap_or_default();
        let (lo, hi) = ModelImportSettings::SCALE_RANGE;
        let scale = o.scale.unwrap_or(self.scale);
        ModelImportOptions {
            scale: if scale.is_finite() && scale > 0.0 {
                scale.clamp(lo, hi)
            } else {
                1.0
            },
            up_axis: o.up_axis.unwrap_or(self.up_axis),
            extract_materials: o.extract_materials.unwrap_or(self.extract_materials),
            reuse_materials: self.reuse_materials,
        }
    }
}

/// What the editor shows about a texture next to its import settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TextureInfo {
    /// Width of the image file in pixels.
    pub width: u32,
    /// Height of the image file in pixels.
    pub height: u32,
    /// Width the texture is loaded at (after the settings' size limit).
    pub loaded_width: u32,
    /// Height the texture is loaded at.
    pub loaded_height: u32,
    /// Image format of the file (`"PNG"`, `"JPEG"`).
    pub format: String,
    /// What the file name says the image contains when it is a data map (normal map,
    /// roughness, ...): such images are linear with the automatic colour space.
    pub data_map: Option<String>,
    /// Sampled as sRGB where colour is expected (base colour, emissive).
    pub srgb_as_color: bool,
    /// Sampled as sRGB where data is expected (normal, roughness, occlusion).
    pub srgb_as_data: bool,
    /// Stored block-compressed (BC7, or BC5 where it is a normal map) on devices with BC
    /// support.
    pub compressed: bool,
    /// GPU memory of the loaded texture in bytes, with its mipmaps (compressed where
    /// [`Self::compressed`]; normal maps take the same as BC7).
    pub gpu_bytes: u64,
}

/// Largest image file whose header is read for [`TextureInfo`].
const MAX_TEXTURE_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Bytes read for a texture's header: enough for PNG and for JPEG files whose metadata
/// (EXIF, ICC profiles) comes before the frame header; others are read whole.
const TEXTURE_HEADER_BYTES: usize = 256 * 1024;

/// What an import did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    /// Project paths of the imported files, in the order given.
    pub imported: Vec<String>,
    /// Buffers and images copied along with `.gltf` files.
    pub dependencies: Vec<String>,
    /// Material assets extracted from imported models (new files).
    pub materials: Vec<String>,
    /// Material assets the project already had that imported models use
    /// instead of new copies ([`ImportOptions::reuse_materials`]).
    pub reused_materials: Vec<String>,
    /// Textures extracted from imported models.
    pub textures: Vec<String>,
    /// Problems that did not stop the import (skipped URIs, failed extraction).
    pub warnings: Vec<String>,
    /// Files converted on the way in (`model.obj -> assets/models/model.glb`).
    pub converted: Vec<String>,
}

/// Where one file of an import goes.
#[derive(Clone, Copy, Debug)]
struct ImportTarget<'a> {
    /// Project folder (`None`: a folder per file type).
    dir: Option<&'a str>,
    /// The file is part of a kept folder layout: a `.gltf` stays beside its files.
    keep_layout: bool,
    /// Every file of the import (dependencies among them are not copied twice).
    listed: &'a BTreeSet<PathBuf>,
}

/// The folder a file of this name goes to when the import names none.
pub fn default_import_dir(file_name: &str) -> &'static str {
    let lower = file_name.to_ascii_lowercase();
    let ends = |exts: &[&str]| exts.iter().any(|e| lower.ends_with(e));
    if ends(&[".spk"]) {
        "scripts"
    } else if ends(&[".glb", ".gltf", ".obj"]) {
        "assets/models"
    } else if ends(&[".png", ".jpg", ".jpeg"]) {
        "assets/textures"
    } else if ends(&[".hdr"]) {
        "assets/hdri"
    } else if ends(super::AUDIO_EXTENSIONS) {
        "assets/audio"
    } else if ends(&[lookdev::MATERIAL_EXTENSION]) {
        "assets/materials"
    } else if ends(&[".scene.ron"]) {
        "scenes"
    } else if ends(&[".prefab.ron"]) {
        "prefabs"
    } else {
        "assets"
    }
}

/// `name.ext` -> `name (n).ext` (the first dot starts the extension, so
/// `a.scene.ron` -> `a (2).scene.ron`).
fn numbered(name: &str, n: usize) -> String {
    match name.split_once('.') {
        Some((stem, ext)) => format!("{stem} ({n}).{ext}"),
        None => format!("{name} ({n})"),
    }
}

/// The file name an outside file gets in the project: characters that project paths treat
/// as separators or reject (`\`, `/`, `:`, control characters) become `_`, so the name stays
/// one path component (`\bricks.png` becomes `_bricks.png`, never `bricks.png`).
pub fn project_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// `name` without its last extension (`tree.v1.glb` -> `tree.v1`; `model` when nothing is
/// left).
pub fn file_stem(name: &str) -> &str {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    if stem.is_empty() { "model" } else { stem }
}

/// A free project path `dir/name`, numbering the name on collision (`taken` also counts as
/// occupied). Collisions are checked on the normalized path, the one that is written.
pub(crate) fn free_path(
    core: &EditorCore,
    dir: &str,
    name: &str,
    taken: &BTreeSet<String>,
) -> EditorResult<String> {
    let name = project_file_name(name);
    let expected_dir = if dir.is_empty() {
        None
    } else {
        Some(normalize_path(dir).map_err(|e| invalid(e.to_string()))?)
    };
    let join = |n: &str| -> EditorResult<String> {
        let rel = match &expected_dir {
            Some(d) => normalize_path(&format!("{d}/{n}")),
            None => normalize_path(n),
        }
        .map_err(|e| invalid(e.to_string()))?;
        // The name must stay one component of the folder it was meant for (`..`, `.`).
        if rel.rsplit_once('/').map(|(d, _)| d) != expected_dir.as_deref() {
            return Err(invalid(format!("`{n}` is not a valid file name")));
        }
        Ok(rel)
    };
    let occupied =
        |p: &str| std::fs::symlink_metadata(core.project_dir.join(p)).is_ok() || taken.contains(p);
    let mut rel = join(&name)?;
    let mut n = 2;
    while occupied(&rel) {
        rel = join(&numbered(&name, n))?;
        n += 1;
        if n > 10_000 {
            return Err(invalid(format!("too many files named {name}")));
        }
    }
    Ok(rel)
}

/// Decodes `%XX` escapes of a URI (invalid escapes are kept as written).
fn percent_decode(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(v) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| uri.to_string())
}

/// The relative file URIs (buffers and images, not `data:`) of a glTF JSON document, or of
/// the JSON chunk of a `.glb`. Each is decoded and checked to stay inside the model's
/// folder; unsafe ones are returned separately.
pub fn gltf_dependencies(bytes: &[u8]) -> (Vec<String>, Vec<String>) {
    let Some(doc) = gltf_json(bytes) else {
        return (Vec::new(), Vec::new());
    };
    let mut safe = Vec::new();
    let mut unsafe_uris = Vec::new();
    for list in ["buffers", "images"] {
        let Some(items) = doc.get(list).and_then(|v| v.as_array()) else {
            continue;
        };
        for item in items {
            let Some(uri) = item.get("uri").and_then(|u| u.as_str()) else {
                continue;
            };
            if uri.starts_with("data:") {
                continue;
            }
            let decoded = percent_decode(uri);
            let ok = !decoded.contains(':')
                && !decoded.starts_with(['/', '\\'])
                && !decoded.split(['/', '\\']).any(|s| s == "..");
            match (ok, resolve_relative("model.gltf", &decoded)) {
                (true, Ok(p)) => {
                    if !safe.contains(&p) {
                        safe.push(p);
                    }
                }
                _ => unsafe_uris.push(uri.to_string()),
            }
        }
    }
    (safe, unsafe_uris)
}

/// The JSON document of a `.gltf`, or the JSON chunk of a `.glb` (no buffers or images are
/// read or decoded).
pub(crate) fn gltf_json(bytes: &[u8]) -> Option<serde_json::Value> {
    let json: &[u8] = if bytes.starts_with(b"glTF") && bytes.len() >= 20 {
        let len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        bytes.get(20..20usize.checked_add(len)?)?
    } else {
        bytes
    };
    serde_json::from_slice(json).ok()
}

/// Copies `src` to the new file `dest` through a temporary file, so a crash never leaves
/// half a file; fails instead of replacing an existing `dest`.
fn copy_new(src: &Path, dest: &Path) -> io::Result<()> {
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut input = std::fs::File::open(src)?;
    atomic_create_with(dest, |file| io::copy(&mut input, file).map(|_| ()))
}

/// Whether a `.gltf` dependency is a regular file (not a symbolic link) inside the model's
/// source folder, so an import never copies files from elsewhere on disk into the project.
fn dependency_ok(src_dir: &Path, from: &Path) -> bool {
    let regular = std::fs::symlink_metadata(from)
        .is_ok_and(|m| m.file_type().is_file() && m.len() <= MAX_IMPORT_BYTES);
    // A symlinked folder on the way is caught by comparing the real paths.
    let inside = match (src_dir.canonicalize(), from.canonicalize()) {
        (Ok(dir), Ok(file)) => file.starts_with(dir),
        _ => false,
    };
    regular && inside
}

/// Checks that `src` is a regular, visible file of an accepted size; returns its name.
fn source_file_name(src: &Path) -> EditorResult<String> {
    let meta = std::fs::metadata(src).map_err(|e| invalid(format!("{}: {e}", src.display())))?;
    if !meta.is_file() {
        return Err(invalid(format!("{} is not a file", src.display())));
    }
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(invalid(format!(
            "{} is larger than {} GB",
            src.display(),
            MAX_IMPORT_BYTES >> 30
        )));
    }
    let name = src.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        invalid(format!(
            "{}: the file name is not valid UTF-8",
            src.display()
        ))
    })?;
    if name.starts_with('.') {
        return Err(invalid(format!("{name}: hidden files cannot be imported")));
    }
    if is_import_settings(name) {
        return Err(invalid(format!(
            "{name}: import settings are created by the editor, not imported"
        )));
    }
    Ok(name.to_string())
}

/// Largest `.obj` file converted on import.
const MAX_OBJ_BYTES: u64 = 1024 * 1024 * 1024;
/// Deepest folder level an imported folder is searched to.
const MAX_FOLDER_DEPTH: usize = 32;

/// Whether `path` is a folder (not a symbolic link to one).
fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Every file below `root` that an import takes, sorted (hidden entries, symbolic links
/// and anything deeper than [`MAX_FOLDER_DEPTH`] levels skipped), at most `limit`. The
/// second value is true when more files were left out.
pub fn collect_folder(root: &Path, limit: usize) -> (Vec<PathBuf>, bool) {
    let mut out = Vec::new();
    let mut more = false;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        let mut subdirs = Vec::new();
        for e in entries {
            let name = e.file_name();
            if name
                .to_str()
                .is_none_or(|n| n.starts_with('.') || is_import_settings(n))
            {
                continue;
            }
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() && depth < MAX_FOLDER_DEPTH {
                subdirs.push(e.path());
            } else if kind.is_file() {
                if out.len() >= limit {
                    more = true;
                    break;
                }
                out.push(e.path());
            }
        }
        // Depth first, in name order.
        stack.extend(subdirs.into_iter().rev().map(|d| (d, depth + 1)));
    }
    out.sort();
    (out, more)
}

/// Reads a file an `.obj` or `.mtl` names, relative to the model's folder: a path that is
/// absolute or leaves the folder (exporters write full paths of the machine they ran on)
/// is looked up by its file name in the folder instead.
pub(crate) fn read_beside(src_dir: &Path, rel: &str) -> Result<Vec<u8>, String> {
    let rel = rel.replace('\\', "/");
    let safe = normalize_path(&rel).ok().filter(|_| !rel.starts_with('/'));
    let mut candidates: Vec<String> = safe.into_iter().collect();
    if let Some(name) = rel
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty() && *n != "..")
        && !candidates.iter().any(|c| c == name)
    {
        candidates.push(name.to_string());
    }
    for c in candidates {
        let from = src_dir.join(&c);
        if dependency_ok(src_dir, &from) {
            return std::fs::read(&from).map_err(|e| e.to_string());
        }
    }
    Err("not found beside the model (or a symbolic link, or too large)".into())
}

/// The format (PNG or JPEG) of an image file from its first bytes, and its dimensions read
/// from the header alone (no pixels are decoded).
fn image_header(bytes: &[u8]) -> (Option<&'static str>, Result<(u32, u32), String>) {
    let reader = match image::ImageReader::new(io::Cursor::new(bytes)).with_guessed_format() {
        Ok(r) => r,
        Err(e) => return (None, Err(e.to_string())),
    };
    let format = match reader.format() {
        Some(image::ImageFormat::Png) => Some("PNG"),
        Some(image::ImageFormat::Jpeg) => Some("JPEG"),
        _ => None,
    };
    (format, reader.into_dimensions().map_err(|e| e.to_string()))
}

impl EditorCore {
    /// The import settings of a model (defaults when it has none).
    ///
    /// # Errors
    /// Not a model path, or a settings file that cannot be read or parsed.
    pub fn model_import_settings(&self, model: &str) -> EditorResult<ModelImportSettings> {
        let model = normalize_path(model).map_err(|e| invalid(e.to_string()))?;
        if !is_model_path(&model) {
            return Err(invalid(format!("`{model}` is not a .glb or .gltf model")));
        }
        ember_runtime::core::import_settings::model_settings(self.assets.as_ref(), &model)
            .map_err(|e| invalid(e.to_string()))
    }

    /// Stores a model's import settings (deleting the file when they are the defaults).
    ///
    /// The scale and up axis are part of the asset ([`ModelImportSettings::baked`], always
    /// on in what this writes): every instance loads at the new size, and the root-node
    /// entities of the instances in the open scene (one undo step) and in the project's other
    /// scenes and prefabs are re-based to it ([`EditorCore::rebase_model_instances`]).
    /// Geometry settings (normals, tangents, optimisation, levels of detail) apply to every
    /// load too; the [`Lod`] components of the model's instances are rewritten to the new
    /// levels of detail ([`EditorCore::sync_model_lods`],
    /// [`EditorCore::sync_model_lods_in_files`]). Material and collider settings apply when
    /// the model is placed; extracted materials also reach existing instances through the
    /// model's material remap (see `MeshRenderer::material_slots`).
    pub fn set_model_import_settings(
        &mut self,
        model: &str,
        settings: ModelImportSettings,
    ) -> EditorResult<ModelImportSettings> {
        let model = normalize_path(model).map_err(|e| invalid(e.to_string()))?;
        if !is_model_path(&model) {
            return Err(invalid(format!("`{model}` is not a .glb or .gltf model")));
        }
        if !self.assets.exists(&model) {
            return Err(invalid(format!("`{model}` does not exist")));
        }
        let old =
            ember_runtime::core::import_settings::model_settings(self.assets.as_ref(), &model)
                .unwrap_or_default();
        let settings = ModelImportSettings {
            baked: true,
            ..settings
        }
        .sanitized();
        let header = format!("Import settings of {model}, applied when it is loaded or placed.");
        self.write_import_settings(&model, settings.is_default(), &header, &settings)?;
        self.rebase_model_instances(&model, &old, &settings);
        match self.sync_model_lods(&model) {
            Ok(0) => {}
            Ok(n) => {
                self.log.info(
                    "editor",
                    format!("updated the levels of detail of {n} placed instance(s) of {model}"),
                );
            }
            Err(e) => {
                self.log.warn(
                    "editor",
                    format!("could not update the levels of detail of {model}: {e}"),
                );
            }
        }
        let files = self.sync_model_lods_in_files(&model);
        if !files.is_empty() {
            self.log.info(
                "editor",
                format!(
                    "updated the levels of detail of {model} in {}",
                    files.join(", ")
                ),
            );
        }
        Ok(settings)
    }

    /// Re-bases the instances of `model` from the import transform of `old` to that of
    /// `new` (see [`super::model_transform`]): in the open scene as one undo step, and in the
    /// project's other scenes and prefabs on disk. Problems are reported to the console.
    fn rebase_model_instances(
        &mut self,
        model: &str,
        old: &ModelImportSettings,
        new: &ModelImportSettings,
    ) {
        let Some(change) = super::model_transform::rebase(old, new) else {
            return;
        };
        let layout = match ember_runtime::render::load_model_nodes(self.assets.as_ref(), model) {
            Ok(layout) => layout,
            Err(e) => {
                self.log.warn(
                    "editor",
                    format!("could not update the placed instances of {model}: {e}"),
                );
                return;
            }
        };
        let parents: Vec<Option<usize>> = layout.nodes.iter().map(|n| n.parent).collect();
        let plan =
            super::model_transform::rebase_world(self.active_world(), model, &parents, change);
        if !plan.is_empty() {
            let r = self.edit(&format!("Rescale instances of {model}"), |w, _| {
                for (id, t) in &plan {
                    w.insert(*id, *t).map_err(|e| invalid(e.to_string()))?;
                }
                w.update_global_transforms();
                Ok(())
            });
            if let Err(e) = r {
                self.log.warn(
                    "editor",
                    format!("could not update the placed instances of {model}: {e}"),
                );
            }
        }
        let files = self.rewrite_model_files(model, |doc| {
            super::model_transform::rebase_records(doc, model, &parents, change)
        });
        if !files.is_empty() {
            self.log.info(
                "editor",
                format!("updated the instances of {model} in {}", files.join(", ")),
            );
        }
    }

    /// Rewrites the [`Lod`] components of `model`'s instances in the open scene to the
    /// model's current node layout (what placing it again would give them): an instance
    /// whose mesh now has generated or hand-made levels gets them, one whose levels are
    /// gone loses its `Lod`, and existing tuning (screen sizes of the levels that remain,
    /// culling, hysteresis, a forced level) is kept. A `Lod` that also lists meshes from
    /// elsewhere was set up by hand and is left alone. Returns how many entities changed;
    /// all changes are one undo step.
    ///
    /// # Errors
    /// The model cannot be parsed, or the edit fails.
    pub fn sync_model_lods(&mut self, model: &str) -> EditorResult<usize> {
        let layout = ember_runtime::render::load_model_nodes(self.assets.as_ref(), model)
            .map_err(invalid)?;
        let groups = ember_runtime::lod::lod_groups(&layout.nodes);
        let world = self.active_world();
        let mut plan: Vec<(EntityId, Option<Lod>)> = Vec::new();
        for id in world.entities() {
            let Some(mr) = world.get::<MeshRenderer>(id) else {
                continue;
            };
            let current = world.get::<Lod>(id).as_deref().cloned();
            if let Some(wanted) = synced_lod(model, &groups, &mr, current.as_ref()) {
                plan.push((id, wanted));
            }
        }
        if plan.is_empty() {
            return Ok(0);
        }
        let count = plan.len();
        self.edit(&format!("Update levels of detail of {model}"), |w, _| {
            for (id, lod) in plan {
                match lod {
                    Some(lod) => w.insert(id, lod).map_err(|e| invalid(e.to_string()))?,
                    None => {
                        w.remove::<Lod>(id);
                    }
                }
            }
            Ok(())
        })?;
        Ok(count)
    }

    /// [`Self::sync_model_lods`] for the scenes and prefabs that are not open: their files
    /// are rewritten (atomically, not undoable; the files the editor has open are left to
    /// it), so instances there draw the model's new levels too. A file that cannot be read
    /// or parsed is skipped with a console warning. Returns the rewritten paths, sorted.
    pub fn sync_model_lods_in_files(&mut self, model: &str) -> Vec<String> {
        let layout = match ember_runtime::render::load_model_nodes(self.assets.as_ref(), model) {
            Ok(layout) => layout,
            Err(e) => {
                self.log.warn(
                    "editor",
                    format!("could not update the levels of detail of {model}: {e}"),
                );
                return Vec::new();
            }
        };
        let groups = ember_runtime::lod::lod_groups(&layout.nodes);
        self.rewrite_model_files(model, |records| sync_records(model, &groups, records))
    }

    /// Rewrites the scenes and prefabs that mention `model` and are not open: `f` changes
    /// their entity records and returns how many changed; changed files are written
    /// (atomically, not undoable; the files the editor has open are left to it). A file
    /// that cannot be read or parsed is skipped with a console warning. Returns the
    /// rewritten paths, sorted.
    pub(crate) fn rewrite_model_files(
        &mut self,
        model: &str,
        mut f: impl FnMut(&mut [ember_runtime::core::world::EntityRecord]) -> usize,
    ) -> Vec<String> {
        let mut open = vec![self.scene_path.clone()];
        open.extend(self.waiting_scene_path());
        open.extend(self.prefab_mode.as_ref().map(|m| m.path.clone()));
        // A file mentions the model by its quoted path (plain or escaped, see
        // `usages::escape_quoted`); others are not parsed at all.
        let quoted = [
            format!("\"{model}\""),
            format!("\"{}\"", super::usages::escape_quoted(model)),
        ];
        let mut changed = Vec::new();
        for file in self.assets.list() {
            let scene = file.ends_with(".scene.ron");
            if !(scene || file.ends_with(".prefab.ron"))
                || open.contains(&file)
                || file.split('/').any(|s| s.starts_with('.'))
            {
                continue;
            }
            let Ok(text) = self.assets.read_string(&file) else {
                continue;
            };
            if !quoted.iter().any(|q| text.contains(q.as_str())) {
                continue;
            }
            let rewritten = if scene {
                SceneFile::from_ron(&text).and_then(|mut doc| {
                    if f(&mut doc.entities) == 0 {
                        Ok(None)
                    } else {
                        doc.to_ron().map(Some)
                    }
                })
            } else {
                Prefab::from_ron(&text).and_then(|mut doc| {
                    if f(&mut doc.entities) == 0 {
                        Ok(None)
                    } else {
                        doc.to_ron().map(Some)
                    }
                })
            };
            match rewritten {
                Ok(None) => {}
                Ok(Some(new)) => match self.write_asset_text(&file, &new) {
                    Ok(()) => {
                        self.prefabs.invalidate(&file);
                        changed.push(file);
                    }
                    Err(e) => {
                        self.log.warn(
                            "editor",
                            format!("could not update {file} for {model}: {e}"),
                        );
                    }
                },
                Err(e) => {
                    self.log
                        .warn("editor", format!("{file} not updated for {model}: {e}"));
                }
            }
        }
        changed.sort();
        changed
    }

    /// The settings a change to a model's import settings starts from: the stored ones, or
    /// the defaults when the settings file is broken (reported as a console warning), so
    /// saving over a broken file repairs it instead of failing.
    ///
    /// # Errors
    /// Not a model path.
    pub fn model_import_settings_for_edit(
        &mut self,
        model: &str,
    ) -> EditorResult<ModelImportSettings> {
        let model = normalize_path(model).map_err(|e| invalid(e.to_string()))?;
        if !is_model_path(&model) {
            return Err(invalid(format!("`{model}` is not a .glb or .gltf model")));
        }
        match ember_runtime::core::import_settings::model_settings(self.assets.as_ref(), &model) {
            Ok(s) => Ok(s),
            Err(e) => {
                self.log.warn(
                    "editor",
                    format!("{e}; the change starts from the default settings"),
                );
                Ok(ModelImportSettings::default())
            }
        }
    }

    /// The settings a change to a texture's import settings starts from (see
    /// [`EditorCore::model_import_settings_for_edit`]).
    ///
    /// # Errors
    /// Not a PNG or JPEG path.
    pub fn texture_import_settings_for_edit(
        &mut self,
        texture: &str,
    ) -> EditorResult<TextureImportSettings> {
        let texture = normalize_path(texture).map_err(|e| invalid(e.to_string()))?;
        if !is_texture_path(&texture) {
            return Err(invalid(format!("`{texture}` is not a PNG or JPEG texture")));
        }
        match ember_runtime::core::import_settings::texture_settings(self.assets.as_ref(), &texture)
        {
            Ok(s) => Ok(s),
            Err(e) => {
                self.log.warn(
                    "editor",
                    format!("{e}; the change starts from the default settings"),
                );
                Ok(TextureImportSettings::default())
            }
        }
    }

    /// The import settings of a texture image (defaults when it has none).
    ///
    /// # Errors
    /// Not a PNG or JPEG path, or a settings file that cannot be read or parsed.
    pub fn texture_import_settings(&self, texture: &str) -> EditorResult<TextureImportSettings> {
        let texture = normalize_path(texture).map_err(|e| invalid(e.to_string()))?;
        if !is_texture_path(&texture) {
            return Err(invalid(format!("`{texture}` is not a PNG or JPEG texture")));
        }
        ember_runtime::core::import_settings::texture_settings(self.assets.as_ref(), &texture)
            .map_err(|e| invalid(e.to_string()))
    }

    /// Stores a texture's import settings (deleting the file when they are the defaults).
    /// Renderers watch the settings file, so every use of the texture reloads with them.
    pub fn set_texture_import_settings(
        &mut self,
        texture: &str,
        settings: TextureImportSettings,
    ) -> EditorResult<TextureImportSettings> {
        let texture = normalize_path(texture).map_err(|e| invalid(e.to_string()))?;
        if !is_texture_path(&texture) {
            return Err(invalid(format!("`{texture}` is not a PNG or JPEG texture")));
        }
        if !self.assets.exists(&texture) {
            return Err(invalid(format!("`{texture}` does not exist")));
        }
        let settings = settings.sanitized();
        let header = format!("Import settings of {texture}, applied when it is loaded.");
        self.write_import_settings(&texture, settings.is_default(), &header, &settings)?;
        self.log
            .info("editor", format!("saved the import settings of {texture}"));
        Ok(settings)
    }

    /// The size, format and effective colour space of a texture with its current settings
    /// (decodes only the image header).
    ///
    /// # Errors
    /// Not a texture, missing or unreadable, or broken settings.
    pub fn texture_info(&self, texture: &str) -> EditorResult<TextureInfo> {
        let texture = normalize_path(texture).map_err(|e| invalid(e.to_string()))?;
        let settings = self.texture_import_settings(&texture)?;
        if self
            .assets
            .size(&texture)
            .is_some_and(|s| s > MAX_TEXTURE_FILE_BYTES)
        {
            return Err(invalid(format!("`{texture}` is too large")));
        }
        let header = self
            .assets
            .read_prefix(&texture, TEXTURE_HEADER_BYTES)
            .map_err(|e| invalid(format!("{texture}: {e}")))?;
        let (format, dimensions) = image_header(&header);
        let format =
            format.ok_or_else(|| invalid(format!("{texture}: not a PNG or JPEG image")))?;
        let (width, height) = match dimensions {
            Ok(size) => size,
            // A header past the prefix (huge JPEG metadata): read the whole file.
            Err(_) if header.len() == TEXTURE_HEADER_BYTES => {
                let bytes = self
                    .assets
                    .read(&texture)
                    .map_err(|e| invalid(format!("{texture}: {e}")))?;
                image_header(&bytes)
                    .1
                    .map_err(|e| invalid(format!("{texture}: {e}")))?
            }
            Err(e) => return Err(invalid(format!("{texture}: {e}"))),
        };
        let (loaded_width, loaded_height) = settings.loaded_size(width, height);
        let compressed = settings.compresses();
        let gpu_bytes = if compressed {
            use ember_runtime::renderer::texture_compress::{block_aligned_size, level_bytes};
            let (w, h) = block_aligned_size(loaded_width, loaded_height);
            let levels = 32 - w.max(h).leading_zeros();
            (0..levels).map(|l| level_bytes(w, h, l) as u64).sum()
        } else {
            let mut bytes = 0u64;
            let (mut w, mut h) = (u64::from(loaded_width), u64::from(loaded_height));
            loop {
                bytes += w * h * 4;
                if !settings.mipmaps || (w <= 1 && h <= 1) {
                    break;
                }
                w = (w / 2).max(1);
                h = (h / 2).max(1);
            }
            bytes
        };
        Ok(TextureInfo {
            width,
            height,
            loaded_width,
            loaded_height,
            format: format.to_string(),
            data_map: ember_runtime::core::import_settings::data_map_kind(&texture)
                .map(str::to_string),
            srgb_as_color: settings.srgb(&texture, true),
            srgb_as_data: settings.srgb(&texture, false),
            compressed,
            gpu_bytes,
        })
    }

    /// Writes (or, for defaults, removes) the settings file of `asset`.
    fn write_import_settings<T: Serialize>(
        &mut self,
        asset: &str,
        is_default: bool,
        header: &str,
        settings: &T,
    ) -> EditorResult<()> {
        let path = settings_path(asset);
        if is_default {
            super::remove_project_file(&self.assets, &path)
        } else {
            let text = ember_runtime::core::import_settings::settings_text(header, settings)
                .map_err(EditorError::Io)?;
            self.write_asset_text(&path, &text)
        }
    }

    /// Imports files from outside the project (see the module docs). Each file is imported
    /// independently: one that fails is reported as an error only when nothing could be
    /// imported, otherwise as a warning.
    pub fn import_files(
        &mut self,
        sources: &[PathBuf],
        options: &ImportOptions,
    ) -> EditorResult<ImportReport> {
        if sources.is_empty() {
            return Err(invalid("no files to import"));
        }
        if sources.len() > MAX_IMPORT_FILES {
            return Err(invalid(format!(
                "at most {MAX_IMPORT_FILES} files can be imported at once"
            )));
        }
        let dest_dir = match &options.dest_dir {
            Some(d) if !d.trim().is_empty() => {
                let d = normalize_path(d).map_err(|e| invalid(e.to_string()))?;
                if d.split('/').any(|s| s.starts_with('.')) {
                    return Err(invalid(format!("cannot import into hidden folder `{d}`")));
                }
                Some(d)
            }
            _ => None,
        };
        let mut report = ImportReport::default();
        let mut errors = Vec::new();
        let mut taken = BTreeSet::new();
        // Folders given as sources import everything below them, keeping their layout.
        let mut roots: Vec<PathBuf> = options.folders.clone();
        let mut files: Vec<PathBuf> = Vec::new();
        for src in sources {
            if is_real_dir(src) {
                let (found, more) = collect_folder(src, MAX_IMPORT_FILES + 1);
                if more {
                    return Err(invalid(format!(
                        "{} holds more than {MAX_IMPORT_FILES} files",
                        src.display()
                    )));
                }
                roots.push(src.clone());
                files.extend(found);
            } else {
                files.push(src.clone());
            }
        }
        let mut seen = BTreeSet::new();
        files.retain(|f| seen.insert(f.clone()));
        if files.is_empty() {
            return Err(invalid("the folders hold no files to import"));
        }
        if files.len() > MAX_IMPORT_FILES {
            return Err(invalid(format!(
                "at most {MAX_IMPORT_FILES} files can be imported at once"
            )));
        }
        // Each kept folder gets a new project folder of its name.
        let base = dest_dir.clone().unwrap_or_else(|| "assets".to_string());
        let mut root_dirs: Vec<(PathBuf, String)> = Vec::new();
        roots.sort();
        roots.dedup();
        for root in &roots {
            if !files.iter().any(|f| f.starts_with(root)) {
                continue;
            }
            let name = root
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.starts_with('.'))
                .unwrap_or("imported");
            let folder = free_path(self, &base, name, &taken)?;
            taken.insert(folder.clone());
            root_dirs.push((root.clone(), folder));
        }
        let listed: BTreeSet<PathBuf> = files.iter().cloned().collect();
        for src in &files {
            // The innermost kept folder decides where the file goes.
            let layout = root_dirs
                .iter()
                .filter(|(r, _)| src.starts_with(r))
                .max_by_key(|(r, _)| r.components().count())
                .and_then(|(root, folder)| {
                    let rel = src.parent()?.strip_prefix(root).ok()?;
                    let mut dir = folder.clone();
                    for c in rel.components() {
                        dir.push('/');
                        dir.push_str(&project_file_name(c.as_os_str().to_str()?));
                    }
                    Some(dir)
                });
            let dir = layout.as_deref().or(dest_dir.as_deref());
            let ctx = ImportTarget {
                dir,
                keep_layout: layout.is_some(),
                listed: &listed,
            };
            match self.import_one(src, ctx, options, &mut report, &mut taken) {
                Ok(()) => {}
                Err(e) => errors.push(e.to_string()),
            }
        }
        if report.imported.is_empty() {
            return Err(invalid(errors.join("; ")));
        }
        report.warnings.extend(errors);
        self.log
            .info("editor", format!("imported {}", report.imported.join(", ")));
        for w in &report.warnings {
            self.log.warn("editor", format!("import: {w}"));
        }
        Ok(report)
    }

    fn import_one(
        &mut self,
        src: &Path,
        target: ImportTarget<'_>,
        options: &ImportOptions,
        report: &mut ImportReport,
        taken: &mut BTreeSet<String>,
    ) -> EditorResult<()> {
        let name = source_file_name(src)?;
        let dir = target
            .dir
            .unwrap_or_else(|| default_import_dir(&name))
            .to_string();
        let lower = name.to_ascii_lowercase();
        if ember_runtime::renderer::obj_import::is_obj_path(&lower) {
            let model_path = self.import_obj(src, &name, &dir, report, taken)?;
            return self.store_model_settings(&model_path, &options.for_file(src), report);
        }
        // A .gltf with external files goes into a folder of its own with them.
        let deps = if lower.ends_with(".gltf") {
            let size = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
            if size > MAX_GLTF_JSON_BYTES {
                return Err(invalid(format!("{name}: the glTF JSON is too large")));
            }
            let bytes =
                std::fs::read(src).map_err(|e| invalid(format!("{}: {e}", src.display())))?;
            let (deps, rejected) = gltf_dependencies(&bytes);
            for uri in rejected {
                report.warnings.push(format!(
                    "{name}: skipped `{uri}` (outside the model's folder or not a relative path)"
                ));
            }
            if deps.len() > MAX_DEPENDENCIES {
                return Err(invalid(format!("{name} references too many files")));
            }
            deps
        } else {
            Vec::new()
        };
        // Files imported in their own right (a kept folder layout) are not copied again
        // as dependencies.
        let deps: Vec<String> = deps
            .into_iter()
            .filter(|d| {
                !src.parent()
                    .is_some_and(|p| target.listed.contains(&p.join(d)))
            })
            .collect();
        let model_path = if deps.is_empty() || target.keep_layout {
            free_path(self, &dir, &name, taken)?
        } else {
            let folder = free_path(self, &dir, file_stem(&name), taken)?;
            taken.insert(folder.clone());
            format!("{folder}/{}", project_file_name(&name))
        };
        let src_dir = src.parent().unwrap_or(Path::new("."));
        let mut copied_deps = Vec::new();
        let model_dir = model_path
            .rsplit_once('/')
            .map_or("", |(d, _)| d)
            .to_string();
        for dep in &deps {
            let from = src_dir.join(dep);
            let rel = if model_dir.is_empty() {
                dep.clone()
            } else {
                format!("{model_dir}/{dep}")
            };
            let rel = normalize_path(&rel).map_err(|e| invalid(e.to_string()))?;
            if !dependency_ok(src_dir, &from) {
                report.warnings.push(format!(
                    "{name}: skipped `{dep}` (missing, too large, a symbolic link or outside \
                     the model's folder)"
                ));
                continue;
            }
            let (_, full) = super::writable_path(&self.assets, &rel)?;
            copy_new(&from, &full).map_err(|e| EditorError::Io(format!("{rel}: {e}")))?;
            copied_deps.push(rel);
        }
        let (_, full) = super::writable_path(&self.assets, &model_path)?;
        copy_new(src, &full).map_err(|e| EditorError::Io(format!("{model_path}: {e}")))?;
        taken.insert(model_path.clone());
        report.dependencies.extend(copied_deps);
        report.imported.push(model_path.clone());
        self.store_model_settings(&model_path, &options.for_file(src), report)
    }

    /// Converts an `.obj` (with its materials and textures) to a `.glb` in `dir`; returns
    /// the model's project path.
    fn import_obj(
        &mut self,
        src: &Path,
        name: &str,
        dir: &str,
        report: &mut ImportReport,
        taken: &mut BTreeSet<String>,
    ) -> EditorResult<String> {
        let size = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
        if size > MAX_OBJ_BYTES {
            return Err(invalid(format!(
                "{name} is larger than {} MB",
                MAX_OBJ_BYTES >> 20
            )));
        }
        let bytes = std::fs::read(src).map_err(|e| invalid(format!("{}: {e}", src.display())))?;
        let src_dir = src.parent().unwrap_or(Path::new(".")).to_path_buf();
        let converted = ember_runtime::renderer::obj_import::obj_to_glb(&bytes, &mut |rel| {
            read_beside(&src_dir, rel)
        })
        .map_err(|e| invalid(format!("{name}: {e}")))?;
        report
            .warnings
            .extend(converted.warnings.iter().map(|w| format!("{name}: {w}")));
        let model_path = free_path(self, dir, &format!("{}.glb", file_stem(name)), taken)?;
        let (_, full) = super::writable_path(&self.assets, &model_path)?;
        if let Some(d) = full.parent() {
            std::fs::create_dir_all(d).map_err(|e| EditorError::Io(e.to_string()))?;
        }
        atomic_create_with(&full, |file| {
            use std::io::Write as _;
            file.write_all(&converted.glb)
        })
        .map_err(|e| EditorError::Io(format!("{model_path}: {e}")))?;
        taken.insert(model_path.clone());
        report.imported.push(model_path.clone());
        report.converted.push(format!("{name} -> {model_path}"));
        Ok(model_path)
    }

    /// Stores an imported model's import settings (scale, up axis and, when asked, the
    /// extracted materials); other files are left alone.
    fn store_model_settings(
        &mut self,
        model_path: &str,
        options: &ModelImportOptions,
        report: &mut ImportReport,
    ) -> EditorResult<()> {
        if is_model_path(model_path) {
            let model_path = model_path.to_string();
            let mut settings = ModelImportSettings {
                scale: options.scale,
                up_axis: options.up_axis,
                ..ModelImportSettings::default()
            };
            if options.extract_materials {
                match self.extract_gltf_materials_with(
                    &model_path,
                    None,
                    false,
                    options.reuse_materials,
                ) {
                    Ok(extracted) => {
                        settings.materials =
                            extracted.materials.iter().cloned().map(Some).collect();
                        settings.material_names = self
                            .model_materials(&model_path)
                            .map(|m| m.keys.clone())
                            .unwrap_or_default();
                        for m in &extracted.reused {
                            // Reused from a model earlier in this import: counted once, as new.
                            if !report.materials.contains(m) && !report.reused_materials.contains(m)
                            {
                                report.reused_materials.push(m.clone());
                            }
                        }
                        for m in extracted.materials {
                            if !extracted.reused.contains(&m) && !report.materials.contains(&m) {
                                report.materials.push(m);
                            }
                        }
                        report.textures.extend(extracted.textures);
                    }
                    Err(e) => report
                        .warnings
                        .push(format!("{model_path}: materials not extracted: {e}")),
                }
            }
            self.set_model_import_settings(&model_path, settings)?;
        }
        Ok(())
    }

    /// The root transform a placed instance of `model` gets from its import settings: `base`
    /// (where it is placed), turned and scaled only for older settings whose import
    /// transform is not baked into the model ([`ModelImportSettings::placement_transform`]).
    pub(crate) fn imported_root_transform(
        settings: &ModelImportSettings,
        base: ember_runtime::core::Transform,
    ) -> ember_runtime::core::Transform {
        match settings.placement_transform() {
            Some((rotation, scale)) => ember_runtime::core::Transform {
                translation: base.translation,
                rotation: base.rotation * rotation,
                scale: base.scale * Vec3::splat(scale),
            },
            None => base,
        }
    }

    /// Moves an asset's import settings along when the model or texture file moves (`from` and `to`
    /// are normalized project paths). Renames call it, and so do their undo and redo
    /// (which move the model back and forth), so the settings always sit beside the
    /// model with whatever they contain by then. Settings already at `to` are kept.
    pub(crate) fn move_import_settings(&mut self, from: &str, to: &str) {
        if !has_import_settings(from) {
            return;
        }
        let (old, new) = (settings_path(from), settings_path(to));
        let (Ok(old_full), Ok(new_full)) =
            (self.assets.full_path(&old), self.assets.full_path(&new))
        else {
            return;
        };
        if !old_full.is_file() || new_full.exists() {
            return;
        }
        if let Err(e) = std::fs::rename(&old_full, &new_full) {
            self.log.warn(
                "editor",
                format!("could not move {old} along with its model: {e}"),
            );
        }
    }
}

/// The `Lod` a mesh renderer of `model` should have after the model's node layout changed
/// (its `groups`): what placing it again would give it, keeping the existing tuning (screen
/// sizes of the levels that remain, culling, hysteresis, a forced level). `None` when
/// nothing changes: not an instance of `model`, already up to date, or a `Lod` that also
/// lists meshes from elsewhere (set up by hand, left alone). `Some(None)` removes the `Lod`.
fn synced_lod(
    model: &str,
    groups: &[ember_runtime::lod::LodGroup],
    mr: &MeshRenderer,
    current: Option<&Lod>,
) -> Option<Option<Lod>> {
    let node = match &mr.mesh {
        MeshSource::Gltf { path, node } if path == model => *node,
        _ => return None,
    };
    let from_model = |m: &MeshSource| matches!(m, MeshSource::Gltf { path, .. } if path == model);
    if current.is_some_and(|l| !l.levels.iter().all(|level| from_model(&level.mesh))) {
        return None;
    }
    let wanted = groups.iter().find(|g| g.primary == node).map(|g| {
        let mut lod = ember_runtime::lod::group_component(g, model);
        if let Some(old) = current {
            for (new, previous) in lod.levels.iter_mut().zip(&old.levels) {
                new.screen_size = previous.screen_size;
            }
            lod.cull_screen_size = old.cull_screen_size;
            lod.cull_distance = old.cull_distance;
            lod.hysteresis = old.hysteresis;
            lod.force_level = old.force_level;
        }
        lod
    });
    (wanted.as_ref() != current).then_some(wanted)
}

/// Applies [`synced_lod`] to the entity records of a scene or prefab file. Returns how many
/// changed.
fn sync_records(
    model: &str,
    groups: &[ember_runtime::lod::LodGroup],
    records: &mut [ember_runtime::core::world::EntityRecord],
) -> usize {
    let mut changed = 0;
    for r in records {
        let Some(mr) = &r.mesh_renderer else { continue };
        if let Some(wanted) = synced_lod(model, groups, mr, r.lod.as_ref()) {
            r.lod = wanted;
            changed += 1;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    fn crate_glb() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb")
    }

    /// Texture info reads the header only: a PNG whose pixel data is cut off still
    /// reports its size, and a JPEG whose metadata pushes the frame header past the read
    /// prefix falls back to the whole file.
    #[test]
    fn texture_info_reads_headers_only() {
        let (_d, mut core) = core();
        let png =
            ember_runtime::renderer::glb::encode_png(300, 200, &vec![77; 300 * 200 * 4]).unwrap();
        // Pixel data cut off: decoding fails, the header is complete.
        let cut = &png[..png.len() - 24];
        assert!(image::load_from_memory(cut).is_err());
        core.write_asset_bytes("art/cut.png", cut).unwrap();
        let info = core.texture_info("art/cut.png").unwrap();
        assert_eq!(
            (info.width, info.height, info.format.as_str()),
            (300, 200, "PNG")
        );

        let img = image::RgbImage::from_pixel(40, 30, image::Rgb([10, 20, 30]));
        let mut jpeg = io::Cursor::new(Vec::new());
        img.write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
        let jpeg = jpeg.into_inner();
        let mut padded = jpeg[..2].to_vec();
        for _ in 0..6 {
            // APP15 segments of 65533 bytes of metadata each.
            padded.extend([0xFF, 0xEF, 0xFF, 0xFF]);
            padded.extend(std::iter::repeat_n(0u8, 0xFFFF - 2));
        }
        padded.extend(&jpeg[2..]);
        assert!(padded.len() > TEXTURE_HEADER_BYTES);
        core.write_asset_bytes("art/tagged.jpg", &padded).unwrap();
        let info = core.texture_info("art/tagged.jpg").unwrap();
        assert_eq!(
            (info.width, info.height, info.format.as_str()),
            (40, 30, "JPEG")
        );

        core.write_asset_bytes("art/fake.png", b"GIF89a....")
            .unwrap();
        assert!(core.texture_info("art/fake.png").is_err());
        core.write_asset_bytes("art/short.png", &png[..20]).unwrap();
        assert!(core.texture_info("art/short.png").is_err());
    }

    #[test]
    fn files_go_to_typed_folders_with_free_names() {
        let (_d, mut core) = core();
        let src_dir = tempfile::tempdir().unwrap();
        let wav = src_dir.path().join("Hit Sound.wav");
        std::fs::write(&wav, b"RIFF").unwrap();
        let png = src_dir.path().join("bricks.png");
        std::fs::write(&png, b"png").unwrap();
        let r = core
            .import_files(&[wav.clone(), png], &ImportOptions::default())
            .unwrap();
        assert_eq!(
            r.imported,
            vec!["assets/audio/Hit Sound.wav", "assets/textures/bricks.png"]
        );
        let again = core
            .import_files(std::slice::from_ref(&wav), &ImportOptions::default())
            .unwrap();
        assert_eq!(again.imported, vec!["assets/audio/Hit Sound (2).wav"]);
        let into = ImportOptions {
            dest_dir: Some("sfx".into()),
            ..ImportOptions::default()
        };
        assert_eq!(
            core.import_files(&[wav], &into).unwrap().imported,
            vec!["sfx/Hit Sound.wav"]
        );
        assert_eq!(
            std::fs::read(core.project_dir.join("sfx/Hit Sound.wav")).unwrap(),
            b"RIFF"
        );
    }

    #[test]
    fn bad_sources_are_refused() {
        let (_d, mut core) = core();
        let src_dir = tempfile::tempdir().unwrap();
        let o = ImportOptions::default();
        assert!(core.import_files(&[], &o).is_err());
        assert!(
            core.import_files(&[src_dir.path().to_path_buf()], &o)
                .is_err(),
            "folder"
        );
        let hidden = src_dir.path().join(".secret");
        std::fs::write(&hidden, b"x").unwrap();
        assert!(core.import_files(&[hidden], &o).is_err());
        let settings = src_dir.path().join("a.glb.import.ron");
        std::fs::write(&settings, b"()").unwrap();
        assert!(core.import_files(&[settings], &o).is_err());
        assert!(
            core.import_files(&[src_dir.path().join("missing.png")], &o)
                .is_err()
        );
        let ok = src_dir.path().join("ok.png");
        std::fs::write(&ok, b"x").unwrap();
        let hidden_dest = ImportOptions {
            dest_dir: Some(".git/hooks".into()),
            ..ImportOptions::default()
        };
        assert!(
            core.import_files(std::slice::from_ref(&ok), &hidden_dest)
                .is_err()
        );
        let escape = ImportOptions {
            dest_dir: Some("../outside".into()),
            ..ImportOptions::default()
        };
        assert!(
            core.import_files(std::slice::from_ref(&ok), &escape)
                .is_err()
        );
        // One bad file among good ones is a warning, not a failure.
        let r = core
            .import_files(&[ok, src_dir.path().join("missing.png")], &o)
            .unwrap();
        assert_eq!(r.imported.len(), 1);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    }

    #[test]
    fn gltf_dependencies_are_found_and_checked() {
        let doc = br#"{"buffers":[{"uri":"mesh.bin"},{"uri":"data:application/octet-stream;base64,AAAA"}],
            "images":[{"uri":"tex/My%20Wood.png"},{"uri":"../../etc/passwd"},{"uri":"/abs.png"},
            {"uri":"C:/win.png"},{"uri":"mesh.bin"},{"bufferView":0}]}"#;
        let (safe, rejected) = gltf_dependencies(doc);
        assert_eq!(safe, vec!["mesh.bin", "tex/My Wood.png"]);
        assert_eq!(rejected.len(), 3, "{rejected:?}");
        assert_eq!(gltf_dependencies(b"not json"), (vec![], vec![]));
        // A .glb's JSON chunk is read too (the repository's crate embeds everything).
        let (glb, _) = gltf_dependencies(&std::fs::read(crate_glb()).unwrap());
        assert!(glb.is_empty());
        assert_eq!(percent_decode("a%2Fb%zz%"), "a/b%zz%");
    }

    #[test]
    fn gltf_files_bring_their_buffers_and_images() {
        let (_d, mut core) = core();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("tex")).unwrap();
        std::fs::write(src.path().join("mesh.bin"), b"bin").unwrap();
        std::fs::write(src.path().join("tex/wood.png"), b"png").unwrap();
        let gltf = src.path().join("chair.gltf");
        std::fs::write(
            &gltf,
            br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"mesh.bin","byteLength":3}],
                "images":[{"uri":"tex/wood.png"},{"uri":"gone.png"}]}"#,
        )
        .unwrap();
        let r = core
            .import_files(std::slice::from_ref(&gltf), &ImportOptions::default())
            .unwrap();
        assert_eq!(r.imported, vec!["assets/models/chair/chair.gltf"]);
        assert_eq!(
            r.dependencies,
            vec![
                "assets/models/chair/mesh.bin",
                "assets/models/chair/tex/wood.png"
            ]
        );
        assert!(
            r.warnings.iter().any(|w| w.contains("gone.png")),
            "{:?}",
            r.warnings
        );
        // A second copy gets its own folder: nothing is overwritten.
        let r2 = core
            .import_files(&[gltf], &ImportOptions::default())
            .unwrap();
        assert_eq!(r2.imported, vec!["assets/models/chair (2)/chair.gltf"]);
    }

    /// A file name with a backslash (a valid name on Unix; built at run time because the
    /// literal looks like an absolute path).
    #[cfg(unix)]
    fn backslashed(dir: &Path, name: &str) -> PathBuf {
        dir.join(format!("{}{name}", '\\'))
    }

    /// A name that normalizes to an existing path never replaces it (a `\` in a file name
    /// used to become a folder separator after the collision check).
    #[cfg(unix)]
    #[test]
    fn backslash_names_never_overwrite_project_files() {
        let (d, mut core) = core();
        std::fs::create_dir_all(d.path().join("assets/textures")).unwrap();
        std::fs::write(d.path().join("assets/textures/bricks.png"), b"mine").unwrap();
        std::fs::create_dir_all(d.path().join("scenes")).unwrap();
        std::fs::write(d.path().join("scenes/main.scene.ron"), b"scene").unwrap();
        let src = tempfile::tempdir().unwrap();
        let bricks = backslashed(src.path(), "bricks.png");
        std::fs::write(&bricks, b"theirs").unwrap();
        let scene = backslashed(src.path(), "main.scene.ron");
        std::fs::write(&scene, b"other").unwrap();
        let r = core
            .import_files(&[bricks, scene], &ImportOptions::default())
            .unwrap();
        assert_eq!(
            r.imported,
            vec!["assets/textures/_bricks.png", "scenes/_main.scene.ron"]
        );
        assert_eq!(
            std::fs::read(d.path().join("assets/textures/bricks.png")).unwrap(),
            b"mine"
        );
        assert_eq!(
            std::fs::read(d.path().join("scenes/main.scene.ron")).unwrap(),
            b"scene"
        );
        assert_eq!(project_file_name("a\\b/c:d\u{7}.png"), "a_b_c_d_.png");
    }

    /// A `.gltf` whose folder name exists as a file, or a name colliding with an existing
    /// folder, gets a fresh place; files are never replaced.
    #[cfg(unix)]
    #[test]
    fn gltf_folders_use_the_full_stem_and_never_replace_files() {
        let (d, mut core) = core();
        std::fs::create_dir_all(d.path().join("assets/models/chair")).unwrap();
        std::fs::write(d.path().join("assets/models/chair/mesh.bin"), b"old").unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("mesh.bin"), b"new").unwrap();
        let body = br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"mesh.bin","byteLength":3}]}"#;
        let v1 = src.path().join("chair.v1.gltf");
        std::fs::write(&v1, body).unwrap();
        let slash = backslashed(src.path(), "chair.gltf");
        std::fs::write(&slash, body).unwrap();
        let r = core
            .import_files(&[v1, slash], &ImportOptions::default())
            .unwrap();
        assert_eq!(
            r.imported,
            vec![
                "assets/models/chair.v1/chair.v1.gltf",
                "assets/models/_chair/_chair.gltf"
            ]
        );
        assert_eq!(
            std::fs::read(d.path().join("assets/models/chair/mesh.bin")).unwrap(),
            b"old"
        );
        assert_eq!(file_stem("tree.v2.glb"), "tree.v2");
        assert_eq!(file_stem(".glb"), "model");
        assert_eq!(file_stem("plain"), "plain");
    }

    /// Dependencies that are symbolic links (or reached through one) are not copied: the
    /// import must not pull files from elsewhere on disk into the project.
    #[cfg(unix)]
    #[test]
    fn symlinked_dependencies_are_refused() {
        let (d, mut core) = core();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.png"), b"secret").unwrap();
        let src = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.png"),
            src.path().join("tex.png"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), src.path().join("linked")).unwrap();
        std::fs::write(src.path().join("mesh.bin"), b"bin").unwrap();
        let gltf = src.path().join("door.gltf");
        std::fs::write(
            &gltf,
            br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"mesh.bin","byteLength":3}],
                "images":[{"uri":"tex.png"},{"uri":"linked/secret.png"}]}"#,
        )
        .unwrap();
        let r = core
            .import_files(&[gltf], &ImportOptions::default())
            .unwrap();
        assert_eq!(r.dependencies, vec!["assets/models/door/mesh.bin"]);
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
        assert!(!d.path().join("assets/models/door/tex.png").exists());
        assert!(!d.path().join("assets/models/door/linked").exists());
    }

    #[test]
    fn model_imports_store_settings_and_extract_materials() {
        let (_d, mut core) = core();
        let options = ImportOptions {
            scale: 0.01,
            up_axis: UpAxis::Z,
            extract_materials: true,
            ..ImportOptions::default()
        };
        let r = core.import_files(&[crate_glb()], &options).unwrap();
        let model = &r.imported[0];
        assert_eq!(model, "assets/models/textured_crate.glb");
        assert_eq!(r.materials.len(), 1, "{r:?}");
        assert!(!r.textures.is_empty(), "embedded textures extracted");
        assert!(core.assets.exists(&settings_path(model)));
        let s = core.model_import_settings(model).unwrap();
        assert_eq!(s.scale, 0.01);
        assert_eq!(s.up_axis, UpAxis::Z);
        assert_eq!(s.materials, vec![Some(r.materials[0].clone())]);
        // The extracted material keeps the model's textures.
        let m = core.read_material(&r.materials[0]).unwrap();
        assert!(m.base_color_texture.is_some() && m.metallic_roughness_texture.is_some());
    }

    #[test]
    fn per_file_overrides_change_only_their_model() {
        let (d, mut core) = core();
        // Two copies of the model, the second "in centimetres and Z-up".
        let src = crate_glb();
        let other = d.path().join("outside_cm.glb");
        std::fs::copy(&src, &other).unwrap();
        let mut options = ImportOptions {
            scale: 2.0,
            ..ImportOptions::default()
        };
        options.per_file.insert(
            other.clone(),
            ImportFileOverride {
                scale: Some(0.01),
                up_axis: Some(UpAxis::Z),
                extract_materials: None,
            },
        );
        // Not finite: the file falls back to 1 instead of a broken model.
        options.per_file.insert(
            PathBuf::from("/nowhere.glb"),
            ImportFileOverride {
                scale: Some(f32::NAN),
                ..ImportFileOverride::default()
            },
        );
        assert_eq!(options.for_file(Path::new("/nowhere.glb")).scale, 1.0);
        let r = core.import_files(&[src, other], &options).unwrap();
        assert_eq!(r.imported.len(), 2);
        let a = core.model_import_settings(&r.imported[0]).unwrap();
        let b = core.model_import_settings(&r.imported[1]).unwrap();
        assert_eq!((a.scale, a.up_axis), (2.0, UpAxis::Y), "the batch's values");
        assert_eq!((b.scale, b.up_axis), (0.01, UpAxis::Z), "its own values");
    }

    #[test]
    fn settings_are_validated_and_defaults_remove_the_file() {
        let (_d, mut core) = core();
        let r = core
            .import_files(&[crate_glb()], &ImportOptions::default())
            .unwrap();
        let model = r.imported[0].clone();
        assert!(
            !core.assets.exists(&settings_path(&model)),
            "defaults need no file"
        );
        let s = core
            .set_model_import_settings(
                &model,
                ModelImportSettings {
                    scale: f32::NAN,
                    up_axis: UpAxis::Z,
                    materials: vec![Some("../x.material.ron".into()), None],
                    ..ModelImportSettings::default()
                },
            )
            .unwrap();
        assert_eq!(s.scale, 1.0);
        assert_eq!(s.materials, vec![None, None]);
        assert!(core.assets.exists(&settings_path(&model)));
        core.set_model_import_settings(&model, ModelImportSettings::default())
            .unwrap();
        assert!(!core.assets.exists(&settings_path(&model)));
        assert!(core.model_import_settings("a.png").is_err());
        assert!(
            core.set_model_import_settings("missing.glb", ModelImportSettings::default())
                .is_err()
        );
        // A broken file is an error, not silently the defaults.
        std::fs::write(
            core.project_dir.join(settings_path(&model)),
            "(scale: \"x\")",
        )
        .unwrap();
        assert!(core.model_import_settings(&model).is_err());
        let huge = ModelImportSettings {
            scale: 1e9,
            ..ModelImportSettings::default()
        };
        assert_eq!(huge.sanitized().scale, 1e4);
    }

    /// A model's import settings follow it through a rename and its undo and
    /// redo, however large the model (renames undo by moving it, never by
    /// keeping its bytes), so they never end up beside a missing file.
    #[test]
    fn settings_follow_a_large_model_through_undo_and_redo() {
        let (d, mut core) = core();
        let big = std::fs::File::create(d.path().join("big.glb")).unwrap();
        big.set_len(200 << 20).unwrap();
        drop(big);
        std::fs::write(d.path().join("big.glb.import.ron"), "(scale: 2.0)").unwrap();
        core.rename_asset("big.glb", "moved.glb").unwrap();
        assert!(d.path().join("moved.glb.import.ron").is_file());
        core.undo().unwrap();
        assert!(d.path().join("big.glb").is_file(), "moved back");
        assert!(d.path().join("big.glb.import.ron").is_file());
        assert!(!d.path().join("moved.glb.import.ron").exists());
        core.redo().unwrap();
        assert!(d.path().join("moved.glb").is_file());
        assert!(d.path().join("moved.glb.import.ron").is_file());
        assert!(!d.path().join("big.glb.import.ron").exists());
    }

    /// Moving extracted materials or their textures rewrites the references in import
    /// settings and material assets, so slots placed later still resolve.
    #[test]
    fn moves_rewrite_import_settings_and_materials() {
        let (d, mut core) = core();
        std::fs::create_dir_all(d.path().join("m")).unwrap();
        std::fs::write(d.path().join("m/t.png"), b"png").unwrap();
        core.create_material(
            "m/a.material.ron",
            Some(serde_json::json!({"base_color_texture": "m/t.png"})),
            false,
        )
        .unwrap();
        std::fs::write(d.path().join("x.glb"), b"glb").unwrap();
        core.set_model_import_settings(
            "x.glb",
            ModelImportSettings {
                materials: vec![Some("m/a.material.ron".into())],
                ..ModelImportSettings::default()
            },
        )
        .unwrap();
        core.rename_asset("m/t.png", "m/tex.png").unwrap();
        assert_eq!(
            core.read_material("m/a.material.ron")
                .unwrap()
                .base_color_texture
                .as_deref(),
            Some("m/tex.png")
        );
        core.rename_asset("m", "mats").unwrap();
        assert_eq!(
            core.model_import_settings("x.glb").unwrap().materials,
            vec![Some("mats/a.material.ron".to_string())]
        );
        assert_eq!(
            core.read_material("mats/a.material.ron")
                .unwrap()
                .base_color_texture
                .as_deref(),
            Some("mats/tex.png")
        );
        // One undo step puts both back.
        core.undo().unwrap();
        assert_eq!(
            core.model_import_settings("x.glb").unwrap().materials,
            vec![Some("m/a.material.ron".to_string())]
        );
        assert_eq!(
            core.read_material("m/a.material.ron")
                .unwrap()
                .base_color_texture
                .as_deref(),
            Some("m/tex.png")
        );
    }

    #[test]
    fn up_axis_and_scale_transform_the_root_only_in_older_settings() {
        let s = ModelImportSettings {
            scale: 0.5,
            up_axis: UpAxis::Z,
            ..ModelImportSettings::default()
        };
        assert!(s.changes_transform());
        let base = ember_runtime::core::Transform::from_translation(Vec3::new(1.0, 2.0, 3.0));
        // Baked into the model: the instance's root is left alone.
        assert_eq!(EditorCore::imported_root_transform(&s, base), base);
        let s = ModelImportSettings { baked: false, ..s };
        let t = EditorCore::imported_root_transform(&s, base);
        assert_eq!(t.translation, base.translation);
        assert_eq!(t.scale, Vec3::splat(0.5));
        // Z-up content: the model's +Z becomes the world's +Y.
        let up = t.rotation * Vec3::Z;
        assert!((up - Vec3::Y).length() < 1e-5, "{up}");
        assert!(!ModelImportSettings::default().changes_transform());
        assert_eq!(numbered("a.scene.ron", 3), "a (3).scene.ron");
        assert_eq!(numbered("README", 2), "README (2)");
        assert!(is_import_settings("m/a.GLB.import.ron"));
        assert_eq!(default_import_dir("x.material.ron"), "assets/materials");
        assert_eq!(default_import_dir("Song.OGG"), "assets/audio");
    }

    /// A folder imports everything below it with its layout: a `.gltf` stays beside its
    /// buffers and images (copied once), hidden files stay behind.
    #[test]
    fn folders_import_with_their_layout() {
        let (d, mut core) = core();
        let src = tempfile::tempdir().unwrap();
        let kit = src.path().join("Fence Kit");
        std::fs::create_dir_all(kit.join("models/tex")).unwrap();
        std::fs::create_dir_all(kit.join(".git")).unwrap();
        std::fs::write(kit.join(".git/HEAD"), b"ref").unwrap();
        std::fs::write(kit.join(".DS_Store"), b"x").unwrap();
        std::fs::write(kit.join("readme.txt"), b"hi").unwrap();
        std::fs::write(kit.join("models/post.bin"), b"bin").unwrap();
        std::fs::write(kit.join("models/tex/wood.png"), b"png").unwrap();
        std::fs::write(
            kit.join("models/post.gltf"),
            br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"post.bin","byteLength":3}],
                "images":[{"uri":"tex/wood.png"}]}"#,
        )
        .unwrap();
        let (found, more) = collect_folder(&kit, 100);
        assert!(!more);
        assert_eq!(found.len(), 4, "{found:?}");
        assert!(collect_folder(&kit, 2).1, "more than the limit");

        let r = core
            .import_files(std::slice::from_ref(&kit), &ImportOptions::default())
            .unwrap();
        let mut imported = r.imported.clone();
        imported.sort();
        assert_eq!(
            imported,
            [
                "assets/Fence Kit/models/post.bin",
                "assets/Fence Kit/models/post.gltf",
                "assets/Fence Kit/models/tex/wood.png",
                "assets/Fence Kit/readme.txt",
            ]
        );
        assert!(
            r.dependencies.is_empty(),
            "listed files are not copied twice"
        );
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!d.path().join("assets/Fence Kit/.DS_Store").exists());
        // Picked files of a kept folder (the dialog's list), into a destination; a second
        // import never merges into the first.
        let options = ImportOptions {
            dest_dir: Some("art".into()),
            folders: vec![kit.clone()],
            ..ImportOptions::default()
        };
        let picked = [kit.join("models/post.gltf"), kit.join("readme.txt")];
        let r = core.import_files(&picked, &options).unwrap();
        assert_eq!(
            r.imported,
            ["art/Fence Kit/models/post.gltf", "art/Fence Kit/readme.txt"]
        );
        assert_eq!(
            r.dependencies,
            [
                "art/Fence Kit/models/post.bin",
                "art/Fence Kit/models/tex/wood.png"
            ],
            "dependencies left off the list still come along, in place"
        );
        let again = core
            .import_files(std::slice::from_ref(&kit), &ImportOptions::default())
            .unwrap();
        assert!(again.imported[0].starts_with("assets/Fence Kit (2)/"));
        let empty = src.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(
            core.import_files(&[empty], &ImportOptions::default())
                .is_err()
        );
    }

    /// Writes `<name>.obj` (one quad per material) and its `.mtl` into `dir`:
    /// `mats` lists (material name, diffuse grey, diffuse texture file).
    fn kit_piece(dir: &Path, name: &str, mats: &[(&str, f32, Option<&str>)]) -> PathBuf {
        let mut obj = format!("mtllib {name}.mtl\no {name}\nvt 0 0\nvt 1 0\nvt 1 1\n");
        let mut mtl = String::new();
        for (i, (m, grey, tex)) in mats.iter().enumerate() {
            let x = i as f32 * 2.0;
            obj.push_str(&format!(
                "v {x} 0 0\nv {} 0 0\nv {} 1 0\nusemtl {m}\nf {}/1 {}/2 {}/3\n",
                x + 1.0,
                x + 1.0,
                i * 3 + 1,
                i * 3 + 2,
                i * 3 + 3
            ));
            mtl.push_str(&format!("newmtl {m}\nKd {grey} {grey} {grey}\n"));
            if let Some(t) = tex {
                mtl.push_str(&format!("map_Kd {t}\n"));
            }
        }
        std::fs::write(dir.join(format!("{name}.mtl")), mtl).unwrap();
        let path = dir.join(format!("{name}.obj"));
        std::fs::write(&path, obj).unwrap();
        path
    }

    /// A kit of models sharing materials imports each material once (Unreal's
    /// "use existing"): a named material uses the project's material of that
    /// name, an exporter default name only an identical one.
    #[test]
    fn imported_kits_reuse_existing_materials() {
        let (d, mut core) = core();
        // The artist already made (and tuned) a Brick material.
        core.create_material(
            "assets/materials/Brick.material.ron",
            Some(serde_json::json!({"roughness": 0.95})),
            false,
        )
        .unwrap();
        let src = tempfile::tempdir().unwrap();
        let png = ember_runtime::renderer::glb::encode_png(2, 2, &[90; 16]).unwrap();
        std::fs::write(src.path().join("stone.png"), &png).unwrap();
        let wall = kit_piece(
            src.path(),
            "wall",
            &[
                ("Stone", 0.5, Some("stone.png")),
                ("Material.001", 0.8, None),
            ],
        );
        let floor = kit_piece(
            src.path(),
            "floor",
            &[
                ("stone", 0.3, Some("stone.png")),
                ("Material.001", 0.8, None),
                ("Brick", 0.7, None),
            ],
        );
        let door = kit_piece(src.path(), "door", &[("Material.001", 0.2, None)]);
        let options = ImportOptions {
            extract_materials: true,
            ..ImportOptions::default()
        };
        assert!(options.reuse_materials, "on by default");
        let r = core
            .import_files(&[wall.clone(), floor.clone(), door.clone()], &options)
            .unwrap();
        let wall_mats = "assets/models/wall_materials";
        assert_eq!(
            r.materials,
            [
                format!("{wall_mats}/Stone.material.ron"),
                format!("{wall_mats}/Material_001.material.ron"),
                "assets/models/door_materials/Material_001.material.ron".to_string(),
            ],
            "the floor made no copies; the door's Material.001 differs"
        );
        assert_eq!(r.reused_materials, ["assets/materials/Brick.material.ron"]);
        assert_eq!(r.textures.len(), 1, "the stone texture once");
        let floor_uses = core
            .model_import_settings("assets/models/floor.glb")
            .unwrap()
            .materials;
        assert_eq!(
            floor_uses,
            [
                Some(format!("{wall_mats}/Stone.material.ron")),
                Some(format!("{wall_mats}/Material_001.material.ron")),
                Some("assets/materials/Brick.material.ron".to_string()),
            ]
        );
        assert!(!d.path().join("assets/models/floor_materials").exists());
        assert_eq!(
            core.read_material("assets/materials/Brick.material.ron")
                .unwrap()
                .roughness,
            0.95,
            "the artist's material is used as it is"
        );

        // Unticked: every model gets copies of its own, as before.
        let (_d2, mut core2) = self::core();
        let options = ImportOptions {
            extract_materials: true,
            reuse_materials: false,
            ..ImportOptions::default()
        };
        let r = core2.import_files(&[wall, floor], &options).unwrap();
        assert_eq!(r.materials.len(), 5);
        assert!(r.reused_materials.is_empty());
        assert!(
            r.materials
                .iter()
                .any(|m| m.starts_with("assets/models/floor_materials/"))
        );
    }

    /// An `.obj` becomes a `.glb` with its materials and textures (found beside the model
    /// even when the `.mtl` names them by a path of another machine).
    #[test]
    fn obj_models_are_converted_to_glb() {
        let (d, mut core) = core();
        let src = tempfile::tempdir().unwrap();
        std::fs::write(
            src.path().join("crate.obj"),
            "mtllib crate.mtl\no Crate\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\n\
             vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nusemtl wood\nf 1/1 2/2 3/3 4/4\n",
        )
        .unwrap();
        std::fs::write(
            src.path().join("crate.mtl"),
            "newmtl wood\nKd 0.6 0.4 0.2\nmap_Kd C:\\Users\\artist\\crate_diffuse.png\n\
             map_Bump missing_normal.png\n",
        )
        .unwrap();
        let png = ember_runtime::renderer::glb::encode_png(2, 2, &[200; 16]).unwrap();
        std::fs::write(src.path().join("crate_diffuse.png"), png).unwrap();
        let options = ImportOptions {
            extract_materials: true,
            scale: 0.01,
            ..ImportOptions::default()
        };
        let r = core
            .import_files(&[src.path().join("crate.obj")], &options)
            .unwrap();
        assert_eq!(r.imported, ["assets/models/crate.glb"]);
        assert_eq!(r.converted, ["crate.obj -> assets/models/crate.glb"]);
        assert!(
            r.warnings.iter().any(|w| w.contains("missing_normal.png")),
            "{:?}",
            r.warnings
        );
        assert_eq!(r.materials.len(), 1, "the wood material was extracted");
        assert_eq!(r.textures.len(), 1, "with its texture");
        let settings = core
            .model_import_settings("assets/models/crate.glb")
            .unwrap();
        assert_eq!(settings.scale, 0.01);
        let bytes = std::fs::read(d.path().join("assets/models/crate.glb")).unwrap();
        let scene = ember_runtime::renderer::gltf_import::parse_gltf(&bytes, &|_| None).unwrap();
        assert_eq!(scene.nodes[0].name, "Crate");
        assert_eq!(scene.materials[0].name, "wood");
        assert!(scene.materials[0].base_color_texture.is_some());
        // A broken OBJ is an error, not a file.
        std::fs::write(src.path().join("bad.obj"), "v 1 2 3\n").unwrap();
        assert!(
            core.import_files(&[src.path().join("bad.obj")], &ImportOptions::default())
                .is_err()
        );
        assert!(!d.path().join("assets/models/bad.glb").exists());
        assert_eq!(default_import_dir("Tree.OBJ"), "assets/models");
    }
}

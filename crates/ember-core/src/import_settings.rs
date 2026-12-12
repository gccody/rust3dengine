//! Per-asset import settings: how a texture or a glTF model is turned into GPU data.
//!
//! Settings live next to their asset in `<asset>.import.ron` (`textures/rock.png.import.ron`,
//! `models/crate.glb.import.ron`). They are part of the project, not of the editor: the
//! runtime reads them through the [`AssetSource`] every time it loads the asset, so the
//! editor, the player and exported games (the files are packed with their asset) all
//! decode the same texture size and colour space and generate the same normals, tangents
//! and levels of detail. A missing file means the defaults; the editor deletes the file when
//! the settings return to them, so most assets have none.
//!
//! The files come from users and other tools, so reading them is bounded
//! ([`MAX_SETTINGS_BYTES`]) and every value is sanitized ([`TextureImportSettings::sanitized`],
//! [`ModelImportSettings::sanitized`]) before anything uses it.
//!
//! * [`TextureImportSettings`]: colour space (automatic by use, or forced sRGB / linear),
//!   largest edge (downscaled on load), mipmaps and GPU block compression.
//! * [`ModelImportSettings`]: placement (scale, up axis, extracted materials, generated
//!   colliders), geometry processing (normals, tangents, mesh optimisation, generated
//!   levels of detail), the size and compression of the images embedded in the model, and
//!   the animations it borrows from other models ([`AnimationSource`], retargeted when the
//!   model's clips load).

use std::collections::BTreeMap;

use glam::Quat;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::assets::AssetSource;
use crate::lookdev;

/// Suffix of an asset's import settings file (`models/crate.glb.import.ron`).
pub const IMPORT_SUFFIX: &str = ".import.ron";
/// Largest import settings file read.
pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;
/// The choices of [`TextureImportSettings::max_size`] (largest edge in pixels).
pub const TEXTURE_SIZES: [u32; 9] = [32, 64, 128, 256, 512, 1024, 2048, 4096, 8192];
/// Most levels of detail generated per mesh ([`ModelImportSettings::lod_count`]).
pub const MAX_GENERATED_LODS: u32 = 4;
/// Most models a model borrows animations from ([`ModelImportSettings::animation_sources`]).
pub const MAX_ANIMATION_SOURCES: usize = 16;
/// Most entries of one [`AnimationSource::bone_map`].
pub const MAX_BONE_MAP_ENTRIES: usize = 1024;
/// Longest bone or clip name kept in an [`AnimationSource`].
pub const MAX_BONE_NAME_LEN: usize = 256;

/// Why an import settings file could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImportSettingsError {
    /// The file could not be read.
    #[error("{path}: {message}")]
    Io {
        /// Settings path.
        path: String,
        /// Error description.
        message: String,
    },
    /// The file is larger than [`MAX_SETTINGS_BYTES`].
    #[error("{0} is larger than 64 KiB")]
    TooLarge(String),
    /// The file is not UTF-8 or not valid RON for the settings.
    #[error("{path}: {message}")]
    Parse {
        /// Settings path.
        path: String,
        /// Parser message.
        message: String,
    },
}

/// The import settings path of an asset.
#[must_use]
pub fn settings_path(asset: &str) -> String {
    format!("{asset}{IMPORT_SUFFIX}")
}

/// Whether a project path is an import settings file.
#[must_use]
pub fn is_import_settings(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(IMPORT_SUFFIX)
}

/// Whether a path names a glTF model.
#[must_use]
pub fn is_model_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.ends_with(".glb") || p.ends_with(".gltf")
}

/// Whether a path names a texture image (PNG or JPEG).
#[must_use]
pub fn is_texture_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.ends_with(".png") || p.ends_with(".jpg") || p.ends_with(".jpeg")
}

/// Whether an asset of this path can have import settings (textures and models).
#[must_use]
pub fn has_import_settings(path: &str) -> bool {
    is_model_path(path) || is_texture_path(path)
}

/// Reads and parses the settings file at `settings` (`None` when it does not exist).
///
/// # Errors
/// A file that cannot be read, is too large, or does not parse.
pub fn read_settings<T: DeserializeOwned>(
    assets: &dyn AssetSource,
    settings: &str,
) -> Result<Option<T>, ImportSettingsError> {
    if !assets.exists(settings) {
        return Ok(None);
    }
    if assets
        .size(settings)
        .is_some_and(|s| s > MAX_SETTINGS_BYTES as u64)
    {
        return Err(ImportSettingsError::TooLarge(settings.to_string()));
    }
    let bytes = assets.read(settings).map_err(|e| ImportSettingsError::Io {
        path: settings.to_string(),
        message: e.to_string(),
    })?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(ImportSettingsError::TooLarge(settings.to_string()));
    }
    let text = String::from_utf8(bytes).map_err(|_| ImportSettingsError::Parse {
        path: settings.to_string(),
        message: "the file is not UTF-8".into(),
    })?;
    ron::Options::default()
        .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
        .from_str(&text)
        .map(Some)
        .map_err(|e| ImportSettingsError::Parse {
            path: settings.to_string(),
            message: e.to_string(),
        })
}

/// The settings as the text of a settings file: a comment line, then pretty RON.
///
/// # Errors
/// Serialization failures (not expected for these plain types).
pub fn settings_text<T: Serialize>(header: &str, settings: &T) -> Result<String, String> {
    let config = ron::ser::PrettyConfig::default()
        .struct_names(false)
        .indentor("  ".to_string());
    let body = ron::ser::to_string_pretty(settings, config).map_err(|e| e.to_string())?;
    Ok(format!("// {header}\n{body}\n"))
}

// ---------------------------------------------------------------------------------- textures

/// How a texture's colour values are decoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColorSpace {
    /// By use: base colour and emissive textures are sRGB, normal, metallic-roughness and
    /// occlusion maps linear. A file whose name says it is a data map (`rock_normal.png`,
    /// `metal_rough.png`, `_ao`, `_orm`, ...) is linear even where colour is expected.
    #[default]
    Auto,
    /// Always sRGB colour.
    Srgb,
    /// Always linear data.
    Linear,
}

impl ColorSpace {
    /// Every choice, in menu order.
    pub const ALL: [Self; 3] = [Self::Auto, Self::Srgb, Self::Linear];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (by use)",
            Self::Srgb => "sRGB (colour)",
            Self::Linear => "Linear (data)",
        }
    }
}

/// What a texture is sampled as. Decides its colour space under [`ColorSpace::Auto`] and its
/// compressed format ([`TextureCompression`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TextureUse {
    /// Colour: base colour, emissive, particle and decal colour textures (sRGB).
    Color,
    /// Linear data: metallic-roughness and occlusion maps.
    Data,
    /// A tangent-space normal map (linear; compressed as two channels).
    Normal,
}

impl TextureUse {
    /// Whether this use expects sRGB colour.
    #[must_use]
    pub fn srgb(self) -> bool {
        self == Self::Color
    }

    /// The use the name of an image suggests when nothing references it
    /// ([`data_map_kind`]): normal maps, other data maps, else colour.
    #[must_use]
    pub fn from_name(path: &str) -> Self {
        match data_map_kind(path) {
            Some("normal map") => Self::Normal,
            Some(_) => Self::Data,
            None => Self::Color,
        }
    }
}

/// Whether a texture is stored GPU block-compressed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextureCompression {
    /// Compressed when it has mipmaps: BC7 for colour and data maps, BC5 for normal maps
    /// (a quarter of the memory of RGBA8). Textures without mipmaps (pixel art, UI images
    /// shown at their own size) stay exact, and devices without BC support load RGBA8.
    #[default]
    Auto,
    /// Never compressed (RGBA8, exact texels).
    Off,
}

impl TextureCompression {
    /// Every choice, in menu order.
    pub const ALL: [Self; 2] = [Self::Auto, Self::Off];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (BC7 / BC5)",
            Self::Off => "Off (RGBA8)",
        }
    }
}

/// Rounds a largest-edge setting down to one of [`TEXTURE_SIZES`] (sizes below the smallest
/// become the smallest).
fn sanitized_size(size: Option<u32>) -> Option<u32> {
    size.map(|s| {
        TEXTURE_SIZES
            .iter()
            .rev()
            .copied()
            .find(|&c| c <= s)
            .unwrap_or(TEXTURE_SIZES[0])
    })
}

/// What the name of a texture says it contains when it is a data map (`"normal map"`,
/// `"roughness"`, ...), from the words of its file name (`rock_Normal.png`, `wall-nrm.jpg`,
/// `brick_ORM.png`). `None` for anything else, including plain colour textures.
///
/// Only the *last meaningful word* of the file stem decides: texture sets name the map
/// last (`metal_plate_diff_2k`, `rock_nor_gl_4k`, `bump_map_color`), while earlier words
/// usually describe the material (`rough_plasterbrick_diff`, `height_fog_gradient`) and
/// must not turn a colour texture linear. Resolution tokens (`2k`), numbers (`02`), API
/// qualifiers (`gl`, `dx`) and a trailing `map` are skipped first; a colour word
/// (`diff`, `albedo`, `color`, ...) in that position always means colour.
#[must_use]
pub fn data_map_kind(path: &str) -> Option<&'static str> {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file).to_ascii_lowercase();
    let words: Vec<&str> = stem
        .split(['_', '-', ' ', '.'])
        .filter(|w| !w.is_empty() && !is_filler_word(w))
        .collect();
    let (&last, rest) = words.split_last()?;
    match last {
        "normal" | "normals" | "normalmap" | "nrm" | "nor" | "norm" | "normalgl" | "normaldx" => {
            Some("normal map")
        }
        // A lone `n` only after other words (`rock_n.png`), never on its own.
        "n" if !rest.is_empty() => Some("normal map"),
        "rough" | "roughness" | "rgh" => Some("roughness"),
        "metal" | "metallic" | "metalness" => Some("metalness"),
        "ao" | "occlusion" | "ambientocclusion" => Some("ambient occlusion"),
        "orm" | "arm" | "mr" | "metallicroughness" | "occlusionroughnessmetallic" => {
            Some("packed data")
        }
        "height" | "displacement" | "disp" | "bump" | "mask" => Some("data"),
        // Colour words (`diff`, `diffuse`, `albedo`, `basecolor`, `color`, `col`) and
        // everything else.
        _ => None,
    }
}

/// Words of a texture name that say nothing about its content: resolutions (`2k`),
/// numbers (`02`), normal-map conventions (`gl`, `dx`) and a trailing `map`.
fn is_filler_word(word: &str) -> bool {
    let digits = word.strip_suffix('k').unwrap_or(word);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        || matches!(word, "gl" | "dx" | "ogl" | "opengl" | "directx" | "map")
}

/// Import settings of a texture image (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextureImportSettings {
    /// How colour values are decoded.
    pub color_space: ColorSpace,
    /// Largest edge in pixels: bigger images are downscaled (keeping their aspect ratio)
    /// when loaded. `None` keeps the file's size. One of [`TEXTURE_SIZES`].
    pub max_size: Option<u32>,
    /// Generate a mipmap chain (smooth minification; off only for pixel art or UI images
    /// shown at their own size).
    pub mipmaps: bool,
    /// GPU block compression.
    pub compression: TextureCompression,
}

impl Default for TextureImportSettings {
    fn default() -> Self {
        Self {
            color_space: ColorSpace::Auto,
            max_size: None,
            mipmaps: true,
            compression: TextureCompression::Auto,
        }
    }
}

impl TextureImportSettings {
    /// The settings with `max_size` rounded down to one of [`TEXTURE_SIZES`] (sizes below
    /// the smallest become the smallest).
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.max_size = sanitized_size(self.max_size);
        self
    }

    /// Whether the texture is stored block-compressed ([`TextureCompression::Auto`] with
    /// mipmaps).
    #[must_use]
    pub fn compresses(&self) -> bool {
        self.compression == TextureCompression::Auto && self.mipmaps
    }

    /// Whether these are the defaults (no file needs to be kept).
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the texture at `path` is sampled as sRGB colour where its use expects
    /// `use_srgb` (base colour and emissive slots `true`, data slots `false`).
    #[must_use]
    pub fn srgb(&self, path: &str, use_srgb: bool) -> bool {
        match self.color_space {
            ColorSpace::Srgb => true,
            ColorSpace::Linear => false,
            ColorSpace::Auto => use_srgb && data_map_kind(path).is_none(),
        }
    }

    /// The pixel size a `width × height` image is loaded at (aspect ratio kept, never
    /// below one pixel per edge).
    #[must_use]
    pub fn loaded_size(&self, width: u32, height: u32) -> (u32, u32) {
        let Some(max) = self.sanitized().max_size else {
            return (width, height);
        };
        let edge = width.max(height);
        if edge <= max || edge == 0 {
            return (width, height);
        }
        let scale = f64::from(max) / f64::from(edge);
        let fit = |v: u32| ((f64::from(v) * scale).round() as u32).clamp(1, max);
        (fit(width), fit(height))
    }
}

/// The import settings of the texture at `path` (defaults when it has none).
///
/// # Errors
/// A settings file that cannot be read or parsed.
pub fn texture_settings(
    assets: &dyn AssetSource,
    path: &str,
) -> Result<TextureImportSettings, ImportSettingsError> {
    Ok(
        read_settings::<TextureImportSettings>(assets, &settings_path(path))?
            .unwrap_or_default()
            .sanitized(),
    )
}

// ------------------------------------------------------------------------------------ models

/// The axis that points up in a model file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpAxis {
    /// Y up (glTF's convention, nothing to fix).
    #[default]
    Y,
    /// Z up: instances are turned −90° about X so the model stands upright.
    Z,
}

/// Where a model's vertex normals come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NormalsImport {
    /// The file's normals (flat normals where a mesh has none, as glTF requires).
    #[default]
    Import,
    /// Recomputed smooth normals; edges sharper than the smoothing angle stay hard.
    Smooth,
    /// Recomputed flat (faceted) normals.
    Flat,
}

impl NormalsImport {
    /// Every choice, in menu order.
    pub const ALL: [Self; 3] = [Self::Import, Self::Smooth, Self::Flat];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Import => "From the file",
            Self::Smooth => "Smooth (by angle)",
            Self::Flat => "Flat (faceted)",
        }
    }
}

/// Where a model's tangents (normal mapping) come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TangentsImport {
    /// The file's tangents, generated where a mesh has none.
    #[default]
    Import,
    /// Always generated from the normals and texture coordinates.
    Generate,
}

/// A collider added to each mesh of a model when it is placed in a scene.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CollisionImport {
    /// No collider.
    #[default]
    None,
    /// A box collider fitted to each mesh's bounds.
    Box,
    /// A convex hull of each mesh (works on moving bodies too).
    ConvexHull,
    /// The exact triangles of each mesh (static geometry only).
    Mesh,
}

impl CollisionImport {
    /// Every choice, in menu order.
    pub const ALL: [Self; 4] = [Self::None, Self::Box, Self::ConvexHull, Self::Mesh];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Box => "Box per mesh",
            Self::ConvexHull => "Convex hull per mesh",
            Self::Mesh => "Exact mesh (static only)",
        }
    }
}

/// Animations borrowed from another model: its clips, retargeted onto this model's
/// skeleton when the model's clips load (see `ember_animation::retarget`), play like the
/// model's own: in the Animator, animation graphs, sequences and scripts. Like Unreal's
/// retargeted animation assets or Godot's shared animation libraries, without copies to keep
/// in sync: re-exporting the source model updates every model using it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimationSource {
    /// The model (`.glb`/`.gltf`) whose clips are borrowed.
    pub model: String,
    /// The clips taken from it (empty: all of them).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<String>,
    /// Explicit bone matches: this model's bone name → the source model's bone name (an
    /// empty name leaves the bone out). Bones not listed match by name, then by a canonical
    /// form of the name (`LeftUpLeg` = `thigh_l`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub bone_map: BTreeMap<String, String>,
}

impl AnimationSource {
    /// The source with a valid model path (normalized; `None` for an invalid path or one
    /// that is not a glTF model), at most [`MAX_BONE_MAP_ENTRIES`] map entries and names cut
    /// to [`MAX_BONE_NAME_LEN`] bytes.
    #[must_use]
    pub fn sanitized(mut self) -> Option<Self> {
        let model = crate::assets::normalize_path(&self.model).ok()?;
        let lower = model.to_ascii_lowercase();
        if !(lower.ends_with(".glb") || lower.ends_with(".gltf")) {
            return None;
        }
        self.model = model;
        let short = |s: &str| s.len() <= MAX_BONE_NAME_LEN;
        self.clips.retain(|c| short(c) && !c.is_empty());
        self.clips.truncate(MAX_BONE_MAP_ENTRIES);
        self.bone_map = std::mem::take(&mut self.bone_map)
            .into_iter()
            .filter(|(k, v)| short(k) && short(v) && !k.is_empty())
            .take(MAX_BONE_MAP_ENTRIES)
            .collect();
        Some(self)
    }
}

/// What a model's `.import.ron` stores (see the module docs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelImportSettings {
    /// Uniform import scale of the model (0.01 for centimetre files). Part of the asset
    /// (see [`Self::baked`]): every instance shows the model at this size.
    pub scale: f32,
    /// The model's up axis (a Z-up file is turned upright as part of the asset).
    pub up_axis: UpAxis,
    /// Whether [`Self::scale`] and [`Self::up_axis`] are baked into the model when it loads
    /// ([`Self::baked_transform`]): its root nodes and their animation are scaled and turned,
    /// so every instance (placed before or after a change, by the editor, a script or a
    /// prefab) shows the model at its import size and orientation with an untouched root
    /// transform, and changing the settings updates them all, like Unreal's import uniform
    /// scale followed by a reimport. Every settings file written by the editor has it on.
    ///
    /// Off in settings files written before the import transform was part of the asset:
    /// there the scale and axis fix were applied to the root transform of each instance when
    /// it was placed, and they keep working that way (nothing loads differently) until the
    /// settings are saved again, which moves the model's instances over.
    #[serde(default)]
    pub baked: bool,
    /// Material asset per glTF material index (written by material extraction); placed
    /// instances get them as per-primitive material slots.
    pub materials: Vec<Option<String>>,
    /// The slot key ([`crate::components::material_slot_key`]) of each glTF material when
    /// its entry of `materials` was extracted, so the assets stay with their materials when
    /// a re-export reorders them (see [`Self::extracted_materials`]). Empty in settings
    /// written before keys existed (by index then).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub material_names: Vec<String>,
    /// Collider added to each mesh of a placed instance.
    pub collision: CollisionImport,
    /// Vertex normals.
    pub normals: NormalsImport,
    /// With [`NormalsImport::Smooth`]: faces meeting at a sharper angle (degrees) keep a
    /// hard edge.
    pub smoothing_angle: f32,
    /// Tangents.
    pub tangents: TangentsImport,
    /// Merge duplicate vertices, drop degenerate triangles and reorder triangles and
    /// vertices for the GPU's vertex cache.
    pub optimize: bool,
    /// Levels of detail generated per mesh by simplification (0 = none; meshes that already
    /// come with `_LOD<n>` levels keep them).
    pub lod_count: u32,
    /// Triangle count of each generated level relative to the previous one (0.5 halves).
    pub lod_reduction: f32,
    /// Largest edge of the images embedded in the model (and of the external images of a
    /// `.gltf` that have no import settings of their own): bigger ones are downscaled when
    /// loaded. `None` keeps their size. One of [`TEXTURE_SIZES`].
    pub texture_max_size: Option<u32>,
    /// GPU block compression of those images (see [`TextureCompression`]).
    pub texture_compression: TextureCompression,
    /// Models whose animations this one plays, retargeted onto its skeleton (see
    /// [`AnimationSource`]). Their clips follow the model's own; a clip whose name the
    /// model already has is skipped.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub animation_sources: Vec<AnimationSource>,
}

impl Default for ModelImportSettings {
    fn default() -> Self {
        Self {
            scale: 1.0,
            up_axis: UpAxis::Y,
            baked: true,
            materials: Vec::new(),
            material_names: Vec::new(),
            collision: CollisionImport::None,
            normals: NormalsImport::Import,
            smoothing_angle: 60.0,
            tangents: TangentsImport::Import,
            optimize: false,
            lod_count: 0,
            lod_reduction: 0.5,
            texture_max_size: None,
            texture_compression: TextureCompression::Auto,
            animation_sources: Vec::new(),
        }
    }
}

impl ModelImportSettings {
    /// Smallest and largest accepted scale.
    pub const SCALE_RANGE: (f32, f32) = (1e-4, 1e4);

    /// The extracted material asset of every glTF material of the model as it is now
    /// (`keys`: their slot keys in document order): found by key, else by index unless
    /// that entry belongs to another of the model's materials (see
    /// [`crate::components::keyed_entry`]).
    pub fn extracted_materials(&self, keys: &[String]) -> Vec<Option<String>> {
        if self.materials.is_empty() {
            return Vec::new();
        }
        let is_material = |k: &str| keys.iter().any(|m| m == k);
        (0..keys.len().max(self.materials.len()))
            .map(|g| {
                let key = keys.get(g).map_or("", String::as_str);
                let j = crate::components::keyed_entry(
                    &self.material_names,
                    self.materials.len(),
                    Some(g),
                    key,
                    is_material,
                )?;
                self.materials.get(j).cloned().flatten()
            })
            .collect()
    }
    /// Smallest and largest accepted [`Self::lod_reduction`].
    pub const LOD_REDUCTION_RANGE: (f32, f32) = (0.1, 0.9);

    /// Clamps every value into its range (1 for a non-finite scale, the default for other
    /// non-finite values) and drops material paths that are not valid material asset paths.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        let (lo, hi) = Self::SCALE_RANGE;
        self.scale = if self.scale.is_finite() {
            self.scale.clamp(lo, hi)
        } else {
            1.0
        };
        for m in &mut self.materials {
            *m = m.take().and_then(|p| lookdev::material_path(&p).ok());
        }
        // One key per material entry at most.
        self.material_names.truncate(self.materials.len());
        self.smoothing_angle = if self.smoothing_angle.is_finite() {
            self.smoothing_angle.clamp(0.0, 180.0)
        } else {
            60.0
        };
        self.lod_count = self.lod_count.min(MAX_GENERATED_LODS);
        let (lo, hi) = Self::LOD_REDUCTION_RANGE;
        self.lod_reduction = if self.lod_reduction.is_finite() {
            self.lod_reduction.clamp(lo, hi)
        } else {
            0.5
        };
        self.texture_max_size = sanitized_size(self.texture_max_size);
        self.animation_sources = std::mem::take(&mut self.animation_sources)
            .into_iter()
            .filter_map(AnimationSource::sanitized)
            .take(MAX_ANIMATION_SOURCES)
            .collect();
        self
    }

    /// The import settings the images embedded in the model are loaded with (see
    /// [`Self::texture_max_size`]); their colour space follows the material slot.
    #[must_use]
    pub fn embedded_texture_settings(&self) -> TextureImportSettings {
        TextureImportSettings {
            color_space: ColorSpace::Auto,
            max_size: sanitized_size(self.texture_max_size),
            mipmaps: true,
            compression: self.texture_compression,
        }
    }

    /// Whether these are the defaults (no file needs to be kept).
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The rotation fixing the up axis.
    #[must_use]
    pub fn rotation(&self) -> Quat {
        match self.up_axis {
            UpAxis::Y => Quat::IDENTITY,
            UpAxis::Z => Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
        }
    }

    /// Whether the scale or up axis differ from the file's (the import transform is not the
    /// identity).
    #[must_use]
    pub fn changes_transform(&self) -> bool {
        self.scale != 1.0 || self.up_axis != UpAxis::Y
    }

    /// The rotation and uniform scale baked into the model when it loads (see
    /// [`Self::baked`]); `None` when nothing is baked (identity, or older settings that
    /// apply to placed instances instead, [`Self::placement_transform`]).
    #[must_use]
    pub fn baked_transform(&self) -> Option<(Quat, f32)> {
        (self.baked && self.changes_transform()).then(|| (self.rotation(), self.scale))
    }

    /// The rotation and uniform scale a newly placed instance's root gets: only for older
    /// settings written before the import transform was baked into the model (see
    /// [`Self::baked`]); `None` otherwise.
    #[must_use]
    pub fn placement_transform(&self) -> Option<(Quat, f32)> {
        (!self.baked && self.changes_transform()).then(|| (self.rotation(), self.scale))
    }

    /// Whether loading the model changes its geometry (normals, tangents, optimisation or
    /// generated levels of detail).
    #[must_use]
    pub fn processes_geometry(&self) -> bool {
        let d = Self::default();
        self.normals != d.normals
            || self.tangents != d.tangents
            || self.optimize
            || self.lod_count > 0
    }
}

/// The import settings of the model at `path` (defaults when it has none).
///
/// # Errors
/// A settings file that cannot be read or parsed.
pub fn model_settings(
    assets: &dyn AssetSource,
    path: &str,
) -> Result<ModelImportSettings, ImportSettingsError> {
    Ok(
        read_settings::<ModelImportSettings>(assets, &settings_path(path))?
            .unwrap_or_default()
            .sanitized(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracted_materials_follow_their_names() {
        let settings = ModelImportSettings {
            materials: vec![
                Some("red.ron".into()),
                Some("blue.ron".into()),
                Some("x.ron".into()),
            ],
            material_names: vec!["red".into(), "blue".into(), String::new()],
            ..ModelImportSettings::default()
        };
        let keys = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Re-exported with the materials swapped; the unnamed one stays by index.
        assert_eq!(
            settings.extracted_materials(&keys(&["blue", "red", ""])),
            [
                Some("blue.ron".into()),
                Some("red.ron".into()),
                Some("x.ron".into())
            ]
        );
        // A renamed material keeps its index; a new one at an index that belongs to a
        // material still in the model gets nothing.
        assert_eq!(
            settings.extracted_materials(&keys(&["crimson", "blue"])),
            [
                Some("red.ron".into()),
                Some("blue.ron".into()),
                Some("x.ron".into())
            ]
        );
        assert_eq!(
            settings.extracted_materials(&keys(&["green", "red"])),
            [None, Some("red.ron".into()), Some("x.ron".into())]
        );
        // Older settings without names: by index.
        let old = ModelImportSettings {
            materials: vec![None, Some("b.ron".into())],
            ..ModelImportSettings::default()
        };
        assert_eq!(
            old.extracted_materials(&keys(&["a", "b"])),
            [None, Some("b.ron".into())]
        );
        assert!(
            ModelImportSettings::default()
                .extracted_materials(&keys(&["a"]))
                .is_empty()
        );
    }

    #[test]
    fn animation_sources_round_trip_and_are_sanitized() {
        let mut map = BTreeMap::new();
        map.insert("spine_01".to_string(), "mixamorig:Spine".to_string());
        map.insert("calf_r".to_string(), String::new());
        map.insert(String::new(), "dropped".to_string());
        let settings = ModelImportSettings {
            animation_sources: vec![
                AnimationSource {
                    model: "./models\\mannequin.glb".into(),
                    clips: vec!["Walk".into(), String::new()],
                    bone_map: map,
                },
                AnimationSource {
                    model: "../outside.glb".into(),
                    ..AnimationSource::default()
                },
                AnimationSource {
                    model: "textures/rock.png".into(),
                    ..AnimationSource::default()
                },
            ],
            ..ModelImportSettings::default()
        }
        .sanitized();
        assert_eq!(
            settings.animation_sources.len(),
            1,
            "only valid models stay"
        );
        let source = &settings.animation_sources[0];
        assert_eq!(source.model, "models/mannequin.glb");
        assert_eq!(source.clips, ["Walk"]);
        assert_eq!(source.bone_map.len(), 2);
        let text = settings_text("model import settings", &settings).unwrap();
        assert!(text.contains("animation_sources"), "{text}");
        let back: ModelImportSettings = ron::from_str(&text).unwrap();
        assert_eq!(back, settings);
        // Settings without sources do not mention them.
        let plain =
            settings_text("model import settings", &ModelImportSettings::default()).unwrap();
        assert!(!plain.contains("animation_sources"));
    }

    use crate::assets::FsAssetSource;

    fn source(files: &[(&str, &str)]) -> (tempfile::TempDir, FsAssetSource) {
        let dir = tempfile::tempdir().unwrap();
        for (p, t) in files {
            std::fs::write(dir.path().join(p), t).unwrap();
        }
        let src = FsAssetSource::new(dir.path());
        (dir, src)
    }

    #[test]
    fn paths_and_kinds() {
        assert_eq!(settings_path("a/b.png"), "a/b.png.import.ron");
        assert!(is_import_settings("a/B.PNG.IMPORT.RON"));
        assert!(is_texture_path("x.JPEG") && is_model_path("m.gltf"));
        assert!(has_import_settings("m.glb") && !has_import_settings("s.hdr"));
    }

    #[test]
    fn data_maps_are_recognised_by_name() {
        for (p, kind) in [
            ("tex/rock_Normal.png", Some("normal map")),
            ("wall-nrm.jpg", Some("normal map")),
            ("rock_n.png", Some("normal map")),
            ("n_rocks.png", None),
            ("brick_ORM.png", Some("packed data")),
            ("metal_rough.png", Some("roughness")),
            ("rock_nor_gl_4k.png", Some("normal map")),
            ("aerial_rocks_02_arm_2k.jpg", Some("packed data")),
            ("ground_normal_map.png", Some("normal map")),
            ("ground_disp_1k.png", Some("data")),
            ("wood_roughness.jpg", Some("roughness")),
            ("crate_ao.png", Some("ambient occlusion")),
            ("crate_albedo.png", None),
            ("normality.png", None),
            ("n.png", None),
            ("2k.png", None),
        ] {
            assert_eq!(data_map_kind(p), kind, "{p}");
        }
    }

    /// Material words early in a colour texture's name (`rough`, `metal`, `bump`, `mask`,
    /// `height`) do not make it a data map: the last meaningful word decides.
    #[test]
    fn colour_textures_named_after_materials_stay_srgb() {
        let auto = TextureImportSettings::default();
        for p in [
            "textures/metal_plate_diff_2k.jpg",
            "rusty_metal_02_diff_1k.png",
            "rough_plasterbrick_diff.jpg",
            "metal_albedo.png",
            "bump_map_color.png",
            "ui/health_mask_color.png",
            "height_fog_gradient.png",
            "brick_basecolor_4k.png",
            "wood-col-8k.jpg",
        ] {
            assert_eq!(data_map_kind(p), None, "{p}");
            assert!(auto.srgb(p, true), "{p} is a colour texture");
        }
    }

    #[test]
    fn colour_space_resolution() {
        let auto = TextureImportSettings::default();
        assert!(auto.srgb("albedo.png", true));
        assert!(!auto.srgb("albedo.png", false));
        assert!(!auto.srgb("rock_normal.png", true), "a named normal map");
        let srgb = TextureImportSettings {
            color_space: ColorSpace::Srgb,
            ..auto
        };
        assert!(srgb.srgb("rock_normal.png", false));
        let linear = TextureImportSettings {
            color_space: ColorSpace::Linear,
            ..auto
        };
        assert!(!linear.srgb("albedo.png", true));
    }

    #[test]
    fn max_size_snaps_and_fits() {
        let s = TextureImportSettings {
            max_size: Some(1000),
            ..TextureImportSettings::default()
        }
        .sanitized();
        assert_eq!(s.max_size, Some(512));
        assert_eq!(s.loaded_size(2048, 1024), (512, 256));
        assert_eq!(s.loaded_size(300, 200), (300, 200));
        assert_eq!(s.loaded_size(4096, 1), (512, 1), "never below one pixel");
        let tiny = TextureImportSettings {
            max_size: Some(3),
            ..TextureImportSettings::default()
        }
        .sanitized();
        assert_eq!(tiny.max_size, Some(32));
        assert_eq!(
            TextureImportSettings::default().loaded_size(9000, 10),
            (9000, 10)
        );
    }

    #[test]
    fn settings_are_read_bounded_and_sanitized() {
        let (_d, assets) = source(&[
            (
                "t.png.import.ron",
                "(color_space: Linear, max_size: 300, mipmaps: false)",
            ),
            ("bad.png.import.ron", "(color_space: Purple)"),
            (
                "m.glb.import.ron",
                "(scale: 1e9, lod_count: 99, lod_reduction: 7.0, smoothing_angle: -5.0, collision: ConvexHull)",
            ),
        ]);
        let t = texture_settings(&assets, "t.png").unwrap();
        assert_eq!(t.color_space, ColorSpace::Linear);
        assert_eq!(t.max_size, Some(256));
        assert!(!t.mipmaps);
        assert_eq!(
            texture_settings(&assets, "none.png").unwrap(),
            TextureImportSettings::default()
        );
        assert!(matches!(
            texture_settings(&assets, "bad.png"),
            Err(ImportSettingsError::Parse { .. })
        ));
        let m = model_settings(&assets, "m.glb").unwrap();
        assert_eq!(m.scale, ModelImportSettings::SCALE_RANGE.1);
        assert_eq!(m.lod_count, MAX_GENERATED_LODS);
        assert_eq!(m.lod_reduction, 0.9);
        assert_eq!(m.smoothing_angle, 0.0);
        assert_eq!(m.collision, CollisionImport::ConvexHull);
        assert!(m.processes_geometry());
        let huge = "x".repeat(MAX_SETTINGS_BYTES + 1);
        let (_d, assets) = source(&[("h.png.import.ron", huge.as_str())]);
        assert!(matches!(
            texture_settings(&assets, "h.png"),
            Err(ImportSettingsError::TooLarge(_))
        ));
    }

    #[test]
    fn settings_round_trip_through_text() {
        let s = ModelImportSettings {
            normals: NormalsImport::Smooth,
            lod_count: 2,
            optimize: true,
            ..ModelImportSettings::default()
        };
        let text = settings_text("header", &s).unwrap();
        assert!(text.starts_with("// header\n"));
        let (_d, assets) = source(&[("m.glb.import.ron", text.as_str())]);
        assert_eq!(model_settings(&assets, "m.glb").unwrap(), s);
        assert!(!s.is_default() && ModelImportSettings::default().is_default());
        assert!(!ModelImportSettings::default().processes_geometry());
    }

    #[test]
    fn compression_is_on_by_default_except_without_mipmaps() {
        // Files written before compression existed read as compressed.
        let (_d, assets) = source(&[
            ("old.png.import.ron", "(max_size: 512)"),
            ("ui.png.import.ron", "(mipmaps: false)"),
            ("off.png.import.ron", "(compression: Off)"),
            ("m.glb.import.ron", "(texture_max_size: 3000)"),
        ]);
        assert!(texture_settings(&assets, "old.png").unwrap().compresses());
        assert!(!texture_settings(&assets, "ui.png").unwrap().compresses());
        assert!(!texture_settings(&assets, "off.png").unwrap().compresses());
        let m = model_settings(&assets, "m.glb").unwrap();
        assert_eq!(m.texture_max_size, Some(2048), "snapped like a texture's");
        assert!(!m.processes_geometry(), "texture settings are not geometry");
        let embedded = m.embedded_texture_settings();
        assert_eq!(embedded.max_size, Some(2048));
        assert_eq!(embedded.color_space, ColorSpace::Auto);
        assert!(embedded.compresses());
        let off = ModelImportSettings {
            texture_compression: TextureCompression::Off,
            ..ModelImportSettings::default()
        };
        assert!(!off.embedded_texture_settings().compresses());
    }

    #[test]
    fn unreferenced_images_get_the_use_their_name_suggests() {
        assert_eq!(
            TextureUse::from_name("t/rock_normal.png"),
            TextureUse::Normal
        );
        assert_eq!(
            TextureUse::from_name("t/rock_nor_gl_4k.jpg"),
            TextureUse::Normal
        );
        assert_eq!(TextureUse::from_name("t/rock_rough.png"), TextureUse::Data);
        assert_eq!(TextureUse::from_name("t/brick_orm.png"), TextureUse::Data);
        assert_eq!(
            TextureUse::from_name("t/rock_diff_2k.png"),
            TextureUse::Color
        );
        assert!(TextureUse::Color.srgb());
        assert!(!TextureUse::Normal.srgb() && !TextureUse::Data.srgb());
    }
}

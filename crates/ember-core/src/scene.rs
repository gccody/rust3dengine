//! Scene and prefab documents.
//!
//! Scenes are stored as RON (`*.scene.ron`) and prefabs as RON
//! (`*.prefab.ron`). Both contain a list of [`EntityRecord`]s; prefabs also
//! identify their root. The format is designed for people and version
//! control:
//!
//! * **Compact.** Every component is written without the fields that equal
//!   their default (see [`crate::compact`]), components are one line each,
//!   linked prefab instances are stored as their root only (see
//!   [`crate::prefab::document_records`]). Hand-written files stay small
//!   when the editor saves them. A linked instance too long for one line
//!   puts each overridden field on its own line instead, so changing one
//!   override changes one line of a diff.
//! * **Exact and short.** Floats are written with the shortest text that
//!   reads back as the same value (`0.6`, not `0.6000000238418579`; see
//!   `normalize_floats` in [`crate::prefab`] for override values).
//! * **Stable.** Entities are written in ascending id order, fields in
//!   declaration order, maps sorted, so saving unchanged data produces an
//!   identical file.
//! * **Versioned.** Documents carry a format version. Older versions are
//!   migrated on load by the functions in [`SCENE_MIGRATIONS`] and
//!   [`PREFAB_MIGRATIONS`] (one per version step). Saving writes the
//!   *lowest* version that can represent the document (see
//!   [`required_version`]), so a scene that uses no newer feature stays
//!   loadable by older engines.
//! * **Tolerant.** Fields this engine does not know (written by a newer
//!   engine, or typos in hand-written files) do not fail the load: they are
//!   reported as warnings ([`SceneFile::from_ron_with_warnings`]) so nothing
//!   is dropped silently, and files from a newer format version load on a
//!   best-effort basis with a warning. Saving such a document rewrites it in
//!   this engine's format, without the unknown data.

use std::collections::HashSet;

use glam::Vec3;
use ron::extensions::Extensions;
use ron::ser::PrettyConfig;
use serde::{Deserialize, Serialize};

use crate::compact::{CaptureError, Node};
use crate::lighting::{
    MAX_GI_BLEND_TIME, MAX_RELIGHT_PROBES_PER_FRAME, MAX_SURFACE_CAPTURES_PER_FRAME,
};
pub use crate::lookdev::{
    AutoExposureSettings, ColorGradingSettings, FogMode, FogSettings, SkyGradient,
};
use crate::render_features::{MAX_FRAME_PROBES, MAX_PROBE_FACE_BUDGET};
pub use crate::world::EntityRecord;
use crate::world::OutsideRefs;
use crate::{EntityId, Transform, World, WorldError};

/// Newest scene/prefab format version this engine reads and writes.
///
/// * 1 — the original format. Fields may be omitted (every component is
///   `#[serde(default)]`), which is how this engine writes compact files.
/// * 2 — linked prefab instances ([`crate::PrefabInstance`], nested
///   prefabs) and persistent entities ([`crate::Persistent`]), which an
///   engine reading version 1 would drop; prefabs never reference entities
///   outside themselves.
pub const FORMAT_VERSION: u32 = 2;

/// Largest scene document parsed, in bytes (a 100,000-entity scene is
/// about 11 MB). Larger files are rejected before parsing, like prefabs
/// above [`crate::prefab::MAX_PREFAB_BYTES`].
pub const MAX_SCENE_BYTES: usize = 256 << 20;

/// Reads a scene file's text from `assets`, refusing files larger than
/// [`MAX_SCENE_BYTES`] (checked before reading when the source knows the
/// size) and non-UTF-8 files.
pub fn read_scene_text(
    assets: &dyn crate::assets::AssetSource,
    path: &str,
) -> Result<String, String> {
    if let Some(size) = assets.size(path)
        && size > MAX_SCENE_BYTES as u64
    {
        return Err(SceneError::TooLarge(usize::try_from(size).unwrap_or(usize::MAX)).to_string());
    }
    let bytes = assets.read(path).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_SCENE_BYTES {
        return Err(SceneError::TooLarge(bytes.len()).to_string());
    }
    String::from_utf8(bytes).map_err(|_| "the file is not UTF-8 text".to_string())
}

/// The lowest format version able to represent `records`: 2 if any record
/// uses a component introduced in version 2, else 1.
pub fn required_version(records: &[EntityRecord]) -> u32 {
    if records
        .iter()
        .any(|r| r.prefab_instance.is_some() || r.persistent.is_some())
    {
        2
    } else {
        1
    }
}

/// A migration step of a scene document from version `n` to `n + 1`; it may
/// push human-readable notes about what it changed.
pub type SceneMigration = fn(&mut SceneFile, &mut Vec<String>);

/// A migration step of a prefab document from version `n` to `n + 1`.
pub type PrefabMigration = fn(&mut Prefab, &mut Vec<String>);

/// Scene migrations; entry `i` upgrades version `i + 1` to `i + 2`.
pub const SCENE_MIGRATIONS: &[SceneMigration] = &[migrate_scene_v1_to_v2];

/// Prefab migrations; entry `i` upgrades version `i + 1` to `i + 2`.
pub const PREFAB_MIGRATIONS: &[PrefabMigration] = &[migrate_prefab_v1_to_v2];

/// Version 1 scenes wrote every field; omitted fields read as their
/// defaults, so the data needs no change.
fn migrate_scene_v1_to_v2(_scene: &mut SceneFile, _notes: &mut Vec<String>) {}

/// Version 1 prefabs could keep raw ids of entities outside the prefab
/// (script fields, joint targets, the root's parent), which pointed at
/// unrelated entities wherever the prefab was placed. They are cleared.
fn migrate_prefab_v1_to_v2(prefab: &mut Prefab, notes: &mut Vec<String>) {
    let ids: HashSet<EntityId> = prefab.entities.iter().map(|r| r.id).collect();
    let root = prefab.root;
    for r in &mut prefab.entities {
        if r.id == root {
            r.parent = None;
        }
        let id = r.id;
        let mut cleared = 0;
        r.remap_entity_refs(&mut |e| {
            if ids.contains(&e) {
                Some(e)
            } else {
                cleared += 1;
                None
            }
        });
        if cleared > 0 {
            notes.push(format!(
                "entity {id}: cleared {cleared} reference(s) to entities outside the prefab"
            ));
        }
    }
}

/// Runs the migrations from `from` up to [`FORMAT_VERSION`].
fn migrate<T>(
    doc: &mut T,
    from: u32,
    steps: &[fn(&mut T, &mut Vec<String>)],
    notes: &mut Vec<String>,
) {
    for v in from.max(1)..FORMAT_VERSION {
        if let Some(step) = steps.get(v as usize - 1) {
            step(doc, notes);
        }
    }
}

/// Parses a document, collecting every field the engine does not know as a
/// warning instead of silently dropping it.
fn parse_with_warnings<T: serde::de::DeserializeOwned>(
    text: &str,
) -> Result<(T, Vec<String>), SceneError> {
    let options = ron::Options::default().with_default_extension(Extensions::IMPLICIT_SOME);
    let mut de = ron::Deserializer::from_str_with_options(text, &options)?;
    let mut warnings = Vec::new();
    let value: T = serde_ignored::deserialize(&mut de, |path| {
        warnings.push(format!("unknown field `{path}` ignored"));
    })
    .map_err(|e| SceneError::from(de.span_error(e)))?;
    de.end().map_err(|e| SceneError::from(de.span_error(e)))?;
    Ok((value, warnings))
}

/// Checks the version and runs migrations.
fn check_version<T>(
    doc: &mut T,
    version: u32,
    steps: &[fn(&mut T, &mut Vec<String>)],
    warnings: &mut Vec<String>,
) -> Result<(), SceneError> {
    if version == 0 {
        return Err(SceneError::UnsupportedVersion { found: version });
    }
    if version > FORMAT_VERSION {
        warnings.push(format!(
            "written by a newer engine (format version {version}, this engine supports {FORMAT_VERSION}); loaded on a best-effort basis, and saving drops data this engine does not understand"
        ));
    } else if version < FORMAT_VERSION {
        migrate(doc, version, steps, warnings);
    }
    Ok(())
}

fn ron_error(e: ron::Error) -> SceneError {
    SceneError::Serialize(e.to_string())
}

fn capture_error(e: CaptureError) -> SceneError {
    SceneError::Serialize(e.to_string())
}

/// Writes a captured document in the scene file layout: one line per
/// component, entities and top-level fields on their own lines, with the
/// document's leading comment block (`header`) kept after the extension
/// line.
fn write_document(node: &Node, header: &str) -> Result<String, SceneError> {
    let mut node = node.clone();
    let mut instances = Vec::new();
    stand_in_for_instances(&mut node, &mut instances);
    let mut text = ron::ser::to_string_pretty(&node, pretty()).map_err(ron_error)?;
    for (token, instance) in &instances {
        text = place_instance(&text, token, instance)?;
    }
    if header.is_empty() {
        return Ok(text);
    }
    let split = text.find('\n').map(|i| i + 1).unwrap_or(0);
    let (first, rest) = text.split_at(split);
    let mut out = String::with_capacity(text.len() + header.len() + 1);
    out.push_str(first);
    out.push_str(header);
    if !header.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(rest);
    Ok(out)
}

/// Widest line a linked prefab instance is kept on (see
/// [`place_instance`]).
const LINE_WIDTH: usize = 120;

/// Replaces the `prefab_instance` component of every entity record in
/// `node` by a unique string token, collecting `(token, instance)`: the
/// writer lays instances out itself (see [`place_instance`]) because RON's
/// pretty printer has one depth limit for the whole document.
fn stand_in_for_instances(node: &mut Node, out: &mut Vec<(String, Node)>) {
    match node {
        Node::Struct("EntityRecord", fields) => {
            for (name, value) in fields.iter_mut() {
                if *name == "prefab_instance" {
                    let token = format!("@@ember-prefab-instance-{}@@", out.len());
                    let instance = std::mem::replace(value, Node::Str(token.clone()));
                    out.push((token, instance));
                }
            }
        }
        Node::Struct(_, fields) => {
            for (_, value) in fields.iter_mut() {
                stand_in_for_instances(value, out);
            }
        }
        Node::Seq(items) => {
            for item in items {
                stand_in_for_instances(item, out);
            }
        }
        _ => {}
    }
}

/// Puts `instance` where `text` holds its token. An instance that fits
/// in [`LINE_WIDTH`] stays on its line, like every other component; a
/// longer one is broken into one field per line, its overrides one entity
/// and one field path per line (map keys are sorted, so the order is
/// stable), so that changing one override changes one line of the file.
fn place_instance(text: &str, token: &str, instance: &Node) -> Result<String, SceneError> {
    let quoted = format!("\"{token}\"");
    let at = text
        .find(&quoted)
        .ok_or_else(|| SceneError::Serialize(format!("lost the place of {token}")))?;
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let indent = text[line_start..].chars().take_while(|c| *c == ' ').count();
    let laid_out = lay_out(instance, indent, at - line_start)?;
    let mut out = String::with_capacity(text.len() + laid_out.len());
    out.push_str(&text[..at]);
    out.push_str(&laid_out);
    out.push_str(&text[at + quoted.len()..]);
    Ok(out)
}

/// `node` on one line, written as the scene writer writes values past its
/// depth limit. (Prefab instances hold no `Option`s, so the document's
/// `implicit_some` makes no difference here.)
fn inline(node: &Node) -> Result<String, SceneError> {
    let config = PrettyConfig::default().struct_names(false).depth_limit(0);
    let text = ron::ser::to_string_pretty(node, config).map_err(ron_error)?;
    Ok(text.trim().to_string())
}

/// `node` starting at `column` of a line indented by `indent` spaces: on
/// that line when it fits (and its comma) in [`LINE_WIDTH`], otherwise
/// structs, maps and sequences put each item on its own line, laid out
/// the same way.
fn lay_out(node: &Node, indent: usize, column: usize) -> Result<String, SceneError> {
    let one_line = inline(node)?;
    if column + one_line.len() < LINE_WIDTH {
        return Ok(one_line);
    }
    let inner = indent + 2;
    let pad = " ".repeat(inner);
    let mut out = String::new();
    let close = match node {
        Node::Struct(_, fields) if !fields.is_empty() => {
            out.push_str("(\n");
            for (name, value) in fields {
                let value = lay_out(value, inner, inner + name.len() + 2)?;
                out.push_str(&format!("{pad}{name}: {value},\n"));
            }
            ')'
        }
        Node::Map(entries) if !entries.is_empty() => {
            out.push_str("{\n");
            for (key, value) in entries {
                let key = inline(key)?;
                let value = lay_out(value, inner, inner + key.len() + 2)?;
                out.push_str(&format!("{pad}{key}: {value},\n"));
            }
            '}'
        }
        Node::Seq(items) if !items.is_empty() => {
            out.push_str("[\n");
            for item in items {
                let item = lay_out(item, inner, inner)?;
                out.push_str(&format!("{pad}{item},\n"));
            }
            ']'
        }
        _ => return Ok(one_line),
    };
    out.push_str(&" ".repeat(indent));
    out.push(close);
    Ok(out)
}

/// The `//` comment block at the top of a document (after extension
/// attributes), so that saving keeps a hand-written description. Only
/// comment lines are kept, which keeps the result valid RON.
fn leading_comments(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("#![") || (t.is_empty() && out.is_empty()) {
            continue;
        }
        if t.starts_with("//") {
            out.push_str(t);
            out.push('\n');
        } else {
            break;
        }
    }
    out
}

/// Errors produced while reading or writing scene documents.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum SceneError {
    /// The text is not valid RON for the expected document.
    #[error("parse error at {line}:{col}: {message}")]
    Parse {
        /// 1-based line.
        line: usize,
        /// 1-based column.
        col: usize,
        /// Parser message.
        message: String,
    },
    /// Serialization failed.
    #[error("serialization error: {0}")]
    Serialize(String),
    /// The document's format version is not valid (version 0).
    #[error("unsupported format version {found} (this engine supports 1 to {FORMAT_VERSION})")]
    UnsupportedVersion {
        /// Version stored in the file.
        found: u32,
    },
    /// Two records share an id, or a record uses the invalid id.
    #[error("invalid or duplicate entity id {0}")]
    BadId(EntityId),
    /// A prefab has no root or the root is missing.
    #[error("prefab root {0} is not part of the prefab")]
    BadPrefabRoot(EntityId),
    /// A world operation failed.
    #[error(transparent)]
    World(#[from] WorldError),
    /// The document is larger than [`MAX_SCENE_BYTES`].
    #[error("the document is {0} bytes; scenes are limited to {MAX_SCENE_BYTES} bytes")]
    TooLarge(usize),
    /// A scene setting has a value the engine does not support (see
    /// [`SceneSettings::validate`]).
    #[error("invalid scene setting `{field}`: {message}")]
    InvalidSetting {
        /// Dotted path of the setting (`environment.msaa_samples`).
        field: String,
        /// What is wrong and what is allowed.
        message: String,
    },
}

impl From<ron::error::SpannedError> for SceneError {
    fn from(err: ron::error::SpannedError) -> Self {
        SceneError::Parse {
            line: err.span.start.line,
            col: err.span.start.col,
            message: err.code.to_string(),
        }
    }
}

fn pretty() -> PrettyConfig {
    PrettyConfig::default()
        .struct_names(false)
        .indentor("  ".to_string())
        .depth_limit(3)
        .extensions(Extensions::IMPLICIT_SOME)
}

/// Tonemapping operator applied to the HDR image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tonemapping {
    /// ACES filmic (fitted).
    #[default]
    Aces,
    /// AgX.
    AgX,
    /// Clamp only.
    None,
    /// The ACES curve applied to each pixel's brightest channel with the
    /// colour scaled along: saturated highlights (emissive, neon, fire) keep
    /// their hue instead of turning white.
    HuePreserving,
    /// Tony McMapface (Tomasz Stachowiak's LUT-based display transform, Bevy's
    /// default): neutral and close to linear in the mid-tones, bright saturated
    /// colours desaturate smoothly towards white without hue skews.
    TonyMcMapface,
}

/// What the values a colour LUT ([`EnvironmentSettings::color_lut`]) was authored
/// against are, and so where it applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorLutInput {
    /// Display colours after tone mapping (a LUT made over a screenshot): a final
    /// grade on top of the tone mapper.
    #[default]
    Display,
    /// The HDR scene in ACEScct (a LUT exported from an ACEScct grading timeline):
    /// it maps the scene to display colours and replaces the tone mapper.
    AcesCct,
}

/// Bloom post-process settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BloomSettings {
    /// Enable bloom.
    pub enabled: bool,
    /// Luminance threshold above which pixels bloom.
    pub threshold: f32,
    /// Blend strength.
    pub intensity: f32,
    /// How far the glow spreads: how much each wider blur level adds relative to the one
    /// before (0.25 a tight halo, 1 Ember's classic look, up to 2 a wide haze). The total
    /// amount of glow stays the same.
    pub size: f32,
    /// Strength of the lens dirt texture ([`EnvironmentSettings::bloom_lens_dirt`]) where
    /// the glow falls: 1 doubles the glow on its white parts.
    pub lens_dirt_intensity: f32,
}

/// Range of [`BloomSettings::size`].
pub const BLOOM_SIZE_RANGE: (f32, f32) = (0.25, 2.0);

impl Default for BloomSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: 1.0,
            intensity: 0.15,
            size: 1.0,
            lens_dirt_intensity: 1.0,
        }
    }
}

/// Screen-space ambient occlusion settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SsaoSettings {
    /// Enable SSAO.
    pub enabled: bool,
    /// Sample radius in world units.
    pub radius: f32,
    /// Occlusion strength (an exponent: 1 is physically plausible, larger is darker).
    pub intensity: f32,
    /// Fraction of the occlusion also applied to direct light (0–1).
    pub direct_lighting: f32,
}

impl Default for SsaoSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            radius: 0.5,
            intensity: 1.0,
            direct_lighting: 0.25,
        }
    }
}

/// Directional light shadow settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShadowSettings {
    /// Enable shadow mapping.
    pub enabled: bool,
    /// Number of cascades (1–4).
    pub cascades: u32,
    /// Shadow map resolution per cascade.
    pub resolution: u32,
    /// Maximum shadow distance from the camera.
    pub max_distance: f32,
    /// PCF filter radius in texels.
    pub pcf_radius: f32,
    /// Shadow maps for point and spot lights with `cast_shadows`.
    pub local_shadows: bool,
    /// Most point/spot lights shadowed per frame (the most important ones; 0–32).
    pub max_local_shadows: u32,
    /// Local shadow atlas size in texels (512–8192).
    pub local_atlas_resolution: u32,
    /// Size of one atlas tile in texels (a spot light uses one tile, a point light six).
    pub local_tile_resolution: u32,
}

impl Default for ShadowSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            cascades: 4,
            resolution: 2048,
            max_distance: 80.0,
            pcf_radius: 1.5,
            local_shadows: true,
            max_local_shadows: 8,
            local_atlas_resolution: 4096,
            local_tile_resolution: 512,
        }
    }
}

/// Lighting environment and post-processing for a scene.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvironmentSettings {
    /// Equirectangular HDRI asset path used for the skybox and image-based
    /// lighting. `None` uses a procedural sky.
    pub hdri: Option<String>,
    /// Exposure in stops (EV) relative to Ember's reference: 0 is a camera
    /// at EV100 15 (a sunny day), +1 doubles the image brightness, +8 is a
    /// lit interior (EV100 7). See [`crate::lookdev::ev100_of_exposure`] and
    /// the light units in `docs/renderer.md`.
    ///
    /// A document without the field deserializes it as NaN ("absent") so
    /// [`Self::migrate_legacy_exposure`], which every loader calls, can tell
    /// an old file (legacy `exposure` only) from one that sets both; the
    /// migration always leaves a finite value.
    #[serde(default = "absent_exposure_ev")]
    pub exposure_ev: f32,
    /// The linear exposure multiplier of files written before
    /// [`Self::exposure_ev`] existed (`exposure: 0.8`). Read for migration
    /// only and never written: [`Self::migrate_legacy_exposure`] folds it
    /// into `exposure_ev` (scene loads do this), and renderers multiply it in
    /// until then so an unmigrated value never changes the look.
    #[serde(rename = "exposure", skip_serializing)]
    pub legacy_exposure: Option<f32>,
    /// Tonemapping operator.
    pub tonemapping: Tonemapping,
    /// Scale of image-based (ambient) lighting.
    pub ibl_intensity: f32,
    /// Brightness of the visible sky relative to `ibl_intensity`.
    pub sky_intensity: f32,
    /// Linear RGB tint of the environment (sky and ambient light).
    pub sky_tint: Vec3,
    /// Linear RGB tint of the ambient light the environment gives (image-based diffuse
    /// light and reflections) on top of `sky_tint`; the visible sky is unaffected.
    pub ibl_tint: Vec3,
    /// Brightest sky radiance counted in the ambient light: brighter texels of the
    /// environment (an HDRI's sun) are clamped to it in the diffuse light and reflections,
    /// never in the visible sky. `None` (automatic): [`AUTO_IBL_MAX_RADIANCE`] while a
    /// directional light represents the sun, so it is not counted twice, and unclamped
    /// without one. [`MAX_IBL_RADIANCE`] keeps the sun's warm bounce (Godot's behaviour).
    /// Changing it reprocesses the environment (a few milliseconds on the GPU).
    pub ibl_max_radiance: Option<f32>,
    /// Colour (linear RGB) of the flat ambient light (see `flat_ambient_intensity`).
    pub flat_ambient_color: Vec3,
    /// Flat ambient light: a constant radiance arriving from every direction, added to the
    /// diffuse and specular ambient light of every lit surface, particle and fog cell
    /// (Bevy's `AmbientLight`), independent of the sky. In the units of the light
    /// intensities (1 = 39,321.6 cd/m², see `docs/renderer.md`); 0 (the default) is off.
    pub flat_ambient_intensity: f32,
    /// Rotation of the environment around the vertical axis, in degrees.
    pub hdri_rotation: f32,
    /// Colours of the procedural sky used without an HDRI (`None` keeps Ember's
    /// default blue gradient). Ignored when `hdri` is set.
    pub sky_gradient: Option<SkyGradient>,
    /// A physically based sky computed from the scene's sun (see
    /// [`crate::atmosphere`]); wins over `sky_gradient`, loses to `hdri`.
    pub physical_sky: Option<crate::atmosphere::PhysicalSky>,
    /// Draw the environment as the background.
    pub show_skybox: bool,
    /// Background color when the skybox is hidden.
    pub clear_color: Vec3,
    /// Bloom.
    pub bloom: BloomSettings,
    /// Optional lens dirt texture (PNG/JPEG, stretched over the view) that lights up where
    /// the bloom glow falls, like smudges on a camera lens.
    pub bloom_lens_dirt: Option<String>,
    /// SSAO.
    pub ssao: SsaoSettings,
    /// Shadows.
    pub shadows: ShadowSettings,
    /// Distance and height fog.
    pub fog: FogSettings,
    /// Color grading and lens effects.
    pub grading: ColorGradingSettings,
    /// Optional 3D color LUT asset: a `.cube` file or a PNG strip (size² × size pixels).
    pub color_lut: Option<String>,
    /// What [`Self::color_lut`] was authored against (display colours, or the HDR scene in
    /// ACEScct).
    pub color_lut_input: ColorLutInput,
    /// Eye adaptation.
    pub auto_exposure: AutoExposureSettings,
    /// MSAA samples: 1 (off), 2, 4 or 8 (unsupported counts fall back).
    pub msaa_samples: u32,
    /// Fast approximate anti-aliasing.
    pub fxaa: bool,
    /// Volumetric fog with light shafts (off by default).
    pub volumetric_fog: crate::lighting::VolumetricFogSettings,
    /// Screen-space reflections (off by default).
    pub ssr: crate::lighting::ScreenSpaceReflectionSettings,
    /// Screen-space global illumination (off by default).
    pub ssgi: crate::lighting::ScreenSpaceGiSettings,
    /// Budgets of the reflection probes (probes shaded per frame, faces their dynamic
    /// refreshes render per frame).
    pub reflection_probes: crate::render_features::ReflectionProbeSettings,
    /// Budget of the dynamic irradiance volumes (probes lit again per frame, blend time).
    pub dynamic_gi: crate::lighting::DynamicGiSettings,
    /// Baked lightmaps (the file and the bake's sampling settings).
    pub lightmaps: crate::lighting::LightmapSettings,
}

impl Default for EnvironmentSettings {
    fn default() -> Self {
        Self {
            hdri: None,
            exposure_ev: 0.0,
            legacy_exposure: None,
            tonemapping: Tonemapping::Aces,
            ibl_intensity: 1.0,
            sky_intensity: 1.0,
            sky_tint: Vec3::ONE,
            ibl_tint: Vec3::ONE,
            ibl_max_radiance: None,
            flat_ambient_color: Vec3::ONE,
            flat_ambient_intensity: 0.0,
            hdri_rotation: 0.0,
            sky_gradient: None,
            physical_sky: None,
            show_skybox: true,
            clear_color: Vec3::new(0.1, 0.1, 0.12),
            bloom: BloomSettings::default(),
            bloom_lens_dirt: None,
            ssao: SsaoSettings::default(),
            shadows: ShadowSettings::default(),
            fog: FogSettings::default(),
            grading: ColorGradingSettings::default(),
            color_lut: None,
            color_lut_input: ColorLutInput::Display,
            auto_exposure: AutoExposureSettings::default(),
            msaa_samples: 1,
            fxaa: true,
            volumetric_fog: crate::lighting::VolumetricFogSettings::default(),
            ssr: crate::lighting::ScreenSpaceReflectionSettings::default(),
            ssgi: crate::lighting::ScreenSpaceGiSettings::default(),
            lightmaps: crate::lighting::LightmapSettings::default(),
            reflection_probes: crate::render_features::ReflectionProbeSettings::default(),
            dynamic_gi: crate::lighting::DynamicGiSettings::default(),
        }
    }
}

/// The ambient light's radiance limit while a directional light represents the sun
/// ([`EnvironmentSettings::ibl_max_radiance`] `None`): the HDRI's own sun is clamped out of
/// the ambient light so it is not counted twice.
pub const AUTO_IBL_MAX_RADIANCE: f32 = 20.0;

/// The largest [`EnvironmentSettings::ibl_max_radiance`] (the half-float maximum of the
/// environment maps): no clamping at all.
pub const MAX_IBL_RADIANCE: f32 = 65504.0;

/// The smallest [`EnvironmentSettings::ibl_max_radiance`].
pub const MIN_IBL_RADIANCE: f32 = 0.001;

/// The largest [`EnvironmentSettings::flat_ambient_intensity`] (a radiance of about 2.6
/// million cd/m², far above any sky).
pub const MAX_FLAT_AMBIENT_INTENSITY: f32 = 64.0;

/// Serde default of [`EnvironmentSettings::exposure_ev`] when a document
/// does not have the field (see its docs).
fn absent_exposure_ev() -> f32 {
    f32::NAN
}

/// What [`EnvironmentSettings::migrate_legacy_exposure`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExposureMigration {
    /// An old file's linear `exposure` became `exposure_ev` (an info note).
    Converted(String),
    /// The file set both; `exposure_ev` won and the legacy value was dropped
    /// (a warning for the user).
    LegacyIgnored(String),
}

impl EnvironmentSettings {
    /// The radiance limit of the ambient light the environment gives (see
    /// [`Self::ibl_max_radiance`]), with `has_sun` telling whether a directional light
    /// represents the sun. Always finite and in `MIN_IBL_RADIANCE..=MAX_IBL_RADIANCE`.
    pub fn ibl_radiance_limit(&self, has_sun: bool) -> f32 {
        match self.ibl_max_radiance {
            Some(v) if v.is_finite() => v.clamp(MIN_IBL_RADIANCE, MAX_IBL_RADIANCE),
            Some(_) => MAX_IBL_RADIANCE,
            None if has_sun => AUTO_IBL_MAX_RADIANCE,
            None => MAX_IBL_RADIANCE,
        }
    }

    /// The flat ambient light's radiance (colour × intensity), sanitised: non-finite or
    /// negative values count as 0 and the intensity is capped at
    /// [`MAX_FLAT_AMBIENT_INTENSITY`].
    pub fn flat_ambient_radiance(&self) -> Vec3 {
        let intensity = if self.flat_ambient_intensity.is_finite() {
            self.flat_ambient_intensity
                .clamp(0.0, MAX_FLAT_AMBIENT_INTENSITY)
        } else {
            0.0
        };
        let color = Vec3::from_array(self.flat_ambient_color.to_array().map(|c| {
            if c.is_finite() {
                c.clamp(0.0, 64.0)
            } else {
                0.0
            }
        }));
        color * intensity
    }

    /// The exposure in stops including a not yet migrated legacy multiplier:
    /// `exposure_ev` when it is set (finite), else the legacy multiplier in
    /// stops (non-finite or non-positive legacy values count as 0 EV).
    pub fn effective_exposure_ev(&self) -> f32 {
        let ev = if self.exposure_ev.is_finite() {
            self.exposure_ev
        } else {
            self.legacy_exposure
                .filter(|e| e.is_finite() && *e > 0.0)
                .map_or(0.0, f32::log2)
        };
        ev.clamp(
            -crate::lookdev::MAX_EXPOSURE_EV,
            crate::lookdev::MAX_EXPOSURE_EV,
        )
    }

    /// Linear multiplier of the exposure (`2^effective_exposure_ev`), what the
    /// renderer applies before tonemapping.
    pub fn exposure_multiplier(&self) -> f32 {
        self.effective_exposure_ev().exp2()
    }

    /// Folds a legacy linear `exposure` into [`Self::exposure_ev`] so the
    /// image stays the same, and resolves an absent `exposure_ev` (see its
    /// docs). A document that sets both keeps `exposure_ev` and drops the
    /// legacy value. Returns what happened, or `None` when there was nothing
    /// to migrate.
    pub fn migrate_legacy_exposure(&mut self) -> Option<ExposureMigration> {
        let result = self.migrate_exposure_value();
        // Relative auto exposure limits become absolute EV100 for the (migrated) exposure.
        let compensation = self.grading.exposure_compensation;
        let total = self.exposure_ev
            + if compensation.is_finite() {
                compensation
            } else {
                0.0
            };
        self.auto_exposure.migrate_legacy(total);
        result
    }

    fn migrate_exposure_value(&mut self) -> Option<ExposureMigration> {
        let present = self.exposure_ev.is_finite();
        let legacy = self.legacy_exposure.take();
        match (present, legacy) {
            (true, None) => None,
            (false, None) => {
                self.exposure_ev = 0.0;
                None
            }
            (false, Some(legacy)) => {
                self.legacy_exposure = Some(legacy);
                self.exposure_ev = self.effective_exposure_ev();
                self.legacy_exposure = None;
                Some(ExposureMigration::Converted(format!(
                    "exposure multiplier {legacy} converted to {:.3} EV",
                    self.exposure_ev
                )))
            }
            (true, Some(legacy)) => Some(ExposureMigration::LegacyIgnored(format!(
                "both `exposure_ev: {}` and the old `exposure: {legacy}` are set; the old value is ignored",
                self.exposure_ev
            ))),
        }
    }
}

/// Whether `n` is an MSAA sample count the renderer supports (1 = off, 2, 4
/// or 8).
pub fn is_valid_msaa(n: u32) -> bool {
    matches!(n, 1 | 2 | 4 | 8)
}

/// Per-scene settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneSettings {
    /// Gravity acceleration (m/s²).
    pub gravity: Vec3,
    /// Rendering environment.
    pub environment: EnvironmentSettings,
    /// Named lighting setups of the scene ([`crate::lighting_scenarios`]); not written
    /// while the scene has none.
    #[serde(skip_serializing_if = "crate::lighting_scenarios::LightingScenarios::is_empty")]
    pub lighting_scenarios: crate::lighting_scenarios::LightingScenarios,
}

impl SceneSettings {
    /// Every setting the engine does not support: values outside a fixed
    /// set or range the renderer supports (sample counts, cascade counts,
    /// shadow map sizes) and every number that is not finite (JSON cannot
    /// carry infinity or NaN, so one would make the settings unreadable over
    /// RPC). Empty when everything is valid.
    pub fn problems(&self) -> Vec<SettingProblem> {
        let mut out = Vec::new();
        let mut bad = |field: &str, message: String| {
            out.push(SettingProblem {
                field: field.to_string(),
                message,
            });
        };
        for path in crate::finite::non_finite_paths(self) {
            bad(&path, "must be a finite number".into());
        }
        let env = &self.environment;
        let sh = &env.shadows;
        if !is_valid_msaa(env.msaa_samples) {
            bad(
                "environment.msaa_samples",
                format!("must be 1 (off), 2, 4 or 8, got {}", env.msaa_samples),
            );
        }
        if !(1..=4).contains(&sh.cascades) {
            bad(
                "environment.shadows.cascades",
                format!("must be 1 to 4, got {}", sh.cascades),
            );
        }
        if !(256..=8192).contains(&sh.resolution) {
            bad(
                "environment.shadows.resolution",
                format!("must be 256 to 8192 texels, got {}", sh.resolution),
            );
        }
        if sh.max_local_shadows > MAX_LOCAL_SHADOWS {
            bad(
                "environment.shadows.max_local_shadows",
                format!(
                    "must be 0 to {MAX_LOCAL_SHADOWS}, got {}",
                    sh.max_local_shadows
                ),
            );
        }
        if let Some(v) = env.ibl_max_radiance
            && !(MIN_IBL_RADIANCE..=MAX_IBL_RADIANCE).contains(&v)
        {
            bad(
                "environment.ibl_max_radiance",
                format!(
                    "must be {MIN_IBL_RADIANCE} to {MAX_IBL_RADIANCE} (or None for automatic), got {v}"
                ),
            );
        }
        if !(0.0..=MAX_FLAT_AMBIENT_INTENSITY).contains(&env.flat_ambient_intensity) {
            bad(
                "environment.flat_ambient_intensity",
                format!(
                    "must be 0 to {MAX_FLAT_AMBIENT_INTENSITY}, got {}",
                    env.flat_ambient_intensity
                ),
            );
        }
        if !(512..=8192).contains(&sh.local_atlas_resolution) {
            bad(
                "environment.shadows.local_atlas_resolution",
                format!(
                    "must be 512 to 8192 texels, got {}",
                    sh.local_atlas_resolution
                ),
            );
        }
        if !(64..=sh.local_atlas_resolution.max(64)).contains(&sh.local_tile_resolution) {
            bad(
                "environment.shadows.local_tile_resolution",
                format!(
                    "must be 64 texels up to the atlas size ({}), got {}",
                    sh.local_atlas_resolution, sh.local_tile_resolution
                ),
            );
        }
        let probes = &env.reflection_probes;
        if !(1..=MAX_FRAME_PROBES).contains(&probes.max_per_frame) {
            bad(
                "environment.reflection_probes.max_per_frame",
                format!(
                    "must be 1 to {MAX_FRAME_PROBES}, got {}",
                    probes.max_per_frame
                ),
            );
        }
        if probes.face_budget > MAX_PROBE_FACE_BUDGET {
            bad(
                "environment.reflection_probes.face_budget",
                format!(
                    "must be 0 to {MAX_PROBE_FACE_BUDGET}, got {}",
                    probes.face_budget
                ),
            );
        }
        let gi = &env.dynamic_gi;
        if gi.probes_per_frame > MAX_RELIGHT_PROBES_PER_FRAME {
            bad(
                "environment.dynamic_gi.probes_per_frame",
                format!(
                    "must be 0 to {MAX_RELIGHT_PROBES_PER_FRAME}, got {}",
                    gi.probes_per_frame
                ),
            );
        }
        if gi.captures_per_frame > MAX_SURFACE_CAPTURES_PER_FRAME {
            bad(
                "environment.dynamic_gi.captures_per_frame",
                format!(
                    "must be 0 to {MAX_SURFACE_CAPTURES_PER_FRAME}, got {}",
                    gi.captures_per_frame
                ),
            );
        }
        if !(0.0..=MAX_GI_BLEND_TIME).contains(&gi.blend_time) {
            bad(
                "environment.dynamic_gi.blend_time",
                format!(
                    "must be 0 to {MAX_GI_BLEND_TIME} seconds, got {}",
                    gi.blend_time
                ),
            );
        }
        out
    }

    /// Checks that every setting is supported (see [`Self::problems`]).
    /// Renderers clamp out-of-range values and scene loads repair them
    /// ([`Self::sanitize`]); editors and the RPC API validate what users
    /// type, so a value that would silently change (MSAA 3 becoming 2) is
    /// refused with an explanation instead.
    pub fn validate(&self) -> Result<(), SceneError> {
        match self.problems().into_iter().next() {
            Some(p) => Err(p.into()),
            None => Ok(()),
        }
    }

    /// Checks an edit from `before` to `self`: refuses only problems the
    /// edit introduced (a new invalid value, or a changed one that is still
    /// invalid). A setting that was already unsupported and that the edit
    /// left alone never blocks an unrelated change.
    pub fn validate_change(&self, before: &SceneSettings) -> Result<(), SceneError> {
        let old = before.problems();
        match self.problems().into_iter().find(|p| !old.contains(p)) {
            Some(p) => Err(p.into()),
            None => Ok(()),
        }
    }

    /// Repairs unsupported settings in place, returning one note per
    /// repair: a non-finite number takes its default, a sample count the
    /// nearest supported one below it, counts and sizes are clamped into
    /// their range, and a shadow tile never exceeds its atlas. Scene loads
    /// call this, so stored settings are always valid.
    pub fn sanitize(&mut self) -> Vec<String> {
        let mut notes = Vec::new();
        let non_finite = crate::finite::non_finite_paths(self);
        if !non_finite.is_empty() {
            match replace_non_finite(self) {
                Some(fixed) => {
                    *self = fixed;
                    for p in non_finite {
                        notes.push(format!(
                            "setting `{p}` was not a finite number; reset to its default"
                        ));
                    }
                }
                None => {
                    // The value could not be rebuilt (should not happen for
                    // plain settings): fall back to the defaults entirely.
                    *self = SceneSettings::default();
                    notes.push("scene settings held invalid numbers; reset to the defaults".into());
                }
            }
        }
        let env = &mut self.environment;
        let mut fix_u32 = |field: &str, v: &mut u32, fixed: u32| {
            if *v != fixed {
                notes.push(format!(
                    "setting `{field}`: {} is not supported; using {fixed}",
                    *v
                ));
                *v = fixed;
            }
        };
        let msaa = [8, 4, 2, 1]
            .into_iter()
            .find(|n| *n <= env.msaa_samples)
            .unwrap_or(1);
        fix_u32("environment.msaa_samples", &mut env.msaa_samples, msaa);
        let sh = &mut env.shadows;
        let cascades = sh.cascades.clamp(1, 4);
        fix_u32("environment.shadows.cascades", &mut sh.cascades, cascades);
        let resolution = sh.resolution.clamp(256, 8192);
        fix_u32(
            "environment.shadows.resolution",
            &mut sh.resolution,
            resolution,
        );
        let max_local = sh.max_local_shadows.min(MAX_LOCAL_SHADOWS);
        fix_u32(
            "environment.shadows.max_local_shadows",
            &mut sh.max_local_shadows,
            max_local,
        );
        let atlas = sh.local_atlas_resolution.clamp(512, 8192);
        fix_u32(
            "environment.shadows.local_atlas_resolution",
            &mut sh.local_atlas_resolution,
            atlas,
        );
        let tile = sh.local_tile_resolution.clamp(64, atlas);
        fix_u32(
            "environment.shadows.local_tile_resolution",
            &mut sh.local_tile_resolution,
            tile,
        );
        let probes = &mut env.reflection_probes;
        let max_probes = probes.max_per_frame_clamped();
        fix_u32(
            "environment.reflection_probes.max_per_frame",
            &mut probes.max_per_frame,
            max_probes,
        );
        let faces = probes.face_budget_clamped();
        fix_u32(
            "environment.reflection_probes.face_budget",
            &mut probes.face_budget,
            faces,
        );
        let relit = env.dynamic_gi.probes_per_frame_clamped();
        fix_u32(
            "environment.dynamic_gi.probes_per_frame",
            &mut env.dynamic_gi.probes_per_frame,
            relit,
        );
        let captures = env.dynamic_gi.captures_per_frame_clamped();
        fix_u32(
            "environment.dynamic_gi.captures_per_frame",
            &mut env.dynamic_gi.captures_per_frame,
            captures,
        );
        let mut fix_f32 = |field: &str, v: &mut f32, fixed: f32| {
            if *v != fixed {
                notes.push(format!(
                    "setting `{field}`: {} is not supported; using {fixed}",
                    *v
                ));
                *v = fixed;
            }
        };
        if let Some(v) = &mut env.ibl_max_radiance {
            let fixed = v.clamp(MIN_IBL_RADIANCE, MAX_IBL_RADIANCE);
            fix_f32("environment.ibl_max_radiance", v, fixed);
        }
        let ambient = env
            .flat_ambient_intensity
            .clamp(0.0, MAX_FLAT_AMBIENT_INTENSITY);
        fix_f32(
            "environment.flat_ambient_intensity",
            &mut env.flat_ambient_intensity,
            ambient,
        );
        let blend = env.dynamic_gi.blend_time_clamped();
        fix_f32(
            "environment.dynamic_gi.blend_time",
            &mut env.dynamic_gi.blend_time,
            blend,
        );
        notes
    }
}

/// The most point and spot lights shadowed per frame.
pub const MAX_LOCAL_SHADOWS: u32 = 32;

/// One unsupported scene setting (see [`SceneSettings::problems`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingProblem {
    /// Dotted path of the setting (`environment.msaa_samples`,
    /// `environment.sky_tint[1]`).
    pub field: String,
    /// What is wrong and what is allowed.
    pub message: String,
}

impl From<SettingProblem> for SceneError {
    fn from(p: SettingProblem) -> Self {
        SceneError::InvalidSetting {
            field: p.field,
            message: p.message,
        }
    }
}

/// `settings` with every non-finite number replaced by its default: JSON
/// writes non-finite floats as `null`, and each `null` where the defaults
/// hold a value takes that value. `None` when the result does not load.
fn replace_non_finite(settings: &SceneSettings) -> Option<SceneSettings> {
    fn fill(v: &mut serde_json::Value, d: &serde_json::Value) {
        use serde_json::Value;
        match (v, d) {
            (Value::Object(m), Value::Object(dm)) => {
                for (k, x) in m.iter_mut() {
                    if let Some(dx) = dm.get(k) {
                        if x.is_null() && !dx.is_null() {
                            *x = dx.clone();
                        } else {
                            fill(x, dx);
                        }
                    }
                }
            }
            (Value::Array(a), Value::Array(da)) => {
                for (x, dx) in a.iter_mut().zip(da) {
                    if x.is_null() && !dx.is_null() {
                        *x = dx.clone();
                    } else {
                        fill(x, dx);
                    }
                }
            }
            _ => {}
        }
    }
    let mut v = serde_json::to_value(settings).ok()?;
    let d = serde_json::to_value(SceneSettings::default()).ok()?;
    fill(&mut v, &d);
    let fixed: SceneSettings = serde_json::from_value(v).ok()?;
    crate::finite::first_non_finite(&fixed)
        .is_none()
        .then_some(fixed)
}

impl Default for SceneSettings {
    fn default() -> Self {
        Self {
            gravity: Vec3::new(0.0, -9.81, 0.0),
            environment: EnvironmentSettings::default(),
            lighting_scenarios: crate::lighting_scenarios::LightingScenarios::default(),
        }
    }
}

/// A serialized scene.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneFile {
    /// Format version (see [`FORMAT_VERSION`]).
    pub version: u32,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Scene settings.
    #[serde(default)]
    pub settings: SceneSettings,
    /// Entities in ascending id order.
    #[serde(default)]
    pub entities: Vec<EntityRecord>,
    /// The comment block at the top of the file, kept when the document is
    /// saved again (not part of the data).
    #[serde(skip)]
    pub header: String,
}

impl SceneFile {
    /// An empty scene.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: FORMAT_VERSION,
            name: name.into(),
            settings: SceneSettings::default(),
            entities: Vec::new(),
            header: String::new(),
        }
    }

    /// Captures every entity of `world` with all its components (linked
    /// prefab instances fully expanded). Use this for snapshots that must
    /// not depend on prefab files (play mode, undo); use
    /// [`SceneFile::from_world_document`] for saving.
    pub fn from_world(world: &World, name: impl Into<String>, settings: SceneSettings) -> Self {
        let entities = world
            .entities()
            .into_iter()
            .filter_map(|id| world.record(id).ok())
            .collect();
        Self {
            version: FORMAT_VERSION,
            name: name.into(),
            settings,
            entities,
            header: String::new(),
        }
    }

    /// Captures `world` the way it is saved: linked prefab instances are
    /// stored as their root and overrides only (see
    /// [`crate::prefab::document_records`]); they are expanded again on load
    /// by [`crate::prefab::PrefabCache::materialize_instances`].
    pub fn from_world_document(
        world: &World,
        name: impl Into<String>,
        settings: SceneSettings,
    ) -> Self {
        Self::from_records(name, settings, crate::prefab::document_records(world, None))
    }

    /// A scene document made of already captured records (see
    /// [`crate::prefab::PrefabCache::document_records`], which also stores
    /// instances whose prefab is missing as placeholders).
    pub fn from_records(
        name: impl Into<String>,
        settings: SceneSettings,
        entities: Vec<EntityRecord>,
    ) -> Self {
        Self {
            version: FORMAT_VERSION,
            name: name.into(),
            settings,
            entities,
            header: String::new(),
        }
    }

    /// Parses and validates a scene document. Unknown fields are logged as
    /// warnings; see [`SceneFile::from_ron_with_warnings`].
    pub fn from_ron(text: &str) -> Result<Self, SceneError> {
        let (scene, warnings) = Self::from_ron_with_warnings(text)?;
        for w in warnings {
            log::warn!("scene: {w}");
        }
        Ok(scene)
    }

    /// Parses and validates a scene document, migrating older versions.
    /// Returns the scene and the warnings to show the user: unknown fields
    /// (ignored), migration notes, a newer format version.
    pub fn from_ron_with_warnings(text: &str) -> Result<(Self, Vec<String>), SceneError> {
        if text.len() > MAX_SCENE_BYTES {
            return Err(SceneError::TooLarge(text.len()));
        }
        let (mut scene, mut warnings): (SceneFile, Vec<String>) = parse_with_warnings(text)?;
        let version = scene.version;
        check_version(&mut scene, version, SCENE_MIGRATIONS, &mut warnings)?;
        // Not a format version step: the old field keeps loading in every
        // version and is rewritten as `exposure_ev` on the next save.
        match scene.settings.environment.migrate_legacy_exposure() {
            Some(ExposureMigration::Converted(note)) => log::info!("scene: {note}"),
            Some(ExposureMigration::LegacyIgnored(note)) => warnings.push(note),
            None => {}
        }
        // Renderers clamp unsupported settings anyway; repairing them here
        // keeps the stored settings valid, so an edit (or RPC patch) is
        // never refused over a value it did not touch.
        warnings.extend(scene.settings.sanitize());
        scene.version = FORMAT_VERSION;
        scene.header = leading_comments(text);
        validate_ids(&scene.entities)?;
        Ok((scene, warnings))
    }

    /// Serializes to compact, stable RON (see the module docs).
    pub fn to_ron(&self) -> Result<String, SceneError> {
        let mut fields: Vec<(&'static str, Node)> = vec![(
            "version",
            Node::U64(u64::from(required_version(&self.entities))),
        )];
        if !self.name.is_empty() {
            fields.push(("name", Node::Str(self.name.clone())));
        }
        let settings = crate::compact::compact(&self.settings).map_err(capture_error)?;
        if !matches!(&settings, Node::Struct(_, f) if f.is_empty()) {
            fields.push(("settings", settings));
        }
        let mut entities = Vec::with_capacity(self.entities.len());
        let mut sorted: Vec<&EntityRecord> = self.entities.iter().collect();
        sorted.sort_by_key(|r| r.id);
        for r in sorted {
            entities.push(r.compact_node().map_err(capture_error)?);
        }
        fields.push(("entities", Node::Seq(entities)));
        write_document(&Node::Struct("SceneFile", fields), &self.header)
    }

    /// Builds a new world containing this scene's entities with their ids
    /// (linked prefab instances are not expanded; see
    /// [`crate::prefab::PrefabCache::materialize_instances`]).
    pub fn to_world(&self) -> Result<World, SceneError> {
        validate_ids(&self.entities)?;
        let mut world = World::new();
        for r in &self.entities {
            world.spawn_with_id(r.id)?;
        }
        for r in &self.entities {
            world.apply_record(r.id, r)?;
        }
        world.update_global_transforms();
        Ok(world)
    }

    /// Replaces the contents of `world` with this scene. Atomic: on error
    /// `world` is left exactly as it was.
    pub fn load_into(&self, world: &mut World) -> Result<(), SceneError> {
        *world = self.to_world()?;
        Ok(())
    }
}

fn validate_ids(records: &[EntityRecord]) -> Result<(), SceneError> {
    let mut seen = HashSet::with_capacity(records.len());
    for r in records {
        if !r.id.is_valid() || r.id > EntityId::MAX || !seen.insert(r.id) {
            return Err(SceneError::BadId(r.id));
        }
    }
    Ok(())
}

/// A reusable entity hierarchy that can be instantiated many times.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Prefab {
    /// Format version (see [`FORMAT_VERSION`]).
    pub version: u32,
    /// Id of the root record (its `parent` is ignored on instantiation).
    pub root: EntityId,
    /// Root first, then descendants.
    pub entities: Vec<EntityRecord>,
    /// The comment block at the top of the file, kept when the prefab is
    /// saved again (not part of the data).
    #[serde(skip)]
    pub header: String,
}

impl Prefab {
    /// Captures `root` and all its descendants with every component (no
    /// prefab compaction, references kept as they are). This is the
    /// clipboard format; prefab assets are made with
    /// [`crate::prefab::PrefabCache::create_prefab`].
    pub fn from_world(world: &World, root: EntityId) -> Result<Self, SceneError> {
        let mut root_record = world.record(root)?;
        root_record.parent = None;
        let mut entities = vec![root_record];
        for d in world.descendants(root) {
            entities.push(world.record(d)?);
        }
        Ok(Self {
            version: FORMAT_VERSION,
            root,
            entities,
            header: String::new(),
        })
    }

    /// Parses and validates a prefab document. Unknown fields are logged as
    /// warnings; see [`Prefab::from_ron_with_warnings`].
    pub fn from_ron(text: &str) -> Result<Self, SceneError> {
        let (prefab, warnings) = Self::from_ron_with_warnings(text)?;
        for w in warnings {
            log::warn!("prefab: {w}");
        }
        Ok(prefab)
    }

    /// Parses and validates a prefab document, migrating older versions,
    /// and returns the warnings to show the user.
    pub fn from_ron_with_warnings(text: &str) -> Result<(Self, Vec<String>), SceneError> {
        let (mut prefab, mut warnings): (Prefab, Vec<String>) = parse_with_warnings(text)?;
        validate_ids(&prefab.entities)?;
        if !prefab.entities.iter().any(|r| r.id == prefab.root) {
            return Err(SceneError::BadPrefabRoot(prefab.root));
        }
        let version = prefab.version;
        check_version(&mut prefab, version, PREFAB_MIGRATIONS, &mut warnings)?;
        prefab.version = FORMAT_VERSION;
        prefab.header = leading_comments(text);
        Ok((prefab, warnings))
    }

    /// Serializes to compact, stable RON (see the module docs).
    pub fn to_ron(&self) -> Result<String, SceneError> {
        let mut entities = Vec::with_capacity(self.entities.len());
        let mut sorted: Vec<&EntityRecord> = self.entities.iter().collect();
        sorted.sort_by_key(|r| r.id);
        for r in sorted {
            entities.push(r.compact_node().map_err(capture_error)?);
        }
        let node = Node::Struct(
            "Prefab",
            vec![
                (
                    "version",
                    Node::U64(u64::from(required_version(&self.entities))),
                ),
                ("root", Node::U64(self.root.0)),
                ("entities", Node::Seq(entities)),
            ],
        );
        write_document(&node, &self.header)
    }

    /// Spawns a plain copy of the prefab's records. The root is parented to
    /// `parent` and, if given, its transform is replaced by `transform`.
    /// References to entities outside the prefab are cleared (they would
    /// point at unrelated entities of `world`). Instances of other prefabs
    /// stored in the records are copied as they are, not expanded: use
    /// [`crate::prefab::PrefabCache::instantiate`] to place prefab assets.
    /// Returns the new root.
    pub fn instantiate(
        &self,
        world: &mut World,
        parent: Option<EntityId>,
        transform: Option<Transform>,
    ) -> Result<EntityId, SceneError> {
        self.instantiate_with(world, parent, transform, OutsideRefs::Clear)
    }

    /// [`Prefab::instantiate`] with an explicit policy for references to
    /// entities outside the prefab (the clipboard keeps them when pasting
    /// into the scene it was copied from).
    pub fn instantiate_with(
        &self,
        world: &mut World,
        parent: Option<EntityId>,
        transform: Option<Transform>,
        outside: OutsideRefs,
    ) -> Result<EntityId, SceneError> {
        if let Some(p) = parent
            && !world.contains(p)
        {
            return Err(SceneError::World(WorldError::NoSuchEntity(p)));
        }
        let mut records = self.entities.clone();
        let root_index = records
            .iter()
            .position(|r| r.id == self.root)
            .ok_or(SceneError::BadPrefabRoot(self.root))?;
        records.swap(0, root_index);
        records[0].parent = None;
        if let Some(t) = transform {
            records[0].transform = Some(t);
        }
        let ids = world.instantiate_records(&records, outside)?;
        let root = ids[0];
        if let Some(p) = parent {
            world.set_parent(root, Some(p))?;
        }
        world.update_global_transforms();
        Ok(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_validation_refuses_unsupported_values() {
        assert!(SceneSettings::default().validate().is_ok());
        let mut s = SceneSettings::default();
        s.environment.msaa_samples = 3;
        let e = s.validate().unwrap_err();
        assert!(e.to_string().contains("msaa_samples"), "{e}");
        for n in [1, 2, 4, 8] {
            s.environment.msaa_samples = n;
            assert!(s.validate().is_ok());
        }
        s.environment.shadows.cascades = 0;
        assert!(s.validate().is_err());
        s.environment.shadows.cascades = 4;
        s.environment.shadows.local_tile_resolution = 8192;
        s.environment.shadows.local_atlas_resolution = 4096;
        assert!(s.validate().is_err(), "a tile larger than the atlas");
        s.environment.shadows.local_tile_resolution = 512;
        s.gravity.y = f32::NAN;
        assert!(s.validate().is_err());
    }

    #[test]
    fn ambient_settings_validate_sanitize_and_resolve() {
        // Old documents load with the defaults: no tint, automatic clamp, no flat light.
        let env: EnvironmentSettings = ron::from_str("(ibl_intensity: 0.5)").unwrap();
        assert_eq!(env.ibl_tint, Vec3::ONE);
        assert_eq!(env.ibl_max_radiance, None);
        assert_eq!(env.flat_ambient_intensity, 0.0);
        assert_eq!(env.flat_ambient_radiance(), Vec3::ZERO);
        assert_eq!(env.ibl_radiance_limit(true), AUTO_IBL_MAX_RADIANCE);
        assert_eq!(env.ibl_radiance_limit(false), MAX_IBL_RADIANCE);

        let mut s = SceneSettings::default();
        s.environment.ibl_max_radiance = Some(500.0);
        s.environment.flat_ambient_color = Vec3::new(1.0, 0.5, 0.25);
        s.environment.flat_ambient_intensity = 0.01;
        s.validate().unwrap();
        assert_eq!(s.environment.ibl_radiance_limit(true), 500.0);
        assert_eq!(s.environment.ibl_radiance_limit(false), 500.0);
        assert_eq!(
            s.environment.flat_ambient_radiance(),
            Vec3::new(0.01, 0.005, 0.0025)
        );
        let back: SceneSettings = ron::from_str(&ron::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);

        s.environment.ibl_max_radiance = Some(0.0);
        s.environment.flat_ambient_intensity = -1.0;
        let fields: Vec<String> = s.problems().into_iter().map(|p| p.field).collect();
        assert!(fields.contains(&"environment.ibl_max_radiance".to_string()));
        assert!(fields.contains(&"environment.flat_ambient_intensity".to_string()));
        assert_eq!(s.environment.flat_ambient_radiance(), Vec3::ZERO);
        assert_eq!(s.environment.ibl_radiance_limit(true), MIN_IBL_RADIANCE);
        let notes = s.sanitize();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert_eq!(s.environment.ibl_max_radiance, Some(MIN_IBL_RADIANCE));
        assert_eq!(s.environment.flat_ambient_intensity, 0.0);
        s.validate().unwrap();
        // A non-finite limit is a problem, and the renderer never sees it.
        s.environment.ibl_max_radiance = Some(f32::NAN);
        assert!(s.validate().is_err());
        assert_eq!(s.environment.ibl_radiance_limit(true), MAX_IBL_RADIANCE);
    }

    #[test]
    fn every_non_finite_number_is_a_problem() {
        let mut s = SceneSettings::default();
        s.environment.fog.max_opacity = f32::INFINITY;
        s.environment.grading.lift.y = f32::NAN;
        s.environment.auto_exposure.min_ev100 = f32::NEG_INFINITY;
        s.environment.ssao.direct_lighting = f32::INFINITY;
        let fields: Vec<String> = s.problems().into_iter().map(|p| p.field).collect();
        for f in [
            "environment.fog.max_opacity",
            "environment.grading.lift[1]",
            "environment.auto_exposure.min_ev100",
            "environment.ssao.direct_lighting",
        ] {
            assert!(fields.iter().any(|x| x == f), "{f} in {fields:?}");
        }
        let e = s.validate().unwrap_err().to_string();
        assert!(e.contains("finite"), "{e}");
    }

    #[test]
    fn only_problems_an_edit_introduces_are_refused() {
        let mut stored = SceneSettings::default();
        stored.environment.shadows.local_atlas_resolution = 512;
        stored.environment.shadows.local_tile_resolution = 1024;
        assert!(stored.validate().is_err());
        // An unrelated edit passes.
        let mut next = stored.clone();
        next.gravity.y = -1.62;
        next.validate_change(&stored).unwrap();
        // A new problem does not.
        next.environment.msaa_samples = 3;
        assert!(next.validate_change(&stored).is_err());
        // Changing the bad value to another bad one is refused, fixing it
        // passes.
        let mut next = stored.clone();
        next.environment.shadows.local_tile_resolution = 2048;
        assert!(next.validate_change(&stored).is_err());
        next.environment.shadows.local_tile_resolution = 256;
        next.validate_change(&stored).unwrap();
    }

    #[test]
    fn sanitize_repairs_what_the_renderer_does_not_support() {
        let mut s = SceneSettings::default();
        s.environment.msaa_samples = 6;
        s.environment.shadows.cascades = 9;
        s.environment.shadows.resolution = 64;
        s.environment.shadows.max_local_shadows = 40;
        s.environment.shadows.local_atlas_resolution = 512;
        s.environment.shadows.local_tile_resolution = 1024;
        s.environment.fog.max_opacity = f32::INFINITY;
        s.environment.sky_tint.y = f32::NAN;
        s.environment.fog.density = 0.5;
        s.environment.reflection_probes.max_per_frame = 0;
        s.environment.reflection_probes.face_budget = 1000;
        s.environment.dynamic_gi.probes_per_frame = 70_000;
        s.environment.dynamic_gi.captures_per_frame = 65;
        s.environment.dynamic_gi.blend_time = 61.0;
        let problems = s.problems();
        for field in [
            "reflection_probes.max_per_frame",
            "reflection_probes.face_budget",
            "dynamic_gi.probes_per_frame",
            "dynamic_gi.captures_per_frame",
            "dynamic_gi.blend_time",
        ] {
            let field = format!("environment.{field}");
            assert!(problems.iter().any(|p| p.field == field), "{problems:?}");
        }
        let notes = s.sanitize();
        assert_eq!(notes.len(), 12, "{notes:?}");
        assert!(s.validate().is_ok(), "{:?}", s.problems());
        let d = SceneSettings::default();
        assert_eq!(s.environment.msaa_samples, 4);
        assert_eq!(s.environment.shadows.cascades, 4);
        assert_eq!(s.environment.shadows.resolution, 256);
        assert_eq!(s.environment.shadows.max_local_shadows, 32);
        assert_eq!(s.environment.shadows.local_tile_resolution, 512);
        assert_eq!(s.environment.fog.max_opacity, d.environment.fog.max_opacity);
        assert_eq!(s.environment.sky_tint, d.environment.sky_tint);
        assert_eq!(s.environment.fog.density, 0.5, "valid values are kept");
        assert_eq!(s.environment.reflection_probes.max_per_frame, 1);
        assert_eq!(s.environment.reflection_probes.face_budget, 24);
        assert_eq!(s.environment.dynamic_gi.probes_per_frame, 65_536);
        assert_eq!(s.environment.dynamic_gi.captures_per_frame, 64);
        assert_eq!(s.environment.dynamic_gi.blend_time, 60.0);
        assert!(s.sanitize().is_empty(), "nothing left to repair");
    }

    #[test]
    fn scene_loads_repair_unsupported_settings_with_a_warning() {
        let text = "(version: 2, settings: (environment: (msaa_samples: 3, fog: (max_opacity: inf), shadows: (local_atlas_resolution: 512, local_tile_resolution: 1024))), entities: [])";
        let (scene, warnings) = SceneFile::from_ron_with_warnings(text).unwrap();
        assert!(scene.settings.validate().is_ok());
        assert_eq!(scene.settings.environment.msaa_samples, 2);
        assert_eq!(
            scene.settings.environment.shadows.local_tile_resolution,
            512
        );
        assert!(scene.settings.environment.fog.max_opacity.is_finite());
        assert_eq!(warnings.len(), 3, "{warnings:?}");
    }

    #[test]
    fn legacy_exposure_multiplier_migrates_to_ev() {
        // A scene written before exposure_ev: the multiplier becomes stops,
        // the image brightness (the multiplier) stays the same.
        let text = "(version: 2, settings: (environment: (exposure: 0.8)), entities: [])";
        let (scene, _) = SceneFile::from_ron_with_warnings(text).unwrap();
        let env = &scene.settings.environment;
        assert_eq!(env.legacy_exposure, None);
        assert!((env.exposure_ev - 0.8f32.log2()).abs() < 1e-6);
        assert!((env.exposure_multiplier() - 0.8).abs() < 1e-5);
        // Saved as exposure_ev only; reloading keeps the value.
        let saved = scene.to_ron().unwrap();
        assert!(
            saved.contains("exposure_ev") && !saved.contains("exposure:"),
            "{saved}"
        );
        let (back, _) = SceneFile::from_ron_with_warnings(&saved).unwrap();
        assert!((back.settings.environment.exposure_ev - env.exposure_ev).abs() < 1e-6);
        // An unmigrated value (e.g. from JSON) still renders the same.
        let raw: EnvironmentSettings = serde_json::from_str(r#"{"exposure": 2.0}"#).unwrap();
        assert!((raw.exposure_multiplier() - 2.0).abs() < 1e-5);
        assert!(
            !serde_json::to_string(&raw)
                .unwrap()
                .contains("\"exposure\"")
        );
        // Nonsense legacy values are ignored, extreme ones clamped.
        let mut bad = EnvironmentSettings {
            exposure_ev: f32::NAN,
            legacy_exposure: Some(-3.0),
            ..EnvironmentSettings::default()
        };
        assert_eq!(bad.effective_exposure_ev(), 0.0);
        assert!(bad.migrate_legacy_exposure().is_some());
        assert_eq!(bad.exposure_ev, 0.0);
        // A file without either field gets 0 EV, finite after loading.
        let (plain, w) = SceneFile::from_ron_with_warnings(
            "(version: 2, settings: (environment: ()), entities: [])",
        )
        .unwrap();
        assert_eq!(plain.settings.environment.exposure_ev, 0.0);
        assert!(w.is_empty());
        // Both set: exposure_ev wins (not added), with a warning.
        let (both, w) = SceneFile::from_ron_with_warnings(
            "(version: 2, settings: (environment: (exposure_ev: 1.5, exposure: 4.0)), entities: [])",
        )
        .unwrap();
        let env = &both.settings.environment;
        assert_eq!(env.exposure_ev, 1.5);
        assert_eq!(env.legacy_exposure, None);
        assert!(w.iter().any(|w| w.contains("ignored")), "{w:?}");
        let explicit_zero = EnvironmentSettings {
            exposure_ev: 0.0,
            legacy_exposure: Some(4.0),
            ..EnvironmentSettings::default()
        };
        assert_eq!(explicit_zero.effective_exposure_ev(), 0.0);
        let huge = EnvironmentSettings {
            exposure_ev: 1e9,
            ..EnvironmentSettings::default()
        };
        assert_eq!(
            huge.effective_exposure_ev(),
            crate::lookdev::MAX_EXPOSURE_EV
        );
        assert_eq!(
            EnvironmentSettings::default().migrate_legacy_exposure(),
            None
        );
    }
    use crate::components::*;
    use glam::{Quat, Vec4};

    fn sample_world() -> World {
        let mut w = World::new();
        let cam = w.spawn_named("Camera");
        w.insert(cam, Camera::default()).unwrap();
        w.insert(cam, Transform::from_translation(Vec3::new(0.0, 2.0, 8.0)))
            .unwrap();
        let cube = w.spawn_named("Cube");
        w.insert(
            cube,
            MeshRenderer::primitive(Primitive::Cube, Material::color(Vec3::new(1.0, 0.2, 0.2))),
        )
        .unwrap();
        w.insert(cube, RigidBody::default()).unwrap();
        w.insert(cube, Collider::default()).unwrap();
        let mut script = Script::new("scripts/spin.spk");
        script.fields.insert("speed".into(), FieldValue::Float(2.5));
        script
            .fields
            .insert("target".into(), FieldValue::Entity(cam));
        w.insert(cube, script).unwrap();
        let child = w.spawn_named("Child");
        w.set_parent(child, Some(cube)).unwrap();
        w.insert(child, PointLight::default()).unwrap();
        w.insert(child, Tags(vec!["light".into()])).unwrap();
        w
    }

    #[test]
    fn scene_round_trip_preserves_everything() {
        let w = sample_world();
        let mut settings = SceneSettings::default();
        settings.environment.hdri = Some("hdri/sky.hdr".into());
        settings.environment.tonemapping = Tonemapping::AgX;
        let scene = SceneFile::from_world(&w, "Test", settings);
        let text = scene.to_ron().unwrap();
        let parsed = SceneFile::from_ron(&text).unwrap();
        assert_eq!(parsed, scene);

        let w2 = parsed.to_world().unwrap();
        assert_eq!(w2.entities(), w.entities());
        for id in w.entities() {
            assert_eq!(w2.record(id).unwrap(), w.record(id).unwrap());
        }
        // Global transforms are recomputed after load.
        let child = w2.find_by_name("Child").unwrap();
        assert!(w2.has::<GlobalTransform>(child));
    }

    #[test]
    fn scene_text_is_human_friendly() {
        let scene = SceneFile::from_world(&sample_world(), "Test", SceneSettings::default());
        let text = scene.to_ron().unwrap();
        assert!(text.contains("name: \"Camera\""), "{text}");
        assert!(text.contains("implicit_some"), "{text}");
        assert!(
            !text.contains("near:"),
            "default camera fields are omitted: {text}"
        );
        assert!(
            !text.contains("audio_source"),
            "absent components are omitted"
        );
    }

    #[test]
    fn hand_written_scene_parses_with_defaults() {
        let text = r#"
            (
                version: 1,
                entities: [
                    (id: 3, name: "Floor", mesh_renderer: (mesh: Primitive(Plane))),
                    (id: 7, name: "Ball", parent: 3, transform: (translation: (0.0, 1.0, 0.0))),
                ],
            )
        "#;
        let scene = SceneFile::from_ron(text).unwrap();
        let w = scene.to_world().unwrap();
        let ball = w.find_by_name("Ball").unwrap();
        assert_eq!(ball, EntityId(7));
        assert_eq!(w.parent(ball), Some(EntityId(3)));
        let t = w.get::<Transform>(ball).unwrap();
        assert_eq!(t.scale, Vec3::ONE);
        assert_eq!(t.rotation, Quat::IDENTITY);
        assert_eq!(w.next_id(), EntityId(8));
        assert_eq!(scene.settings, SceneSettings::default());
    }

    #[test]
    fn parse_errors_report_position() {
        let err = SceneFile::from_ron("(version: 1, entities: [ (id: ) ])").unwrap_err();
        match err {
            SceneError::Parse { line, col, .. } => {
                assert_eq!(line, 1);
                assert!(col > 1);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn rejects_future_versions_and_bad_ids() {
        assert_eq!(
            SceneFile::from_ron("(version: 0)").unwrap_err(),
            SceneError::UnsupportedVersion { found: 0 }
        );
        assert_eq!(
            SceneFile::from_ron("(version: 1, entities: [(id: 1), (id: 1)])").unwrap_err(),
            SceneError::BadId(EntityId(1))
        );
        assert_eq!(
            SceneFile::from_ron("(version: 1, entities: [(id: 0)])").unwrap_err(),
            SceneError::BadId(EntityId(0))
        );
        assert_eq!(
            SceneFile::from_ron("(version: 1, entities: [(id: 18446744073709551614)])")
                .unwrap_err(),
            SceneError::BadId(EntityId(18446744073709551614))
        );
        // The largest allowed id still leaves room to spawn.
        let max = EntityId::MAX.0;
        let mut w = SceneFile::from_ron(&format!("(version: 1, entities: [(id: {max})])"))
            .unwrap()
            .to_world()
            .unwrap();
        assert!(w.spawn() > EntityId::MAX);
    }

    #[test]
    fn load_into_replaces_world() {
        let mut w = sample_world();
        let scene = SceneFile::new("Empty");
        scene.load_into(&mut w).unwrap();
        assert!(w.is_empty());
    }

    #[test]
    fn prefab_round_trip_and_instantiate() {
        let w = sample_world();
        let cube = w.find_by_name("Cube").unwrap();
        let prefab = Prefab::from_world(&w, cube).unwrap();
        assert_eq!(prefab.entities.len(), 2);
        let text = prefab.to_ron().unwrap();
        let prefab = Prefab::from_ron(&text).unwrap();

        let mut target = World::new();
        let holder = target.spawn_named("Holder");
        let a = prefab
            .instantiate(
                &mut target,
                Some(holder),
                Some(Transform::from_translation(Vec3::new(5.0, 0.0, 0.0))),
            )
            .unwrap();
        let b = prefab.instantiate(&mut target, None, None).unwrap();
        assert_ne!(a, b);
        assert_eq!(target.parent(a), Some(holder));
        assert_eq!(target.parent(b), None);
        assert_eq!(
            target.get::<Transform>(a).unwrap().translation,
            Vec3::new(5.0, 0.0, 0.0)
        );
        assert_eq!(target.children(a).len(), 1);
        assert_eq!(target.children(b).len(), 1);
        assert_ne!(target.children(a), target.children(b));
        assert_eq!(target.name(target.children(a)[0]), "Child");
        // An entity field pointing outside the prefab is cleared: in another
        // world that id would name an unrelated entity.
        let s = target.get::<Script>(a).unwrap();
        assert_eq!(s.fields["target"], FieldValue::Entity(EntityId::INVALID));
        let mr = target.get::<MeshRenderer>(a).unwrap();
        assert_eq!(mr.material.base_color, Vec4::new(1.0, 0.2, 0.2, 1.0));
    }

    /// A scene with one linked instance whose overrides are `overrides`
    /// (entity key → component → field path → value).
    fn scene_with_instance(overrides: serde_json::Value) -> SceneFile {
        let mut w = World::new();
        let root = w.spawn_named("Gate");
        let overrides: std::collections::BTreeMap<String, crate::prefab::EntityOverride> =
            serde_json::from_value(overrides).unwrap();
        w.insert(
            root,
            crate::PrefabInstance {
                path: "prefabs/gate.prefab.ron".into(),
                entities: [("1".to_string(), root)].into_iter().collect(),
                overrides,
                ..Default::default()
            },
        )
        .unwrap();
        SceneFile::from_world(&w, "T", SceneSettings::default())
    }

    #[test]
    fn long_prefab_instances_put_each_override_on_its_own_line() {
        // A short instance stays on its line, like every component.
        let short = scene_with_instance(serde_json::json!({}));
        let text = short.to_ron().unwrap();
        let line = text
            .lines()
            .find(|l| l.contains("prefab_instance"))
            .unwrap();
        assert!(line.trim_end().ends_with("),"), "{text}");
        assert!(line.contains("entities: {\"1\": 1}"), "{text}");
        assert_eq!(SceneFile::from_ron(&text).unwrap(), short);

        let long = scene_with_instance(serde_json::json!({
            "1": {"set": {"name": {"": "Gate 2"}}},
            "3": {"set": {"script": {
                "fields/open_time": {"Float": 0.6},
                "fields/swing": {"Bool": true},
                "fields/swing_degrees": {"Float": 110.0},
                "connections": [{"function": "on_opened", "signal": "opened", "target": 4}],
            }}, "removed": ["collider"]},
        }));
        let text = long.to_ron().unwrap();
        assert!(text.lines().all(|l| l.len() <= LINE_WIDTH), "{text}");
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        for expected in [
            "prefab_instance: (",
            "path: \"prefabs/gate.prefab.ron\",",
            "\"fields/open_time\": {\"Float\": 0.6},",
            "\"fields/swing\": {\"Bool\": true},",
            "\"fields/swing_degrees\": {\"Float\": 110.0},",
            "removed: [\"collider\"],",
        ] {
            assert!(lines.contains(&expected), "{expected:?} missing:\n{text}");
        }
        // Keys in a stable (sorted) order, the text reads back as the same
        // scene and saving it again changes nothing.
        let at = |needle: &str| text.find(needle).unwrap();
        assert!(at("\"connections\"") < at("\"fields/open_time\""));
        assert!(at("\"fields/open_time\"") < at("\"fields/swing\""));
        let back = SceneFile::from_ron(&text).unwrap();
        assert_eq!(back, long);
        assert_eq!(back.to_ron().unwrap(), text);
    }

    #[test]
    fn old_one_line_instances_and_long_floats_still_load() {
        let text = r#"#![enable(implicit_some)]
(
  version: 2,
  name: "T",
  entities: [
    (
      id: 1,
      name: "Gate",
      prefab_instance: (path: "prefabs/plate_gate.prefab.ron", entities: {"1": 1}, overrides: {"3": (set: {"script": {"fields/open_time": {"Float": 0.6000000238418579}, "fields/swing": {"Bool": true}, "fields/swing_degrees": {"Float": 110.0}}})}),
    ),
  ],
)
"#;
        let scene = SceneFile::from_ron(text).unwrap();
        let inst = scene.entities[0].prefab_instance.as_ref().unwrap();
        let open = &inst.overrides["3"].set["script"]["fields/open_time"];
        assert_eq!(open["Float"].as_f64(), Some(0.6000000238418579));
        // Saved in the new layout, with the same values.
        let saved = scene.to_ron().unwrap();
        assert!(
            saved
                .lines()
                .any(|l| l.trim() == "\"fields/swing\": {\"Bool\": true},"),
            "{saved}"
        );
        assert_eq!(SceneFile::from_ron(&saved).unwrap(), scene);
    }

    #[test]
    fn prefab_requires_root() {
        let text = "(version: 1, root: 5, entities: [(id: 1)])";
        assert_eq!(
            Prefab::from_ron(text).unwrap_err(),
            SceneError::BadPrefabRoot(EntityId(5))
        );
    }

    #[test]
    fn json_and_ron_agree_on_records() {
        let w = sample_world();
        let cube = w.find_by_name("Cube").unwrap();
        let rec = w.record(cube).unwrap();
        let json = serde_json::to_string(&rec).unwrap();
        let back: EntityRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back, rec);
    }

    #[test]
    fn compact_save_round_trips_and_omits_defaults() {
        let w = sample_world();
        let scene = SceneFile::from_world(&w, "Test", SceneSettings::default());
        let text = scene.to_ron().unwrap();
        // Defaults are omitted, per field.
        assert!(
            !text.contains("settings"),
            "default settings omitted: {text}"
        );
        assert!(!text.contains("scale:"), "{text}");
        assert!(!text.contains("gravity_scale"), "{text}");
        assert!(text.contains("rigid_body: ()"), "{text}");
        assert!(text.contains("speed"), "{text}");
        // One line per component.
        assert!(
            text.lines()
                .any(|l| l.trim_start().starts_with("mesh_renderer: (") && l.ends_with("),")),
            "{text}"
        );
        // load → save → load yields identical worlds and identical text.
        let parsed = SceneFile::from_ron(&text).unwrap();
        let w2 = parsed.to_world().unwrap();
        assert_eq!(w2.entities(), w.entities());
        for id in w.entities() {
            assert_eq!(w2.record(id).unwrap(), w.record(id).unwrap());
        }
        assert_eq!(parsed.to_ron().unwrap(), text);
    }

    #[test]
    fn records_are_written_in_id_order() {
        let mut scene = SceneFile::from_world(&sample_world(), "T", SceneSettings::default());
        scene.entities.reverse();
        let text = scene.to_ron().unwrap();
        let first = text.find("id: 1,").unwrap();
        let last = text.find("id: 3,").unwrap();
        assert!(first < last, "{text}");
    }

    #[test]
    fn sandbox_scene_shrinks_when_resaved() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/scenes/main.scene.ron");
        let text = std::fs::read_to_string(path).unwrap();
        let (scene, warnings) = SceneFile::from_ron_with_warnings(&text).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let resaved = scene.to_ron().unwrap();
        // Writing every field (format version 1) took about five times the
        // lines of the hand-written file; the compact form is no longer than
        // the original.
        let verbose = ron::ser::to_string_pretty(&scene, pretty().depth_limit(usize::MAX)).unwrap();
        let (orig, compact, full) = (
            text.lines().count(),
            resaved.lines().count(),
            verbose.lines().count(),
        );
        assert!(compact <= orig, "{compact} > {orig}");
        assert!(full > compact * 4, "{full} vs {compact}");
        // The leading comment block is kept.
        assert!(resaved.contains("// The Ember sandbox"), "{resaved}");
        let back = SceneFile::from_ron(&resaved).unwrap();
        assert_eq!(back.entities, scene.entities);
        assert_eq!(back.settings, scene.settings);
    }

    #[test]
    fn unknown_fields_are_reported_not_silently_dropped() {
        let text = r#"(
            version: 2,
            future_setting: 3,
            entities: [(id: 1, name: "A", hologram: (glow: 1.0), transform: (translation: (1.0, 0.0, 0.0), wobble: true))],
        )"#;
        let (scene, warnings) = SceneFile::from_ron_with_warnings(text).unwrap();
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("hologram")));
        assert!(warnings.iter().any(|w| w.contains("wobble")));
        assert_eq!(
            scene.entities[0].transform.unwrap().translation,
            Vec3::new(1.0, 0.0, 0.0)
        );
    }

    #[test]
    fn newer_versions_load_with_a_warning() {
        let (scene, warnings) =
            SceneFile::from_ron_with_warnings("(version: 99, entities: [(id: 1, name: \"A\")])")
                .unwrap();
        assert_eq!(scene.entities.len(), 1);
        assert!(warnings[0].contains("newer engine"), "{warnings:?}");
        assert_eq!(scene.version, FORMAT_VERSION);
    }

    #[test]
    fn version_1_files_still_load_and_are_migrated() {
        // A version 1 scene spells out every field.
        let v1 = r#"#![enable(implicit_some)]
(
  version: 1,
  name: "Old",
  settings: (
    gravity: (0.0, -9.81, 0.0),
    environment: (hdri: None, exposure: 1.0, tonemapping: Aces, ibl_intensity: 1.0, show_skybox: true, clear_color: (0.1, 0.1, 0.12),
      bloom: (enabled: true, threshold: 1.0, intensity: 0.15),
      ssao: (enabled: true, radius: 0.5, intensity: 1.0),
      shadows: (enabled: true, cascades: 4, resolution: 2048, max_distance: 80.0, pcf_radius: 1.5)),
  ),
  entities: [
    (
      id: 1,
      name: "Box",
      transform: (translation: (0.0, 1.0, 0.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.0, 1.0, 1.0)),
      camera: (fov_y_degrees: 60.0, near: 0.1, far: 500.0, primary: true),
    ),
  ],
)"#;
        let (scene, warnings) = SceneFile::from_ron_with_warnings(v1).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(scene.version, FORMAT_VERSION);
        assert_eq!(scene.settings, SceneSettings::default());
        let text = scene.to_ron().unwrap();
        assert!(text.contains("version: 1"), "nothing needs version 2");
        assert!(text.contains("camera: ()"), "{text}");
        assert_eq!(SceneFile::from_ron(&text).unwrap().entities, scene.entities);

        // A version 1 prefab with references outside itself: migrated by
        // clearing them, with a note.
        let v1_prefab = r#"(
            version: 1,
            root: 4,
            entities: [
                (id: 4, parent: 1, script: (path: "a.spk", fields: {"cam": Entity(1), "me": Entity(4)})),
                (id: 5, parent: 4, joint: (target: 2)),
            ],
        )"#;
        let (prefab, notes) = Prefab::from_ron_with_warnings(v1_prefab).unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        let root = &prefab.entities[0];
        assert_eq!(root.parent, None);
        let fields = &root.script.as_ref().unwrap().fields;
        assert_eq!(fields["cam"], FieldValue::Entity(EntityId::INVALID));
        assert_eq!(fields["me"], FieldValue::Entity(EntityId(4)));
        assert_eq!(prefab.entities[1].joint.unwrap().target, EntityId::INVALID);
        assert_eq!(prefab.entities[1].parent, Some(Parent(EntityId(4))));
    }

    #[test]
    fn files_use_the_lowest_version_that_represents_them() {
        let mut w = sample_world();
        let plain = SceneFile::from_world(&w, "T", SceneSettings::default());
        assert!(plain.to_ron().unwrap().contains("version: 1,"));
        let cam = w.find_by_name("Camera").unwrap();
        w.insert(cam, crate::Persistent {}).unwrap();
        let with_new = SceneFile::from_world(&w, "T", SceneSettings::default());
        let text = with_new.to_ron().unwrap();
        assert!(text.contains("version: 2,"), "{text}");
        assert_eq!(
            SceneFile::from_ron(&text).unwrap().entities,
            with_new.entities
        );
        let cube = w.find_by_name("Cube").unwrap();
        let prefab = Prefab::from_world(&w, cube).unwrap();
        assert!(prefab.to_ron().unwrap().contains("version: 1,"));
    }

    #[test]
    fn load_into_is_atomic() {
        let mut w = sample_world();
        let before: Vec<EntityRecord> =
            w.entities().iter().map(|e| w.record(*e).unwrap()).collect();
        let mut bad = SceneFile::new("Bad");
        bad.entities = vec![
            EntityRecord {
                id: EntityId(1),
                ..EntityRecord::default()
            },
            EntityRecord {
                id: EntityId(1),
                ..EntityRecord::default()
            },
        ];
        assert!(bad.load_into(&mut w).is_err());
        let after: Vec<EntityRecord> = w.entities().iter().map(|e| w.record(*e).unwrap()).collect();
        assert_eq!(before, after);
    }
}

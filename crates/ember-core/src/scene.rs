//! Scene and prefab documents.
//!
//! Scenes are stored as RON (`*.scene.ron`) and prefabs as RON
//! (`*.prefab.ron`). Both contain a list of [`EntityRecord`]s; prefabs also
//! identify their root. Documents carry a format version so that future
//! changes can be migrated explicitly instead of silently misread.

use std::collections::HashSet;

use glam::Vec3;
use ron::extensions::Extensions;
use ron::ser::PrettyConfig;
use serde::{Deserialize, Serialize};

pub use crate::lookdev::{AutoExposureSettings, ColorGradingSettings, FogMode, FogSettings};
pub use crate::world::EntityRecord;
use crate::{EntityId, Transform, World, WorldError};

/// Current scene/prefab format version.
pub const FORMAT_VERSION: u32 = 1;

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
    /// The document was written by a newer (unsupported) engine version.
    #[error("unsupported format version {found} (this engine supports up to {FORMAT_VERSION})")]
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
}

impl Default for BloomSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: 1.0,
            intensity: 0.15,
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
    /// Exposure multiplier applied before tonemapping.
    pub exposure: f32,
    /// Tonemapping operator.
    pub tonemapping: Tonemapping,
    /// Scale of image-based (ambient) lighting.
    pub ibl_intensity: f32,
    /// Brightness of the visible sky relative to `ibl_intensity`.
    pub sky_intensity: f32,
    /// Linear RGB tint of the environment (sky and ambient light).
    pub sky_tint: Vec3,
    /// Rotation of the environment around the vertical axis, in degrees.
    pub hdri_rotation: f32,
    /// Draw the environment as the background.
    pub show_skybox: bool,
    /// Background color when the skybox is hidden.
    pub clear_color: Vec3,
    /// Bloom.
    pub bloom: BloomSettings,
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
    /// Eye adaptation.
    pub auto_exposure: AutoExposureSettings,
    /// MSAA samples: 1 (off), 2, 4 or 8 (unsupported counts fall back).
    pub msaa_samples: u32,
    /// Fast approximate anti-aliasing.
    pub fxaa: bool,
}

impl Default for EnvironmentSettings {
    fn default() -> Self {
        Self {
            hdri: None,
            exposure: 1.0,
            tonemapping: Tonemapping::Aces,
            ibl_intensity: 1.0,
            sky_intensity: 1.0,
            sky_tint: Vec3::ONE,
            hdri_rotation: 0.0,
            show_skybox: true,
            clear_color: Vec3::new(0.1, 0.1, 0.12),
            bloom: BloomSettings::default(),
            ssao: SsaoSettings::default(),
            shadows: ShadowSettings::default(),
            fog: FogSettings::default(),
            grading: ColorGradingSettings::default(),
            color_lut: None,
            auto_exposure: AutoExposureSettings::default(),
            msaa_samples: 1,
            fxaa: true,
        }
    }
}

/// Per-scene settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneSettings {
    /// Gravity acceleration (m/s²).
    pub gravity: Vec3,
    /// Rendering environment.
    pub environment: EnvironmentSettings,
}

impl Default for SceneSettings {
    fn default() -> Self {
        Self {
            gravity: Vec3::new(0.0, -9.81, 0.0),
            environment: EnvironmentSettings::default(),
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
}

impl SceneFile {
    /// An empty scene.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: FORMAT_VERSION,
            name: name.into(),
            settings: SceneSettings::default(),
            entities: Vec::new(),
        }
    }

    /// Captures every entity of `world`.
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
        }
    }

    /// Parses and validates a scene document.
    pub fn from_ron(text: &str) -> Result<Self, SceneError> {
        let scene: SceneFile = ron::Options::default()
            .with_default_extension(Extensions::IMPLICIT_SOME)
            .from_str(text)?;
        if scene.version > FORMAT_VERSION {
            return Err(SceneError::UnsupportedVersion {
                found: scene.version,
            });
        }
        validate_ids(&scene.entities)?;
        Ok(scene)
    }

    /// Serializes to pretty RON.
    pub fn to_ron(&self) -> Result<String, SceneError> {
        ron::ser::to_string_pretty(self, pretty()).map_err(|e| SceneError::Serialize(e.to_string()))
    }

    /// Builds a new world containing this scene's entities with their ids.
    pub fn to_world(&self) -> Result<World, SceneError> {
        let mut world = World::new();
        self.load_into(&mut world)?;
        Ok(world)
    }

    /// Replaces the contents of `world` with this scene.
    pub fn load_into(&self, world: &mut World) -> Result<(), SceneError> {
        validate_ids(&self.entities)?;
        world.clear();
        for r in &self.entities {
            world.spawn_with_id(r.id)?;
        }
        for r in &self.entities {
            world.apply_record(r.id, r)?;
        }
        world.update_global_transforms();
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
}

impl Prefab {
    /// Captures `root` and all its descendants.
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
        })
    }

    /// Parses and validates a prefab document.
    pub fn from_ron(text: &str) -> Result<Self, SceneError> {
        let prefab: Prefab = ron::Options::default()
            .with_default_extension(Extensions::IMPLICIT_SOME)
            .from_str(text)?;
        if prefab.version > FORMAT_VERSION {
            return Err(SceneError::UnsupportedVersion {
                found: prefab.version,
            });
        }
        validate_ids(&prefab.entities)?;
        if !prefab.entities.iter().any(|r| r.id == prefab.root) {
            return Err(SceneError::BadPrefabRoot(prefab.root));
        }
        Ok(prefab)
    }

    /// Serializes to pretty RON.
    pub fn to_ron(&self) -> Result<String, SceneError> {
        ron::ser::to_string_pretty(self, pretty()).map_err(|e| SceneError::Serialize(e.to_string()))
    }

    /// Spawns a copy of the prefab. The root is parented to `parent` and, if
    /// given, its transform is replaced by `transform`. Returns the new root.
    pub fn instantiate(
        &self,
        world: &mut World,
        parent: Option<EntityId>,
        transform: Option<Transform>,
    ) -> Result<EntityId, SceneError> {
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
        let ids = world.instantiate_records(&records)?;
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
            SceneFile::from_ron("(version: 99)").unwrap_err(),
            SceneError::UnsupportedVersion { found: 99 }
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
        // An entity field pointing outside the prefab is preserved as-is.
        let s = target.get::<Script>(a).unwrap();
        assert!(matches!(s.fields["target"], FieldValue::Entity(_)));
        let mr = target.get::<MeshRenderer>(a).unwrap();
        assert_eq!(mr.material.base_color, Vec4::new(1.0, 0.2, 0.2, 1.0));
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
}

//! Shared particle effects: a particle emitter saved as an asset (`*.vfx.ron`) that any
//! number of entities follow.
//!
//! Artists tune one fire and want every torch in the level to burn the same way; copying
//! twenty emitter fields to each torch by hand (and again after every tweak) is what
//! testers gave up on. An entity's [`ParticleEmitter`] can therefore name an effect
//! asset in [`ParticleEmitter::effect`]: the editor keeps its settings equal to the
//! asset's, except the fields listed in [`ParticleEmitter::overrides`], which the entity
//! keeps for itself (one torch a little bigger). The emitter in the scene still carries
//! every value, so a game runs without ever reading the asset, and scenes saved before
//! effect assets (inline emitters, no `effect`) load unchanged.
//!
//! Field names are the emitter's serialized top-level keys; an override replaces the
//! whole field (the whole size curve, the whole module stack), which keeps resolving
//! simple and predictable.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::particles::ParticleEmitter;

/// File name ending of effect assets.
pub const EFFECT_EXT: &str = ".vfx.ron";

/// Format version written by [`EffectAsset::to_ron`].
pub const EFFECT_VERSION: u32 = 1;

/// Largest effect asset read (bytes); a bigger file is refused rather than parsed.
pub const MAX_EFFECT_BYTES: usize = 4 << 20;

/// Emitter fields that describe the link itself, never shared or overridden.
const LINK_FIELDS: [&str; 2] = ["effect", "overrides"];

/// Why an effect asset could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum EffectAssetError {
    /// The file is bigger than [`MAX_EFFECT_BYTES`].
    #[error("effect asset is {0} bytes, more than the {MAX_EFFECT_BYTES} allowed")]
    TooLarge(usize),
    /// The file is not valid UTF-8 RON of an effect.
    #[error("not a valid effect asset: {0}")]
    Parse(String),
    /// Written by a newer engine.
    #[error("effect asset version {0} is newer than this engine supports ({EFFECT_VERSION})")]
    Version(u32),
    /// The effect could not be serialized.
    #[error("cannot write the effect: {0}")]
    Serialize(String),
}

/// The contents of a `*.vfx.ron` file: one particle emitter, without link fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectAsset {
    /// Format version ([`EFFECT_VERSION`]).
    pub version: u32,
    /// The shared emitter settings.
    pub emitter: ParticleEmitter,
}

impl Default for EffectAsset {
    fn default() -> Self {
        Self {
            version: EFFECT_VERSION,
            emitter: ParticleEmitter::default(),
        }
    }
}

impl EffectAsset {
    /// An asset holding `emitter`'s settings (its link to another asset dropped).
    #[must_use]
    pub fn from_emitter(emitter: &ParticleEmitter) -> Self {
        let mut emitter = emitter.clone();
        emitter.effect = None;
        emitter.overrides.clear();
        Self {
            version: EFFECT_VERSION,
            emitter,
        }
    }

    /// Reads an asset from file bytes.
    ///
    /// # Errors
    /// Too large, not RON of an effect, or a newer version.
    pub fn parse(bytes: &[u8]) -> Result<Self, EffectAssetError> {
        if bytes.len() > MAX_EFFECT_BYTES {
            return Err(EffectAssetError::TooLarge(bytes.len()));
        }
        let text =
            std::str::from_utf8(bytes).map_err(|e| EffectAssetError::Parse(e.to_string()))?;
        let mut asset: Self =
            ron::from_str(text).map_err(|e| EffectAssetError::Parse(e.to_string()))?;
        if asset.version > EFFECT_VERSION {
            return Err(EffectAssetError::Version(asset.version));
        }
        asset.emitter.effect = None;
        asset.emitter.overrides.clear();
        Ok(asset)
    }

    /// The asset as pretty RON text.
    ///
    /// # Errors
    /// The emitter cannot be serialized (never for valid data).
    pub fn to_ron(&self) -> Result<String, EffectAssetError> {
        let config = ron::ser::PrettyConfig::new().struct_names(false);
        ron::ser::to_string_pretty(self, config)
            .map(|mut s| {
                s.push('\n');
                s
            })
            .map_err(|e| EffectAssetError::Serialize(e.to_string()))
    }
}

/// Whether `path` names an effect asset (by its ending, case ignored).
#[must_use]
pub fn is_effect_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(EFFECT_EXT)
}

/// The display name of an effect asset: its file name without [`EFFECT_EXT`]
/// (`effects/camp_fire.vfx.ron` → `camp_fire`).
#[must_use]
pub fn effect_name(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    let cut = file.len().saturating_sub(EFFECT_EXT.len());
    if is_effect_path(file) && file.is_char_boundary(cut) {
        &file[..cut]
    } else {
        file
    }
}

/// The emitter as a JSON object (empty for the impossible serialization failure).
fn fields(e: &ParticleEmitter) -> serde_json::Map<String, Value> {
    match serde_json::to_value(e) {
        Ok(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    }
}

/// The names of every shareable emitter field, in declaration order.
#[must_use]
pub fn shared_fields() -> Vec<String> {
    fields(&ParticleEmitter::default())
        .into_iter()
        .map(|(k, _)| k)
        .filter(|k| !LINK_FIELDS.contains(&k.as_str()))
        .collect()
}

/// The shareable fields whose values differ between `a` and `b`, in declaration order
/// (what an instance overrides when `b` is its asset).
#[must_use]
pub fn differing_fields(a: &ParticleEmitter, b: &ParticleEmitter) -> Vec<String> {
    let fa = fields(a);
    let fb = fields(b);
    shared_fields()
        .into_iter()
        .filter(|k| fa.get(k) != fb.get(k))
        .collect()
}

/// `instance` following `asset`: every shareable field takes the asset's value except
/// the instance's [`ParticleEmitter::overrides`]; the link fields stay the instance's.
/// Unknown override names are ignored.
#[must_use]
pub fn resolve(instance: &ParticleEmitter, asset: &ParticleEmitter) -> ParticleEmitter {
    let own = fields(instance);
    let mut out = fields(asset);
    for name in &instance.overrides {
        if LINK_FIELDS.contains(&name.as_str()) {
            continue;
        }
        if let Some(v) = own.get(name) {
            out.insert(name.clone(), v.clone());
        }
    }
    match serde_json::from_value::<ParticleEmitter>(Value::Object(out)) {
        Ok(mut e) => {
            e.effect.clone_from(&instance.effect);
            e.overrides.clone_from(&instance.overrides);
            e
        }
        Err(_) => instance.clone(),
    }
}

/// Recomputes `instance`'s overrides against `asset` (the fields it differs in) and
/// returns whether they changed. Without a link nothing changes.
pub fn refresh_overrides(instance: &mut ParticleEmitter, asset: &ParticleEmitter) -> bool {
    if instance.effect.is_none() {
        return false;
    }
    let now = differing_fields(instance, asset);
    if now == instance.overrides {
        return false;
    }
    instance.overrides = now;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectPreset;

    #[test]
    fn an_asset_round_trips_and_drops_link_fields() {
        let mut e = EffectPreset::Fire.emitter();
        e.effect = Some("effects/other.vfx.ron".into());
        e.overrides = vec!["duration".into()];
        let asset = EffectAsset::from_emitter(&e);
        assert_eq!(asset.emitter.effect, None);
        let text = asset.to_ron().unwrap();
        assert!(!text.contains("overrides"), "{text}");
        let back = EffectAsset::parse(text.as_bytes()).unwrap();
        assert_eq!(back, asset);
    }

    #[test]
    fn bad_files_are_errors() {
        assert!(matches!(
            EffectAsset::parse(b"(version: 1, emitter: (duration: \"x\"))"),
            Err(EffectAssetError::Parse(_))
        ));
        assert!(matches!(
            EffectAsset::parse(b"(version: 99)"),
            Err(EffectAssetError::Version(99))
        ));
        assert!(matches!(
            EffectAsset::parse(&[0xff, 0xfe]),
            Err(EffectAssetError::Parse(_))
        ));
        let big = vec![b' '; MAX_EFFECT_BYTES + 1];
        assert!(matches!(
            EffectAsset::parse(&big),
            Err(EffectAssetError::TooLarge(_))
        ));
        // An empty asset is the default emitter.
        assert_eq!(
            EffectAsset::parse(b"()").unwrap().emitter,
            ParticleEmitter::default()
        );
    }

    #[test]
    fn resolving_keeps_overrides_and_takes_the_rest_from_the_asset() {
        let asset = EffectPreset::Fire.emitter();
        let mut inst = EffectPreset::Smoke.emitter();
        inst.effect = Some("effects/fire.vfx.ron".into());
        inst.duration = 9.0;
        inst.overrides = vec!["duration".into(), "effect".into(), "nonsense".into()];
        let r = resolve(&inst, &asset);
        assert_eq!(r.duration, 9.0);
        assert_eq!(r.max_particles, asset.max_particles);
        assert_eq!(r.modules, asset.modules);
        assert_eq!(r.looping, asset.looping);
        assert_eq!(r.effect, inst.effect);
        assert_eq!(r.overrides, inst.overrides);
    }

    #[test]
    fn overrides_are_the_fields_that_differ() {
        let asset = EffectPreset::Fire.emitter();
        let mut inst = asset.clone();
        assert!(
            !refresh_overrides(&mut inst, &asset),
            "unlinked: no overrides"
        );
        inst.effect = Some("effects/fire.vfx.ron".into());
        assert!(!refresh_overrides(&mut inst, &asset));
        inst.duration += 1.0;
        inst.seed = 7;
        assert!(refresh_overrides(&mut inst, &asset));
        assert_eq!(
            inst.overrides,
            vec!["duration".to_string(), "seed".to_string()]
        );
        inst.duration = asset.duration;
        assert!(refresh_overrides(&mut inst, &asset));
        assert_eq!(inst.overrides, vec!["seed".to_string()]);
        assert!(
            !shared_fields()
                .iter()
                .any(|f| f == "effect" || f == "overrides")
        );
    }

    #[test]
    fn names_and_paths() {
        assert!(is_effect_path("effects/Fire.VFX.ron"));
        assert!(!is_effect_path("effects/fire.ron"));
        assert_eq!(effect_name("effects/camp_fire.vfx.ron"), "camp_fire");
        assert_eq!(effect_name("plain.ron"), "plain.ron");
    }

    #[test]
    fn inline_emitters_load_and_save_without_link_fields() {
        let e = ParticleEmitter::default();
        let text = ron::to_string(&e).unwrap();
        assert!(
            !text.contains("effect:") && !text.contains("overrides"),
            "{text}"
        );
        let back: ParticleEmitter = ron::from_str("(duration: 2.0)").unwrap();
        assert_eq!(back.effect, None);
        assert!(back.overrides.is_empty());
    }
}

//! Sky presets: a whole lighting mood (sky, sun, exposure) in one click.
//!
//! Lighting a scene means balancing the sky, the sun and the exposure
//! together; a tester who wanted a sunset had to lower the sun, tint it,
//! darken the sky and raise the exposure by hand, and a night took the same
//! again. Unreal's and Unity's sample skies and Godot's environment presets
//! start from a mood; Ember's presets do too: Day, Sunset, Night and
//! Overcast use the physical sky ([`ember_runtime::core::atmosphere`]) with
//! the sun placed for the time of day, Space removes the air, and Studio is
//! the neutral grey look-development sky. Each is one undo step; the sun is
//! created when the scene has none and keeps its compass direction.

use ember_runtime::core::atmosphere::SkyLook;
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::lookdev::SkyGradient;
use ember_runtime::core::scene::EnvironmentSettings;
use ember_runtime::core::world::Uid;
use ember_runtime::core::{DirectionalLight, EntityId, Transform, World};

use super::{EditorCore, EditorError, EditorResult};

/// A lighting mood (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkyPreset {
    /// A clear midday sky.
    Day,
    /// The sun on the horizon.
    Sunset,
    /// Moonlight and stars.
    Night,
    /// A grey, hazy sky.
    Overcast,
    /// No air: black sky, stars, a hard sun.
    Space,
    /// A neutral grey studio sky for judging materials.
    Studio,
}

impl SkyPreset {
    /// Every preset, in menu order.
    pub const ALL: [SkyPreset; 6] = [
        SkyPreset::Day,
        SkyPreset::Sunset,
        SkyPreset::Night,
        SkyPreset::Overcast,
        SkyPreset::Space,
        SkyPreset::Studio,
    ];

    /// Lowercase name (RPC).
    pub fn name(self) -> &'static str {
        match self {
            SkyPreset::Day => "day",
            SkyPreset::Sunset => "sunset",
            SkyPreset::Night => "night",
            SkyPreset::Overcast => "overcast",
            SkyPreset::Space => "space",
            SkyPreset::Studio => "studio",
        }
    }

    /// Display label.
    pub fn label(self) -> &'static str {
        match self {
            SkyPreset::Day => "Day",
            SkyPreset::Sunset => "Sunset",
            SkyPreset::Night => "Night",
            SkyPreset::Overcast => "Overcast",
            SkyPreset::Space => "Space",
            SkyPreset::Studio => "Studio",
        }
    }

    /// One-line description (tooltips).
    pub fn description(self) -> &'static str {
        match self {
            SkyPreset::Day => "A clear midday sky: physical sky, the sun high, daylight exposure.",
            SkyPreset::Sunset => {
                "The sun on the horizon: orange light, a red and purple sky, long shadows."
            }
            SkyPreset::Night => {
                "Below the horizon the sun becomes a cool moonlight; stars and the moon in the sky."
            }
            SkyPreset::Overcast => "A grey, hazy sky and soft, weak sunlight.",
            SkyPreset::Space => "No atmosphere: a black sky with stars and a hard white sun.",
            SkyPreset::Studio => "A neutral grey sky and a white key light, for judging materials.",
        }
    }

    /// The preset called `name` (see [`Self::name`]).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }

    /// The physical look it uses (Studio uses a gradient).
    pub fn look(self) -> Option<SkyLook> {
        match self {
            SkyPreset::Day => Some(SkyLook::Day),
            SkyPreset::Sunset => Some(SkyLook::Sunset),
            SkyPreset::Night => Some(SkyLook::Night),
            SkyPreset::Overcast => Some(SkyLook::Overcast),
            SkyPreset::Space => Some(SkyLook::Space),
            SkyPreset::Studio => None,
        }
    }

    /// Sun elevation (degrees), sun intensity and scene exposure (stops).
    fn sun_and_exposure(self) -> (f32, f32, f32) {
        match self {
            SkyPreset::Studio => (45.0, 2.0, 0.0),
            SkyPreset::Overcast => (SkyLook::Overcast.sun_elevation(), 1.2, 1.0),
            SkyPreset::Sunset => (SkyLook::Sunset.sun_elevation(), 3.0, 2.0),
            SkyPreset::Night => (SkyLook::Night.sun_elevation(), 3.0, 2.0),
            SkyPreset::Day => (SkyLook::Day.sun_elevation(), 3.0, 0.0),
            SkyPreset::Space => (SkyLook::Space.sun_elevation(), 3.0, 0.0),
        }
    }

    /// Writes the preset's sky and exposure into `env` (the HDRI is
    /// cleared: the physical and studio skies replace it).
    pub fn apply_environment(self, env: &mut EnvironmentSettings) {
        let d = EnvironmentSettings::default();
        env.hdri = None;
        env.sky_intensity = d.sky_intensity;
        env.sky_tint = d.sky_tint;
        env.ibl_intensity = d.ibl_intensity;
        env.ibl_tint = d.ibl_tint;
        env.exposure_ev = self.sun_and_exposure().2;
        match self.look() {
            Some(look) => env.physical_sky = Some(look.sky()),
            None => {
                env.physical_sky = None;
                env.sky_gradient = Some(studio_gradient());
            }
        }
    }
}

/// The Studio preset's neutral grey sky.
pub fn studio_gradient() -> SkyGradient {
    SkyGradient {
        top: Vec3::splat(0.35),
        horizon: Vec3::splat(0.5),
        curve: 0.3,
        ground_horizon: Vec3::splat(0.3),
        ground_bottom: Vec3::splat(0.12),
        ground_curve: 0.1,
        energy: 1.0,
    }
}

/// The scene's sun: the first active directional light that casts shadows,
/// else the first active one (ascending entity order, as the renderer picks
/// its shadowed light).
pub fn find_sun(world: &World) -> Option<EntityId> {
    let mut best: Option<(bool, EntityId)> = None;
    for (uid, light) in world.ecs().query::<(&Uid, &DirectionalLight)>().iter() {
        let id = uid.0;
        if !world.is_active(id) {
            continue;
        }
        let candidate = (!light.cast_shadows, id);
        if best.is_none_or(|b| candidate < b) {
            best = Some(candidate);
        }
    }
    best.map(|(_, id)| id)
}

/// The world rotation of a light coming from `elevation` degrees above the
/// horizon (negative: below) and compass `azimuth` degrees (0 at +Z, 90 at
/// +X): the light's −Z points away from that direction.
pub fn sun_rotation(elevation: f32, azimuth: f32) -> Quat {
    let e = elevation.clamp(-89.9, 89.9).to_radians();
    Quat::from_rotation_y(azimuth.to_radians()) * Quat::from_rotation_x(-e)
}

/// The compass direction (degrees) a light with world rotation `rot` comes
/// from (see [`sun_rotation`]); `None` straight up or down.
fn azimuth_of(rot: Quat) -> Option<f32> {
    let source = -(rot * Vec3::NEG_Z);
    (source.x * source.x + source.z * source.z > 1e-8)
        .then(|| source.x.atan2(source.z).to_degrees().rem_euclid(360.0))
}

impl EditorCore {
    /// Applies a sky preset (see the module docs) as one undo step: the
    /// sky, exposure and the sun's elevation, intensity and colour; a sun
    /// is created when the scene has none. Returns the sun.
    pub fn apply_sky_preset(&mut self, preset: SkyPreset) -> EditorResult<EntityId> {
        let (elevation, intensity, _) = preset.sun_and_exposure();
        self.edit(&format!("Sky preset: {}", preset.label()), |w, s| {
            preset.apply_environment(&mut s.environment);
            let sun = match find_sun(w) {
                Some(id) => id,
                None => {
                    let id = w.spawn_named("Sun");
                    w.insert(id, Transform::default())
                        .map_err(|e| EditorError::Invalid(e.to_string()))?;
                    w.insert(id, DirectionalLight::default())
                        .map_err(|e| EditorError::Invalid(e.to_string()))?;
                    w.update_global_transforms();
                    id
                }
            };
            let global = w.global_transform(sun).to_transform().rotation;
            // Afternoon light from the south-west unless the sun already
            // has a direction.
            let azimuth = azimuth_of(global).unwrap_or(200.0);
            let parent = w
                .parent(sun)
                .map(|p| w.global_transform(p).to_transform().rotation)
                .unwrap_or(Quat::IDENTITY);
            let local = (parent.inverse() * sun_rotation(elevation, azimuth)).normalize();
            let mut t = w.get::<Transform>(sun).map(|t| *t).unwrap_or_default();
            t.rotation = local;
            w.insert(sun, t)
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            let mut light = w
                .get::<DirectionalLight>(sun)
                .map(|l| *l)
                .unwrap_or_default();
            light.intensity = intensity;
            light.color = Vec3::ONE;
            // The physical sky colours the light; the studio key is neutral.
            light.use_temperature = false;
            light.cast_shadows = true;
            w.insert(sun, light)
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            Ok(sun)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elevation(core: &EditorCore, sun: EntityId) -> f32 {
        let f = core.world.global_transform(sun).to_transform().rotation * Vec3::NEG_Z;
        (-f.y).asin().to_degrees()
    }

    #[test]
    fn presets_set_the_sky_the_sun_and_the_exposure_in_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.edit("hdri", |_, s| {
            s.environment.hdri = Some("sky.hdr".into());
            Ok(())
        })
        .unwrap();
        // No sun yet: one is created.
        let sun = core.apply_sky_preset(SkyPreset::Sunset).unwrap();
        assert!(core.world.has::<DirectionalLight>(sun));
        assert!((elevation(&core, sun) - 3.0).abs() < 0.1);
        let env = &core.settings.environment;
        assert_eq!(env.hdri, None);
        assert_eq!(env.physical_sky, Some(SkyLook::Sunset.sky()));
        assert_eq!(env.exposure_ev, 2.0);
        // The same sun is reused, keeping its compass direction.
        let turned = core
            .edit("turn", |w, _| {
                let mut t = *w.get::<Transform>(sun).unwrap();
                t.rotation = sun_rotation(40.0, 90.0);
                w.insert(sun, t).unwrap();
                Ok(())
            })
            .map(|_| sun);
        assert!(turned.is_ok());
        assert_eq!(core.apply_sky_preset(SkyPreset::Night).unwrap(), sun);
        assert!((elevation(&core, sun) + 25.0).abs() < 0.1);
        let rot = core.world.global_transform(sun).to_transform().rotation;
        assert!((azimuth_of(rot).unwrap() - 90.0).abs() < 0.1);
        // Studio: a grey gradient, no physical sky.
        core.apply_sky_preset(SkyPreset::Studio).unwrap();
        let env = &core.settings.environment;
        assert_eq!(env.physical_sky, None);
        assert_eq!(env.sky_gradient, Some(studio_gradient()));
        // One undo step per preset.
        core.undo().unwrap();
        assert_eq!(
            core.settings.environment.physical_sky,
            Some(SkyLook::Night.sky())
        );
        for p in SkyPreset::ALL {
            assert_eq!(SkyPreset::from_name(p.name()), Some(p));
            assert!(!p.description().is_empty());
        }
    }

    #[test]
    fn rotations_and_azimuths_round_trip() {
        for (e, a) in [(30.0, 0.0), (10.0, 90.0), (-20.0, 250.0)] {
            let r = sun_rotation(e, a);
            assert!((azimuth_of(r).unwrap() - a).abs() < 1e-3, "{e} {a}");
        }
        // Straight down has no compass direction.
        assert_eq!(
            azimuth_of(Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2)),
            None
        );
    }
}

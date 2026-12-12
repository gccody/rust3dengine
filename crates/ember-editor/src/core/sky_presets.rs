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
//!
//! The time of day ([`time_of_day_sun`], [`EditorCore::set_time_of_day`])
//! is the beginner's handle on the same sun: a clock time placed on a simple
//! sun path (rising in the east at 6:00, highest in the south at noon,
//! setting in the west at 18:00, below the horizon at night). The physical
//! sky follows the sun, so moving the clock changes the sky's colours too.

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
    pub fn sun_and_exposure(self) -> (f32, f32, f32) {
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
        // Auto exposure (on or off) adapts within two stops of the preset's own
        // exposure: a night never meters into day.
        let compensation = env.grading.exposure_compensation;
        env.auto_exposure = env.auto_exposure.around(
            env.exposure_ev
                + if compensation.is_finite() {
                    compensation
                } else {
                    0.0
                },
        );
        match self.look() {
            Some(look) => env.physical_sky = Some(look.sky()),
            None => {
                env.physical_sky = None;
                env.sky_gradient = Some(studio_gradient());
            }
        }
    }
}

/// The preset whose sky `env` shows, or `None` for any other sky (an HDRI,
/// an edited physical sky or gradient). Only the sky is compared, the
/// exposure and the sun may have been adjusted since; Day and Night share
/// one physical sky (night is the sun below the horizon), so the sun's
/// `sun_elevation` (degrees, when the scene has a sun) tells them apart.
pub fn matching_preset(env: &EnvironmentSettings, sun_elevation: Option<f32>) -> Option<SkyPreset> {
    if env.hdri.is_some() {
        return None;
    }
    let mut matches = SkyPreset::ALL.into_iter().filter(|p| match p.look() {
        Some(look) => env.physical_sky == Some(look.sky()),
        None => env.physical_sky.is_none() && env.sky_gradient == Some(studio_gradient()),
    });
    let first = matches.next()?;
    let below = sun_elevation.is_some_and(|e| e < 0.0);
    let night = |p: &SkyPreset| p.sun_and_exposure().0 < 0.0;
    if night(&first) == below {
        return Some(first);
    }
    Some(matches.find(|p| night(p) == below).unwrap_or(first))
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

/// How high the sun stands at noon on the time-of-day path (degrees).
pub const NOON_ELEVATION: f32 = 70.0;

/// The sun's elevation and compass azimuth (degrees, see [`sun_rotation`])
/// at clock time `hours` (0–24, wrapped) on the time-of-day path: it rises
/// due east (azimuth 90°) at 6:00, culminates due south (180°) at noon at
/// [`NOON_ELEVATION`] and sets due west (270°) at 18:00.
pub fn time_of_day_sun(hours: f32) -> (f32, f32) {
    let h = hours.rem_euclid(24.0);
    let elevation = NOON_ELEVATION * (std::f32::consts::PI * (h - 6.0) / 12.0).sin();
    let azimuth = (90.0 + 15.0 * (h - 6.0)).rem_euclid(360.0);
    (elevation, azimuth)
}

/// The clock time (0–24) whose sun on the time-of-day path is nearest to a
/// sun at `elevation` and `azimuth` (degrees): the time is read from the
/// height (morning or afternoon chosen by the compass direction), so a sun
/// placed by hand or by a preset shows a sensible time.
pub fn time_of_day_of(elevation: f32, azimuth: f32) -> f32 {
    let s = (elevation / NOON_ELEVATION).clamp(-1.0, 1.0);
    let theta = s.asin() * 12.0 / std::f32::consts::PI;
    // Rising (6:00 ± 6 h) or setting (18:00 ∓ 6 h).
    let rising = (6.0 + theta).rem_euclid(24.0);
    let setting = (18.0 - theta).rem_euclid(24.0);
    let off = |h: f32| {
        let d = (time_of_day_sun(h).1 - azimuth).rem_euclid(360.0);
        d.min(360.0 - d)
    };
    if off(rising) <= off(setting) {
        rising
    } else {
        setting
    }
}

/// The elevation and azimuth (degrees) a light with world rotation `rot`
/// comes from (see [`sun_rotation`]); the azimuth is 0 straight up or down.
pub fn sun_direction(rot: Quat) -> (f32, f32) {
    let source = -(rot * Vec3::NEG_Z);
    let elevation = source.y.clamp(-1.0, 1.0).asin().to_degrees();
    (elevation, azimuth_of(rot).unwrap_or(0.0))
}

/// "14:30" for 14.5 hours.
pub fn clock_text(hours: f32) -> String {
    let minutes = (hours.rem_euclid(24.0) * 60.0).round() as u32 % (24 * 60);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// The sun of `w` (see [`find_sun`]), or a new one named "Sun".
fn sun_or_new(w: &mut World) -> EditorResult<EntityId> {
    if let Some(id) = find_sun(w) {
        return Ok(id);
    }
    let id = w.spawn_named("Sun");
    w.insert(id, Transform::default())
        .map_err(|e| EditorError::Invalid(e.to_string()))?;
    w.insert(id, DirectionalLight::default())
        .map_err(|e| EditorError::Invalid(e.to_string()))?;
    w.update_global_transforms();
    Ok(id)
}

/// Turns `sun` so that it comes from `elevation` and `azimuth` (degrees) in
/// world space, whatever its parent's rotation.
fn aim_sun(w: &mut World, sun: EntityId, elevation: f32, azimuth: f32) -> EditorResult<()> {
    let parent = w
        .parent(sun)
        .map(|p| w.global_transform(p).to_transform().rotation)
        .unwrap_or(Quat::IDENTITY);
    let local = (parent.inverse() * sun_rotation(elevation, azimuth)).normalize();
    let mut t = w.get::<Transform>(sun).map(|t| *t).unwrap_or_default();
    t.rotation = local;
    w.insert(sun, t)
        .map_err(|e| EditorError::Invalid(e.to_string()))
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

/// What [`EditorCore::bake_lighting_note`] says: the baked lighting the scene has
/// (static irradiance volumes with a bake, lightmaps), which a new sky or sun leaves
/// lit by the old one. `None` without baked lighting.
#[must_use]
pub fn baked_lighting_note(baked_volumes: usize, lightmaps: bool) -> Option<String> {
    let what = match (baked_volumes, lightmaps) {
        (0, false) => return None,
        (0, true) => "The lightmaps were".to_string(),
        (1, false) => "The irradiance volume was".to_string(),
        (n, false) => format!("The {n} irradiance volumes were"),
        (1, true) => "The irradiance volume and the lightmaps were".to_string(),
        (n, true) => format!("The {n} irradiance volumes and the lightmaps were"),
    };
    Some(format!(
        "{what} baked under the previous lighting: bake again (Edit › Rendering) so the bounce light matches the new sky."
    ))
}

impl EditorCore {
    /// The note shown after the sky or sun changed while the scene has baked
    /// lighting ([`baked_lighting_note`]): static irradiance volumes with a bake and
    /// the scene's lightmaps keep the old light until baked again (dynamic volumes
    /// relight themselves).
    pub fn bake_lighting_note(&self) -> Option<String> {
        use ember_runtime::core::lighting::{GiUpdate, IrradianceVolume};
        let w = self.active_world();
        let volumes = super::lighting::active_volumes(w)
            .into_iter()
            .filter(|id| {
                w.get::<IrradianceVolume>(*id).is_some_and(|v| {
                    v.update == GiUpdate::Static && v.data.as_deref().is_some_and(|d| !d.is_empty())
                })
            })
            .count();
        let settings = match &self.play {
            Some(p) => &p.sim.state.settings,
            None => &self.settings,
        };
        baked_lighting_note(volumes, settings.environment.lightmaps.data.is_some())
    }

    /// Applies a sky preset (see the module docs) as one undo step: the
    /// sky, exposure and the sun's elevation, intensity and colour; a sun
    /// is created when the scene has none. Returns the sun.
    pub fn apply_sky_preset(&mut self, preset: SkyPreset) -> EditorResult<EntityId> {
        let (elevation, intensity, _) = preset.sun_and_exposure();
        self.edit(&format!("Sky preset: {}", preset.label()), |w, s| {
            preset.apply_environment(&mut s.environment);
            let sun = sun_or_new(w)?;
            let global = w.global_transform(sun).to_transform().rotation;
            // Afternoon light from the south-west unless the sun already
            // has a direction.
            let azimuth = azimuth_of(global).unwrap_or(200.0);
            aim_sun(w, sun, elevation, azimuth)?;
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

impl EditorCore {
    /// Places the scene's sun at clock time `hours` (0–24) on the
    /// time-of-day path ([`time_of_day_sun`]) as one undo step, creating a
    /// sun when the scene has none. Returns the sun.
    pub fn set_time_of_day(&mut self, hours: f32) -> EditorResult<EntityId> {
        if !hours.is_finite() || !(0.0..=24.0).contains(&hours) {
            return Err(EditorError::Invalid(format!(
                "the time of day must be between 0 and 24 hours, not {hours}"
            )));
        }
        let (elevation, azimuth) = time_of_day_sun(hours);
        self.edit(&format!("Time of day: {}", clock_text(hours)), |w, _| {
            let sun = sun_or_new(w)?;
            aim_sun(w, sun, elevation, azimuth)?;
            Ok(sun)
        })
    }

    /// The clock time of the scene's sun (see [`time_of_day_of`]), or
    /// `None` without a sun.
    pub fn time_of_day(&self) -> Option<f32> {
        let w = self.active_world();
        let sun = find_sun(w)?;
        let (e, a) = sun_direction(w.global_transform(sun).to_transform().rotation);
        Some(time_of_day_of(e, a))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_of_day_path_rises_east_peaks_south_and_sets_west() {
        let (e, a) = time_of_day_sun(6.0);
        assert!(e.abs() < 1e-3 && (a - 90.0).abs() < 1e-3);
        let (e, a) = time_of_day_sun(12.0);
        assert!((e - NOON_ELEVATION).abs() < 1e-3 && (a - 180.0).abs() < 1e-3);
        let (e, a) = time_of_day_sun(18.0);
        assert!(e.abs() < 1e-3 && (a - 270.0).abs() < 1e-3);
        assert!(time_of_day_sun(0.0).0 < -60.0, "midnight is dark");
        assert_eq!(time_of_day_sun(24.0), time_of_day_sun(0.0));
        // Every time on the path reads back as itself.
        for h in [0.5, 4.0, 6.0, 9.25, 13.0, 17.5, 20.0, 23.0] {
            let (e, a) = time_of_day_sun(h);
            assert!((time_of_day_of(e, a) - h).abs() < 0.01, "{h}");
        }
        // A sun off the path reads as the nearest time: the Day preset's
        // afternoon sun (55° from the south-west) is early afternoon.
        let h = time_of_day_of(55.0, 200.0);
        assert!((14.0..15.0).contains(&h), "{h}");
        assert_eq!(clock_text(14.5), "14:30");
        assert_eq!(clock_text(23.999), "00:00");
        assert_eq!(clock_text(24.0), "00:00");
    }

    #[test]
    fn setting_the_time_of_day_moves_the_sun_in_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        // A fresh project's scene may or may not have a sun: one is created
        // when it has none.
        let sun = core.set_time_of_day(18.0).unwrap();
        assert!(core.world.has::<DirectionalLight>(sun));
        assert!(
            elevation(&core, sun).abs() < 0.1,
            "sunset is on the horizon"
        );
        assert!((core.time_of_day().unwrap() - 18.0).abs() < 0.01);
        // A parented sun is aimed in world space.
        let pivot = core
            .edit("pivot", |w, _| {
                let p = w.spawn_named("Pivot");
                w.insert(
                    p,
                    Transform {
                        rotation: Quat::from_rotation_y(1.0),
                        ..Default::default()
                    },
                )
                .unwrap();
                w.set_parent(sun, Some(p)).unwrap();
                w.update_global_transforms();
                Ok(p)
            })
            .unwrap();
        assert!(core.world.contains(pivot));
        assert_eq!(core.set_time_of_day(12.0).unwrap(), sun);
        assert!((elevation(&core, sun) - NOON_ELEVATION).abs() < 0.1);
        assert!((core.time_of_day().unwrap() - 12.0).abs() < 0.01);
        core.undo().unwrap();
        assert!((core.time_of_day().unwrap() - 18.0).abs() < 0.05);
        for bad in [f32::NAN, -1.0, 25.0] {
            assert!(core.set_time_of_day(bad).is_err());
        }
    }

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
            let sun = core.apply_sky_preset(p).unwrap();
            let e = elevation(&core, sun);
            assert_eq!(
                matching_preset(&core.settings.environment, Some(e)),
                Some(p)
            );
        }
        // Baked lighting from the previous sky is pointed out.
        assert_eq!(core.bake_lighting_note(), None);
        let volume = core.world.spawn_named("GI");
        core.world
            .insert(
                volume,
                ember_runtime::core::lighting::IrradianceVolume {
                    data: Some("scenes/x.2.irradiance".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let note = core.bake_lighting_note().unwrap();
        assert!(note.starts_with("The irradiance volume was"), "{note}");
        assert!(
            baked_lighting_note(2, true)
                .unwrap()
                .starts_with("The 2 irradiance volumes and the lightmaps")
        );
        assert!(
            baked_lighting_note(0, true)
                .unwrap()
                .starts_with("The lightmaps were")
        );
        assert_eq!(baked_lighting_note(0, false), None);
        // Day and Night share a sky: the sun decides.
        core.apply_sky_preset(SkyPreset::Day).unwrap();
        let env = &core.settings.environment;
        assert_eq!(matching_preset(env, Some(-10.0)), Some(SkyPreset::Night));
        assert_eq!(matching_preset(env, Some(10.0)), Some(SkyPreset::Day));
        assert_eq!(matching_preset(env, None), Some(SkyPreset::Day));
        core.settings.environment.hdri = Some("sky.hdr".into());
        assert_eq!(
            matching_preset(&core.settings.environment, Some(10.0)),
            None
        );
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

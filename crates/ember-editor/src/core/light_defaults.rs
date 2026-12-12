//! Starting intensities for new lights, from the scene's exposure.
//!
//! New lights used fixed intensities (a point light of 10 Ember units, an area light of 40):
//! right for a sunlit scene at exposure 0 EV, blinding in a night or interior scene whose
//! exposure is several stops brighter, where artists then had to find the slider and drag
//! it down by orders of magnitude. A camera exposed for a scene renders an illuminance of
//! [`SUNLIT`] × 2^-EV like the noon sun at 0 EV, so a new light is sized to put a share of
//! that ([`LOCAL_SHARE`], a practical lamp that never floods a room) on what it is aimed
//! at, at its distance (illuminance = intensity / d²). The value is rounded to a readable
//! number in the unit the inspector shows (lumens for lamps and panels, Ember units for a
//! sun), so the default reads "1,000,000 lm" in a sunlit scene and about "1,000 lm" (a
//! household bulb, Unreal's and Unity's default lamps) at an interior exposure.
//! The data defaults of the components stay as they were: saved scenes rely on them.

use ember_runtime::core::lookdev;

/// Illuminance (Ember units) of the default sun, which a camera at exposure 0 EV renders
/// well exposed (camera EV100 15, a sunny day).
pub const SUNLIT: f32 = 3.0;

/// Share of the exposure's key illuminance (see [`key_illuminance`]) a new point, spot or
/// area light puts on what it lights: a practical lamp (a torch on a wall, a ceiling bulb)
/// that reads clearly at its distance without flooding the room. Half the key, which new
/// lights once used, made every lamp a second sun: a torch put up in a small interior
/// washed the walls next to it to white (light falls off with the square of the
/// distance, so a wall at a third of the distance gets nine times as much).
pub const LOCAL_SHARE: f32 = 0.2;

/// The kinds of lights the editor creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewLightKind {
    /// A sun (directional light).
    Directional,
    /// A point light (a bare bulb).
    Point,
    /// A spot light.
    Spot,
    /// A one-sided area light panel.
    Area,
}

impl NewLightKind {
    /// Every kind, in menu order.
    pub const ALL: [NewLightKind; 4] = [
        NewLightKind::Directional,
        NewLightKind::Point,
        NewLightKind::Spot,
        NewLightKind::Area,
    ];

    /// The kind named `name`: "directional", "point", "spot" or "area", or the component
    /// name ("point_light", ...).
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.strip_suffix("_light").unwrap_or(name);
        Self::ALL.into_iter().find(|k| k.name() == name)
    }

    /// Lowercase name (RPC).
    pub fn name(self) -> &'static str {
        match self {
            NewLightKind::Directional => "directional",
            NewLightKind::Point => "point",
            NewLightKind::Spot => "spot",
            NewLightKind::Area => "area",
        }
    }

    /// How far (m) from what it lights the editor puts a new light of this kind when it
    /// does not aim it (above the ground it was placed on): the Create menu's heights.
    pub fn default_distance(self) -> f32 {
        match self {
            NewLightKind::Directional => 0.0,
            NewLightKind::Point => 2.0,
            NewLightKind::Spot => 3.0,
            NewLightKind::Area => 2.5,
        }
    }

    /// The physical reading per Ember unit the inspector shows for this kind: lux for a
    /// sun, lumens for a bulb (4π sr) or a one-sided panel (π sr).
    pub fn display_per_unit(self) -> f32 {
        let per_candela = match self {
            NewLightKind::Directional => 1.0,
            NewLightKind::Point | NewLightKind::Spot => 4.0 * std::f32::consts::PI,
            NewLightKind::Area => std::f32::consts::PI,
        };
        lookdev::physical_from_intensity(1.0) * per_candela
    }
}

/// The illuminance (Ember units) a camera at scene exposure `exposure_ev` renders as the
/// default sun at 0 EV: [`SUNLIT`] × 2^-EV. Unusable exposures count as 0 EV.
pub fn key_illuminance(exposure_ev: f32) -> f32 {
    let ev = if exposure_ev.is_finite() {
        exposure_ev.clamp(-24.0, 24.0)
    } else {
        0.0
    };
    SUNLIT * (-ev).exp2()
}

/// The intensity (Ember units) of a new light of `kind` for a scene at exposure
/// `exposure_ev`, `distance` m from what it lights (ignored for a sun; unusable distances
/// use [`NewLightKind::default_distance`]). A sun gets the key illuminance itself; a lamp
/// [`LOCAL_SHARE`] of it at `distance`. Rounded to a readable value in the inspector's unit.
pub fn new_light_intensity(kind: NewLightKind, exposure_ev: f32, distance: f32) -> f32 {
    let key = key_illuminance(exposure_ev);
    if kind == NewLightKind::Directional {
        // Ember units: the default sun stays exactly 3 at 0 EV.
        return round_readable(key);
    }
    let d = if distance.is_finite() && distance > 0.0 {
        distance.clamp(0.25, 100.0)
    } else {
        kind.default_distance()
    };
    let intensity = key * LOCAL_SHARE * d * d;
    let per_unit = kind.display_per_unit();
    round_readable(intensity * per_unit) / per_unit
}

/// `v` rounded to the nearest of 1, 1.5, 2, 2.5, 3, 4, 5, 6 or 8 times a power of ten (in
/// ratio): the values a person would pick.
pub fn round_readable(v: f32) -> f32 {
    if !(v.is_finite() && v > 0.0) {
        return 0.0;
    }
    const STEPS: [f32; 10] = [1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0];
    let decade = 10f32.powf(v.log10().floor());
    let m = v / decade;
    let best = STEPS
        .into_iter()
        .min_by(|a, b| {
            (m / a)
                .ln()
                .abs()
                .partial_cmp(&(m / b).ln().abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(1.0);
    best * decade
}

impl super::EditorCore {
    /// The intensity (Ember units) a new light of `kind` gets in the edited scene (or the
    /// running game's), `distance` m from what it lights: see [`new_light_intensity`]. The
    /// scene exposure counts with its colour grading's exposure compensation.
    pub fn new_light_intensity(&self, kind: NewLightKind, distance: f32) -> f32 {
        new_light_intensity(kind, self.scene_exposure_ev(), distance)
    }

    /// The exposure (EV) of the edited scene (or the running game): its environment's
    /// exposure plus its colour grading's exposure compensation.
    pub fn scene_exposure_ev(&self) -> f32 {
        let settings = match &self.play {
            Some(p) => &p.sim.state.settings,
            None => &self.settings,
        };
        let env = &settings.environment;
        env.effective_exposure_ev() + env.grading.exposure_compensation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Illuminance (Ember units) a light of `intensity` puts on a surface `d` m away.
    fn lit(intensity: f32, d: f32) -> f32 {
        intensity / (d * d)
    }

    #[test]
    fn a_sunlit_scene_keeps_the_default_sun_and_gets_bright_lamps() {
        assert_eq!(
            new_light_intensity(NewLightKind::Directional, 0.0, 0.0),
            3.0
        );
        let point = new_light_intensity(NewLightKind::Point, 0.0, 2.0);
        // 1,000,000 lm: a readable number in the inspector's unit.
        let lumens = point * NewLightKind::Point.display_per_unit();
        assert!((lumens - 1.0e6).abs() < 1.0, "{lumens}");
        // About a fifth of the sun on the floor below.
        let e = lit(point, 2.0);
        assert!((e / SUNLIT - LOCAL_SHARE).abs() < 0.05, "{e}");
    }

    #[test]
    fn brighter_exposures_get_dimmer_lights_that_look_the_same() {
        for kind in NewLightKind::ALL {
            let day = new_light_intensity(kind, 0.0, kind.default_distance());
            let night = new_light_intensity(kind, 4.0, kind.default_distance());
            let ratio = day / night;
            // Four stops is 16x; rounding to readable values moves it a little.
            assert!((10.0..=24.0).contains(&ratio), "{kind:?}: {ratio}");
        }
        // An interior exposure (+10 EV, camera EV100 5) gives a household bulb, as
        // Unreal's and Unity's default lamps are.
        let bulb = new_light_intensity(NewLightKind::Point, 10.0, 2.0)
            * NewLightKind::Point.display_per_unit();
        assert!((600.0..=1500.0).contains(&bulb), "{bulb} lm");
        // An office ceiling panel at the same exposure.
        let panel = new_light_intensity(NewLightKind::Area, 10.0, 2.5)
            * NewLightKind::Area.display_per_unit();
        assert!((300.0..=3000.0).contains(&panel), "{panel} lm");
    }

    #[test]
    fn no_new_light_clips_what_it_lights() {
        for ev in [-4.0, 0.0, 2.0, 6.0, 12.0] {
            let key = key_illuminance(ev);
            for kind in [NewLightKind::Point, NewLightKind::Spot, NewLightKind::Area] {
                for d in [0.5, 1.0, 2.5, 6.0, 30.0] {
                    let e = lit(new_light_intensity(kind, ev, d), d);
                    assert!(
                        e <= key * 0.35 && e >= key * 0.12,
                        "{kind:?} at {ev} EV, {d} m: {e}"
                    );
                }
            }
        }
    }

    #[test]
    fn unusable_inputs_fall_back() {
        let normal = new_light_intensity(NewLightKind::Spot, 0.0, 3.0);
        assert_eq!(
            new_light_intensity(NewLightKind::Spot, f32::NAN, 3.0),
            normal
        );
        assert_eq!(
            new_light_intensity(NewLightKind::Spot, 0.0, f32::NAN),
            normal
        );
        assert_eq!(new_light_intensity(NewLightKind::Spot, 0.0, -1.0), normal);
        assert!(new_light_intensity(NewLightKind::Point, 1e9, 2.0).is_finite());
        assert_eq!(round_readable(f32::NAN), 0.0);
        assert_eq!(round_readable(-2.0), 0.0);
    }

    #[test]
    fn readable_values_are_round() {
        assert_eq!(round_readable(3.0), 3.0);
        assert!((round_readable(2_964_800.0) - 3.0e6).abs() < 1.0);
        assert!((round_readable(870.0) - 800.0).abs() < 1e-3);
        assert!((round_readable(0.0137) - 0.015).abs() < 1e-6);
        assert!((round_readable(9.6) - 10.0).abs() < 1e-5);
    }

    #[test]
    fn kinds_have_names() {
        for kind in NewLightKind::ALL {
            assert_eq!(NewLightKind::from_name(kind.name()), Some(kind));
        }
        assert_eq!(
            NewLightKind::from_name("point_light"),
            Some(NewLightKind::Point)
        );
        assert_eq!(NewLightKind::from_name("lamp"), None);
    }
}

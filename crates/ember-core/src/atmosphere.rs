//! A physically based sky: sunlight scattered by the air (Rayleigh: the blue
//! of the day, the red of the sunset) and by haze (Mie: the bright glow
//! around the sun), over a ground lit by the same sun, with stars and the
//! moon at night.
//!
//! A gradient sky is a picture: when the sun goes down, someone has to
//! repaint it, re-tint the ambient light and the sun, and the three never
//! quite agree. Unreal's Sky Atmosphere, Unity HDRP's Physically Based Sky
//! and Godot's `PhysicalSkyMaterial` instead compute the sky from the sun's
//! direction; so does Ember. Moving the sun changes the sky, the ambient and
//! reflection light derived from it (the sky lights the scene like an HDRI)
//! and, when [`PhysicalSky::drive_sun`] is on, the sun's own colour and
//! strength (the light that reaches the ground through the air), so a
//! sunset is one slider.
//!
//! The model is Nishita's single scattering through a spherical atmosphere
//! (Earth's radius, scale heights and scattering coefficients; an ozone
//! layer for the blue of twilight), integrated numerically. The sky is
//! symmetric around the vertical plane through the sun, so [`SkyTable`]
//! integrates it once per (elevation, angle from the sun) pair and
//! [`SkyTable::radiance`] interpolates; hosts render it into an
//! equirectangular environment image. Radiance is relative to the sun's
//! illuminance above the atmosphere (the sun light's intensity), so the
//! ratio between sky and sun light is physical.

use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

/// Planet radius (m).
const EARTH_RADIUS: f32 = 6_360_000.0;
/// Radius of the top of the atmosphere (m).
const ATMOSPHERE_RADIUS: f32 = 6_420_000.0;
/// Height of the viewer above the ground (m).
const VIEW_HEIGHT: f32 = 200.0;
/// Rayleigh scattering at sea level (1/m, red/green/blue).
const RAYLEIGH: Vec3 = Vec3::new(5.802e-6, 13.558e-6, 33.1e-6);
/// Rayleigh density scale height (m).
const RAYLEIGH_HEIGHT: f32 = 8_000.0;
/// Mie scattering at sea level (1/m).
const MIE: f32 = 3.996e-6;
/// Mie extinction over scattering (aerosols absorb a little).
const MIE_EXTINCTION: f32 = 1.11;
/// Mie density scale height (m).
const MIE_HEIGHT: f32 = 1_200.0;
/// Ozone absorption at the layer's peak (1/m).
const OZONE: Vec3 = Vec3::new(0.650e-6, 1.881e-6, 0.085e-6);
/// Ozone layer centre and half width (m): a tent profile.
const OZONE_CENTRE: f32 = 25_000.0;
const OZONE_HALF_WIDTH: f32 = 15_000.0;
/// Single scattering misses the light scattered more than once, which
/// brightens a clear sky by roughly this much (Hillaire 2020). Applied to the
/// air's (Rayleigh) light, which is scattered many times (the blue that fills
/// the horizon), not to the haze's forward glow or the sun.
const MULTIPLE_SCATTERING: f32 = 2.0;
/// Steps along a view ray and along the ray towards the sun.
const VIEW_STEPS: usize = 24;
const SUN_STEPS: usize = 8;
/// Table resolution: elevations (more near the horizon) and angles from the
/// sun's vertical plane (0..π).
const TABLE_ROWS: usize = 64;
const TABLE_COLS: usize = 32;
/// Colour of moonlight (and of the moonlit sky): a cool white, as night
/// looks to the eye.
const MOON_COLOR: Vec3 = Vec3::new(0.62, 0.72, 1.0);
/// The sun's elevation (sine) below which night begins to show: stars, the
/// moon and its light fade in from the moment the disk has set (−0.8°,
/// where the sun's direct light is gone) to [`NIGHT_FULL`] (−4°). Earlier
/// the moon came in only from −2° to −10°, while the light of the sky had
/// already gone: a dusk between a sunset and a night lit as brightly was
/// four stops darker than both (Sam's "pitch black below the horizon").
const NIGHT_START: f32 = -0.013_96;
/// Lowest elevation (degrees) of the moon that lights the night: it stands
/// opposite the sun, but never lower than this, so moonlight fading in at
/// dusk comes from high enough to light the scene (a moon rising out of the
/// horizon as the sun sets would light nothing until deep into the night).
/// The Night preset's moon (opposite a sun 25° down) is unchanged.
const MOON_MIN_ELEVATION_DEG: f32 = 25.0;
/// How far below the horizon (elevation sine) the haze over distant land
/// keeps the horizon's glow ([`SkyTable::radiance`]), and how much of it
/// shows right under the horizon.
const HORIZON_FILL_DEPTH: f32 = 0.25;
const HORIZON_FILL: f32 = 0.85;
/// Elevations (degrees) between which the sun's direct light fades: gone
/// once the disk has set, whole once it has risen clear of the horizon.
const SUN_SET_DEG: f32 = -0.8;
const SUN_RISEN_DEG: f32 = 0.5;
/// The sun's elevation (sine) at which night is whole (see [`NIGHT_START`]).
const NIGHT_FULL: f32 = -0.069_8;

/// The physically based sky of a scene (see the module docs). Lives in
/// [`crate::scene::EnvironmentSettings::physical_sky`]; an HDRI wins over it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhysicalSky {
    /// Density of the air (Rayleigh scattering, 1 = Earth): more is a deeper
    /// blue and redder sunsets.
    pub air: f32,
    /// Haze and dust (Mie scattering, 1 = a clear day; 5–10 hazy; 20+
    /// overcast-grey): a whiter sky and a bright halo around the sun.
    pub haze: f32,
    /// How strongly haze scatters forwards (0–0.99, Earth ≈ 0.8): the size
    /// of the halo around the sun.
    pub haze_anisotropy: f32,
    /// Linear RGB colour of the ground (its albedo, lit by the sun and the
    /// sky): what the lower half of the sky shows.
    pub ground_color: Vec3,
    /// Brightness multiplier of the sky (1 = physical).
    pub intensity: f32,
    /// Draw the sun's disk.
    pub sun_disk: bool,
    /// Drawn angular diameter of the sun, in degrees (the real sun is 0.53°).
    pub sun_size: f32,
    /// The sun light's colour and strength follow the air between it and
    /// the ground (white at noon, orange at sunset, off below the horizon,
    /// where the light becomes moonlight if [`Self::moon`] is on).
    pub drive_sun: bool,
    /// Brightness of the stars at night (0 = none).
    pub stars: f32,
    /// A full moon opposite the sun at night, lighting the scene through the
    /// sun light when [`Self::drive_sun`] is on.
    pub moon: bool,
    /// Moonlight strength relative to the sun light's intensity.
    pub moon_intensity: f32,
}

impl Default for PhysicalSky {
    fn default() -> Self {
        Self {
            air: 1.0,
            haze: 1.0,
            haze_anisotropy: 0.8,
            ground_color: Vec3::new(0.14, 0.135, 0.125),
            intensity: 1.0,
            sun_disk: true,
            sun_size: 1.0,
            drive_sun: true,
            stars: 1.0,
            moon: true,
            moon_intensity: 0.1,
        }
    }
}

impl PhysicalSky {
    /// The settings with every value finite and in range (invalid values
    /// fall back to the defaults).
    #[must_use]
    pub fn sanitized(self) -> Self {
        let d = Self::default();
        let num = |v: f32, fallback: f32, min: f32, max: f32| {
            if v.is_finite() {
                v.clamp(min, max)
            } else {
                fallback
            }
        };
        Self {
            air: num(self.air, d.air, 0.0, 20.0),
            haze: num(self.haze, d.haze, 0.0, 100.0),
            haze_anisotropy: num(self.haze_anisotropy, d.haze_anisotropy, 0.0, 0.99),
            ground_color: if self.ground_color.is_finite() {
                self.ground_color.clamp(Vec3::ZERO, Vec3::ONE)
            } else {
                d.ground_color
            },
            intensity: num(self.intensity, d.intensity, 0.0, 100.0),
            sun_disk: self.sun_disk,
            sun_size: num(self.sun_size, d.sun_size, 0.1, 20.0),
            drive_sun: self.drive_sun,
            stars: num(self.stars, d.stars, 0.0, 100.0),
            moon: self.moon,
            moon_intensity: num(self.moon_intensity, d.moon_intensity, 0.0, 1.0),
        }
    }

    /// Bits of every value, for change detection (a NaN never makes the
    /// settings unequal to themselves).
    #[must_use]
    pub fn bits(&self) -> [u32; 13] {
        let s = self.sanitized();
        [
            s.air.to_bits(),
            s.haze.to_bits(),
            s.haze_anisotropy.to_bits(),
            s.ground_color.x.to_bits(),
            s.ground_color.y.to_bits(),
            s.ground_color.z.to_bits(),
            s.intensity.to_bits(),
            u32::from(s.sun_disk),
            s.sun_size.to_bits(),
            u32::from(s.drive_sun),
            s.stars.to_bits(),
            u32::from(s.moon),
            s.moon_intensity.to_bits(),
        ]
    }

    /// How much of night shows for a sun at `sun` (unit direction towards
    /// the sun, Y up): 0 until the sun's disk has set, 1 from the end of
    /// civil twilight on. It rises fast at first (an ease-out), as the sky's
    /// own light falls fastest just after sunset: the moon makes up for it.
    #[must_use]
    pub fn night(sun: Vec3) -> f32 {
        let t = ((NIGHT_START - sun.y) / (NIGHT_START - NIGHT_FULL)).clamp(0.0, 1.0);
        1.0 - (1.0 - t) * (1.0 - t)
    }

    /// Where the moon is for a sun at `sun` (unit direction towards the
    /// sun, Y up): opposite it in azimuth, at the sun's depth below the
    /// horizon but never lower than [`MOON_MIN_ELEVATION_DEG`]. The moon's
    /// light, its disk and the moonlit sky all come from here.
    #[must_use]
    pub fn moon_direction(sun: Vec3) -> Vec3 {
        let sun = sun.normalize_or_zero();
        if sun == Vec3::ZERO || !sun.is_finite() {
            return Vec3::Y;
        }
        let horizontal = Vec3::new(-sun.x, 0.0, -sun.z);
        let elevation = (-sun.y)
            .clamp(-1.0, 1.0)
            .asin()
            .max(MOON_MIN_ELEVATION_DEG.to_radians());
        let Some(azimuth) = horizontal.try_normalize() else {
            // The sun straight below (or above): the moon at the zenith.
            return Vec3::Y;
        };
        azimuth * elevation.cos() + Vec3::Y * elevation.sin()
    }

    /// How much of the sun's disk shows above the horizon for a sun at
    /// `sun` (unit direction towards the sun, Y up): 1 once its lower limb
    /// clears the horizon, 0 once its upper limb sets (the real disk is
    /// about half a degree across; refraction lifts it by about as much).
    #[must_use]
    pub fn sun_visibility(sun: Vec3) -> f32 {
        let elevation = sun.y.clamp(-1.0, 1.0).asin().to_degrees();
        let t = ((elevation - SUN_SET_DEG) / (SUN_RISEN_DEG - SUN_SET_DEG)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// The light the scene's sun casts through this atmosphere: for a sun
    /// light shining *towards* `travel` (the direction the light travels)
    /// with `color` × `intensity`, the direction, colour and intensity to
    /// light the scene with. By day the colour is filtered by the air
    /// between the sun and the ground, relative to the sun at the zenith
    /// (noon keeps the authored colour). The direct light fades out as the
    /// disk sets ([`Self::sun_visibility`]), so nothing is lit by a sun
    /// below the horizon: through twilight only the sky lights the scene
    /// (its ambient light), and once night falls the moon opposite the sun
    /// takes over with [`Self::moon`], cool and dim. Unchanged without
    /// [`Self::drive_sun`].
    #[must_use]
    pub fn sun_light(&self, travel: Vec3, color: Vec3, intensity: f32) -> (Vec3, Vec3, f32) {
        let s = self.sanitized();
        let sun = -travel.normalize_or_zero();
        if !s.drive_sun || sun == Vec3::ZERO || !sun.is_finite() {
            return (travel, color, intensity);
        }
        let night = Self::night(sun);
        if sun.y < 0.0 && s.moon && night > 0.0 {
            // Moonlight: from the moon opposite the sun (high enough to
            // light the scene, see `moon_direction`), a cool white fading in
            // with the night.
            let moon_travel = -Self::moon_direction(sun);
            return (
                moon_travel,
                MOON_COLOR,
                intensity * s.moon_intensity * night,
            );
        }
        let visible = Self::sun_visibility(sun);
        if visible <= 0.0 {
            // Twilight or a moonless night: no direct light.
            return (travel, Vec3::ZERO, intensity);
        }
        let air = Air::new(&s);
        // Relative to a clear sky's noon sun: haze and thick air dim it.
        let zenith =
            Air::new(&Self::default()).transmittance_to_space(Vec3::Y * view_radius(), Vec3::Y);
        let t = air.transmittance_to_space(Vec3::Y * view_radius(), sun)
            / zenith.max(Vec3::splat(1e-6));
        (travel, (color * t * visible).max(Vec3::ZERO), intensity)
    }
}

/// The ready-made skies of the Sky presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkyLook {
    /// A clear midday sky.
    Day,
    /// The sun low on the horizon: orange light, a red and purple sky.
    Sunset,
    /// A starry night lit by the moon.
    Night,
    /// A grey, hazy sky with soft light.
    Overcast,
    /// No air: a black sky with stars and a hard sun.
    Space,
}

impl SkyLook {
    /// Every look, in menu order.
    pub const ALL: [SkyLook; 5] = [
        SkyLook::Day,
        SkyLook::Sunset,
        SkyLook::Night,
        SkyLook::Overcast,
        SkyLook::Space,
    ];

    /// The look's sky.
    #[must_use]
    pub fn sky(self) -> PhysicalSky {
        let d = PhysicalSky::default();
        match self {
            SkyLook::Day => d,
            SkyLook::Sunset => PhysicalSky { haze: 2.0, ..d },
            SkyLook::Night => d,
            SkyLook::Overcast => PhysicalSky {
                // Thin air: under cloud the light is grey, not yellowed by a
                // long path through the air.
                air: 0.35,
                haze: 30.0,
                haze_anisotropy: 0.3,
                sun_disk: false,
                intensity: 1.4,
                ..d
            },
            SkyLook::Space => PhysicalSky {
                air: 0.0,
                haze: 0.0,
                stars: 3.0,
                moon: false,
                ground_color: Vec3::ZERO,
                ..d
            },
        }
    }

    /// The sun's elevation for the look, in degrees.
    #[must_use]
    pub fn sun_elevation(self) -> f32 {
        match self {
            SkyLook::Day => 55.0,
            SkyLook::Sunset => 3.0,
            SkyLook::Night => -25.0,
            SkyLook::Overcast => 50.0,
            SkyLook::Space => 30.0,
        }
    }

    /// Lowercase name (presets over RPC).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            SkyLook::Day => "day",
            SkyLook::Sunset => "sunset",
            SkyLook::Night => "night",
            SkyLook::Overcast => "overcast",
            SkyLook::Space => "space",
        }
    }

    /// The look called `name` (see [`Self::name`]).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.name() == name)
    }
}

/// The viewer's distance from the planet's centre.
fn view_radius() -> f32 {
    EARTH_RADIUS + VIEW_HEIGHT
}

/// Distance along a ray from `origin` (relative to the planet's centre) in
/// unit direction `dir` to the sphere of `radius`, if it is ahead.
fn ray_sphere(origin: Vec3, dir: Vec3, radius: f32) -> Option<(f32, f32)> {
    let b = origin.dot(dir);
    let c = origin.length_squared() - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let s = disc.sqrt();
    let (near, far) = (-b - s, -b + s);
    (far > 0.0).then_some((near.max(0.0), far))
}

/// `n` segments of a ray `length` long as (midpoint, length), short near
/// the start and long far away (quadratic spacing): rays start at the
/// ground, where the air and the haze are densest, and a nearly horizontal
/// ray runs hundreds of kilometres.
fn segments(length: f32, n: usize) -> impl Iterator<Item = (f32, f32)> {
    let at = move |k: usize| {
        let f = k as f32 / n as f32;
        length * f * f
    };
    (0..n).map(move |k| {
        let (a, b) = (at(k), at(k + 1));
        ((a + b) * 0.5, b - a)
    })
}

/// The scattering properties of an atmosphere.
struct Air {
    rayleigh: Vec3,
    mie: f32,
    mie_ext: f32,
    ozone: Vec3,
    g: f32,
}

impl Air {
    fn new(s: &PhysicalSky) -> Self {
        Self {
            rayleigh: RAYLEIGH * s.air,
            mie: MIE * s.haze,
            mie_ext: MIE * s.haze * MIE_EXTINCTION,
            // Ozone comes with the air.
            ozone: OZONE * s.air,
            g: s.haze_anisotropy,
        }
    }

    /// Densities (Rayleigh, Mie, ozone) at height `h` above the ground.
    fn density(h: f32) -> (f32, f32, f32) {
        let h = h.max(0.0);
        let ozone = (1.0 - (h - OZONE_CENTRE).abs() / OZONE_HALF_WIDTH).max(0.0);
        ((-h / RAYLEIGH_HEIGHT).exp(), (-h / MIE_HEIGHT).exp(), ozone)
    }

    /// Extinction for an optical depth (Rayleigh, Mie, ozone densities
    /// integrated over distance).
    fn extinction(&self, depth: Vec3) -> Vec3 {
        self.rayleigh * depth.x + Vec3::splat(self.mie_ext * depth.y) + self.ozone * depth.z
    }

    /// Optical depth from `p` towards `dir` out of the atmosphere, or `None`
    /// when the planet is in the way.
    fn depth_to_space(&self, p: Vec3, dir: Vec3) -> Option<Vec3> {
        if let Some((near, _)) = ray_sphere(p, dir, EARTH_RADIUS)
            && near > 0.0
        {
            return None;
        }
        let (_, far) = ray_sphere(p, dir, ATMOSPHERE_RADIUS)?;
        let mut depth = Vec3::ZERO;
        for (t, step) in segments(far, SUN_STEPS) {
            let q = p + dir * t;
            let (r, m, o) = Self::density(q.length() - EARTH_RADIUS);
            depth += Vec3::new(r, m, o) * step;
        }
        Some(depth)
    }

    /// Transmittance from `p` to space along `dir` (0 through the planet).
    fn transmittance_to_space(&self, p: Vec3, dir: Vec3) -> Vec3 {
        match self.depth_to_space(p, dir) {
            Some(d) => (-self.extinction(d)).exp(),
            None => Vec3::ZERO,
        }
    }

    /// Light scattered towards the viewer along `dir` (unit) from a sun in
    /// direction `sun` of illuminance 1, and the transmittance of the path
    /// and the ground point it hits, if any.
    fn scatter(&self, dir: Vec3, sun: Vec3) -> (Vec3, Vec3, Option<Vec3>) {
        let origin = Vec3::Y * view_radius();
        let Some((_, top)) = ray_sphere(origin, dir, ATMOSPHERE_RADIUS) else {
            return (Vec3::ZERO, Vec3::ONE, None);
        };
        let ground = ray_sphere(origin, dir, EARTH_RADIUS)
            .filter(|(near, _)| *near > 0.0)
            .map(|(near, _)| near);
        let length = ground.unwrap_or(top);
        let mu = dir.dot(sun);
        let phase_r = 3.0 / (16.0 * std::f32::consts::PI) * (1.0 + mu * mu);
        let g = self.g;
        let phase_m = 3.0 / (8.0 * std::f32::consts::PI) * ((1.0 - g * g) * (1.0 + mu * mu))
            / ((2.0 + g * g) * (1.0 + g * g - 2.0 * g * mu).max(1e-6).powf(1.5));
        let mut depth = Vec3::ZERO;
        let (mut sum_r, mut sum_m) = (Vec3::ZERO, Vec3::ZERO);
        for (t, step) in segments(length, VIEW_STEPS) {
            let p = origin + dir * t;
            let (r, m, o) = Self::density(p.length() - EARTH_RADIUS);
            let here = Vec3::new(r, m, o) * step;
            depth += here * 0.5;
            if let Some(to_sun) = self.depth_to_space(p, sun) {
                let t = (-self.extinction(depth + to_sun)).exp();
                sum_r += t * here.x;
                sum_m += t * here.y;
            }
            depth += here * 0.5;
        }
        let inscatter =
            sum_r * self.rayleigh * phase_r * MULTIPLE_SCATTERING + sum_m * self.mie * phase_m;
        let transmittance = (-self.extinction(depth)).exp();
        (inscatter, transmittance, ground.map(|t| origin + dir * t))
    }
}

/// A physical sky integrated for one sun direction (see the module docs):
/// radiance for any view direction, relative to the sun's illuminance.
#[derive(Clone, Debug)]
pub struct SkyTable {
    sky: PhysicalSky,
    sun: Vec3,
    /// Unit vectors spanning the sun's vertical plane (horizontal towards
    /// the sun, and across).
    along: Vec3,
    across: Vec3,
    /// Radiance, `TABLE_ROWS` × `TABLE_COLS`.
    cells: Vec<Vec3>,
    /// Transmittance from the viewer towards the sun (sun disk colour).
    sun_transmittance: Vec3,
}

/// Table row of an elevation sine `y` (−1..1): rows crowd the horizon.
fn row_of(y: f32) -> f32 {
    let u = y.clamp(-1.0, 1.0);
    let s = u.signum() * u.abs().sqrt();
    (s * 0.5 + 0.5) * (TABLE_ROWS - 1) as f32
}

/// The elevation sine of table row `row`.
fn y_of_row(row: usize) -> f32 {
    let s = row as f32 / (TABLE_ROWS - 1) as f32 * 2.0 - 1.0;
    s.signum() * s * s
}

impl SkyTable {
    /// Integrates the sky of `sky` for a sun in unit direction `sun` (towards
    /// the sun, Y up).
    #[must_use]
    pub fn new(sky: &PhysicalSky, sun: Vec3) -> Self {
        let sky = sky.sanitized();
        let sun = {
            let s = sun.normalize_or_zero();
            if s == Vec3::ZERO || !s.is_finite() {
                Vec3::Y
            } else {
                s
            }
        };
        let horizontal = Vec3::new(sun.x, 0.0, sun.z);
        let along = if horizontal.length_squared() > 1e-8 {
            horizontal.normalize()
        } else {
            Vec3::X
        };
        let across = Vec3::Y.cross(along).normalize_or_zero();
        let air = Air::new(&sky);
        let mut cells = Self::scattered(&sky, &air, sun, along, across);
        // At night the moon lights the air too, as the sun does by day but
        // dimmer and cooler: a moonlit sky, and the ambient light that keeps
        // shadows from going pure black. The moon is opposite the sun in
        // azimuth, so its table is laid out along the mirrored vertical plane
        // (`along` flips, the table is symmetric in `across`).
        let night = PhysicalSky::night(sun);
        if sky.moon && night > 0.0 {
            let moon_dir = PhysicalSky::moon_direction(sun);
            let moon = Self::scattered(&sky, &air, moon_dir, -along, across);
            let k = MOON_COLOR * (sky.moon_intensity * night);
            for row in 0..TABLE_ROWS {
                for col in 0..TABLE_COLS {
                    cells[row * TABLE_COLS + col] +=
                        moon[row * TABLE_COLS + (TABLE_COLS - 1 - col)] * k;
                }
            }
        }
        let sun_transmittance = air.transmittance_to_space(Vec3::Y * view_radius(), sun);
        Self {
            sky,
            sun,
            along,
            across,
            cells,
            sun_transmittance,
        }
    }

    /// The radiance table (scattered light and the lit ground) of `sky`
    /// for a light of illuminance 1 in unit direction `sun`, with `along`
    /// and `across` spanning its vertical plane.
    fn scattered(sky: &PhysicalSky, air: &Air, sun: Vec3, along: Vec3, across: Vec3) -> Vec<Vec3> {
        // First the upper hemisphere: its light reaches the ground.
        let mut cells = vec![Vec3::ZERO; TABLE_ROWS * TABLE_COLS];
        let dir_of = |row: usize, col: usize| {
            let y = y_of_row(row);
            let phi = col as f32 / (TABLE_COLS - 1) as f32 * std::f32::consts::PI;
            let h = (1.0 - y * y).max(0.0).sqrt();
            (along * phi.cos() + across * phi.sin()) * h + Vec3::Y * y
        };
        let mut grounds = Vec::new();
        for row in 0..TABLE_ROWS {
            for col in 0..TABLE_COLS {
                let dir = dir_of(row, col).normalize_or_zero();
                let (inscatter, t, ground) = air.scatter(dir, sun);
                cells[row * TABLE_COLS + col] = inscatter;
                if let Some(p) = ground {
                    grounds.push((row * TABLE_COLS + col, t, p));
                }
            }
        }
        // Irradiance of the ground from the sky (cosine-weighted average of
        // the upper half; the table's rows are not evenly spaced, so weight
        // each by its band of elevation).
        let mut sky_irradiance = Vec3::ZERO;
        let mut weight = 0.0;
        for row in 0..TABLE_ROWS {
            let y = y_of_row(row);
            if y <= 0.0 {
                continue;
            }
            let band = (y_of_row((row + 1).min(TABLE_ROWS - 1)) - y_of_row(row.saturating_sub(1)))
                .abs()
                * 0.5;
            for col in 0..TABLE_COLS {
                sky_irradiance += cells[row * TABLE_COLS + col] * y * band;
                weight += y * band;
            }
        }
        // Average radiance × π, on a cosine-weighted hemisphere.
        let sky_irradiance = if weight > 0.0 {
            sky_irradiance / weight * std::f32::consts::PI
        } else {
            Vec3::ZERO
        };
        // The ground: lit by the sun through the air and by the sky,
        // diffusely reflected, seen through the air between it and the eye.
        for (i, t, p) in grounds {
            let up = p.normalize_or_zero();
            let sun_light = air.transmittance_to_space(p, sun) * sun.dot(up).max(0.0);
            let lit = sky.ground_color / std::f32::consts::PI * (sun_light + sky_irradiance);
            cells[i] += t * lit;
        }
        cells
    }

    /// The sky's radiance in unit direction `dir` (Y up) for a sun of
    /// illuminance 1: scattered light, the ground below the horizon, the
    /// sun's disk, and at night stars and the moon.
    #[must_use]
    pub fn radiance(&self, dir: Vec3) -> Vec3 {
        let dir = dir.normalize_or_zero();
        if dir == Vec3::ZERO || !dir.is_finite() {
            return Vec3::ZERO;
        }
        let row = row_of(dir.y);
        let phi = Vec2::new(dir.dot(self.along), dir.dot(self.across).abs());
        let col = if phi.length_squared() > 1e-12 {
            phi.y.atan2(phi.x) / std::f32::consts::PI * (TABLE_COLS - 1) as f32
        } else {
            0.0
        };
        let (r0, c0) = (row.floor() as usize, col.floor() as usize);
        let (r1, c1) = ((r0 + 1).min(TABLE_ROWS - 1), (c0 + 1).min(TABLE_COLS - 1));
        let (fr, fc) = (row - r0 as f32, col - c0 as f32);
        let at = |r: usize, c: usize| {
            self.cells[r.min(TABLE_ROWS - 1) * TABLE_COLS + c.min(TABLE_COLS - 1)]
        };
        let mut l = at(r0, c0)
            .lerp(at(r0, c1), fc)
            .lerp(at(r1, c0).lerp(at(r1, c1), fc), fr);
        if dir.y < 0.0 {
            // Aerial perspective of the land below the horizon: a scene's
            // ground is far wider than the few hundred metres the table's
            // viewer looks down on, and the haze over kilometres of it glows
            // with the horizon's light. Without it the lower half of a low
            // sun's sky (a sunset seen from a platform) was a black void.
            let horizon_row = row_of(0.0);
            let (h0, h1) = (
                horizon_row.floor() as usize,
                (horizon_row.floor() as usize + 1).min(TABLE_ROWS - 1),
            );
            let fh = horizon_row - h0 as f32;
            let horizon = at(h0, c0)
                .lerp(at(h0, c1), fc)
                .lerp(at(h1, c0).lerp(at(h1, c1), fc), fh);
            let fill = (dir.y / HORIZON_FILL_DEPTH).exp() * HORIZON_FILL;
            l = l.max(l.lerp(horizon, fill));
        }
        let s = &self.sky;
        let above = dir.y > -0.01;
        // The sun's disk (illuminance 1 spread over its drawn disk), with
        // darker limbs.
        let cos = dir.dot(self.sun);
        let radius = (s.sun_size * 0.5).to_radians();
        if s.sun_disk && above && cos > radius.cos() {
            let solid = std::f32::consts::TAU * (1.0 - radius.cos());
            let x = (cos.clamp(-1.0, 1.0).acos() / radius).min(1.0);
            let limb = 1.0 - 0.6 * (1.0 - (1.0 - x * x).max(0.0).sqrt());
            l += self.sun_transmittance * (limb / solid.max(1e-9));
        }
        let night = PhysicalSky::night(self.sun);
        if night > 0.0 && above {
            // Air glow: the faint blue of a moonless sky, so night is never
            // pure black.
            l += Vec3::new(0.25, 0.35, 0.7) * 2.0e-4 * night;
            if s.stars > 0.0 {
                l += star(dir) * s.stars * night;
            }
            if s.moon {
                let moon = PhysicalSky::moon_direction(self.sun);
                let r = 0.9f32.to_radians();
                if dir.dot(moon) > r.cos() {
                    l += Vec3::new(0.85, 0.88, 0.95) * 0.05 * night;
                } else {
                    // A soft halo around it.
                    let a = dir.dot(moon).clamp(-1.0, 1.0).acos();
                    l += Vec3::new(0.5, 0.6, 0.9) * 1.5e-4 * (-a * 6.0).exp() * night;
                }
            }
        }
        (l * s.intensity).max(Vec3::ZERO)
    }

    /// The sun direction the table was made for.
    #[must_use]
    pub fn sun(&self) -> Vec3 {
        self.sun
    }
}

/// A star field: a few bright points per direction cell, the same every
/// time (a hash of the cell), coloured from blue-white to orange.
fn star(dir: Vec3) -> Vec3 {
    const CELLS: f32 = 180.0;
    let q = (dir * CELLS).floor();
    let h = hash(q);
    if h > 0.012 {
        return Vec3::ZERO;
    }
    // Brightness falls off steeply: few bright stars, many faint ones.
    let b = h / 0.012;
    let brightness = 6.0e-3 * (1.0 - b).powi(6) + 2.0e-4;
    let tint = hash(q + Vec3::splat(17.0));
    let color = Vec3::new(0.8, 0.85, 1.0).lerp(Vec3::new(1.0, 0.85, 0.65), tint);
    color * brightness
}

/// A hash of a lattice point to 0..1.
fn hash(p: Vec3) -> f32 {
    let mut x = (p.x as i32 as u32).wrapping_mul(0x8da6_b343)
        ^ (p.y as i32 as u32).wrapping_mul(0xd816_3841)
        ^ (p.z as i32 as u32).wrapping_mul(0xcb1a_b31f);
    x ^= x >> 13;
    x = x.wrapping_mul(0x5bd1_e995);
    x ^= x >> 15;
    (x & 0x00ff_ffff) as f32 / 16_777_216.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sun_at(elevation_deg: f32) -> Vec3 {
        let e = elevation_deg.to_radians();
        Vec3::new(e.cos(), e.sin(), 0.0)
    }

    #[test]
    fn a_day_sky_is_blue_and_brightest_near_the_sun() {
        let t = SkyTable::new(&PhysicalSky::default(), sun_at(50.0));
        let zenith = t.radiance(Vec3::Y);
        assert!(zenith.z > zenith.y && zenith.y > zenith.x, "blue: {zenith}");
        // Sky light relative to a sun of illuminance 1: physically about
        // 0.01–0.1 per steradian.
        assert!(zenith.z > 0.005 && zenith.z < 0.2, "{zenith}");
        // Near the sun (but off the disk) is brighter than the opposite sky.
        let near = t.radiance(sun_at(44.0));
        let away = t.radiance(Vec3::new(-0.64, 0.77, 0.0));
        assert!(near.length() > away.length() * 1.5, "{near} {away}");
        // The sun disk is far brighter than the sky.
        assert!(t.radiance(sun_at(50.0)).x > zenith.x * 100.0);
        // The ground below reflects its colour, lit.
        let ground = t.radiance(Vec3::NEG_Y);
        assert!(ground.x > 0.0 && ground.x > ground.z, "{ground}");
    }

    #[test]
    fn a_sunset_is_red_at_the_horizon_and_the_sun_light_turns_orange() {
        let sky = PhysicalSky::default();
        let t = SkyTable::new(&sky, sun_at(2.0));
        let towards = t.radiance(sun_at(8.0));
        assert!(towards.x > towards.z, "red towards the sun: {towards}");
        // The light that reaches the ground is orange and weaker than at noon.
        let travel = -sun_at(2.0);
        let (_, low, _) = sky.sun_light(travel, Vec3::ONE, 3.0);
        let (_, noon, _) = sky.sun_light(Vec3::NEG_Y, Vec3::ONE, 3.0);
        assert!(low.x > low.y && low.y > low.z, "{low}");
        assert!(
            noon.abs_diff_eq(Vec3::ONE, 1e-3),
            "noon keeps the colour: {noon}"
        );
        // Not driven: unchanged.
        let fixed = PhysicalSky {
            drive_sun: false,
            ..sky
        };
        assert_eq!(
            fixed.sun_light(travel, Vec3::ONE, 3.0),
            (travel, Vec3::ONE, 3.0)
        );
    }

    /// Light on level ground (luminance) for a sun `elevation_deg` up, of
    /// illuminance 1: the sky's (integrated over the upper hemisphere) and
    /// the direct sun's or moon's.
    fn ground_light(sky: &PhysicalSky, elevation_deg: f32) -> f32 {
        let sun = sun_at(elevation_deg);
        let table = SkyTable::new(sky, sun);
        let luminance = |c: Vec3| 0.2126 * c.x + 0.7152 * c.y + 0.0722 * c.z;
        let (rows, cols) = (48, 96);
        let (dt, dp) = (
            std::f32::consts::FRAC_PI_2 / rows as f32,
            std::f32::consts::TAU / cols as f32,
        );
        let mut skylight = 0.0;
        for i in 0..rows {
            let theta = (i as f32 + 0.5) * dt;
            for j in 0..cols {
                let phi = (j as f32 + 0.5) * dp;
                let d = Vec3::new(
                    theta.sin() * phi.cos(),
                    theta.cos(),
                    theta.sin() * phi.sin(),
                );
                skylight += luminance(table.radiance(d)) * theta.cos() * theta.sin() * dt * dp;
            }
        }
        let (travel, color, intensity) = sky.sun_light(-sun, Vec3::ONE, 1.0);
        let direct = luminance(color) * intensity * (-travel.normalize_or_zero()).y.max(0.0);
        skylight + direct
    }

    /// From the Sunset preset's sun down to the Night preset's, the ground
    /// never gets much darker than the darker of the two: the moon fades in
    /// as the sky's light goes, so dusk is no black gap between two equally
    /// lit moods. Right as the sun sets the light dips (by less than two
    /// stops); through twilight it stays within a stop of night's.
    #[test]
    fn dusk_has_no_black_gap_between_sunset_and_night() {
        let sky = SkyLook::Sunset.sky();
        let sunset = ground_light(&sky, SkyLook::Sunset.sun_elevation());
        let night = ground_light(&sky, SkyLook::Night.sun_elevation());
        let floor = sunset.min(night);
        for i in 0..=56 {
            let deg = 3.0 - i as f32 * 0.5;
            let e = ground_light(&sky, deg);
            let least = if deg <= -1.5 { 0.5 } else { 0.27 };
            assert!(
                e > floor * least,
                "{e:.5} at {deg}° against {floor:.5} (sunset {sunset:.5}, night {night:.5})"
            );
        }
    }

    #[test]
    fn the_moon_stands_high_enough_to_light_the_dusk() {
        // Deep night: opposite the sun.
        let deep = sun_at(-50.0);
        assert!(PhysicalSky::moon_direction(deep).abs_diff_eq(-deep, 1e-5));
        // Just after sunset: opposite in azimuth, but up in the sky.
        let dusk = PhysicalSky::moon_direction(sun_at(-2.0));
        let up = MOON_MIN_ELEVATION_DEG.to_radians();
        assert!(
            dusk.abs_diff_eq(Vec3::new(-up.cos(), up.sin(), 0.0), 1e-5),
            "{dusk}"
        );
        assert!((dusk.length() - 1.0).abs() < 1e-5);
        assert_eq!(PhysicalSky::moon_direction(Vec3::NEG_Y), Vec3::Y);
        assert_eq!(PhysicalSky::moon_direction(Vec3::NAN), Vec3::Y);
    }

    #[test]
    fn night_has_stars_a_moon_and_moonlight() {
        let sky = PhysicalSky::default();
        let sun = sun_at(-30.0);
        assert_eq!(PhysicalSky::night(sun_at(20.0)), 0.0);
        assert_eq!(PhysicalSky::night(sun), 1.0);
        let t = SkyTable::new(&sky, sun);
        // Moonlit: a cool blue, an order of magnitude darker than by day
        // (the moon is `moon_intensity` of the sun).
        let zenith = t.radiance(Vec3::Y);
        let day = SkyTable::new(&sky, sun_at(25.0)).radiance(Vec3::Y);
        assert!(zenith.z > zenith.x * 2.0, "blue: {zenith}");
        assert!(
            zenith.length() < day.length() * 0.2 && zenith.length() > day.length() * 0.02,
            "{zenith} against {day} by day"
        );
        // Without the moon only the air glow is left: dark, but not black.
        let moonless = SkyTable::new(&PhysicalSky { moon: false, ..sky }, sun).radiance(Vec3::Y);
        assert!(
            moonless.length() < 1e-3 && moonless.length() > 0.0,
            "{moonless}"
        );
        // Some directions hold stars far brighter than the sky.
        let mut stars = 0;
        for i in 0..2000 {
            let a = i as f32 * 0.0031;
            let d = Vec3::new(a.cos() * 0.5, 0.7, a.sin() * 0.5).normalize();
            if t.radiance(d).length() > zenith.length() * 2.0 {
                stars += 1;
            }
        }
        assert!(stars > 0, "no stars");
        // The moon is opposite the sun, and lights the scene from there.
        let moon = PhysicalSky::moon_direction(sun);
        assert!(
            moon.abs_diff_eq(-sun, 1e-5),
            "a sun 30° down puts it 30° up"
        );
        assert!(t.radiance(moon).length() > 0.01);
        let (dir, color, strength) = sky.sun_light(-sun, Vec3::ONE, 3.0);
        assert!(dir.abs_diff_eq(-moon, 1e-5), "lit from the moon: {dir}");
        assert!(color.z > color.x, "cool: {color}");
        assert!((strength - 3.0 * sky.moon_intensity).abs() < 1e-4);
        // Without a moon the night light is off.
        let dark = PhysicalSky { moon: false, ..sky };
        assert_eq!(dark.sun_light(-sun, Vec3::ONE, 3.0).1, Vec3::ZERO);
    }

    #[test]
    fn the_direct_sun_fades_out_as_it_sets_and_twilight_has_none() {
        let sky = PhysicalSky::default();
        let light = |deg: f32| {
            let (dir, color, strength) = sky.sun_light(-sun_at(deg), Vec3::ONE, 3.0);
            (dir, color.max_element() * strength)
        };
        // Above the horizon the sun lights the scene; the disk setting fades
        // it continuously, with no jump at any elevation.
        assert!(light(1.0).1 > 0.0);
        assert!(light(0.0).1 < light(1.0).1);
        let mut last = light(1.0).1;
        // (Down to where its disk has set, and night begins.)
        for i in 1..=17 {
            let deg = 1.0 - i as f32 * 0.1;
            let now = light(deg).1;
            assert!(now <= last + 1e-6, "monotonic while setting at {deg}°");
            last = now;
        }
        assert!(light(-0.8).1 < light(1.0).1 * 0.01, "set: next to no light");
        // Below the horizon nothing comes from the sun's side: the moon,
        // high on the other side, takes over as night deepens.
        let mut last = 0.0;
        for deg in [-1.0, -1.5, -2.0, -3.0, -5.0] {
            let (dir, strength) = light(deg);
            assert!(dir.x > 0.0 && dir.y < 0.0, "{deg}°: from the moon: {dir}");
            assert!(strength >= last, "{deg}°: moonlight grows");
            last = strength;
        }
        // Night fades the moon in from the opposite side, from above.
        let (dir, moon) = light(-12.0);
        assert!(moon > 0.0 && moon < light(-30.0).1 + 1e-6);
        assert!(dir.y < 0.0, "moonlight comes down from above: {dir}");
        assert!(PhysicalSky::sun_visibility(sun_at(10.0)) == 1.0);
        assert!(PhysicalSky::sun_visibility(sun_at(-5.0)) == 0.0);
    }

    #[test]
    fn below_a_sunset_horizon_the_land_glows_instead_of_going_black() {
        let sky = SkyLook::Sunset.sky();
        let t = SkyTable::new(&sky, sun_at(SkyLook::Sunset.sun_elevation()));
        let at = |deg: f32| {
            let e = deg.to_radians();
            t.radiance(Vec3::new(0.0, e.sin(), e.cos()))
        };
        let horizon = at(0.5).length();
        // Just below the horizon, the haze over distant land keeps most of
        // its glow; looking further down it fades to the lit ground.
        assert!(
            at(-3.0).length() > horizon * 0.5,
            "{} vs {horizon}",
            at(-3.0)
        );
        assert!(
            at(-15.0).length() > horizon * 0.25,
            "{} vs {horizon}",
            at(-15.0)
        );
        assert!(at(-15.0).length() < horizon);
        assert!(at(-60.0).length() < at(-15.0).length());
        // No band: the radiance falls off smoothly through the horizon.
        let mut last = at(2.0).length();
        for i in 1..60 {
            let now = at(2.0 - i as f32 * 0.25).length();
            assert!(
                now <= last * 1.05 + 1e-6,
                "no jump at {}°",
                2.0 - i as f32 * 0.25
            );
            last = now;
        }
    }

    #[test]
    fn haze_whitens_the_sky_and_space_has_none() {
        let sun = sun_at(45.0);
        let clear = SkyTable::new(&PhysicalSky::default(), sun).radiance(Vec3::Y);
        let hazy = SkyTable::new(&SkyLook::Overcast.sky(), sun).radiance(Vec3::Y);
        let spread = |c: Vec3| c.z / c.x.max(1e-9);
        assert!(spread(hazy) < spread(clear), "{hazy} vs {clear}");
        let space = SkyTable::new(&SkyLook::Space.sky(), sun);
        assert!(space.radiance(Vec3::new(-0.5, 0.8, 0.3)).length() < 1e-6);
        assert!(space.radiance(sun).length() > 1.0, "the sun still shines");
    }

    #[test]
    fn bad_values_are_sanitized() {
        let bad = PhysicalSky {
            air: f32::NAN,
            haze: -3.0,
            haze_anisotropy: 2.0,
            ground_color: Vec3::splat(f32::INFINITY),
            sun_size: 0.0,
            ..PhysicalSky::default()
        }
        .sanitized();
        assert_eq!(bad.air, 1.0);
        assert_eq!(bad.haze, 0.0);
        assert_eq!(bad.haze_anisotropy, 0.99);
        assert_eq!(bad.ground_color, PhysicalSky::default().ground_color);
        let t = SkyTable::new(&bad, Vec3::new(f32::NAN, 1.0, 0.0));
        assert!(t.radiance(Vec3::Y).is_finite());
        assert_eq!(t.radiance(Vec3::ZERO), Vec3::ZERO);
        for look in SkyLook::ALL {
            assert_eq!(SkyLook::from_name(look.name()), Some(look));
        }
    }
}

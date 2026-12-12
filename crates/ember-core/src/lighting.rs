//! Scene-side data of the indirect, area and volumetric lighting features: baked
//! irradiance volumes, rectangle and disc area lights, volumetric fog and screen-space
//! reflections.
//!
//! These live apart from `components.rs` and `scene.rs` because each comes with its own
//! clamping rules (probe budgets, bake limits, quality presets) that are tested here,
//! without a GPU. The runtime maps them onto the renderer's types; the renderer itself never
//! sees the ECS.
//!
//! * An [`IrradianceVolume`] entity is a box of light probes. The editor bakes it (every
//!   probe renders the scene around it, over several bounces) into a `.irradiance` file
//!   saved next to the scene; at run time the probes replace the sky's ambient light inside
//!   the box, so a room lit through a window is brightened by the light bouncing off its
//!   floor, and a closed room stays dark. With [`GiUpdate`] other than `Static` the probes
//!   are lit again while the game runs (dynamic GI): a few per frame
//!   ([`DynamicGiSettings::probes_per_frame`], shading surfaces each probe captured
//!   once), blended in over
//!   [`DynamicGiSettings::blend_time`], when a light changes or all the time.
//! * An [`AreaLight`] entity is a rectangle or disc emitting light from its front face
//!   (the entity's −Z, like spot lights): window light, panels, screens.
//! * [`VolumetricFogSettings`], [`ScreenSpaceReflectionSettings`] and
//!   [`ScreenSpaceGiSettings`] are part of the
//!   scene's environment ([`crate::scene::EnvironmentSettings`]); both are expensive and
//!   off by default.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::lookdev::DEFAULT_TEMPERATURE;

/// File suffix of baked irradiance volumes.
pub const IRRADIANCE_EXTENSION: &str = ".irradiance";
/// File suffix of a scene's baked lightmaps.
pub const LIGHTMAP_EXTENSION: &str = ".lightmap";
/// Largest probe count along one axis of a volume.
pub const MAX_PROBES_PER_AXIS: u32 = 64;
/// Largest probe count of one volume.
pub const MAX_VOLUME_PROBES: u32 = 65_536;
/// Smallest and largest cube face size of a probe capture while baking.
pub const BAKE_RESOLUTION_RANGE: (u32, u32) = (8, 64);
/// Largest number of light bounces of a bake.
pub const MAX_BAKE_BOUNCES: u32 = 4;
/// Largest `.irradiance` file read (the largest volume is about 3.4 MB).
pub const MAX_IRRADIANCE_FILE_BYTES: u64 = 4 << 20;
/// File suffix of a bake's saved surface captures, next to its `.irradiance` file (see
/// [`irradiance_surfaces_path`]).
pub const IRRADIANCE_SURFACES_EXTENSION: &str = ".surfaces";
/// Largest `.surfaces` file read (a surface cache this large would not fit one GPU
/// storage binding anyway).
pub const MAX_IRRADIANCE_SURFACES_FILE_BYTES: u64 = 1 << 30;
/// Largest extent of a volume box or an area light (world units).
pub const MAX_LIGHT_SIZE: f32 = 100_000.0;
/// Largest light intensity accepted.
pub const MAX_LIGHT_INTENSITY: f32 = 1.0e7;
/// Largest [`DynamicGiSettings::probes_per_frame`] (a whole volume of the largest size).
pub const MAX_RELIGHT_PROBES_PER_FRAME: u32 = MAX_VOLUME_PROBES;
/// Largest [`DynamicGiSettings::captures_per_frame`].
pub const MAX_SURFACE_CAPTURES_PER_FRAME: u32 = 64;
/// Largest [`DynamicGiSettings::blend_time`] (seconds).
pub const MAX_GI_BLEND_TIME: f32 = 60.0;

fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

fn finite_vec(v: Vec3, fallback: Vec3) -> Vec3 {
    if v.is_finite() { v } else { fallback }
}

/// Whether an irradiance volume's probes are lit again after the bake (dynamic GI).
///
/// The dynamic modes bake the volume again while the game runs, spread over frames. Each
/// probe first captures what its six faces see (the surfaces' distance, normal and
/// material, once per probe: [`DynamicGiSettings::captures_per_frame`]); relights then
/// shade those surfaces again with the current lights and shadows, on the GPU, over
/// [`IrradianceVolume::bounces`] passes in a fixed order
/// ([`DynamicGiSettings::probes_per_frame`]), and when the last pass ends the new light
/// is blended into what the volume shows, so it changes without popping. They start from
/// the baked data (probes the bake found inside geometry are skipped), or from black for
/// an unbaked volume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GiUpdate {
    /// The baked probes only: free at run time.
    #[default]
    Static,
    /// The volume is baked again, spread over frames, after a light that can reach the box
    /// changes, appears or disappears (a point, spot or area light whose range overlaps the
    /// box, any directional light) or the scene's sky or ambient light changes. A change
    /// while it runs starts it over, so the result shows the last change (a light that
    /// changes every frame never lets it finish: use `Realtime` for those). Moving
    /// geometry is not a light change (use `Realtime`).
    OnLightChange,
    /// The volume is baked again all the time, one relight after another, and its probes
    /// keep capturing their surfaces again in turn, so geometry that moves shows up too.
    Realtime,
}

impl GiUpdate {
    /// Every mode, in menu order.
    pub const ALL: [Self; 3] = [Self::Static, Self::OnLightChange, Self::Realtime];

    /// Display label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Static => "Static",
            Self::OnLightChange => "On Light Change",
            Self::Realtime => "Realtime",
        }
    }

    /// Script and RPC name (`"static"`, `"on_light_change"`, `"realtime"`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::OnLightChange => "on_light_change",
            Self::Realtime => "realtime",
        }
    }

    /// The mode called `name` (see [`Self::name`]).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.name() == name)
    }
}

/// Scene-wide budget of the dynamic irradiance volumes ([`GiUpdate`]).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DynamicGiSettings {
    /// Probes lit again per frame by all dynamic volumes together, served in turn
    /// (`0..=`[`MAX_RELIGHT_PROBES_PER_FRAME`]; 0 pauses relights). A relit probe costs a
    /// few microseconds of GPU time (shading its captured surfaces); each volume that
    /// relights in a frame adds its shadow maps (see `docs/renderer.md`).
    pub probes_per_frame: u32,
    /// Probes whose surfaces are captured per frame by all dynamic volumes together
    /// (`0..=`[`MAX_SURFACE_CAPTURES_PER_FRAME`]; 0 pauses captures): every probe once
    /// before its volume's first relight, then, for `Realtime` volumes, every probe again
    /// in turn. A capture renders the scene six times (about what a bake's probe costs).
    pub captures_per_frame: u32,
    /// Seconds over which a relit volume's new light replaces its old one (the time
    /// constant of an exponential blend, `0..=`[`MAX_GI_BLEND_TIME`]; 0 switches at once).
    pub blend_time: f32,
}

impl Default for DynamicGiSettings {
    fn default() -> Self {
        Self {
            probes_per_frame: 1024,
            captures_per_frame: 1,
            blend_time: 0.5,
        }
    }
}

impl DynamicGiSettings {
    /// [`Self::probes_per_frame`] clamped to `0..=`[`MAX_RELIGHT_PROBES_PER_FRAME`].
    #[must_use]
    pub fn probes_per_frame_clamped(&self) -> u32 {
        self.probes_per_frame.min(MAX_RELIGHT_PROBES_PER_FRAME)
    }

    /// [`Self::captures_per_frame`] clamped to `0..=`[`MAX_SURFACE_CAPTURES_PER_FRAME`].
    #[must_use]
    pub fn captures_per_frame_clamped(&self) -> u32 {
        self.captures_per_frame.min(MAX_SURFACE_CAPTURES_PER_FRAME)
    }

    /// [`Self::blend_time`], finite and within `0..=`[`MAX_GI_BLEND_TIME`].
    #[must_use]
    pub fn blend_time_clamped(&self) -> f32 {
        finite_or(self.blend_time, 0.5).clamp(0.0, MAX_GI_BLEND_TIME)
    }
}

/// What a dynamic GI quality preset ([`LightingQuality`]) gives each dynamic irradiance
/// volume: how far apart its probes stand, how many bounces a relight carries and the
/// face size of the probes' captures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DynamicVolumeQuality {
    /// Probe spacing of a volume fitted by [`dynamic_gi_volume`] (metres).
    pub spacing: f32,
    /// [`IrradianceVolume::bounces`].
    pub bounces: u32,
    /// [`IrradianceVolume::resolution`] (bakes use it as is; relights' surface captures
    /// are at most 16², see `docs/renderer.md`).
    pub resolution: u32,
    /// [`IrradianceVolume::update`]: Low relights only after a light changes (free while
    /// nothing changes; geometry is captured once), Medium and High all the time with
    /// surface refreshes, so moving objects show up too.
    pub update: GiUpdate,
}

impl LightingQuality {
    /// The scene-wide dynamic GI budget of this preset: Low relights 256 probes and
    /// captures 1 per frame, Medium (the default budget) 1024 and 1, High 4096 and 4 (the
    /// measured costs are in `docs/renderer.md`, "Dynamic GI quality").
    #[must_use]
    pub fn dynamic_gi(self) -> DynamicGiSettings {
        let (probes_per_frame, captures_per_frame, blend_time) = match self {
            Self::Low => (256, 1, 1.0),
            Self::Medium => (1024, 1, 0.5),
            Self::High => (4096, 4, 0.25),
        };
        DynamicGiSettings {
            probes_per_frame,
            captures_per_frame,
            blend_time,
        }
    }

    /// What this preset gives each dynamic volume ([`DynamicVolumeQuality`]).
    #[must_use]
    pub fn dynamic_volume(self) -> DynamicVolumeQuality {
        match self {
            Self::Low => DynamicVolumeQuality {
                spacing: 4.0,
                bounces: 1,
                resolution: 8,
                update: GiUpdate::OnLightChange,
            },
            Self::Medium => DynamicVolumeQuality {
                spacing: 3.0,
                bounces: 2,
                resolution: 16,
                update: GiUpdate::Realtime,
            },
            Self::High => DynamicVolumeQuality {
                spacing: 2.0,
                bounces: 3,
                resolution: 16,
                update: GiUpdate::Realtime,
            },
        }
    }
}

impl DynamicGiSettings {
    /// The quality preset these settings are, if any ([`LightingQuality::dynamic_gi`]).
    #[must_use]
    pub fn preset(&self) -> Option<LightingQuality> {
        LightingQuality::ALL
            .into_iter()
            .find(|q| q.dynamic_gi() == *self)
    }
}

/// A dynamic irradiance volume covering the box `min..max` (a level's bounds), for one-click
/// dynamic GI: the box grown by one probe spacing on every side (so the level's edges get
/// probes outside them too), probes `quality`'s spacing apart (wider when the level needs
/// more than [`MAX_VOLUME_PROBES`] or [`MAX_PROBES_PER_AXIS`] per axis) and the preset's
/// update mode. Returns the box's centre (the entity's position) and the component;
/// `None` for a box that is not finite.
#[must_use]
pub fn dynamic_gi_volume(
    min: Vec3,
    max: Vec3,
    quality: LightingQuality,
) -> Option<(Vec3, IrradianceVolume)> {
    if !(min.is_finite() && max.is_finite()) {
        return None;
    }
    let q = quality.dynamic_volume();
    let lo = min.min(max);
    let hi = min.max(max);
    let size = ((hi - lo) + Vec3::splat(2.0 * q.spacing))
        .clamp(Vec3::splat(1.0), Vec3::splat(MAX_LIGHT_SIZE));
    let mut spacing = q.spacing;
    let counts = |spacing: f32| {
        (size / spacing)
            .ceil()
            .to_array()
            .map(|n| (n as u32 + 1).clamp(2, MAX_PROBES_PER_AXIS))
    };
    let mut c = counts(spacing);
    while c.iter().product::<u32>() > MAX_VOLUME_PROBES {
        spacing *= 1.25;
        c = counts(spacing);
    }
    Some((
        (lo + hi) * 0.5,
        IrradianceVolume {
            size,
            probe_counts: c,
            bounces: q.bounces,
            resolution: q.resolution,
            update: q.update,
            ..IrradianceVolume::default()
        },
    ))
}

/// A box of baked light probes (see the module docs).
///
/// The box is centred on the entity and follows its rotation and scale. The probes sit at
/// the centres of the `probe_counts` cells the box is divided into, so keep the box just
/// inside the room it lights: probes that end up inside walls are detected while baking
/// and skipped.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IrradianceVolume {
    /// Full size of the box in local units.
    pub size: Vec3,
    /// Probes along the box's x, y and z axes (each `1..=MAX_PROBES_PER_AXIS`, at most
    /// [`MAX_VOLUME_PROBES`] in total). Takes effect with the next bake.
    pub probe_counts: [u32; 3],
    /// Light bounces of the bake: 1 is direct light bounced once; every further bounce
    /// carries light one more surface into a room (`1..=MAX_BAKE_BOUNCES`).
    pub bounces: u32,
    /// Cube face size of each probe capture while baking (see [`BAKE_RESOLUTION_RANGE`]).
    pub resolution: u32,
    /// Distance outside the box over which the volume's light fades out (world units,
    /// 0 = hard edge). The box itself gets the full baked light.
    pub blend_distance: f32,
    /// Brightness multiplier of the baked light.
    pub intensity: f32,
    /// Overlapping volumes: higher priority wins (then the smaller box).
    pub priority: i32,
    /// Derive the normal bias from the probe spacing (a quarter of it) instead of
    /// [`Self::normal_bias`].
    pub auto_normal_bias: bool,
    /// Shading points move this far along their normal before the probes are interpolated
    /// (world units): larger values stop dark probes behind a wall from leaking onto it.
    pub normal_bias: f32,
    /// The baked probes: a project path of an `.irradiance` file (written by the editor's
    /// bake). `None` until the volume is baked; an unbaked volume has no effect unless it
    /// is dynamic ([`Self::update`]).
    pub data: Option<String>,
    /// Whether the probes are lit again while the game runs (see [`GiUpdate`]).
    pub update: GiUpdate,
}

impl Default for IrradianceVolume {
    fn default() -> Self {
        Self {
            size: Vec3::new(10.0, 4.0, 10.0),
            probe_counts: [4, 2, 4],
            bounces: 2,
            resolution: 32,
            blend_distance: 0.5,
            intensity: 1.0,
            priority: 0,
            auto_normal_bias: true,
            normal_bias: 0.25,
            data: None,
            update: GiUpdate::Static,
        }
    }
}

impl IrradianceVolume {
    /// The box size with non-finite or negative components replaced, clamped to
    /// `0.01..=MAX_LIGHT_SIZE`.
    #[must_use]
    pub fn size_clamped(&self) -> Vec3 {
        Vec3::from_array(self.size.to_array().map(|c| finite_or(c, 10.0)))
            .abs()
            .clamp(Vec3::splat(0.01), Vec3::splat(MAX_LIGHT_SIZE))
    }

    /// The probe counts clamped to `1..=MAX_PROBES_PER_AXIS` per axis, with the largest
    /// axis reduced until the total fits [`MAX_VOLUME_PROBES`].
    #[must_use]
    pub fn probe_counts_clamped(&self) -> [u32; 3] {
        let mut c = self.probe_counts.map(|n| n.clamp(1, MAX_PROBES_PER_AXIS));
        while c.iter().product::<u32>() > MAX_VOLUME_PROBES {
            let (i, _) = c
                .iter()
                .enumerate()
                .max_by_key(|(i, n)| (**n, std::cmp::Reverse(*i)))
                .unwrap_or((0, &1));
            c[i] -= 1;
        }
        c
    }

    /// Number of probes of the next bake.
    #[must_use]
    pub fn probe_count(&self) -> u32 {
        self.probe_counts_clamped().iter().product()
    }

    /// Bounces clamped to `1..=MAX_BAKE_BOUNCES`.
    #[must_use]
    pub fn bounces_clamped(&self) -> u32 {
        self.bounces.clamp(1, MAX_BAKE_BOUNCES)
    }

    /// Capture resolution clamped to [`BAKE_RESOLUTION_RANGE`].
    #[must_use]
    pub fn resolution_clamped(&self) -> u32 {
        self.resolution
            .clamp(BAKE_RESOLUTION_RANGE.0, BAKE_RESOLUTION_RANGE.1)
    }

    /// Blend distance, finite and within `0..=MAX_LIGHT_SIZE`.
    #[must_use]
    pub fn blend_distance_clamped(&self) -> f32 {
        finite_or(self.blend_distance, 0.0).clamp(0.0, MAX_LIGHT_SIZE)
    }

    /// Intensity, finite and within `0..=64`.
    #[must_use]
    pub fn intensity_clamped(&self) -> f32 {
        finite_or(self.intensity, 1.0).clamp(0.0, 64.0)
    }

    /// The normal bias for a box with world half extents `half_extents` holding
    /// `counts` probes: a quarter of the smallest probe spacing when automatic, else the
    /// set value (finite, `0..=1000`).
    #[must_use]
    pub fn normal_bias_for(&self, half_extents: Vec3, counts: [u32; 3]) -> f32 {
        if self.auto_normal_bias {
            let spacing = (half_extents * 2.0)
                / Vec3::new(
                    counts[0].max(1) as f32,
                    counts[1].max(1) as f32,
                    counts[2].max(1) as f32,
                );
            let bias = 0.25 * spacing.min_element();
            if bias.is_finite() { bias.max(0.0) } else { 0.0 }
        } else {
            finite_or(self.normal_bias, 0.0).clamp(0.0, 1000.0)
        }
    }
}

/// The project path a bake of volume entity `entity` writes to when the volume has no
/// [`IrradianceVolume::data`] path yet: next to the scene (`scenes/level.scene.ron` →
/// `scenes/level.<entity>.irradiance`), or under `lighting/` for an unsaved scene.
#[must_use]
pub fn default_irradiance_path(scene_path: Option<&str>, entity: u64) -> String {
    scenario_irradiance_path(scene_path, None, entity)
}

/// [`default_irradiance_path`] for a bake made while lighting scenario `scenario` is
/// active: each scenario's bounce light has files of its own
/// (`scenes/level.night.7.irradiance`, see [`crate::lighting_scenarios::scenario_slug`]).
#[must_use]
pub fn scenario_irradiance_path(
    scene_path: Option<&str>,
    scenario: Option<&str>,
    entity: u64,
) -> String {
    format!(
        "{}.{entity}{IRRADIANCE_EXTENSION}",
        bake_stem(scene_path, scenario)
    )
}

/// Where a scene's lightmap bake is saved: next to the scene, with
/// [`LIGHTMAP_EXTENSION`] (`scenes/level.scene.ron` → `scenes/level.lightmap`; an unsaved
/// scene bakes to `lighting/untitled.lightmap`).
#[must_use]
pub fn default_lightmap_path(scene_path: Option<&str>) -> String {
    scenario_lightmap_path(scene_path, None)
}

/// [`default_lightmap_path`] for a bake made while lighting scenario `scenario` is active
/// (`scenes/level.night.lightmap`).
#[must_use]
pub fn scenario_lightmap_path(scene_path: Option<&str>, scenario: Option<&str>) -> String {
    format!("{}{LIGHTMAP_EXTENSION}", bake_stem(scene_path, scenario))
}

/// The scene path without its extension (`lighting/untitled` for an unsaved scene), with
/// the scenario's slug appended.
fn bake_stem(scene_path: Option<&str>, scenario: Option<&str>) -> String {
    let mut stem = scene_path
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.strip_suffix(".scene.ron")
                .or_else(|| p.strip_suffix(".ron"))
                .unwrap_or(p)
                .to_string()
        })
        .unwrap_or_else(|| "lighting/untitled".to_string());
    if let Some(slug) = scenario
        .map(crate::lighting_scenarios::scenario_slug)
        .filter(|s| !s.is_empty())
    {
        stem.push('.');
        stem.push_str(&slug);
    }
    stem
}

/// A scene's baked lightmaps (`EnvironmentSettings::lightmaps`): where the bake is and how
/// the next one samples the scene. Static meshes take part when their
/// [`crate::components::MeshLightmap::enabled`] is on; lights stay real time and the
/// lightmap holds the indirect light (sky, bounces, emissive surfaces). See
/// `docs/renderer.md` ("Baked lightmaps").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LightmapSettings {
    /// The baked lightmaps (a [`LIGHTMAP_EXTENSION`] file); `None` until baked.
    pub data: Option<String>,
    /// Lightmap texels per metre of surface.
    pub texels_per_meter: f32,
    /// Width and height of a lightmap page in texels.
    pub page_size: u32,
    /// Rays per texel.
    pub samples: u32,
    /// Times light may bounce.
    pub bounces: u32,
    /// Filter the noise after tracing.
    pub denoise: bool,
}

impl Default for LightmapSettings {
    fn default() -> Self {
        Self {
            data: None,
            texels_per_meter: 8.0,
            page_size: 1024,
            samples: 128,
            bounces: 3,
            denoise: true,
        }
    }
}

/// Largest lightmap page size.
pub const MAX_LIGHTMAP_PAGE: u32 = 4096;
/// Most rays per lightmap texel.
pub const MAX_LIGHTMAP_SAMPLES: u32 = 4096;
/// Most light bounces of a lightmap bake.
pub const MAX_LIGHTMAP_BOUNCES: u32 = 8;

impl LightmapSettings {
    /// Whether these are the defaults.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// A copy with every value finite and inside its range (the page size a power of two).
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let page = self.page_size.clamp(64, MAX_LIGHTMAP_PAGE);
        Self {
            data: self.data.clone().filter(|p| !p.is_empty()),
            texels_per_meter: finite_or(self.texels_per_meter, 8.0).clamp(0.05, 1024.0),
            page_size: if page.is_power_of_two() {
                page
            } else {
                page.next_power_of_two().min(MAX_LIGHTMAP_PAGE)
            },
            samples: self.samples.clamp(1, MAX_LIGHTMAP_SAMPLES),
            bounces: self.bounces.clamp(1, MAX_LIGHTMAP_BOUNCES),
            denoise: self.denoise,
        }
    }
}

/// Where a bake for a dynamic volume saves the probes' surface captures: next to its
/// irradiance file, with [`IRRADIANCE_SURFACES_EXTENSION`] instead of
/// [`IRRADIANCE_EXTENSION`] (`scenes/level.7.irradiance` → `scenes/level.7.surfaces`).
/// Dynamic volumes load them to relight at once instead of capturing every probe first.
#[must_use]
pub fn irradiance_surfaces_path(irradiance_path: &str) -> String {
    let stem = irradiance_path
        .strip_suffix(IRRADIANCE_EXTENSION)
        .unwrap_or(irradiance_path);
    format!("{stem}{IRRADIANCE_SURFACES_EXTENSION}")
}

/// Shape of an [`AreaLight`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AreaLightShape {
    /// A `width × height` rectangle.
    #[default]
    Rectangle,
    /// An ellipse inscribed in the `width × height` rectangle (a disc when they match).
    Disc,
}

impl AreaLightShape {
    /// Every shape, in menu order.
    pub const ALL: [Self; 2] = [Self::Rectangle, Self::Disc];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Rectangle => "Rectangle",
            Self::Disc => "Disc",
        }
    }

    /// Script and RPC name (`"rectangle"`, `"disc"`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Rectangle => "rectangle",
            Self::Disc => "disc",
        }
    }

    /// The shape called `name` (see [`Self::name`]).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// A rectangle or disc light: soft light from a surface instead of a point (windows,
/// light panels, screens). It lies in the entity's local XY plane, centred on the entity,
/// and emits towards the entity's −Z (both ways when `two_sided`); the entity's scale
/// scales its size. With `cast_shadows` the light casts soft shadows whose penumbra
/// widens with its size; they share the point and spot lights' shadow budget.
///
/// `intensity` is the luminous intensity straight in front of the light, in the same
/// units as a point light's: far away, an area light and a point light of the same
/// intensity light a surface equally, and resizing the light keeps its total output.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AreaLight {
    /// Rectangle or disc.
    pub shape: AreaLightShape,
    /// Width along the entity's x axis (local units).
    pub width: f32,
    /// Height along the entity's y axis (local units).
    pub height: f32,
    /// Linear RGB color.
    pub color: Vec3,
    /// Intensity (see the type docs).
    pub intensity: f32,
    /// Distance at which the light fades to zero (world units).
    pub range: f32,
    /// Emit from both faces.
    pub two_sided: bool,
    /// Tint the light by the black-body color of `temperature`.
    pub use_temperature: bool,
    /// Color temperature in Kelvin (1000–40000).
    pub temperature: f32,
    /// Cast soft shadows (budgeted with the point and spot light shadows).
    pub cast_shadows: bool,
}

impl Default for AreaLight {
    fn default() -> Self {
        Self {
            shape: AreaLightShape::Rectangle,
            width: 2.0,
            height: 1.0,
            color: Vec3::ONE,
            intensity: 10.0,
            range: 15.0,
            two_sided: false,
            use_temperature: false,
            temperature: DEFAULT_TEMPERATURE,
            cast_shadows: false,
        }
    }
}

impl AreaLight {
    /// A copy with every value finite and inside its range.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            shape: self.shape,
            width: finite_or(self.width, 1.0).abs().clamp(1e-3, MAX_LIGHT_SIZE),
            height: finite_or(self.height, 1.0)
                .abs()
                .clamp(1e-3, MAX_LIGHT_SIZE),
            color: finite_vec(self.color, Vec3::ONE).clamp(Vec3::ZERO, Vec3::splat(64.0)),
            intensity: finite_or(self.intensity, 0.0).clamp(0.0, MAX_LIGHT_INTENSITY),
            range: finite_or(self.range, 15.0).clamp(0.0, MAX_LIGHT_SIZE),
            two_sided: self.two_sided,
            use_temperature: self.use_temperature,
            temperature: finite_or(self.temperature, DEFAULT_TEMPERATURE).clamp(1000.0, 40000.0),
            cast_shadows: self.cast_shadows,
        }
    }
}

/// Quality preset of the screen-space and volumetric effects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LightingQuality {
    /// Fastest: coarse fog froxels, short reflection traces.
    Low,
    /// The default balance.
    #[default]
    Medium,
    /// Fine froxels and long reflection traces for hero shots.
    High,
}

impl LightingQuality {
    /// Every preset, lowest first.
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }

    /// Script and RPC name (`"low"`, `"medium"`, `"high"`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// The preset called `name` (see [`Self::name`]).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|q| q.name() == name)
    }
}

/// Volumetric fog: fog in a camera-aligned 3D grid lit by the sun with its shadows (light
/// shafts), the point and spot lights with theirs, and the ambient light. Off by default;
/// see `docs/renderer.md` for its cost. It replaces nothing: the distance fog
/// ([`crate::lookdev::FogSettings`]) still applies beyond `distance`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VolumetricFogSettings {
    /// Enables the effect.
    pub enabled: bool,
    /// Extinction per world unit at `base_height` (0.01 is a light haze, 0.1 thick fog).
    pub density: f32,
    /// How fast the density falls with height above `base_height` (per world unit,
    /// 0 = uniform).
    pub height_falloff: f32,
    /// Height where the density is `density` (and below which it stays so).
    pub base_height: f32,
    /// Scattering color (0..1 per channel).
    pub albedo: Vec3,
    /// Forward scattering: 0 scatters evenly, towards 1 the fog glows around lights seen
    /// through it, negative values scatter back towards the lights.
    pub anisotropy: f32,
    /// Fog is computed up to this distance from the camera (world units).
    pub distance: f32,
    /// Scale of the sunlight the fog scatters.
    pub sun_intensity: f32,
    /// Scale of the point and spot light the fog scatters.
    pub local_light_intensity: f32,
    /// Scale of the ambient (sky or irradiance volume) light the fog scatters.
    pub ambient_intensity: f32,
    /// Grid resolution.
    pub quality: LightingQuality,
    /// Blend with previous frames for smooth, noise-free shafts (a fast-moving light
    /// trails slightly).
    pub temporal: bool,
}

impl Default for VolumetricFogSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            density: 0.02,
            height_falloff: 0.0,
            base_height: 0.0,
            albedo: Vec3::ONE,
            anisotropy: 0.6,
            distance: 64.0,
            sun_intensity: 1.0,
            local_light_intensity: 1.0,
            ambient_intensity: 1.0,
            quality: LightingQuality::Medium,
            temporal: true,
        }
    }
}

impl VolumetricFogSettings {
    /// A copy with every value finite and inside its range.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            enabled: self.enabled,
            density: finite_or(self.density, 0.02).clamp(0.0, 10.0),
            height_falloff: finite_or(self.height_falloff, 0.0).clamp(0.0, 10.0),
            base_height: finite_or(self.base_height, 0.0).clamp(-1e5, 1e5),
            albedo: finite_vec(self.albedo, Vec3::ONE).clamp(Vec3::ZERO, Vec3::ONE),
            anisotropy: finite_or(self.anisotropy, 0.6).clamp(-0.95, 0.95),
            distance: finite_or(self.distance, 64.0).clamp(1.0, 10_000.0),
            sun_intensity: finite_or(self.sun_intensity, 1.0).clamp(0.0, 1000.0),
            local_light_intensity: finite_or(self.local_light_intensity, 1.0).clamp(0.0, 1000.0),
            ambient_intensity: finite_or(self.ambient_intensity, 1.0).clamp(0.0, 1000.0),
            quality: self.quality,
            temporal: self.temporal,
        }
    }
}

/// Screen-space reflections: smooth surfaces reflect what is on screen (moving objects
/// included), traced against the depth buffer; where a reflection ray leaves the screen or
/// passes behind an object, the reflection probes or the sky remain. Off by default.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenSpaceReflectionSettings {
    /// Enables the effect.
    pub enabled: bool,
    /// Trace length in steps.
    pub quality: LightingQuality,
    /// Strength of the traced reflections over the probe/sky fallback (0..1).
    pub intensity: f32,
    /// Surfaces rougher than this (0..1) keep only the fallback; reflections fade out
    /// approaching it.
    pub max_roughness: f32,
    /// Longest reflection ray (world units).
    pub max_distance: f32,
    /// How far a ray may pass behind a surface and still hit it (world units).
    pub thickness: f32,
}

impl Default for ScreenSpaceReflectionSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            quality: LightingQuality::Medium,
            intensity: 1.0,
            max_roughness: 0.5,
            max_distance: 50.0,
            thickness: 0.5,
        }
    }
}

impl ScreenSpaceReflectionSettings {
    /// A copy with every value finite and inside its range.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            enabled: self.enabled,
            quality: self.quality,
            intensity: finite_or(self.intensity, 1.0).clamp(0.0, 1.0),
            max_roughness: finite_or(self.max_roughness, 0.5).clamp(0.0, 1.0),
            max_distance: finite_or(self.max_distance, 50.0).clamp(0.1, 10_000.0),
            thickness: finite_or(self.thickness, 0.5).clamp(0.001, 1000.0),
        }
    }
}

/// Screen-space global illumination: one bounce of the light on screen. Short rays from
/// every pixel take the colour of nearby surfaces (a sunlit red wall tints the floor next
/// to it, a moving object bounces light too), accumulated over frames and denoised; rays
/// that find nothing keep the irradiance volumes', probes' or sky's light. While on it
/// replaces SSAO for indirect light. Off by default.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenSpaceGiSettings {
    /// Enables the effect.
    pub enabled: bool,
    /// Rays per pixel and steps per ray.
    pub quality: LightingQuality,
    /// Strength of the traced light over the probe/sky light (0..1).
    pub intensity: f32,
    /// Longest ray (world units): light bounces from surfaces closer than this.
    pub max_distance: f32,
    /// How far a ray may pass behind a surface and still hit it (world units).
    pub thickness: f32,
    /// Accumulate over frames (smooth; a little lag when light changes fast).
    pub temporal: bool,
    /// Edge-aware smoothing of the result.
    pub denoise: bool,
}

impl Default for ScreenSpaceGiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            quality: LightingQuality::Medium,
            intensity: 1.0,
            max_distance: 6.0,
            thickness: 0.5,
            temporal: true,
            denoise: true,
        }
    }
}

impl ScreenSpaceGiSettings {
    /// A copy with every value finite and inside its range.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            enabled: self.enabled,
            quality: self.quality,
            intensity: finite_or(self.intensity, 1.0).clamp(0.0, 1.0),
            max_distance: finite_or(self.max_distance, 6.0).clamp(0.1, 1000.0),
            thickness: finite_or(self.thickness, 0.5).clamp(0.001, 100.0),
            temporal: self.temporal,
            denoise: self.denoise,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssgi_reads_partial_documents_and_sanitizes() {
        let s: ScreenSpaceGiSettings = ron::from_str("(enabled: true)").unwrap();
        assert!(s.enabled && s.temporal && s.denoise);
        assert_eq!(s.quality, LightingQuality::Medium);
        let bad = ScreenSpaceGiSettings {
            intensity: f32::NAN,
            max_distance: -3.0,
            thickness: f32::INFINITY,
            ..ScreenSpaceGiSettings::default()
        }
        .sanitized();
        assert_eq!(bad.intensity, 1.0);
        assert_eq!(bad.max_distance, 0.1);
        assert_eq!(bad.thickness, 0.5);
        let env: crate::scene::EnvironmentSettings =
            ron::from_str("(ssr: (enabled: true))").unwrap();
        assert_eq!(
            env.ssgi,
            ScreenSpaceGiSettings::default(),
            "older scenes read"
        );
    }

    #[test]
    fn components_read_partial_documents_with_defaults() {
        let v: IrradianceVolume = ron::from_str("(probe_counts: (8, 3, 8))").unwrap();
        assert_eq!(v.probe_counts, [8, 3, 8]);
        assert_eq!(v.size, IrradianceVolume::default().size);
        assert_eq!(v.data, None);
        let v: IrradianceVolume = ron::from_str("(data: Some(\"scenes/a.1.irradiance\"))").unwrap();
        assert_eq!(v.data.as_deref(), Some("scenes/a.1.irradiance"));
        let a: AreaLight = ron::from_str("(shape: Disc, width: 3.0)").unwrap();
        assert_eq!(a.shape, AreaLightShape::Disc);
        assert_eq!(a.height, AreaLight::default().height);
        let f: VolumetricFogSettings = ron::from_str("(enabled: true)").unwrap();
        assert!(f.enabled);
        assert_eq!(f.density, 0.02);
        let s: ScreenSpaceReflectionSettings = ron::from_str("(quality: High)").unwrap();
        assert_eq!(s.quality, LightingQuality::High);
        assert!(!s.enabled);
        let v: IrradianceVolume = ron::from_str("(update: Realtime)").unwrap();
        assert_eq!(v.update, GiUpdate::Realtime);
        assert_eq!(IrradianceVolume::default().update, GiUpdate::Static);
        let g: DynamicGiSettings = ron::from_str("(blend_time: 2.0)").unwrap();
        assert_eq!(g.probes_per_frame, 1024);
        assert_eq!(g.captures_per_frame, 1);
        assert_eq!(g.blend_time, 2.0);
    }

    #[test]
    fn dynamic_gi_settings_are_clamped() {
        let g = DynamicGiSettings {
            probes_per_frame: 100_000,
            captures_per_frame: 1000,
            blend_time: f32::NAN,
        };
        assert_eq!(g.probes_per_frame_clamped(), MAX_RELIGHT_PROBES_PER_FRAME);
        assert_eq!(
            g.captures_per_frame_clamped(),
            MAX_SURFACE_CAPTURES_PER_FRAME
        );
        assert_eq!(g.blend_time_clamped(), 0.5);
        let g = DynamicGiSettings {
            probes_per_frame: 0,
            captures_per_frame: 0,
            blend_time: -3.0,
        };
        assert_eq!(g.probes_per_frame_clamped(), 0);
        assert_eq!(g.captures_per_frame_clamped(), 0);
        assert_eq!(g.blend_time_clamped(), 0.0);
        assert_eq!(
            DynamicGiSettings {
                blend_time: 1e9,
                ..DynamicGiSettings::default()
            }
            .blend_time_clamped(),
            MAX_GI_BLEND_TIME
        );
        assert_eq!(GiUpdate::ALL.len(), 3);
        assert_eq!(GiUpdate::OnLightChange.label(), "On Light Change");
        for m in GiUpdate::ALL {
            assert_eq!(GiUpdate::from_name(m.name()), Some(m));
        }
        assert_eq!(GiUpdate::from_name("Realtime"), None);
    }

    #[test]
    fn probe_counts_stay_within_the_budget() {
        let mut v = IrradianceVolume {
            probe_counts: [0, 100, 3],
            ..IrradianceVolume::default()
        };
        assert_eq!(v.probe_counts_clamped(), [1, 64, 3]);
        v.probe_counts = [64, 64, 64];
        let c = v.probe_counts_clamped();
        assert!(c.iter().product::<u32>() <= MAX_VOLUME_PROBES);
        assert!(c.iter().all(|n| (1..=MAX_PROBES_PER_AXIS).contains(n)));
        // The largest axes shrink first, evenly.
        assert!(c.iter().max().unwrap() - c.iter().min().unwrap() <= 1);
        assert_eq!(v.probe_count(), c.iter().product::<u32>());
    }

    #[test]
    fn bake_values_are_clamped() {
        let v = IrradianceVolume {
            size: Vec3::new(f32::NAN, -4.0, 1e9),
            bounces: 0,
            resolution: 1000,
            blend_distance: f32::INFINITY,
            intensity: -1.0,
            ..IrradianceVolume::default()
        };
        assert_eq!(v.size_clamped(), Vec3::new(10.0, 4.0, MAX_LIGHT_SIZE));
        assert_eq!(v.bounces_clamped(), 1);
        assert_eq!(v.resolution_clamped(), BAKE_RESOLUTION_RANGE.1);
        assert_eq!(v.blend_distance_clamped(), 0.0);
        assert_eq!(v.intensity_clamped(), 0.0);
    }

    #[test]
    fn normal_bias_follows_the_probe_spacing_unless_set() {
        let mut v = IrradianceVolume::default();
        // 8 × 4 × 8 box with 4 × 2 × 4 probes: spacing 2 everywhere.
        let bias = v.normal_bias_for(Vec3::new(4.0, 2.0, 4.0), [4, 2, 4]);
        assert!((bias - 0.5).abs() < 1e-6);
        v.auto_normal_bias = false;
        v.normal_bias = 0.1;
        assert_eq!(v.normal_bias_for(Vec3::splat(4.0), [4, 2, 4]), 0.1);
        v.normal_bias = f32::NAN;
        assert_eq!(v.normal_bias_for(Vec3::splat(4.0), [4, 2, 4]), 0.0);
    }

    #[test]
    fn lightmaps_bake_next_to_the_scene_and_sanitize_their_settings() {
        assert_eq!(
            default_lightmap_path(Some("scenes/level.scene.ron")),
            "scenes/level.lightmap"
        );
        assert_eq!(default_lightmap_path(None), "lighting/untitled.lightmap");
        let wild = LightmapSettings {
            data: Some(String::new()),
            texels_per_meter: f32::NAN,
            page_size: 1000,
            samples: 0,
            bounces: 99,
            denoise: false,
        }
        .sanitized();
        assert_eq!(wild.data, None);
        assert_eq!(wild.texels_per_meter, 8.0);
        assert_eq!(wild.page_size, 1024);
        assert_eq!(wild.samples, 1);
        assert_eq!(wild.bounces, MAX_LIGHTMAP_BOUNCES);
        assert!(LightmapSettings::default().is_default());
        // Scenes written before lightmaps existed load with the defaults.
        let env = crate::scene::EnvironmentSettings::default();
        let text = ron::to_string(&env).unwrap();
        let start = text.find("lightmaps:").unwrap();
        let end = start + text[start..].find(')').unwrap() + 1;
        let old = format!("{}{}", &text[..start], &text[end..]);
        let old: crate::scene::EnvironmentSettings = ron::from_str(&old).unwrap();
        assert!(old.lightmaps.is_default());
        let mut baked = env.clone();
        baked.lightmaps.data = Some("scenes/level.lightmap".into());
        let back: crate::scene::EnvironmentSettings =
            ron::from_str(&ron::to_string(&baked).unwrap()).unwrap();
        assert_eq!(back.lightmaps, baked.lightmaps);
    }

    /// The presets are told apart, the default budget is Medium, and a fitted volume
    /// covers the level with probes about the preset's spacing apart within the limits.
    #[test]
    fn dynamic_gi_presets_and_fitted_volumes() {
        assert_eq!(
            DynamicGiSettings::default().preset(),
            Some(LightingQuality::Medium)
        );
        for q in LightingQuality::ALL {
            assert_eq!(q.dynamic_gi().preset(), Some(q));
        }
        let custom = DynamicGiSettings {
            probes_per_frame: 7,
            ..DynamicGiSettings::default()
        };
        assert_eq!(custom.preset(), None);
        let (centre, v) = dynamic_gi_volume(
            Vec3::new(-10.0, 0.0, -20.0),
            Vec3::new(10.0, 6.0, 20.0),
            LightingQuality::Medium,
        )
        .unwrap();
        assert_eq!(centre, Vec3::new(0.0, 3.0, 0.0));
        assert_eq!(
            v.size,
            Vec3::new(26.0, 12.0, 46.0),
            "a spacing beyond each side"
        );
        assert_eq!(v.probe_counts, [10, 5, 17]);
        assert_eq!(v.update, GiUpdate::Realtime);
        assert_eq!((v.bounces, v.resolution), (2, 16));
        // A huge level: wider spacing, within the limits.
        let (_, big) = dynamic_gi_volume(
            Vec3::splat(-2000.0),
            Vec3::splat(2000.0),
            LightingQuality::High,
        )
        .unwrap();
        assert!(big.probe_counts.iter().product::<u32>() <= MAX_VOLUME_PROBES);
        assert!(big.probe_counts.iter().all(|&n| n <= MAX_PROBES_PER_AXIS));
        assert!(dynamic_gi_volume(Vec3::NAN, Vec3::ONE, LightingQuality::Low).is_none());
        let (_, low) = dynamic_gi_volume(Vec3::ZERO, Vec3::ONE, LightingQuality::Low).unwrap();
        assert_eq!(
            low.update,
            GiUpdate::OnLightChange,
            "free while nothing changes"
        );
    }

    #[test]
    fn bake_files_go_next_to_the_scene() {
        assert_eq!(
            default_irradiance_path(Some("scenes/level.scene.ron"), 7),
            "scenes/level.7.irradiance"
        );
        assert_eq!(
            default_irradiance_path(None, 3),
            "lighting/untitled.3.irradiance"
        );
        assert_eq!(
            default_irradiance_path(Some(""), 3),
            "lighting/untitled.3.irradiance"
        );
        // Each lighting scenario bakes files of its own.
        assert_eq!(
            scenario_irradiance_path(Some("scenes/level.scene.ron"), Some("Power Cut"), 7),
            "scenes/level.power-cut.7.irradiance"
        );
        assert_eq!(
            scenario_lightmap_path(Some("scenes/level.scene.ron"), Some("Night")),
            "scenes/level.night.lightmap"
        );
        assert_eq!(
            scenario_lightmap_path(Some("scenes/level.scene.ron"), None),
            "scenes/level.lightmap"
        );
        assert_eq!(
            irradiance_surfaces_path("scenes/level.7.irradiance"),
            "scenes/level.7.surfaces"
        );
        assert_eq!(irradiance_surfaces_path("baked/odd"), "baked/odd.surfaces");
    }

    #[test]
    fn area_lights_and_settings_sanitize() {
        let a = AreaLight {
            width: -3.0,
            height: f32::NAN,
            intensity: f32::INFINITY,
            color: Vec3::new(f32::NAN, 1.0, 1.0),
            range: -1.0,
            temperature: 1e9,
            ..AreaLight::default()
        }
        .sanitized();
        assert_eq!(a.width, 3.0);
        assert_eq!(a.height, 1.0);
        assert_eq!(a.intensity, 0.0);
        assert_eq!(a.color, Vec3::ONE);
        assert_eq!(a.range, 0.0);
        assert_eq!(a.temperature, 40000.0);
        // Scenes saved before area light shadows load without them.
        let old: AreaLight = ron::from_str("(width: 2.0, two_sided: true)").unwrap();
        assert!(old.two_sided && !old.cast_shadows);
        let f = VolumetricFogSettings {
            density: f32::NAN,
            anisotropy: 5.0,
            distance: 0.0,
            albedo: Vec3::splat(3.0),
            ..VolumetricFogSettings::default()
        }
        .sanitized();
        assert_eq!(f.density, 0.02);
        assert_eq!(f.anisotropy, 0.95);
        assert_eq!(f.distance, 1.0);
        assert_eq!(f.albedo, Vec3::ONE);
        let s = ScreenSpaceReflectionSettings {
            max_roughness: 2.0,
            thickness: -1.0,
            ..ScreenSpaceReflectionSettings::default()
        }
        .sanitized();
        assert_eq!(s.max_roughness, 1.0);
        assert_eq!(s.thickness, 0.001);
    }

    #[test]
    fn the_environment_keeps_the_lighting_settings() {
        let mut env = crate::scene::EnvironmentSettings::default();
        assert!(
            !env.volumetric_fog.enabled && !env.ssr.enabled,
            "off by default"
        );
        env.volumetric_fog.enabled = true;
        env.volumetric_fog.density = 0.05;
        env.ssr.enabled = true;
        env.ssr.quality = LightingQuality::High;
        let text = ron::to_string(&env).unwrap();
        let back: crate::scene::EnvironmentSettings = ron::from_str(&text).unwrap();
        assert_eq!(back.volumetric_fog, env.volumetric_fog);
        assert_eq!(back.ssr, env.ssr);
        // Older scenes without the fields read the defaults.
        let old: crate::scene::EnvironmentSettings = ron::from_str("(fxaa: false)").unwrap();
        assert_eq!(old.ssr, ScreenSpaceReflectionSettings::default());
    }

    #[test]
    fn names_round_trip() {
        for s in AreaLightShape::ALL {
            assert_eq!(AreaLightShape::from_name(s.name()), Some(s));
        }
        for q in LightingQuality::ALL {
            assert_eq!(LightingQuality::from_name(q.name()), Some(q));
        }
        assert_eq!(LightingQuality::from_name("ultra"), None);
    }
}

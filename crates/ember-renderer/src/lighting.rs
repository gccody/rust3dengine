//! Indirect, area and volumetric lighting: baked irradiance volumes, rectangle and disc area
//! lights, volumetric fog, screen-space reflections and screen-space global illumination.
//!
//! These answer the parts of real lighting the direct lights and the sky cannot:
//!
//! * **Bounce light.** The sky's image-based light reaches every surface, even inside a
//!   closed room, and a room lit only through a window stays black where the sun does not
//!   hit. An [`IrradianceVolumeData`] is a grid of light probes baked from the scene: each
//!   probe stores the light arriving from every direction as L1 spherical harmonics (four
//!   RGB coefficients, enough for diffuse light, which is smooth over directions). Inside
//!   its box the volume replaces the sky's diffuse light, so light bouncing off a sunlit
//!   floor lights the ceiling, and a closed room is dark. A volume is baked once in the
//!   editor (each probe renders the scene around it, several bounces), saved with the
//!   scene and interpolated per pixel at run time; it costs a storage buffer read per pixel
//!   and nothing else. Probes that end up inside geometry (they see mostly back faces) are
//!   marked invalid and skipped by the interpolation, which keeps walls from leaking.
//!   Lightmaps were the alternative; probes need no second UV set, no unwrapping and no
//!   atlas, work on dynamic and skinned objects alike, and bake in seconds. Probes also
//!   make light that changes affordable: a dynamic volume
//!   ([`crate::Renderer::relight_irradiance_volumes`]) captures a few of its probes again
//!   per frame, through the bake's own path, and blends them in.
//! * **Area lights.** Windows, light panels and screens are not points. An
//!   [`AreaLightDesc`] is a rectangle or a disc. Its diffuse light is the exact form factor
//!   of the shape (integrated edge by edge, clipped at the surface's horizon), so light
//!   falls off and wraps around objects like it does from a real panel; its specular light
//!   is the GGX lobe integrated over the shape with linearly transformed cosines (Heitz et
//!   al. 2016, the published fit in `luts/ltc.bin`), so glossy surfaces show the light's
//!   shape, stretched towards the viewer, at the right brightness. Area lights cast no
//!   shadows (the irradiance bake still sees them).
//! * **Volumetric fog.** The analytic fog has no shadows, so it cannot show light shafts.
//!   [`VolumetricFogSettings`] enables a froxel volume (camera-aligned 3D grid) in which
//!   sun and local lights scatter with their shadows; it is integrated along each view ray
//!   and applied to surfaces, the sky, transparents and particles.
//! * **Screen-space reflections.** Reflection probes are static and see no dynamic object.
//!   [`ScreenSpaceReflectionSettings`] traces reflection rays against the depth buffer and
//!   reads the hit's colour from the previous frame; where the trace misses, the
//!   reflection probes or the sky remain the fallback.
//! * **Screen-space global illumination.** Probes are coarse and only as current as their
//!   last relight. [`ScreenSpaceGiSettings`] traces short diffuse rays against the depth
//!   buffer and takes one bounce of what they hit from the previous frame, accumulated over
//!   frames and denoised; the rays that miss keep the probes' or the sky's light, so the
//!   two blend per ray instead of one replacing the other.
//!
//! Everything expensive is off by default and allocated on first use.

use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};

use crate::error::RenderError;

/// Handle to an irradiance volume uploaded to (or baked by) the renderer. Generational: a
/// destroyed volume's handle is ignored by frames that still reference it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IrradianceVolumeHandle {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

/// Most irradiance volumes shaded per frame (the most relevant ones are kept).
pub const MAX_FRAME_VOLUMES: usize = 4;
/// Largest probe count along one axis of a volume.
pub const MAX_PROBES_PER_AXIS: u32 = 64;
/// Largest probe count of one volume (4 MiB of GPU memory).
pub const MAX_VOLUME_PROBES: u32 = 65_536;
/// Smallest and largest cube face size of a probe capture while baking.
pub const BAKE_RESOLUTION_RANGE: (u32, u32) = (8, 64);
/// Largest number of light bounces of a bake.
pub const MAX_BAKE_BOUNCES: u32 = 4;
/// Most area lights shaded per frame (the most relevant ones are kept).
pub const MAX_AREA_LIGHTS: usize = 16;

/// File signature of serialized irradiance volumes ([`IrradianceVolumeData::to_bytes`]).
const VOLUME_MAGIC: &[u8; 8] = b"EMBRIRV1";
/// Format version of serialized irradiance volumes.
const VOLUME_VERSION: u32 = 1;
/// Header size: magic, version, three counts.
const VOLUME_HEADER: usize = 8 + 4 + 12;
/// Floats per probe in the file: four RGB coefficients and the validity.
const FLOATS_PER_PROBE: usize = 13;
/// Largest coefficient magnitude accepted (half-float range of the HDR targets).
const MAX_COEFFICIENT: f32 = 65504.0;

/// The diffuse light of one probe: L1 spherical harmonics, pre-convolved with the cosine
/// lobe, so the outgoing radiance of a white Lambertian surface with normal `n` is
/// `c0 + cx·n.x + cy·n.y + cz·n.z` (see [`Self::irradiance`]).
///
/// `c0` is the average radiance around the probe; `cx`, `cy` and `cz` are twice the
/// radiance-weighted mean direction.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProbeSh {
    /// `[c0, cx, cy, cz]`, linear RGB.
    pub coefficients: [Vec3; 4],
    /// `1` for a usable probe, towards `0` for one that sees mostly back faces (inside
    /// geometry); invalid probes are skipped by the interpolation.
    pub validity: f32,
}

impl ProbeSh {
    /// A probe that sees the same radiance `radiance` in every direction.
    #[must_use]
    pub fn uniform(radiance: Vec3) -> Self {
        Self {
            coefficients: [radiance, Vec3::ZERO, Vec3::ZERO, Vec3::ZERO],
            validity: 1.0,
        }
    }

    /// Outgoing radiance of a white Lambertian surface with unit normal `n` lit by this
    /// probe (irradiance / π), clamped to be non-negative.
    #[must_use]
    pub fn irradiance(&self, n: Vec3) -> Vec3 {
        let [c0, cx, cy, cz] = self.coefficients;
        (c0 + cx * n.x + cy * n.y + cz * n.z).max(Vec3::ZERO)
    }

    fn is_finite(&self) -> bool {
        self.validity.is_finite() && self.coefficients.iter().all(|c| c.is_finite())
    }
}

/// A baked grid of light probes in a box (see the module docs).
///
/// Probe `(x, y, z)` sits at the centre of cell `(x, y, z)` of the box divided into
/// `counts` cells, i.e. at `−1 + (2i + 1) / n` along each axis of the unit box `[-1, 1]³`
/// (see [`Self::probe_position`]). Probes are stored x fastest, then y, then z.
#[derive(Clone, Debug, PartialEq)]
pub struct IrradianceVolumeData {
    /// Probes along x, y and z (each `1..=MAX_PROBES_PER_AXIS`).
    pub counts: [u32; 3],
    /// `counts[0] × counts[1] × counts[2]` probes.
    pub probes: Vec<ProbeSh>,
}

impl IrradianceVolumeData {
    /// A volume of black probes (every probe valid).
    pub fn new(counts: [u32; 3]) -> Result<Self, RenderError> {
        let total = validate_counts(counts)?;
        Ok(Self {
            counts,
            probes: vec![ProbeSh::uniform(Vec3::ZERO); total],
        })
    }

    /// A volume whose probes all see `radiance` in every direction.
    pub fn uniform(counts: [u32; 3], radiance: Vec3) -> Result<Self, RenderError> {
        let total = validate_counts(counts)?;
        Ok(Self {
            counts,
            probes: vec![ProbeSh::uniform(radiance); total],
        })
    }

    /// Checks the counts, the probe count and that every value is finite and within the
    /// half-float range.
    pub fn validate(&self) -> Result<(), RenderError> {
        let total = validate_counts(self.counts)?;
        if self.probes.len() != total {
            return Err(RenderError::InvalidInput(format!(
                "irradiance volume of {:?} probes holds {} probes, expected {total}",
                self.counts,
                self.probes.len()
            )));
        }
        for (i, p) in self.probes.iter().enumerate() {
            let in_range = p
                .coefficients
                .iter()
                .all(|c| c.abs().max_element() <= MAX_COEFFICIENT);
            if !p.is_finite() || !in_range || !(0.0..=1.0).contains(&p.validity) {
                return Err(RenderError::InvalidInput(format!(
                    "irradiance volume probe {i} holds non-finite or out-of-range values"
                )));
            }
        }
        Ok(())
    }

    /// Number of probes.
    #[must_use]
    pub fn probe_count(&self) -> usize {
        self.probes.len()
    }

    /// Index of probe `(x, y, z)` in [`Self::probes`].
    #[must_use]
    pub fn probe_index(&self, x: u32, y: u32, z: u32) -> usize {
        let [nx, ny, _] = self.counts;
        (x + nx * (y + ny * z)) as usize
    }

    /// Position of probe `(x, y, z)` in the unit box `[-1, 1]³`.
    #[must_use]
    pub fn probe_position(counts: [u32; 3], x: u32, y: u32, z: u32) -> Vec3 {
        let axis = |i: u32, n: u32| -1.0 + (2 * i + 1) as f32 / n.max(1) as f32;
        Vec3::new(axis(x, counts[0]), axis(y, counts[1]), axis(z, counts[2]))
    }

    /// Diffuse light at `box_position` (unit-box coordinates, clamped to the probe grid)
    /// for a surface with normal `n`: plain trilinear interpolation of the probes,
    /// skipping invalid ones (the shader additionally weighs probes behind the surface
    /// down). For tools and tests; the GPU does this per pixel.
    #[must_use]
    pub fn sample(&self, box_position: Vec3, n: Vec3) -> Vec3 {
        let counts = Vec3::new(
            self.counts[0] as f32,
            self.counts[1] as f32,
            self.counts[2] as f32,
        );
        let g = ((box_position * 0.5 + 0.5) * counts - 0.5).clamp(Vec3::ZERO, counts - 1.0);
        let base = g.floor().min((counts - 2.0).max(Vec3::ZERO));
        let f = g - base;
        let mut sum = Vec3::ZERO;
        let mut weights = 0.0;
        for corner in 0..8u32 {
            let o = Vec3::new(
                (corner & 1) as f32,
                ((corner >> 1) & 1) as f32,
                ((corner >> 2) & 1) as f32,
            );
            let idx = (base + o).min(counts - 1.0);
            let w = (Vec3::ONE - f) * (Vec3::ONE - o) + f * o;
            let w = w.x * w.y * w.z;
            let probe = &self.probes[self.probe_index(idx.x as u32, idx.y as u32, idx.z as u32)];
            let w = w * probe.validity;
            sum += probe.irradiance(n) * w;
            weights += w;
        }
        if weights > 1e-6 {
            sum / weights
        } else {
            Vec3::ZERO
        }
    }

    /// Serializes the volume: an 8-byte signature, the format version, the three counts
    /// (little-endian `u32`) and per probe 13 little-endian `f32` (`c0`, `cx`, `cy`, `cz` as
    /// RGB, then the validity).
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(VOLUME_HEADER + self.probes.len() * FLOATS_PER_PROBE * 4);
        out.extend_from_slice(VOLUME_MAGIC);
        out.extend_from_slice(&VOLUME_VERSION.to_le_bytes());
        for c in self.counts {
            out.extend_from_slice(&c.to_le_bytes());
        }
        for p in &self.probes {
            for c in p.coefficients {
                for v in c.to_array() {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            out.extend_from_slice(&p.validity.to_le_bytes());
        }
        out
    }

    /// A 64-bit FNV-1a hash of [`Self::to_bytes`]: what saved surface captures
    /// ([`IrradianceSurfaceData::irradiance_hash`]) record of the bake they belong to, so a
    /// volume file replaced without them (an undone bake, a bake without surfaces) is not
    /// relit from another bake's captures.
    #[must_use]
    pub fn fingerprint(&self) -> u64 {
        fnv1a(&self.to_bytes())
    }

    /// Parses [`Self::to_bytes`] output. Wrong signatures, versions, counts, lengths and
    /// non-finite values are errors.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RenderError> {
        let invalid = |what: &str| RenderError::InvalidInput(format!("irradiance volume: {what}"));
        if bytes.len() < VOLUME_HEADER || &bytes[..8] != VOLUME_MAGIC {
            return Err(invalid("not an irradiance volume file"));
        }
        let word = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let version = word(8);
        if version != VOLUME_VERSION {
            return Err(invalid(&format!(
                "unsupported format version {version} (expected {VOLUME_VERSION})"
            )));
        }
        let counts = [word(12), word(16), word(20)];
        let total = validate_counts(counts)?;
        let expected = VOLUME_HEADER + total * FLOATS_PER_PROBE * 4;
        if bytes.len() != expected {
            return Err(invalid(&format!(
                "{} bytes for {total} probes, expected {expected}",
                bytes.len()
            )));
        }
        let float = |at: usize| {
            f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let probes = (0..total)
            .map(|i| {
                let at = VOLUME_HEADER + i * FLOATS_PER_PROBE * 4;
                let v = |k: usize| float(at + 4 * k);
                ProbeSh {
                    coefficients: [
                        Vec3::new(v(0), v(1), v(2)),
                        Vec3::new(v(3), v(4), v(5)),
                        Vec3::new(v(6), v(7), v(8)),
                        Vec3::new(v(9), v(10), v(11)),
                    ],
                    validity: v(12),
                }
            })
            .collect();
        let data = Self { counts, probes };
        data.validate()?;
        Ok(data)
    }
}

/// 64-bit FNV-1a hash.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// File signature of serialized surface captures ([`IrradianceSurfaceData::to_bytes`]).
const SURFACES_MAGIC: &[u8; 8] = b"EMBRSRF1";
/// Format version of serialized surface captures (and of the texel layout they hold).
const SURFACES_VERSION: u32 = 1;
/// Header size: magic, version, counts, face size, probe count, volume hash, transform.
const SURFACES_HEADER: usize = 8 + 4 + 12 + 4 + 4 + 8 + 64;
/// Words per texel of a surface capture.
pub(crate) const SURFACE_TEXEL_WORDS: usize = 3;
/// Smallest cube face size of a dynamic volume's surface cache.
pub(crate) const MIN_SURFACE_RESOLUTION: u32 = 4;
/// Largest serialized surface captures read (a cache this large would not fit one GPU
/// storage binding anyway).
pub const MAX_SURFACE_FILE_BYTES: u64 = 1 << 30;

/// The surface captures of a dynamic irradiance volume's probes (what each probe's six
/// cube faces show, packed as `docs/renderer.md` (*Dynamic volumes*) describes), saved
/// with its bake so the volume can relight as soon as it loads instead of capturing every
/// probe first ([`crate::Renderer::upload_irradiance_surfaces`]). A bake with
/// [`IrradianceBakeSettings::surfaces`] produces them
/// ([`crate::Renderer::take_irradiance_bake_surfaces`]).
#[derive(Clone, Debug, PartialEq)]
pub struct IrradianceSurfaceData {
    /// Probes along x, y and z of the volume.
    pub counts: [u32; 3],
    /// The volume's box when the surfaces were captured (unit box to world).
    pub transform: Mat4,
    /// Cube face size of each capture (a power of two, 4..=[`MAX_SURFACE_RESOLUTION`]).
    pub size: u32,
    /// [`IrradianceVolumeData::fingerprint`] of the bake the surfaces were captured with.
    pub irradiance_hash: u64,
    /// The captured probes' indices, strictly ascending (the probes outside geometry).
    pub probes: Vec<u32>,
    /// Per probe of `probes`, `6 × size²` texels of three words, face by face, row by row.
    /// Every word pattern is valid texel data.
    pub words: Vec<u32>,
}

impl IrradianceSurfaceData {
    /// Words one probe's captures take.
    #[must_use]
    pub fn words_per_probe(size: u32) -> usize {
        6 * (size as usize) * (size as usize) * SURFACE_TEXEL_WORDS
    }

    /// Checks the counts, the face size, the transform (finite, invertible), the probe
    /// indices (strictly ascending, inside the grid) and the word count.
    pub fn validate(&self) -> Result<(), RenderError> {
        let invalid = |what: String| RenderError::InvalidInput(format!("surface captures: {what}"));
        let total = validate_counts(self.counts)?;
        let size = self.size;
        if !size.is_power_of_two()
            || !(MIN_SURFACE_RESOLUTION..=MAX_SURFACE_RESOLUTION).contains(&size)
        {
            return Err(invalid(format!(
                "face size {size} is not a power of two within {MIN_SURFACE_RESOLUTION}..={MAX_SURFACE_RESOLUTION}"
            )));
        }
        let t = self.transform;
        if !t.is_finite() || !t.determinant().is_finite() || t.determinant().abs() < 1e-12 {
            return Err(invalid(
                "the box transform is not finite and invertible".into(),
            ));
        }
        if self.probes.len() > total
            || self.probes.windows(2).any(|w| w[0] >= w[1])
            || self.probes.last().is_some_and(|&i| i as usize >= total)
        {
            return Err(invalid(format!(
                "probe indices must be strictly ascending and below {total}"
            )));
        }
        let expected = self.probes.len() * Self::words_per_probe(size);
        if self.words.len() != expected {
            return Err(invalid(format!(
                "{} words for {} probes, expected {expected}",
                self.words.len(),
                self.probes.len()
            )));
        }
        Ok(())
    }

    /// The words of probe `index`, if it was captured.
    #[must_use]
    pub fn probe_words(&self, index: u32) -> Option<&[u32]> {
        let k = self.probes.binary_search(&index).ok()?;
        let n = Self::words_per_probe(self.size);
        self.words.get(k * n..(k + 1) * n)
    }

    /// Serializes the captures: an 8-byte signature, the format version, the counts, the
    /// face size, the probe count (little-endian `u32`), the volume hash (`u64`), the
    /// transform (16 `f32`, column by column), the probe indices and the words.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out =
            Vec::with_capacity(SURFACES_HEADER + 4 * (self.probes.len() + self.words.len()));
        out.extend_from_slice(SURFACES_MAGIC);
        out.extend_from_slice(&SURFACES_VERSION.to_le_bytes());
        for c in self.counts {
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.extend_from_slice(&self.size.to_le_bytes());
        out.extend_from_slice(&(self.probes.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.irradiance_hash.to_le_bytes());
        for v in self.transform.to_cols_array() {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for w in self.probes.iter().chain(&self.words) {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }

    /// Parses [`Self::to_bytes`] output (at most [`MAX_SURFACE_FILE_BYTES`]). Wrong
    /// signatures, versions, sizes, lengths and anything [`Self::validate`] rejects are
    /// errors.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RenderError> {
        let invalid = |what: &str| RenderError::InvalidInput(format!("surface captures: {what}"));
        if bytes.len() < SURFACES_HEADER || &bytes[..8] != SURFACES_MAGIC {
            return Err(invalid("not a surface captures file"));
        }
        if bytes.len() as u64 > MAX_SURFACE_FILE_BYTES {
            return Err(invalid(&format!(
                "{} bytes (the limit is {MAX_SURFACE_FILE_BYTES})",
                bytes.len()
            )));
        }
        let word = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let version = word(8);
        if version != SURFACES_VERSION {
            return Err(invalid(&format!(
                "unsupported format version {version} (expected {SURFACES_VERSION})"
            )));
        }
        let counts = [word(12), word(16), word(20)];
        let size = word(24);
        let probes = word(28) as usize;
        let irradiance_hash = u64::from(word(32)) | (u64::from(word(36)) << 32);
        let transform =
            Mat4::from_cols_array(&std::array::from_fn(|i| f32::from_bits(word(40 + 4 * i))));
        // Checked before anything is allocated from the header's numbers.
        let total = validate_counts(counts)?;
        if probes > total || !(MIN_SURFACE_RESOLUTION..=MAX_SURFACE_RESOLUTION).contains(&size) {
            return Err(invalid("probe count or face size out of range"));
        }
        let words = probes * Self::words_per_probe(size);
        let expected = SURFACES_HEADER + 4 * (probes + words);
        if bytes.len() != expected {
            return Err(invalid(&format!(
                "{} bytes for {probes} probes at {size}², expected {expected}",
                bytes.len()
            )));
        }
        let read = |first: usize, n: usize| -> Vec<u32> {
            bytes[first..first + 4 * n]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_le_bytes(*b))
                .collect()
        };
        let data = Self {
            counts,
            transform,
            size,
            irradiance_hash,
            probes: read(SURFACES_HEADER, probes),
            words: read(SURFACES_HEADER + 4 * probes, words),
        };
        data.validate()?;
        Ok(data)
    }
}

/// Checks a probe grid size and returns the probe count.
fn validate_counts(counts: [u32; 3]) -> Result<usize, RenderError> {
    if counts.iter().any(|&c| c == 0 || c > MAX_PROBES_PER_AXIS) {
        return Err(RenderError::InvalidInput(format!(
            "irradiance volume probe counts {counts:?} must be within 1..={MAX_PROBES_PER_AXIS}"
        )));
    }
    let total = counts.iter().map(|&c| u64::from(c)).product::<u64>();
    if total > u64::from(MAX_VOLUME_PROBES) {
        return Err(RenderError::InvalidInput(format!(
            "irradiance volume of {counts:?} has {total} probes, at most {MAX_VOLUME_PROBES} are allowed"
        )));
    }
    Ok(total as usize)
}

/// An irradiance volume of this frame.
///
/// Inside its box the volume's interpolated probes replace the sky's (and the reflection
/// probes') diffuse light, fading out over `blend_distance` outside it; overlapping
/// volumes layer by priority, then size, like reflection probes. The sky's reflections
/// inside the volume are darkened by the ratio of the probes' light to the sky's, so a
/// closed room does not reflect a bright sky.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IrradianceVolumeDesc {
    /// The probe data.
    pub volume: IrradianceVolumeHandle,
    /// Maps the unit box `[-1, 1]³` to the world (centre, rotation and half extents). The
    /// probes were baked in this box; moving it moves the probes.
    pub transform: Mat4,
    /// Distance outside the box over which the volume's light fades out (world units,
    /// `0` = hard edge). The box itself always gets the full baked light, so a box fitted
    /// to a room's interior keeps the sky off its walls.
    pub blend_distance: f32,
    /// Brightness multiplier of the baked light.
    pub intensity: f32,
    /// Higher priorities win where volumes overlap (then the smaller volume).
    pub priority: i32,
    /// Shading points are moved this far along their normal before the probes are
    /// interpolated (world units), which keeps probes behind a surface from leaking onto
    /// it.
    pub normal_bias: f32,
}

impl IrradianceVolumeDesc {
    /// The world-space bounding box of the volume (`None` for degenerate transforms).
    #[must_use]
    pub fn world_bounds(&self) -> Option<crate::Aabb> {
        box_bounds(&self.transform)
    }

    /// World half extents along the box axes.
    #[must_use]
    pub fn half_extents(&self) -> Vec3 {
        box_half_extents(&self.transform)
    }
}

/// World bounds of the unit box under `transform` (`None` for degenerate transforms).
pub(crate) fn box_bounds(transform: &Mat4) -> Option<crate::Aabb> {
    if !transform.is_finite() || transform.determinant().abs() < 1e-12 {
        return None;
    }
    Some(
        crate::Aabb {
            min: Vec3::splat(-1.0),
            max: Vec3::ONE,
        }
        .transformed(transform),
    )
}

/// Half extents of the unit box under `transform`.
pub(crate) fn box_half_extents(transform: &Mat4) -> Vec3 {
    Vec3::new(
        transform.x_axis.truncate().length(),
        transform.y_axis.truncate().length(),
        transform.z_axis.truncate().length(),
    )
}

/// Picks at most [`MAX_FRAME_VOLUMES`] volumes for a frame and returns their indices in
/// blend order, by the same rules as [`crate::effects::select_probes`].
#[must_use]
pub fn select_volumes(
    volumes: &[IrradianceVolumeDesc],
    eye: Vec3,
    visible: &dyn Fn(&crate::Aabb) -> bool,
) -> Vec<usize> {
    crate::effects::rank_boxes(
        volumes.iter().map(|v| {
            // The light reaches `blend_distance` beyond the box.
            let blend = if v.blend_distance.is_finite() {
                v.blend_distance.max(0.0)
            } else {
                0.0
            };
            let bounds = v.world_bounds().map(|b| crate::Aabb {
                min: b.min - Vec3::splat(blend),
                max: b.max + Vec3::splat(blend),
            });
            (v.priority, bounds, v.half_extents())
        }),
        eye,
        visible,
        MAX_FRAME_VOLUMES,
    )
}

/// What and how to bake into an irradiance volume
/// ([`crate::Renderer::start_irradiance_bake`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IrradianceBakeSettings {
    /// Maps the unit box `[-1, 1]³` to the world: the probes fill this box.
    pub transform: Mat4,
    /// Probes along the box's x, y and z axes.
    pub counts: [u32; 3],
    /// Light bounces: 1 is direct light bounced once; every further bounce lets light
    /// travel one more surface into a room (clamped to `1..=MAX_BAKE_BOUNCES`).
    pub bounces: u32,
    /// Cube face size of each probe capture (clamped to [`BAKE_RESOLUTION_RANGE`]).
    pub resolution: u32,
    /// Also capture the surfaces of every probe outside geometry for dynamic relights,
    /// once the bounces are done (one more batched capture per probe; see
    /// [`crate::Renderer::take_irradiance_bake_surfaces`]). Their face size is what a
    /// relight at `resolution` uses.
    pub surfaces: bool,
}

impl Default for IrradianceBakeSettings {
    fn default() -> Self {
        Self {
            transform: Mat4::IDENTITY,
            counts: [4, 2, 4],
            bounces: 2,
            resolution: 32,
            surfaces: false,
        }
    }
}

/// Largest number of probes one [`IrradianceRelightRequest`] lights per call (a pass of the
/// largest volume).
pub const MAX_RELIGHT_PROBES: u32 = MAX_VOLUME_PROBES;

/// Largest number of probes whose surfaces one [`IrradianceRelightRequest`] captures per
/// call.
pub const MAX_SURFACE_CAPTURES: u32 = 64;

/// Largest cube face size of a dynamic volume's surface cache (see
/// [`crate::Renderer::relight_irradiance_volumes`]): a request's `resolution` above it
/// captures surfaces at this size.
pub const MAX_SURFACE_RESOLUTION: u32 = 16;

/// Lights some probes of an uploaded irradiance volume again (dynamic GI, see
/// [`crate::Renderer::relight_irradiance_volumes`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IrradianceRelightRequest {
    /// The volume (its probe counts come from its upload).
    pub volume: IrradianceVolumeHandle,
    /// Maps the unit box `[-1, 1]³` to the world: where the probes are captured from
    /// (changing it captures every probe's surfaces again).
    pub transform: Mat4,
    /// Probes to light again by this call (`0..=`[`MAX_RELIGHT_PROBES`], at most one pass;
    /// a call stops early when the last pass ends), continuing the volume's fixed order
    /// where the last call stopped. Nothing is lit until every probe's surfaces are
    /// captured (see `captures`).
    pub probes: u32,
    /// Probes whose surfaces (what their six faces show, see
    /// [`crate::Renderer::relight_irradiance_volumes`]) this call captures
    /// (`0..=`[`MAX_SURFACE_CAPTURES`]): the probes not captured yet, in the volume's
    /// order, then, with `refresh`, every probe again in turn.
    pub captures: u32,
    /// Keep capturing surfaces once every probe's are (at `captures` per call), so
    /// geometry that moved shows up in later relights; without it a volume's surfaces are
    /// captured once.
    pub refresh: bool,
    /// Cube face size of the surface captures (clamped to [`BAKE_RESOLUTION_RANGE`], then
    /// to [`MAX_SURFACE_RESOLUTION`]; changing it captures every probe again).
    pub resolution: u32,
    /// Passes over the probes before their light is shown, like a bake's bounces (clamped
    /// to `1..=`[`MAX_BAKE_BOUNCES`]; changing it starts over).
    pub bounces: u32,
    /// Start over: drop the passes done so far (the lights changed since they began).
    pub restart: bool,
    /// Leave out the probes the volume's uploaded data marks as inside geometry (validity
    /// 0): right for a volume uploaded from a bake, wrong for one uploaded empty.
    pub skip_buried: bool,
}

/// What one [`IrradianceRelightRequest`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IrradianceRelightStep {
    /// Probes lit again.
    pub probes: u32,
    /// Probes in one pass over the volume (every probe, or every probe outside geometry
    /// with `skip_buried`): the order wraps around after that many.
    pub pass: u32,
    /// The last pass of the bounces ended: the volume now blends towards its new light.
    pub finished: bool,
    /// Probes whose surfaces the call captured.
    pub captures: u32,
    /// Probes of a pass whose surfaces are captured: relights start once it reaches
    /// `pass`.
    pub captured: u32,
}

/// Progress of an irradiance bake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BakeProgress {
    /// Probe captures done (over all bounces).
    pub done: u32,
    /// Probe captures of the whole bake.
    pub total: u32,
}

/// State of the renderer's irradiance bake after a step
/// ([`crate::Renderer::step_irradiance_bake`]).
#[derive(Clone, Debug, PartialEq)]
pub enum BakeStatus {
    /// No bake is running.
    Idle,
    /// Capturing probes (or waiting for the GPU to hand back the result).
    Running(BakeProgress),
    /// The bake finished: the probes, ready to save and to upload with
    /// [`crate::Renderer::create_irradiance_volume`].
    Finished(IrradianceVolumeData),
}

impl BakeProgress {
    /// Fraction done, `0..=1`.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            1.0
        } else {
            self.done as f32 / self.total as f32
        }
    }
}

/// Shape of an area light.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AreaLightShape {
    /// A `width × height` rectangle.
    #[default]
    Rectangle,
    /// An ellipse inscribed in the `width × height` rectangle (a disc when they match).
    Disc,
}

impl AreaLightShape {
    /// Shader-side identifier.
    pub(crate) fn shader_id(self) -> f32 {
        match self {
            Self::Rectangle => 0.0,
            Self::Disc => 1.0,
        }
    }
}

/// An area light of this frame: a rectangle or disc emitting from its front face (the side
/// `right × up` points to), or both faces when `two_sided`.
///
/// A light with `cast_shadows` competes with the shadowed point and spot lights for the
/// local shadow budget and atlas; its shadow is filtered with a penumbra that widens with
/// the light's size and the distance between caster and receiver (see `docs/renderer.md`).
///
/// `intensity` is the luminous intensity seen straight in front of the light (Ember
/// candela units, like a point light's), so its surface luminance is `intensity / area`: an
/// area light and a point light of the same intensity light a surface in front of them far
/// away equally, and an area light keeps its total output when it is resized.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AreaLightDesc {
    /// Centre of the light.
    pub position: Vec3,
    /// Unit vector along the light's width.
    pub right: Vec3,
    /// Unit vector along the light's height (perpendicular to `right`).
    pub up: Vec3,
    /// Full width (world units).
    pub width: f32,
    /// Full height (world units).
    pub height: f32,
    /// Rectangle or disc.
    pub shape: AreaLightShape,
    /// Linear RGB color.
    pub color: Vec3,
    /// On-axis luminous intensity (see the type docs).
    pub intensity: f32,
    /// Emits from both faces.
    pub two_sided: bool,
    /// Influence radius (world units): the light fades to zero there, like point lights.
    pub range: f32,
    /// Casts soft shadows (one atlas tile per emitting face).
    pub cast_shadows: bool,
}

impl AreaLightDesc {
    /// Unit normal of the emitting face.
    #[must_use]
    pub fn normal(&self) -> Vec3 {
        self.right.cross(self.up).normalize_or_zero()
    }

    /// Surface area of the shape.
    #[must_use]
    pub fn area(&self) -> f32 {
        let (w, h) = (self.width.max(0.0), self.height.max(0.0));
        match self.shape {
            AreaLightShape::Rectangle => w * h,
            AreaLightShape::Disc => std::f32::consts::FRAC_PI_4 * w * h,
        }
    }
}

/// Quality preset of the screen-space and volumetric effects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LightingQuality {
    /// Fastest: coarse froxels, few reflection steps.
    Low,
    /// The default balance.
    #[default]
    Medium,
    /// Fine froxels and long reflection traces for hero shots.
    High,
}

/// Most froxel columns × rows of the volumetric fog grid (160 × 90). Views that would
/// need more at their preset's tile size get larger tiles, so the fog's memory and cost
/// stop growing with the resolution: High never holds more than
/// [`LightingQuality::fog_memory_limit`] (about 42 MiB), whatever the resolution.
pub const MAX_FOG_TILES: u32 = 160 * 90;

/// Bytes per froxel: two injection volumes (this frame and the previous one) and the
/// integrated volume, each RGBA16F.
const FOG_BYTES_PER_FROXEL: u64 = 3 * 8;

impl LightingQuality {
    /// `(tile size in pixels, depth slices)` of the volumetric fog froxel grid (tiles
    /// grow on large views, see [`MAX_FOG_TILES`]).
    #[must_use]
    pub fn froxels(self) -> (u32, u32) {
        match self {
            Self::Low => (16, 32),
            Self::Medium => (16, 64),
            Self::High => (8, 128),
        }
    }

    /// The most GPU memory the volumetric fog's froxel volumes take at this quality, in
    /// bytes, at any resolution.
    #[must_use]
    pub fn fog_memory_limit(self) -> u64 {
        u64::from(MAX_FOG_TILES) * u64::from(self.froxels().1) * FOG_BYTES_PER_FROXEL
    }

    /// `(rays per pixel, march steps per ray)` of screen-space global illumination.
    #[must_use]
    pub fn gi_rays(self) -> (u32, u32) {
        match self {
            Self::Low => (2, 12),
            Self::Medium => (4, 16),
            Self::High => (8, 24),
        }
    }

    /// Ray-march steps of screen-space reflections.
    #[must_use]
    pub fn reflection_steps(self) -> u32 {
        match self {
            Self::Low => 16,
            Self::Medium => 32,
            Self::High => 64,
        }
    }

    /// All presets, lowest first.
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
}

/// Volumetric fog: participating media in a camera-aligned froxel grid, lit by the sun
/// (with its cascaded shadows: light shafts), the point and spot lights (with their atlas
/// shadows) and the ambient light (sky or irradiance volumes), integrated along every view
/// ray up to `distance`. Off by default; see `docs/renderer.md` for its cost.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VolumetricFogSettings {
    /// Enables the froxel passes.
    pub enabled: bool,
    /// Extinction coefficient at `base_height` (per world unit; 0.01 is a light haze,
    /// 0.1 a thick fog).
    pub density: f32,
    /// How fast the density falls with height above `base_height` (per world unit,
    /// 0 = uniform). Below `base_height` the density stays at `density`.
    pub height_falloff: f32,
    /// Height where the density is `density`.
    pub base_height: f32,
    /// Scattering color (single-scattering albedo, 0..1 per channel).
    pub albedo: Vec3,
    /// Henyey–Greenstein anisotropy: 0 scatters evenly, towards 1 mostly forward (bright
    /// around lights seen through the fog), negative values backwards.
    pub anisotropy: f32,
    /// Fog is computed up to this distance from the camera (world units); beyond it only
    /// the analytic fog applies.
    pub distance: f32,
    /// Scale of the sun's light scattered by the fog.
    pub sun_intensity: f32,
    /// Scale of the point and spot lights' light scattered by the fog.
    pub local_light_intensity: f32,
    /// Scale of the ambient (sky or irradiance volume) light scattered by the fog.
    pub ambient_intensity: f32,
    /// Froxel resolution.
    pub quality: LightingQuality,
    /// Blend with the previous frames (reprojected) for smooth shafts; off, every frame
    /// takes several jittered samples per froxel instead.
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
    /// Whether the effect has anything to draw.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && self.density.is_finite() && self.density > 0.0
    }
}

/// Screen-space reflections: reflection rays traced against the depth buffer, reading the
/// colour of what they hit from the previous frame. Smooth surfaces (up to
/// `max_roughness`) use them; where a ray misses (leaves the screen, goes behind an
/// object), reflection probes or the sky remain. Off by default.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenSpaceReflectionSettings {
    /// Enables the effect.
    pub enabled: bool,
    /// Ray-march steps.
    pub quality: LightingQuality,
    /// Strength of the traced reflections over the probe/sky fallback (0..1).
    pub intensity: f32,
    /// Surfaces rougher than this (perceptual roughness, 0..1) use only the fallback; the
    /// reflection fades out approaching it.
    pub max_roughness: f32,
    /// Longest reflection ray (world units).
    pub max_distance: f32,
    /// Depth a ray may pass behind a surface and still count as a hit (world units).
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

/// Screen-space global illumination: one bounce of the light on screen.
///
/// At half resolution, each pixel traces a few cosine-weighted rays against the depth
/// buffer; a ray that hits takes the colour of what it hit from the previous frame (so a
/// sunlit red wall tints the floor next to it, and moving objects bounce light too), a ray
/// that misses (leaves the screen, or the hemisphere is open within `max_distance`) takes
/// the irradiance volumes', reflection probes' or sky's diffuse light as before. The noisy
/// result is accumulated over frames (reprojected, rejected where the surface behind was
/// not visible last frame) and smoothed by an edge-aware filter, then upsampled guided by
/// depth. While on, it takes over the role of SSAO for indirect light: the rays' misses
/// are the visibility. Off by default.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenSpaceGiSettings {
    /// Enables the effect.
    pub enabled: bool,
    /// Rays per pixel and march steps (see [`LightingQuality::gi_rays`]).
    pub quality: LightingQuality,
    /// Strength of the traced light over the probe/sky light (0..1).
    pub intensity: f32,
    /// Longest ray (world units): bounce light comes from surfaces closer than this.
    pub max_distance: f32,
    /// Depth a ray may pass behind a surface and still count as a hit (world units).
    pub thickness: f32,
    /// Accumulate over frames (smooth, a little lag on fast changes); off, every frame
    /// stands alone (noisier).
    pub temporal: bool,
    /// The edge-aware smoothing passes (off shows the raw, accumulated rays).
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
    /// Whether the effect has anything to draw.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled
            && self.intensity.is_finite()
            && self.intensity > 0.0
            && self.max_distance.is_finite()
            && self.max_distance > 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssgi_defaults_off_and_reads_partial_settings() {
        let s: ScreenSpaceGiSettings = ron::from_str("(enabled: true, quality: High)").unwrap();
        assert!(s.enabled && s.is_active());
        assert_eq!(s.quality, LightingQuality::High);
        assert_eq!(s.intensity, 1.0);
        assert!(!ScreenSpaceGiSettings::default().is_active());
        let nan = ScreenSpaceGiSettings {
            enabled: true,
            intensity: f32::NAN,
            ..ScreenSpaceGiSettings::default()
        };
        assert!(!nan.is_active());
        assert_eq!(
            [
                LightingQuality::Low,
                LightingQuality::Medium,
                LightingQuality::High
            ]
            .map(LightingQuality::gi_rays),
            [(2, 12), (4, 16), (8, 24)]
        );
    }

    fn sample_surfaces() -> IrradianceSurfaceData {
        let n = IrradianceSurfaceData::words_per_probe(4);
        IrradianceSurfaceData {
            counts: [2, 3, 4],
            transform: Mat4::from_scale_rotation_translation(
                Vec3::new(4.0, 2.0, 3.0),
                glam::Quat::from_rotation_y(0.3),
                Vec3::new(1.0, -2.0, 5.0),
            ),
            size: 4,
            irradiance_hash: 0xfeed_beef_0123_4567,
            probes: vec![0, 5, 23],
            words: (0..3 * n as u32)
                .map(|i| i.wrapping_mul(2_654_435_761))
                .collect(),
        }
    }

    #[test]
    fn surface_files_round_trip_and_reject_what_does_not_fit() {
        let data = sample_surfaces();
        let bytes = data.to_bytes();
        assert_eq!(IrradianceSurfaceData::from_bytes(&bytes).unwrap(), data);
        assert_eq!(data.probe_words(5), Some(&data.words[288..576]));
        assert_eq!(data.probe_words(6), None);
        // Truncated, padded, foreign or from another version.
        assert!(IrradianceSurfaceData::from_bytes(&bytes[..bytes.len() - 4]).is_err());
        let mut longer = bytes.clone();
        longer.extend_from_slice(&[0; 4]);
        assert!(IrradianceSurfaceData::from_bytes(&longer).is_err());
        assert!(IrradianceSurfaceData::from_bytes(&sample_volume().to_bytes()).is_err());
        let mut v2 = bytes.clone();
        v2[8] = 2;
        assert!(IrradianceSurfaceData::from_bytes(&v2).is_err());
        // A header claiming a huge grid or face size is refused before allocating.
        let mut huge = bytes.clone();
        huge[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(IrradianceSurfaceData::from_bytes(&huge).is_err());
        let mut many = bytes.clone();
        many[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(IrradianceSurfaceData::from_bytes(&many).is_err());
        // Bad contents.
        let broken = [
            IrradianceSurfaceData {
                size: 12,
                ..sample_surfaces()
            },
            IrradianceSurfaceData {
                probes: vec![0, 5, 5],
                ..sample_surfaces()
            },
            IrradianceSurfaceData {
                probes: vec![0, 5, 24],
                ..sample_surfaces()
            },
            IrradianceSurfaceData {
                transform: Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0)),
                ..sample_surfaces()
            },
            IrradianceSurfaceData {
                transform: Mat4::from_translation(Vec3::NAN),
                ..sample_surfaces()
            },
            IrradianceSurfaceData {
                counts: [0, 3, 4],
                ..sample_surfaces()
            },
            IrradianceSurfaceData {
                words: vec![0; 5],
                ..sample_surfaces()
            },
        ];
        for b in &broken {
            assert!(b.validate().is_err(), "{:?}", (b.size, &b.probes, b.counts));
            assert!(IrradianceSurfaceData::from_bytes(&b.to_bytes()).is_err());
        }
    }

    #[test]
    fn fingerprints_tell_bakes_apart() {
        let a = sample_volume();
        let mut b = a.clone();
        assert_eq!(a.fingerprint(), b.fingerprint());
        b.probes[3].validity = 0.5;
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    fn sample_volume() -> IrradianceVolumeData {
        let mut data = IrradianceVolumeData::new([2, 3, 4]).unwrap();
        for (i, p) in data.probes.iter_mut().enumerate() {
            let f = i as f32;
            p.coefficients = [
                Vec3::new(f, f + 0.5, 1.0),
                Vec3::new(0.1, -0.2, 0.3),
                Vec3::splat(-f * 0.01),
                Vec3::new(1.0, 2.0, 3.0),
            ];
            p.validity = if i % 5 == 0 { 0.0 } else { 1.0 };
        }
        data
    }

    #[test]
    fn volume_bytes_round_trip() {
        let data = sample_volume();
        let bytes = data.to_bytes();
        assert_eq!(bytes.len(), VOLUME_HEADER + 24 * 13 * 4);
        assert_eq!(IrradianceVolumeData::from_bytes(&bytes).unwrap(), data);
    }

    #[test]
    fn corrupt_volume_files_are_rejected() {
        let bytes = sample_volume().to_bytes();
        assert!(IrradianceVolumeData::from_bytes(&[]).is_err());
        assert!(IrradianceVolumeData::from_bytes(b"not a volume at all, sorry").is_err());
        // Truncated and padded.
        assert!(IrradianceVolumeData::from_bytes(&bytes[..bytes.len() - 1]).is_err());
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(IrradianceVolumeData::from_bytes(&longer).is_err());
        // Future version.
        let mut version = bytes.clone();
        version[8] = 9;
        assert!(IrradianceVolumeData::from_bytes(&version).is_err());
        // Zero and huge counts.
        let mut zero = bytes.clone();
        zero[12..16].copy_from_slice(&0u32.to_le_bytes());
        assert!(IrradianceVolumeData::from_bytes(&zero).is_err());
        let mut huge = bytes.clone();
        for at in [12, 16, 20] {
            huge[at..at + 4].copy_from_slice(&64u32.to_le_bytes());
        }
        assert!(
            IrradianceVolumeData::from_bytes(&huge).is_err(),
            "262144 probes"
        );
        // NaN coefficient.
        let mut nan = bytes;
        nan[VOLUME_HEADER..VOLUME_HEADER + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(IrradianceVolumeData::from_bytes(&nan).is_err());
    }

    #[test]
    fn counts_are_validated() {
        assert!(IrradianceVolumeData::new([0, 1, 1]).is_err());
        assert!(IrradianceVolumeData::new([65, 1, 1]).is_err());
        assert!(IrradianceVolumeData::new([64, 64, 16]).is_ok());
        assert!(IrradianceVolumeData::new([64, 64, 17]).is_err());
        let mut data = IrradianceVolumeData::new([2, 2, 2]).unwrap();
        data.probes.pop();
        assert!(data.validate().is_err());
        let mut data = IrradianceVolumeData::new([1, 1, 1]).unwrap();
        data.probes[0].validity = 2.0;
        assert!(data.validate().is_err());
    }

    #[test]
    fn probe_positions_are_cell_centres() {
        assert_eq!(
            IrradianceVolumeData::probe_position([1, 2, 4], 0, 0, 0),
            Vec3::new(0.0, -0.5, -0.75)
        );
        assert_eq!(
            IrradianceVolumeData::probe_position([1, 2, 4], 0, 1, 3),
            Vec3::new(0.0, 0.5, 0.75)
        );
    }

    #[test]
    fn sh_irradiance_matches_the_lighting() {
        // Uniform radiance L: a white Lambertian surface reflects L in every direction.
        let p = ProbeSh::uniform(Vec3::splat(0.5));
        assert_eq!(p.irradiance(Vec3::Y), Vec3::splat(0.5));
        assert_eq!(p.irradiance(Vec3::NEG_X), Vec3::splat(0.5));
        // Light from above only: brighter facing up, clamped at zero facing down.
        let p = ProbeSh {
            coefficients: [Vec3::splat(0.25), Vec3::ZERO, Vec3::splat(0.5), Vec3::ZERO],
            validity: 1.0,
        };
        assert_eq!(p.irradiance(Vec3::Y), Vec3::splat(0.75));
        assert_eq!(p.irradiance(Vec3::NEG_Y), Vec3::ZERO);
    }

    #[test]
    fn sampling_interpolates_and_skips_invalid_probes() {
        let mut data = IrradianceVolumeData::new([2, 1, 1]).unwrap();
        data.probes[0] = ProbeSh::uniform(Vec3::ZERO);
        data.probes[1] = ProbeSh::uniform(Vec3::ONE);
        // Probes at x = -0.5 and 0.5; halfway in between.
        assert!((data.sample(Vec3::ZERO, Vec3::Y).x - 0.5).abs() < 1e-6);
        // Clamped beyond the outermost probes.
        assert_eq!(data.sample(Vec3::new(-1.0, 0.0, 0.0), Vec3::Y), Vec3::ZERO);
        assert_eq!(data.sample(Vec3::new(1.0, 0.0, 0.0), Vec3::Y), Vec3::ONE);
        // An invalid probe is skipped: only the valid one remains.
        data.probes[0].validity = 0.0;
        assert_eq!(data.sample(Vec3::ZERO, Vec3::Y), Vec3::ONE);
        // A single-probe volume is that probe everywhere.
        let one = IrradianceVolumeData::uniform([1, 1, 1], Vec3::splat(0.3)).unwrap();
        assert_eq!(one.sample(Vec3::splat(0.9), Vec3::X), Vec3::splat(0.3));
    }

    #[test]
    fn volumes_are_selected_like_probes() {
        let desc = |priority: i32, scale: f32, x: f32| IrradianceVolumeDesc {
            volume: IrradianceVolumeHandle {
                index: 0,
                generation: 0,
            },
            transform: Mat4::from_translation(Vec3::new(x, 0.0, 0.0))
                * Mat4::from_scale(Vec3::splat(scale)),
            blend_distance: 0.0,
            intensity: 1.0,
            priority,
            normal_bias: 0.1,
        };
        let volumes = [
            desc(0, 10.0, 0.0),
            desc(0, 1.0, 0.0),
            desc(5, 4.0, 100.0),
            desc(0, 1.0, 1000.0),
            desc(0, 1.0, 2000.0),
            desc(0, 1.0, 3000.0),
        ];
        let picked = select_volumes(&volumes, Vec3::ZERO, &|_| true);
        assert_eq!(picked.len(), MAX_FRAME_VOLUMES);
        // The nearest four are kept (the far ones at x = 2000 and 3000 drop out), then
        // layered by priority and smaller box first.
        assert_eq!(picked, vec![2, 1, 3, 0]);
        let none = select_volumes(&volumes, Vec3::ZERO, &|_| false);
        assert!(none.is_empty());
    }

    #[test]
    fn area_light_geometry() {
        let light = AreaLightDesc {
            position: Vec3::ZERO,
            right: Vec3::X,
            up: Vec3::Y,
            width: 2.0,
            height: 1.0,
            shape: AreaLightShape::Rectangle,
            color: Vec3::ONE,
            intensity: 1.0,
            two_sided: false,
            range: 10.0,
            cast_shadows: false,
        };
        assert_eq!(light.normal(), Vec3::Z);
        assert_eq!(light.area(), 2.0);
        let disc = AreaLightDesc {
            shape: AreaLightShape::Disc,
            ..light
        };
        assert!((disc.area() - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
    }

    #[test]
    fn settings_serde_defaults() {
        let fog: VolumetricFogSettings = ron::from_str("(enabled: true)").unwrap();
        assert!(fog.enabled && fog.is_active());
        assert_eq!(fog.density, VolumetricFogSettings::default().density);
        let ssr: ScreenSpaceReflectionSettings = ron::from_str("(quality: High)").unwrap();
        assert_eq!(ssr.quality, LightingQuality::High);
        assert!(!ssr.enabled);
        assert!(
            !VolumetricFogSettings {
                enabled: true,
                density: f32::NAN,
                ..VolumetricFogSettings::default()
            }
            .is_active()
        );
        assert_eq!(LightingQuality::High.froxels(), (8, 128));
        assert_eq!(LightingQuality::Low.reflection_steps(), 16);
    }
}

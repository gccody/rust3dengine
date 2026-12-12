//! Baked lightmaps: indirect light stored per texel of static surfaces.
//!
//! Irradiance volumes hold smooth light between probes metres apart; a lightmap holds it
//! per surface texel (eight per metre by default), so contact shading, the dark side of a
//! pillar, light under a table and the colour a red wall throws on a white floor survive.
//! This module is the engine-agnostic part:
//!
//! * [`uv`]: second UV set (charts) and atlas packing;
//! * [`trace`]: ray casts against the static triangles;
//! * [`sources`]: lights (profiles, cookies, area lights), cut-outs and levels of detail
//!   as the bake reads them;
//! * [`bake`]: the CPU path tracer, denoiser and dilation;
//! * [`LightmapData`]: the result and its file format (`.lightmap`).
//!
//! The renderer side ([`crate::Renderer::set_lightmaps`]) uploads a bake: each lightmapped
//! mesh is drawn from its own copy (vertices split along chart seams) and samples its page
//! by its lightmap UVs (see `sample_lightmap` in `mesh.wgsl`). Hosts pick the meshes, lights
//! and sky (`ember-runtime`'s `lightmaps` module) and store the file.

pub mod bake;
pub mod sources;
pub mod trace;
pub mod uv;

use glam::Vec3;
use thiserror::Error;

pub use bake::{
    BakeControl, BakeMesh, LightmapBakeInput, LightmapBakeSettings, SkyMap, bake_lightmaps,
};
pub use sources::{
    AlphaMask, BakeAreaLight, BakeLight, BakeLod, BakeProfile, CookieImage, SpotCookie,
    SunCookieMap,
};

use crate::MeshData;
use crate::mesh::Vertex;

/// Why a bake or a lightmap file failed.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LightmapError {
    /// The bake was cancelled.
    #[error("the lightmap bake was cancelled")]
    Cancelled,
    /// Input or file data is malformed.
    #[error("{0}")]
    Invalid(String),
    /// The atlas would be too large.
    #[error("the lightmaps would be too large: {0}")]
    TooLarge(String),
}

/// One page of baked light: `page_size²` texels, rows top to bottom.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LightmapPage {
    /// Irradiance / π per texel, packed as RGB9E5 ([`encode_rgb9e5`]).
    pub irradiance: Vec<u32>,
    /// Luminance-weighted mean light direction per texel, packed as RGBA8
    /// ([`encode_direction`]).
    pub direction: Vec<u32>,
}

/// One lightmapped mesh of a bake.
#[derive(Clone, Debug, PartialEq)]
pub struct LightmapMesh {
    /// The host's identity of the mesh ([`BakeMesh::id`]).
    pub id: u64,
    /// The host's fingerprint of what was baked ([`BakeMesh::key`]); a different key now
    /// means the object moved or changed and its lightmap is stale.
    pub key: u64,
    /// The page its texels are on.
    pub page: u32,
    /// Index count of the source mesh (a cheap check that the mesh is still the same).
    pub source_index_count: u32,
    /// The mesh to draw instead of the source (object space): the source's vertices
    /// copied where charts meet, so each copy has one lightmap UV.
    pub mesh: MeshData,
    /// Lightmap UV of each vertex of [`Self::mesh`] (page coordinates, `[0, 1]`).
    pub uvs: Vec<[f32; 2]>,
    /// Texels its charts cover.
    pub texels: u32,
}

/// A finished bake (see the module docs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LightmapData {
    /// Width and height of every page.
    pub page_size: u32,
    /// The pages.
    pub pages: Vec<LightmapPage>,
    /// The lightmapped meshes.
    pub meshes: Vec<LightmapMesh>,
}

/// File signature of [`LightmapData::to_bytes`].
const MAGIC: &[u8; 8] = b"EMBRLMAP";
/// Format version.
const VERSION: u32 = 1;
/// Floats per serialized vertex (position, normal, uv, tangent, color).
const VERTEX_FLOATS: usize = 16;

impl LightmapData {
    /// Texels of all pages.
    #[must_use]
    pub fn texel_count(&self) -> u64 {
        self.pages.len() as u64 * u64::from(self.page_size) * u64::from(self.page_size)
    }

    /// Checks page sizes, page references, mesh indices and that every value is finite.
    ///
    /// # Errors
    /// The first problem found.
    pub fn validate(&self) -> Result<(), LightmapError> {
        let invalid = |m: String| Err(LightmapError::Invalid(format!("lightmap: {m}")));
        if self.page_size == 0 || self.page_size > bake::MAX_PAGE_SIZE {
            return invalid(format!("page size {} out of range", self.page_size));
        }
        if self.texel_count() > bake::MAX_TEXELS {
            return invalid(format!("{} pages are too many", self.pages.len()));
        }
        let texels = (self.page_size as usize).pow(2);
        for (i, p) in self.pages.iter().enumerate() {
            if p.irradiance.len() != texels || p.direction.len() != texels {
                return invalid(format!("page {i} has the wrong number of texels"));
            }
        }
        for (i, m) in self.meshes.iter().enumerate() {
            if m.page as usize >= self.pages.len() {
                return invalid(format!(
                    "mesh {i} names page {} of {}",
                    m.page,
                    self.pages.len()
                ));
            }
            if m.uvs.len() != m.mesh.vertices.len() {
                return invalid(format!(
                    "mesh {i} has {} UVs for {} vertices",
                    m.uvs.len(),
                    m.mesh.vertices.len()
                ));
            }
            if m.uvs.iter().flatten().any(|v| !v.is_finite()) {
                return invalid(format!("mesh {i} has a non-finite UV"));
            }
            m.mesh
                .validate()
                .map_err(|e| LightmapError::Invalid(format!("lightmap: mesh {i}: {e}")))?;
        }
        Ok(())
    }

    /// Serializes the bake: signature, version, page size, page and mesh counts, the pages
    /// (irradiance words, then direction words) and per mesh its id, key, page, source
    /// index count, texel count, vertex and index counts, vertices (16 floats), indices and
    /// UVs, all little-endian.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(24 + self.texel_count() as usize * 8);
        out.extend_from_slice(MAGIC);
        let word = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
        word(&mut out, VERSION);
        word(&mut out, self.page_size);
        word(&mut out, self.pages.len() as u32);
        word(&mut out, self.meshes.len() as u32);
        for p in &self.pages {
            for &v in p.irradiance.iter().chain(&p.direction) {
                word(&mut out, v);
            }
        }
        for m in &self.meshes {
            out.extend_from_slice(&m.id.to_le_bytes());
            out.extend_from_slice(&m.key.to_le_bytes());
            for v in [
                m.page,
                m.source_index_count,
                m.texels,
                m.mesh.vertices.len() as u32,
                m.mesh.indices.len() as u32,
            ] {
                word(&mut out, v);
            }
            for v in &m.mesh.vertices {
                let floats = v
                    .position
                    .iter()
                    .chain(&v.normal)
                    .chain(&v.uv)
                    .chain(&v.tangent)
                    .chain(&v.color);
                for f in floats {
                    out.extend_from_slice(&f.to_le_bytes());
                }
            }
            for &i in &m.mesh.indices {
                word(&mut out, i);
            }
            for uv in &m.uvs {
                for f in uv {
                    out.extend_from_slice(&f.to_le_bytes());
                }
            }
        }
        out
    }

    /// Parses [`Self::to_bytes`] output and [validates](Self::validate) it.
    ///
    /// # Errors
    /// A wrong signature or version, truncated data, or invalid contents.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, LightmapError> {
        let mut r = Reader { bytes, at: 0 };
        if r.take(8)? != MAGIC {
            return Err(LightmapError::Invalid("not a lightmap file".into()));
        }
        let version = r.u32()?;
        if version != VERSION {
            return Err(LightmapError::Invalid(format!(
                "unsupported lightmap format version {version} (expected {VERSION})"
            )));
        }
        let page_size = r.u32()?;
        let page_count = r.u32()? as usize;
        let mesh_count = r.u32()? as usize;
        if page_size == 0 || page_size > bake::MAX_PAGE_SIZE {
            return Err(LightmapError::Invalid(format!(
                "lightmap: page size {page_size} out of range"
            )));
        }
        let texels = (page_size as usize).pow(2);
        // Every count is checked against the bytes left before allocating.
        r.need(page_count.saturating_mul(texels).saturating_mul(8))?;
        let mut pages = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            let irradiance = r.words(texels)?;
            let direction = r.words(texels)?;
            pages.push(LightmapPage {
                irradiance,
                direction,
            });
        }
        r.need(mesh_count.saturating_mul(36))?;
        let mut meshes = Vec::with_capacity(mesh_count);
        for _ in 0..mesh_count {
            let id = r.u64()?;
            let key = r.u64()?;
            let page = r.u32()?;
            let source_index_count = r.u32()?;
            let texel_count = r.u32()?;
            let vertex_count = r.u32()? as usize;
            let index_count = r.u32()? as usize;
            r.need(
                vertex_count
                    .saturating_mul(VERTEX_FLOATS * 4 + 8)
                    .saturating_add(index_count.saturating_mul(4)),
            )?;
            let mut vertices = Vec::with_capacity(vertex_count);
            for _ in 0..vertex_count {
                let f: Vec<f32> = r
                    .words(VERTEX_FLOATS)?
                    .into_iter()
                    .map(f32::from_bits)
                    .collect();
                vertices.push(Vertex {
                    position: [f[0], f[1], f[2]],
                    normal: [f[3], f[4], f[5]],
                    uv: [f[6], f[7]],
                    tangent: [f[8], f[9], f[10], f[11]],
                    color: [f[12], f[13], f[14], f[15]],
                });
            }
            let indices = r.words(index_count)?;
            let uvs = r
                .words(vertex_count * 2)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|w| [f32::from_bits(w[0]), f32::from_bits(w[1])])
                .collect();
            meshes.push(LightmapMesh {
                id,
                key,
                page,
                source_index_count,
                mesh: MeshData {
                    vertices,
                    indices,
                    skin: None,
                    morph_targets: Vec::new(),
                },
                uvs,
                texels: texel_count,
            });
        }
        if r.at != bytes.len() {
            return Err(LightmapError::Invalid(format!(
                "lightmap: {} unexpected trailing bytes",
                bytes.len() - r.at
            )));
        }
        let data = Self {
            page_size,
            pages,
            meshes,
        };
        data.validate()?;
        Ok(data)
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn need(&self, n: usize) -> Result<(), LightmapError> {
        if self.bytes.len() - self.at < n {
            Err(LightmapError::Invalid(
                "lightmap: the file is truncated".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn take(&mut self, n: usize) -> Result<&[u8], LightmapError> {
        self.need(n)?;
        let s = &self.bytes[self.at..self.at + n];
        self.at += n;
        Ok(s)
    }

    fn u32(&mut self) -> Result<u32, LightmapError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, LightmapError> {
        let lo = u64::from(self.u32()?);
        let hi = u64::from(self.u32()?);
        Ok(lo | (hi << 32))
    }

    fn words(&mut self, n: usize) -> Result<Vec<u32>, LightmapError> {
        let b = self
            .take(n.checked_mul(4).ok_or_else(|| {
                LightmapError::Invalid("lightmap: the file is truncated".into())
            })?)?;
        Ok(b.as_chunks::<4>()
            .0
            .iter()
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect())
    }
}

/// Packs a non-negative colour into the shared-exponent RGB9E5 format (9-bit mantissas,
/// 5-bit exponent, bias 15), as `Rgb9e5Ufloat` stores it. Negative and non-finite channels
/// become 0; values above the format's maximum (65408) clamp to it.
#[must_use]
pub fn encode_rgb9e5(c: Vec3) -> u32 {
    const MAX: f32 = 65_408.0;
    let c = Vec3::from_array(c.to_array().map(|v| {
        if v.is_finite() {
            v.clamp(0.0, MAX)
        } else {
            0.0
        }
    }));
    let max = c.max_element();
    if max <= 0.0 {
        return 0;
    }
    let mut exp = (max.log2().floor() as i32).max(-16) + 1 + 15;
    let mut scale = 2f32.powi(exp - 15 - 9);
    if (max / scale).round() >= 512.0 {
        exp += 1;
        scale *= 2.0;
    }
    let exp = exp.clamp(0, 31) as u32;
    let m = |v: f32| ((v / scale).round() as u32).min(511);
    m(c.x) | (m(c.y) << 9) | (m(c.z) << 18) | (exp << 27)
}

/// Unpacks [`encode_rgb9e5`].
#[must_use]
pub fn decode_rgb9e5(v: u32) -> Vec3 {
    let scale = 2f32.powi((v >> 27) as i32 - 15 - 9);
    Vec3::new(
        (v & 0x1ff) as f32,
        ((v >> 9) & 0x1ff) as f32,
        ((v >> 18) & 0x1ff) as f32,
    ) * scale
}

/// Packs a direction of length at most 1 into RGBA8 (`xyz × 0.5 + 0.5`, alpha 255).
#[must_use]
pub fn encode_direction(d: Vec3) -> u32 {
    let d = if d.is_finite() {
        d.clamp_length_max(1.0)
    } else {
        Vec3::ZERO
    };
    let b = |v: f32| ((v * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u32;
    b(d.x) | (b(d.y) << 8) | (b(d.z) << 16) | (255 << 24)
}

/// Unpacks [`encode_direction`].
#[must_use]
pub fn decode_direction(v: u32) -> Vec3 {
    let f = |s: u32| ((v >> s) & 0xff) as f32 / 255.0 * 2.0 - 1.0;
    Vec3::new(f(0), f(8), f(16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb9e5_round_trips_within_its_precision() {
        for c in [
            Vec3::new(1.0, 0.5, 0.25),
            Vec3::new(1000.0, 3.0, 0.0),
            Vec3::splat(1e-4),
            Vec3::new(0.0, 0.0, 65_000.0),
        ] {
            let d = decode_rgb9e5(encode_rgb9e5(c));
            let tolerance = c.max_element() / 256.0;
            assert!((d - c).abs().max_element() <= tolerance, "{c} -> {d}");
        }
        assert_eq!(encode_rgb9e5(Vec3::new(-1.0, f32::NAN, 0.0)), 0);
        assert_eq!(decode_rgb9e5(0), Vec3::ZERO);
    }

    #[test]
    fn directions_round_trip() {
        let d = Vec3::new(0.3, -0.6, 0.2);
        assert!((decode_direction(encode_direction(d)) - d).length() < 0.01);
    }

    fn sample() -> LightmapData {
        let mesh = MeshData::cube(1.0);
        LightmapData {
            page_size: 4,
            pages: vec![LightmapPage {
                irradiance: (0..16).collect(),
                direction: (100..116).collect(),
            }],
            meshes: vec![LightmapMesh {
                id: u64::MAX - 3,
                key: 0x1234_5678_9abc,
                page: 0,
                source_index_count: 36,
                uvs: vec![[0.25, 0.5]; mesh.vertices.len()],
                mesh,
                texels: 12,
            }],
        }
    }

    #[test]
    fn files_round_trip_and_reject_damage() {
        let data = sample();
        let bytes = data.to_bytes();
        assert_eq!(LightmapData::from_bytes(&bytes).unwrap(), data);
        assert!(LightmapData::from_bytes(&bytes[..bytes.len() - 1]).is_err());
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(LightmapData::from_bytes(&extra).is_err());
        let mut wrong = bytes.clone();
        wrong[0] = b'X';
        assert!(LightmapData::from_bytes(&wrong).is_err());
        // A huge declared page count fails before allocating.
        let mut huge = bytes.clone();
        huge[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(LightmapData::from_bytes(&huge).is_err());
        // A mesh naming a missing page.
        let mut bad = data;
        bad.meshes[0].page = 3;
        assert!(LightmapData::from_bytes(&bad.to_bytes()).is_err());
    }
}

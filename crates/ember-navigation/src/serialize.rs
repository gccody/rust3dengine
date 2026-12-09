//! Binary serialisation of baked navmeshes (`*.navmesh` assets).
//!
//! The format is little-endian, versioned and ends with an FNV-1a checksum of everything
//! before it. Baked files are project assets that may be damaged, truncated or crafted, so
//! the decoder treats them as untrusted: every count is checked against the bytes that
//! remain *before* anything is allocated, every index and float is validated, the
//! settings must pass [`BakeConfig::validate`], and any problem is a [`DecodeError`] — the
//! decoder never panics. Encoding is deterministic (tiles in grid order), so the same mesh
//! always produces the same bytes. Off-mesh links are not stored: they belong to the scene
//! and are attached at load time.
//!
//! Versions: 1 had no agent type; 2 adds the mesh's [`NavMesh::agent_type`] after the
//! version. Version 1 files still decode (as agent type 0), so assets baked before
//! agent types keep loading.

use glam::Vec3;

use crate::config::{BakeConfig, MAX_AREAS, MAX_VERTS_PER_POLY};
use crate::error::DecodeError;
use crate::geometry::Fnv;
use crate::navmesh::{MAX_TILES, NavMesh, NavMeshParams, NavPoly, NavTile, tile_is_consistent};

/// The version written by [`encode`]; [`decode`] reads it and every older version.
pub const FORMAT_VERSION: u32 = 2;

/// The oldest version [`decode`] reads.
const MIN_FORMAT_VERSION: u32 = 1;

/// Largest navmesh file [`decode`] accepts (256 MiB).
pub const MAX_ENCODED_BYTES: usize = 256 * 1024 * 1024;

const MAGIC: &[u8; 8] = b"EMBNAVMS";
const POLY_BYTES: usize = 2 + 2 * MAX_VERTS_PER_POLY * 2 + 4 + 2 + 4 + 2;

struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn vec3(&mut self, v: Vec3) {
        self.f32(v.x);
        self.f32(v.y);
        self.f32(v.z);
    }
}

/// Encodes a navmesh (see the module docs).
pub fn encode(mesh: &NavMesh) -> Vec<u8> {
    let mut w = Writer(Vec::new());
    w.0.extend_from_slice(MAGIC);
    w.u32(FORMAT_VERSION);
    w.u32(mesh.agent_type());
    let c = mesh.config();
    for f in [
        c.agent_radius,
        c.agent_height,
        c.max_slope_degrees,
        c.step_height,
        c.cell_size,
        c.cell_height,
        c.min_region_area,
        c.merge_region_area,
        c.max_edge_length,
        c.max_edge_error,
        c.detail_sample_distance,
        c.detail_max_error,
    ] {
        w.f32(f);
    }
    w.u32(c.tile_size);
    w.u64(c.max_cells);
    w.u32(c.max_spans_per_tile);
    w.u32(c.max_triangles);
    w.u64(mesh.fingerprint());
    let p = mesh.params();
    w.vec3(p.origin);
    w.f32(p.tile_world_size);
    w.u32(p.tiles_x);
    w.u32(p.tiles_z);
    for &cost in mesh.area_costs() {
        w.f32(cost);
    }
    let tiles: Vec<&NavTile> = mesh.tiles().collect();
    w.u32(tiles.len() as u32);
    for t in tiles {
        w.u32(t.tx);
        w.u32(t.tz);
        w.u32(t.verts.len() as u32);
        for &v in &t.verts {
            w.vec3(v);
        }
        w.u32(t.polys.len() as u32);
        for p in &t.polys {
            w.u8(p.nverts);
            w.u8(p.area);
            for &v in &p.verts {
                w.u16(v);
            }
            for &n in &p.neis {
                w.u16(n);
            }
            w.u32(p.detail_vert_base);
            w.u16(p.detail_vert_count);
            w.u32(p.detail_tri_base);
            w.u16(p.detail_tri_count);
        }
        w.u32(t.detail_verts.len() as u32);
        for &v in &t.detail_verts {
            w.vec3(v);
        }
        w.u32(t.detail_tris.len() as u32);
        for tri in &t.detail_tris {
            w.0.extend_from_slice(tri);
        }
    }
    let mut h = Fnv::new();
    h.bytes(&w.0);
    let sum = h.finish();
    w.u64(sum);
    w.0
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], DecodeError> {
        let end = self.pos.checked_add(n).ok_or(DecodeError::Truncated)?;
        let s = self.b.get(self.pos..end).ok_or(DecodeError::Truncated)?;
        self.pos = end;
        Ok(s)
    }
    fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.pos)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        let s = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(u64::from_le_bytes(a))
    }
    fn f32(&mut self) -> Result<f32, DecodeError> {
        let v = f32::from_bits(self.u32()?);
        if v.is_finite() {
            Ok(v)
        } else {
            Err(DecodeError::Invalid("non-finite number".into()))
        }
    }
    fn vec3(&mut self) -> Result<Vec3, DecodeError> {
        Ok(Vec3::new(self.f32()?, self.f32()?, self.f32()?))
    }
    /// Reads a count of elements of `size` bytes, checking that they can fit in what
    /// remains (so a corrupt count never triggers a huge allocation).
    fn count(&mut self, size: usize, what: &str) -> Result<usize, DecodeError> {
        let n = self.u32()? as usize;
        if n.checked_mul(size)
            .is_none_or(|bytes| bytes > self.remaining())
        {
            return Err(DecodeError::Invalid(format!(
                "{what} count {n} exceeds the data"
            )));
        }
        Ok(n)
    }
}

/// Decodes and validates a navmesh (see the module docs).
pub fn decode(bytes: &[u8]) -> Result<NavMesh, DecodeError> {
    if bytes.len() > MAX_ENCODED_BYTES {
        return Err(DecodeError::Invalid(format!(
            "{} bytes exceed the {MAX_ENCODED_BYTES}-byte limit",
            bytes.len()
        )));
    }
    if bytes.len() < MAGIC.len() || &bytes[..MAGIC.len()] != MAGIC {
        return Err(DecodeError::BadMagic);
    }
    if bytes.len() < MAGIC.len() + 4 + 8 {
        return Err(DecodeError::Truncated);
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if !(MIN_FORMAT_VERSION..=FORMAT_VERSION).contains(&version) {
        return Err(DecodeError::UnsupportedVersion(version, FORMAT_VERSION));
    }
    let (body, sum) = bytes.split_at(bytes.len() - 8);
    let mut h = Fnv::new();
    h.bytes(body);
    let mut s = [0u8; 8];
    s.copy_from_slice(sum);
    if h.finish() != u64::from_le_bytes(s) {
        return Err(DecodeError::Checksum);
    }
    let mut r = Reader { b: body, pos: 12 };
    let agent_type = if version >= 2 { r.u32()? } else { 0 };
    let mut f = [0.0f32; 12];
    for v in &mut f {
        *v = r.f32()?;
    }
    let config = BakeConfig {
        agent_radius: f[0],
        agent_height: f[1],
        max_slope_degrees: f[2],
        step_height: f[3],
        cell_size: f[4],
        cell_height: f[5],
        min_region_area: f[6],
        merge_region_area: f[7],
        max_edge_length: f[8],
        max_edge_error: f[9],
        detail_sample_distance: f[10],
        detail_max_error: f[11],
        tile_size: r.u32()?,
        max_cells: r.u64()?,
        max_spans_per_tile: r.u32()?,
        max_triangles: r.u32()?,
    };
    config
        .validate()
        .map_err(|e| DecodeError::Invalid(e.to_string()))?;
    let fingerprint = r.u64()?;
    let params = NavMeshParams {
        origin: r.vec3()?,
        tile_world_size: r.f32()?,
        tiles_x: r.u32()?,
        tiles_z: r.u32()?,
    };
    if params.tile_world_size <= 0.0
        || params.tiles_x == 0
        || params.tiles_z == 0
        || u64::from(params.tiles_x) * u64::from(params.tiles_z) > u64::from(MAX_TILES)
    {
        return Err(DecodeError::Invalid("bad tile grid".into()));
    }
    let mut costs = [1.0f32; MAX_AREAS];
    for c in &mut costs {
        *c = r.f32()?;
        if *c < 0.0 {
            return Err(DecodeError::Invalid("negative area cost".into()));
        }
    }
    let ntiles = r.count(8, "tile")?;
    if ntiles as u64 > u64::from(params.tiles_x) * u64::from(params.tiles_z) {
        return Err(DecodeError::Invalid("more tiles than grid cells".into()));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut tiles = Vec::with_capacity(ntiles);
    for _ in 0..ntiles {
        let tx = r.u32()?;
        let tz = r.u32()?;
        if tx >= params.tiles_x || tz >= params.tiles_z || !seen.insert((tx, tz)) {
            return Err(DecodeError::Invalid(format!(
                "bad or duplicate tile ({tx}, {tz})"
            )));
        }
        let nv = r.count(12, "vertex")?;
        let mut verts = Vec::with_capacity(nv);
        for _ in 0..nv {
            verts.push(r.vec3()?);
        }
        let np = r.count(POLY_BYTES, "polygon")?;
        let mut polys = Vec::with_capacity(np);
        for _ in 0..np {
            let nverts = r.u8()?;
            let area = r.u8()?;
            let mut pv = [0u16; MAX_VERTS_PER_POLY];
            for v in &mut pv {
                *v = r.u16()?;
            }
            let mut neis = [0u16; MAX_VERTS_PER_POLY];
            for n in &mut neis {
                *n = r.u16()?;
            }
            polys.push(NavPoly {
                verts: pv,
                neis,
                nverts,
                area,
                detail_vert_base: r.u32()?,
                detail_vert_count: r.u16()?,
                detail_tri_base: r.u32()?,
                detail_tri_count: r.u16()?,
            });
        }
        let ndv = r.count(12, "detail vertex")?;
        let mut detail_verts = Vec::with_capacity(ndv);
        for _ in 0..ndv {
            detail_verts.push(r.vec3()?);
        }
        let ndt = r.count(3, "detail triangle")?;
        let mut detail_tris = Vec::with_capacity(ndt);
        for _ in 0..ndt {
            let s = r.take(3)?;
            detail_tris.push([s[0], s[1], s[2]]);
        }
        let tile = NavTile {
            tx,
            tz,
            verts,
            polys,
            detail_verts,
            detail_tris,
        };
        if tile.polys.is_empty() || !tile_is_consistent(&tile) {
            return Err(DecodeError::Invalid(format!(
                "tile ({tx}, {tz}) is inconsistent"
            )));
        }
        tiles.push(tile);
    }
    if r.remaining() != 0 {
        return Err(DecodeError::Invalid("trailing bytes".into()));
    }
    let mut mesh = NavMesh::new(params, config, fingerprint);
    mesh.set_agent_type(agent_type);
    mesh.set_area_costs(costs);
    if mesh.set_tiles(tiles) != 0 {
        return Err(DecodeError::Invalid("tiles could not be installed".into()));
    }
    Ok(mesh)
}

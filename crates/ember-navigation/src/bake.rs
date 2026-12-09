//! Tiled baking: the world is cut into square tiles that are baked independently (in
//! parallel) and stitched together by the [`NavMesh`].
//!
//! Each tile is rasterised with a border of padding cells taken from its neighbours, so
//! erosion and ledge detection near the tile edge see the real neighbourhood and the
//! polygons of adjacent tiles meet exactly on the tile line. Because tiles are
//! independent, a local change (a carving obstacle moving, a door closing) only rebakes
//! the tiles it touches, and the result of baking a tile depends only on the input, never
//! on the order or thread it was baked on, so bakes are deterministic byte for byte.

use std::time::Instant;

use glam::Vec3;

use crate::compact::CompactHeightfield;
use crate::config::{AREA_NONE, BakeConfig, Derived, MAX_AREAS};
use crate::contour::build_contours;
use crate::detail::DetailContext;
use crate::error::BakeError;
use crate::geometry::{Aabb, InputGeometry, Obstacle};
use crate::heightfield::Heightfield;
use crate::navmesh::{MAX_TILES, NavMesh, NavMeshParams, NavPoly, NavTile};
use crate::polymesh::build_poly_mesh;

/// Statistics of a bake.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BakeStats {
    /// Tiles in the grid.
    pub grid_tiles: usize,
    /// Tiles that produced polygons.
    pub tiles: usize,
    /// Polygons.
    pub polys: usize,
    /// Polygon vertices.
    pub verts: usize,
    /// Detail triangles.
    pub detail_tris: usize,
    /// Input triangles.
    pub input_triangles: usize,
    /// Wall-clock time of the bake in milliseconds.
    pub millis: f64,
    /// Non-fatal problems (degenerate contours, ...).
    pub warnings: Vec<String>,
}

/// The tile grid of a bake.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileGrid {
    /// Minimum corner of the grid (y = base of every tile).
    pub origin: Vec3,
    /// Top of the geometry.
    pub max_y: f32,
    /// Tile columns.
    pub tiles_x: u32,
    /// Tile rows.
    pub tiles_z: u32,
}

/// Bakes tiles from one input geometry; keeps the geometry so tiles can be rebaked
/// (e.g. for carving obstacles) without collecting the scene again.
#[derive(Clone, Debug)]
pub struct NavMeshBuilder {
    config: BakeConfig,
    derived: Derived,
    geometry: InputGeometry,
    grid: TileGrid,
    /// Triangles overlapping each tile (with its border), by tile index.
    tile_tris: Vec<Vec<u32>>,
    fingerprint: u64,
    /// User bounds: walkable spans outside them are removed.
    clip: Option<Aabb>,
}

impl NavMeshBuilder {
    /// Validates the settings and geometry and prepares the tile grid. `bounds` limits the
    /// bake to a box (geometry outside it is ignored).
    pub fn new(
        config: BakeConfig,
        geometry: InputGeometry,
        bounds: Option<Aabb>,
    ) -> Result<Self, BakeError> {
        let derived = config.validate()?;
        geometry.validate(config.max_triangles)?;
        if geometry.triangles.is_empty() || !geometry.has_walkable_area() {
            return Err(BakeError::NoGeometry);
        }
        let mut b = geometry.bounds();
        if let Some(limit) = bounds {
            if !(limit.min.is_finite() && limit.max.is_finite()) || limit.is_empty() {
                return Err(BakeError::InvalidConfig(
                    "bake bounds must be finite and non-empty".into(),
                ));
            }
            b.min = b.min.max(limit.min);
            b.max = b.max.min(limit.max);
        }
        if b.is_empty() {
            return Err(BakeError::NoGeometry);
        }
        let cs = derived.cs;
        let ts = derived.tile_size as f32 * cs;
        let tiles_x = (((b.max.x - b.min.x) / ts).ceil() as u64).max(1);
        let tiles_z = (((b.max.z - b.min.z) / ts).ceil() as u64).max(1);
        let cells = tiles_x * tiles_z * (derived.tile_size as u64).pow(2);
        if cells > config.max_cells || tiles_x * tiles_z > u64::from(MAX_TILES) {
            return Err(BakeError::TooManyCells {
                cells,
                limit: config.max_cells,
            });
        }
        let height = b.max.y - b.min.y;
        if height / derived.ch > 65_000.0 {
            return Err(BakeError::TooTall {
                height,
                cell_height: derived.ch,
            });
        }
        let grid = TileGrid {
            origin: b.min,
            max_y: b.max.y,
            tiles_x: tiles_x as u32,
            tiles_z: tiles_z as u32,
        };
        let mut builder = Self {
            fingerprint: geometry.fingerprint() ^ config_fingerprint(&config, bounds),
            config,
            derived,
            geometry,
            grid,
            tile_tris: Vec::new(),
            clip: bounds.map(|_| b),
        };
        builder.bin_triangles();
        Ok(builder)
    }

    fn bin_triangles(&mut self) {
        let n = (self.grid.tiles_x * self.grid.tiles_z) as usize;
        let mut bins: Vec<Vec<u32>> = vec![Vec::new(); n];
        let pad = self.derived.border as f32 * self.derived.cs;
        let ts = self.tile_world_size();
        let o = self.grid.origin;
        for (ti, t) in self.geometry.triangles.iter().enumerate() {
            let v = t.map(|i| self.geometry.vertices[i as usize]);
            let mn = v[0].min(v[1]).min(v[2]);
            let mx = v[0].max(v[1]).max(v[2]);
            if mx.y < o.y || mn.y > self.grid.max_y {
                continue;
            }
            let cell = |x: f32, origin: f32| ((x - origin) / ts).floor() as i64;
            let x0 = cell(mn.x - pad, o.x).max(0);
            let x1 = cell(mx.x + pad, o.x).min(i64::from(self.grid.tiles_x) - 1);
            let z0 = cell(mn.z - pad, o.z).max(0);
            let z1 = cell(mx.z + pad, o.z).min(i64::from(self.grid.tiles_z) - 1);
            for z in z0..=z1 {
                for x in x0..=x1 {
                    bins[(z as u32 * self.grid.tiles_x + x as u32) as usize].push(ti as u32);
                }
            }
        }
        self.tile_tris = bins;
    }

    /// The settings.
    pub fn config(&self) -> &BakeConfig {
        &self.config
    }

    /// The input geometry.
    pub fn geometry(&self) -> &InputGeometry {
        &self.geometry
    }

    /// The tile grid.
    pub fn grid(&self) -> &TileGrid {
        &self.grid
    }

    /// Fingerprint of geometry, settings and bounds.
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Tile side in meters.
    pub fn tile_world_size(&self) -> f32 {
        self.derived.tile_size as f32 * self.derived.cs
    }

    /// Grid placement for a [`NavMesh`].
    pub fn params(&self) -> NavMeshParams {
        NavMeshParams {
            origin: self.grid.origin,
            tile_world_size: self.tile_world_size(),
            tiles_x: self.grid.tiles_x,
            tiles_z: self.grid.tiles_z,
        }
    }

    /// An empty mesh with this builder's grid and settings.
    pub fn empty_mesh(&self) -> NavMesh {
        NavMesh::new(self.params(), self.config.clone(), self.fingerprint)
    }

    /// Tiles whose area (with the padding an obstacle's erosion reaches) overlaps `b`.
    pub fn tiles_touching(&self, b: &Aabb) -> Vec<(u32, u32)> {
        let pad = (self.derived.walkable_radius + 1) as f32 * self.derived.cs;
        let ts = self.tile_world_size();
        let o = self.grid.origin;
        let cell = |v: f32, origin: f32, n: u32| {
            (((v - origin) / ts).floor() as i64).clamp(0, i64::from(n) - 1) as u32
        };
        if b.max.x + pad < o.x || b.max.z + pad < o.z {
            return Vec::new();
        }
        let x0 = cell(b.min.x - pad, o.x, self.grid.tiles_x);
        let x1 = cell(b.max.x + pad, o.x, self.grid.tiles_x);
        let z0 = cell(b.min.z - pad, o.z, self.grid.tiles_z);
        let z1 = cell(b.max.z + pad, o.z, self.grid.tiles_z);
        let mut out = Vec::new();
        for z in z0..=z1 {
            for x in x0..=x1 {
                out.push((x, z));
            }
        }
        out
    }

    /// Bakes one tile with the carving obstacles that overlap it. Returns an empty tile
    /// (no polygons) when nothing is walkable there.
    pub fn bake_tile(
        &self,
        tx: u32,
        tz: u32,
        obstacles: &[Obstacle],
    ) -> Result<NavTile, BakeError> {
        self.bake_tile_counted(tx, tz, obstacles).map(|(t, _)| t)
    }

    /// [`NavMeshBuilder::bake_tile`] plus the number of region outlines that could not be
    /// fully turned into polygons (degenerate voxel shapes; reported as warnings).
    fn bake_tile_counted(
        &self,
        tx: u32,
        tz: u32,
        obstacles: &[Obstacle],
    ) -> Result<(NavTile, usize), BakeError> {
        let d = &self.derived;
        let ti = (tz * self.grid.tiles_x + tx) as usize;
        let empty = NavTile {
            tx,
            tz,
            ..NavTile::default()
        };
        let Some(tris) = self.tile_tris.get(ti) else {
            return Ok((empty, 0));
        };
        if tris.is_empty() {
            return Ok((empty, 0));
        }
        let cs = d.cs;
        let ts = d.tile_size;
        let b = d.border;
        let size = ts + 2 * b;
        let o = self.grid.origin;
        // Integer cell offsets keep tile borders bit-identical between neighbours.
        let gx = (tx as i32) * ts - b;
        let gz = (tz as i32) * ts - b;
        let bmin = Vec3::new(o.x + gx as f32 * cs, o.y, o.z + gz as f32 * cs);
        let bmax = Vec3::new(
            o.x + (gx + size) as f32 * cs,
            self.grid.max_y + d.ch * 2.0,
            o.z + (gz + size) as f32 * cs,
        );
        let mut hf = Heightfield::new(
            size,
            size,
            bmin,
            bmax,
            cs,
            d.ch,
            self.config.max_spans_per_tile as usize,
        );
        let geo = &self.geometry;
        let tri = |t: u32| {
            let idx = geo.triangles[t as usize];
            let v = idx.map(|i| geo.vertices[i as usize]);
            let n = (v[1] - v[0]).cross(v[2] - v[0]);
            let len = n.length();
            let mut area = geo.area_of(t as usize);
            if !(len > 0.0 && n.y / len > d.walkable_slope_cos) {
                area = AREA_NONE;
            }
            (v, area)
        };
        let mut solid: Vec<([Vec3; 3], u8)> = Vec::new();
        let mut current: Option<usize> = None;
        for &t in tris {
            let si = geo.solids.partition_point(|r| r.end <= t);
            let in_solid = geo
                .solids
                .get(si)
                .is_some_and(|r| r.start <= t && t < r.end);
            if current.is_some() && (!in_solid || current != Some(si)) {
                hf.rasterize_solid(&solid, d.walkable_climb);
                solid.clear();
                current = None;
            }
            if in_solid {
                current = Some(si);
                solid.push(tri(t));
            } else {
                let (v, area) = tri(t);
                hf.rasterize_triangle(v, area, d.walkable_climb);
            }
        }
        if !solid.is_empty() {
            hf.rasterize_solid(&solid, d.walkable_climb);
        }
        if hf.overflow {
            return Err(BakeError::TooManySpans {
                tx,
                tz,
                limit: self.config.max_spans_per_tile,
            });
        }
        hf.filter_low_hanging_obstacles(d.walkable_climb);
        hf.filter_ledges(d.walkable_height, d.walkable_climb);
        hf.filter_low_height(d.walkable_height);
        let mut chf = CompactHeightfield::build(&hf, b, d.walkable_height, d.walkable_climb);
        drop(hf);
        let tile_box = Aabb {
            min: bmin,
            max: bmax,
        };
        let obs: Vec<Obstacle> = obstacles
            .iter()
            .filter(|o| o.is_valid() && o.aabb().overlaps(&tile_box))
            .copied()
            .collect();
        let vols: Vec<_> = geo
            .volumes
            .iter()
            .filter(|v| v.aabb().overlaps(&tile_box))
            .copied()
            .collect();
        if let Some(clip) = self.clip {
            chf.clip_to(&clip);
        }
        chf.mark_holes(&obs, &vols);
        chf.erode(d.walkable_radius);
        chf.mark_areas(&vols);
        chf.build_distance_field();
        chf.build_regions(d.min_region_cells, d.merge_region_cells);
        let contours = build_contours(&chf, d.max_error, d.max_edge_len);
        let pm = build_poly_mesh(&contours, ts);
        let failed = pm.failed_contours;
        if pm.polys.is_empty() {
            return Ok((empty, failed));
        }
        let ctx = DetailContext {
            chf: &chf,
            origin: Vec3::new(o.x + (gx + b) as f32 * cs, o.y, o.z + (gz + b) as f32 * cs),
            sample_dist: d.detail_sample_dist,
            max_error: d.detail_max_error,
            search_height: d.walkable_height as f32 * d.ch * 0.75,
        };
        let mut tile = NavTile {
            tx,
            tz,
            verts: pm.verts.iter().map(|&v| ctx.world(v)).collect(),
            polys: Vec::with_capacity(pm.polys.len()),
            detail_verts: Vec::new(),
            detail_tris: Vec::new(),
        };
        for p in &pm.polys {
            let det = ctx.build(&pm, p);
            let poly = NavPoly {
                verts: p.verts,
                neis: p.neis,
                nverts: p.nverts,
                area: p.area,
                detail_vert_base: tile.detail_verts.len() as u32,
                detail_vert_count: det.verts.len() as u16,
                detail_tri_base: tile.detail_tris.len() as u32,
                detail_tri_count: det.tris.len() as u16,
            };
            tile.detail_verts.extend(det.verts);
            tile.detail_tris.extend(det.tris);
            tile.polys.push(poly);
        }
        Ok((tile, failed))
    }

    /// Bakes every tile (on up to `threads` threads; `0` = one per CPU) into a new mesh.
    pub fn bake(
        &self,
        obstacles: &[Obstacle],
        threads: usize,
    ) -> Result<(NavMesh, BakeStats), BakeError> {
        let start = Instant::now();
        let coords: Vec<(u32, u32)> = (0..self.grid.tiles_z)
            .flat_map(|z| (0..self.grid.tiles_x).map(move |x| (x, z)))
            .collect();
        let counted = self.bake_tiles_counted(&coords, obstacles, threads)?;
        let failed: usize = counted.iter().map(|(_, f)| f).sum();
        let tiles: Vec<NavTile> = counted.into_iter().map(|(t, _)| t).collect();
        let mut mesh = self.empty_mesh();
        let mut stats = BakeStats {
            grid_tiles: coords.len(),
            input_triangles: self.geometry.triangles.len(),
            ..BakeStats::default()
        };
        for t in &tiles {
            if !t.polys.is_empty() {
                stats.tiles += 1;
                stats.polys += t.polys.len();
                stats.verts += t.verts.len();
                stats.detail_tris += t.detail_tris.len();
            }
        }
        let rejected = mesh.set_tiles(tiles.into_iter().filter(|t| !t.polys.is_empty()).collect());
        if rejected > 0 {
            stats
                .warnings
                .push(format!("{rejected} tile(s) were inconsistent and skipped"));
        }
        if failed > 0 {
            stats.warnings.push(format!(
                "{failed} walkable region outline(s) were too degenerate to triangulate fully; small gaps may remain (try a smaller cell_size)"
            ));
        }
        if stats.polys == 0 {
            stats.warnings.push(
                "no walkable surface was found (check the agent size, slope and step settings)"
                    .into(),
            );
        }
        stats.millis = start.elapsed().as_secs_f64() * 1000.0;
        Ok((mesh, stats))
    }

    /// Bakes the given tiles (in parallel) and returns them in the same order.
    pub fn bake_tiles(
        &self,
        coords: &[(u32, u32)],
        obstacles: &[Obstacle],
        threads: usize,
    ) -> Result<Vec<NavTile>, BakeError> {
        Ok(self
            .bake_tiles_counted(coords, obstacles, threads)?
            .into_iter()
            .map(|(t, _)| t)
            .collect())
    }

    fn bake_tiles_counted(
        &self,
        coords: &[(u32, u32)],
        obstacles: &[Obstacle],
        threads: usize,
    ) -> Result<Vec<(NavTile, usize)>, BakeError> {
        let threads = if threads == 0 {
            std::thread::available_parallelism().map_or(1, |n| n.get())
        } else {
            threads
        }
        .clamp(1, 64)
        .min(coords.len().max(1));
        if threads <= 1 {
            return coords
                .iter()
                .map(|&(x, z)| self.bake_tile_counted(x, z, obstacles))
                .collect();
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let mut results: Vec<Option<Result<(NavTile, usize), BakeError>>> = Vec::new();
        results.resize_with(coords.len(), || None);
        let chunks: Vec<Vec<(usize, Result<(NavTile, usize), BakeError>)>> =
            std::thread::scope(|s| {
                let handles: Vec<_> = (0..threads)
                    .map(|_| {
                        s.spawn(|| {
                            let mut out = Vec::new();
                            loop {
                                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let Some(&(x, z)) = coords.get(i) else {
                                    break;
                                };
                                out.push((i, self.bake_tile_counted(x, z, obstacles)));
                            }
                            out
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_default())
                    .collect()
            });
        for chunk in chunks {
            for (i, r) in chunk {
                results[i] = Some(r);
            }
        }
        // The first error in tile order wins, so failures are deterministic too.
        results
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                r.unwrap_or_else(|| {
                    let (tx, tz) = coords[i];
                    Ok((
                        NavTile {
                            tx,
                            tz,
                            ..NavTile::default()
                        },
                        0,
                    ))
                })
            })
            .collect()
    }

    /// The tiles any of the `changed` boxes touch ([`NavMeshBuilder::tiles_touching`]),
    /// in grid order without duplicates: what a change of obstacles must rebake.
    pub fn tiles_touching_any(&self, changed: &[Aabb]) -> Vec<(u32, u32)> {
        let mut coords: Vec<(u32, u32)> = changed
            .iter()
            .flat_map(|b| self.tiles_touching(b))
            .collect();
        coords.sort_unstable_by_key(|&(x, z)| (z, x));
        coords.dedup();
        coords
    }

    /// Rebakes the tiles touched by `changed` (bounds of moved or removed obstacles, old
    /// and new) with the current `obstacles`, and installs them into `mesh` in one batch.
    /// Returns the rebaked tile coordinates.
    ///
    /// This runs on the calling thread. To keep the old tiles in use while new ones bake
    /// elsewhere, take [`NavMeshBuilder::tiles_touching_any`], bake those tiles on a
    /// worker with [`NavMeshBuilder::bake_tile`] (the builder is `Sync`) and install the
    /// results with [`NavMesh::set_tiles`] when they are ready.
    pub fn rebake_region(
        &self,
        mesh: &mut NavMesh,
        changed: &[Aabb],
        obstacles: &[Obstacle],
        threads: usize,
    ) -> Result<Vec<(u32, u32)>, BakeError> {
        let coords = self.tiles_touching_any(changed);
        if coords.is_empty() {
            return Ok(coords);
        }
        let tiles = self.bake_tiles(&coords, obstacles, threads)?;
        mesh.set_tiles(tiles);
        Ok(coords)
    }
}

fn config_fingerprint(c: &BakeConfig, bounds: Option<Aabb>) -> u64 {
    let mut h = crate::geometry::Fnv::new();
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
        h.u32(f.to_bits());
    }
    h.u32(c.tile_size);
    if let Some(b) = bounds {
        h.vec3(b.min);
        h.vec3(b.max);
    }
    h.finish()
}

/// Area costs must be finite and non-negative; this clamps a user-supplied table.
pub fn sanitize_area_costs(costs: &[f32]) -> [f32; MAX_AREAS] {
    let mut out = [1.0; MAX_AREAS];
    for (o, &c) in out.iter_mut().zip(costs) {
        if c.is_finite() && c >= 0.0 {
            *o = c;
        }
    }
    out
}

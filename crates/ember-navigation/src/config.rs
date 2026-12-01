//! Bake parameters, their validation and the voxel-space values derived from them.
//!
//! Users think in meters and degrees (agent radius, step height, slope); the voxel
//! pipeline works in cells. [`BakeConfig::validate`] checks every field once, up front,
//! and produces a [`Derived`] set of cell-space values so the pipeline itself never has to
//! re-check user input. The work limits ([`BakeConfig::max_cells`] and friends) turn a
//! mistyped cell size on a huge level into a typed error instead of an out-of-memory abort.

use crate::error::BakeError;

/// Number of area types (`0..MAX_AREAS`); area masks are `u32` bit sets.
pub const MAX_AREAS: usize = 32;

/// The "null" area: never walkable. Geometry with this area still blocks (it is solid),
/// and volumes with this area cut holes into the mesh.
pub const AREA_NONE: u8 = 0;

/// The default walkable area (cost 1).
pub const AREA_DEFAULT: u8 = 1;

/// A mask including every area.
pub const ALL_AREAS: u32 = u32::MAX;

/// Most vertices of one navmesh polygon.
pub const MAX_VERTS_PER_POLY: usize = 6;

/// Settings of a navmesh bake. All lengths are in meters, angles in degrees.
#[derive(Clone, Debug, PartialEq)]
pub struct BakeConfig {
    /// Radius of the agents the mesh is baked for; walls are kept this far away.
    pub agent_radius: f32,
    /// Height of the agents: spans with less clearance are not walkable.
    pub agent_height: f32,
    /// Steepest walkable slope.
    pub max_slope_degrees: f32,
    /// Highest ledge an agent steps up or down without a link.
    pub step_height: f32,
    /// Horizontal voxel size. Smaller is more accurate and slower (≈ radius / 2).
    pub cell_size: f32,
    /// Vertical voxel size (≈ cell size / 2).
    pub cell_height: f32,
    /// Isolated walkable islands smaller than this are removed (m²).
    pub min_region_area: f32,
    /// Regions smaller than this are merged into a neighbour when possible (m²).
    pub merge_region_area: f32,
    /// Longest polygon edge along walls (m); `0` disables the limit.
    pub max_edge_length: f32,
    /// Largest distance a simplified wall edge may deviate from the voxel outline (m).
    pub max_edge_error: f32,
    /// Spacing of the height samples of the detail mesh (m); `0` keeps polygons flat
    /// between their (surface-accurate) vertices.
    pub detail_sample_distance: f32,
    /// Largest height error the detail mesh tolerates (m).
    pub detail_max_error: f32,
    /// Tile side in cells; a local change rebakes only the tiles it touches.
    pub tile_size: u32,
    /// Most voxel columns of the whole bake (work and memory limit).
    pub max_cells: u64,
    /// Most voxel spans of one tile (work and memory limit).
    pub max_spans_per_tile: u32,
    /// Most input triangles.
    pub max_triangles: u32,
}

impl Default for BakeConfig {
    fn default() -> Self {
        Self {
            agent_radius: 0.4,
            agent_height: 1.8,
            max_slope_degrees: 45.0,
            step_height: 0.4,
            cell_size: 0.2,
            cell_height: 0.1,
            min_region_area: 2.0,
            merge_region_area: 8.0,
            max_edge_length: 12.0,
            max_edge_error: 0.25,
            detail_sample_distance: 1.2,
            detail_max_error: 0.1,
            tile_size: 64,
            max_cells: 64 * 1024 * 1024,
            max_spans_per_tile: 4 * 1024 * 1024,
            max_triangles: 8 * 1024 * 1024,
        }
    }
}

/// Cell-space values derived from a validated [`BakeConfig`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Derived {
    /// Horizontal cell size (m).
    pub cs: f32,
    /// Vertical cell size (m).
    pub ch: f32,
    /// Agent height in cells (clearance needed above a floor).
    pub walkable_height: i32,
    /// Step height in cells.
    pub walkable_climb: i32,
    /// Agent radius in cells (erosion distance).
    pub walkable_radius: i32,
    /// Cosine of the steepest walkable slope.
    pub walkable_slope_cos: f32,
    /// Padding around each tile, in cells, so erosion and ledge tests near tile edges see
    /// the neighbouring geometry.
    pub border: i32,
    /// Tile side in cells.
    pub tile_size: i32,
    /// Minimum isolated region size in cells.
    pub min_region_cells: usize,
    /// Merge threshold in cells.
    pub merge_region_cells: usize,
    /// Longest wall edge in cells (`0` = unlimited).
    pub max_edge_len: i32,
    /// Contour simplification error in cells.
    pub max_error: f32,
    /// Detail sample spacing (m, `0` = off).
    pub detail_sample_dist: f32,
    /// Detail height error (m).
    pub detail_max_error: f32,
}

fn check(ok: bool, field: &str, why: &str) -> Result<(), BakeError> {
    if ok {
        Ok(())
    } else {
        Err(BakeError::InvalidConfig(format!("{field} {why}")))
    }
}

fn in_range(v: f32, lo: f32, hi: f32, field: &str) -> Result<(), BakeError> {
    check(
        v.is_finite() && v >= lo && v <= hi,
        field,
        &format!("must be in [{lo}, {hi}], got {v}"),
    )
}

impl BakeConfig {
    /// Checks every field and derives the cell-space values.
    pub fn validate(&self) -> Result<Derived, BakeError> {
        in_range(self.cell_size, 0.01, 10.0, "cell_size")?;
        in_range(self.cell_height, 0.005, 10.0, "cell_height")?;
        in_range(self.agent_radius, 0.0, 50.0, "agent_radius")?;
        in_range(self.agent_height, 0.01, 100.0, "agent_height")?;
        in_range(self.max_slope_degrees, 0.0, 89.9, "max_slope_degrees")?;
        in_range(self.step_height, 0.0, 100.0, "step_height")?;
        in_range(self.min_region_area, 0.0, 1.0e6, "min_region_area")?;
        in_range(self.merge_region_area, 0.0, 1.0e6, "merge_region_area")?;
        in_range(self.max_edge_length, 0.0, 1.0e4, "max_edge_length")?;
        in_range(self.max_edge_error, 0.0, 100.0, "max_edge_error")?;
        in_range(
            self.detail_sample_distance,
            0.0,
            1000.0,
            "detail_sample_distance",
        )?;
        in_range(self.detail_max_error, 0.0, 100.0, "detail_max_error")?;
        check(
            (8..=1024).contains(&self.tile_size),
            "tile_size",
            &format!("must be in [8, 1024] cells, got {}", self.tile_size),
        )?;
        check(self.max_cells > 0, "max_cells", "must be positive")?;
        check(
            self.max_spans_per_tile > 0,
            "max_spans_per_tile",
            "must be positive",
        )?;
        check(self.max_triangles > 0, "max_triangles", "must be positive")?;
        let cs = self.cell_size;
        let ch = self.cell_height;
        let walkable_height = (self.agent_height / ch).ceil() as i32;
        check(
            walkable_height >= 3,
            "agent_height",
            "must be at least 3 cell heights",
        )?;
        check(
            walkable_height <= 1000,
            "agent_height",
            "is more than 1000 cell heights (raise cell_height)",
        )?;
        let walkable_climb = (self.step_height / ch).floor() as i32;
        check(
            self.step_height < self.agent_height,
            "step_height",
            "must be lower than agent_height",
        )?;
        let walkable_radius = (self.agent_radius / cs).ceil() as i32;
        check(
            walkable_radius <= 120,
            "agent_radius",
            "is more than 120 cells (raise cell_size)",
        )?;
        let area_cells = |m2: f32| (m2 / (cs * cs)).round().max(0.0) as usize;
        Ok(Derived {
            cs,
            ch,
            walkable_height,
            walkable_climb,
            walkable_radius,
            walkable_slope_cos: self.max_slope_degrees.to_radians().cos(),
            border: walkable_radius + 3,
            tile_size: self.tile_size as i32,
            min_region_cells: area_cells(self.min_region_area),
            merge_region_cells: area_cells(self.merge_region_area),
            max_edge_len: (self.max_edge_length / cs).round() as i32,
            max_error: self.max_edge_error / cs,
            detail_sample_dist: if self.detail_sample_distance <= 0.0 {
                0.0
            } else {
                self.detail_sample_distance.max(cs * 0.9)
            },
            detail_max_error: self.detail_max_error.max(ch * 0.5),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        let d = BakeConfig::default().validate().unwrap();
        assert_eq!(d.walkable_height, 18);
        assert_eq!(d.walkable_climb, 4);
        assert_eq!(d.walkable_radius, 2);
        assert_eq!(d.border, 5);
    }

    #[test]
    fn invalid_fields_are_reported_by_name() {
        let bad = [
            BakeConfig {
                cell_size: 0.0,
                ..Default::default()
            },
            BakeConfig {
                agent_radius: f32::NAN,
                ..Default::default()
            },
            BakeConfig {
                max_slope_degrees: 95.0,
                ..Default::default()
            },
            BakeConfig {
                step_height: 3.0,
                ..Default::default()
            },
            BakeConfig {
                tile_size: 2,
                ..Default::default()
            },
            BakeConfig {
                agent_height: 0.1,
                ..Default::default()
            },
        ];
        let names = [
            "cell_size",
            "agent_radius",
            "max_slope_degrees",
            "step_height",
            "tile_size",
            "agent_height",
        ];
        for (cfg, name) in bad.iter().zip(names) {
            match cfg.validate() {
                Err(BakeError::InvalidConfig(msg)) => assert!(msg.contains(name), "{msg}"),
                other => panic!("{name}: expected an error, got {other:?}"),
            }
        }
    }
}

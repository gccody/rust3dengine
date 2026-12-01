//! Level-building helpers shared by the navigation integration tests.

#![allow(dead_code)]

use ember_navigation::glam::Vec3;
use ember_navigation::{BakeConfig, InputGeometry, NavMesh, NavMeshBuilder, NavQuery, QueryFilter};

/// Settings used by most tests: agent radius 0.4 m, height 1.8 m, step 0.4 m, 45°.
pub fn config() -> BakeConfig {
    BakeConfig {
        agent_radius: 0.4,
        agent_height: 1.8,
        max_slope_degrees: 45.0,
        step_height: 0.4,
        cell_size: 0.1,
        cell_height: 0.05,
        min_region_area: 0.5,
        merge_region_area: 4.0,
        max_edge_length: 12.0,
        max_edge_error: 0.15,
        detail_sample_distance: 0.6,
        detail_max_error: 0.05,
        tile_size: 48,
        ..BakeConfig::default()
    }
}

/// An upward-facing floor rectangle at height `y`.
pub fn floor(g: &mut InputGeometry, x0: f32, z0: f32, x1: f32, z1: f32, y: f32) {
    floor_area(g, x0, z0, x1, z1, y, 1);
}

/// An upward-facing floor rectangle with an area id.
pub fn floor_area(g: &mut InputGeometry, x0: f32, z0: f32, x1: f32, z1: f32, y: f32, area: u8) {
    g.add_quad(
        Vec3::new(x0, y, z0),
        Vec3::new(x0, y, z1),
        Vec3::new(x1, y, z1),
        Vec3::new(x1, y, z0),
        area,
    );
}

/// A solid axis-aligned box.
pub fn block(g: &mut InputGeometry, min: Vec3, max: Vec3) {
    g.add_box(min, max, 1);
}

/// A ramp rising along +x from `(x0, y0)` to `(x1, y1)`, spanning `z0..z1`.
pub fn ramp_x(g: &mut InputGeometry, x0: f32, y0: f32, x1: f32, y1: f32, z0: f32, z1: f32) {
    g.add_quad(
        Vec3::new(x0, y0, z0),
        Vec3::new(x0, y0, z1),
        Vec3::new(x1, y1, z1),
        Vec3::new(x1, y1, z0),
        1,
    );
}

/// Bakes with the given settings (panics on errors: tests only).
pub fn bake_with(g: InputGeometry, cfg: BakeConfig) -> NavMesh {
    let b = NavMeshBuilder::new(cfg, g, None).expect("valid input");
    let (mesh, stats) = b.bake(&[], 0).expect("bake succeeds");
    assert!(stats.polys > 0, "the bake produced no polygons: {stats:?}");
    mesh
}

/// Bakes with [`config`].
pub fn bake(g: InputGeometry) -> NavMesh {
    bake_with(g, config())
}

/// Finds a path with the default filter and extents.
pub fn path(mesh: &NavMesh, from: Vec3, to: Vec3) -> Option<ember_navigation::NavPath> {
    NavQuery::default().find_path(
        mesh,
        from,
        to,
        Vec3::new(1.0, 2.0, 1.0),
        &QueryFilter::for_mesh(mesh),
    )
}

/// The point of the mesh nearest to `p` within a small box.
pub fn on_mesh(mesh: &NavMesh, p: Vec3, ext: Vec3) -> Option<Vec3> {
    mesh.find_nearest_poly(p, ext, &QueryFilter::default())
        .map(|(_, q)| q)
}

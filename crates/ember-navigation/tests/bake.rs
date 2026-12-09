//! Baking behaviour: clearance from walls, slopes, steps, narrow passages, stacked floors,
//! limits and determinism.

mod common;

use common::*;
use ember_navigation::glam::Vec3;
use ember_navigation::{Aabb, BakeConfig, BakeError, InputGeometry, NavMeshBuilder, encode};

/// Horizontal distance from `p` to an axis-aligned box.
fn dist_to_box_xz(p: Vec3, min: Vec3, max: Vec3) -> f32 {
    let dx = (min.x - p.x).max(p.x - max.x).max(0.0);
    let dz = (min.z - p.z).max(p.z - max.z).max(0.0);
    (dx * dx + dz * dz).sqrt()
}

#[test]
fn wall_leaves_a_gap_of_the_agent_radius() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 10.0, 10.0, 0.0);
    let (wmin, wmax) = (Vec3::new(4.8, 0.0, 2.0), Vec3::new(5.2, 2.0, 8.0));
    block(&mut g, wmin, wmax);
    let cfg = config();
    let mesh = bake_with(g, cfg.clone());
    let r = cfg.agent_radius;
    let cs = cfg.cell_size;
    // No polygon vertex is closer to the wall than the radius (minus a cell of voxel error).
    let mut nearest = f32::MAX;
    for t in mesh.tiles() {
        for &v in &t.verts {
            if v.y < 1.0 {
                let d = dist_to_box_xz(v, wmin, wmax);
                nearest = nearest.min(d);
                assert!(d >= r - cs * 1.01, "vertex {v} is {d} m from the wall");
            }
        }
    }
    // ...and the gap is not much wider than the radius.
    assert!(
        nearest <= r + cs * 2.0,
        "the closest vertex is {nearest} m from the wall"
    );
    // A point inside the gap snaps to its edge.
    let q = on_mesh(
        &mesh,
        Vec3::new(5.2 + r * 0.5, 0.0, 5.0),
        Vec3::new(1.0, 1.0, 1.0),
    )
    .unwrap();
    assert!(
        q.x >= 5.2 + r - cs * 1.01 && q.x <= 5.2 + r + cs * 2.0,
        "{q}"
    );
    // The floor's outer border is eroded too.
    let edge = on_mesh(&mesh, Vec3::new(0.05, 0.0, 5.0), Vec3::new(1.0, 1.0, 1.0)).unwrap();
    assert!(edge.x >= r - cs * 1.01, "{edge}");
}

#[test]
fn slopes_over_the_limit_are_excluded() {
    for (deg, walkable) in [(30.0f32, true), (60.0, false)] {
        let mut g = InputGeometry::new();
        floor(&mut g, 0.0, 0.0, 4.0, 4.0, 0.0);
        let rise = 3.0 * deg.to_radians().tan();
        ramp_x(&mut g, 4.0, 0.0, 7.0, rise, 0.0, 4.0);
        floor(&mut g, 7.0, 0.0, 11.0, 4.0, rise);
        let mesh = bake(g);
        let mid = Vec3::new(5.5, rise * 0.5, 2.0);
        let q = on_mesh(&mesh, mid, Vec3::new(0.2, 0.5, 0.2));
        assert_eq!(q.is_some(), walkable, "{deg}° ramp: {q:?}");
        let p = path(&mesh, Vec3::new(1.0, 0.0, 2.0), Vec3::new(10.0, rise, 2.0)).unwrap();
        assert_eq!(!p.partial, walkable, "{deg}° ramp path");
    }
}

#[test]
fn steps_under_the_climb_height_connect() {
    for (step, connected) in [(0.3f32, true), (0.6, false)] {
        let mut g = InputGeometry::new();
        floor(&mut g, 0.0, 0.0, 5.0, 4.0, 0.0);
        block(
            &mut g,
            Vec3::new(5.0, -1.0, 0.0),
            Vec3::new(10.0, step, 4.0),
        );
        let mesh = bake(g);
        let p = path(&mesh, Vec3::new(1.0, 0.0, 2.0), Vec3::new(9.0, step, 2.0)).unwrap();
        assert_eq!(!p.partial, connected, "step of {step} m");
    }
}

#[test]
fn corridors_narrower_than_the_agent_are_not_walkable() {
    for (width, open) in [(0.6f32, false), (1.4, true)] {
        let mut g = InputGeometry::new();
        floor(&mut g, 0.0, 0.0, 12.0, 6.0, 0.0);
        // A dividing wall at x = 6 with a gap of `width` around z = 3.
        block(
            &mut g,
            Vec3::new(5.8, 0.0, 0.0),
            Vec3::new(6.2, 2.0, 3.0 - width / 2.0),
        );
        block(
            &mut g,
            Vec3::new(5.8, 0.0, 3.0 + width / 2.0),
            Vec3::new(6.2, 2.0, 6.0),
        );
        let mesh = bake(g);
        let p = path(&mesh, Vec3::new(2.0, 0.0, 3.0), Vec3::new(10.0, 0.0, 3.0)).unwrap();
        assert_eq!(!p.partial, open, "gap of {width} m");
    }
}

#[test]
fn stacked_floors_connect_only_through_the_ramp() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 40.0, 20.0, 0.0);
    // A bridge deck 3 m above the ground, reached by a ramp at its east end.
    block(
        &mut g,
        Vec3::new(10.0, 2.8, 8.0),
        Vec3::new(25.0, 3.0, 12.0),
    );
    ramp_x(&mut g, 35.0, 0.0, 25.0, 3.0, 12.0, 8.0);
    let mesh = bake(g);
    let ext = Vec3::new(0.3, 0.4, 0.3);
    let top = on_mesh(&mesh, Vec3::new(17.0, 3.0, 10.0), ext).expect("bridge deck is walkable");
    let under = on_mesh(&mesh, Vec3::new(17.0, 0.0, 10.0), ext)
        .expect("walkway under the bridge is walkable");
    assert!(
        (top.y - 3.0).abs() < 0.15 && under.y.abs() < 0.15,
        "{top} {under}"
    );
    let p = path(&mesh, under, top).unwrap();
    assert!(!p.partial);
    // The only way up is the ramp at x 25..35, so the path detours there.
    assert!(p.points.iter().any(|c| c.pos.x > 28.0), "{:?}", p.points);
    assert!(p.length() > 2.0 * (25.0 - 17.0), "length {}", p.length());
}

#[test]
fn bake_bounds_and_limits_are_enforced() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 10_000.0, 10_000.0, 0.0);
    let err = NavMeshBuilder::new(config(), g.clone(), None).unwrap_err();
    assert!(matches!(err, BakeError::TooManyCells { .. }), "{err}");
    // Limiting the bounds makes it fine.
    let bounds = Aabb {
        min: Vec3::new(0.0, -1.0, 0.0),
        max: Vec3::new(8.0, 1.0, 8.0),
    };
    let b = NavMeshBuilder::new(config(), g, Some(bounds)).unwrap();
    let (mesh, _) = b.bake(&[], 0).unwrap();
    let mb = mesh.bounds().unwrap();
    assert!(mb.max.x <= 8.0 + 0.5 && mb.max.z <= 8.0 + 0.5, "{mb:?}");
    // Span budget per tile.
    let mut tall = InputGeometry::new();
    for i in 0..40 {
        floor(&mut tall, 0.0, 0.0, 4.0, 4.0, i as f32 * 0.25);
    }
    let cfg = BakeConfig {
        max_spans_per_tile: 1000,
        ..config()
    };
    let err = NavMeshBuilder::new(cfg, tall, None)
        .unwrap()
        .bake(&[], 1)
        .unwrap_err();
    assert!(matches!(err, BakeError::TooManySpans { .. }), "{err}");
    assert!(matches!(
        NavMeshBuilder::new(config(), InputGeometry::new(), None).unwrap_err(),
        BakeError::NoGeometry
    ));
}

fn rich_level() -> InputGeometry {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 30.0, 20.0, 0.0);
    for i in 0..6 {
        let x = 3.0 + i as f32 * 4.3;
        block(
            &mut g,
            Vec3::new(x, 0.0, 4.0 + (i % 3) as f32),
            Vec3::new(x + 1.5, 1.5, 7.0 + (i % 2) as f32),
        );
    }
    ramp_x(&mut g, 20.0, 0.0, 26.0, 2.0, 12.0, 16.0);
    block(
        &mut g,
        Vec3::new(26.0, 0.0, 12.0),
        Vec3::new(30.0, 2.0, 16.0),
    );
    g
}

#[test]
fn bakes_are_deterministic_across_threads() {
    let a = NavMeshBuilder::new(config(), rich_level(), None).unwrap();
    let (m1, _) = a.bake(&[], 1).unwrap();
    let (m2, _) = a.bake(&[], 8).unwrap();
    let b = NavMeshBuilder::new(config(), rich_level(), None).unwrap();
    let (m3, _) = b.bake(&[], 3).unwrap();
    let (e1, e2, e3) = (encode(&m1), encode(&m2), encode(&m3));
    assert_eq!(e1, e2);
    assert_eq!(e1, e3);
    assert!(m1.tile_count() > 1, "the level should span several tiles");
}

#[test]
fn tiles_stitch_into_one_connected_mesh() {
    // A long floor crossing many tiles: one path, no gaps at tile borders.
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 40.0, 3.0, 0.0);
    let mesh = bake(g);
    assert!(mesh.tile_count() >= 8);
    let p = path(&mesh, Vec3::new(1.0, 0.0, 1.5), Vec3::new(39.0, 0.0, 1.5)).unwrap();
    assert!(!p.partial);
    assert_eq!(
        p.points.len(),
        2,
        "a straight floor gives a straight path: {:?}",
        p.points
    );
    assert!((p.length() - 38.0).abs() < 0.05);
}

#[test]
fn detail_mesh_follows_curved_terrain() {
    // A bumpy heightfield: the mesh height must follow it within the detail error.
    let n = 40;
    let size = 20.0;
    let h = |x: f32, z: f32| (x * 0.4).sin() * 0.5 + (z * 0.3).cos() * 0.4;
    let mut verts = Vec::new();
    for j in 0..=n {
        for i in 0..=n {
            let x = i as f32 / n as f32 * size;
            let z = j as f32 / n as f32 * size;
            verts.push(Vec3::new(x, h(x, z), z));
        }
    }
    let mut tris = Vec::new();
    let idx = |i: u32, j: u32| j * (n + 1) + i;
    for j in 0..n {
        for i in 0..n {
            tris.push([idx(i, j), idx(i, j + 1), idx(i + 1, j + 1)]);
            tris.push([idx(i, j), idx(i + 1, j + 1), idx(i + 1, j)]);
        }
    }
    let mut g = InputGeometry::new();
    g.add_mesh(&verts, &tris, 1);
    let cfg = config();
    let mesh = bake_with(g, cfg.clone());
    let mut worst: f32 = 0.0;
    for k in 0..200 {
        let x = 2.0 + (k % 20) as f32 * 0.8;
        let z = 2.0 + (k / 20) as f32 * 1.6;
        let q = on_mesh(&mesh, Vec3::new(x, h(x, z), z), Vec3::new(0.1, 1.0, 0.1)).unwrap();
        worst = worst.max((q.y - h(x, z)).abs());
    }
    // Voxels quantise heights to a cell; the detail error bound applies on top.
    assert!(
        worst < cfg.detail_max_error + cfg.cell_height * 3.0,
        "height error {worst}"
    );
}

#[test]
fn the_surface_normal_follows_a_ramp() {
    // A 20° ramp rising along +x, and a flat floor next to it.
    let slope = 20f32.to_radians().tan();
    let mut g = InputGeometry::new();
    g.add_quad(
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 10.0),
        Vec3::new(10.0, 10.0 * slope, 10.0),
        Vec3::new(10.0, 10.0 * slope, 0.0),
        1,
    );
    g.add_quad(
        Vec3::new(0.0, 0.0, 12.0),
        Vec3::new(0.0, 0.0, 20.0),
        Vec3::new(10.0, 0.0, 20.0),
        Vec3::new(10.0, 0.0, 12.0),
        1,
    );
    let mesh = bake(g);
    let filter = ember_navigation::QueryFilter::default();
    let normal_at = |p: Vec3| {
        let (r, q) = mesh
            .find_nearest_poly(p, Vec3::new(0.2, 1.0, 0.2), &filter)
            .unwrap();
        mesh.poly_normal(r, q, 1.0).unwrap()
    };
    let want = Vec3::new(-slope, 1.0, 0.0).normalize();
    for x in [3.0, 5.0, 7.0] {
        let n = normal_at(Vec3::new(x, x * slope, 5.0));
        assert!((n.length() - 1.0).abs() < 1e-4);
        assert!(n.angle_between(want).to_degrees() < 4.0, "{n} vs {want}");
    }
    let flat = normal_at(Vec3::new(5.0, 0.0, 16.0));
    assert!(flat.angle_between(Vec3::Y).to_degrees() < 1.0, "{flat}");
}

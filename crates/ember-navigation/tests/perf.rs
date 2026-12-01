//! Timings of baking a 200 m × 200 m level, 1,000 path queries and a 1,000-agent crowd.
//!
//! Run with: `cargo test --release -p ember-navigation --test perf -- --ignored --nocapture`
//! (the numbers are reported in `docs/navigation.md`). A smaller version runs in the normal
//! test suite as a smoke test.

mod common;

use std::time::Instant;

use common::*;
use ember_navigation::glam::Vec3;
use ember_navigation::{
    AgentId, AgentParams, BakeConfig, Crowd, InputGeometry, MoveRequest, NavMeshBuilder, NavQuery,
    NavRng, QueryFilter, random_point,
};

/// Rolling terrain with scattered buildings, crates and ramps on a `size` × `size` square.
fn level(size: f32, seed: u64) -> InputGeometry {
    let mut g = InputGeometry::new();
    let n = (size / 2.0) as u32;
    let h = |x: f32, z: f32| (x * 0.05).sin() * 1.2 + (z * 0.07).cos() * 0.8;
    let mut verts = Vec::new();
    for j in 0..=n {
        for i in 0..=n {
            let x = i as f32 / n as f32 * size;
            let z = j as f32 / n as f32 * size;
            verts.push(Vec3::new(x, h(x, z), z));
        }
    }
    let idx = |i: u32, j: u32| j * (n + 1) + i;
    let mut tris = Vec::new();
    for j in 0..n {
        for i in 0..n {
            tris.push([idx(i, j), idx(i, j + 1), idx(i + 1, j + 1)]);
            tris.push([idx(i, j), idx(i + 1, j + 1), idx(i + 1, j)]);
        }
    }
    g.add_mesh(&verts, &tris, 1);
    let mut rng = NavRng::new(seed);
    let count = (size * size / 130.0) as usize;
    for _ in 0..count {
        let x = rng.next_f32() * (size - 10.0) + 5.0;
        let z = rng.next_f32() * (size - 10.0) + 5.0;
        let w = 1.0 + rng.next_f32() * 6.0;
        let d = 1.0 + rng.next_f32() * 6.0;
        let top = h(x, z) + 0.5 + rng.next_f32() * 4.0;
        block(
            &mut g,
            Vec3::new(x, h(x, z) - 2.0, z),
            Vec3::new(x + w, top, z + d),
        );
    }
    g
}

fn run(size: f32, queries: usize, agents: usize, report: bool) {
    let geometry = level(size, 7);
    let tris = geometry.triangles.len();
    let t0 = Instant::now();
    let builder = NavMeshBuilder::new(BakeConfig::default(), geometry, None).unwrap();
    let (mesh, stats) = builder.bake(&[], 0).unwrap();
    let bake_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let t1 = Instant::now();
    let (mesh1, _) = builder.bake(&[], 1).unwrap();
    let bake_1t_ms = t1.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(mesh1.poly_count(), mesh.poly_count());
    assert!(stats.polys > 0);
    // Path queries between random points.
    let filter = QueryFilter::for_mesh(&mesh);
    let mut rng = NavRng::new(99);
    let pairs: Vec<(Vec3, Vec3)> = (0..queries)
        .map(|_| {
            let a = random_point(&mesh, &filter, &mut rng).unwrap().1;
            let b = random_point(&mesh, &filter, &mut rng).unwrap().1;
            (a, b)
        })
        .collect();
    let mut q = NavQuery::default();
    let t2 = Instant::now();
    let mut found = 0;
    let mut total_len = 0.0;
    for &(a, b) in &pairs {
        if let Some(p) = q.find_path(&mesh, a, b, Vec3::new(1.0, 2.0, 1.0), &filter) {
            found += 1;
            total_len += p.length();
        }
    }
    let query_ms = t2.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(found, queries);
    // A crowd wandering between random points.
    let mut crowd = Crowd::new();
    for i in 0..agents {
        let p = random_point(&mesh, &filter, &mut rng).unwrap().1;
        crowd.add_agent(AgentId(i as u64), AgentParams::default(), p, &mesh);
        let t = random_point(&mesh, &filter, &mut rng).unwrap().1;
        crowd.request(AgentId(i as u64), MoveRequest::Target(t));
    }
    // Let the initial path requests drain, then time steady-state updates.
    for _ in 0..(agents / crowd.max_replans_per_update + 2) {
        crowd.update(&mesh, 1.0 / 30.0);
    }
    let frames = 60;
    let t3 = Instant::now();
    for _ in 0..frames {
        crowd.update(&mesh, 1.0 / 30.0);
    }
    let crowd_ms = t3.elapsed().as_secs_f64() * 1000.0 / frames as f64;
    if report {
        eprintln!(
            "{size} m x {size} m: {tris} triangles -> {} tiles, {} polygons, {} detail triangles",
            stats.tiles, stats.polys, stats.detail_tris
        );
        eprintln!(
            "bake: {bake_ms:.0} ms ({} threads), {bake_1t_ms:.0} ms (1 thread)",
            std::thread::available_parallelism().map_or(1, |n| n.get())
        );
        eprintln!(
            "{queries} path queries: {query_ms:.1} ms total, {:.3} ms each, mean length {:.1} m",
            query_ms / queries as f64,
            total_len / queries as f32
        );
        eprintln!("crowd of {agents} agents: {crowd_ms:.2} ms per update");
    }
}

#[test]
fn small_level_smoke() {
    run(40.0, 50, 50, false);
}

#[test]
#[ignore = "timing run; use --release --ignored --nocapture"]
fn large_level_timings() {
    run(200.0, 1000, 1000, true);
}

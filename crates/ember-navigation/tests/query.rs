//! Path queries: string pulling, partial paths, area costs, off-mesh links, obstacles,
//! raycasts, nearest and random points.

mod common;

use common::*;
use ember_navigation::glam::{Quat, Vec2, Vec3};
use ember_navigation::{
    AreaShape, AreaVolume, InputGeometry, LinkKind, NavMeshBuilder, NavQuery, NavRng, Obstacle,
    ObstacleShape, OffMeshLink, PointKind, QueryFilter, encode, random_point, raycast,
};

#[test]
fn string_pulled_paths_have_no_unnecessary_corners() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 20.0, 20.0, 0.0);
    let mesh = bake(g.clone());
    // Open floor: a straight line, whatever the polygons in between.
    let p = path(&mesh, Vec3::new(2.0, 0.0, 3.0), Vec3::new(17.0, 0.0, 16.0)).unwrap();
    assert_eq!(p.points.len(), 2, "{:?}", p.points);
    // A pillar in the way: the path bends only around its corners.
    let (bmin, bmax) = (Vec3::new(8.0, 0.0, 6.0), Vec3::new(12.0, 2.0, 14.0));
    block(&mut g, bmin, bmax);
    let mesh = bake(g);
    let p = path(&mesh, Vec3::new(4.0, 0.0, 10.0), Vec3::new(16.0, 0.0, 10.5)).unwrap();
    assert!(!p.partial);
    assert!((3..=5).contains(&p.points.len()), "{:?}", p.points);
    // Every corner hugs the pillar (none in open space).
    let r = config().agent_radius;
    for c in &p.points[1..p.points.len() - 1] {
        let dx = (bmin.x - c.pos.x).max(c.pos.x - bmax.x).max(0.0);
        let dz = (bmin.z - c.pos.z).max(c.pos.z - bmax.z).max(0.0);
        let d = (dx * dx + dz * dz).sqrt();
        assert!(d < r + 0.25, "corner {} is {d} m from the pillar", c.pos);
    }
    // Shorter than going around the far side, longer than the straight line.
    let len = p.length();
    assert!(len > 12.0 && len < 16.0, "{len}");
}

#[test]
fn unreachable_targets_give_partial_paths_to_the_closest_point() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 20.0, 10.0, 0.0);
    // A closed room at x 12..18.
    block(&mut g, Vec3::new(12.0, 0.0, 2.0), Vec3::new(12.3, 2.5, 8.0));
    block(&mut g, Vec3::new(17.7, 0.0, 2.0), Vec3::new(18.0, 2.5, 8.0));
    block(&mut g, Vec3::new(12.0, 0.0, 2.0), Vec3::new(18.0, 2.5, 2.3));
    block(&mut g, Vec3::new(12.0, 0.0, 7.7), Vec3::new(18.0, 2.5, 8.0));
    let mesh = bake(g);
    let p = path(&mesh, Vec3::new(2.0, 0.0, 5.0), Vec3::new(13.5, 0.0, 5.0)).unwrap();
    assert!(p.partial);
    let end = p.end().unwrap();
    // The closest reachable point is just outside the west wall.
    assert!(
        (end.x - 11.6).abs() < 0.3 && (end.z - 5.0).abs() < 0.5,
        "{end}"
    );
    // A target far off the mesh is partial too.
    let p = path(&mesh, Vec3::new(2.0, 0.0, 5.0), Vec3::new(2.0, 0.0, 50.0)).unwrap();
    assert!(p.partial);
    assert!(p.end().unwrap().z < 10.0);
    // Without a start on the mesh there is no path at all.
    assert!(path(&mesh, Vec3::new(-50.0, 0.0, 5.0), Vec3::new(2.0, 0.0, 5.0)).is_none());
}

/// A cylinder no-go volume cuts a round hole (paths bend around it) and an L-shaped prism
/// paints its outline, not its bounding box.
#[test]
fn cylinder_and_prism_volumes_cut_and_paint_their_shape() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 20.0, 20.0, 0.0);
    g.volumes.push(AreaVolume {
        center: Vec3::new(10.0, 0.0, 10.0),
        rotation: Quat::IDENTITY,
        shape: AreaShape::Cylinder {
            radius: 2.0,
            half_height: 1.0,
        },
        area: 0,
    });
    // An L in the south-west corner: arms along x (z 1..3) and along z (x 1..3).
    g.volumes.push(AreaVolume {
        center: Vec3::new(1.0, 0.0, 1.0),
        rotation: Quat::IDENTITY,
        shape: AreaShape::Prism {
            points: vec![
                Vec2::new(0.0, 0.0),
                Vec2::new(7.0, 0.0),
                Vec2::new(7.0, 2.0),
                Vec2::new(2.0, 2.0),
                Vec2::new(2.0, 7.0),
                Vec2::new(0.0, 7.0),
            ],
            half_height: 1.0,
        },
        area: 2,
    });
    let mesh = bake(g);
    let filter = QueryFilter::default();
    let area_at = |p: Vec3| {
        let (r, q) = mesh
            .find_nearest_poly(p, Vec3::new(0.1, 1.0, 0.1), &filter)
            .unwrap_or_else(|| panic!("no polygon at {p}"));
        assert!(
            (q.x - p.x).abs() < 0.05 && (q.z - p.z).abs() < 0.05,
            "{p} -> {q}"
        );
        mesh.area_of(r).unwrap()
    };
    assert_eq!(area_at(Vec3::new(6.0, 0.0, 2.0)), 2, "long arm");
    assert_eq!(area_at(Vec3::new(2.0, 0.0, 6.0)), 2, "other arm");
    assert_eq!(
        area_at(Vec3::new(5.5, 0.0, 5.5)),
        1,
        "the L's notch stays default"
    );
    // The hole: nothing within the radius (+ the agent radius), a square's corner is free.
    let ext = Vec3::new(0.05, 1.0, 0.05);
    assert!(
        mesh.find_nearest_poly(Vec3::new(10.0, 0.0, 10.0), ext, &filter)
            .is_none()
    );
    assert!(
        mesh.find_nearest_poly(Vec3::new(11.3, 0.0, 11.3), ext, &filter)
            .is_none()
    );
    assert!(
        mesh.find_nearest_poly(Vec3::new(12.0, 0.0, 12.0), ext, &filter)
            .is_some(),
        "outside the circle (inside its bounding square)"
    );
    let p = path(&mesh, Vec3::new(5.0, 0.0, 10.0), Vec3::new(15.0, 0.0, 10.0)).unwrap();
    assert!(!p.partial && p.points.len() > 2, "{:?}", p.points);
    for c in &p.points {
        let d = Vec2::new(c.pos.x - 10.0, c.pos.z - 10.0).length();
        assert!(d > 2.0, "corner {} inside the hole", c.pos);
    }
}

#[test]
fn area_costs_change_the_route() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 20.0, 20.0, 0.0);
    // A wall in the middle with gaps north (z > 16) and south (z < 6).
    block(&mut g, Vec3::new(9.8, 0.0, 6.0), Vec3::new(10.2, 2.0, 16.0));
    // The southern gap is muddy.
    g.volumes.push(AreaVolume::new_box(
        Vec3::new(10.0, 0.0, 3.0),
        Default::default(),
        Vec3::new(3.0, 1.0, 3.0),
        2,
    ));
    let mesh = bake(g);
    let from = Vec3::new(3.0, 0.0, 8.0);
    let to = Vec3::new(17.0, 0.0, 8.0);
    let mut q = NavQuery::default();
    let ext = Vec3::new(1.0, 1.0, 1.0);
    let cheap = QueryFilter::default();
    let p = q.find_path(&mesh, from, to, ext, &cheap).unwrap();
    assert!(
        p.points.iter().any(|c| c.pos.z < 6.0),
        "short route through the south: {:?}",
        p.points
    );
    let mut muddy = QueryFilter::default();
    muddy.costs[2] = 10.0;
    let p = q.find_path(&mesh, from, to, ext, &muddy).unwrap();
    assert!(!p.partial);
    assert!(
        p.points.iter().any(|c| c.pos.z > 16.0),
        "avoids the mud: {:?}",
        p.points
    );
    // Excluding the area entirely and blocking the north leaves no full path.
    let mut no_mud = QueryFilter::default();
    no_mud.include &= !(1 << 2);
    let p = q.find_path(&mesh, from, to, ext, &no_mud).unwrap();
    assert!(
        p.points.iter().all(|c| c.pos.z > 5.5 || c.pos.x < 6.5),
        "{:?}",
        p.points
    );
}

#[test]
fn off_mesh_links_bridge_gaps_one_way_or_both() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 6.0, 6.0, 0.0);
    floor(&mut g, 9.0, 0.0, 15.0, 6.0, 0.0);
    let mut mesh = bake(g);
    let (a, b) = (Vec3::new(2.0, 0.0, 3.0), Vec3::new(13.0, 0.0, 3.0));
    assert!(
        path(&mesh, a, b).unwrap().partial,
        "the gap is not walkable"
    );
    let link = OffMeshLink {
        start: Vec3::new(5.4, 0.0, 3.0),
        end: Vec3::new(9.6, 0.0, 3.0),
        radius: 0.5,
        bidirectional: false,
        cost: 1.0,
        area: 1,
        kind: LinkKind::Straight,
        user_id: 7,
    };
    mesh.set_off_mesh_links(vec![link]);
    let p = path(&mesh, a, b).unwrap();
    assert!(!p.partial, "{:?}", p.points);
    let kinds: Vec<PointKind> = p.points.iter().map(|c| c.kind).collect();
    assert!(
        kinds.contains(&PointKind::LinkStart) && kinds.contains(&PointKind::LinkEnd),
        "{kinds:?}"
    );
    let ls = p
        .points
        .iter()
        .find(|c| c.kind == PointKind::LinkStart)
        .unwrap();
    assert_eq!(mesh.link_node(ls.node).unwrap().0.user_id, 7);
    // One-way: the way back is not possible.
    assert!(path(&mesh, b, a).unwrap().partial);
    mesh.set_off_mesh_links(vec![OffMeshLink {
        bidirectional: true,
        ..link
    }]);
    assert!(!path(&mesh, b, a).unwrap().partial);
    // Excluding the link's area disables it.
    let mut f = QueryFilter::default();
    mesh.set_off_mesh_links(vec![OffMeshLink { area: 5, ..link }]);
    f.include &= !(1 << 5);
    let p = NavQuery::default()
        .find_path(&mesh, a, b, Vec3::ONE, &f)
        .unwrap();
    assert!(p.partial);
}

#[test]
fn jump_links_cost_their_arc_length() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 6.0, 12.0, 0.0);
    floor(&mut g, 9.0, 0.0, 15.0, 12.0, 0.0);
    let mut mesh = bake(g);
    let (a, b) = (Vec3::new(3.0, 0.0, 6.0), Vec3::new(12.0, 0.0, 6.0));
    let link = |z: f32, kind: LinkKind, user_id: u64| OffMeshLink {
        start: Vec3::new(5.4, 0.0, z),
        end: Vec3::new(9.6, 0.0, z),
        radius: 0.5,
        bidirectional: true,
        cost: 1.0,
        area: 1,
        kind,
        user_id,
    };
    // A high jump straight across, or a walkable bridge 4 m to the side: the arc is long
    // enough that the detour wins.
    mesh.set_off_mesh_links(vec![
        link(6.0, LinkKind::Jump { height: 6.0 }, 1),
        link(10.0, LinkKind::Straight, 2),
    ]);
    let p = path(&mesh, a, b).unwrap();
    let ls = p
        .points
        .iter()
        .find(|c| c.kind == PointKind::LinkStart)
        .unwrap();
    assert_eq!(
        mesh.link_node(ls.node).unwrap().0.user_id,
        2,
        "{:?}",
        p.points
    );
    assert!(
        (p.length_on(&mesh) - p.length()).abs() < 1e-4,
        "straight links count as lines"
    );
    // A low hop is shorter than the detour: taken, and its arc counts in the length.
    mesh.set_off_mesh_links(vec![
        link(6.0, LinkKind::Jump { height: 0.3 }, 1),
        link(10.0, LinkKind::Straight, 2),
    ]);
    let p = path(&mesh, a, b).unwrap();
    let ls = p
        .points
        .iter()
        .find(|c| c.kind == PointKind::LinkStart)
        .unwrap();
    assert_eq!(mesh.link_node(ls.node).unwrap().0.user_id, 1);
    let arc = mesh.link_length(ls.node).unwrap();
    let c = mesh.link_connections()[0];
    assert!(
        (arc - LinkKind::Jump { height: 0.3 }.length(c.start, c.end)).abs() < 1e-5
            && arc > c.start.distance(c.end)
    );
    assert!(p.length_on(&mesh) > p.length() + 0.01);
    // Unusable jump heights drop the link.
    mesh.set_off_mesh_links(vec![link(6.0, LinkKind::Jump { height: f32::NAN }, 1)]);
    assert!(mesh.off_mesh_links().is_empty());
    assert!(path(&mesh, a, b).unwrap().partial);
}

#[test]
fn obstacles_carve_and_uncarve_deterministically() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 20.0, 10.0, 0.0);
    let builder = NavMeshBuilder::new(config(), g, None).unwrap();
    let (mut mesh, _) = builder.bake(&[], 0).unwrap();
    let original = encode(&mesh);
    let (a, b) = (Vec3::new(2.0, 0.0, 5.0), Vec3::new(18.0, 0.0, 5.0));
    let straight = path(&mesh, a, b).unwrap();
    assert_eq!(straight.points.len(), 2);
    let obstacle = Obstacle {
        center: Vec3::new(10.0, 0.5, 5.0),
        rotation: Default::default(),
        shape: ObstacleShape::Box {
            half_extents: Vec3::new(1.0, 1.0, 2.0),
        },
    };
    let version = mesh.version();
    let rebaked = builder
        .rebake_region(&mut mesh, &[obstacle.aabb()], &[obstacle], 0)
        .unwrap();
    assert!(
        !rebaked.is_empty()
            && rebaked.len() < builder.grid().tiles_x as usize * builder.grid().tiles_z as usize
    );
    assert!(mesh.version() > version);
    assert!(
        on_mesh(&mesh, Vec3::new(10.0, 0.0, 5.0), Vec3::new(0.3, 1.0, 0.3)).is_none(),
        "carved"
    );
    let around = path(&mesh, a, b).unwrap();
    assert!(!around.partial && around.points.len() > 2 && around.length() > straight.length());
    // A cylinder carves too.
    let pillar = Obstacle {
        center: Vec3::new(5.0, 1.0, 5.0),
        rotation: Default::default(),
        shape: ObstacleShape::Cylinder {
            radius: 0.8,
            half_height: 1.0,
        },
    };
    builder
        .rebake_region(&mut mesh, &[pillar.aabb()], &[obstacle, pillar], 0)
        .unwrap();
    assert!(on_mesh(&mesh, Vec3::new(5.0, 0.0, 5.0), Vec3::new(0.3, 1.0, 0.3)).is_none());
    // Removing both restores the exact original mesh.
    builder
        .rebake_region(&mut mesh, &[obstacle.aabb(), pillar.aabb()], &[], 0)
        .unwrap();
    assert_eq!(encode(&mesh), original);
}

#[test]
fn tiles_baked_on_another_thread_install_like_a_rebake() {
    fn shareable<T: Send + Sync>() {}
    shareable::<NavMeshBuilder>();
    shareable::<ember_navigation::NavMesh>();
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 20.0, 10.0, 0.0);
    let builder = std::sync::Arc::new(NavMeshBuilder::new(config(), g, None).unwrap());
    let (mut synced, _) = builder.bake(&[], 1).unwrap();
    let mut deferred = synced.clone();
    let obstacle = Obstacle {
        center: Vec3::new(10.0, 0.5, 5.0),
        rotation: Default::default(),
        shape: ObstacleShape::Box {
            half_extents: Vec3::new(1.0, 1.0, 2.0),
        },
    };
    let coords = builder
        .rebake_region(&mut synced, &[obstacle.aabb()], &[obstacle], 1)
        .unwrap();
    assert_eq!(builder.tiles_touching_any(&[obstacle.aabb()]), coords);
    // Bake the same tiles on a worker while the old ones stay in use.
    let worker = {
        let builder = builder.clone();
        let coords = coords.clone();
        std::thread::spawn(move || {
            coords
                .iter()
                .map(|&(x, z)| builder.bake_tile(x, z, &[obstacle]).unwrap())
                .collect::<Vec<_>>()
        })
    };
    let before = encode(&deferred);
    let tiles = worker.join().unwrap();
    assert_eq!(
        encode(&deferred),
        before,
        "nothing changes until the install"
    );
    assert_eq!(deferred.set_tiles(tiles), 0);
    assert_eq!(encode(&deferred), encode(&synced));
}

#[test]
fn raycast_stops_at_walls() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 20.0, 10.0, 0.0);
    block(&mut g, Vec3::new(9.8, 0.0, 0.0), Vec3::new(10.2, 2.0, 7.0));
    let mesh = bake(g);
    let f = QueryFilter::default();
    let (start, sp) = mesh
        .find_nearest_poly(Vec3::new(3.0, 0.0, 3.0), Vec3::ONE, &f)
        .unwrap();
    let hit = raycast(&mesh, start, sp, Vec3::new(17.0, 0.0, 3.0), &f).unwrap();
    assert!(hit.hit);
    assert!(
        (hit.point.x - (9.8 - config().agent_radius)).abs() < 0.2,
        "{:?}",
        hit.point
    );
    assert!(hit.normal.x < -0.9, "{:?}", hit.normal);
    assert!(hit.t > 0.0 && hit.t < 1.0);
    // Past the wall's end the line is clear.
    let (start, sp) = mesh
        .find_nearest_poly(Vec3::new(3.0, 0.0, 8.5), Vec3::ONE, &f)
        .unwrap();
    let clear = raycast(&mesh, start, sp, Vec3::new(17.0, 0.0, 8.8), &f).unwrap();
    assert!(!clear.hit, "{clear:?}");
    assert!(clear.path.len() > 1);
}

#[test]
fn nearest_and_random_points_lie_on_the_mesh() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 10.0, 10.0, 0.0);
    floor(&mut g, 20.0, 0.0, 30.0, 10.0, 0.0);
    let mesh = bake(g);
    let f = QueryFilter::default();
    let mut rng = NavRng::new(42);
    let mut sides = [0; 2];
    for _ in 0..200 {
        let (r, p) = random_point(&mesh, &f, &mut rng).unwrap();
        assert!(mesh.is_valid(r));
        assert!(p.y.abs() < 0.2);
        assert!(
            (0.0..=10.0).contains(&p.x) || (20.0..=30.0).contains(&p.x),
            "{p}"
        );
        sides[usize::from(p.x > 15.0)] += 1;
    }
    assert!(sides[0] > 50 && sides[1] > 50, "{sides:?}");
    // Reachable random points stay on the start's island and within the radius.
    let (start, sp) = mesh
        .find_nearest_poly(Vec3::new(5.0, 0.0, 5.0), Vec3::ONE, &f)
        .unwrap();
    let mut q = NavQuery::default();
    for _ in 0..50 {
        let (_, p) = q
            .random_point_around(&mesh, start, sp, 3.0, &f, &mut rng)
            .unwrap();
        assert!(p.x <= 10.0, "{p}");
    }
    // Same seed, same points.
    let mut r1 = NavRng::new(9);
    let mut r2 = NavRng::new(9);
    assert_eq!(
        random_point(&mesh, &f, &mut r1),
        random_point(&mesh, &f, &mut r2)
    );
    let near = on_mesh(&mesh, Vec3::new(15.0, 0.0, 5.0), Vec3::new(6.0, 1.0, 1.0)).unwrap();
    assert!(
        (near.x - 9.6).abs() < 0.15 || (near.x - 20.4).abs() < 0.15,
        "{near}"
    );
}

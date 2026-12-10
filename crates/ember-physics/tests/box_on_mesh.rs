//! Boxes resting on triangle meshes (a vehicle's chassis over Truck Town's
//! roads, crates on a level mesh). The patched parry (`third_party/README.md`)
//! keeps each nearby triangle's internal-edge normal constraints in the
//! pair's workspace while the box stays in the same neighbourhood, instead of
//! normalizing them again every step; the manifolds must be exactly the ones
//! a fresh workspace computes. `box_on_mesh_narrow_phase` measures the pair.

use rapier3d::parry::math::{Pose, Vector};
use rapier3d::parry::query::{
    ContactManifold, ContactManifoldsWorkspace, DefaultQueryDispatcher, PersistentQueryDispatcher,
};
use rapier3d::parry::shape::{Cuboid, TriMesh, TriMeshFlags};

/// A `cells`×`cells` grid of `cell`-metre squares, two triangles each, whose
/// heights vary by up to `bump` so neighbouring triangles have different
/// normals and internal edges.
fn grid(cells: usize, cell: f32, bump: f32) -> TriMesh {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for j in 0..=cells {
        for i in 0..=cells {
            let h = ((i * 7 + j * 13) % 5) as f32 / 4.0 * bump;
            vertices.push(Vector::new(i as f32 * cell, h, j as f32 * cell));
        }
    }
    let row = (cells + 1) as u32;
    for j in 0..cells as u32 {
        for i in 0..cells as u32 {
            let a = j * row + i;
            indices.push([a, a + row, a + 1]);
            indices.push([a + 1, a + row, a + row + 1]);
        }
    }
    TriMesh::with_flags(vertices, indices, TriMeshFlags::FIX_INTERNAL_EDGES).unwrap()
}

/// The pose of the `k`-th test box at time `s`: drifting and slightly
/// tilted, either just touching the mesh or hovering a little above it.
fn box_pose(k: usize, s: f32) -> Pose {
    let x = 5.0 + (k % 8) as f32 * 9.0 + (s * 0.004 + k as f32).sin() * 3.0;
    let z = 5.0 + (k / 8) as f32 * 9.0 + (s * 0.002) % 10.0;
    let y = if k.is_multiple_of(6) {
        0.505
    } else {
        0.75 + 0.05 * (s * 0.05 + k as f32).sin()
    };
    let tilt = Vector::new(
        0.03 * (s * 0.03 + k as f32).sin(),
        0.5 * k as f32 + s * 0.001,
        0.02 * (s * 0.07).cos(),
    );
    Pose::new(Vector::new(x, y, z), tilt)
}

/// The manifolds of a box against a mesh, the mesh first or the box first
/// (`flipped`), as rapier's narrow phase asks for them.
fn manifolds(
    mesh: &TriMesh,
    cuboid: &Cuboid,
    pos_box: &Pose,
    flipped: bool,
    manifolds: &mut Vec<ContactManifold<(), ()>>,
    workspace: &mut Option<ContactManifoldsWorkspace>,
) {
    let dispatcher = DefaultQueryDispatcher;
    if flipped {
        dispatcher
            .contact_manifolds(
                &pos_box.inverse(),
                cuboid,
                mesh,
                0.002,
                manifolds,
                workspace,
            )
            .unwrap();
    } else {
        dispatcher
            .contact_manifolds(pos_box, mesh, cuboid, 0.002, manifolds, workspace)
            .unwrap();
    }
}

/// Every contact's bits, manifold by manifold (each with its triangle), for
/// exact comparisons. Manifolds without contacts are left out: a reused
/// workspace keeps the triangles of a slightly larger neighbourhood.
fn contact_bits(manifolds: &[ContactManifold<(), ()>]) -> Vec<u32> {
    let mut bits = Vec::new();
    for m in manifolds.iter().filter(|m| !m.points.is_empty()) {
        bits.extend([m.subshape1, m.subshape2]);
        bits.extend(
            [m.local_n1, m.local_n2]
                .iter()
                .flat_map(|n| n.to_array())
                .map(f32::to_bits),
        );
        for p in &m.points {
            bits.extend(
                [p.local_p1, p.local_p2]
                    .iter()
                    .flat_map(|v| v.to_array())
                    .chain([p.dist])
                    .map(f32::to_bits),
            );
        }
    }
    bits
}

#[test]
fn reused_workspace_gives_the_manifolds_of_a_fresh_one() {
    let mesh = grid(40, 2.0, 0.08);
    let cuboid = Cuboid::new(Vector::new(0.9, 0.5, 2.2));
    let mut reused = 0;
    let mut contacts = 0;
    for k in 0..48 {
        for flipped in [false, true] {
            let mut kept: Vec<ContactManifold<(), ()>> = Vec::new();
            let mut workspace = None;
            for step in 0..60 {
                let pose = box_pose(k, step as f32 * 2.0);
                // Forget the previous contacts so nothing is carried over but
                // the workspace (the nearby triangles and their constraints).
                for m in &mut kept {
                    m.points.clear();
                }
                manifolds(&mesh, &cuboid, &pose, flipped, &mut kept, &mut workspace);
                let mut fresh = Vec::new();
                manifolds(&mesh, &cuboid, &pose, flipped, &mut fresh, &mut None);
                assert_eq!(
                    contact_bits(&kept),
                    contact_bits(&fresh),
                    "box {k}, step {step}, flipped {flipped}"
                );
                if step > 0 && kept.len() != fresh.len() {
                    reused += 1;
                }
                contacts += kept.iter().map(|m| m.points.len()).sum::<usize>();
            }
        }
    }
    // Steps whose kept neighbourhood is visibly the older, larger one (a
    // lower bound of the steps that reused the workspace's constraints).
    assert!(reused > 100, "the workspace was reused {reused} times");
    assert!(contacts > 1000, "only {contacts} contacts");
}

/// The narrow phase of 64 boxes over a mesh (most nearby triangles are
/// rejected by the box's face axes, a few touch), in ns a box–mesh pair.
///
/// `cargo test --release -p ember-physics --test box_on_mesh -- --ignored --nocapture`
#[test]
#[ignore = "performance measurement; run in release"]
fn box_on_mesh_narrow_phase() {
    let mesh = grid(40, 2.0, 0.008);
    let cuboid = Cuboid::new(Vector::new(0.9, 0.5, 2.2));
    let boxes = 64;
    let mut kept: Vec<Vec<ContactManifold<(), ()>>> = vec![Vec::new(); boxes];
    let mut workspaces: Vec<Option<ContactManifoldsWorkspace>> = vec![None; boxes];
    let mut times = Vec::new();
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for run in 0..9 {
        let start = std::time::Instant::now();
        for step in 0..2000 {
            let s = (run * 2000 + step) as f32;
            for k in 0..boxes {
                let (m, w) = (&mut kept[k], &mut workspaces[k]);
                manifolds(&mesh, &cuboid, &box_pose(k, s), k % 2 == 1, m, w);
                for p in m.iter().flat_map(|m| &m.points) {
                    hash = (hash ^ u64::from(p.dist.to_bits())).wrapping_mul(0x0100_0000_01b3);
                }
            }
        }
        times.push(start.elapsed().as_nanos() as f64 / (2000 * boxes) as f64);
    }
    times.sort_by(f64::total_cmp);
    eprintln!(
        "BENCH box_on_mesh ns_per_pair_p50={:.1} min={:.1} hash={hash:016x}",
        times[times.len() / 2],
        times[0]
    );
}

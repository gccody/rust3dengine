//! Facing groups: the triangles of a mesh sorted by the axis-aligned direction they face,
//! so a draw can leave out the directions that face away from the camera.
//!
//! The rasterizer already discards back faces, but only after the vertex shader has run on
//! their corners, and in a block world that is nearly half the geometry: of the walls and
//! steps of a terrain, those facing away from the camera are drawn, transformed and thrown
//! away every frame. Faces that lie in a plane perpendicular to an axis (every face of a
//! voxel mesh, most of an architectural one) all face away together once the camera is on
//! the far side of the outermost of their planes, which one comparison per direction
//! decides. So when most of a mesh is such faces, its index buffer is uploaded sorted into
//! seven groups (six directions, then everything else) and each single-sided draw of it
//! draws only the groups that can face the camera, as at most four index ranges.
//!
//! What is left out would all have been culled: a face is back facing when the camera is
//! behind its plane, and a group is left out only when the camera is behind (or in) the
//! plane of every face in it, in the mesh's own space (affine maps keep which side of a
//! plane a point is on, mirrored or not). The image is the same, triangle for triangle.

use glam::Vec3;

use crate::mesh::Vertex;

/// The groups in index-buffer order: -Y, +X, +Z, +Y, other, -Z, -X. A camera outside a
/// mesh sees one direction of each axis; this order keeps the common sets (above the
/// mesh: +Y and other, with +X/+Z or -Z/-X) in one range, the rest in two.
const ORDER: [Group; 7] = [
    Group::Axis(1, false),
    Group::Axis(0, true),
    Group::Axis(2, true),
    Group::Axis(1, true),
    Group::Other,
    Group::Axis(2, false),
    Group::Axis(0, false),
];

/// Triangles below which a mesh is not worth grouping (a draw call per group would cost
/// more than the vertices it saves).
const MIN_TRIANGLES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    /// Faces whose normal is along axis `0` (x, y, z), positive when `1`.
    Axis(usize, bool),
    /// Every other face (and degenerate ones): always drawn.
    Other,
}

/// A mesh's facing groups: index ranges in [`ORDER`] and where each direction's faces are.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FacingGroups {
    /// First index and index count of each group, in [`ORDER`].
    ranges: [(u32, u32); 7],
    /// For each direction group (in [`ORDER`], `Other` unused): the plane coordinate along
    /// the axis that the camera must be beyond for any face of the group to face it (the
    /// smallest for a positive direction, the largest for a negative one).
    planes: [f32; 7],
    /// A distance below which the camera counts as being on a plane (rounding).
    epsilon: f32,
}

impl FacingGroups {
    /// Sorts the triangles of `indices` into facing groups when at least half of them are
    /// axis aligned (and there are enough to matter): the reordered indices and the groups.
    /// `None` keeps the mesh as it is.
    pub(crate) fn build(vertices: &[Vertex], indices: &[u32]) -> Option<(Vec<u32>, Self)> {
        let triangles = indices.len() / 3;
        if triangles < MIN_TRIANGLES || !indices.len().is_multiple_of(3) {
            return None;
        }
        let position = |i: u32| vertices.get(i as usize).map(|v| Vec3::from(v.position));
        let mut groups: Vec<u8> = Vec::with_capacity(triangles);
        let mut counts = [0u32; 7];
        let mut planes = [f32::NAN; 7];
        let mut extent = 0.0f32;
        for tri in indices.as_chunks::<3>().0 {
            let (Some(a), Some(b), Some(c)) =
                (position(tri[0]), position(tri[1]), position(tri[2]))
            else {
                return None;
            };
            extent = extent.max(a.abs().max_element());
            let slot = match classify(a, b, c) {
                Group::Other => 4,
                group => ORDER.iter().position(|g| *g == group).unwrap_or(4),
            };
            if let Group::Axis(axis, positive) = ORDER[slot] {
                // The plane the camera must be beyond: the extreme corner of the face, so
                // rounding in a slightly uneven face cannot hide it.
                let coords = [a[axis], b[axis], c[axis]];
                let plane = if positive {
                    coords.into_iter().fold(f32::INFINITY, f32::min)
                } else {
                    coords.into_iter().fold(f32::NEG_INFINITY, f32::max)
                };
                let p = &mut planes[slot];
                *p = match (p.is_nan(), positive) {
                    (true, _) => plane,
                    (false, true) => p.min(plane),
                    (false, false) => p.max(plane),
                };
            }
            counts[slot] += 1;
            groups.push(slot as u8);
        }
        if (counts[4] as usize) * 2 > triangles {
            return None;
        }
        let mut ranges = [(0u32, 0u32); 7];
        let mut start = 0u32;
        for (range, count) in ranges.iter_mut().zip(counts) {
            *range = (start, count * 3);
            start += count * 3;
        }
        let mut next: [u32; 7] = ranges.map(|(first, _)| first);
        let mut sorted = vec![0u32; indices.len()];
        for (tri, &slot) in indices.as_chunks::<3>().0.iter().zip(&groups) {
            let at = next[slot as usize] as usize;
            sorted[at..at + 3].copy_from_slice(tri);
            next[slot as usize] += 3;
        }
        Some((
            sorted,
            Self {
                ranges,
                planes,
                epsilon: extent.max(1.0) * 1e-5,
            },
        ))
    }

    /// The index ranges (first index, count; at most four, in buffer order) that hold every
    /// face that can face a camera at `eye` in the mesh's space.
    pub(crate) fn visible_ranges(&self, eye: Vec3) -> ([(u32, u32); 4], usize) {
        let mut out = [(0u32, 0u32); 4];
        let mut n = 0usize;
        for (slot, group) in ORDER.iter().enumerate() {
            let (first, count) = self.ranges[slot];
            if count == 0 {
                continue;
            }
            let shown = match *group {
                Group::Other => true,
                Group::Axis(axis, true) => eye[axis] > self.planes[slot] - self.epsilon,
                Group::Axis(axis, false) => eye[axis] < self.planes[slot] + self.epsilon,
            };
            if !shown {
                continue;
            }
            if n > 0 && out[n - 1].0 + out[n - 1].1 == first {
                out[n - 1].1 += count;
            } else if n < out.len() {
                out[n] = (first, count);
                n += 1;
            } else {
                // Unreachable with seven groups in this order; draw everything after the
                // last range rather than lose a face.
                let last = &mut out[n - 1];
                last.1 = first + count - last.0;
            }
        }
        (out, n)
    }

    /// Indices in the groups that a camera at `eye` cannot see.
    #[cfg(test)]
    fn hidden_indices(&self, eye: Vec3) -> u32 {
        let total: u32 = self.ranges.iter().map(|r| r.1).sum();
        let (ranges, n) = self.visible_ranges(eye);
        total - ranges[..n].iter().map(|r| r.1).sum::<u32>()
    }
}

/// The group of triangle (a, b, c): the axis its geometric normal (counter-clockwise
/// winding) points along when the other two components vanish, else [`Group::Other`].
fn classify(a: Vec3, b: Vec3, c: Vec3) -> Group {
    let n = (b - a).cross(c - a);
    let len = n.length();
    if !len.is_finite() || len <= 0.0 {
        return Group::Other;
    }
    let tolerance = len * 1e-6;
    for axis in 0..3 {
        let others = [(axis + 1) % 3, (axis + 2) % 3];
        if others.iter().all(|&o| n[o].abs() <= tolerance) {
            return Group::Axis(axis, n[axis] > 0.0);
        }
    }
    Group::Other
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::MeshData;
    use glam::Vec2;

    /// A row of `n` unit cubes along x (12 axis-aligned triangles each).
    fn cubes(n: usize) -> MeshData {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let cube = MeshData::cube(1.0);
        for i in 0..n {
            let base = vertices.len() as u32;
            for v in &cube.vertices {
                let mut v = *v;
                v.position[0] += i as f32 * 2.0;
                vertices.push(v);
            }
            indices.extend(cube.indices.iter().map(|i| i + base));
        }
        MeshData::new(vertices, indices)
    }

    #[test]
    fn axis_aligned_faces_are_grouped_by_direction() {
        let mesh = cubes(8);
        let (sorted, groups) = FacingGroups::build(&mesh.vertices, &mesh.indices).unwrap();
        // The same triangles, in another order.
        let key = |idx: &[u32]| {
            let mut t: Vec<[u32; 3]> = idx.as_chunks::<3>().0.to_vec();
            t.sort_unstable();
            t
        };
        assert_eq!(key(&sorted), key(&mesh.indices));
        // 16 triangles in each direction, none other.
        for (slot, (_, count)) in groups.ranges.iter().enumerate() {
            assert_eq!(*count, if slot == 4 { 0 } else { 48 }, "group {slot}");
        }
        // +X faces start at x = 0.5 (the first cube's), -X faces end at x = 13.5.
        assert_eq!(groups.planes[1], 0.5);
        assert_eq!(groups.planes[6], 14.0 - 0.5);
    }

    #[test]
    fn hidden_groups_are_exactly_the_back_facing_ones() {
        let mesh = cubes(8);
        let (sorted, groups) = FacingGroups::build(&mesh.vertices, &mesh.indices).unwrap();
        let eyes = [
            Vec3::new(-5.0, 3.0, 4.0),
            Vec3::new(30.0, 3.0, -4.0),
            Vec3::new(7.0, 3.0, 4.0),
            Vec3::new(7.0, -3.0, 0.2),
            Vec3::new(-5.0, -3.0, -4.0),
            Vec3::new(7.0, 0.0, 0.0),
        ];
        for eye in eyes {
            let (ranges, n) = groups.visible_ranges(eye);
            assert!((1..=4).contains(&n));
            let drawn: Vec<u32> = ranges[..n]
                .iter()
                .flat_map(|&(first, count)| {
                    sorted[first as usize..(first + count) as usize].to_vec()
                })
                .collect();
            // Every front-facing triangle is drawn.
            for tri in sorted.as_chunks::<3>().0 {
                let p = |i: u32| Vec3::from(mesh.vertices[i as usize].position);
                let (a, b, c) = (p(tri[0]), p(tri[1]), p(tri[2]));
                let front = (b - a).cross(c - a).dot(eye - a) > 0.0;
                if front {
                    assert!(
                        drawn.as_chunks::<3>().0.contains(tri),
                        "front face {tri:?} left out for eye {eye}"
                    );
                }
            }
            // From outside the row on two axes, a third or more is left out.
            if !(0.0..14.0).contains(&eye.x) {
                assert!(
                    groups.hidden_indices(eye) >= sorted.len() as u32 / 3,
                    "{eye}"
                );
            }
        }
        // Above and to one side: one range.
        assert_eq!(groups.visible_ranges(Vec3::new(30.0, 5.0, 5.0)).1, 1);
    }

    #[test]
    fn small_or_mostly_curved_meshes_are_left_alone() {
        let cube = MeshData::cube(1.0);
        assert!(FacingGroups::build(&cube.vertices, &cube.indices).is_none());
        let sphere = MeshData::uv_sphere(1.0, 32, 16);
        assert!(FacingGroups::build(&sphere.vertices, &sphere.indices).is_none());
        // A plane is axis aligned: grouped (all +Y).
        let plane = MeshData::plane(Vec2::splat(4.0), 8);
        let (_, groups) = FacingGroups::build(&plane.vertices, &plane.indices).unwrap();
        assert_eq!(groups.ranges[3].1 as usize, plane.indices.len());
        // From below, nothing of it can be seen.
        assert_eq!(groups.visible_ranges(Vec3::new(0.0, -1.0, 0.0)).1, 0);
        // Out-of-range indices are not grouped (validation rejects them anyway).
        let mut bad = cubes(8);
        bad.indices[0] = 10_000;
        assert!(FacingGroups::build(&bad.vertices, &bad.indices).is_none());
    }
}

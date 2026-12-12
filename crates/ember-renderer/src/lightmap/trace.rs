//! Ray casts against a static triangle soup: a binned-SAH bounding volume hierarchy.
//!
//! The lightmap bake casts hundreds of millions of rays at the same, unchanging triangles,
//! so the hierarchy is built once (binned surface-area heuristic, 12 bins per axis, leaves
//! of at most four triangles) and flattened into one array traversed with a small stack,
//! nearest child first. Triangles are tested two-sided (Möller–Trumbore); a hit reports
//! whether it struck the back, which the bake uses to find texels inside geometry.

use glam::Vec3;

/// Most triangles in a leaf.
const LEAF_SIZE: usize = 4;
/// SAH bins per axis.
const BINS: usize = 12;

#[derive(Clone, Copy, Debug)]
struct Node {
    min: Vec3,
    max: Vec3,
    /// Interior: index of the left child (the right one follows it). Leaf: first triangle.
    first: u32,
    /// Triangles of a leaf; 0 for interior nodes.
    count: u32,
}

/// A triangle prepared for intersection.
#[derive(Clone, Copy, Debug)]
struct Tri {
    v0: Vec3,
    e1: Vec3,
    e2: Vec3,
}

/// A ray hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// Distance along the (unit) ray.
    pub t: f32,
    /// Index of the triangle in the list given to [`Bvh::build`].
    pub triangle: u32,
    /// Barycentric coordinates of the hit (weights of the second and third vertex).
    pub u: f32,
    /// See [`Self::u`].
    pub v: f32,
    /// The ray struck the triangle's back (its winding is clockwise seen from the ray).
    pub back: bool,
}

/// A bounding volume hierarchy over triangles (see the module docs).
#[derive(Clone, Debug, Default)]
pub struct Bvh {
    nodes: Vec<Node>,
    tris: Vec<Tri>,
    /// Original index of each triangle in `tris`.
    ids: Vec<u32>,
}

impl Bvh {
    /// Builds the hierarchy. Triangles with non-finite corners are left out.
    #[must_use]
    pub fn build(triangles: &[[Vec3; 3]]) -> Self {
        let mut items: Vec<(u32, Vec3, Vec3, Vec3)> = triangles
            .iter()
            .enumerate()
            .filter(|(_, t)| t.iter().all(|p| p.is_finite()))
            .map(|(i, t)| {
                let lo = t[0].min(t[1]).min(t[2]);
                let hi = t[0].max(t[1]).max(t[2]);
                (i as u32, lo, hi, (lo + hi) * 0.5)
            })
            .collect();
        let mut bvh = Self::default();
        if items.is_empty() {
            return bvh;
        }
        bvh.nodes.push(Node {
            min: Vec3::ZERO,
            max: Vec3::ZERO,
            first: 0,
            count: 0,
        });
        // (node, start, end) ranges still to split.
        let mut stack = vec![(0usize, 0usize, items.len())];
        while let Some((node, start, end)) = stack.pop() {
            let slice = &mut items[start..end];
            let (lo, hi) = slice.iter().fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(lo, hi), it| (lo.min(it.1), hi.max(it.2)),
            );
            bvh.nodes[node].min = lo;
            bvh.nodes[node].max = hi;
            let split = if slice.len() <= LEAF_SIZE {
                None
            } else {
                sah_split(slice)
            };
            let Some(mid) = split else {
                bvh.nodes[node].first = start as u32;
                bvh.nodes[node].count = (end - start) as u32;
                continue;
            };
            let left = bvh.nodes.len();
            for _ in 0..2 {
                bvh.nodes.push(Node {
                    min: Vec3::ZERO,
                    max: Vec3::ZERO,
                    first: 0,
                    count: 0,
                });
            }
            bvh.nodes[node].first = left as u32;
            stack.push((left, start, start + mid));
            stack.push((left + 1, start + mid, end));
        }
        bvh.ids = items.iter().map(|it| it.0).collect();
        bvh.tris = items
            .iter()
            .map(|it| {
                let t = triangles[it.0 as usize];
                Tri {
                    v0: t[0],
                    e1: t[1] - t[0],
                    e2: t[2] - t[0],
                }
            })
            .collect();
        bvh
    }

    /// Number of triangles in the hierarchy.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.tris.len()
    }

    /// The nearest hit along the ray from `origin` in unit direction `dir`, closer than
    /// `t_max`.
    #[must_use]
    pub fn intersect(&self, origin: Vec3, dir: Vec3, t_max: f32) -> Option<Hit> {
        self.traverse(origin, dir, t_max, false, &|_, _, _| true)
    }

    /// Whether anything lies on the ray closer than `t_max` (shadow rays).
    #[must_use]
    pub fn occluded(&self, origin: Vec3, dir: Vec3, t_max: f32) -> bool {
        self.traverse(origin, dir, t_max, true, &|_, _, _| true)
            .is_some()
    }

    /// [`Self::intersect`] over the triangles `accept` keeps: it is asked with the
    /// triangle's id and the hit's `u`, `v` (see [`Hit`]) and returns `false` for hits
    /// that do not count (a hole of an alpha-tested surface, geometry the ray does not
    /// see).
    #[must_use]
    pub fn intersect_filtered(
        &self,
        origin: Vec3,
        dir: Vec3,
        t_max: f32,
        accept: &impl Fn(u32, f32, f32) -> bool,
    ) -> Option<Hit> {
        self.traverse(origin, dir, t_max, false, accept)
    }

    /// [`Self::occluded`] over the triangles `accept` keeps (see
    /// [`Self::intersect_filtered`]).
    #[must_use]
    pub fn occluded_filtered(
        &self,
        origin: Vec3,
        dir: Vec3,
        t_max: f32,
        accept: &impl Fn(u32, f32, f32) -> bool,
    ) -> bool {
        self.traverse(origin, dir, t_max, true, accept).is_some()
    }

    fn traverse(
        &self,
        origin: Vec3,
        dir: Vec3,
        t_max: f32,
        any: bool,
        accept: &impl Fn(u32, f32, f32) -> bool,
    ) -> Option<Hit> {
        if self.nodes.is_empty() {
            return None;
        }
        let inv = Vec3::ONE / dir;
        let mut best: Option<Hit> = None;
        let mut limit = t_max;
        let mut stack = [0u32; 64];
        let mut top = 1;
        while top > 0 {
            top -= 1;
            let node = &self.nodes[stack[top] as usize];
            if slab(node, origin, inv, limit).is_none() {
                continue;
            }
            if node.count > 0 {
                let first = node.first as usize;
                for i in first..first + node.count as usize {
                    if let Some((t, u, v, back)) = hit_triangle(&self.tris[i], origin, dir)
                        && t < limit
                        && accept(self.ids[i], u, v)
                    {
                        limit = t;
                        best = Some(Hit {
                            t,
                            triangle: self.ids[i],
                            u,
                            v,
                            back,
                        });
                        if any {
                            return best;
                        }
                    }
                }
                continue;
            }
            let (a, b) = (node.first, node.first + 1);
            let ta = slab(&self.nodes[a as usize], origin, inv, limit);
            let tb = slab(&self.nodes[b as usize], origin, inv, limit);
            // Push the farther child first so the nearer one is visited next.
            let (near, far) = match (ta, tb) {
                (Some(x), Some(y)) if y < x => (Some(b), Some(a)),
                (Some(_), Some(_)) => (Some(a), Some(b)),
                (Some(_), None) => (Some(a), None),
                (None, Some(_)) => (Some(b), None),
                (None, None) => (None, None),
            };
            for child in [far, near].into_iter().flatten() {
                if top < stack.len() {
                    stack[top] = child;
                    top += 1;
                }
            }
        }
        best
    }
}

/// Entry distance of the ray into the node's box, if it enters before `limit`.
fn slab(node: &Node, origin: Vec3, inv: Vec3, limit: f32) -> Option<f32> {
    let t0 = (node.min - origin) * inv;
    let t1 = (node.max - origin) * inv;
    let near = t0.min(t1).max_element().max(0.0);
    let far = t0.max(t1).min_element().min(limit);
    // NaN (a zero direction component on a box face) fails the test conservatively.
    (near <= far).then_some(near)
}

/// Two-sided Möller–Trumbore: distance, barycentrics and whether the back was hit.
fn hit_triangle(tri: &Tri, origin: Vec3, dir: Vec3) -> Option<(f32, f32, f32, bool)> {
    let p = dir.cross(tri.e2);
    let det = tri.e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let s = origin - tri.v0;
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(tri.e1);
    let v = dir.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = tri.e2.dot(q) * inv;
    (t > 0.0).then_some((t, u, v, det < 0.0))
}

/// Splits `items` at the best binned-SAH plane (reordering them); returns the count on the
/// left, or `None` when no split beats a leaf.
fn sah_split(items: &mut [(u32, Vec3, Vec3, Vec3)]) -> Option<usize> {
    let (clo, chi) = items.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), it| (lo.min(it.3), hi.max(it.3)),
    );
    let extent = chi - clo;
    let area = |lo: Vec3, hi: Vec3| {
        let d = (hi - lo).max(Vec3::ZERO);
        d.x * d.y + d.y * d.z + d.z * d.x
    };
    let mut best: Option<(f32, usize, f32)> = None;
    for axis in 0..3 {
        if extent[axis] <= 1e-9 {
            continue;
        }
        let mut bins = [(
            0usize,
            Vec3::splat(f32::INFINITY),
            Vec3::splat(f32::NEG_INFINITY),
        ); BINS];
        let scale = BINS as f32 / extent[axis];
        for it in items.iter() {
            let b = (((it.3[axis] - clo[axis]) * scale) as usize).min(BINS - 1);
            bins[b].0 += 1;
            bins[b].1 = bins[b].1.min(it.1);
            bins[b].2 = bins[b].2.max(it.2);
        }
        // Sweep from the right, then evaluate each plane from the left.
        let mut right = [(0usize, 0.0f32); BINS];
        let (mut n, mut lo, mut hi) = (
            0,
            Vec3::splat(f32::INFINITY),
            Vec3::splat(f32::NEG_INFINITY),
        );
        for b in (1..BINS).rev() {
            n += bins[b].0;
            lo = lo.min(bins[b].1);
            hi = hi.max(bins[b].2);
            right[b] = (n, area(lo, hi));
        }
        let (mut n, mut lo, mut hi) = (
            0,
            Vec3::splat(f32::INFINITY),
            Vec3::splat(f32::NEG_INFINITY),
        );
        for b in 0..BINS - 1 {
            n += bins[b].0;
            lo = lo.min(bins[b].1);
            hi = hi.max(bins[b].2);
            let (rn, ra) = right[b + 1];
            if n == 0 || rn == 0 {
                continue;
            }
            let cost = n as f32 * area(lo, hi) + rn as f32 * ra;
            if best.is_none_or(|(c, _, _)| cost < c) {
                let plane = clo[axis] + (b + 1) as f32 / scale;
                best = Some((cost, axis, plane));
            }
        }
    }
    let (cost, axis, plane) = best?;
    let (lo, hi) = items.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), it| (lo.min(it.1), hi.max(it.2)),
    );
    if cost >= items.len() as f32 * area(lo, hi) && items.len() <= LEAF_SIZE * 4 {
        return None;
    }
    // Partition by the plane.
    let mut i = 0;
    let mut j = items.len();
    while i < j {
        if items[i].3[axis] < plane {
            i += 1;
        } else {
            j -= 1;
            items.swap(i, j);
        }
    }
    if i == 0 || i == items.len() {
        // All centroids on one side (rounding): split in the middle.
        items.sort_by(|a, b| a.3[axis].total_cmp(&b.3[axis]));
        return Some(items.len() / 2);
    }
    Some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brute(tris: &[[Vec3; 3]], origin: Vec3, dir: Vec3) -> Option<(f32, u32)> {
        let mut best: Option<(f32, u32)> = None;
        for (i, t) in tris.iter().enumerate() {
            let tri = Tri {
                v0: t[0],
                e1: t[1] - t[0],
                e2: t[2] - t[0],
            };
            if let Some((d, ..)) = hit_triangle(&tri, origin, dir)
                && best.is_none_or(|(b, _)| d < b)
            {
                best = Some((d, i as u32));
            }
        }
        best
    }

    /// A deterministic pseudo-random float in [0, 1).
    fn rand(state: &mut u32) -> f32 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        (*state >> 8) as f32 / (1u32 << 24) as f32
    }

    #[test]
    fn hits_match_brute_force() {
        let mut s = 0x1234_5678;
        let tris: Vec<[Vec3; 3]> = (0..800)
            .map(|_| {
                let c = Vec3::new(rand(&mut s), rand(&mut s), rand(&mut s)) * 20.0 - 10.0;
                let mut corner =
                    || c + Vec3::new(rand(&mut s), rand(&mut s), rand(&mut s)) * 2.0 - 1.0;
                [corner(), corner(), corner()]
            })
            .collect();
        let bvh = Bvh::build(&tris);
        assert_eq!(bvh.triangle_count(), 800);
        let mut hits = 0;
        for _ in 0..2000 {
            let origin = Vec3::new(rand(&mut s), rand(&mut s), rand(&mut s)) * 30.0 - 15.0;
            let dir = (Vec3::new(rand(&mut s), rand(&mut s), rand(&mut s)) * 2.0 - 1.0)
                .normalize_or(Vec3::X);
            let expected = brute(&tris, origin, dir);
            let got = bvh.intersect(origin, dir, f32::INFINITY);
            match (expected, got) {
                (None, None) => {}
                (Some((t, _)), Some(h)) => {
                    hits += 1;
                    assert!((t - h.t).abs() < 1e-4, "{t} vs {}", h.t);
                    assert!(bvh.occluded(origin, dir, t + 1e-3));
                    assert!(!bvh.occluded(origin, dir, t * 0.999));
                }
                other => panic!("mismatch {other:?}"),
            }
        }
        assert!(hits > 200, "only {hits} hits");
    }

    #[test]
    fn reports_back_faces() {
        let tri = [[Vec3::ZERO, Vec3::X, Vec3::Y]];
        let bvh = Bvh::build(&tri);
        // Counter-clockwise seen from +Z: front.
        let front = bvh
            .intersect(Vec3::new(0.2, 0.2, 1.0), Vec3::NEG_Z, 10.0)
            .unwrap();
        assert!(!front.back);
        let back = bvh
            .intersect(Vec3::new(0.2, 0.2, -1.0), Vec3::Z, 10.0)
            .unwrap();
        assert!(back.back);
        assert!((front.u - 0.2).abs() < 1e-6 && (front.v - 0.2).abs() < 1e-6);
    }

    #[test]
    fn filters_skip_rejected_hits_and_find_the_ones_behind() {
        // Two parallel quads' first triangles at z = 1 (id 0) and z = 2 (id 1).
        let tris = [
            [
                Vec3::new(0.0, 0.0, 1.0),
                Vec3::new(1.0, 0.0, 1.0),
                Vec3::new(0.0, 1.0, 1.0),
            ],
            [
                Vec3::new(0.0, 0.0, 2.0),
                Vec3::new(1.0, 0.0, 2.0),
                Vec3::new(0.0, 1.0, 2.0),
            ],
        ];
        let bvh = Bvh::build(&tris);
        let o = Vec3::new(0.2, 0.3, 0.0);
        assert_eq!(bvh.intersect(o, Vec3::Z, 10.0).unwrap().triangle, 0);
        // The nearer triangle has a hole where u < 0.25: the ray passes to the far one.
        let holey = |id: u32, u: f32, _v: f32| id != 0 || u >= 0.25;
        let hit = bvh.intersect_filtered(o, Vec3::Z, 10.0, &holey).unwrap();
        assert_eq!(hit.triangle, 1);
        assert!((hit.t - 2.0).abs() < 1e-5);
        assert!(bvh.occluded_filtered(o, Vec3::Z, 10.0, &holey));
        assert!(!bvh.occluded_filtered(o, Vec3::Z, 1.5, &holey));
        assert!(!bvh.occluded_filtered(o, Vec3::Z, 10.0, &|_, _, _| false));
        // Outside the hole the near triangle still blocks.
        let o = Vec3::new(0.3, 0.1, 0.0);
        assert!(bvh.occluded_filtered(o, Vec3::Z, 1.5, &holey));
    }
}

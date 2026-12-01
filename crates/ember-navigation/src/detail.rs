//! Detail meshes: a height-accurate triangulation of every navmesh polygon.
//!
//! Polygon vertices sit exactly on the walkable surface, but a large polygon on rolling
//! terrain can deviate from it in between. The detail mesh samples the voxel surface
//! along every edge (in a canonical direction, so neighbouring polygons agree and the
//! surface has no cracks) and inside the polygon, and inserts samples whose height error
//! exceeds `detail_max_error`, keeping the triangulation Delaunay by edge flips. Queries
//! use it to put points (path corners, agents, closest points) on the real surface.

use glam::{Vec2, Vec3};

use crate::compact::CompactHeightfield;
use crate::polymesh::{MeshPoly, PolyMesh};

/// Most samples along one polygon edge.
const MAX_EDGE_SAMPLES: usize = 32;
/// Most interior samples inserted per polygon.
const MAX_INTERIOR_INSERTS: usize = 48;

/// Detail triangulation of one polygon: extra vertices (indices `nverts..`) and triangles
/// whose indices below `nverts` refer to the polygon's own vertices.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PolyDetail {
    pub(crate) verts: Vec<Vec3>,
    pub(crate) tris: Vec<[u8; 3]>,
}

/// Sampling context for one tile.
pub(crate) struct DetailContext<'a> {
    pub(crate) chf: &'a CompactHeightfield,
    /// World position of tile-local cell (0, 0, 0).
    pub(crate) origin: Vec3,
    pub(crate) sample_dist: f32,
    pub(crate) max_error: f32,
    /// Largest vertical distance between the expected and the sampled height.
    pub(crate) search_height: f32,
}

impl DetailContext<'_> {
    /// World position of a tile-local vertex.
    pub(crate) fn world(&self, v: [i32; 3]) -> Vec3 {
        let cs = self.chf.cs;
        let ch = self.chf.ch;
        Vec3::new(
            self.origin.x + v[0] as f32 * cs,
            self.origin.y + v[1] as f32 * ch,
            self.origin.z + v[2] as f32 * cs,
        )
    }

    /// Height of the voxel surface at `(x, z)` closest to `expect`.
    fn sample_height(&self, x: f32, z: f32, expect: f32) -> Option<f32> {
        let chf = self.chf;
        let cx = ((x - chf.bmin.x) / chf.cs).floor() as i32;
        let cz = ((z - chf.bmin.z) / chf.cs).floor() as i32;
        let column_best = |cx: i32, cz: i32| -> Option<f32> {
            if cx < 0 || cz < 0 || cx >= chf.width || cz >= chf.height {
                return None;
            }
            let (start, count) = chf.cells[(cx + cz * chf.width) as usize];
            let mut best: Option<f32> = None;
            for i in start as usize..(start + count) as usize {
                let y = chf.bmin.y + f32::from(chf.spans[i].y) * chf.ch;
                if (y - expect).abs() <= self.search_height
                    && best.is_none_or(|b| (y - expect).abs() < (b - expect).abs())
                {
                    best = Some(y);
                }
            }
            best
        };
        if let Some(y) = column_best(cx, cz) {
            return Some(y);
        }
        let mut best: Option<f32> = None;
        for dz in -1..=1 {
            for dx in -1..=1 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                if let Some(y) = column_best(cx + dx, cz + dz)
                    && best.is_none_or(|b| (y - expect).abs() < (b - expect).abs())
                {
                    best = Some(y);
                }
            }
        }
        best
    }

    /// Height-accurate interior points of the edge `a -> b`.
    fn edge_samples(&self, a: Vec3, b: Vec3) -> Vec<Vec3> {
        let swap = (a.x, a.z) > (b.x, b.z);
        let (p, q) = if swap { (b, a) } else { (a, b) };
        let len = Vec2::new(q.x - p.x, q.z - p.z).length();
        let n = ((len / self.sample_dist).floor() as usize).min(MAX_EDGE_SAMPLES);
        if n < 2 {
            return Vec::new();
        }
        let pts: Vec<Vec3> = (0..=n)
            .map(|k| {
                let t = k as f32 / n as f32;
                let mut s = p.lerp(q, t);
                if k == 0 {
                    s = p;
                } else if k == n {
                    s = q;
                } else if let Some(y) = self.sample_height(s.x, s.z, s.y) {
                    s.y = y;
                }
                s
            })
            .collect();
        let mut keep = vec![0usize, n];
        loop {
            let mut worst: Option<(f32, usize, usize)> = None;
            for w in 0..keep.len() - 1 {
                let (k0, k1) = (keep[w], keep[w + 1]);
                for k in k0 + 1..k1 {
                    let t = (k - k0) as f32 / (k1 - k0) as f32;
                    let y = pts[k0].y + (pts[k1].y - pts[k0].y) * t;
                    let d = (pts[k].y - y).abs();
                    if worst.is_none_or(|(wd, _, _)| d > wd) {
                        worst = Some((d, w + 1, k));
                    }
                }
            }
            match worst {
                Some((d, at, k)) if d > self.max_error => keep.insert(at, k),
                _ => break,
            }
        }
        let mut out: Vec<Vec3> = keep[1..keep.len() - 1].iter().map(|&k| pts[k]).collect();
        if swap {
            out.reverse();
        }
        out
    }

    /// Builds the detail triangulation of one polygon.
    pub(crate) fn build(&self, mesh: &PolyMesh, poly: &MeshPoly) -> PolyDetail {
        let nv = poly.nverts as usize;
        let pv: Vec<Vec3> = (0..nv)
            .map(|i| self.world(mesh.verts[poly.verts[i] as usize]))
            .collect();
        if self.sample_dist <= 0.0 || nv < 3 {
            return PolyDetail {
                verts: Vec::new(),
                tris: (1..nv.saturating_sub(1))
                    .map(|i| [0, i as u8, (i + 1) as u8])
                    .collect(),
            };
        }
        let mut lv: Vec<Vec3> = pv.clone();
        let mut boundary: Vec<usize> = Vec::new();
        for i in 0..nv {
            boundary.push(i);
            for s in self.edge_samples(pv[i], pv[(i + 1) % nv]) {
                lv.push(s);
                boundary.push(lv.len() - 1);
            }
        }
        let mut center = pv.iter().copied().sum::<Vec3>() / nv as f32;
        if let Some(y) = self.sample_height(center.x, center.z, center.y) {
            center.y = y;
        }
        lv.push(center);
        let c = lv.len() - 1;
        let nb = boundary.len();
        let mut tris: Vec<[usize; 3]> = (0..nb)
            .map(|k| [c, boundary[k], boundary[(k + 1) % nb]])
            .collect();
        // Interior samples on a grid, kept away from the edges.
        let inset = self.sample_dist * 0.5;
        let (mut minx, mut minz, mut maxx, mut maxz) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in &pv {
            minx = minx.min(p.x);
            minz = minz.min(p.z);
            maxx = maxx.max(p.x);
            maxz = maxz.max(p.z);
        }
        let mut samples: Vec<Vec3> = Vec::new();
        let steps_x = (((maxx - minx) / self.sample_dist).floor() as usize).min(64);
        let steps_z = (((maxz - minz) / self.sample_dist).floor() as usize).min(64);
        for iz in 1..=steps_z {
            for ix in 1..=steps_x {
                let x = minx + ix as f32 * self.sample_dist;
                let z = minz + iz as f32 * self.sample_dist;
                if !inside_with_inset(&pv, x, z, inset) {
                    continue;
                }
                let expect = height_at(&lv, &tris, x, z).unwrap_or(center.y);
                if let Some(y) = self.sample_height(x, z, expect) {
                    samples.push(Vec3::new(x, y, z));
                }
            }
        }
        let capacity = 250usize.saturating_sub(lv.len()).min(MAX_INTERIOR_INSERTS);
        for _ in 0..capacity {
            let mut worst: Option<(f32, usize)> = None;
            for (k, s) in samples.iter().enumerate() {
                let Some(h) = height_at(&lv, &tris, s.x, s.z) else {
                    continue;
                };
                let d = (s.y - h).abs();
                if worst.is_none_or(|(wd, _)| d > wd) {
                    worst = Some((d, k));
                }
            }
            let Some((d, k)) = worst else { break };
            if d <= self.max_error {
                break;
            }
            let s = samples.swap_remove(k);
            if insert_point(&mut lv, &mut tris, s) {
                delaunay_flips(&lv, &mut tris);
            }
        }
        PolyDetail {
            verts: lv[nv..].to_vec(),
            tris: tris
                .iter()
                .map(|t| [t[0] as u8, t[1] as u8, t[2] as u8])
                .collect(),
        }
    }
}

/// Doubled signed area in xz (positive for counter-clockwise seen from above).
pub(crate) fn area2(a: Vec3, b: Vec3, c: Vec3) -> f32 {
    (b.z - a.z) * (c.x - a.x) - (b.x - a.x) * (c.z - a.z)
}

fn inside_with_inset(poly: &[Vec3], x: f32, z: f32, inset: f32) -> bool {
    let p = Vec3::new(x, 0.0, z);
    let n = poly.len();
    (0..n).all(|i| {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let len = Vec2::new(b.x - a.x, b.z - a.z).length();
        len <= 0.0 || area2(a, b, p) / len >= inset
    })
}

/// Barycentric height of the detail surface at `(x, z)`.
pub(crate) fn height_at(lv: &[Vec3], tris: &[[usize; 3]], x: f32, z: f32) -> Option<f32> {
    let p = Vec3::new(x, 0.0, z);
    for t in tris {
        let (a, b, c) = (lv[t[0]], lv[t[1]], lv[t[2]]);
        let area = area2(a, b, c);
        if area <= 1e-9 {
            continue;
        }
        let w0 = area2(b, c, p) / area;
        let w1 = area2(c, a, p) / area;
        let w2 = area2(a, b, p) / area;
        const EPS: f32 = -1e-4;
        if w0 >= EPS && w1 >= EPS && w2 >= EPS {
            return Some(a.y * w0 + b.y * w1 + c.y * w2);
        }
    }
    None
}

/// Splits the triangle containing `s` into three. Returns `false` (and changes nothing)
/// when `s` is too close to an existing edge.
fn insert_point(lv: &mut Vec<Vec3>, tris: &mut Vec<[usize; 3]>, s: Vec3) -> bool {
    for ti in 0..tris.len() {
        let [a, b, c] = tris[ti];
        let (pa, pb, pc) = (lv[a], lv[b], lv[c]);
        let area = area2(pa, pb, pc);
        if area <= 1e-9 {
            continue;
        }
        let w0 = area2(pb, pc, s);
        let w1 = area2(pc, pa, s);
        let w2 = area2(pa, pb, s);
        let eps = area * 1e-3;
        if w0 > eps && w1 > eps && w2 > eps {
            lv.push(s);
            let d = lv.len() - 1;
            tris[ti] = [a, b, d];
            tris.push([b, c, d]);
            tris.push([c, a, d]);
            return true;
        }
    }
    false
}

fn circumcircle_contains(a: Vec3, b: Vec3, c: Vec3, p: Vec3) -> bool {
    let (ax, az) = (a.x - c.x, a.z - c.z);
    let (bx, bz) = (b.x - c.x, b.z - c.z);
    let d = 2.0 * (ax * bz - az * bx);
    if d.abs() < 1e-12 {
        return false;
    }
    let a2 = ax * ax + az * az;
    let b2 = bx * bx + bz * bz;
    let ux = (bz * a2 - az * b2) / d;
    let uz = (ax * b2 - bx * a2) / d;
    let r2 = ux * ux + uz * uz;
    let (px, pz) = (p.x - c.x - ux, p.z - c.z - uz);
    px * px + pz * pz < r2 * (1.0 - 1e-5)
}

/// Lawson edge flips until every interior edge is locally Delaunay.
fn delaunay_flips(lv: &[Vec3], tris: &mut [[usize; 3]]) {
    for _ in 0..64 {
        let mut flipped = false;
        for i in 0..tris.len() {
            for e in 0..3 {
                let a = tris[i][e];
                let b = tris[i][(e + 1) % 3];
                let c = tris[i][(e + 2) % 3];
                // The triangle on the other side of edge a-b uses it as b-a.
                let Some((j, d)) = tris.iter().enumerate().find_map(|(j, t)| {
                    if j == i {
                        return None;
                    }
                    (0..3).find_map(|f| {
                        (t[f] == b && t[(f + 1) % 3] == a).then_some((j, t[(f + 2) % 3]))
                    })
                }) else {
                    continue;
                };
                if !circumcircle_contains(lv[a], lv[b], lv[c], lv[d]) {
                    continue;
                }
                // The flipped triangles must both stay counter-clockwise (convex quad).
                if area2(lv[a], lv[d], lv[c]) <= 1e-9 || area2(lv[d], lv[b], lv[c]) <= 1e-9 {
                    continue;
                }
                tris[i] = [a, d, c];
                tris[j] = [d, b, c];
                flipped = true;
            }
        }
        if !flipped {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn barycentric_height() {
        let lv = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(1.0, 1.0, 0.0),
        ];
        let tris = vec![[0, 1, 2]];
        assert!(area2(lv[0], lv[1], lv[2]) > 0.0);
        let h = height_at(&lv, &tris, 0.5, 0.25).unwrap();
        assert!((h - 0.5).abs() < 1e-5);
        assert!(height_at(&lv, &tris, 2.0, 2.0).is_none());
    }

    #[test]
    fn insertion_and_flips_keep_area() {
        let mut lv = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 4.0),
            Vec3::new(4.0, 0.0, 4.0),
            Vec3::new(4.0, 0.0, 0.0),
        ];
        let mut tris = vec![[0, 1, 2], [0, 2, 3]];
        let total = |lv: &[Vec3], tris: &[[usize; 3]]| -> f32 {
            tris.iter()
                .map(|t| area2(lv[t[0]], lv[t[1]], lv[t[2]]))
                .sum()
        };
        let before = total(&lv, &tris);
        assert!(insert_point(&mut lv, &mut tris, Vec3::new(1.0, 1.0, 2.5)));
        assert!(insert_point(&mut lv, &mut tris, Vec3::new(3.0, 0.5, 1.0)));
        delaunay_flips(&lv, &mut tris);
        assert!((total(&lv, &tris) - before).abs() < 1e-4);
        assert!(
            tris.iter()
                .all(|t| area2(lv[t[0]], lv[t[1]], lv[t[2]]) > 0.0)
        );
        assert!((height_at(&lv, &tris, 1.0, 2.5).unwrap() - 1.0).abs() < 1e-4);
    }
}

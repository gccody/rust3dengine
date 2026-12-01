//! Convex polygons from region outlines: each contour is triangulated by ear clipping
//! (exact integer arithmetic, shortest diagonals first) and the triangles are greedily
//! merged into convex polygons of up to [`MAX_VERTS_PER_POLY`] vertices, longest shared
//! edge first. Polygons are the nodes of the path-finding graph, so fewer and rounder
//! polygons mean faster searches.
//!
//! Vertices are shared between contours by position, which makes the polygons of
//! neighbouring regions share edges; those become the graph's internal connections.
//! Edges lying on the tile boundary are marked with their side so tiles can be stitched
//! together at load time.

use std::collections::{BTreeMap, HashMap};

use crate::config::MAX_VERTS_PER_POLY;
use crate::contour::Contour;

/// Marks an edge on the tile boundary; the low bits are the side (0 -x, 1 +z, 2 +x, 3 -z).
pub(crate) const PORTAL_FLAG: u16 = 0x8000;
/// Unused vertex slot.
pub(crate) const NO_VERT: u16 = 0xffff;
/// Most polygons of one tile (internal neighbour links are `index + 1 < PORTAL_FLAG`).
pub(crate) const MAX_TILE_POLYS: usize = PORTAL_FLAG as usize - 2;

/// One convex polygon.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MeshPoly {
    pub(crate) verts: [u16; MAX_VERTS_PER_POLY],
    pub(crate) nverts: u8,
    /// Per edge: `0` wall, `1..` internal neighbour index + 1, `PORTAL_FLAG | side`.
    pub(crate) neis: [u16; MAX_VERTS_PER_POLY],
    pub(crate) area: u8,
}

/// Polygons of one tile in tile-local cell coordinates.
#[derive(Clone, Debug, Default)]
pub(crate) struct PolyMesh {
    pub(crate) verts: Vec<[i32; 3]>,
    pub(crate) polys: Vec<MeshPoly>,
    /// Contours that could not be fully triangulated (degenerate voxel shapes).
    pub(crate) failed_contours: usize,
}

type V = [i32; 4];

fn area2(a: V, b: V, c: V) -> i64 {
    (i64::from(b[2]) - i64::from(a[2])) * (i64::from(c[0]) - i64::from(a[0]))
        - (i64::from(b[0]) - i64::from(a[0])) * (i64::from(c[2]) - i64::from(a[2]))
}
fn left(a: V, b: V, c: V) -> bool {
    area2(a, b, c) > 0
}
fn left_on(a: V, b: V, c: V) -> bool {
    area2(a, b, c) >= 0
}
fn collinear(a: V, b: V, c: V) -> bool {
    area2(a, b, c) == 0
}
fn vequal(a: V, b: V) -> bool {
    a[0] == b[0] && a[2] == b[2]
}
fn intersect_prop(a: V, b: V, c: V, d: V) -> bool {
    if collinear(a, b, c) || collinear(a, b, d) || collinear(c, d, a) || collinear(c, d, b) {
        return false;
    }
    (left(a, b, c) ^ left(a, b, d)) && (left(c, d, a) ^ left(c, d, b))
}
fn between(a: V, b: V, c: V) -> bool {
    if !collinear(a, b, c) {
        return false;
    }
    if a[0] != b[0] {
        (a[0] <= c[0] && c[0] <= b[0]) || (a[0] >= c[0] && c[0] >= b[0])
    } else {
        (a[2] <= c[2] && c[2] <= b[2]) || (a[2] >= c[2] && c[2] >= b[2])
    }
}
fn intersect(a: V, b: V, c: V, d: V) -> bool {
    intersect_prop(a, b, c, d)
        || between(a, b, c)
        || between(a, b, d)
        || between(c, d, a)
        || between(c, d, b)
}

struct Ring<'a> {
    v: &'a [V],
    idx: Vec<usize>,
}

impl Ring<'_> {
    fn p(&self, i: usize) -> V {
        self.v[self.idx[i]]
    }

    fn in_cone(&self, i: usize, j: usize, loose: bool) -> bool {
        let n = self.idx.len();
        let pi = self.p(i);
        let pj = self.p(j);
        let pnext = self.p((i + 1) % n);
        let pprev = self.p((i + n - 1) % n);
        if left_on(pprev, pi, pnext) {
            if loose {
                left_on(pi, pj, pprev) && left_on(pj, pi, pnext)
            } else {
                left(pi, pj, pprev) && left(pj, pi, pnext)
            }
        } else {
            !(left_on(pi, pj, pnext) && left_on(pj, pi, pprev))
        }
    }

    fn diagonalie(&self, i: usize, j: usize, loose: bool) -> bool {
        let n = self.idx.len();
        let d0 = self.p(i);
        let d1 = self.p(j);
        for k in 0..n {
            let k1 = (k + 1) % n;
            if k == i || k1 == i || k == j || k1 == j {
                continue;
            }
            let p0 = self.p(k);
            let p1 = self.p(k1);
            if vequal(d0, p0) || vequal(d1, p0) || vequal(d0, p1) || vequal(d1, p1) {
                continue;
            }
            let hit = if loose {
                intersect_prop(d0, d1, p0, p1)
            } else {
                intersect(d0, d1, p0, p1)
            };
            if hit {
                return false;
            }
        }
        true
    }

    fn diagonal(&self, i: usize, j: usize, loose: bool) -> bool {
        self.in_cone(i, j, loose) && self.diagonalie(i, j, loose)
    }
}

/// Ear-clips a counter-clockwise polygon. Returns `false` if it had to stop early
/// (the triangles produced so far are kept).
pub(crate) fn triangulate(verts: &[V], tris: &mut Vec<[usize; 3]>) -> bool {
    let n0 = verts.len();
    if n0 < 3 {
        return false;
    }
    let mut ring = Ring {
        v: verts,
        idx: (0..n0).collect(),
    };
    let mut ear: Vec<bool> = (0..n0)
        .map(|i1| {
            let i = (i1 + n0 - 1) % n0;
            ring.diagonal(i, (i1 + 1) % n0, false)
        })
        .collect();
    while ring.idx.len() > 3 {
        let n = ring.idx.len();
        let shortest = |loose: bool, ear: &[bool]| {
            let mut best: Option<(i64, usize)> = None;
            for i in 0..n {
                let i1 = (i + 1) % n;
                let i2 = (i1 + 1) % n;
                let ok = if loose {
                    ring.diagonal(i, i2, true)
                } else {
                    ear[i1]
                };
                if ok {
                    let p0 = ring.p(i);
                    let p2 = ring.p(i2);
                    let dx = i64::from(p2[0] - p0[0]);
                    let dz = i64::from(p2[2] - p0[2]);
                    let len = dx * dx + dz * dz;
                    if best.is_none_or(|(b, _)| len < b) {
                        best = Some((len, i));
                    }
                }
            }
            best.map(|(_, i)| i)
        };
        let Some(i) = shortest(false, &ear).or_else(|| shortest(true, &ear)) else {
            return false;
        };
        let i1 = (i + 1) % n;
        let i2 = (i1 + 1) % n;
        tris.push([ring.idx[i], ring.idx[i1], ring.idx[i2]]);
        ring.idx.remove(i1);
        ear.remove(i1);
        let n = n - 1;
        let (i, i1) = if i1 == 0 {
            (n - 1, 0)
        } else {
            (i1 - 1, i1 % n)
        };
        let prev = (i + n - 1) % n;
        ear[i] = ring.diagonal(prev, i1, false);
        ear[i1] = ring.diagonal(i, (i1 + 1) % n, false);
    }
    tris.push([ring.idx[0], ring.idx[1], ring.idx[2]]);
    true
}

fn uleft(a: [i32; 3], b: [i32; 3], c: [i32; 3]) -> bool {
    let a = [a[0], a[1], a[2], 0];
    let b = [b[0], b[1], b[2], 0];
    let c = [c[0], c[1], c[2], 0];
    area2(a, b, c) > 0
}

/// Value of merging two polygons (squared shared edge length) and the shared edge, or
/// `None` when they cannot be merged into one convex polygon.
fn merge_value(pa: &[u16], pb: &[u16], verts: &[[i32; 3]]) -> Option<(i64, usize, usize)> {
    let na = pa.len();
    let nb = pb.len();
    if na + nb - 2 > MAX_VERTS_PER_POLY {
        return None;
    }
    let mut shared = None;
    'outer: for i in 0..na {
        let (mut a0, mut a1) = (pa[i], pa[(i + 1) % na]);
        if a0 > a1 {
            std::mem::swap(&mut a0, &mut a1);
        }
        for j in 0..nb {
            let (mut b0, mut b1) = (pb[j], pb[(j + 1) % nb]);
            if b0 > b1 {
                std::mem::swap(&mut b0, &mut b1);
            }
            if a0 == b0 && a1 == b1 {
                shared = Some((i, j));
                break 'outer;
            }
        }
    }
    let (ea, eb) = shared?;
    let v = |i: u16| verts[i as usize];
    if !uleft(v(pa[(ea + na - 1) % na]), v(pa[ea]), v(pb[(eb + 2) % nb])) {
        return None;
    }
    if !uleft(v(pb[(eb + nb - 1) % nb]), v(pb[eb]), v(pa[(ea + 2) % na])) {
        return None;
    }
    let a = v(pa[ea]);
    let b = v(pa[(ea + 1) % na]);
    let dx = i64::from(a[0] - b[0]);
    let dz = i64::from(a[2] - b[2]);
    Some((dx * dx + dz * dz, ea, eb))
}

fn merge_polys(pa: &[u16], pb: &[u16], ea: usize, eb: usize) -> Vec<u16> {
    let na = pa.len();
    let nb = pb.len();
    let mut out = Vec::with_capacity(na + nb - 2);
    for i in 0..na - 1 {
        out.push(pa[(ea + 1 + i) % na]);
    }
    for i in 0..nb - 1 {
        out.push(pb[(eb + 1 + i) % nb]);
    }
    out
}

/// Builds the polygon mesh of one tile from its contours (tile-local coordinates,
/// `tile_size` cells per side).
pub(crate) fn build_poly_mesh(contours: &[Contour], tile_size: i32) -> PolyMesh {
    let mut mesh = PolyMesh::default();
    let mut lookup: HashMap<(i32, i32), Vec<u16>> = HashMap::new();
    let mut tris = Vec::new();
    for c in contours {
        if c.verts.len() < 3 {
            continue;
        }
        tris.clear();
        if !triangulate(&c.verts, &mut tris) {
            mesh.failed_contours += 1;
        }
        if tris.is_empty() {
            continue;
        }
        // Shared vertex indices for the contour.
        let mut ids = Vec::with_capacity(c.verts.len());
        let mut full = false;
        for v in &c.verts {
            match add_vertex(&mut mesh.verts, &mut lookup, [v[0], v[1], v[2]]) {
                Some(id) => ids.push(id),
                None => {
                    full = true;
                    break;
                }
            }
        }
        if full {
            mesh.failed_contours += 1;
            break;
        }
        let mut polys: Vec<Vec<u16>> = Vec::new();
        for t in &tris {
            let (a, b, c2) = (ids[t[0]], ids[t[1]], ids[t[2]]);
            // Drop triangles that collapsed when vertices were shared.
            if a != b && b != c2 && a != c2 {
                polys.push(vec![a, b, c2]);
            }
        }
        // Greedy merging, longest shared edge first.
        loop {
            let mut best: Option<(i64, usize, usize, usize, usize)> = None;
            for j in 0..polys.len() {
                for k in j + 1..polys.len() {
                    if let Some((val, ea, eb)) = merge_value(&polys[j], &polys[k], &mesh.verts)
                        && best.is_none_or(|b| val > b.0)
                    {
                        best = Some((val, j, k, ea, eb));
                    }
                }
            }
            let Some((_, a, b, ea, eb)) = best else {
                break;
            };
            let merged = merge_polys(&polys[a], &polys[b], ea, eb);
            polys[a] = merged;
            polys.swap_remove(b);
        }
        if mesh.polys.len() + polys.len() > MAX_TILE_POLYS {
            // Neighbour links store `index + 1` below the portal flag.
            mesh.failed_contours += 1;
            break;
        }
        for p in polys {
            let mut verts = [NO_VERT; MAX_VERTS_PER_POLY];
            verts[..p.len()].copy_from_slice(&p);
            mesh.polys.push(MeshPoly {
                verts,
                nverts: p.len() as u8,
                neis: [0; MAX_VERTS_PER_POLY],
                area: c.area,
            });
        }
    }
    build_adjacency(&mut mesh);
    mark_portals(&mut mesh, tile_size);
    mesh
}

fn add_vertex(
    verts: &mut Vec<[i32; 3]>,
    lookup: &mut HashMap<(i32, i32), Vec<u16>>,
    v: [i32; 3],
) -> Option<u16> {
    let bucket = lookup.entry((v[0], v[2])).or_default();
    for &i in bucket.iter() {
        if (verts[i as usize][1] - v[1]).abs() <= 2 {
            return Some(i);
        }
    }
    if verts.len() >= usize::from(NO_VERT) - 1 {
        return None;
    }
    let id = verts.len() as u16;
    verts.push(v);
    bucket.push(id);
    Some(id)
}

fn build_adjacency(mesh: &mut PolyMesh) {
    // (min vertex, max vertex) -> polygons using the edge, with direction.
    let mut edges: BTreeMap<(u16, u16), Vec<(usize, usize, bool)>> = BTreeMap::new();
    for (pi, p) in mesh.polys.iter().enumerate() {
        let n = p.nverts as usize;
        for e in 0..n {
            let a = p.verts[e];
            let b = p.verts[(e + 1) % n];
            let key = (a.min(b), a.max(b));
            edges.entry(key).or_default().push((pi, e, a < b));
        }
    }
    for users in edges.values() {
        for &(pa, ea, fa) in users {
            if mesh.polys[pa].neis[ea] != 0 {
                continue;
            }
            if let Some(&(pb, eb, _)) = users
                .iter()
                .find(|&&(pb, eb, fb)| pb != pa && fb != fa && mesh.polys[pb].neis[eb] == 0)
            {
                mesh.polys[pa].neis[ea] = pb as u16 + 1;
                mesh.polys[pb].neis[eb] = pa as u16 + 1;
            }
        }
    }
}

fn mark_portals(mesh: &mut PolyMesh, tile_size: i32) {
    let w = tile_size;
    for p in &mut mesh.polys {
        let n = p.nverts as usize;
        for e in 0..n {
            if p.neis[e] != 0 {
                continue;
            }
            let a = mesh.verts[p.verts[e] as usize];
            let b = mesh.verts[p.verts[(e + 1) % n] as usize];
            let side = if a[0] == 0 && b[0] == 0 {
                Some(0)
            } else if a[2] == w && b[2] == w {
                Some(1)
            } else if a[0] == w && b[0] == w {
                Some(2)
            } else if a[2] == 0 && b[2] == 0 {
                Some(3)
            } else {
                None
            };
            if let Some(s) = side {
                p.neis[e] = PORTAL_FLAG | s;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: i32, z: i32) -> V {
        [x, 0, z, 0]
    }

    fn tri_area(verts: &[V], t: [usize; 3]) -> i64 {
        area2(verts[t[0]], verts[t[1]], verts[t[2]])
    }

    #[test]
    fn triangulates_concave_polygon() {
        // An L shape, counter-clockwise seen from above.
        let l = [v(0, 0), v(0, 4), v(4, 4), v(4, 2), v(2, 2), v(2, 0)];
        assert!(crate::contour::signed_area2(&l) > 0);
        let mut tris = Vec::new();
        assert!(triangulate(&l, &mut tris));
        assert_eq!(tris.len(), 4);
        let total: i64 = tris.iter().map(|&t| tri_area(&l, t)).sum();
        assert_eq!(total, crate::contour::signed_area2(&l));
        assert!(tris.iter().all(|&t| tri_area(&l, t) > 0));
    }

    #[test]
    fn square_merges_into_one_polygon() {
        let c = Contour {
            verts: vec![[0, 0, 0, 0], [0, 0, 4, 0], [4, 0, 4, 0], [4, 0, 0, 0]],
            region: 1,
            area: 1,
        };
        let m = build_poly_mesh(&[c], 4);
        assert_eq!(m.polys.len(), 1);
        assert_eq!(m.polys[0].nverts, 4);
        // Every edge is on the tile boundary.
        assert!(m.polys[0].neis[..4].iter().all(|&n| n & PORTAL_FLAG != 0));
    }

    #[test]
    fn neighbouring_contours_are_adjacent() {
        let a = Contour {
            verts: vec![[0, 0, 0, 0], [0, 0, 4, 0], [2, 0, 4, 0], [2, 0, 0, 0]],
            region: 1,
            area: 1,
        };
        let b = Contour {
            verts: vec![[2, 0, 0, 0], [2, 0, 4, 0], [4, 0, 4, 0], [4, 0, 0, 0]],
            region: 2,
            area: 1,
        };
        let m = build_poly_mesh(&[a, b], 8);
        assert_eq!(m.polys.len(), 2);
        assert!(m.polys[0].neis.contains(&2));
        assert!(m.polys[1].neis.contains(&1));
    }
}

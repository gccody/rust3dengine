//! Boolean (CSG) operations on editable meshes: union, subtract and
//! intersect, for cutting a doorway into a deck or joining blockout pieces
//! into one solid.
//!
//! The classic BSP-tree algorithm (Laidlaw/Naylor, as in csg.js) does the
//! cutting, in double precision with a small plane tolerance, so it copes
//! with coplanar faces (a cutter flush with a wall's floor) and with
//! arbitrary angles. Its output is a soup of convex fragments, which is
//! not something a designer wants to keep editing, so [`rebuild`] turns it
//! back into a clean polygon mesh: corners closer than
//! [`WELD_TOLERANCE`] are welded, T-junctions are split (the surface is
//! watertight again), coplanar neighbours with the same material, UVs and
//! smoothing are merged into one n-gon, and straight-through corners are
//! dropped. A box minus a box comes out as a box with a rectangular hole
//! made of a handful of quads, like ProBuilder's or Unreal's booleans.
//!
//! The trees are stored in arenas and walked with explicit stacks, so deep
//! trees cannot overflow the call stack.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ember_runtime::core::editable_mesh::{
    EditableMesh, MAX_MESH_FACES, MeshFace, polygon_area_vector, triangulate_polygon,
};
use ember_runtime::core::glam::{DVec3, Vec3};

use super::ops::compact;

/// Plane tolerance of the BSP split (metres).
const PLANE_EPSILON: f64 = 1e-5;
/// Corners closer than this (metres) become one vertex.
pub const WELD_TOLERANCE: f32 = 1e-4;
/// Most fragments a boolean may produce before it gives up.
const MAX_FRAGMENTS: usize = 200_000;

/// Which boolean to compute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BooleanOp {
    /// Everything inside either mesh.
    Union,
    /// The first mesh with the second cut out of it.
    Subtract,
    /// Only what is inside both.
    Intersect,
}

impl BooleanOp {
    /// Every operation, in menu order.
    pub const ALL: [BooleanOp; 3] = [BooleanOp::Subtract, BooleanOp::Union, BooleanOp::Intersect];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            BooleanOp::Union => "Union",
            BooleanOp::Subtract => "Subtract",
            BooleanOp::Intersect => "Intersect",
        }
    }
}

/// Why a boolean failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CsgError {
    /// One input has no usable faces.
    #[error("the {0} mesh has no faces")]
    Empty(&'static str),
    /// The result is empty (an intersection of shapes that do not overlap,
    /// or a cutter that swallows the whole target).
    #[error("the result would be empty: {0}")]
    EmptyResult(&'static str),
    /// The result is too complex.
    #[error("the boolean produced too many pieces; simplify the meshes first")]
    TooComplex,
}

#[derive(Clone, Copy, Debug)]
struct Plane {
    n: DVec3,
    w: f64,
}

impl Plane {
    fn flipped(self) -> Self {
        Plane {
            n: -self.n,
            w: -self.w,
        }
    }
}

/// A convex polygon of the BSP with the index of the face it came from
/// (its material, smoothing and UVs).
#[derive(Clone, Debug)]
struct Poly {
    pts: Vec<DVec3>,
    plane: Plane,
    attr: u32,
}

impl Poly {
    fn flip(&mut self) {
        self.pts.reverse();
        self.plane = self.plane.flipped();
    }
}

const COPLANAR: u8 = 0;
const FRONT: u8 = 1;
const BACK: u8 = 2;
const SPANNING: u8 = 3;

/// Splits `poly` by `plane` into the four lists (csg.js `splitPolygon`).
fn split(
    plane: Plane,
    poly: Poly,
    coplanar_front: &mut Vec<Poly>,
    coplanar_back: &mut Vec<Poly>,
    front: &mut Vec<Poly>,
    back: &mut Vec<Poly>,
) {
    let mut kind = 0u8;
    let types: Vec<u8> = poly
        .pts
        .iter()
        .map(|p| {
            let t = plane.n.dot(*p) - plane.w;
            let k = if t < -PLANE_EPSILON {
                BACK
            } else if t > PLANE_EPSILON {
                FRONT
            } else {
                COPLANAR
            };
            kind |= k;
            k
        })
        .collect();
    match kind {
        COPLANAR => {
            if plane.n.dot(poly.plane.n) > 0.0 {
                coplanar_front.push(poly);
            } else {
                coplanar_back.push(poly);
            }
        }
        FRONT => front.push(poly),
        BACK => back.push(poly),
        _ => {
            let n = poly.pts.len();
            let (mut f, mut b) = (Vec::with_capacity(n + 1), Vec::with_capacity(n + 1));
            for i in 0..n {
                let j = (i + 1) % n;
                let (ti, tj) = (types[i], types[j]);
                let (vi, vj) = (poly.pts[i], poly.pts[j]);
                if ti != BACK {
                    f.push(vi);
                }
                if ti != FRONT {
                    b.push(vi);
                }
                if (ti | tj) == SPANNING {
                    let denom = plane.n.dot(vj - vi);
                    let t = if denom.abs() < 1e-300 {
                        0.5
                    } else {
                        (plane.w - plane.n.dot(vi)) / denom
                    };
                    let v = vi.lerp(vj, t.clamp(0.0, 1.0));
                    f.push(v);
                    b.push(v);
                }
            }
            if f.len() >= 3 {
                front.push(Poly {
                    pts: f,
                    plane: poly.plane,
                    attr: poly.attr,
                });
            }
            if b.len() >= 3 {
                back.push(Poly {
                    pts: b,
                    plane: poly.plane,
                    attr: poly.attr,
                });
            }
        }
    }
}

#[derive(Debug, Default)]
struct Node {
    plane: Option<Plane>,
    front: Option<usize>,
    back: Option<usize>,
    polys: Vec<Poly>,
}

/// A BSP tree in an arena (node 0 is the root).
#[derive(Debug)]
struct Bsp {
    nodes: Vec<Node>,
}

impl Bsp {
    fn new(polys: Vec<Poly>) -> Result<Self, CsgError> {
        let mut bsp = Bsp {
            nodes: vec![Node::default()],
        };
        bsp.build(polys)?;
        Ok(bsp)
    }

    fn fragments(&self) -> usize {
        self.nodes.iter().map(|n| n.polys.len()).sum()
    }

    fn build(&mut self, polys: Vec<Poly>) -> Result<(), CsgError> {
        let mut stack = vec![(0usize, polys)];
        while let Some((node, polys)) = stack.pop() {
            if polys.is_empty() {
                continue;
            }
            if self.nodes.len() > MAX_FRAGMENTS || self.fragments() > MAX_FRAGMENTS {
                return Err(CsgError::TooComplex);
            }
            let plane = *self.nodes[node].plane.get_or_insert(polys[0].plane);
            let (mut cf, mut cb, mut f, mut b) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for p in polys {
                split(plane, p, &mut cf, &mut cb, &mut f, &mut b);
            }
            self.nodes[node].polys.extend(cf);
            self.nodes[node].polys.extend(cb);
            if !f.is_empty() {
                let child = self.child(node, true);
                stack.push((child, f));
            }
            if !b.is_empty() {
                let child = self.child(node, false);
                stack.push((child, b));
            }
        }
        Ok(())
    }

    fn child(&mut self, node: usize, front: bool) -> usize {
        let slot = if front {
            self.nodes[node].front
        } else {
            self.nodes[node].back
        };
        if let Some(c) = slot {
            return c;
        }
        self.nodes.push(Node::default());
        let c = self.nodes.len() - 1;
        if front {
            self.nodes[node].front = Some(c);
        } else {
            self.nodes[node].back = Some(c);
        }
        c
    }

    /// The parts of `polys` outside this solid.
    fn clip_polygons(&self, polys: Vec<Poly>) -> Result<Vec<Poly>, CsgError> {
        let mut out = Vec::new();
        let mut stack = vec![(0usize, polys)];
        while let Some((node, polys)) = stack.pop() {
            let n = &self.nodes[node];
            let Some(plane) = n.plane else {
                out.extend(polys);
                continue;
            };
            let (mut f, mut b) = (Vec::new(), Vec::new());
            for p in polys {
                let (mut cf, mut cb) = (Vec::new(), Vec::new());
                split(plane, p, &mut cf, &mut cb, &mut f, &mut b);
                f.extend(cf);
                b.extend(cb);
            }
            match n.front {
                Some(c) => stack.push((c, f)),
                None => out.extend(f),
            }
            if let Some(c) = n.back {
                stack.push((c, b));
            }
            if out.len() > MAX_FRAGMENTS {
                return Err(CsgError::TooComplex);
            }
        }
        Ok(out)
    }

    /// Removes the parts of this tree's polygons inside `other`.
    fn clip_to(&mut self, other: &Bsp) -> Result<(), CsgError> {
        for i in 0..self.nodes.len() {
            let polys = std::mem::take(&mut self.nodes[i].polys);
            self.nodes[i].polys = other.clip_polygons(polys)?;
        }
        Ok(())
    }

    /// Turns the solid inside out.
    fn invert(&mut self) {
        for n in &mut self.nodes {
            for p in &mut n.polys {
                p.flip();
            }
            n.plane = n.plane.map(Plane::flipped);
            std::mem::swap(&mut n.front, &mut n.back);
        }
    }

    fn all_polygons(&self) -> Vec<Poly> {
        self.nodes.iter().flat_map(|n| n.polys.clone()).collect()
    }
}

/// The convex polygons of a mesh's faces (concave faces are triangulated),
/// with `attr_base + face index` as their attribute.
fn polygons(mesh: &EditableMesh, attr_base: u32) -> Vec<Poly> {
    let mut out = Vec::new();
    for f in 0..mesh.faces.len() {
        let pts = mesh.face_points(f);
        let area = polygon_area_vector(&pts);
        if area.length() < 1e-10 {
            continue;
        }
        let n = area.normalize().as_dvec3();
        let center = pts.iter().map(|p| p.as_dvec3()).sum::<DVec3>() / pts.len() as f64;
        let plane = Plane {
            n,
            w: n.dot(center),
        };
        let attr = attr_base + f as u32;
        let to_d = |v: &[Vec3]| v.iter().map(|p| p.as_dvec3()).collect::<Vec<_>>();
        if is_convex(&pts, area) {
            out.push(Poly {
                pts: to_d(&pts),
                plane,
                attr,
            });
        } else {
            for t in triangulate_polygon(&pts) {
                out.push(Poly {
                    pts: to_d(&t.map(|i| pts[i])),
                    plane,
                    attr,
                });
            }
        }
    }
    out
}

fn is_convex(pts: &[Vec3], area: Vec3) -> bool {
    let n = pts.len();
    (0..n).all(|i| {
        let (a, b, c) = (pts[i], pts[(i + 1) % n], pts[(i + 2) % n]);
        (b - a).cross(c - b).dot(area) >= -1e-9
    })
}

/// `a` `op` `b`, both in the same space. The result's faces copy the
/// material, smoothing and UVs of the face they came from (`b`'s material
/// slots must already mean the same as `a`'s). Inputs should be closed
/// solids; open meshes give partial results.
pub fn boolean(
    a: &EditableMesh,
    b: &EditableMesh,
    op: BooleanOp,
) -> Result<EditableMesh, CsgError> {
    let pa = polygons(a, 0);
    let pb = polygons(b, a.faces.len() as u32);
    if pa.is_empty() {
        return Err(CsgError::Empty("first"));
    }
    if pb.is_empty() {
        return Err(CsgError::Empty("second"));
    }
    let mut ta = Bsp::new(pa)?;
    let mut tb = Bsp::new(pb)?;
    match op {
        BooleanOp::Union => {
            ta.clip_to(&tb)?;
            tb.clip_to(&ta)?;
            tb.invert();
            tb.clip_to(&ta)?;
            tb.invert();
            ta.build(tb.all_polygons())?;
        }
        BooleanOp::Subtract => {
            ta.invert();
            ta.clip_to(&tb)?;
            tb.clip_to(&ta)?;
            tb.invert();
            tb.clip_to(&ta)?;
            tb.invert();
            ta.build(tb.all_polygons())?;
            ta.invert();
        }
        BooleanOp::Intersect => {
            ta.invert();
            tb.clip_to(&ta)?;
            tb.invert();
            ta.clip_to(&tb)?;
            tb.clip_to(&ta)?;
            ta.build(tb.all_polygons())?;
            ta.invert();
        }
    }
    let templates: Vec<MeshFace> = a
        .faces
        .iter()
        .chain(&b.faces)
        .map(|f| MeshFace {
            vertices: Vec::new(),
            ..f.clone()
        })
        .collect();
    let mesh = rebuild(ta.all_polygons(), &templates);
    if mesh.faces.is_empty() {
        return Err(CsgError::EmptyResult(match op {
            BooleanOp::Intersect => "the shapes do not overlap",
            BooleanOp::Subtract => "the cutter covers the whole shape",
            BooleanOp::Union => "both shapes are empty",
        }));
    }
    if mesh.faces.len() > MAX_MESH_FACES {
        return Err(CsgError::TooComplex);
    }
    Ok(mesh)
}

/// Welds positions within [`WELD_TOLERANCE`] using a hash grid.
#[derive(Default)]
struct Welder {
    vertices: Vec<Vec3>,
    grid: HashMap<[i64; 3], Vec<u32>>,
}

impl Welder {
    fn cell(p: Vec3) -> [i64; 3] {
        (p / WELD_TOLERANCE).floor().as_i64vec3().to_array()
    }

    fn add(&mut self, p: Vec3) -> u32 {
        let c = Self::cell(p);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(list) = self.grid.get(&[c[0] + dx, c[1] + dy, c[2] + dz]) {
                        for &i in list {
                            if self.vertices[i as usize].distance(p) <= WELD_TOLERANCE {
                                return i;
                            }
                        }
                    }
                }
            }
        }
        self.vertices.push(p);
        let i = (self.vertices.len() - 1) as u32;
        self.grid.entry(c).or_default().push(i);
        i
    }
}

/// Turns BSP fragments back into a clean polygon mesh (see the module
/// docs). `templates[attr]` gives each fragment's face settings.
fn rebuild(polys: Vec<Poly>, templates: &[MeshFace]) -> EditableMesh {
    let mut welder = Welder::default();
    let mut faces = Vec::new();
    for p in polys {
        let mut vs: Vec<u32> = p.pts.iter().map(|q| welder.add(q.as_vec3())).collect();
        vs.dedup();
        while vs.len() > 1 && vs.first() == vs.last() {
            vs.pop();
        }
        if vs.len() < 3 {
            continue;
        }
        let template = templates.get(p.attr as usize).cloned().unwrap_or_default();
        faces.push(MeshFace {
            vertices: vs,
            ..template
        });
    }
    let mut mesh = EditableMesh::new(welder.vertices, faces);
    drop_slivers(&mut mesh);
    fix_t_junctions(&mut mesh);
    merge_coplanar(&mut mesh);
    remove_straight_corners(&mut mesh);
    compact(&mut mesh);
    drop_slivers(&mut mesh);
    compact(&mut mesh);
    mesh
}

/// Removes faces without area.
fn drop_slivers(mesh: &mut EditableMesh) {
    let keep: Vec<bool> = (0..mesh.faces.len())
        .map(|f| mesh.face_area(f) > 1e-9)
        .collect();
    let mut i = 0;
    mesh.faces.retain(|_| {
        let k = keep[i];
        i += 1;
        k
    });
}

/// Inserts every vertex that lies inside an edge into that edge, so the
/// faces on both sides share their corners (no cracks, and coplanar
/// neighbours can be merged).
pub fn fix_t_junctions(mesh: &mut EditableMesh) {
    // Vertices sorted by x for a quick range lookup.
    let mut by_x: Vec<u32> = (0..mesh.vertices.len() as u32).collect();
    by_x.sort_by(|a, b| {
        mesh.vertices[*a as usize]
            .x
            .total_cmp(&mesh.vertices[*b as usize].x)
    });
    let xs: Vec<f32> = by_x.iter().map(|i| mesh.vertices[*i as usize].x).collect();
    let tol = WELD_TOLERANCE;
    let mut cache: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
    for fi in 0..mesh.faces.len() {
        let face = mesh.faces[fi].vertices.clone();
        let k = face.len();
        let mut out = Vec::with_capacity(k);
        for i in 0..k {
            let (a, b) = (face[i], face[(i + 1) % k]);
            out.push(a);
            let inner = cache
                .entry((a, b))
                .or_insert_with(|| {
                    let (pa, pb) = (mesh.vertices[a as usize], mesh.vertices[b as usize]);
                    let d = pb - pa;
                    let len2 = d.length_squared();
                    if len2 < tol * tol {
                        return Vec::new();
                    }
                    let lo = xs.partition_point(|x| *x < pa.x.min(pb.x) - tol);
                    let hi = xs.partition_point(|x| *x <= pa.x.max(pb.x) + tol);
                    let mut found: Vec<(f32, u32)> = by_x[lo..hi]
                        .iter()
                        .filter(|&&v| v != a && v != b)
                        .filter_map(|&v| {
                            let p = mesh.vertices[v as usize];
                            let t = (p - pa).dot(d) / len2;
                            if t <= 1e-6 || t >= 1.0 - 1e-6 {
                                return None;
                            }
                            ((pa + d * t).distance(p) <= tol).then_some((t, v))
                        })
                        .collect();
                    found.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
                    found.into_iter().map(|(_, v)| v).collect()
                })
                .clone();
            out.extend(inner);
        }
        mesh.faces[fi].vertices = out;
    }
}

/// Same settings and the same plane?
fn mergeable(mesh: &EditableMesh, p: usize, q: usize) -> bool {
    let (fp, fq) = (&mesh.faces[p], &mesh.faces[q]);
    if fp.material != fq.material || fp.smooth != fq.smooth || fp.uv != fq.uv {
        return false;
    }
    let (np, nq) = (mesh.face_normal(p), mesh.face_normal(q));
    if np.dot(nq) < 1.0 - 1e-5 {
        return false;
    }
    let origin = mesh.face_center(p);
    mesh.face_points(q)
        .iter()
        .all(|v| (*v - origin).dot(np).abs() <= WELD_TOLERANCE * 10.0)
}

/// Merges neighbouring coplanar faces with the same settings into one
/// polygon where the union is a simple polygon (no holes).
pub fn merge_coplanar(mesh: &mut EditableMesh) {
    let mut alive = vec![true; mesh.faces.len()];
    loop {
        let mut directed: HashMap<(u32, u32), usize> = HashMap::new();
        for (fi, f) in mesh.faces.iter().enumerate() {
            if alive[fi] {
                for e in f.edges() {
                    directed.insert(e, fi);
                }
            }
        }
        let mut merged_any = false;
        'faces: for p in 0..mesh.faces.len() {
            if !alive[p] {
                continue;
            }
            let edges: Vec<(u32, u32)> = mesh.faces[p].edges().collect();
            for (a, b) in edges {
                let Some(&q) = directed.get(&(b, a)) else {
                    continue;
                };
                if q == p || !alive[q] || !mergeable(mesh, p, q) {
                    continue;
                }
                if let Some(vs) = join(&mesh.faces[p].vertices, &mesh.faces[q].vertices, a, b) {
                    mesh.faces[p].vertices = vs;
                    alive[q] = false;
                    merged_any = true;
                    break 'faces;
                }
            }
        }
        if !merged_any {
            break;
        }
    }
    let mut i = 0;
    mesh.faces.retain(|_| {
        let k = alive[i];
        i += 1;
        k
    });
}

/// The union of polygon `p` (with edge `a→b`) and `q` (with `b→a`), or
/// `None` when it would not be a simple polygon.
fn join(p: &[u32], q: &[u32], a: u32, b: u32) -> Option<Vec<u32>> {
    let rot = |poly: &[u32], start: u32| -> Option<Vec<u32>> {
        let i = poly.iter().position(|v| *v == start)?;
        Some(poly[i..].iter().chain(&poly[..i]).copied().collect())
    };
    // p from b around to a; q from a around to b.
    let sp = rot(p, b)?;
    let sq = rot(q, a)?;
    let mut out: Vec<u32> = sp.clone();
    out.extend(&sq[1..sq.len() - 1]);
    // Remove spikes (x, y, x) where the faces shared more than one edge.
    let mut changed = true;
    while changed && out.len() >= 3 {
        changed = false;
        let k = out.len();
        for i in 0..k {
            if out[(i + k - 1) % k] == out[(i + 1) % k] {
                let (lo, hi) = (i.min((i + 1) % k), i.max((i + 1) % k));
                out.remove(hi);
                out.remove(lo);
                changed = true;
                break;
            }
        }
    }
    let unique: BTreeSet<u32> = out.iter().copied().collect();
    (out.len() >= 3 && unique.len() == out.len()).then_some(out)
}

/// Drops corners that lie on a straight line between their two neighbours
/// and connect only those two (left over from merged fragments).
pub fn remove_straight_corners(mesh: &mut EditableMesh) {
    let mut neighbours: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    for f in &mesh.faces {
        for (a, b) in f.edges() {
            neighbours.entry(a).or_default().insert(b);
            neighbours.entry(b).or_default().insert(a);
        }
    }
    let straight: BTreeSet<u32> = neighbours
        .iter()
        .filter(|(_, ns)| ns.len() == 2)
        .filter(|(v, ns)| {
            let mut it = ns.iter();
            let (Some(&x), Some(&y)) = (it.next(), it.next()) else {
                return false;
            };
            let (p, a, b) = (
                mesh.vertices[**v as usize],
                mesh.vertices[x as usize],
                mesh.vertices[y as usize],
            );
            let d = b - a;
            let len2 = d.length_squared();
            if len2 < 1e-12 {
                return false;
            }
            let t = (p - a).dot(d) / len2;
            (0.0..=1.0).contains(&t) && (a + d * t).distance(p) <= WELD_TOLERANCE
        })
        .map(|(v, _)| *v)
        .collect();
    if straight.is_empty() {
        return;
    }
    for f in &mut mesh.faces {
        if f.vertices.len() - f.vertices.iter().filter(|v| straight.contains(v)).count() >= 3 {
            f.vertices.retain(|v| !straight.contains(v));
        }
    }
}

/// Is every edge used exactly twice, once in each direction (a closed,
/// consistently wound surface)?
pub fn is_closed(mesh: &EditableMesh) -> bool {
    let mut count: HashMap<(u32, u32), u32> = HashMap::new();
    for f in &mesh.faces {
        for e in f.edges() {
            *count.entry(e).or_default() += 1;
        }
    }
    !count.is_empty()
        && count
            .iter()
            .all(|(&(a, b), &n)| n == 1 && count.get(&(b, a)) == Some(&1))
}

/// The enclosed volume of a closed mesh (divergence theorem).
pub fn volume(mesh: &EditableMesh) -> f32 {
    let mut v = 0.0f64;
    for f in 0..mesh.faces.len() {
        for t in mesh.face_triangles(f) {
            let [a, b, c] = t.map(|i| mesh.vertices[i as usize].as_dvec3());
            v += a.dot(b.cross(c));
        }
    }
    (v / 6.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::{Mat4, Quat};

    fn cube(min: [f32; 3], max: [f32; 3]) -> EditableMesh {
        EditableMesh::cuboid(Vec3::from(min), Vec3::from(max))
    }

    fn assert_solid(m: &EditableMesh, volume_expected: f32) {
        m.validate().unwrap();
        assert!(is_closed(m), "closed: {m:?}");
        let v = volume(m);
        assert!(
            (v - volume_expected).abs() < 1e-3 * volume_expected.max(1.0),
            "volume {v} != {volume_expected}"
        );
    }

    #[test]
    fn a_doorway_cut_through_a_wall_is_a_clean_closed_mesh() {
        // A 4 × 3 × 0.2 wall; a 1.2 × 2.3 doorway flush with its floor.
        let wall = cube([-2.0, 0.0, -0.1], [2.0, 3.0, 0.1]);
        let door = cube([-0.6, 0.0, -0.5], [0.6, 2.3, 0.5]);
        let out = boolean(&wall, &door, BooleanOp::Subtract).unwrap();
        assert_solid(&out, 4.0 * 3.0 * 0.2 - 1.2 * 2.3 * 0.2);
        // Merged back into big faces: front and back become one
        // U-shaped n-gon each, plus the outline and the doorway's sides.
        assert!(out.faces.len() <= 12, "{} faces", out.faces.len());
        let front: Vec<usize> = (0..out.faces.len())
            .filter(|f| out.face_normal(*f).abs_diff_eq(Vec3::Z, 1e-4))
            .collect();
        assert_eq!(front.len(), 1, "one front face");
        assert_eq!(out.faces[front[0]].vertices.len(), 8);
    }

    #[test]
    fn a_window_through_a_deck_and_a_hole_in_the_middle() {
        // A hole that does not touch the outline leaves the top in pieces
        // (polygons have no holes) but the solid closed.
        let deck = cube([0.0, 0.0, 0.0], [4.0, 0.5, 4.0]);
        let hole = cube([1.0, -1.0, 1.0], [2.0, 1.0, 2.0]);
        let out = boolean(&deck, &hole, BooleanOp::Subtract).unwrap();
        assert_solid(&out, 4.0 * 4.0 * 0.5 - 0.5);
    }

    #[test]
    fn union_and_intersection_of_overlapping_boxes() {
        let a = cube([0.0, 0.0, 0.0], [2.0, 1.0, 1.0]);
        let b = cube([1.0, 0.0, 0.0], [3.0, 1.0, 1.0]);
        let u = boolean(&a, &b, BooleanOp::Union).unwrap();
        assert_solid(&u, 3.0);
        // Flush faces merge: the union is a plain box again.
        assert_eq!(u.faces.len(), 6, "{u:?}");
        assert_eq!(u.vertices.len(), 8);
        let i = boolean(&a, &b, BooleanOp::Intersect).unwrap();
        assert_solid(&i, 1.0);
        assert_eq!(i.faces.len(), 6);
        // Stairs: two touching steps become one L-shaped solid.
        let s1 = cube([0.0, 0.0, 0.0], [1.0, 0.2, 0.3]);
        let s2 = cube([0.0, 0.0, 0.3], [1.0, 0.4, 0.6]);
        let st = boolean(&s1, &s2, BooleanOp::Union).unwrap();
        assert_solid(&st, 0.3 * 0.2 + 0.3 * 0.4);
        assert_eq!(st.faces.len(), 8, "L-prism: 2 sides + 6 around");
    }

    #[test]
    fn angled_cutters_work() {
        let deck = cube([-2.0, 0.0, -2.0], [2.0, 0.5, 2.0]);
        let mut cutter = cube([-0.5, -1.0, -0.5], [0.5, 1.0, 0.5]);
        let m = Mat4::from_quat(Quat::from_rotation_y(0.5));
        for v in &mut cutter.vertices {
            *v = m.transform_point3(*v);
        }
        let out = boolean(&deck, &cutter, BooleanOp::Subtract).unwrap();
        assert_solid(&out, 16.0 * 0.5 - 1.0 * 0.5);
        // Tilted too.
        let m = Mat4::from_quat(Quat::from_rotation_x(0.4) * Quat::from_rotation_z(0.3));
        let mut cutter = cube([-0.5, -0.5, -0.5], [0.5, 0.5, 0.5]);
        for v in &mut cutter.vertices {
            *v = m.transform_point3(*v + Vec3::new(1.0, 0.5, 0.0));
        }
        let out = boolean(&deck, &cutter, BooleanOp::Subtract).unwrap();
        out.validate().unwrap();
        assert!(is_closed(&out));
        assert!(volume(&out) < 8.0 && volume(&out) > 7.0);
    }

    #[test]
    fn edge_cases_report_errors_or_keep_the_shape() {
        let a = cube([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        let far = cube([5.0, 5.0, 5.0], [6.0, 6.0, 6.0]);
        assert!(matches!(
            boolean(&a, &far, BooleanOp::Intersect),
            Err(CsgError::EmptyResult(_))
        ));
        let out = boolean(&a, &far, BooleanOp::Subtract).unwrap();
        assert_solid(&out, 1.0);
        assert_eq!(out.faces.len(), 6);
        let big = cube([-1.0, -1.0, -1.0], [2.0, 2.0, 2.0]);
        assert!(matches!(
            boolean(&a, &big, BooleanOp::Subtract),
            Err(CsgError::EmptyResult(_))
        ));
        assert!(matches!(
            boolean(&EditableMesh::default(), &a, BooleanOp::Union),
            Err(CsgError::Empty("first"))
        ));
        // Identical boxes: the union is the box.
        let same = boolean(&a, &a, BooleanOp::Union).unwrap();
        assert_solid(&same, 1.0);
        // Coplanar touching faces only: subtract keeps the box whole.
        let touching = cube([1.0, 0.0, 0.0], [2.0, 1.0, 1.0]);
        let out = boolean(&a, &touching, BooleanOp::Subtract).unwrap();
        assert_solid(&out, 1.0);
    }

    #[test]
    fn materials_follow_their_faces() {
        let mut a = cube([0.0, 0.0, 0.0], [2.0, 2.0, 2.0]);
        for f in &mut a.faces {
            f.material = 1;
        }
        let mut b = cube([0.5, 0.5, -1.0], [1.5, 1.5, 3.0]);
        for f in &mut b.faces {
            f.material = 2;
        }
        let out = boolean(&a, &b, BooleanOp::Subtract).unwrap();
        // The tunnel's walls come from the cutter.
        let tunnel = (0..out.faces.len())
            .filter(|f| out.faces[*f].material == 2)
            .count();
        assert_eq!(tunnel, 4);
        assert!(out.faces.iter().all(|f| f.material == 1 || f.material == 2));
    }
}

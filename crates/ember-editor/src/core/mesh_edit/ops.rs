//! The modelling operations of the mesh edit mode, as pure functions on an
//! [`EditableMesh`].
//!
//! They follow ProBuilder's behaviour so level designers coming from Unity
//! (or Unreal's modeling tools) find what they expect: a face extrusion
//! moves the selected region out and walls it to the rest of the mesh, an
//! edge extrusion grows an open edge sideways, inset makes a smaller face
//! inside each face, bevel cuts an edge into a chamfer, a loop cut splits a
//! ring of quads, merge and weld join vertices.
//!
//! Every operation keeps the indices of the vertices and faces it does not
//! remove (new ones are appended), so a selection stays valid, and returns
//! what it made so the editor can select it. Operations that remove things
//! end with [`compact`], which reports where every vertex went. None of
//! them panics on a broken mesh; they report a [`MeshEditError`].

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ember_runtime::core::editable_mesh::{
    EditableMesh, MAX_FACE_VERTICES, MAX_MESH_FACES, MAX_MESH_VERTICES, MeshFace, polygon_normal,
};
use ember_runtime::core::glam::Vec3;

/// Why a mesh operation could not be done.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MeshEditError {
    /// The operation needs a selection of a kind that is empty.
    #[error("select {0} first")]
    NothingSelected(&'static str),
    /// A selected element does not exist.
    #[error("{what} {index} does not exist")]
    Missing {
        /// `"vertex"`, `"face"` or `"edge"`.
        what: &'static str,
        /// The index (for edges, the first vertex).
        index: u32,
    },
    /// The operation cannot apply to this selection (the message says why
    /// and what to do instead).
    #[error("{0}")]
    Unsupported(String),
    /// A distance, width or amount that is not a usable number.
    #[error("{0}")]
    BadAmount(String),
    /// The result would exceed the mesh limits.
    #[error("the result would have too many {0}")]
    TooBig(&'static str),
}

/// Result type of the operations.
pub type OpResult<T> = Result<T, MeshEditError>;

fn check_faces(mesh: &EditableMesh, faces: &[u32]) -> OpResult<BTreeSet<u32>> {
    if faces.is_empty() {
        return Err(MeshEditError::NothingSelected("one or more faces"));
    }
    let mut set = BTreeSet::new();
    for &f in faces {
        if f as usize >= mesh.faces.len() || mesh.face_points(f as usize).is_empty() {
            return Err(MeshEditError::Missing {
                what: "face",
                index: f,
            });
        }
        set.insert(f);
    }
    Ok(set)
}

fn check_vertices(mesh: &EditableMesh, vertices: &[u32]) -> OpResult<BTreeSet<u32>> {
    if vertices.is_empty() {
        return Err(MeshEditError::NothingSelected("one or more vertices"));
    }
    let mut set = BTreeSet::new();
    for &v in vertices {
        if v as usize >= mesh.vertices.len() {
            return Err(MeshEditError::Missing {
                what: "vertex",
                index: v,
            });
        }
        set.insert(v);
    }
    Ok(set)
}

/// The edges among `edges` that exist in `mesh`, normalised to
/// `[low, high]`, without duplicates.
fn check_edges(mesh: &EditableMesh, edges: &[[u32; 2]]) -> OpResult<Vec<[u32; 2]>> {
    if edges.is_empty() {
        return Err(MeshEditError::NothingSelected("one or more edges"));
    }
    let all: BTreeSet<[u32; 2]> = mesh.edges().into_iter().collect();
    let mut out = Vec::new();
    for e in edges {
        let k = [e[0].min(e[1]), e[0].max(e[1])];
        if !all.contains(&k) {
            return Err(MeshEditError::Missing {
                what: "edge",
                index: e[0],
            });
        }
        if !out.contains(&k) {
            out.push(k);
        }
    }
    Ok(out)
}

fn finite_amount(name: &str, v: f32, max: f32) -> OpResult<()> {
    if v.is_finite() && v.abs() <= max {
        Ok(())
    } else {
        Err(MeshEditError::BadAmount(format!(
            "the {name} must be a number within ±{max} m (got {v})"
        )))
    }
}

fn room_for(mesh: &EditableMesh, vertices: usize, faces: usize) -> OpResult<()> {
    if mesh.vertices.len() + vertices > MAX_MESH_VERTICES {
        return Err(MeshEditError::TooBig("vertices"));
    }
    if mesh.faces.len() + faces > MAX_MESH_FACES {
        return Err(MeshEditError::TooBig("faces"));
    }
    Ok(())
}

fn push_vertex(mesh: &mut EditableMesh, p: Vec3) -> u32 {
    mesh.vertices.push(p);
    (mesh.vertices.len() - 1) as u32
}

/// The faces using each undirected edge (`[low, high]`), in face order.
pub fn edge_faces(mesh: &EditableMesh) -> BTreeMap<[u32; 2], Vec<u32>> {
    let mut map: BTreeMap<[u32; 2], Vec<u32>> = BTreeMap::new();
    for (fi, f) in mesh.faces.iter().enumerate() {
        for (a, b) in f.edges() {
            map.entry([a.min(b), a.max(b)]).or_default().push(fi as u32);
        }
    }
    map
}

/// A face that is copied from `template` (material, smoothing, UVs) with
/// new corners.
fn like(template: &MeshFace, vertices: Vec<u32>) -> MeshFace {
    MeshFace {
        vertices,
        ..template.clone()
    }
}

/// Moves `vertices` by `offset`.
pub fn translate(mesh: &mut EditableMesh, vertices: &[u32], offset: Vec3) -> OpResult<()> {
    transform(mesh, vertices, |p| p + offset)
}

/// Replaces the positions of `vertices` with `f(position)` (the gizmo's
/// move, rotate and scale of a sub-selection).
pub fn transform(
    mesh: &mut EditableMesh,
    vertices: &[u32],
    f: impl Fn(Vec3) -> Vec3,
) -> OpResult<()> {
    let set = check_vertices(mesh, vertices)?;
    let moved: Vec<(u32, Vec3)> = set
        .iter()
        .map(|&v| (v, f(mesh.vertices[v as usize])))
        .collect();
    if moved.iter().any(|(_, p)| !p.is_finite()) {
        return Err(MeshEditError::BadAmount(
            "the transform moves a vertex to a non-finite position".into(),
        ));
    }
    for (v, p) in moved {
        mesh.vertices[v as usize] = p;
    }
    Ok(())
}

/// Extrudes the faces as one region `distance` along their normals: the
/// region's vertices are copied and moved out, the faces follow them, and
/// a wall of quads joins the region's outline to the rest of the mesh
/// (open edges of the region get walls too). Returns the side faces.
pub fn extrude_faces(mesh: &mut EditableMesh, faces: &[u32], distance: f32) -> OpResult<Vec<u32>> {
    let set = check_faces(mesh, faces)?;
    finite_amount("extrusion distance", distance, 10_000.0)?;
    // Directed edges of the region; an edge whose reverse is also in the
    // region is inside it.
    let mut directed: BTreeSet<(u32, u32)> = BTreeSet::new();
    for &f in &set {
        directed.extend(mesh.faces[f as usize].edges());
    }
    let outline: Vec<(u32, u32, u32)> = set
        .iter()
        .flat_map(|&f| {
            let face = &mesh.faces[f as usize];
            face.edges()
                .filter(|(a, b)| !directed.contains(&(*b, *a)))
                .map(move |(a, b)| (f, a, b))
                .collect::<Vec<_>>()
        })
        .collect();
    // Each region vertex moves along the average of its faces' normals,
    // lengthened so every face moves `distance` (a corner of two faces at
    // 90° goes out diagonally, not by less).
    let mut normals: BTreeMap<u32, Vec<Vec3>> = BTreeMap::new();
    for &f in &set {
        let n = mesh.face_normal(f as usize);
        for &v in &mesh.faces[f as usize].vertices {
            normals.entry(v).or_default().push(n);
        }
    }
    room_for(mesh, normals.len(), outline.len())?;
    let mut copy: BTreeMap<u32, u32> = BTreeMap::new();
    for (v, ns) in &normals {
        let avg = ns.iter().copied().sum::<Vec3>().normalize_or_zero();
        let least = ns
            .iter()
            .map(|n| n.dot(avg))
            .fold(1.0f32, f32::min)
            .max(0.25);
        let p = mesh.vertices[*v as usize] + avg * (distance / least);
        copy.insert(*v, push_vertex(mesh, p));
    }
    for &f in &set {
        let face = &mut mesh.faces[f as usize];
        for v in &mut face.vertices {
            *v = copy[v];
        }
    }
    let mut sides = Vec::with_capacity(outline.len());
    for (f, a, b) in outline {
        let template = mesh.faces[f as usize].clone();
        mesh.faces.push(MeshFace {
            vertices: vec![a, b, copy[&b], copy[&a]],
            uv: Default::default(),
            ..template
        });
        sides.push((mesh.faces.len() - 1) as u32);
    }
    Ok(sides)
}

/// Extrudes open (border) edges `distance` outwards in the plane of their
/// face: each edge grows a new quad continuing its face. Returns the new
/// outer edges.
pub fn extrude_edges(
    mesh: &mut EditableMesh,
    edges: &[[u32; 2]],
    distance: f32,
) -> OpResult<Vec<[u32; 2]>> {
    let edges = check_edges(mesh, edges)?;
    finite_amount("extrusion distance", distance, 10_000.0)?;
    let users = edge_faces(mesh);
    // (face, from, to) of each selected border edge, directed like its face.
    let mut border = Vec::new();
    for e in &edges {
        let faces = users.get(e).cloned().unwrap_or_default();
        if faces.len() != 1 {
            return Err(MeshEditError::Unsupported(
                "only open edges (used by one face) can be extruded; to grow a closed mesh, extrude a face instead".into(),
            ));
        }
        let f = faces[0];
        let (a, b) = mesh.faces[f as usize]
            .edges()
            .find(|(a, b)| [*a.min(b), *a.max(b)] == *e)
            .ok_or(MeshEditError::Missing {
                what: "edge",
                index: e[0],
            })?;
        border.push((f, a, b));
    }
    let mut dirs: BTreeMap<u32, Vec3> = BTreeMap::new();
    for &(f, a, b) in &border {
        let n = mesh.face_normal(f as usize);
        let out = (mesh.vertices[b as usize] - mesh.vertices[a as usize])
            .cross(n)
            .normalize_or_zero();
        *dirs.entry(a).or_default() += out;
        *dirs.entry(b).or_default() += out;
    }
    room_for(mesh, dirs.len(), border.len())?;
    let mut copy: BTreeMap<u32, u32> = BTreeMap::new();
    for (v, d) in &dirs {
        let p = mesh.vertices[*v as usize] + d.normalize_or_zero() * distance;
        copy.insert(*v, push_vertex(mesh, p));
    }
    let mut out = Vec::new();
    for (f, a, b) in border {
        let template = mesh.faces[f as usize].clone();
        mesh.faces
            .push(like(&template, vec![b, a, copy[&a], copy[&b]]));
        let (na, nb) = (copy[&a], copy[&b]);
        out.push([na.min(nb), na.max(nb)]);
    }
    Ok(out)
}

/// Insets each face by `amount`: a smaller copy of the face (keeping the
/// face's index, so it stays selected) inside a ring of quads. Fails when
/// the amount would turn a face inside out.
pub fn inset_faces(mesh: &mut EditableMesh, faces: &[u32], amount: f32) -> OpResult<Vec<u32>> {
    let set = check_faces(mesh, faces)?;
    finite_amount("inset amount", amount, 10_000.0)?;
    if amount <= 0.0 {
        return Err(MeshEditError::BadAmount(
            "the inset amount must be greater than zero".into(),
        ));
    }
    let corners: usize = set
        .iter()
        .map(|f| mesh.faces[*f as usize].vertices.len())
        .sum();
    room_for(mesh, corners, corners)?;
    // Work out every inner polygon first, so a failure changes nothing.
    let mut plans = Vec::new();
    for &f in &set {
        let pts = mesh.face_points(f as usize);
        let n = polygon_normal(&pts);
        if n == Vec3::ZERO {
            return Err(MeshEditError::Unsupported(format!(
                "face {f} has no area to inset"
            )));
        }
        let k = pts.len();
        let mut inner = Vec::with_capacity(k);
        for i in 0..k {
            let prev = pts[(i + k - 1) % k];
            let next = pts[(i + 1) % k];
            let m1 = n.cross(pts[i] - prev).normalize_or_zero();
            let m2 = n.cross(next - pts[i]).normalize_or_zero();
            let denom = 1.0 + m1.dot(m2);
            let offset = if denom < 1e-4 {
                m1 * amount
            } else {
                (m1 + m2) * (amount / denom)
            };
            inner.push(pts[i] + offset);
        }
        // Every inner edge must keep its direction (else the inset is
        // wider than the face).
        let ok = (0..k).all(|i| {
            let a = pts[(i + 1) % k] - pts[i];
            let b = inner[(i + 1) % k] - inner[i];
            a.dot(b) > 1e-6 * a.length_squared().max(1e-12)
        }) && polygon_normal(&inner).dot(n) > 0.5;
        if !ok {
            return Err(MeshEditError::BadAmount(format!(
                "an inset of {amount} m is wider than face {f}; use a smaller amount"
            )));
        }
        plans.push((f, inner));
    }
    let mut ring = Vec::new();
    for (f, inner) in plans {
        let face = mesh.faces[f as usize].clone();
        let new: Vec<u32> = inner.into_iter().map(|p| push_vertex(mesh, p)).collect();
        let k = face.vertices.len();
        for i in 0..k {
            let j = (i + 1) % k;
            mesh.faces.push(like(
                &face,
                vec![face.vertices[i], face.vertices[j], new[j], new[i]],
            ));
            ring.push((mesh.faces.len() - 1) as u32);
        }
        mesh.faces[f as usize].vertices = new;
    }
    Ok(ring)
}

/// The corner before and after `v` in `face` (`None` if `v` is not in it).
fn neighbours(face: &MeshFace, v: u32) -> Option<(u32, u32)> {
    let k = face.vertices.len();
    let i = face.vertices.iter().position(|x| *x == v)?;
    Some((face.vertices[(i + k - 1) % k], face.vertices[(i + 1) % k]))
}

/// Replaces `v` in `face` with the run `with`.
fn splice(face: &mut MeshFace, v: u32, with: &[u32]) {
    if let Some(i) = face.vertices.iter().position(|x| *x == v) {
        face.vertices.splice(i..=i, with.iter().copied());
    }
}

/// Bevels (chamfers) edges by `width`: each edge between two faces becomes
/// a sloped face `width` into both. Edges may form chains (the outline of
/// a box top); corners must be where three faces meet. Returns the new
/// faces.
pub fn bevel_edges(mesh: &mut EditableMesh, edges: &[[u32; 2]], width: f32) -> OpResult<Vec<u32>> {
    let mut queue = check_edges(mesh, edges)?;
    finite_amount("bevel width", width, 10_000.0)?;
    if width <= 0.0 {
        return Err(MeshEditError::BadAmount(
            "the bevel width must be greater than zero".into(),
        ));
    }
    room_for(mesh, queue.len() * 4, queue.len() * 3)?;
    let before = mesh.clone();
    let mut made = Vec::new();
    while !queue.is_empty() {
        let e = queue.remove(0);
        match bevel_one(mesh, e, width) {
            Ok((face, remap)) => {
                made.push(face);
                // An edge from a bevelled corner now starts at the vertex
                // that slid along it.
                for q in &mut queue {
                    let [x, y] = *q;
                    let moved = |end: u32, other: u32| {
                        remap
                            .iter()
                            .find(|((old, along), _)| *old == end && *along == other)
                            .map_or(end, |(_, new)| *new)
                    };
                    let (nx, ny) = (moved(x, y), moved(y, x));
                    *q = [nx.min(ny), nx.max(ny)];
                }
            }
            Err(err) => {
                *mesh = before;
                return Err(err);
            }
        }
    }
    // The bevelled corners are no longer used; faces keep their indices.
    compact(mesh);
    Ok(made)
}

/// Bevels one edge. Returns the new face and which vertex replaced each
/// end along each neighbouring edge: `((old, along), new)`.
type Remap = Vec<((u32, u32), u32)>;

/// Bevels the edge `e` by `w` (see [`bevel_edges`]).
fn bevel_one(mesh: &mut EditableMesh, e: [u32; 2], w: f32) -> OpResult<(u32, Remap)> {
    let users = edge_faces(mesh);
    let faces = users.get(&e).cloned().unwrap_or_default();
    if faces.len() != 2 {
        return Err(MeshEditError::Unsupported(
            "only edges between two faces can be bevelled".into(),
        ));
    }
    // F1 runs a -> b, F2 runs b -> a.
    let (f1, f2) = if mesh.faces[faces[0] as usize]
        .edges()
        .any(|(x, y)| (x, y) == (e[0], e[1]))
    {
        (faces[0], faces[1])
    } else {
        (faces[1], faces[0])
    };
    let (a, b) = (e[0], e[1]);
    let (p1, _) = neighbours(&mesh.faces[f1 as usize], a).ok_or(MeshEditError::Missing {
        what: "vertex",
        index: a,
    })?;
    let (_, n1) = neighbours(&mesh.faces[f1 as usize], b).ok_or(MeshEditError::Missing {
        what: "vertex",
        index: b,
    })?;
    let (_, q2) = neighbours(&mesh.faces[f2 as usize], a).ok_or(MeshEditError::Missing {
        what: "vertex",
        index: a,
    })?;
    let (r2, _) = neighbours(&mesh.faces[f2 as usize], b).ok_or(MeshEditError::Missing {
        what: "vertex",
        index: b,
    })?;
    // The one other face at each end, holding both side edges.
    let cap = |v: u32, x: u32, y: u32| -> OpResult<Option<u32>> {
        let around: Vec<u32> = (0..mesh.faces.len() as u32)
            .filter(|&f| f != f1 && f != f2 && mesh.faces[f as usize].vertices.contains(&v))
            .collect();
        match around.as_slice() {
            [] => Ok(None),
            [g] if [x, y]
                .iter()
                .all(|n| mesh.faces[*g as usize].vertices.contains(n)) =>
            {
                Ok(Some(*g))
            }
            _ => Err(MeshEditError::Unsupported(
                "bevel needs corners where three faces meet (or open corners); split the faces around this corner first".into(),
            )),
        }
    };
    let cap_a = cap(a, p1, q2)?;
    let cap_b = cap(b, n1, r2)?;
    let pos = |v: u32| mesh.vertices[v as usize];
    let slide = |from: u32, to: u32| -> OpResult<Vec3> {
        let d = pos(to) - pos(from);
        let len = d.length();
        if len <= w + 1e-5 {
            return Err(MeshEditError::BadAmount(format!(
                "a bevel of {w} m is wider than a neighbouring edge ({len:.3} m); use a smaller width"
            )));
        }
        Ok(pos(from) + d / len * w)
    };
    let (pa1, pb1, pa2, pb2) = (slide(a, p1)?, slide(b, n1)?, slide(a, q2)?, slide(b, r2)?);
    let a1 = push_vertex(mesh, pa1);
    let b1 = push_vertex(mesh, pb1);
    let a2 = push_vertex(mesh, pa2);
    let b2 = push_vertex(mesh, pb2);
    splice(&mut mesh.faces[f1 as usize], a, &[a1]);
    splice(&mut mesh.faces[f1 as usize], b, &[b1]);
    splice(&mut mesh.faces[f2 as usize], a, &[a2]);
    splice(&mut mesh.faces[f2 as usize], b, &[b2]);
    if let Some(g) = cap_a {
        splice(&mut mesh.faces[g as usize], a, &[a2, a1]);
    }
    if let Some(h) = cap_b {
        splice(&mut mesh.faces[h as usize], b, &[b1, b2]);
    }
    let template = mesh.faces[f1 as usize].clone();
    mesh.faces.push(MeshFace {
        vertices: vec![a1, a2, b2, b1],
        uv: Default::default(),
        ..template
    });
    let face = (mesh.faces.len() - 1) as u32;
    // `a` and `b` are no longer used by any face; `compact` drops them.
    let remap = vec![((a, p1), a1), ((a, q2), a2), ((b, n1), b1), ((b, r2), b2)];
    Ok((face, remap))
}

/// Inserts a vertex in the middle of each edge (in every face that uses
/// it). Returns the new vertices.
pub fn subdivide_edges(mesh: &mut EditableMesh, edges: &[[u32; 2]]) -> OpResult<Vec<u32>> {
    let edges = check_edges(mesh, edges)?;
    room_for(mesh, edges.len(), 0)?;
    let mut mids = BTreeMap::new();
    for e in &edges {
        let p = (mesh.vertices[e[0] as usize] + mesh.vertices[e[1] as usize]) * 0.5;
        mids.insert(*e, push_vertex(mesh, p));
    }
    insert_on_edges(mesh, &mids);
    Ok(mids.values().copied().collect())
}

/// Puts each `mids` vertex between its edge's ends in every face using
/// the edge.
fn insert_on_edges(mesh: &mut EditableMesh, mids: &BTreeMap<[u32; 2], u32>) {
    for face in &mut mesh.faces {
        let k = face.vertices.len();
        let mut out = Vec::with_capacity(k * 2);
        for i in 0..k {
            let (a, b) = (face.vertices[i], face.vertices[(i + 1) % k]);
            out.push(a);
            if let Some(m) = mids.get(&[a.min(b), a.max(b)]) {
                out.push(*m);
            }
        }
        if out.len() <= MAX_FACE_VERTICES {
            face.vertices = out;
        }
    }
}

/// Splits each face into quads around its centre (a quad into four),
/// through the middle of its edges; neighbours get the edge midpoints too
/// so the surface stays closed. Returns all the faces the selection became.
pub fn subdivide_faces(mesh: &mut EditableMesh, faces: &[u32]) -> OpResult<Vec<u32>> {
    let set = check_faces(mesh, faces)?;
    let corners: Vec<(u32, Vec<u32>)> = set
        .iter()
        .map(|&f| (f, mesh.faces[f as usize].vertices.clone()))
        .collect();
    let edge_set: Vec<[u32; 2]> = corners
        .iter()
        .flat_map(|(_, c)| {
            (0..c.len()).map(move |i| {
                let (a, b) = (c[i], c[(i + 1) % c.len()]);
                [a.min(b), a.max(b)]
            })
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let total: usize = corners.iter().map(|(_, c)| c.len()).sum();
    room_for(mesh, edge_set.len() + corners.len(), total)?;
    let mut mids = BTreeMap::new();
    for e in &edge_set {
        let p = (mesh.vertices[e[0] as usize] + mesh.vertices[e[1] as usize]) * 0.5;
        mids.insert(*e, push_vertex(mesh, p));
    }
    insert_on_edges(mesh, &mids);
    let mut out = Vec::new();
    for (f, c) in corners {
        let center = c.iter().map(|v| mesh.vertices[*v as usize]).sum::<Vec3>() / c.len() as f32;
        let cv = push_vertex(mesh, center);
        let template = mesh.faces[f as usize].clone();
        let n = c.len();
        let mid = |i: usize| {
            let (a, b) = (c[i % n], c[(i + 1) % n]);
            mids[&[a.min(b), a.max(b)]]
        };
        for (i, &corner) in c.iter().enumerate() {
            let quad = vec![corner, mid(i), cv, mid(i + n - 1)];
            if i == 0 {
                mesh.faces[f as usize] = like(&template, quad);
                out.push(f);
            } else {
                mesh.faces.push(like(&template, quad));
                out.push((mesh.faces.len() - 1) as u32);
            }
        }
    }
    Ok(out)
}

/// Cuts a loop through the ring of quads that `edge` crosses, at
/// `position` (0..1) along the edge: every quad of the ring is split in
/// two, and faces at the ends of an open ring get the new vertex on their
/// edge. Returns the new edges of the loop.
pub fn loop_cut(mesh: &mut EditableMesh, edge: [u32; 2], position: f32) -> OpResult<Vec<[u32; 2]>> {
    let e = check_edges(mesh, &[edge])?[0];
    if !(position.is_finite() && position > 0.0 && position < 1.0) {
        return Err(MeshEditError::BadAmount(
            "the cut position must be between 0 and 1 (exclusive)".into(),
        ));
    }
    let users = edge_faces(mesh);
    // Crossed edges, directed so the cut is at `position` from the first
    // vertex, and the quads cut (with the two edges they are cut through).
    let mut crossed: BTreeMap<[u32; 2], (u32, u32)> = BTreeMap::new();
    let mut quads: BTreeMap<u32, ([u32; 2], [u32; 2])> = BTreeMap::new();
    crossed.insert(e, (edge[0], edge[1]));
    for &start in users.get(&e).map(Vec::as_slice).unwrap_or(&[]) {
        let (mut from, mut to) = (edge[0], edge[1]);
        let mut face = start;
        loop {
            if quads.contains_key(&face) {
                break;
            }
            let f = &mesh.faces[face as usize];
            if f.vertices.len() != 4 {
                break;
            }
            let i = f.vertices.iter().position(|v| *v == from);
            let j = f.vertices.iter().position(|v| *v == to);
            let (Some(i), Some(j)) = (i, j) else { break };
            // The opposite edge: the two other corners, `to`'s neighbour
            // first (it corresponds to `from`'s... see below).
            let (oi, oj) = if (i + 1) % 4 == j {
                ((j + 1) % 4, (i + 3) % 4)
            } else {
                ((j + 3) % 4, (i + 1) % 4)
            };
            // oj is adjacent to `from`, oi to `to`: the cut runs from
            // `from`→`to` to oj→oi.
            let (nf, nt) = (f.vertices[oj], f.vertices[oi]);
            let key = [nf.min(nt), nf.max(nt)];
            quads.insert(face, ([from.min(to), from.max(to)], key));
            crossed.entry(key).or_insert((nf, nt));
            let next = users
                .get(&key)
                .and_then(|fs| fs.iter().find(|x| **x != face).copied());
            match next {
                Some(n) => {
                    face = n;
                    from = nf;
                    to = nt;
                }
                None => break,
            }
        }
    }
    if quads.is_empty() {
        return Err(MeshEditError::Unsupported(
            "a loop cut runs through quads; this edge has no four-sided face next to it".into(),
        ));
    }
    room_for(mesh, crossed.len(), quads.len())?;
    let mut mids = BTreeMap::new();
    for (key, (a, b)) in &crossed {
        let p = mesh.vertices[*a as usize].lerp(mesh.vertices[*b as usize], position);
        mids.insert(*key, push_vertex(mesh, p));
    }
    insert_on_edges(mesh, &mids);
    let mut made = Vec::new();
    for (face, (e1, e2)) in quads {
        let (x, y) = (mids[&e1], mids[&e2]);
        let poly = mesh.faces[face as usize].clone();
        let i = poly.vertices.iter().position(|v| *v == x);
        let j = poly.vertices.iter().position(|v| *v == y);
        let (Some(i), Some(j)) = (i, j) else { continue };
        let (i, j) = (i.min(j), i.max(j));
        let first: Vec<u32> = poly.vertices[i..=j].to_vec();
        let second: Vec<u32> = poly.vertices[j..]
            .iter()
            .chain(&poly.vertices[..=i])
            .copied()
            .collect();
        mesh.faces[face as usize] = like(&poly, first);
        mesh.faces.push(like(&poly, second));
        made.push([x.min(y), x.max(y)]);
    }
    Ok(made)
}

/// Merges the vertices into one at their centre. Faces that collapse are
/// removed. Returns the vertex map of the [`compact`] that follows (the
/// merged vertex is where the first selected one went).
pub fn merge_vertices(mesh: &mut EditableMesh, vertices: &[u32]) -> OpResult<Vec<Option<u32>>> {
    let set = check_vertices(mesh, vertices)?;
    if set.len() < 2 {
        return Err(MeshEditError::NothingSelected("two or more vertices"));
    }
    let center = set.iter().map(|v| mesh.vertices[*v as usize]).sum::<Vec3>() / set.len() as f32;
    let keep = *set.iter().next().unwrap_or(&0);
    mesh.vertices[keep as usize] = center;
    for face in &mut mesh.faces {
        for v in &mut face.vertices {
            if set.contains(v) {
                *v = keep;
            }
        }
    }
    Ok(compact(mesh))
}

/// Welds vertices closer than `distance` to each other (among `vertices`,
/// or the whole mesh when empty): each cluster becomes one vertex at its
/// centre. Returns the vertex map of the [`compact`] that follows.
pub fn weld_vertices(
    mesh: &mut EditableMesh,
    vertices: &[u32],
    distance: f32,
) -> OpResult<Vec<Option<u32>>> {
    finite_amount("weld distance", distance, 1000.0)?;
    let pool: Vec<u32> = if vertices.is_empty() {
        (0..mesh.vertices.len() as u32).collect()
    } else {
        check_vertices(mesh, vertices)?.into_iter().collect()
    };
    let d = distance.max(0.0);
    // Union-find over a grid of `d`-sized cells.
    let mut parent: HashMap<u32, u32> = pool.iter().map(|v| (*v, *v)).collect();
    fn find(parent: &mut HashMap<u32, u32>, v: u32) -> u32 {
        let mut r = v;
        while parent[&r] != r {
            r = parent[&r];
        }
        let mut c = v;
        while parent[&c] != r {
            let next = parent[&c];
            parent.insert(c, r);
            c = next;
        }
        r
    }
    let cell = |p: Vec3| -> [i64; 3] {
        let s = d.max(1e-6);
        (p / s).floor().as_i64vec3().to_array()
    };
    let mut grid: BTreeMap<[i64; 3], Vec<u32>> = BTreeMap::new();
    for &v in &pool {
        grid.entry(cell(mesh.vertices[v as usize]))
            .or_default()
            .push(v);
    }
    for &v in &pool {
        let p = mesh.vertices[v as usize];
        let c = cell(p);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let Some(others) = grid.get(&[c[0] + dx, c[1] + dy, c[2] + dz]) else {
                        continue;
                    };
                    for &o in others {
                        if o != v && mesh.vertices[o as usize].distance(p) <= d {
                            let (ra, rb) = (find(&mut parent, v), find(&mut parent, o));
                            if ra != rb {
                                parent.insert(ra.max(rb), ra.min(rb));
                            }
                        }
                    }
                }
            }
        }
    }
    let mut clusters: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for &v in &pool {
        let r = find(&mut parent, v);
        clusters.entry(r).or_default().push(v);
    }
    let mut to: HashMap<u32, u32> = HashMap::new();
    for (root, members) in &clusters {
        if members.len() > 1 {
            let c = members
                .iter()
                .map(|v| mesh.vertices[*v as usize])
                .sum::<Vec3>()
                / members.len() as f32;
            mesh.vertices[*root as usize] = c;
            for m in members {
                to.insert(*m, *root);
            }
        }
    }
    for face in &mut mesh.faces {
        for v in &mut face.vertices {
            if let Some(r) = to.get(v) {
                *v = *r;
            }
        }
    }
    Ok(compact(mesh))
}

/// Removes the faces. Returns the vertex map of the [`compact`] that
/// follows.
pub fn delete_faces(mesh: &mut EditableMesh, faces: &[u32]) -> OpResult<Vec<Option<u32>>> {
    let set = check_faces(mesh, faces)?;
    let mut i = 0u32;
    mesh.faces.retain(|_| {
        let keep = !set.contains(&i);
        i += 1;
        keep
    });
    Ok(compact(mesh))
}

/// Reverses the faces' winding (their normals turn around).
pub fn flip_faces(mesh: &mut EditableMesh, faces: &[u32]) -> OpResult<()> {
    let set = check_faces(mesh, faces)?;
    for f in set {
        mesh.faces[f as usize].vertices.reverse();
    }
    Ok(())
}

/// Cleans the mesh up after an operation: repeated corners in a face are
/// collapsed, faces left with fewer than three corners are removed, and
/// vertices no face uses are dropped. Returns where every old vertex went
/// (`None`: removed).
pub fn compact(mesh: &mut EditableMesh) -> Vec<Option<u32>> {
    for face in &mut mesh.faces {
        face.vertices.dedup();
        while face.vertices.len() > 1 && face.vertices.first() == face.vertices.last() {
            face.vertices.pop();
        }
        // Spikes (a, b, a) left by merges.
        let mut changed = true;
        while changed && face.vertices.len() >= 3 {
            changed = false;
            let k = face.vertices.len();
            for i in 0..k {
                if face.vertices[(i + k - 1) % k] == face.vertices[(i + 1) % k] {
                    let (lo, hi) = (i.min((i + 1) % k), i.max((i + 1) % k));
                    face.vertices.remove(hi);
                    face.vertices.remove(lo);
                    changed = true;
                    break;
                }
            }
        }
    }
    let count = mesh.vertices.len() as u32;
    mesh.faces.retain(|f| {
        let mut s = f.vertices.clone();
        s.sort_unstable();
        s.dedup();
        s.len() >= 3 && s.len() == f.vertices.len() && f.vertices.iter().all(|v| *v < count)
    });
    let mut used = vec![false; mesh.vertices.len()];
    for f in &mesh.faces {
        for &v in &f.vertices {
            used[v as usize] = true;
        }
    }
    let mut map = vec![None; mesh.vertices.len()];
    let mut kept = Vec::new();
    for (i, p) in mesh.vertices.iter().enumerate() {
        if used[i] {
            map[i] = Some(kept.len() as u32);
            kept.push(*p);
        }
    }
    mesh.vertices = kept;
    for f in &mut mesh.faces {
        for v in &mut f.vertices {
            *v = map[*v as usize].unwrap_or(0);
        }
    }
    map
}

/// The vertices of the faces (ascending, no duplicates).
pub fn face_vertices(mesh: &EditableMesh, faces: &[u32]) -> Vec<u32> {
    let mut out: Vec<u32> = faces
        .iter()
        .filter_map(|f| mesh.faces.get(*f as usize))
        .flat_map(|f| f.vertices.iter().copied())
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The vertices of the edges (ascending, no duplicates).
pub fn edge_vertices(edges: &[[u32; 2]]) -> Vec<u32> {
    let mut out: Vec<u32> = edges.iter().flatten().copied().collect();
    out.sort_unstable();
    out.dedup();
    out
}

//! Queries on a [`NavMesh`]: A* over the polygon graph, funnel string-pulling into
//! smooth paths, nearest points, walkability raycasts, random points and constrained
//! movement along the surface.
//!
//! A [`NavQuery`] owns the search scratch memory (node pool and open list), so repeated
//! queries do not allocate once it has warmed up. Searches are bounded by a node budget;
//! when the goal is unreachable (or the budget runs out) the path leads to the explored
//! polygon closest to the goal and is flagged as partial, like Detour's.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use glam::{Vec2, Vec3};

use crate::detail::area2;
use crate::navmesh::{NavMesh, NodeRef, QueryFilter, dist_pt_seg_2d, point_in_poly};

/// Default node budget of one path search.
pub const DEFAULT_MAX_NODES: usize = 16_384;

/// Default half size of the box searched around query points to find the mesh.
pub const DEFAULT_EXTENTS: Vec3 = Vec3::new(2.0, 4.0, 2.0);

/// What a path point is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointKind {
    /// The start position.
    Start,
    /// A corner where the path turns.
    Corner,
    /// The entry of an off-mesh link (traverse the link from here).
    LinkStart,
    /// The exit of an off-mesh link.
    LinkEnd,
    /// The end of the path.
    End,
}

/// One point of a smoothed path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathPoint {
    /// Position on the mesh.
    pub pos: Vec3,
    /// Role of the point.
    pub kind: PointKind,
    /// The link node for `LinkStart`, otherwise the polygon the point leads into.
    pub node: NodeRef,
}

/// A path between two points.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavPath {
    /// The smoothed (string-pulled) points, start and end included.
    pub points: Vec<PathPoint>,
    /// The polygons and links the path crosses.
    pub corridor: Vec<NodeRef>,
    /// The goal was unreachable: the path ends at the closest reachable point.
    pub partial: bool,
}

impl NavPath {
    /// Total length of the smoothed path, with off-mesh links counted as straight lines
    /// (see [`NavPath::length_on`] for their real traversal length).
    pub fn length(&self) -> f32 {
        path_length(self.points.iter().map(|p| p.pos))
    }

    /// Total length of the path as agents travel it on `mesh`: like [`NavPath::length`],
    /// but each off-mesh link counts its traversal length (the arc for jumps).
    pub fn length_on(&self, mesh: &NavMesh) -> f32 {
        points_length_on(mesh, &self.points)
    }

    /// The end point (the closest reachable point for partial paths).
    pub fn end(&self) -> Option<Vec3> {
        self.points.last().map(|p| p.pos)
    }
}

/// Sum of the segment lengths of a polyline.
pub fn path_length(points: impl IntoIterator<Item = Vec3>) -> f32 {
    let mut it = points.into_iter();
    let Some(mut prev) = it.next() else {
        return 0.0;
    };
    let mut len = 0.0;
    for p in it {
        len += p.distance(prev);
        prev = p;
    }
    len
}

/// Length of a run of path points as agents travel it: segments that start at a
/// [`PointKind::LinkStart`] use the link's traversal length ([`NavMesh::link_length`]).
pub fn points_length_on(mesh: &NavMesh, points: &[PathPoint]) -> f32 {
    let mut len = 0.0;
    for w in points.windows(2) {
        let chord = w[0].pos.distance(w[1].pos);
        len += if w[0].kind == PointKind::LinkStart {
            mesh.link_length(w[0].node).unwrap_or(chord)
        } else {
            chord
        };
    }
    len
}

/// Result of a walkability raycast.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RaycastHit {
    /// A wall was hit before the end point.
    pub hit: bool,
    /// Fraction of the segment that is walkable (1 when not hit).
    pub t: f32,
    /// Where the walk stops (on the mesh).
    pub point: Vec3,
    /// Normal of the wall that was hit (horizontal, pointing back at the start).
    pub normal: Vec3,
    /// Polygons crossed.
    pub path: Vec<NodeRef>,
}

/// A small deterministic random number generator (xorshift64*).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NavRng(u64);

impl NavRng {
    /// A generator from a seed (0 is replaced by a fixed non-zero seed).
    pub fn new(seed: u64) -> Self {
        NavRng(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    /// Next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Uniform float in `[0, 1)`.
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }
}

#[derive(Clone, Copy, Debug)]
struct Node {
    r: NodeRef,
    parent: u32,
    pos: Vec3,
    g: f32,
    f: f32,
    closed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Open {
    f: f32,
    idx: u32,
}

impl Eq for Open {}

impl Ord for Open {
    fn cmp(&self, o: &Self) -> Ordering {
        // Max-heap: smaller f first, then lower node index (deterministic ties).
        o.f.total_cmp(&self.f).then_with(|| o.idx.cmp(&self.idx))
    }
}

impl PartialOrd for Open {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

const NO_PARENT: u32 = u32::MAX;

/// Reusable search state for path queries (see the module docs).
#[derive(Debug)]
pub struct NavQuery {
    nodes: Vec<Node>,
    index: HashMap<NodeRef, u32>,
    open: BinaryHeap<Open>,
    max_nodes: usize,
}

impl Default for NavQuery {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_NODES)
    }
}

impl NavQuery {
    /// A query object with a node budget per search.
    pub fn new(max_nodes: usize) -> Self {
        Self {
            nodes: Vec::new(),
            index: HashMap::new(),
            open: BinaryHeap::new(),
            max_nodes: max_nodes.clamp(16, 1 << 20),
        }
    }

    fn reset(&mut self) {
        self.nodes.clear();
        self.index.clear();
        self.open.clear();
    }

    /// A* from `start` (at `start_pos`) to `end` (at `end_pos`). `end` may be
    /// [`NodeRef::NONE`] when the goal is off the mesh. Returns the corridor and whether it
    /// is partial.
    pub fn find_corridor(
        &mut self,
        mesh: &NavMesh,
        start: NodeRef,
        start_pos: Vec3,
        end: NodeRef,
        end_pos: Vec3,
        filter: &QueryFilter,
    ) -> Option<(Vec<NodeRef>, bool)> {
        if !mesh.is_valid(start)
            || start.is_link()
            || !start_pos.is_finite()
            || !end_pos.is_finite()
        {
            return None;
        }
        self.reset();
        if start == end {
            return Some((vec![start], false));
        }
        let h_scale = filter.min_cost();
        let h0 = start_pos.distance(end_pos) * h_scale;
        self.nodes.push(Node {
            r: start,
            parent: NO_PARENT,
            pos: start_pos,
            g: 0.0,
            f: h0,
            closed: false,
        });
        self.index.insert(start, 0);
        self.open.push(Open { f: h0, idx: 0 });
        // The closed polygon closest to the goal (for partial paths).
        let mut best = (
            mesh.closest_point_on_poly(start, end_pos)
                .map_or(f32::INFINITY, |(p, _)| p.distance_squared(end_pos)),
            0u32,
        );
        let max_nodes = self.max_nodes;
        let mut found: Option<u32> = None;
        let mut out_of_nodes = false;
        while let Some(Open { f, idx }) = self.open.pop() {
            let cur = self.nodes[idx as usize];
            if cur.closed || f != cur.f {
                continue;
            }
            self.nodes[idx as usize].closed = true;
            if cur.r == end {
                found = Some(idx);
                break;
            }
            if idx != 0
                && !cur.r.is_link()
                && let Some((p, _)) = mesh.closest_point_on_poly(cur.r, end_pos)
            {
                let d = p.distance_squared(end_pos);
                if d < best.0 {
                    best = (d, idx);
                }
            }
            let cur_area_cost = mesh.area_of(cur.r).map_or(1.0, |a| filter.cost(a));
            let mut expand = |to: NodeRef,
                              npos: Vec3,
                              seg_cost: f32,
                              nodes: &mut Vec<Node>,
                              index: &mut HashMap<NodeRef, u32>,
                              open: &mut BinaryHeap<Open>| {
                let mut g = cur.g + seg_cost;
                let mut h = npos.distance(end_pos) * h_scale;
                if to == end {
                    let end_cost = mesh.area_of(to).map_or(1.0, |a| filter.cost(a));
                    g += npos.distance(end_pos) * end_cost;
                    h = 0.0;
                }
                let f = g + h;
                match index.get(&to) {
                    Some(&ni) => {
                        let n = &mut nodes[ni as usize];
                        if g >= n.g {
                            return;
                        }
                        n.g = g;
                        n.f = f;
                        n.parent = idx;
                        n.pos = npos;
                        n.closed = false;
                        open.push(Open { f, idx: ni });
                    }
                    None => {
                        if nodes.len() >= max_nodes {
                            out_of_nodes = true;
                            return;
                        }
                        let ni = nodes.len() as u32;
                        nodes.push(Node {
                            r: to,
                            parent: idx,
                            pos: npos,
                            g,
                            f,
                            closed: false,
                        });
                        index.insert(to, ni);
                        open.push(Open { f, idx: ni });
                    }
                }
            };
            if cur.r.is_link() {
                if let Some((l, entry, exit, to)) = mesh.link_node(cur.r) {
                    // The traversal length (the arc for jumps), from the link's entry.
                    let len = mesh
                        .link_length(cur.r)
                        .unwrap_or_else(|| entry.distance(exit));
                    let cost = len * l.cost * filter.cost(l.area);
                    if mesh.area_of(to).is_some_and(|a| filter.passes(a)) {
                        expand(
                            to,
                            exit,
                            cost,
                            &mut self.nodes,
                            &mut self.index,
                            &mut self.open,
                        );
                    }
                }
            } else {
                let parent_ref =
                    (cur.parent != NO_PARENT).then(|| self.nodes[cur.parent as usize].r);
                for link in mesh.links(cur.r) {
                    if Some(link.to) == parent_ref {
                        continue;
                    }
                    let Some(area) = mesh.area_of(link.to) else {
                        continue;
                    };
                    if !filter.passes(area) {
                        continue;
                    }
                    let npos = if link.to.is_link() {
                        link.a
                    } else {
                        (link.a + link.b) * 0.5
                    };
                    let cost = cur.pos.distance(npos) * cur_area_cost;
                    expand(
                        link.to,
                        npos,
                        cost,
                        &mut self.nodes,
                        &mut self.index,
                        &mut self.open,
                    );
                }
            }
        }
        let (last, partial) = match found {
            Some(i) => (i, false),
            None => {
                let _ = out_of_nodes;
                (best.1, true)
            }
        };
        let mut corridor = Vec::new();
        let mut i = last;
        let mut guard = 0;
        while i != NO_PARENT && guard <= self.nodes.len() {
            corridor.push(self.nodes[i as usize].r);
            i = self.nodes[i as usize].parent;
            guard += 1;
        }
        corridor.reverse();
        // A partial path never ends on a link node.
        while corridor.last().is_some_and(|r| r.is_link()) {
            corridor.pop();
        }
        if corridor.is_empty() {
            corridor.push(start);
        }
        Some((corridor, partial))
    }

    /// Finds a smoothed path from `from` to `to`; both are snapped to the mesh within
    /// `extents`. When `to` is off the mesh or unreachable, the path is partial and ends at
    /// the closest reachable point.
    pub fn find_path(
        &mut self,
        mesh: &NavMesh,
        from: Vec3,
        to: Vec3,
        extents: Vec3,
        filter: &QueryFilter,
    ) -> Option<NavPath> {
        let (start, start_pos) = mesh.find_nearest_poly(from, extents, filter)?;
        let end = mesh.find_nearest_poly(to, extents, filter);
        let (end_ref, end_pos) = end.unwrap_or((NodeRef::NONE, to));
        let (corridor, mut partial) =
            self.find_corridor(mesh, start, start_pos, end_ref, end_pos, filter)?;
        let last = *corridor.last()?;
        let goal = if partial || end_ref == NodeRef::NONE {
            partial = true;
            mesh.closest_point_on_poly(last, end_pos)
                .map_or(end_pos, |(p, _)| p)
        } else {
            end_pos
        };
        let corridor = optimize_corridor(mesh, start_pos, goal, corridor, filter);
        let points = straight_path(mesh, start_pos, goal, &corridor);
        Some(NavPath {
            points,
            corridor,
            partial,
        })
    }

    /// Breadth-first search for a random point reachable from `start` within `radius`
    /// (path distance through portals), weighted by polygon area.
    pub fn random_point_around(
        &mut self,
        mesh: &NavMesh,
        start: NodeRef,
        start_pos: Vec3,
        radius: f32,
        filter: &QueryFilter,
        rng: &mut NavRng,
    ) -> Option<(NodeRef, Vec3)> {
        if !mesh.is_valid(start) || start.is_link() || !(radius.is_finite() && radius >= 0.0) {
            return None;
        }
        self.reset();
        let r2 = radius * radius;
        let mut chosen: Option<NodeRef> = None;
        let mut total = 0.0f32;
        self.index.insert(start, 0);
        let mut queue = std::collections::VecDeque::from([start]);
        let mut visited = 0usize;
        while let Some(cur) = queue.pop_front() {
            visited += 1;
            if visited > self.max_nodes {
                break;
            }
            let a = poly_area(mesh, cur);
            if a > 0.0 {
                total += a;
                if rng.next_f32() * total <= a {
                    chosen = Some(cur);
                }
            }
            for link in mesh.links(cur) {
                let to = if link.to.is_link() {
                    match mesh.link_node(link.to) {
                        Some((l, _, _, exit)) if filter.passes(l.area) => exit,
                        _ => continue,
                    }
                } else {
                    link.to
                };
                if self.index.contains_key(&to)
                    || !mesh.area_of(to).is_some_and(|ar| filter.passes(ar))
                {
                    continue;
                }
                let (d, _) = dist_pt_seg_2d(start_pos, link.a, link.b);
                if d > r2 {
                    continue;
                }
                self.index.insert(to, 0);
                queue.push_back(to);
            }
        }
        let r = chosen?;
        Some((r, random_point_in_poly(mesh, r, rng)?))
    }
}

/// Doubled xz area of a polygon.
fn poly_area(mesh: &NavMesh, r: NodeRef) -> f32 {
    let Some((tile, p)) = mesh.poly(r) else {
        return 0.0;
    };
    let v = tile.poly_verts(p);
    let v = v.as_slice();
    (1..v.len().saturating_sub(1))
        .map(|i| area2(v[0], v[i], v[i + 1]).max(0.0))
        .sum()
}

/// A uniformly distributed point of polygon `r`.
pub fn random_point_in_poly(mesh: &NavMesh, r: NodeRef, rng: &mut NavRng) -> Option<Vec3> {
    let (tile, p) = mesh.poly(r)?;
    let v = tile.poly_verts(p);
    let v = v.as_slice();
    let total: f32 = (1..v.len() - 1)
        .map(|i| area2(v[0], v[i], v[i + 1]).max(0.0))
        .sum();
    let mut pick = rng.next_f32() * total;
    let mut tri = 1;
    for i in 1..v.len() - 1 {
        let a = area2(v[0], v[i], v[i + 1]).max(0.0);
        tri = i;
        if pick <= a {
            break;
        }
        pick -= a;
    }
    let s = rng.next_f32();
    let t = rng.next_f32().sqrt();
    let a = 1.0 - t;
    let b = (1.0 - s) * t;
    let c = s * t;
    let mut q = v[0] * a + v[tri] * b + v[tri + 1] * c;
    if let Some(h) = mesh.poly_height(r, q) {
        q.y = h;
    }
    Some(q)
}

/// A random point anywhere on the mesh (areas allowed by `filter`), weighted by area.
pub fn random_point(
    mesh: &NavMesh,
    filter: &QueryFilter,
    rng: &mut NavRng,
) -> Option<(NodeRef, Vec3)> {
    let mut chosen = None;
    let mut total = 0.0f32;
    for r in mesh.poly_refs() {
        if !mesh.area_of(r).is_some_and(|a| filter.passes(a)) {
            continue;
        }
        let a = poly_area(mesh, r);
        if a <= 0.0 {
            continue;
        }
        total += a;
        if rng.next_f32() * total <= a {
            chosen = Some(r);
        }
    }
    let r = chosen?;
    Some((r, random_point_in_poly(mesh, r, rng)?))
}

fn vequal(a: Vec3, b: Vec3) -> bool {
    a.distance_squared(b) < 1e-6
}

/// The portal between corridor nodes `from` and `to` (left, right).
fn portal(mesh: &NavMesh, from: NodeRef, to: NodeRef) -> Option<(Vec3, Vec3)> {
    mesh.links(from)
        .iter()
        .find(|l| l.to == to)
        .map(|l| (l.a, l.b))
}

/// String-pulls a corridor of polygons into its shortest polyline (the "simple stupid
/// funnel"). Returns the points after `start`, `end` included.
fn funnel(mesh: &NavMesh, start: Vec3, end: Vec3, polys: &[NodeRef], out: &mut Vec<PathPoint>) {
    let mut portals: Vec<(Vec3, Vec3, NodeRef)> = Vec::with_capacity(polys.len());
    for w in polys.windows(2) {
        match portal(mesh, w[0], w[1]) {
            Some((l, r)) => portals.push((l, r, w[1])),
            None => break,
        }
    }
    let last = polys.last().copied().unwrap_or(NodeRef::NONE);
    portals.push((end, end, last));
    let mut apex = start;
    let mut left = start;
    let mut right = start;
    let (mut left_i, mut right_i) = (0usize, 0usize);
    let mut left_node = polys.first().copied().unwrap_or(NodeRef::NONE);
    let mut right_node = left_node;
    let mut i = 0usize;
    let mut guard = 0usize;
    let push = |out: &mut Vec<PathPoint>, pos: Vec3, node: NodeRef| {
        if out.last().is_none_or(|p| !vequal(p.pos, pos)) {
            out.push(PathPoint {
                pos,
                kind: PointKind::Corner,
                node,
            });
        }
    };
    while i < portals.len() && guard < portals.len() * 8 + 16 {
        guard += 1;
        let (pl, pr, node) = portals[i];
        // Tighten the right side.
        if area2(apex, right, pr) <= 0.0 {
            if vequal(apex, right) || area2(apex, left, pr) > 0.0 {
                right = pr;
                right_i = i;
                right_node = node;
            } else {
                push(out, left, left_node);
                apex = left;
                let apex_i = left_i;
                right = apex;
                right_i = apex_i;
                right_node = left_node;
                i = apex_i + 1;
                continue;
            }
        }
        // Tighten the left side.
        if area2(apex, left, pl) >= 0.0 {
            if vequal(apex, left) || area2(apex, right, pl) < 0.0 {
                left = pl;
                left_i = i;
                left_node = node;
            } else {
                push(out, right, right_node);
                apex = right;
                let apex_i = right_i;
                left = apex;
                left_i = apex_i;
                left_node = right_node;
                i = apex_i + 1;
                continue;
            }
        }
        i += 1;
    }
    push(out, end, last);
}

/// The smoothed path through a corridor (which may contain off-mesh links), start and end
/// included.
pub fn straight_path(
    mesh: &NavMesh,
    start: Vec3,
    end: Vec3,
    corridor: &[NodeRef],
) -> Vec<PathPoint> {
    let mut out = vec![PathPoint {
        pos: start,
        kind: PointKind::Start,
        node: corridor.first().copied().unwrap_or(NodeRef::NONE),
    }];
    let mut seg_start = start;
    let mut i = 0;
    while i < corridor.len() {
        let k = corridor[i..]
            .iter()
            .position(|r| r.is_link())
            .map_or(corridor.len(), |p| i + p);
        let link = (k < corridor.len())
            .then(|| mesh.link_node(corridor[k]))
            .flatten();
        let seg_end = link.map_or(end, |(_, entry, _, _)| entry);
        funnel(
            mesh,
            seg_start,
            seg_end,
            &corridor[i..k.max(i + 1).min(corridor.len())],
            &mut out,
        );
        match link {
            Some((_, _, exit, to)) => {
                match out.last_mut() {
                    Some(p) if vequal(p.pos, seg_end) && p.kind != PointKind::Start => {
                        p.kind = PointKind::LinkStart;
                        p.node = corridor[k];
                    }
                    _ => out.push(PathPoint {
                        pos: seg_end,
                        kind: PointKind::LinkStart,
                        node: corridor[k],
                    }),
                }
                out.push(PathPoint {
                    pos: exit,
                    kind: PointKind::LinkEnd,
                    node: to,
                });
                seg_start = exit;
                i = k + 1;
            }
            None => break,
        }
    }
    if let Some(p) = out.last_mut()
        && p.kind == PointKind::Corner
    {
        p.kind = PointKind::End;
    }
    if out.len() == 1 {
        out.push(PathPoint {
            pos: end,
            kind: PointKind::End,
            node: out[0].node,
        });
    }
    out
}

/// Removes unnecessary corners from a corridor: A* costs are measured between portal
/// midpoints, so the corridor it picks can zig-zag across large polygons (typically at tile
/// corners) and the funnel then bends where a straight line would do. Wherever a later path
/// point is visible along the surface (a [`raycast`] reaches it), the polygons the ray
/// crosses replace the corridor up to there. Off-mesh links are kept as they are.
pub fn optimize_corridor(
    mesh: &NavMesh,
    start: Vec3,
    end: Vec3,
    corridor: Vec<NodeRef>,
    filter: &QueryFilter,
) -> Vec<NodeRef> {
    if corridor.len() < 3 {
        return corridor;
    }
    let mut out: Vec<NodeRef> = Vec::with_capacity(corridor.len());
    let mut seg_start = start;
    let mut i = 0;
    while i < corridor.len() {
        let k = corridor[i..]
            .iter()
            .position(|r| r.is_link())
            .map_or(corridor.len(), |p| i + p);
        let link = (k < corridor.len())
            .then(|| mesh.link_node(corridor[k]))
            .flatten();
        let seg_end = link.map_or(end, |(_, entry, _, _)| entry);
        out.extend(optimize_segment(
            mesh,
            seg_start,
            seg_end,
            &corridor[i..k],
            filter,
        ));
        match link {
            Some((_, _, exit, _)) => {
                out.push(corridor[k]);
                seg_start = exit;
                i = k + 1;
            }
            None => break,
        }
    }
    out
}

fn optimize_segment(
    mesh: &NavMesh,
    start: Vec3,
    end: Vec3,
    seg: &[NodeRef],
    filter: &QueryFilter,
) -> Vec<NodeRef> {
    if seg.len() < 3 {
        return seg.to_vec();
    }
    let mut out = Vec::with_capacity(seg.len());
    let mut cur = 0usize;
    let mut pos = start;
    let mut pts = Vec::new();
    for _ in 0..64 {
        if cur + 1 >= seg.len() {
            break;
        }
        pts.clear();
        funnel(mesh, pos, end, &seg[cur..], &mut pts);
        if pts.len() <= 1 {
            break;
        }
        // Look past the first corner: the farthest visible path point wins.
        let mut shortcut = None;
        for j in (1..pts.len()).rev() {
            let Some(hit) = raycast(mesh, seg[cur], pos, pts[j].pos, filter) else {
                break;
            };
            if hit.hit {
                continue;
            }
            let Some(&last) = hit.path.last() else {
                continue;
            };
            if let Some(m) = seg[cur..].iter().rposition(|&r| r == last) {
                shortcut = Some((hit.path, cur + m, pts[j].pos));
                break;
            }
        }
        match shortcut {
            Some((path, m, p)) => {
                out.extend_from_slice(&path[..path.len() - 1]);
                cur = m;
                pos = p;
            }
            None => {
                // Walk to the first corner along the corridor itself.
                let c = pts[0].pos;
                let k = (cur..seg.len()).rev().find(|&k| {
                    mesh.poly(seg[k])
                        .is_some_and(|(t, p)| point_in_poly(t.poly_verts(p).as_slice(), c, 1e-3))
                });
                match k {
                    Some(k) if k > cur => {
                        out.extend_from_slice(&seg[cur..k]);
                        cur = k;
                        pos = c;
                    }
                    _ => break,
                }
            }
        }
    }
    out.extend_from_slice(&seg[cur..]);
    out
}

/// Casts a walkability ray from `start` (on polygon `start_ref`) towards `end` along the
/// surface. The ray stops at the first wall (an edge without a usable neighbour).
pub fn raycast(
    mesh: &NavMesh,
    start_ref: NodeRef,
    start: Vec3,
    end: Vec3,
    filter: &QueryFilter,
) -> Option<RaycastHit> {
    if !mesh.is_valid(start_ref) || start_ref.is_link() || !start.is_finite() || !end.is_finite() {
        return None;
    }
    let mut cur = start_ref;
    let mut hit = RaycastHit {
        path: vec![cur],
        t: 1.0,
        point: end,
        ..RaycastHit::default()
    };
    let dir = end - start;
    for _ in 0..4096 {
        let (tile, poly) = mesh.poly(cur)?;
        let verts = tile.poly_verts(poly);
        let v = verts.as_slice();
        let Some((_tmin, tmax, seg_max)) = intersect_segment_poly(start, end, v) else {
            // The start is not over its polygon: nothing is walkable.
            hit.hit = true;
            hit.t = 0.0;
            hit.point = start;
            return Some(hit);
        };
        if tmax >= 1.0 || seg_max.is_none() {
            hit.t = 1.0;
            let mut p = end;
            if let Some(h) = mesh.poly_height(cur, p) {
                p.y = h;
            }
            hit.point = p;
            return Some(hit);
        }
        let e = seg_max.unwrap_or(0);
        let crossing = start + dir * tmax;
        let mut next = None;
        for l in mesh.links(cur) {
            if l.edge as usize != e || l.to.is_link() {
                continue;
            }
            if !mesh.area_of(l.to).is_some_and(|a| filter.passes(a)) {
                continue;
            }
            // Partial (tile-border) portals: the crossing must be within the portal.
            let (d, _) = dist_pt_seg_2d(crossing, l.a, l.b);
            if d <= 1e-4 {
                next = Some(l.to);
                break;
            }
        }
        match next {
            Some(n) => {
                cur = n;
                hit.path.push(n);
            }
            None => {
                let a = v[e];
                let b = v[(e + 1) % v.len()];
                let n = Vec3::new(b.z - a.z, 0.0, -(b.x - a.x)).normalize_or_zero();
                hit.hit = true;
                hit.t = tmax;
                hit.normal = n;
                let mut p = crossing;
                if let Some(h) = mesh.poly_height(cur, p) {
                    p.y = h;
                }
                hit.point = p;
                return Some(hit);
            }
        }
    }
    Some(hit)
}

/// Clips segment `p0 p1` against a convex polygon in xz; returns (enter t, exit t, exit
/// edge) or `None` if the segment misses it.
fn intersect_segment_poly(p0: Vec3, p1: Vec3, v: &[Vec3]) -> Option<(f32, f32, Option<usize>)> {
    const EPS: f32 = 1e-8;
    let perp = |u: Vec3, w: Vec3| u.z * w.x - u.x * w.z;
    let mut tmin = 0.0f32;
    let mut tmax = 1.0f32;
    let mut seg_max = None;
    let dir = p1 - p0;
    let n = v.len();
    for j in 0..n {
        let a = v[j];
        let b = v[(j + 1) % n];
        let edge = b - a;
        let diff = p0 - a;
        let num = perp(edge, diff);
        let den = perp(dir, edge);
        if den.abs() < EPS {
            if num < -1e-6 {
                return None;
            }
            continue;
        }
        let t = num / den;
        if den < 0.0 {
            if t > tmin {
                tmin = t;
            }
            if tmin > tmax {
                return None;
            }
        } else {
            if t < tmax {
                tmax = t;
                seg_max = Some(j);
            }
            if tmax < tmin {
                return None;
            }
        }
    }
    Some((tmin, tmax, seg_max))
}

/// Moves from `start` (on polygon `start_ref`) towards `target`, constrained to the mesh
/// (sliding along walls), searching at most `max_visited` polygons. Returns the reached
/// position (with surface height) and the polygons from `start_ref` to the final one.
pub fn move_along_surface(
    mesh: &NavMesh,
    start_ref: NodeRef,
    start: Vec3,
    target: Vec3,
    filter: &QueryFilter,
    max_visited: usize,
) -> Option<(Vec3, Vec<NodeRef>)> {
    if !mesh.is_valid(start_ref) || start_ref.is_link() || !start.is_finite() || !target.is_finite()
    {
        return None;
    }
    let search_radius_sq = {
        let r = Vec2::new(target.x - start.x, target.z - start.z).length() * 0.5 + 0.001;
        r * r
    };
    let search_pos = (start + target) * 0.5;
    let mut visited: Vec<(NodeRef, usize)> = vec![(start_ref, usize::MAX)];
    let mut head = 0;
    let mut best = (f32::INFINITY, 0usize, start);
    let mut reached = false;
    while head < visited.len() {
        let (cur, _) = visited[head];
        let cur_i = head;
        head += 1;
        let Some((tile, poly)) = mesh.poly(cur) else {
            continue;
        };
        let verts = tile.poly_verts(poly);
        let v = verts.as_slice();
        if point_in_poly(v, target, 0.0) {
            best = (0.0, cur_i, target);
            reached = true;
            break;
        }
        let n = v.len();
        for e in 0..n {
            let walkable: Vec<NodeRef> = mesh
                .links(cur)
                .iter()
                .filter(|l| l.edge as usize == e && !l.to.is_link())
                .filter(|l| mesh.area_of(l.to).is_some_and(|a| filter.passes(a)))
                .map(|l| l.to)
                .collect();
            let (a, b) = (v[e], v[(e + 1) % n]);
            if walkable.is_empty() {
                let (d, t) = dist_pt_seg_2d(target, a, b);
                if d < best.0 {
                    best = (d, cur_i, a.lerp(b, t));
                }
                continue;
            }
            for to in walkable {
                if visited.iter().any(|&(r, _)| r == to) || visited.len() >= max_visited.max(1) {
                    continue;
                }
                let l = mesh.links(cur).iter().find(|l| l.to == to);
                let Some(l) = l else { continue };
                let (d, _) = dist_pt_seg_2d(search_pos, l.a, l.b);
                if d > search_radius_sq {
                    continue;
                }
                visited.push((to, cur_i));
            }
        }
    }
    let (_, end_i, mut pos) = best;
    let _ = reached;
    let mut path = Vec::new();
    let mut i = end_i;
    while i != usize::MAX {
        path.push(visited[i].0);
        i = visited[i].1;
    }
    path.reverse();
    let last = *path.last()?;
    pos.y = mesh.poly_height(last, pos).unwrap_or(pos.y);
    Some((pos, path))
}

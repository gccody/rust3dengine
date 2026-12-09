//! The runtime navigation mesh: a grid of tiles of convex polygons, stitched together
//! along tile borders, plus off-mesh links.
//!
//! Off-mesh links have a [`LinkKind`]: walked in a straight line (ladders, ramps the bake
//! missed), jumped along a parabolic arc (gaps, ledges, drops) or crossed instantly
//! (teleporters). The traversal length of every link (the arc length for jumps) is
//! computed once when the link is attached, so path costs and agents use the same
//! number without recomputing the curve.
//!
//! Tiles can be replaced one at a time (local rebakes for carving obstacles); every slot
//! carries a *salt* that is part of each polygon reference, so references held by agents
//! into a replaced tile become invalid instead of silently pointing at a different
//! polygon. Connections (internal neighbours, tile-border portals, off-mesh links) are
//! precomputed per polygon so searches only follow a list.

use glam::{Vec2, Vec3};

use crate::config::{BakeConfig, MAX_AREAS, MAX_VERTS_PER_POLY};
use crate::detail::area2;
use crate::geometry::Aabb;
use crate::polymesh::PORTAL_FLAG;

/// Most tiles of one navmesh (20 bits of a [`NodeRef`]).
pub const MAX_TILES: u32 = 1 << 20;
/// Most polygons of one tile (20 bits of a [`NodeRef`]).
pub const MAX_POLYS_PER_TILE: u32 = 1 << 20;
/// Most off-mesh links.
pub const MAX_OFF_MESH_LINKS: usize = 1 << 16;

const LINK_BIT: u64 = 1 << 63;
const SALT_MASK: u32 = (1 << 23) - 1;
const LINK_SALT_MASK: u32 = (1 << 30) - 1;

/// A reference to a node of the navigation graph: a polygon or one direction of an
/// off-mesh link. References become invalid when their tile is rebaked or the links are
/// replaced. `NodeRef::NONE` is never valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct NodeRef(pub u64);

impl NodeRef {
    /// The invalid reference.
    pub const NONE: NodeRef = NodeRef(0);

    pub(crate) fn poly(salt: u32, tile: u32, poly: u32) -> NodeRef {
        NodeRef(
            (u64::from(salt & SALT_MASK) << 40)
                | (u64::from(tile & (MAX_TILES - 1)) << 20)
                | u64::from(poly & (MAX_POLYS_PER_TILE - 1)),
        )
    }

    pub(crate) fn link(salt: u32, index: u32, reverse: bool) -> NodeRef {
        NodeRef(
            LINK_BIT
                | (u64::from(salt & LINK_SALT_MASK) << 33)
                | (u64::from(reverse) << 32)
                | u64::from(index),
        )
    }

    /// Is this an off-mesh link node?
    pub fn is_link(self) -> bool {
        self.0 & LINK_BIT != 0
    }

    pub(crate) fn salt(self) -> u32 {
        if self.is_link() {
            ((self.0 >> 33) as u32) & LINK_SALT_MASK
        } else {
            ((self.0 >> 40) as u32) & SALT_MASK
        }
    }

    pub(crate) fn tile(self) -> usize {
        ((self.0 >> 20) as u32 & (MAX_TILES - 1)) as usize
    }

    pub(crate) fn index(self) -> usize {
        if self.is_link() {
            (self.0 & 0xffff_ffff) as usize
        } else {
            (self.0 as u32 & (MAX_POLYS_PER_TILE - 1)) as usize
        }
    }

    pub(crate) fn reverse(self) -> bool {
        self.0 & (1 << 32) != 0
    }
}

/// Which areas a query may use and what they cost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QueryFilter {
    /// Bit `a` set: area `a` may be traversed.
    pub include: u32,
    /// Cost multiplier per area (distance × cost).
    pub costs: [f32; MAX_AREAS],
}

impl Default for QueryFilter {
    fn default() -> Self {
        Self {
            include: crate::ALL_AREAS,
            costs: [1.0; MAX_AREAS],
        }
    }
}

impl QueryFilter {
    /// A filter using the navmesh's area costs and every area.
    pub fn for_mesh(mesh: &NavMesh) -> Self {
        Self {
            include: crate::ALL_AREAS,
            costs: mesh.area_costs,
        }
    }

    /// May area `a` be traversed?
    pub fn passes(&self, a: u8) -> bool {
        (a as usize) < MAX_AREAS
            && self.include & (1 << a) != 0
            && self.costs[a as usize] < f32::INFINITY
    }

    /// Cost multiplier of area `a`.
    pub fn cost(&self, a: u8) -> f32 {
        self.costs.get(a as usize).copied().unwrap_or(1.0)
    }

    /// The smallest cost of any included area (keeps the A* heuristic admissible).
    pub fn min_cost(&self) -> f32 {
        let mut m = f32::INFINITY;
        for a in 0..MAX_AREAS {
            if self.include & (1 << a) != 0 {
                m = m.min(self.costs[a]);
            }
        }
        if m.is_finite() { m.max(0.0) } else { 1.0 }
    }
}

/// One convex polygon of a tile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavPoly {
    /// Vertex indices into the tile's `verts` (first `nverts` are used).
    pub verts: [u16; MAX_VERTS_PER_POLY],
    /// Per edge: `0` wall, `1..=0x7fff` internal neighbour index + 1, `0x8000 | side` a
    /// tile-border edge (side 0 -x, 1 +z, 2 +x, 3 -z).
    pub neis: [u16; MAX_VERTS_PER_POLY],
    /// Number of vertices.
    pub nverts: u8,
    /// Area type.
    pub area: u8,
    /// First detail vertex in the tile's `detail_verts`.
    pub detail_vert_base: u32,
    /// Number of detail vertices.
    pub detail_vert_count: u16,
    /// First detail triangle in the tile's `detail_tris`.
    pub detail_tri_base: u32,
    /// Number of detail triangles.
    pub detail_tri_count: u16,
}

/// The baked polygons of one tile.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavTile {
    /// Tile column.
    pub tx: u32,
    /// Tile row.
    pub tz: u32,
    /// World-space vertices.
    pub verts: Vec<Vec3>,
    /// Polygons.
    pub polys: Vec<NavPoly>,
    /// Extra vertices of the detail meshes (world space).
    pub detail_verts: Vec<Vec3>,
    /// Detail triangles: indices below the polygon's `nverts` are polygon vertices, others
    /// are `detail_vert_base + (i - nverts)`.
    pub detail_tris: Vec<[u8; 3]>,
}

impl NavTile {
    /// The world positions of polygon `p`'s vertices.
    pub fn poly_verts(&self, p: &NavPoly) -> PolyVerts {
        let mut v = PolyVerts {
            v: [Vec3::ZERO; MAX_VERTS_PER_POLY],
            n: p.nverts as usize,
        };
        for i in 0..v.n {
            v.v[i] = self.verts[p.verts[i] as usize];
        }
        v
    }

    fn detail_vertex(&self, p: &NavPoly, i: u8) -> Vec3 {
        if i < p.nverts {
            self.verts[p.verts[i as usize] as usize]
        } else {
            self.detail_verts[(p.detail_vert_base + u32::from(i - p.nverts)) as usize]
        }
    }

    /// The detail triangles of polygon `p` in world space.
    pub fn detail_triangles(&self, p: &NavPoly) -> impl Iterator<Item = [Vec3; 3]> + '_ {
        let p = *p;
        (0..p.detail_tri_count).map(move |k| {
            let t = self.detail_tris[(p.detail_tri_base + u32::from(k)) as usize];
            [
                self.detail_vertex(&p, t[0]),
                self.detail_vertex(&p, t[1]),
                self.detail_vertex(&p, t[2]),
            ]
        })
    }
}

/// The vertices of one polygon (fixed capacity, no allocation).
#[derive(Clone, Copy, Debug)]
pub struct PolyVerts {
    v: [Vec3; MAX_VERTS_PER_POLY],
    n: usize,
}

impl PolyVerts {
    /// The vertices.
    pub fn as_slice(&self) -> &[Vec3] {
        &self.v[..self.n]
    }
}

/// Segments of the polyline that approximates a jump arc (for its length and drawing).
pub const ARC_SEGMENTS: usize = 16;

/// Highest jump arc accepted (m above the higher end of the link).
pub const MAX_JUMP_HEIGHT: f32 = 1000.0;

/// How agents traverse an off-mesh link.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LinkKind {
    /// Along the straight line from entry to exit at the agent's speed (ladders, ramps).
    #[default]
    Straight,
    /// Along a parabolic arc whose apex is `height` meters above the higher end (gaps,
    /// ledges, drops). Progress is uniform in the horizontal direction, like a thrown
    /// body, so the arc reads as a real jump.
    Jump {
        /// Apex height above the higher end of the link (m, ≥ 0).
        height: f32,
    },
    /// Instantly from entry to exit (teleporters, doors to another place).
    Teleport,
}

impl LinkKind {
    /// Short lowercase name (`"straight"`, `"jump"`, `"teleport"`), e.g. for scripts.
    pub fn name(self) -> &'static str {
        match self {
            LinkKind::Straight => "straight",
            LinkKind::Jump { .. } => "jump",
            LinkKind::Teleport => "teleport",
        }
    }

    /// Are the values usable (a finite, non-negative jump height up to
    /// [`MAX_JUMP_HEIGHT`])?
    pub fn is_valid(self) -> bool {
        match self {
            LinkKind::Jump { height } => {
                height.is_finite() && (0.0..=MAX_JUMP_HEIGHT).contains(&height)
            }
            _ => true,
        }
    }

    /// The point at progress `t` (clamped to `[0, 1]`) of the traversal from `from` to
    /// `to`: on the arc for jumps, on the line otherwise (teleports jump at the end, but
    /// the line is what a debug view draws).
    pub fn point(self, from: Vec3, to: Vec3, t: f32) -> Vec3 {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut p = from.lerp(to, t);
        if let LinkKind::Jump { height } = self {
            p.y = jump_arc_height(from.y, to.y, height, t);
        }
        p
    }

    /// Length of the traversal from `from` to `to`: the arc length for jumps (a
    /// [`ARC_SEGMENTS`]-segment polyline), the distance otherwise.
    pub fn length(self, from: Vec3, to: Vec3) -> f32 {
        match self {
            LinkKind::Jump { height } if height > 0.0 => {
                let mut len = 0.0;
                let mut prev = from;
                for k in 1..=ARC_SEGMENTS {
                    let p = self.point(from, to, k as f32 / ARC_SEGMENTS as f32);
                    len += p.distance(prev);
                    prev = p;
                }
                len
            }
            _ => from.distance(to),
        }
    }
}

/// Height at progress `t` of the parabola from height `a` (t = 0) to `b` (t = 1) whose
/// apex is `height` above `max(a, b)`.
///
/// With `y(t) = a + q t + c t²`, `y(1) = b` and a maximum of `apex` at `t* = -q / 2c`
/// give `q = 2 (p + sqrt(p (p - d)))` and `c = d - q`, where `d = b - a` and
/// `p = apex - a ≥ max(0, d)`; `t*` always lies in `[0, 1]`.
fn jump_arc_height(a: f32, b: f32, height: f32, t: f32) -> f32 {
    let d = b - a;
    let p = a.max(b) + height.max(0.0) - a;
    if p <= 1e-6 {
        return a + d * t;
    }
    let q = 2.0 * (p + (p * (p - d)).max(0.0).sqrt());
    let c = d - q;
    a + q * t + c * t * t
}

/// An off-mesh connection: a jump, drop, ladder or teleporter between two points of the
/// mesh that walking cannot connect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OffMeshLink {
    /// Start point (snapped to the mesh within `radius`).
    pub start: Vec3,
    /// End point (snapped to the mesh within `radius`).
    pub end: Vec3,
    /// Snap distance of both ends.
    pub radius: f32,
    /// Can be used from end to start too.
    pub bidirectional: bool,
    /// Multiplier of the link's length when computing path costs (≥ 0).
    pub cost: f32,
    /// Area type (filters can exclude it, its cost applies too).
    pub area: u8,
    /// How agents traverse it.
    pub kind: LinkKind,
    /// Caller data (e.g. the entity that defines the link).
    pub user_id: u64,
}

/// A link resolved against the current tiles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinkConnection {
    /// Polygon under the start point.
    pub start_poly: Option<NodeRef>,
    /// Polygon under the end point.
    pub end_poly: Option<NodeRef>,
    /// Start point on the mesh.
    pub start: Vec3,
    /// End point on the mesh.
    pub end: Vec3,
    /// Traversal length between the two points on the mesh ([`LinkKind::length`]): what
    /// path costs and agents use.
    pub length: f32,
}

/// A connection from a polygon to a neighbouring node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Link {
    /// The neighbour.
    pub to: NodeRef,
    /// Edge of the polygon (`0xff` for off-mesh links).
    pub edge: u8,
    /// Portal start, in the polygon's winding order.
    pub a: Vec3,
    /// Portal end.
    pub b: Vec3,
}

/// Placement of the tile grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavMeshParams {
    /// World position of the grid's minimum corner (y is the base of every tile).
    pub origin: Vec3,
    /// Tile side in meters.
    pub tile_world_size: f32,
    /// Tile columns.
    pub tiles_x: u32,
    /// Tile rows.
    pub tiles_z: u32,
}

#[derive(Clone, Debug, Default)]
struct TileSlot {
    tile: Option<NavTile>,
    salt: u32,
    bounds: Option<Aabb>,
    poly_bounds: Vec<Aabb>,
    links: Vec<Vec<Link>>,
}

/// The navigation mesh (see the module docs).
#[derive(Clone, Debug)]
pub struct NavMesh {
    params: NavMeshParams,
    config: BakeConfig,
    fingerprint: u64,
    pub(crate) area_costs: [f32; MAX_AREAS],
    slots: Vec<TileSlot>,
    offmesh: Vec<OffMeshLink>,
    offmesh_conn: Vec<LinkConnection>,
    link_salt: u32,
    version: u64,
    agent_type: u32,
}

impl NavMesh {
    /// An empty mesh with the given grid. `config` and `fingerprint` record how it was
    /// baked (for rebakes and staleness checks).
    pub fn new(params: NavMeshParams, config: BakeConfig, fingerprint: u64) -> Self {
        let n = (params.tiles_x as usize) * (params.tiles_z as usize);
        Self {
            params,
            config,
            fingerprint,
            area_costs: [1.0; MAX_AREAS],
            slots: vec![
                TileSlot {
                    salt: 1,
                    ..TileSlot::default()
                };
                n.min(MAX_TILES as usize)
            ],
            offmesh: Vec::new(),
            offmesh_conn: Vec::new(),
            link_salt: 1,
            version: 1,
            agent_type: 0,
        }
    }

    /// The caller-defined agent type this mesh was baked for (0 by default). Games bake
    /// one mesh per agent size (radius, height, step, slope); the type tells them apart
    /// and is stored in `.navmesh` files.
    pub fn agent_type(&self) -> u32 {
        self.agent_type
    }

    /// Sets the agent type (see [`NavMesh::agent_type`]).
    pub fn set_agent_type(&mut self, agent_type: u32) {
        self.agent_type = agent_type;
    }

    /// Grid placement.
    pub fn params(&self) -> &NavMeshParams {
        &self.params
    }

    /// The settings the mesh was baked with.
    pub fn config(&self) -> &BakeConfig {
        &self.config
    }

    /// Fingerprint of the bake input ([`InputGeometry::fingerprint`](crate::InputGeometry::fingerprint)).
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Increases on every change (tiles, links); agents re-plan when it changes.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Default cost multiplier per area.
    pub fn area_costs(&self) -> &[f32; MAX_AREAS] {
        &self.area_costs
    }

    /// Sets the default cost of an area (non-finite or negative costs are ignored).
    pub fn set_area_cost(&mut self, area: u8, cost: f32) {
        if (area as usize) < MAX_AREAS && cost.is_finite() && cost >= 0.0 {
            self.area_costs[area as usize] = cost;
            self.version += 1;
        }
    }

    /// Replaces all area costs.
    pub fn set_area_costs(&mut self, costs: [f32; MAX_AREAS]) {
        for (a, c) in costs.iter().enumerate() {
            self.set_area_cost(a as u8, *c);
        }
    }

    fn slot_index(&self, tx: u32, tz: u32) -> Option<usize> {
        (tx < self.params.tiles_x && tz < self.params.tiles_z)
            .then(|| (tz * self.params.tiles_x + tx) as usize)
            .filter(|&i| i < self.slots.len())
    }

    /// The tile at a grid cell.
    pub fn tile_at(&self, tx: u32, tz: u32) -> Option<&NavTile> {
        self.slots.get(self.slot_index(tx, tz)?)?.tile.as_ref()
    }

    /// All tiles, in grid order.
    pub fn tiles(&self) -> impl Iterator<Item = &NavTile> {
        self.slots.iter().filter_map(|s| s.tile.as_ref())
    }

    /// Number of non-empty tiles.
    pub fn tile_count(&self) -> usize {
        self.tiles().count()
    }

    /// Number of polygons.
    pub fn poly_count(&self) -> usize {
        self.tiles().map(|t| t.polys.len()).sum()
    }

    /// Bounds of all tiles.
    pub fn bounds(&self) -> Option<Aabb> {
        self.slots
            .iter()
            .filter_map(|s| s.bounds)
            .reduce(Aabb::union)
    }

    /// Replaces (or with an empty tile, clears) the tile at `tile.tx, tile.tz` and
    /// reconnects it. Returns `false` if the coordinates are outside the grid or the tile
    /// is inconsistent (out-of-range indices).
    pub fn set_tile(&mut self, tile: NavTile) -> bool {
        let Some(si) = self.slot_index(tile.tx, tile.tz) else {
            return false;
        };
        if !tile_is_consistent(&tile) {
            return false;
        }
        self.install(si, tile);
        let mut affected = vec![si];
        affected.extend(self.neighbor_slots(si));
        self.refresh_links(&affected, false);
        true
    }

    /// Replaces many tiles at once (cheaper than [`NavMesh::set_tile`] in a loop: links
    /// are rebuilt once); tiles without polygons clear their cell. Inconsistent or
    /// out-of-grid tiles are skipped and counted.
    pub fn set_tiles(&mut self, tiles: Vec<NavTile>) -> usize {
        let mut rejected = 0;
        let mut affected = Vec::new();
        for tile in tiles {
            match self.slot_index(tile.tx, tile.tz) {
                Some(si) if tile_is_consistent(&tile) => {
                    self.install(si, tile);
                    affected.push(si);
                    affected.extend(self.neighbor_slots(si));
                }
                _ => rejected += 1,
            }
        }
        affected.sort_unstable();
        affected.dedup();
        self.refresh_links(&affected, false);
        rejected
    }

    /// Removes the tile at a grid cell.
    pub fn remove_tile(&mut self, tx: u32, tz: u32) {
        if let Some(si) = self.slot_index(tx, tz) {
            self.install(
                si,
                NavTile {
                    tx,
                    tz,
                    ..NavTile::default()
                },
            );
            let mut affected = vec![si];
            affected.extend(self.neighbor_slots(si));
            self.refresh_links(&affected, false);
        }
    }

    fn install(&mut self, si: usize, tile: NavTile) {
        let slot = &mut self.slots[si];
        slot.salt = (slot.salt + 1) & SALT_MASK;
        if slot.salt == 0 {
            slot.salt = 1;
        }
        if tile.polys.is_empty() {
            slot.tile = None;
            slot.bounds = None;
            slot.poly_bounds.clear();
            slot.links.clear();
        } else {
            slot.poly_bounds = tile
                .polys
                .iter()
                .map(|p| {
                    let mut b = Aabb::EMPTY;
                    for &v in tile.poly_verts(p).as_slice() {
                        b.grow(v);
                    }
                    for k in 0..p.detail_vert_count {
                        b.grow(tile.detail_verts[(p.detail_vert_base + u32::from(k)) as usize]);
                    }
                    b
                })
                .collect();
            slot.bounds = slot.poly_bounds.iter().copied().reduce(Aabb::union);
            slot.links = vec![Vec::new(); tile.polys.len()];
            slot.tile = Some(tile);
        }
        self.version += 1;
    }

    fn neighbor_slots(&self, si: usize) -> Vec<usize> {
        let tx = (si as u32) % self.params.tiles_x;
        let tz = (si as u32) / self.params.tiles_x;
        let mut out = Vec::with_capacity(4);
        for (dx, dz) in [(-1i32, 0i32), (0, 1), (1, 0), (0, -1)] {
            let nx = tx as i32 + dx;
            let nz = tz as i32 + dz;
            if nx >= 0
                && nz >= 0
                && let Some(i) = self.slot_index(nx as u32, nz as u32)
            {
                out.push(i);
            }
        }
        out
    }

    /// Re-resolves the off-mesh links and rebuilds the connections of `affected` tiles
    /// plus every tile whose link endpoints moved.
    fn refresh_links(&mut self, affected: &[usize], force_new_salt: bool) {
        let old = std::mem::take(&mut self.offmesh_conn);
        let new: Vec<LinkConnection> = self.offmesh.iter().map(|l| self.resolve_link(l)).collect();
        let mut set: Vec<usize> = affected.to_vec();
        if force_new_salt || old != new {
            self.link_salt = (self.link_salt + 1) & LINK_SALT_MASK;
            if self.link_salt == 0 {
                self.link_salt = 1;
            }
            for c in old.iter().chain(new.iter()) {
                for r in [c.start_poly, c.end_poly].into_iter().flatten() {
                    set.push(r.tile());
                }
            }
        }
        self.offmesh_conn = new;
        set.sort_unstable();
        set.dedup();
        for si in set {
            self.connect_slot(si);
        }
    }

    /// Replaces the off-mesh links (at most [`MAX_OFF_MESH_LINKS`]; links with non-finite
    /// values are dropped).
    pub fn set_off_mesh_links(&mut self, links: Vec<OffMeshLink>) {
        let links: Vec<OffMeshLink> = links
            .into_iter()
            .filter(|l| {
                l.start.is_finite()
                    && l.end.is_finite()
                    && l.radius.is_finite()
                    && l.radius >= 0.0
                    && l.cost.is_finite()
                    && l.cost >= 0.0
                    && (l.area as usize) < MAX_AREAS
                    && l.kind.is_valid()
            })
            .take(MAX_OFF_MESH_LINKS)
            .collect();
        if links == self.offmesh {
            return;
        }
        self.offmesh = links;
        self.version += 1;
        // A new link salt invalidates every old link reference, and the tiles holding the
        // old and new link endpoints are reconnected.
        self.refresh_links(&[], true);
    }

    /// The off-mesh links.
    pub fn off_mesh_links(&self) -> &[OffMeshLink] {
        &self.offmesh
    }

    /// How each off-mesh link is attached to the mesh.
    pub fn link_connections(&self) -> &[LinkConnection] {
        &self.offmesh_conn
    }

    fn resolve_link(&self, l: &OffMeshLink) -> LinkConnection {
        let ext = Vec3::new(
            l.radius,
            l.radius.max(self.config.step_height) + 0.5,
            l.radius,
        );
        let all = QueryFilter::default();
        let s = self.find_nearest_poly(l.start, ext, &all);
        let e = self.find_nearest_poly(l.end, ext, &all);
        let start = s.map_or(l.start, |(_, p)| p);
        let end = e.map_or(l.end, |(_, p)| p);
        LinkConnection {
            start_poly: s.map(|(r, _)| r),
            end_poly: e.map(|(r, _)| r),
            start,
            end,
            length: l.kind.length(start, end),
        }
    }

    fn connect_slot(&mut self, si: usize) {
        let Some(tile) = self.slots[si].tile.as_ref() else {
            return;
        };
        let salt = self.slots[si].salt;
        let mut links: Vec<Vec<Link>> = vec![Vec::new(); tile.polys.len()];
        let climb = self.config.step_height.max(0.01) + self.config.cell_height * 2.0;
        for (pi, p) in tile.polys.iter().enumerate() {
            let n = p.nverts as usize;
            for e in 0..n {
                let nei = p.neis[e];
                if nei == 0 {
                    continue;
                }
                let a = tile.verts[p.verts[e] as usize];
                let b = tile.verts[p.verts[(e + 1) % n] as usize];
                if nei & PORTAL_FLAG == 0 {
                    let to = u32::from(nei - 1);
                    if (to as usize) < tile.polys.len() {
                        links[pi].push(Link {
                            to: NodeRef::poly(salt, si as u32, to),
                            edge: e as u8,
                            a,
                            b,
                        });
                    }
                    continue;
                }
                let side = (nei & 3) as usize;
                let (dx, dz) = [(-1i32, 0i32), (0, 1), (1, 0), (0, -1)][side];
                let nx = tile.tx as i32 + dx;
                let nz = tile.tz as i32 + dz;
                if nx < 0 || nz < 0 {
                    continue;
                }
                let Some(ni) = self.slot_index(nx as u32, nz as u32) else {
                    continue;
                };
                let Some(other) = self.slots[ni].tile.as_ref() else {
                    continue;
                };
                let osalt = self.slots[ni].salt;
                let opposite = PORTAL_FLAG | ((side as u16 + 2) & 3);
                // Along-edge axis: z for x-sides, x for z-sides.
                let axis = |v: Vec3| if side == 0 || side == 2 { v.z } else { v.x };
                let (amin, amax) = (axis(a).min(axis(b)), axis(a).max(axis(b)));
                for (qi, q) in other.polys.iter().enumerate() {
                    let qn = q.nverts as usize;
                    for qe in 0..qn {
                        if q.neis[qe] != opposite {
                            continue;
                        }
                        let c = other.verts[q.verts[qe] as usize];
                        let d = other.verts[q.verts[(qe + 1) % qn] as usize];
                        let (cmin, cmax) = (axis(c).min(axis(d)), axis(c).max(axis(d)));
                        let lo = amin.max(cmin);
                        let hi = amax.min(cmax);
                        if hi - lo < self.config.cell_size * 0.01 {
                            continue;
                        }
                        let on = |p0: Vec3, p1: Vec3, t: f32| {
                            let (s0, s1) = (axis(p0), axis(p1));
                            let f = if (s1 - s0).abs() > 1e-9 {
                                (t - s0) / (s1 - s0)
                            } else {
                                0.0
                            };
                            p0.lerp(p1, f.clamp(0.0, 1.0))
                        };
                        let (pa, pb) = (on(a, b, lo), on(a, b, hi));
                        let (qa, qb) = (on(c, d, lo), on(c, d, hi));
                        if (pa.y - qa.y).abs() > climb || (pb.y - qb.y).abs() > climb {
                            continue;
                        }
                        let (pa, pb) = if axis(a) <= axis(b) {
                            (pa, pb)
                        } else {
                            (pb, pa)
                        };
                        links[pi].push(Link {
                            to: NodeRef::poly(osalt, ni as u32, qi as u32),
                            edge: e as u8,
                            a: pa,
                            b: pb,
                        });
                    }
                }
            }
        }
        for (li, c) in self.offmesh_conn.iter().enumerate() {
            let l = self.offmesh[li];
            let (Some(s), Some(e)) = (c.start_poly, c.end_poly) else {
                continue;
            };
            if s.tile() == si && s.salt() == salt {
                links[s.index()].push(Link {
                    to: NodeRef::link(self.link_salt, li as u32, false),
                    edge: 0xff,
                    a: c.start,
                    b: c.start,
                });
            }
            if l.bidirectional && e.tile() == si && e.salt() == salt {
                links[e.index()].push(Link {
                    to: NodeRef::link(self.link_salt, li as u32, true),
                    edge: 0xff,
                    a: c.end,
                    b: c.end,
                });
            }
        }
        self.slots[si].links = links;
    }

    /// Does `r` refer to a live polygon or link?
    pub fn is_valid(&self, r: NodeRef) -> bool {
        if r == NodeRef::NONE {
            return false;
        }
        if r.is_link() {
            return r.salt() == self.link_salt
                && self
                    .offmesh_conn
                    .get(r.index())
                    .is_some_and(|c| c.start_poly.is_some() && c.end_poly.is_some())
                && (!r.reverse() || self.offmesh[r.index()].bidirectional);
        }
        self.slots.get(r.tile()).is_some_and(|s| {
            s.salt == r.salt() && s.tile.as_ref().is_some_and(|t| r.index() < t.polys.len())
        })
    }

    /// The tile and polygon of a polygon reference.
    pub fn poly(&self, r: NodeRef) -> Option<(&NavTile, &NavPoly)> {
        if r.is_link() || !self.is_valid(r) {
            return None;
        }
        let tile = self.slots[r.tile()].tile.as_ref()?;
        Some((tile, tile.polys.get(r.index())?))
    }

    /// Bounds of a polygon.
    pub fn poly_bounds(&self, r: NodeRef) -> Option<Aabb> {
        if !self.is_valid(r) || r.is_link() {
            return None;
        }
        self.slots[r.tile()].poly_bounds.get(r.index()).copied()
    }

    /// Connections leaving a polygon (empty for links and invalid references).
    pub fn links(&self, r: NodeRef) -> &[Link] {
        if r.is_link() || !self.is_valid(r) {
            return &[];
        }
        self.slots[r.tile()]
            .links
            .get(r.index())
            .map_or(&[], Vec::as_slice)
    }

    /// For a link node: the link, its entry point, its exit point and the polygon it
    /// leads to.
    pub fn link_node(&self, r: NodeRef) -> Option<(&OffMeshLink, Vec3, Vec3, NodeRef)> {
        if !r.is_link() || !self.is_valid(r) {
            return None;
        }
        let l = self.offmesh.get(r.index())?;
        let c = self.offmesh_conn.get(r.index())?;
        if r.reverse() {
            Some((l, c.end, c.start, c.start_poly?))
        } else {
            Some((l, c.start, c.end, c.end_poly?))
        }
    }

    /// Traversal length of a link node ([`LinkConnection::length`]; the same in both
    /// directions). `None` for polygons and invalid references.
    pub fn link_length(&self, r: NodeRef) -> Option<f32> {
        if !r.is_link() || !self.is_valid(r) {
            return None;
        }
        self.offmesh_conn.get(r.index()).map(|c| c.length)
    }

    /// Area of a node.
    pub fn area_of(&self, r: NodeRef) -> Option<u8> {
        if r.is_link() {
            self.link_node(r).map(|(l, ..)| l.area)
        } else {
            self.poly(r).map(|(_, p)| p.area)
        }
    }

    /// Every valid polygon reference, in grid then polygon order.
    pub fn poly_refs(&self) -> impl Iterator<Item = NodeRef> + '_ {
        self.slots.iter().enumerate().flat_map(|(si, s)| {
            let n = s.tile.as_ref().map_or(0, |t| t.polys.len());
            (0..n).map(move |pi| NodeRef::poly(s.salt, si as u32, pi as u32))
        })
    }

    /// Grid cells whose tiles overlap `b` (by tile bounds).
    pub(crate) fn slots_overlapping(&self, b: Aabb) -> impl Iterator<Item = usize> + '_ {
        let p = self.params;
        let ts = p.tile_world_size.max(1e-6);
        let to_cell = |v: f32, o: f32, n: u32| {
            (((v - o) / ts).floor() as i64).clamp(0, i64::from(n) - 1) as u32
        };
        let (x0, x1) = (
            to_cell(b.min.x, p.origin.x, p.tiles_x),
            to_cell(b.max.x, p.origin.x, p.tiles_x),
        );
        let (z0, z1) = (
            to_cell(b.min.z, p.origin.z, p.tiles_z),
            to_cell(b.max.z, p.origin.z, p.tiles_z),
        );
        (z0..=z1)
            .flat_map(move |z| (x0..=x1).map(move |x| (z * p.tiles_x + x) as usize))
            .filter(move |&si| {
                self.slots
                    .get(si)
                    .and_then(|s| s.bounds)
                    .is_some_and(|tb| tb.overlaps(&b))
            })
    }

    /// Polygons whose bounds overlap `b`.
    pub fn polys_overlapping<'a>(
        &'a self,
        b: &Aabb,
        filter: &'a QueryFilter,
    ) -> impl Iterator<Item = NodeRef> + 'a {
        let b = *b;
        self.slots_overlapping(b).flat_map(move |si| {
            let s = &self.slots[si];
            let salt = s.salt;
            let tile = s.tile.as_ref();
            s.poly_bounds
                .iter()
                .enumerate()
                .filter_map(move |(pi, pb)| {
                    let p = tile?.polys.get(pi)?;
                    (pb.overlaps(&b) && filter.passes(p.area))
                        .then(|| NodeRef::poly(salt, si as u32, pi as u32))
                })
        })
    }

    /// Height of the detail surface of polygon `r` at `p` (x, z), if `p` is over it.
    pub fn poly_height(&self, r: NodeRef, p: Vec3) -> Option<f32> {
        self.poly_surface(r, p).map(|(h, _)| h)
    }

    /// Upward unit normal of the surface of polygon `r` around `p` (x, z), if `p` is over
    /// it: the slope an agent standing there is on (e.g. to tilt it with the ground).
    ///
    /// The detail triangles are voxelised (their heights snap to cells), so one triangle's
    /// normal is noisy; this averages the normals of the polygon's detail triangles,
    /// weighted by their area and by `1 / (1 + (d / radius)²)` of their distance `d` from
    /// `p`, so the result follows the ground over about `radius` (an agent's footprint).
    pub fn poly_normal(&self, r: NodeRef, p: Vec3, radius: f32) -> Option<Vec3> {
        let (_, under) = self.poly_surface(r, p)?;
        let (tile, poly) = self.poly(r)?;
        let radius = if radius.is_finite() {
            radius.max(0.01)
        } else {
            1.0
        };
        let mut sum = Vec3::ZERO;
        for [a, b, c] in tile.detail_triangles(poly) {
            // Twice the area times the unit normal.
            let n = (b - a).cross(c - a);
            let n = if n.y < 0.0 { -n } else { n };
            let centre = (a + b + c) / 3.0;
            let d2 = (centre.x - p.x).powi(2) + (centre.z - p.z).powi(2);
            sum += n / (1.0 + d2 / (radius * radius));
        }
        Some(sum.try_normalize().unwrap_or(under))
    }

    /// Height and upward normal of the detail triangle of polygon `r` under `p`.
    fn poly_surface(&self, r: NodeRef, p: Vec3) -> Option<(f32, Vec3)> {
        let (tile, poly) = self.poly(r)?;
        let q = Vec3::new(p.x, 0.0, p.z);
        let normal = |a: Vec3, b: Vec3, c: Vec3| {
            let n = (b - a).cross(c - a);
            let n = if n.y < 0.0 { -n } else { n };
            n.try_normalize().unwrap_or(Vec3::Y)
        };
        let mut nearest: Option<(f32, f32, [Vec3; 3])> = None;
        for [a, b, c] in tile.detail_triangles(poly) {
            let area = area2(a, b, c);
            if area <= 1e-12 {
                continue;
            }
            let w0 = area2(b, c, q) / area;
            let w1 = area2(c, a, q) / area;
            let w2 = area2(a, b, q) / area;
            let h = a.y * w0 + b.y * w1 + c.y * w2;
            const EPS: f32 = -1e-3;
            if w0 >= EPS && w1 >= EPS && w2 >= EPS {
                return Some((h, normal(a, b, c)));
            }
            let outside = -(w0.min(0.0) + w1.min(0.0) + w2.min(0.0));
            if nearest.is_none_or(|(d, _, _)| outside < d) {
                nearest = Some((outside, h, [a, b, c]));
            }
        }
        // On the polygon boundary, rounding can miss every triangle: use the closest one.
        if point_in_poly(tile.poly_verts(poly).as_slice(), p, 1e-3) {
            return nearest.map(|(_, h, [a, b, c])| (h, normal(a, b, c)));
        }
        None
    }

    /// The point of polygon `r` closest to `p`, and whether `p` is over the polygon.
    pub fn closest_point_on_poly(&self, r: NodeRef, p: Vec3) -> Option<(Vec3, bool)> {
        let (tile, poly) = self.poly(r)?;
        let verts = tile.poly_verts(poly);
        let v = verts.as_slice();
        if point_in_poly(v, p, 0.0) {
            let h = self.poly_height(r, p).unwrap_or(p.y);
            return Some((Vec3::new(p.x, h, p.z), true));
        }
        let mut best = (f32::INFINITY, v[0]);
        for i in 0..v.len() {
            let a = v[i];
            let b = v[(i + 1) % v.len()];
            let (d, t) = dist_pt_seg_2d(p, a, b);
            if d < best.0 {
                best = (d, a.lerp(b, t));
            }
        }
        let mut q = best.1;
        if let Some(h) = self.poly_height(r, q) {
            q.y = h;
        }
        Some((q, false))
    }

    /// The polygon nearest to `center` whose closest point lies within the box
    /// `center ± half_extents`, and that point.
    pub fn find_nearest_poly(
        &self,
        center: Vec3,
        half_extents: Vec3,
        filter: &QueryFilter,
    ) -> Option<(NodeRef, Vec3)> {
        if !center.is_finite() || !half_extents.is_finite() {
            return None;
        }
        let b = Aabb {
            min: center - half_extents,
            max: center + half_extents,
        };
        let climb = self.config.step_height;
        let mut best: Option<(f32, NodeRef, Vec3)> = None;
        for r in self.polys_overlapping(&b, filter) {
            let Some((q, over)) = self.closest_point_on_poly(r, center) else {
                continue;
            };
            // Only points inside the search box count.
            if ((q - center).abs() - half_extents).max_element() > 1e-4 {
                continue;
            }
            let d = if over {
                let dy = (q.y - center.y).abs() - climb;
                dy.max(0.0).powi(2)
            } else {
                (q - center).length_squared()
            };
            if best.is_none_or(|(bd, _, _)| d < bd) {
                best = Some((d, r, q));
            }
        }
        best.map(|(_, r, q)| (r, q))
    }
}

/// Is `p` inside the convex, counter-clockwise polygon `v` (in xz), allowing `eps` slack?
pub(crate) fn point_in_poly(v: &[Vec3], p: Vec3, eps: f32) -> bool {
    let n = v.len();
    if n < 3 {
        return false;
    }
    (0..n).all(|i| {
        let a = v[i];
        let b = v[(i + 1) % n];
        let len = Vec2::new(b.x - a.x, b.z - a.z).length();
        len <= 1e-9 || area2(a, b, p) / len >= -eps
    })
}

/// Squared xz distance from `p` to segment `a b` and the segment parameter.
pub(crate) fn dist_pt_seg_2d(p: Vec3, a: Vec3, b: Vec3) -> (f32, f32) {
    let ab = Vec2::new(b.x - a.x, b.z - a.z);
    let ap = Vec2::new(p.x - a.x, p.z - a.z);
    let d = ab.length_squared();
    let t = if d > 0.0 {
        (ab.dot(ap) / d).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let q = Vec2::new(a.x, a.z) + ab * t;
    ((Vec2::new(p.x, p.z) - q).length_squared(), t)
}

pub(crate) fn tile_is_consistent(t: &NavTile) -> bool {
    let nv = t.verts.len();
    let np = t.polys.len();
    if np as u32 >= MAX_POLYS_PER_TILE
        || !t.verts.iter().all(|v| v.is_finite())
        || !t.detail_verts.iter().all(|v| v.is_finite())
    {
        return false;
    }
    t.polys.iter().all(|p| {
        let n = p.nverts as usize;
        (3..=MAX_VERTS_PER_POLY).contains(&n)
            && (p.area as usize) < MAX_AREAS
            && p.verts[..n].iter().all(|&v| (v as usize) < nv)
            && p.neis[..n]
                .iter()
                .all(|&e| e == 0 || e & PORTAL_FLAG != 0 || ((e - 1) as usize) < np)
            && (p.detail_vert_base as usize + p.detail_vert_count as usize) <= t.detail_verts.len()
            && (p.detail_tri_base as usize + p.detail_tri_count as usize) <= t.detail_tris.len()
            && (0..p.detail_tri_count).all(|k| {
                t.detail_tris[(p.detail_tri_base + u32::from(k)) as usize]
                    .iter()
                    .all(|&i| (i as usize) < n + p.detail_vert_count as usize)
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_refs_round_trip() {
        let r = NodeRef::poly(77, 12345, 999);
        assert!(!r.is_link());
        assert_eq!((r.salt(), r.tile(), r.index()), (77, 12345, 999));
        let l = NodeRef::link(5, 42, true);
        assert!(l.is_link());
        assert_eq!((l.salt(), l.index(), l.reverse()), (5, 42, true));
        assert_ne!(r, NodeRef::NONE);
    }

    #[test]
    fn filter_costs_and_mask() {
        let mut f = QueryFilter::default();
        f.costs[2] = 0.5;
        f.costs[3] = 4.0;
        assert_eq!(f.min_cost(), 0.5);
        f.include &= !(1 << 2);
        assert!(!f.passes(2));
        assert!(f.passes(3));
        assert_eq!(f.min_cost(), 1.0);
        assert!(!f.passes(40));
    }

    #[test]
    fn jump_arcs_meet_both_ends_and_peak_at_the_height() {
        for (a, b, h) in [
            (Vec3::ZERO, Vec3::new(4.0, 0.0, 0.0), 1.0),
            (Vec3::ZERO, Vec3::new(3.0, 2.0, 0.0), 0.5),
            (Vec3::new(0.0, 3.0, 0.0), Vec3::new(0.0, 0.0, 2.0), 0.25),
            (Vec3::ZERO, Vec3::new(2.0, 0.0, 0.0), 0.0),
        ] {
            let k = LinkKind::Jump { height: h };
            assert!(k.point(a, b, 0.0).distance(a) < 1e-5);
            assert!(k.point(a, b, 1.0).distance(b) < 1e-4);
            let top = (0..=1000)
                .map(|i| k.point(a, b, i as f32 / 1000.0).y)
                .fold(f32::MIN, f32::max);
            assert!(
                (top - (a.y.max(b.y) + h)).abs() < 1e-3,
                "{a} {b} {h}: {top}"
            );
            // Horizontal progress is uniform.
            let mid = k.point(a, b, 0.5);
            assert!((mid.x - (a.x + b.x) * 0.5).abs() < 1e-5);
            // The arc is longer than the chord (or equal when flat).
            let len = k.length(a, b);
            assert!(len + 1e-4 >= a.distance(b), "{len}");
            if h > 0.0 {
                assert!(len > a.distance(b) + 0.01);
            }
        }
        assert_eq!(LinkKind::Straight.length(Vec3::ZERO, Vec3::X * 3.0), 3.0);
        assert_eq!(
            LinkKind::Straight.point(Vec3::ZERO, Vec3::X * 2.0, 0.5),
            Vec3::X
        );
        assert!(!LinkKind::Jump { height: f32::NAN }.is_valid());
        assert!(!LinkKind::Jump { height: -1.0 }.is_valid());
        assert_eq!(LinkKind::Teleport.name(), "teleport");
    }

    #[test]
    fn inconsistent_tiles_are_rejected() {
        let params = NavMeshParams {
            origin: Vec3::ZERO,
            tile_world_size: 10.0,
            tiles_x: 1,
            tiles_z: 1,
        };
        let mut mesh = NavMesh::new(params, BakeConfig::default(), 0);
        let bad = NavTile {
            tx: 0,
            tz: 0,
            verts: vec![Vec3::ZERO],
            polys: vec![NavPoly {
                verts: [0, 1, 2, 0, 0, 0],
                neis: [0; 6],
                nverts: 3,
                area: 1,
                detail_vert_base: 0,
                detail_vert_count: 0,
                detail_tri_base: 0,
                detail_tri_count: 0,
            }],
            ..NavTile::default()
        };
        assert!(!mesh.set_tile(bad));
        assert!(!mesh.set_tile(NavTile {
            tx: 3,
            ..NavTile::default()
        }));
    }
}

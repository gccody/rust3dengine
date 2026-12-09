//! Navigation in a running game: loading or baking the scene's navmesh, moving
//! [`NavAgent`]s every fixed step, carving [`NavObstacle`]s and attaching [`NavLink`]s.
//!
//! `ember-navigation` knows nothing about entities, so this module is the glue:
//!
//! * **Geometry.** [`collect_geometry`] flattens the scene's static geometry into a
//!   triangle soup following the rule documented on [`NavGeometrySource`]: static
//!   (no rigid body, or a `Fixed` one), non-sensor colliders on the surface's layers by
//!   default, mesh renderers on request. Primitive colliders and convex shapes are baked
//!   as solids (nothing walkable inside them); triangle meshes and heightfields as
//!   surfaces. [`NavArea`]s set the area of an entity's triangles or paint a box volume.
//! * **Loading.** At play start the lowest-id [`NavMeshSurface`] is used: its baked asset
//!   is loaded, or — if there is none (or it cannot be read) and `bake_at_runtime` is set —
//!   the scene is baked on the spot. Either way the engine console says what happened, and
//!   when no navmesh is available navigation queries return nothing instead of failing.
//! * **Agents.** Each fixed step (before the physics step, after `on_fixed_update`) agents
//!   are synchronised from their entities, the crowd is updated, and auto-moving agents are
//!   moved: through their character controller if they have one, through their velocity
//!   if they have a dynamic body, through their transform otherwise. Agents re-plan when
//!   their destination or the mesh changes; `on_destination_reached()` is called once per
//!   destination.
//! * **Obstacles.** Carving obstacles rebake the tiles they touch when they move more than
//!   their threshold (the input geometry is collected lazily the first time); the result
//!   depends only on the obstacles' current poses, so it is deterministic. Non-carving
//!   obstacles are avoided by agents' local steering.
//!
//! Everything iterates entities in ascending id order.

use std::collections::BTreeMap;
use std::time::Instant;

use ember_core::assets::AssetSource;
use ember_core::glam::{Affine3A, Quat, Vec3, Vec4};
use ember_core::world::Uid;
use ember_core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, MeshCollider,
    MeshColliderShape, MeshRenderer, MeshSource, NavAgent, NavArea, NavGeometrySource, NavLink,
    NavMeshSurface, NavObstacle, NavObstacleShape, Primitive, RigidBody, Transform, Velocity,
    World,
};
use ember_navigation::{
    AREA_DEFAULT, Aabb, AgentId, AgentParams, AgentState, AreaVolume, BakeConfig, BakeStats, Crowd,
    CrowdEvent, CrowdObstacle, InputGeometry, MAX_AREAS, MoveRequest, NavMesh, NavMeshBuilder,
    NavRng, Obstacle, ObstacleShape, OffMeshLink, QueryFilter,
};
use ember_physics::MeshProvider;

use crate::state::GameState;

/// Half size of the box searched around script query points to find the mesh.
pub const QUERY_EXTENTS: Vec3 = Vec3::new(2.0, 4.0, 2.0);

/// Navigation state of a running game (see the module docs).
#[derive(Debug, Default)]
pub struct Navigation {
    mesh: Option<NavMesh>,
    builder: Option<NavMeshBuilder>,
    /// Carving is impossible (the asset does not match the scene); obstacles only steer.
    carving_disabled: bool,
    surface: Option<EntityId>,
    status: String,
    crowd: Crowd,
    query: ember_navigation::NavQuery,
    rng: Option<NavRng>,
    costs: Option<[f32; MAX_AREAS]>,
    requests: BTreeMap<EntityId, MoveRequest>,
    warps: BTreeMap<EntityId, Vec3>,
    destinations: BTreeMap<EntityId, Vec3>,
    params: BTreeMap<EntityId, AgentParams>,
    carved: BTreeMap<EntityId, (Obstacle, f32)>,
    steering: BTreeMap<EntityId, Vec3>,
    /// Result of the last `nav.raycast`: (point, normal).
    pub(crate) last_hit: (Vec3, Vec3),
    /// Whether the last `nav.find_path` was partial.
    pub(crate) last_partial: bool,
    warned: bool,
}

impl Navigation {
    /// The navmesh in use, if any.
    pub fn mesh(&self) -> Option<&NavMesh> {
        self.mesh.as_ref()
    }

    /// The entity whose [`NavMeshSurface`] defined the mesh.
    pub fn surface(&self) -> Option<EntityId> {
        self.surface
    }

    /// How the mesh was obtained ("loaded navmesh/main.navmesh", "baked at start", ...).
    pub fn status(&self) -> &str {
        &self.status
    }

    /// The crowd of agents.
    pub fn crowd(&self) -> &Crowd {
        &self.crowd
    }

    /// Replaces the mesh (agents re-plan).
    pub fn set_mesh(&mut self, mesh: NavMesh, status: impl Into<String>) {
        self.mesh = Some(mesh);
        self.builder = None;
        self.carving_disabled = false;
        self.carved.clear();
        self.status = status.into();
    }

    /// Area costs scripts see and set (the mesh's defaults plus `nav.set_area_cost`).
    pub fn area_costs(&self) -> [f32; MAX_AREAS] {
        self.costs
            .or_else(|| self.mesh.as_ref().map(|m| *m.area_costs()))
            .unwrap_or([1.0; MAX_AREAS])
    }

    /// Overrides the cost of one area for every query and agent.
    pub fn set_area_cost(&mut self, area: u8, cost: f32) -> bool {
        if (area as usize) >= MAX_AREAS || !cost.is_finite() || cost < 0.0 {
            return false;
        }
        let mut costs = self.area_costs();
        costs[area as usize] = cost;
        self.costs = Some(costs);
        if let Some(m) = &mut self.mesh {
            m.set_area_cost(area, cost);
        }
        true
    }

    /// The query filter scripts use (every area, current costs).
    pub fn filter(&self) -> QueryFilter {
        QueryFilter {
            include: ember_navigation::ALL_AREAS,
            costs: self.area_costs(),
        }
    }

    /// The query object (scratch memory reused between script queries).
    pub(crate) fn query_parts(&mut self) -> (Option<&NavMesh>, &mut ember_navigation::NavQuery) {
        (self.mesh.as_ref(), &mut self.query)
    }

    /// The deterministic random generator of `nav.random_point`.
    pub(crate) fn rng(&mut self) -> &mut NavRng {
        self.rng
            .get_or_insert_with(|| NavRng::new(0x0005_eed0_fea7))
    }

    /// Forgets everything (scene change).
    pub fn reset(&mut self) {
        *self = Navigation::default();
    }

    /// Asks an agent to walk to `target`. Returns `false` without a navmesh. Agents
    /// already in the crowd get the request at once (the path is searched at the next
    /// step); new ones when they join it.
    pub fn set_destination(&mut self, id: EntityId, target: Vec3) -> bool {
        if self.mesh.is_none() {
            return false;
        }
        self.request(id, MoveRequest::Target(target));
        self.destinations.insert(id, target);
        true
    }

    /// Stops an agent and forgets its destination.
    pub fn stop(&mut self, id: EntityId) {
        self.request(id, MoveRequest::Stop);
        self.destinations.remove(&id);
    }

    fn request(&mut self, id: EntityId, req: MoveRequest) {
        if self.crowd.agent(AgentId(id.0)).is_some() {
            self.requests.remove(&id);
            self.crowd.request(AgentId(id.0), req);
        } else {
            self.requests.insert(id, req);
        }
    }

    /// Teleports an agent at the next step.
    pub fn warp(&mut self, id: EntityId, pos: Vec3) {
        self.warps.insert(id, pos);
    }

    /// The agent's destination, if any.
    pub fn destination(&self, id: EntityId) -> Option<Vec3> {
        self.destinations.get(&id).copied()
    }

    /// Is a path request waiting for the next step (or for its search)?
    pub fn path_pending(&self, id: EntityId) -> bool {
        matches!(self.requests.get(&id), Some(MoveRequest::Target(_)))
            || self
                .crowd
                .agent(AgentId(id.0))
                .is_some_and(|a| a.path_pending())
    }

    /// Crowd state of an agent (after its first step).
    pub fn agent(&self, id: EntityId) -> Option<&ember_navigation::CrowdAgent> {
        self.crowd.agent(AgentId(id.0))
    }
}

// ------------------------------------------------------------------ settings

/// The surface that defines the scene's navmesh: the lowest-id active entity
/// with a [`NavMeshSurface`].
pub fn surface_entity(world: &World) -> Option<(EntityId, NavMeshSurface)> {
    let mut v: Vec<(EntityId, NavMeshSurface)> = world
        .ecs()
        .query::<(&Uid, &NavMeshSurface)>()
        .iter()
        .map(|(u, s)| (u.0, s.clone()))
        .filter(|(id, _)| world.is_active(*id))
        .collect();
    v.sort_by_key(|(id, _)| *id);
    v.into_iter().next()
}

/// Bake settings of a surface.
pub fn bake_config(s: &NavMeshSurface) -> BakeConfig {
    BakeConfig {
        agent_radius: s.agent_radius,
        agent_height: s.agent_height,
        max_slope_degrees: s.max_slope_degrees,
        step_height: s.step_height,
        cell_size: s.cell_size,
        cell_height: s.cell_height,
        min_region_area: s.min_region_area,
        merge_region_area: s.merge_region_area,
        max_edge_length: s.max_edge_length,
        max_edge_error: s.max_edge_error,
        detail_sample_distance: s.detail_sample_distance,
        detail_max_error: s.detail_max_error,
        tile_size: s.tile_size,
        ..BakeConfig::default()
    }
}

/// The bake box of a surface (`None` when its bounds are zero: the whole scene).
pub fn bake_bounds(world: &World, id: EntityId, s: &NavMeshSurface) -> Option<Aabb> {
    if !(s.bounds.is_finite() && s.bounds.cmpgt(Vec3::ZERO).any()) {
        return None;
    }
    let g = world.compute_global_transform(id).0;
    let mut b = Aabb::EMPTY;
    for sx in [-1.0, 1.0] {
        for sy in [-1.0, 1.0] {
            for sz in [-1.0, 1.0] {
                b.grow(g.transform_point3(s.bounds.abs() * Vec3::new(sx, sy, sz)));
            }
        }
    }
    Some(b)
}

// ------------------------------------------------------------------ geometry

/// Geometry collected from a scene.
#[derive(Debug, Default)]
pub struct CollectedGeometry {
    /// The triangle soup.
    pub geometry: InputGeometry,
    /// Entities that contributed geometry.
    pub entities: usize,
    /// Problems (missing meshes, invalid shapes).
    pub warnings: Vec<String>,
}

/// Is the entity static (no non-`Fixed` rigid body on it or an ancestor), and not an
/// agent, obstacle or part of one?
fn is_static(world: &World, id: EntityId) -> bool {
    let mut cursor = Some(id);
    let mut depth = 0;
    while let Some(c) = cursor {
        if world.has::<NavAgent>(c) || world.has::<NavObstacle>(c) {
            return false;
        }
        if let Some(b) = world.get::<RigidBody>(c)
            && b.body_type != BodyType::Fixed
        {
            return false;
        }
        depth += 1;
        if depth > 1024 {
            return false;
        }
        cursor = world.parent(c);
    }
    true
}

fn sanitize_scale(s: Vec3) -> Vec3 {
    let f = |v: f32| {
        if v.is_finite() {
            v.abs().max(1e-4)
        } else {
            1.0
        }
    };
    Vec3::new(f(s.x), f(s.y), f(s.z))
}

/// Triangulated unit shapes (counter-clockwise, outward normals).
fn box_mesh(h: Vec3) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let mut g = InputGeometry::new();
    g.add_box(-h, h, 1);
    (g.vertices, g.triangles)
}

fn cylinder_mesh(radius: f32, half_height: f32, segments: u32) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let n = segments.max(6);
    let mut v = Vec::with_capacity(n as usize * 2 + 2);
    for i in 0..n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        let (s, c) = a.sin_cos();
        v.push(Vec3::new(c * radius, -half_height, s * radius));
        v.push(Vec3::new(c * radius, half_height, s * radius));
    }
    let bottom = v.len() as u32;
    v.push(Vec3::new(0.0, -half_height, 0.0));
    let top = v.len() as u32;
    v.push(Vec3::new(0.0, half_height, 0.0));
    let mut t = Vec::new();
    for i in 0..n {
        let j = (i + 1) % n;
        let (b0, t0, b1, t1) = (2 * i, 2 * i + 1, 2 * j, 2 * j + 1);
        t.push([b0, t0, t1]);
        t.push([b0, t1, b1]);
        t.push([top, t1, t0]);
        t.push([bottom, b0, b1]);
    }
    (v, t)
}

/// A capsule (or, with `half_height` 0, a sphere) as latitude rings.
fn capsule_mesh(radius: f32, half_height: f32) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let seg = 12u32;
    let rings = 4u32; // per hemisphere
    let mut v = Vec::new();
    let mut ring_offsets = Vec::new();
    v.push(Vec3::new(0.0, half_height + radius, 0.0));
    for (k, hemi) in [(0u32, 1.0f32), (1, -1.0)] {
        for r in 0..rings {
            let r = if k == 0 { r + 1 } else { rings - r };
            let phi = r as f32 / (rings + 1) as f32 * std::f32::consts::FRAC_PI_2;
            let y = phi.cos() * radius * hemi + half_height * hemi;
            let rr = phi.sin() * radius;
            ring_offsets.push(v.len() as u32);
            for i in 0..seg {
                let a = i as f32 / seg as f32 * std::f32::consts::TAU;
                v.push(Vec3::new(a.cos() * rr, y, a.sin() * rr));
            }
        }
        // Equator ring for this hemisphere.
        if k == 0 {
            ring_offsets.push(v.len() as u32);
            for i in 0..seg {
                let a = i as f32 / seg as f32 * std::f32::consts::TAU;
                v.push(Vec3::new(a.cos() * radius, half_height, a.sin() * radius));
            }
            ring_offsets.push(v.len() as u32);
            for i in 0..seg {
                let a = i as f32 / seg as f32 * std::f32::consts::TAU;
                v.push(Vec3::new(a.cos() * radius, -half_height, a.sin() * radius));
            }
        }
    }
    let bottom = v.len() as u32;
    v.push(Vec3::new(0.0, -half_height - radius, 0.0));
    let mut t = Vec::new();
    let first = ring_offsets[0];
    for i in 0..seg {
        t.push([0, first + (i + 1) % seg, first + i]);
    }
    for w in ring_offsets.windows(2) {
        let (a, b) = (w[0], w[1]);
        for i in 0..seg {
            let j = (i + 1) % seg;
            t.push([a + i, a + j, b + j]);
            t.push([a + i, b + j, b + i]);
        }
    }
    let last = *ring_offsets.last().unwrap_or(&0);
    for i in 0..seg {
        t.push([bottom, last + i, last + (i + 1) % seg]);
    }
    (v, t)
}

fn transform_into(
    g: &mut InputGeometry,
    verts: &[Vec3],
    tris: &[[u32; 3]],
    m: Affine3A,
    area: u8,
    solid: bool,
) {
    let world: Vec<Vec3> = verts.iter().map(|&p| m.transform_point3(p)).collect();
    let flip = m.matrix3.determinant() < 0.0;
    let tris: Vec<[u32; 3]> = tris
        .iter()
        .map(|t| if flip { [t[0], t[2], t[1]] } else { *t })
        .collect();
    if world.iter().any(|p| !p.is_finite()) {
        return;
    }
    if solid {
        g.add_solid(&world, &tris, area);
    } else {
        g.add_mesh(&world, &tris, area);
    }
}

/// Collects the static geometry a surface bakes (see the module docs).
pub fn collect_geometry(
    world: &World,
    provider: &dyn MeshProvider,
    surface: &NavMeshSurface,
) -> CollectedGeometry {
    let mut out = CollectedGeometry::default();
    let colliders = matches!(
        surface.geometry,
        NavGeometrySource::Colliders | NavGeometrySource::Both
    );
    let meshes = matches!(
        surface.geometry,
        NavGeometrySource::Meshes | NavGeometrySource::Both
    );
    for id in world.entities() {
        // Inactive subtrees (pooled props, unloaded sections) are not baked.
        if !world.is_active(id) || !is_static(world, id) {
            continue;
        }
        let area = world
            .get::<NavArea>(id)
            .map_or(AREA_DEFAULT, |a| a.area.min(MAX_AREAS as u8 - 1));
        let global = world.compute_global_transform(id).0;
        let mut contributed = false;
        if colliders
            && let Some(c) = world.get::<Collider>(id).map(|c| *c)
            && !c.is_sensor
            && c.layers & surface.layers != 0
        {
            let (scale, rot, pos) = global.to_scale_rotation_translation();
            let s = sanitize_scale(scale);
            let rot = if rot.is_finite() { rot } else { Quat::IDENTITY };
            let pose = Affine3A::from_rotation_translation(
                rot * c.rotation.normalize(),
                pos + rot * (s * c.offset),
            );
            let mesh_collider = world.get::<MeshCollider>(id).map(|m| m.shape.clone());
            match mesh_collider {
                Some(MeshColliderShape::Heightfield {
                    rows,
                    cols,
                    heights,
                    size,
                }) => {
                    if rows >= 2
                        && cols >= 2
                        && heights.len() == (rows * cols) as usize
                        && size.is_finite()
                    {
                        let mut v = Vec::with_capacity(heights.len());
                        for r in 0..rows {
                            for k in 0..cols {
                                let h = heights[(r * cols + k) as usize];
                                v.push(Vec3::new(
                                    (k as f32 / (cols - 1) as f32 - 0.5) * size.x * s.x,
                                    h * size.y * s.y,
                                    (r as f32 / (rows - 1) as f32 - 0.5) * size.z * s.z,
                                ));
                            }
                        }
                        let mut t = Vec::new();
                        for r in 0..rows - 1 {
                            for k in 0..cols - 1 {
                                let i = |r: u32, k: u32| r * cols + k;
                                t.push([i(r, k), i(r + 1, k), i(r + 1, k + 1)]);
                                t.push([i(r, k), i(r + 1, k + 1), i(r, k + 1)]);
                            }
                        }
                        transform_into(&mut out.geometry, &v, &t, pose, area, false);
                        contributed = true;
                    } else {
                        out.warnings
                            .push(format!("entity {id}: invalid heightfield collider skipped"));
                    }
                }
                Some(shape) => match ember_physics::collider_geometry(&shape, Some(provider)) {
                    Some(Ok((geo, convex))) => {
                        let scaled: Vec<Vec3> = geo.vertices.iter().map(|&p| p * s).collect();
                        transform_into(
                            &mut out.geometry,
                            &scaled,
                            &geo.triangles,
                            pose,
                            area,
                            convex,
                        );
                        contributed = true;
                    }
                    Some(Err(e)) => out
                        .warnings
                        .push(format!("entity {id}: mesh collider skipped: {e}")),
                    // Heightfields are handled above.
                    None => {}
                },
                None => {
                    let radial = s.x.max(s.z);
                    let f = |v: f32| if v.is_finite() { v.abs() } else { 0.0 };
                    let (v, t) = match c.shape {
                        ColliderShape::Box { half_extents } => box_mesh(
                            Vec3::new(f(half_extents.x), f(half_extents.y), f(half_extents.z)) * s,
                        ),
                        ColliderShape::Sphere { radius } => {
                            capsule_mesh(f(radius) * s.max_element(), 0.0)
                        }
                        ColliderShape::Capsule {
                            half_height,
                            radius,
                        } => capsule_mesh(f(radius) * radial, f(half_height) * s.y),
                        ColliderShape::Cylinder {
                            half_height,
                            radius,
                        } => cylinder_mesh(f(radius) * radial, f(half_height) * s.y, 16),
                    };
                    transform_into(&mut out.geometry, &v, &t, pose, area, true);
                    contributed = true;
                }
            }
        }
        if meshes && let Some(m) = world.get::<MeshRenderer>(id).map(|m| m.mesh.clone()) {
            match provider.mesh(&m) {
                Ok(geo) => {
                    let solid = matches!(
                        m,
                        MeshSource::Primitive(
                            Primitive::Cube
                                | Primitive::Sphere
                                | Primitive::Cylinder
                                | Primitive::Capsule
                                | Primitive::Cone
                        )
                    );
                    transform_into(
                        &mut out.geometry,
                        &geo.vertices,
                        &geo.triangles,
                        global,
                        area,
                        solid,
                    );
                    contributed = true;
                }
                Err(e) => out.warnings.push(format!("entity {id}: mesh skipped: {e}")),
            }
        }
        if let Some(a) = world.get::<NavArea>(id).map(|a| *a)
            && let Some(half) = a.volume
            && half.is_finite()
        {
            let (scale, rot, pos) = global.to_scale_rotation_translation();
            out.geometry.volumes.push(AreaVolume {
                center: pos,
                rotation: if rot.is_finite() { rot } else { Quat::IDENTITY },
                half_extents: half.abs() * sanitize_scale(scale),
                area: a.area.min(MAX_AREAS as u8 - 1),
            });
        }
        if contributed {
            out.entities += 1;
        }
    }
    out
}

/// A finished scene bake.
#[derive(Debug)]
pub struct SceneBake {
    /// The navmesh (with the scene's off-mesh links attached).
    pub mesh: NavMesh,
    /// The builder (keeps the geometry for obstacle rebakes).
    pub builder: NavMeshBuilder,
    /// Bake statistics.
    pub stats: BakeStats,
    /// Time spent collecting geometry (ms).
    pub collect_ms: f64,
    /// Entities that contributed geometry.
    pub entities: usize,
    /// Collection and bake warnings.
    pub warnings: Vec<String>,
}

/// Bakes the navmesh of `surface_id` from the scene's static geometry.
pub fn bake_scene(
    world: &World,
    provider: &dyn MeshProvider,
    surface_id: EntityId,
    surface: &NavMeshSurface,
) -> Result<SceneBake, String> {
    let t0 = Instant::now();
    let collected = collect_geometry(world, provider, surface);
    let collect_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let bounds = bake_bounds(world, surface_id, surface);
    let builder = NavMeshBuilder::new(bake_config(surface), collected.geometry, bounds)
        .map_err(|e| e.to_string())?;
    let (mut mesh, stats) = builder.bake(&[], 0).map_err(|e| e.to_string())?;
    mesh.set_area_costs(ember_navigation::sanitize_area_costs(&surface.area_costs));
    mesh.set_off_mesh_links(off_mesh_links(world));
    let mut warnings = collected.warnings;
    warnings.extend(stats.warnings.iter().cloned());
    Ok(SceneBake {
        mesh,
        builder,
        stats,
        collect_ms,
        entities: collected.entities,
        warnings,
    })
}

/// Loads and validates a baked navmesh asset.
pub fn load_navmesh(assets: &dyn AssetSource, path: &str) -> Result<NavMesh, String> {
    let bytes = assets.read(path).map_err(|e| e.to_string())?;
    ember_navigation::decode(&bytes).map_err(|e| format!("{path}: {e}"))
}

/// The scene's off-mesh links in world space (in entity id order).
pub fn off_mesh_links(world: &World) -> Vec<OffMeshLink> {
    let mut v: Vec<(EntityId, NavLink)> = world
        .ecs()
        .query::<(&Uid, &NavLink)>()
        .iter()
        .map(|(u, l)| (u.0, *l))
        .filter(|(id, _)| world.is_active(*id))
        .collect();
    v.sort_by_key(|(id, _)| *id);
    v.into_iter()
        .map(|(id, l)| {
            let g = world.compute_global_transform(id).0;
            OffMeshLink {
                start: g.transform_point3(l.start),
                end: g.transform_point3(l.end),
                radius: if l.radius.is_finite() {
                    l.radius.clamp(0.0, 10.0)
                } else {
                    0.5
                },
                bidirectional: l.bidirectional,
                cost: if l.cost.is_finite() {
                    l.cost.max(0.0)
                } else {
                    1.0
                },
                area: l.area.min(MAX_AREAS as u8 - 1),
                teleport: l.teleport,
                user_id: id.0,
            }
        })
        .collect()
}

/// A [`NavObstacle`] in world space.
pub fn obstacle_of(world: &World, id: EntityId, o: &NavObstacle) -> Obstacle {
    let g = world.compute_global_transform(id).0;
    let (scale, rot, _) = g.to_scale_rotation_translation();
    let s = sanitize_scale(scale);
    let rot = if rot.is_finite() { rot } else { Quat::IDENTITY };
    let f = |v: f32| if v.is_finite() { v.abs() } else { 0.0 };
    let shape = match o.shape {
        NavObstacleShape::Box { half_extents } => ObstacleShape::Box {
            half_extents: Vec3::new(f(half_extents.x), f(half_extents.y), f(half_extents.z)) * s,
        },
        NavObstacleShape::Cylinder { radius, height } => ObstacleShape::Cylinder {
            radius: f(radius) * s.x.max(s.z),
            half_height: f(height) * 0.5 * s.y,
        },
    };
    Obstacle {
        center: g.transform_point3(o.center),
        rotation: if matches!(shape, ObstacleShape::Cylinder { .. }) {
            Quat::IDENTITY
        } else {
            rot
        },
        shape,
    }
}

fn obstacles(world: &World) -> Vec<(EntityId, NavObstacle)> {
    let mut v: Vec<(EntityId, NavObstacle)> = world
        .ecs()
        .query::<(&Uid, &NavObstacle)>()
        .iter()
        .map(|(u, o)| (u.0, *o))
        .filter(|(id, _)| world.is_active(*id))
        .collect();
    v.sort_by_key(|(id, _)| *id);
    v
}

// ------------------------------------------------------------------ lifecycle

/// Loads (or bakes) the scene's navmesh at play start (see the module docs).
pub fn start(state: &mut GameState) {
    state.navigation.reset();
    let Some((id, surface)) = surface_entity(&state.world) else {
        return;
    };
    state.navigation.surface = Some(id);
    if !surface.baked_path.is_empty() {
        match load_navmesh(state.assets.as_ref(), &surface.baked_path) {
            Ok(mut mesh) => {
                mesh.set_off_mesh_links(off_mesh_links(&state.world));
                state.log.info(
                    "navigation",
                    format!(
                        "loaded navmesh {} ({} polygons in {} tiles)",
                        surface.baked_path,
                        mesh.poly_count(),
                        mesh.tile_count()
                    ),
                );
                let status = format!("loaded {}", surface.baked_path);
                state.navigation.set_mesh(mesh, status);
                return;
            }
            Err(e) if state.assets.exists(&surface.baked_path) => {
                state
                    .log
                    .warn("navigation", format!("cannot load the navmesh: {e}"));
            }
            Err(_) => {}
        }
    }
    if !surface.bake_at_runtime {
        state.log.warn(
            "navigation",
            "no navigation mesh is available: bake one in the editor (Bake Navigation Mesh) or turn on Bake At Runtime on the NavMeshSurface",
        );
        state.navigation.status = "unavailable".into();
        return;
    }
    let provider = crate::physics_meshes::AssetMeshProvider::new(state.assets.clone());
    match bake_scene(&state.world, &provider, id, &surface) {
        Ok(bake) => {
            for w in &bake.warnings {
                state.log.warn("navigation", w.clone());
            }
            state.log.info(
                "navigation",
                format!(
                    "baked the navmesh at start: {} polygons in {} tiles from {} entities ({:.1} ms; bake it in the editor to skip this)",
                    bake.stats.polys,
                    bake.stats.tiles,
                    bake.entities,
                    bake.stats.millis + bake.collect_ms
                ),
            );
            state.navigation.set_mesh(bake.mesh, "baked at start");
            state.navigation.builder = Some(bake.builder);
        }
        Err(e) => {
            state
                .log
                .error("navigation", format!("navmesh bake failed: {e}"));
            state.navigation.status = format!("bake failed: {e}");
        }
    }
}

fn agent_params(a: &NavAgent, costs: &[f32; MAX_AREAS]) -> AgentParams {
    let f = |v: f32, d: f32| if v.is_finite() { v } else { d };
    AgentParams {
        radius: f(a.radius, 0.4).max(0.01),
        height: f(a.height, 1.8).max(0.01),
        max_speed: f(a.speed, 3.5).max(0.0),
        max_acceleration: f(a.acceleration, 8.0).max(0.01),
        stopping_distance: f(a.stopping_distance, 0.1).max(0.0),
        filter: QueryFilter {
            include: a.area_mask,
            costs: *costs,
        },
        avoidance_priority: f(a.avoidance_priority, 50.0).clamp(0.0, 99.0),
        separation_weight: 1.0,
        time_horizon: 1.5,
        avoidance: a.avoidance,
    }
}

/// Moves an entity to a world position (converting through its parent).
fn set_world_position(world: &mut World, id: EntityId, p: Vec3) {
    let local = match world.parent(id) {
        Some(parent) => world
            .compute_global_transform(parent)
            .0
            .inverse()
            .transform_point3(p),
        None => p,
    };
    if !local.is_finite() {
        return;
    }
    if let Some(mut t) = world.get_mut::<Transform>(id) {
        t.translation = local;
        return;
    }
    let _ = world.insert(id, Transform::from_translation(local));
}

/// Turns an entity's yaw towards `dir` by at most `max_angle` radians (-Z is forward).
fn face(world: &mut World, id: EntityId, dir: Vec3, max_angle: f32) {
    if dir.x * dir.x + dir.z * dir.z < 1e-4 || max_angle <= 0.0 {
        return;
    }
    let Some(mut t) = world.get_mut::<Transform>(id) else {
        return;
    };
    let fwd = t.rotation * Vec3::NEG_Z;
    let cur = (-fwd.x).atan2(-fwd.z);
    let want = (-dir.x).atan2(-dir.z);
    let mut delta = want - cur;
    while delta > std::f32::consts::PI {
        delta -= std::f32::consts::TAU;
    }
    while delta < -std::f32::consts::PI {
        delta += std::f32::consts::TAU;
    }
    let step = delta.clamp(-max_angle, max_angle);
    let r = Quat::from_rotation_y(cur + step);
    if r.is_finite() {
        t.rotation = r;
    }
}

fn update_obstacles(state: &mut GameState) {
    let list = obstacles(&state.world);
    // Steering obstacles: velocity from the last pose.
    let mut steer = Vec::new();
    let mut seen = BTreeMap::new();
    for (id, o) in &list {
        if o.carve && !state.navigation.carving_disabled {
            continue;
        }
        let ob = obstacle_of(&state.world, *id, o);
        let aabb = ob.aabb();
        let prev = state
            .navigation
            .steering
            .get(id)
            .copied()
            .unwrap_or(ob.center);
        let dt = state.time.fixed_delta.max(1e-4) as f32;
        steer.push(CrowdObstacle {
            pos: ob.center,
            radius: ob.footprint_radius(),
            half_height: (aabb.max.y - aabb.min.y) * 0.5,
            vel: (ob.center - prev) / dt,
        });
        seen.insert(*id, ob.center);
    }
    state.navigation.steering = seen;
    state.navigation.crowd.set_obstacles(steer);
    if state.navigation.carving_disabled {
        return;
    }
    // Carving obstacles: rebake the tiles of those that moved past their threshold.
    let mut applied: BTreeMap<EntityId, (Obstacle, f32)> = BTreeMap::new();
    let mut changed: Vec<Aabb> = Vec::new();
    for (id, o) in list.iter().filter(|(_, o)| o.carve) {
        let now = obstacle_of(&state.world, *id, o);
        if !now.is_valid() {
            continue;
        }
        let thr = if o.move_threshold.is_finite() {
            o.move_threshold.max(0.0)
        } else {
            0.1
        };
        match state.navigation.carved.get(id) {
            Some((old, _)) => {
                let moved = old.center.distance(now.center) > thr
                    || old.rotation.angle_between(now.rotation) > thr.max(1e-3)
                    || old.shape != now.shape;
                if moved {
                    changed.push(old.aabb());
                    changed.push(now.aabb());
                    applied.insert(*id, (now, thr));
                } else {
                    applied.insert(*id, (*old, thr));
                }
            }
            None => {
                changed.push(now.aabb());
                applied.insert(*id, (now, thr));
            }
        }
    }
    for (id, (old, _)) in &state.navigation.carved {
        if !applied.contains_key(id) {
            changed.push(old.aabb());
        }
    }
    if changed.is_empty() {
        state.navigation.carved = applied;
        return;
    }
    if state.navigation.builder.is_none() {
        let Some((sid, surface)) = surface_entity(&state.world) else {
            state.navigation.carving_disabled = true;
            return;
        };
        let provider = crate::physics_meshes::AssetMeshProvider::new(state.assets.clone());
        let collected = collect_geometry(&state.world, &provider, &surface);
        let bounds = bake_bounds(&state.world, sid, &surface);
        let config = state
            .navigation
            .mesh
            .as_ref()
            .map_or_else(|| bake_config(&surface), |m| m.config().clone());
        match NavMeshBuilder::new(config, collected.geometry, bounds) {
            Ok(b)
                if state
                    .navigation
                    .mesh
                    .as_ref()
                    .is_some_and(|m| *m.params() == b.params()) =>
            {
                if state
                    .navigation
                    .mesh
                    .as_ref()
                    .is_some_and(|m| m.fingerprint() != b.fingerprint())
                {
                    state.log.warn(
                        "navigation",
                        "the baked navmesh is out of date with the scene; rebake it (carving uses the current scene)",
                    );
                }
                state.navigation.builder = Some(b);
            }
            Ok(_) => {
                state.log.warn(
                    "navigation",
                    "the baked navmesh does not match the scene's extent; rebake it. Carving obstacles only steer agents until then",
                );
                state.navigation.carving_disabled = true;
                return;
            }
            Err(e) => {
                state
                    .log
                    .warn("navigation", format!("obstacles cannot carve: {e}"));
                state.navigation.carving_disabled = true;
                return;
            }
        }
    }
    let carving: Vec<Obstacle> = applied.values().map(|(o, _)| *o).collect();
    if let (Some(builder), Some(mesh)) = (&state.navigation.builder, &mut state.navigation.mesh)
        && let Err(e) = builder.rebake_region(mesh, &changed, &carving, 0)
    {
        state
            .log
            .error("navigation", format!("obstacle rebake failed: {e}"));
    }
    state.navigation.carved = applied;
}

/// Advances navigation by one fixed step; returns the agents that reached their
/// destination (for `on_destination_reached`).
pub fn fixed_update(state: &mut GameState, dt: f64) -> Vec<EntityId> {
    let dt = dt as f32;
    if state.navigation.mesh.is_none() || !(dt.is_finite() && dt > 0.0) {
        if !state.navigation.requests.is_empty() && !state.navigation.warned {
            state.navigation.warned = true;
            state.log.warn(
                "navigation",
                "agents were given destinations but the scene has no navmesh",
            );
        }
        state.navigation.requests.clear();
        return Vec::new();
    }
    let links = off_mesh_links(&state.world);
    if let Some(m) = &mut state.navigation.mesh {
        m.set_off_mesh_links(links);
    }
    update_obstacles(state);
    let costs = state.navigation.area_costs();
    let mut agents: Vec<(EntityId, NavAgent)> = state
        .world
        .ecs()
        .query::<(&Uid, &NavAgent)>()
        .iter()
        .map(|(u, a)| (u.0, *a))
        .filter(|(id, _)| state.is_alive(*id) && state.world.is_active(*id))
        .collect();
    agents.sort_by_key(|(id, _)| *id);
    let nav = &mut state.navigation;
    let Some(mesh) = nav.mesh.as_ref() else {
        return Vec::new();
    };
    // Agents that lost their component or entity, or were deactivated. A
    // deactivated agent keeps its destination and resumes when reactivated.
    let gone: Vec<AgentId> = nav
        .crowd
        .ids()
        .filter(|aid| {
            agents
                .binary_search_by_key(&EntityId(aid.0), |(id, _)| *id)
                .is_err()
        })
        .collect();
    for aid in gone {
        let id = EntityId(aid.0);
        nav.crowd.remove_agent(aid);
        nav.params.remove(&id);
        if !(state.world.contains(id) && state.world.has::<NavAgent>(id)) {
            nav.destinations.remove(&id);
        }
    }
    for (id, a) in &agents {
        let aid = AgentId(id.0);
        let params = agent_params(a, &costs);
        let pos = state.world.compute_global_transform(*id).translation() - Vec3::Y * a.base_offset;
        if nav.crowd.agent(aid).is_none() {
            nav.crowd.add_agent(aid, params, pos, mesh);
            nav.params.insert(*id, params);
            if !nav.requests.contains_key(id)
                && let Some(&target) = nav.destinations.get(id)
            {
                nav.requests.insert(*id, MoveRequest::Target(target));
            }
        } else {
            if nav.params.get(id) != Some(&params) {
                nav.crowd.set_params(aid, params);
                nav.params.insert(*id, params);
            }
            if let Some(w) = nav.warps.remove(id) {
                nav.crowd.warp(aid, w - Vec3::Y * a.base_offset, mesh);
            } else {
                nav.crowd.sync_position(aid, pos, mesh);
            }
        }
        if let Some(req) = nav.requests.remove(id) {
            nav.crowd.request(aid, req);
        }
    }
    nav.requests.retain(|id, _| state.world.contains(*id));
    nav.warps.clear();
    let events = nav.crowd.update(mesh, dt);
    let mut reached = Vec::new();
    for ev in events {
        match ev {
            CrowdEvent::Arrived(aid) => reached.push(EntityId(aid.0)),
            CrowdEvent::PathFailed(aid) => {
                nav.destinations.remove(&EntityId(aid.0));
            }
            _ => {}
        }
    }
    // Apply the motion.
    for (id, a) in &agents {
        if !a.auto_move {
            continue;
        }
        let Some(ca) = state.navigation.crowd.agent(AgentId(id.0)) else {
            continue;
        };
        if ca.state == AgentState::Invalid {
            continue;
        }
        let target = ca.pos + Vec3::Y * a.base_offset;
        let vel = ca.vel;
        let on_link = matches!(ca.state, AgentState::OnLink { .. });
        let current = state.world.compute_global_transform(*id).translation();
        if (target - current).length_squared() < 1e-10 && vel.length_squared() < 1e-10 {
            continue;
        }
        let dynamic = state
            .world
            .get::<RigidBody>(*id)
            .is_some_and(|b| b.body_type == BodyType::Dynamic);
        if on_link {
            set_world_position(&mut state.world, *id, target);
        } else if state.world.has::<CharacterController>(*id) && state.world.has::<Collider>(*id) {
            let v = (target - current) / dt;
            if state
                .physics
                .move_character(&mut state.world, *id, v, dt)
                .is_err()
            {
                set_world_position(&mut state.world, *id, target);
            }
        } else if dynamic {
            if let Some(mut v) = state.world.get_mut::<Velocity>(*id) {
                v.linear.x = vel.x;
                v.linear.z = vel.z;
            } else {
                let _ = state.world.insert(
                    *id,
                    Velocity {
                        linear: Vec3::new(vel.x, 0.0, vel.z),
                        angular: Vec3::ZERO,
                    },
                );
            }
        } else {
            set_world_position(&mut state.world, *id, target);
        }
        let turn = if a.angular_speed.is_finite() {
            a.angular_speed.max(0.0).to_radians() * dt
        } else {
            0.0
        };
        face(&mut state.world, *id, vel, turn);
    }
    reached
}

// ------------------------------------------------------------------ debug view

/// World-space debug geometry of a navmesh, for viewport overlays.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavDebugGeometry {
    /// Line segments `(a, b, linear RGBA)`: polygon edges (walls bright, internal edges
    /// faint), tile borders, off-mesh links, obstacle outlines.
    pub lines: Vec<(Vec3, Vec3, Vec4)>,
    /// Filled triangles `([a, b, c], RGBA)` of the detail meshes, colored by area.
    pub triangles: Vec<([Vec3; 3], Vec4)>,
}

/// Debug color of an area (stable per id).
pub fn area_color(area: u8) -> Vec4 {
    match area {
        0 => Vec4::new(0.3, 0.3, 0.3, 0.35),
        1 => Vec4::new(0.0, 0.55, 1.0, 0.35),
        _ => {
            let h = (area as f32 * 0.618_034).fract();
            let (r, g, b) = hsv(h, 0.7, 0.95);
            Vec4::new(r, g, b, 0.35)
        }
    }
}

fn hsv(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match i as i32 % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

/// Builds the debug geometry of `mesh`; with a `world`, obstacles and links of the scene
/// are drawn too. Lines are lifted 2 cm above the surface so they do not z-fight.
pub fn debug_geometry(mesh: &NavMesh, world: Option<&World>) -> NavDebugGeometry {
    let lift = Vec3::Y * 0.02;
    let mut out = NavDebugGeometry::default();
    let wall = Vec4::new(0.05, 0.25, 0.6, 1.0);
    let inner = Vec4::new(0.3, 0.6, 1.0, 0.35);
    let portal = Vec4::new(0.4, 0.9, 1.0, 0.6);
    for tile in mesh.tiles() {
        for (pi, p) in tile.polys.iter().enumerate() {
            let v = tile.poly_verts(p);
            let v = v.as_slice();
            for e in 0..v.len() {
                let n = p.neis[e];
                let color = if n == 0 {
                    wall
                } else if n & 0x8000 != 0 {
                    portal
                } else {
                    inner
                };
                // Internal edges are shared: draw them from the lower-index polygon only.
                if n != 0 && n & 0x8000 == 0 && ((n - 1) as usize) < pi {
                    continue;
                }
                out.lines
                    .push((v[e] + lift, v[(e + 1) % v.len()] + lift, color));
            }
            let c = area_color(p.area);
            for tri in tile.detail_triangles(p) {
                out.triangles.push((tri, c));
            }
        }
    }
    let link = Vec4::new(1.0, 0.8, 0.1, 1.0);
    for (l, c) in mesh.off_mesh_links().iter().zip(mesh.link_connections()) {
        let (a, b) = (c.start, c.end);
        let color = if c.start_poly.is_some() && c.end_poly.is_some() {
            link
        } else {
            Vec4::new(1.0, 0.2, 0.2, 1.0)
        };
        // An arc from start to end.
        let h = (a.distance(b) * 0.25).clamp(0.3, 2.0);
        let mut prev = a;
        for k in 1..=8 {
            let t = k as f32 / 8.0;
            let p = a.lerp(b, t) + Vec3::Y * (4.0 * h * t * (1.0 - t));
            out.lines.push((prev, p, color));
            prev = p;
        }
        if !l.bidirectional {
            let dir = (b - a).normalize_or_zero();
            let side = dir.cross(Vec3::Y).normalize_or_zero() * 0.15;
            out.lines.push((b, b - dir * 0.3 + side, color));
            out.lines.push((b, b - dir * 0.3 - side, color));
        }
    }
    if let Some(world) = world {
        let ob = Vec4::new(1.0, 0.35, 0.1, 1.0);
        for (id, o) in obstacles(world) {
            let obstacle = obstacle_of(world, id, &o);
            outline(&mut out.lines, &obstacle, ob);
        }
    }
    out
}

fn outline(lines: &mut Vec<(Vec3, Vec3, Vec4)>, o: &Obstacle, color: Vec4) {
    match o.shape {
        ObstacleShape::Box { half_extents: h } => {
            let corner =
                |sx: f32, sy: f32, sz: f32| o.center + o.rotation * (h * Vec3::new(sx, sy, sz));
            for (sy0, sy1) in [(-1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                for (a, b) in [
                    ((-1.0, -1.0), (1.0, -1.0)),
                    ((1.0, -1.0), (1.0, 1.0)),
                    ((1.0, 1.0), (-1.0, 1.0)),
                    ((-1.0, 1.0), (-1.0, -1.0)),
                ] {
                    if sy0 == sy1 {
                        lines.push((corner(a.0, sy0, a.1), corner(b.0, sy1, b.1), color));
                    } else {
                        lines.push((corner(a.0, sy0, a.1), corner(a.0, sy1, a.1), color));
                    }
                }
            }
        }
        ObstacleShape::Cylinder {
            radius,
            half_height,
        } => {
            let n = 16;
            for k in 0..n {
                let a0 = k as f32 / n as f32 * std::f32::consts::TAU;
                let a1 = (k + 1) as f32 / n as f32 * std::f32::consts::TAU;
                for y in [-half_height, half_height] {
                    let p0 = o.center + Vec3::new(a0.cos() * radius, y, a0.sin() * radius);
                    let p1 = o.center + Vec3::new(a1.cos() * radius, y, a1.sin() * radius);
                    lines.push((p0, p1, color));
                }
                if k % 4 == 0 {
                    let p = Vec3::new(a0.cos() * radius, 0.0, a0.sin() * radius);
                    lines.push((
                        o.center + p - Vec3::Y * half_height,
                        o.center + p + Vec3::Y * half_height,
                        color,
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitive_meshes_are_closed_and_outward() {
        for (v, t) in [
            box_mesh(Vec3::ONE),
            cylinder_mesh(1.0, 1.0, 16),
            capsule_mesh(0.5, 1.0),
            capsule_mesh(1.0, 0.0),
        ] {
            // Signed volume of a closed outward mesh is positive.
            let vol: f32 = t
                .iter()
                .map(|tri| v[tri[0] as usize].dot(v[tri[1] as usize].cross(v[tri[2] as usize])))
                .sum::<f32>()
                / 6.0;
            assert!(vol > 0.0, "volume {vol}");
            assert!(
                t.iter()
                    .all(|tri| tri.iter().all(|&i| (i as usize) < v.len()))
            );
        }
    }

    /// A provider without any mesh: inline shapes need none.
    struct NoMeshes;

    impl MeshProvider for NoMeshes {
        fn mesh(
            &self,
            _: &MeshSource,
        ) -> Result<std::sync::Arc<ember_physics::MeshGeometry>, String> {
            Err("no meshes here".into())
        }
    }

    #[test]
    fn inline_collider_shapes_are_baked() {
        let mut w = World::new();
        let mut add = |shape: MeshColliderShape| {
            let e = w.spawn();
            w.insert(e, Transform::default()).unwrap();
            w.insert(e, Collider::default()).unwrap();
            w.insert(e, MeshCollider { shape }).unwrap();
        };
        add(MeshColliderShape::triangle_list(
            vec![Vec3::ZERO, Vec3::X, Vec3::Z, Vec3::new(1.0, 0.0, 1.0)],
            vec![[0, 2, 1], [1, 2, 3]],
        )
        .unwrap());
        add(MeshColliderShape::convex_points(vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z]).unwrap());
        // Bad inline data (a flat point set) is a warning, not a panic.
        add(MeshColliderShape::ConvexPoints {
            points: vec![Vec3::ZERO, Vec3::X, Vec3::Z, Vec3::ONE.with_y(0.0)].into(),
        });
        let surface = NavMeshSurface {
            geometry: NavGeometrySource::Colliders,
            ..NavMeshSurface::default()
        };
        let collected = collect_geometry(&w, &NoMeshes, &surface);
        assert_eq!(collected.entities, 2, "{:?}", collected.warnings);
        // Two triangles and the tetrahedron's four faces.
        assert_eq!(collected.geometry.triangles.len(), 6);
        assert_eq!(collected.warnings.len(), 1);
        assert!(
            collected.warnings[0].contains("flat"),
            "{:?}",
            collected.warnings
        );
    }

    #[test]
    fn agent_params_sanitize_bad_numbers() {
        let a = NavAgent {
            speed: f32::NAN,
            radius: -1.0,
            avoidance_priority: 500.0,
            ..NavAgent::default()
        };
        let p = agent_params(&a, &[1.0; MAX_AREAS]);
        assert_eq!(p.max_speed, 3.5);
        assert!(p.radius > 0.0);
        assert_eq!(p.avoidance_priority, 99.0);
    }
}

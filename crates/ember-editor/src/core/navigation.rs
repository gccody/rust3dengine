//! Editor-side navigation: baking the scene's navmeshes (one per agent type) into project
//! assets, inspecting them, debug path queries without play mode, and the debug geometry
//! the viewport draws.
//!
//! Every [`NavMeshSurface`] bakes the mesh of one agent type (the lowest-id surface wins
//! when two share a type; the lowest type is the default the overlay and queries use
//! unless asked for another). A bake reads the *edited* scene (also during play mode, so
//! authors can rebake while testing), writes `<baked_path>` (default
//! `navmesh/<scene>.navmesh` for agent type 0 and `navmesh/<scene>.agent<N>.navmesh` for
//! type N) atomically through the asset writer, and records the paths in the surface
//! components as one undoable edit. Loaded meshes are cached per asset path and reloaded
//! when the file changes on disk; the scene's off-mesh links are re-applied when they
//! change (they are not baked into the asset), so a moved link shows at once. In play
//! mode, queries and the debug view use the running game's navmeshes instead, so carving
//! obstacles and links show live.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EntityId, NavAgent, NavMeshSurface};
use ember_runtime::ember_navigation::{
    self, NavMesh, NavMeshBuilder, NavQuery, OffMeshLink, QueryFilter,
};
use ember_runtime::navigation::{
    NavDebugGeometry, QUERY_EXTENTS, bake_bounds, bake_config, bake_scene, collect_geometry,
    debug_geometry, load_surface_navmesh, off_mesh_links, surface_entities, surface_entity,
};
use ember_runtime::physics_meshes::AssetMeshProvider;
use serde::Serialize;
use serde_json::{Value, json};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// File identity used to invalidate the cached mesh.
type Stamp = (u64, Option<SystemTime>);

/// Cached navmeshes of the edited scene, by asset path.
#[derive(Debug, Default)]
pub(crate) struct NavEditorState {
    cache: RefCell<BTreeMap<String, CachedMesh>>,
}

/// A loaded asset, the file it came from and the scene links applied to it.
#[derive(Debug)]
struct CachedMesh {
    stamp: Stamp,
    /// The scene's links as collected (before the mesh drops invalid ones), so an unchanged
    /// scene is recognised without touching the mesh.
    links: Vec<OffMeshLink>,
    mesh: Arc<NavMesh>,
}

/// What `nav.bake` did for one surface.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NavBakeReport {
    /// The agent type of the baked mesh.
    pub agent_type: u32,
    /// Entity with the `nav_mesh_surface` that was baked.
    pub surface: u64,
    /// Project path of the written asset.
    pub path: String,
    /// Size of the asset in bytes.
    pub bytes: usize,
    /// Polygons.
    pub polys: usize,
    /// Tiles with polygons.
    pub tiles: usize,
    /// Tiles in the grid.
    pub grid_tiles: usize,
    /// Polygon vertices.
    pub verts: usize,
    /// Detail triangles.
    pub detail_tris: usize,
    /// Input triangles collected from the scene.
    pub input_triangles: usize,
    /// Entities that contributed geometry.
    pub entities: usize,
    /// Off-mesh links in the scene.
    pub links: usize,
    /// Geometry collection time (ms).
    pub collect_ms: f64,
    /// Voxelisation to detail meshes (ms).
    pub bake_ms: f64,
    /// Encoding and writing the asset (ms).
    pub save_ms: f64,
    /// Everything (ms).
    pub total_ms: f64,
    /// Non-fatal problems.
    pub warnings: Vec<String>,
}

/// Default asset path for a scene's default navmesh (agent type 0):
/// `navmesh/<scene file stem>.navmesh`.
pub fn default_navmesh_path(scene_path: &str) -> String {
    default_navmesh_path_for(scene_path, 0)
}

/// Default asset path of the navmesh of `agent_type`: `navmesh/<scene>.navmesh` for type 0,
/// `navmesh/<scene>.agent<N>.navmesh` for type N.
pub fn default_navmesh_path_for(scene_path: &str, agent_type: u32) -> String {
    let file = scene_path.rsplit('/').next().unwrap_or(scene_path);
    let stem = file
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("scene");
    if agent_type == 0 {
        format!("navmesh/{stem}.navmesh")
    } else {
        format!("navmesh/{stem}.agent{agent_type}.navmesh")
    }
}

impl EditorCore {
    fn file_stamp(&self, path: &str) -> Stamp {
        self.assets
            .full_path(path)
            .ok()
            .and_then(|p| std::fs::metadata(p).ok())
            .map_or((0, None), |m| (m.len(), m.modified().ok()))
    }

    /// Where a surface's asset is (its `baked_path`, or the default for its type).
    fn surface_path(&self, surface: &NavMeshSurface) -> EditorResult<String> {
        if surface.baked_path.is_empty() {
            Ok(default_navmesh_path_for(
                &self.scene_path,
                surface.agent_type,
            ))
        } else {
            normalize_path(&surface.baked_path).map_err(|e| invalid(e.to_string()))
        }
    }

    /// The surfaces to work on: every one (one per agent type), or the one of
    /// `agent_type`.
    fn nav_surfaces(
        &self,
        agent_type: Option<u32>,
    ) -> EditorResult<Vec<(EntityId, NavMeshSurface)>> {
        let all = surface_entities(&self.world);
        if all.is_empty() {
            return Err(invalid(
                "the scene has no nav_mesh_surface: add one to an entity (component.set with \
                 component \"nav_mesh_surface\") to define the navmesh's settings",
            ));
        }
        match agent_type {
            None => Ok(all),
            Some(t) => {
                let types: Vec<String> =
                    all.iter().map(|(_, s)| s.agent_type.to_string()).collect();
                let one: Vec<_> = all.into_iter().filter(|(_, s)| s.agent_type == t).collect();
                if one.is_empty() {
                    return Err(invalid(format!(
                        "no nav_mesh_surface has agent_type {t} (agent types: {})",
                        types.join(", ")
                    )));
                }
                Ok(one)
            }
        }
    }

    /// Bakes the edited scene's navmeshes and saves them as project assets: every surface
    /// (one per agent type, default first), or only the one of `agent_type`. `overrides`
    /// is a JSON object of `nav_mesh_surface` fields used for this bake only (e.g.
    /// `{"cell_size": 0.1}`); unknown fields are rejected. New asset paths are recorded
    /// in the surfaces as one undoable edit.
    pub fn nav_bake(
        &mut self,
        agent_type: Option<u32>,
        overrides: Option<&Value>,
    ) -> EditorResult<Vec<NavBakeReport>> {
        let surfaces = self.nav_surfaces(agent_type)?;
        // Validate everything before writing anything.
        let mut jobs = Vec::with_capacity(surfaces.len());
        let mut paths: BTreeMap<String, u32> = BTreeMap::new();
        for (id, stored) in surfaces {
            let surface = apply_overrides(&stored, overrides)?;
            let path = self.surface_path(&surface)?;
            if !path.ends_with(".navmesh") {
                return Err(invalid(format!(
                    "baked_path `{path}` must end with .navmesh"
                )));
            }
            if let Some(other) = paths.insert(path.clone(), surface.agent_type) {
                return Err(invalid(format!(
                    "the surfaces of agent types {other} and {} both bake into `{path}`: give them different baked_path values",
                    surface.agent_type
                )));
            }
            jobs.push((id, stored, surface, path));
        }
        let mut reports = Vec::with_capacity(jobs.len());
        let mut new_paths: Vec<(EntityId, String)> = Vec::new();
        for (id, stored, surface, path) in jobs {
            reports.push(self.bake_surface(id, &surface, &path)?);
            if stored.baked_path != path {
                new_paths.push((id, path));
            }
        }
        if !new_paths.is_empty() {
            if self.play.is_some() {
                // `edit` targets the running game in play mode; the paths belong to the
                // edited scene (play mode keeps no undo history).
                for (id, path) in &new_paths {
                    if let Some(mut s) = self.world.get_mut::<NavMeshSurface>(*id) {
                        s.baked_path = path.clone();
                    }
                }
                self.mark_dirty();
            } else {
                self.edit("Bake navmesh", move |w, _| {
                    for (id, path) in &new_paths {
                        if let Some(mut s) = w.get_mut::<NavMeshSurface>(*id) {
                            s.baked_path = path.clone();
                        }
                    }
                    Ok(())
                })?;
            }
        }
        Ok(reports)
    }

    /// Sets the bake box of every surface (or only `agent_type`'s) to cover the scene's
    /// static geometry ("Fit to Scene"): the half extents around the surface's entity that
    /// contain every vertex the bake would read, plus room for an agent to stand on the
    /// highest surface, rounded up to half metres. One undo step. Returns each surface
    /// with its new bounds.
    ///
    /// # Errors
    /// Play mode, no surface (of that type), or no static geometry to fit.
    pub fn nav_fit_bounds(
        &mut self,
        agent_type: Option<u32>,
    ) -> EditorResult<Vec<(EntityId, Vec3)>> {
        if self.is_playing() {
            return Err(invalid("stop play mode to change the navmesh bounds"));
        }
        let provider = AssetMeshProvider::new(self.assets.clone() as Arc<dyn AssetSource>);
        let mut fitted = Vec::new();
        for (id, surface) in self.nav_surfaces(agent_type)? {
            let geo = collect_geometry(&self.world, &provider, &surface).geometry;
            let to_local = self.world.compute_global_transform(id).0.inverse();
            let mut lo = Vec3::splat(f32::INFINITY);
            let mut hi = Vec3::splat(f32::NEG_INFINITY);
            for v in &geo.vertices {
                let p = to_local.transform_point3(*v);
                if p.is_finite() {
                    lo = lo.min(p);
                    hi = hi.max(p);
                }
            }
            if !lo.is_finite() || !hi.is_finite() {
                return Err(invalid(format!(
                    "no static geometry to fit the navmesh of agent type {} to: add colliders or meshes to the scene",
                    surface.agent_type
                )));
            }
            hi.y += surface.agent_height.max(0.0);
            // The box is centred on the surface's entity. A surface on an entity of its
            // own (no parent, children, mesh or collider: a pure volume, like Unity's
            // NavMeshSurface centre) moves to the middle of the geometry, so the box is
            // no larger than the level; otherwise the box grows around the entity.
            let movable = self.world.parent(id).is_none()
                && self.world.children(id).is_empty()
                && !self.world.has::<ember_runtime::core::Collider>(id)
                && !self.world.has::<ember_runtime::core::MeshRenderer>(id);
            let (centre, lo, hi) = if movable {
                let c = (lo + hi) / 2.0;
                (Some(c), lo - c, hi - c)
            } else {
                (None, lo, hi)
            };
            let margin = Vec3::new(0.5, 0.25, 0.5);
            let half = (lo.abs().max(hi.abs()) + margin).max(Vec3::splat(0.5));
            let half = (half * 2.0).ceil() / 2.0;
            let moved = centre.map(|c| {
                let world = self
                    .world
                    .compute_global_transform(id)
                    .0
                    .transform_point3(c);
                // Whole centimetres keep the scene file tidy.
                (world * 100.0).round() / 100.0
            });
            fitted.push((id, half, moved));
        }
        let fits = fitted.clone();
        self.edit("Fit NavMesh Bounds", move |w, _| {
            for (id, half, moved) in &fits {
                if let Some(mut s) = w.get_mut::<NavMeshSurface>(*id) {
                    s.bounds = *half;
                }
                if let Some(p) = moved
                    && let Some(mut t) = w.get_mut::<ember_runtime::core::Transform>(*id)
                {
                    t.translation = *p;
                }
            }
            Ok(())
        })?;
        Ok(fitted.into_iter().map(|(id, half, _)| (id, half)).collect())
    }

    /// Bakes one surface into `path` and caches the result.
    fn bake_surface(
        &mut self,
        id: EntityId,
        surface: &NavMeshSurface,
        path: &str,
    ) -> EditorResult<NavBakeReport> {
        let start = Instant::now();
        let provider = AssetMeshProvider::new(self.assets.clone() as Arc<dyn AssetSource>);
        let bake = bake_scene(&self.world, &provider, id, surface).map_err(invalid)?;
        let t_save = Instant::now();
        let bytes = ember_navigation::encode(&bake.mesh);
        self.write_asset_bytes(path, &bytes)?;
        let save_ms = t_save.elapsed().as_secs_f64() * 1000.0;
        let links = bake.mesh.off_mesh_links().len();
        let stamp = self.file_stamp(path);
        self.navigation.cache.borrow_mut().insert(
            path.to_string(),
            CachedMesh {
                stamp,
                links: off_mesh_links(&self.world),
                mesh: Arc::new(bake.mesh),
            },
        );
        let report = NavBakeReport {
            agent_type: surface.agent_type,
            surface: id.0,
            path: path.to_string(),
            bytes: bytes.len(),
            polys: bake.stats.polys,
            tiles: bake.stats.tiles,
            grid_tiles: bake.stats.grid_tiles,
            verts: bake.stats.verts,
            detail_tris: bake.stats.detail_tris,
            input_triangles: bake.stats.input_triangles,
            entities: bake.entities,
            links,
            collect_ms: bake.collect_ms,
            bake_ms: bake.stats.millis,
            save_ms,
            total_ms: start.elapsed().as_secs_f64() * 1000.0,
            warnings: bake.warnings,
        };
        for w in &report.warnings {
            self.log.warn("navigation", w.clone());
        }
        self.log.info(
            "navigation",
            format!(
                "baked {path} (agent type {}): {} polygons in {} tiles from {} entities in {:.1} ms",
                report.agent_type, report.polys, report.tiles, report.entities, report.total_ms
            ),
        );
        Ok(report)
    }

    /// The agent type the editor shows by default: the lowest one with a surface (0
    /// without surfaces).
    pub fn nav_default_agent_type(&self) -> u32 {
        surface_entity(&self.world).map_or(0, |(_, s)| s.agent_type)
    }

    /// Runs `f` on the default navmesh the editor shows (see
    /// [`EditorCore::with_nav_mesh_for`]).
    pub fn with_nav_mesh<R>(&self, f: impl FnOnce(&NavMesh) -> R) -> Option<R> {
        self.with_nav_mesh_for(None, f)
    }

    /// Runs `f` on the navmesh agents of `agent_type` use (`None`: the default one): the
    /// running game's in play mode, else the edited scene's baked asset of that type's
    /// surface (the default surface's when the type has none; cached until the file
    /// changes). `None` without one.
    pub fn with_nav_mesh_for<R>(
        &self,
        agent_type: Option<u32>,
        f: impl FnOnce(&NavMesh) -> R,
    ) -> Option<R> {
        if let Some(play) = &self.play {
            let nav = &play.sim.state.navigation;
            return match agent_type {
                Some(t) => nav.agent_mesh(t).map(f),
                None => nav.mesh().map(f),
            };
        }
        self.edit_mode_mesh(agent_type).map(|m| f(&m))
    }

    /// The surface of `agent_type` (`None` or a type without one: the default surface).
    fn surface_of(&self, agent_type: Option<u32>) -> Option<(EntityId, NavMeshSurface)> {
        let all = surface_entities(&self.world);
        agent_type
            .and_then(|t| all.iter().find(|(_, s)| s.agent_type == t).cloned())
            .or_else(|| all.into_iter().next())
    }

    fn edit_mode_mesh(&self, agent_type: Option<u32>) -> Option<Arc<NavMesh>> {
        let (_, surface) = self.surface_of(agent_type)?;
        let path = self.surface_path(&surface).ok()?;
        self.cached_mesh(&surface, &path)
    }

    fn cached_mesh(&self, surface: &NavMeshSurface, path: &str) -> Option<Arc<NavMesh>> {
        let stamp = self.file_stamp(path);
        let links = off_mesh_links(&self.world);
        let mut cache = self.navigation.cache.borrow_mut();
        if let Some(c) = cache.get_mut(path)
            && c.stamp == stamp
            && stamp.1.is_some()
            && c.mesh.agent_type() == surface.agent_type
        {
            if c.links != links {
                // A link was added, moved or edited: re-attach the links (this bumps the
                // mesh version, so the overlay and debug queries follow).
                let mut mesh = (*c.mesh).clone();
                mesh.set_off_mesh_links(links.clone());
                c.mesh = Arc::new(mesh);
                c.links = links;
            }
            return Some(c.mesh.clone());
        }
        if !self.assets.exists(path) {
            cache.remove(path);
            return None;
        }
        let loaded = NavMeshSurface {
            baked_path: path.to_string(),
            ..surface.clone()
        };
        let Ok(mut mesh) = load_surface_navmesh(self.assets.as_ref(), &loaded) else {
            cache.remove(path);
            return None;
        };
        mesh.set_off_mesh_links(links.clone());
        let mesh = Arc::new(mesh);
        // Keep the cache to the scene's current assets.
        let live: Vec<String> = surface_entities(&self.world)
            .iter()
            .filter_map(|(_, s)| self.surface_path(s).ok())
            .collect();
        cache.retain(|p, _| live.contains(p));
        cache.insert(
            path.to_string(),
            CachedMesh {
                stamp,
                links,
                mesh: mesh.clone(),
            },
        );
        Some(mesh)
    }

    /// Changes whenever the shown default navmesh changes (a rebake, a reload, a carving
    /// obstacle in play mode): `(input fingerprint, mesh version)`.
    pub fn nav_revision(&self) -> Option<(u64, u64)> {
        self.nav_revision_for(None)
    }

    /// [`EditorCore::nav_revision`] of the navmesh of `agent_type`.
    pub fn nav_revision_for(&self, agent_type: Option<u32>) -> Option<(u64, u64)> {
        self.with_nav_mesh_for(agent_type, |m| (m.fingerprint(), m.version()))
    }

    /// Navmesh status: the default surface's (or with `agent_type`, that type's) surface,
    /// settings, asset, polygons, tiles, bounds and whether the baked asset is out of
    /// date with the scene (`stale`), plus a summary of every agent type's navmesh
    /// (`agent_types`). Computing `stale` collects the scene's geometry, so call this on
    /// demand (after edits), not every frame.
    pub fn nav_info(&self, agent_type: Option<u32>) -> EditorResult<Value> {
        let all = surface_entities(&self.world);
        if all.is_empty() {
            return Ok(
                json!({"surface": null, "loaded": false, "agent_types": [], "hint": "add a nav_mesh_surface component to bake a navmesh"}),
            );
        }
        let (id, surface) = match agent_type {
            Some(_) => self.nav_surfaces(agent_type)?.remove(0),
            None => all[0].clone(),
        };
        let mut info = self.surface_info(id, &surface, true);
        let summaries: Vec<Value> = all
            .iter()
            .map(|(sid, s)| self.surface_info(*sid, s, false))
            .collect();
        if let Some(o) = info.as_object_mut() {
            o.insert("agent_types".into(), Value::Array(summaries));
            o.insert(
                "agents".into(),
                json!(
                    self.play
                        .as_ref()
                        .map(|p| p.sim.state.navigation.crowd().len())
                ),
            );
        }
        Ok(info)
    }

    /// Status of one surface's navmesh (`full`: with its settings and play status).
    fn surface_info(&self, id: EntityId, surface: &NavMeshSurface, full: bool) -> Value {
        let path = if surface.baked_path.is_empty() {
            default_navmesh_path_for(&self.scene_path, surface.agent_type)
        } else {
            surface.baked_path.clone()
        };
        let exists = self.assets.exists(&path);
        let t = Some(surface.agent_type);
        let mesh = if self.play.is_some() {
            None
        } else {
            self.edit_mode_mesh(t)
        };
        let summary = self.with_nav_mesh_for(t, |m| {
            (
                m.poly_count(),
                m.tile_count(),
                m.off_mesh_links().len(),
                m.bounds(),
            )
        });
        let stale = match (&mesh, self.play.is_some()) {
            (Some(m), false) => {
                let provider = AssetMeshProvider::new(self.assets.clone() as Arc<dyn AssetSource>);
                let geo = collect_geometry(&self.world, &provider, surface).geometry;
                let bounds = bake_bounds(&self.world, id, surface);
                Some(
                    NavMeshBuilder::new(bake_config(surface), geo, bounds)
                        .map_or(true, |b| b.fingerprint() != m.fingerprint()),
                )
            }
            _ => None,
        };
        let (polys, tiles, links, bounds) = summary.unwrap_or((0, 0, 0, None));
        let mut v = json!({
            "agent_type": surface.agent_type,
            "surface": id.0,
            "baked_path": path,
            "asset_exists": exists,
            "loaded": summary.is_some(),
            "polys": polys,
            "tiles": tiles,
            "stale": stale,
        });
        if full && let Some(o) = v.as_object_mut() {
            let play = self.play.as_ref().map(|p| &p.sim.state.navigation);
            let status = play.map(|n| {
                n.layers()
                    .iter()
                    .find(|l| l.agent_type() == surface.agent_type)
                    .map_or_else(|| n.status().to_string(), |l| l.status().to_string())
            });
            o.insert(
                "source".into(),
                json!(if self.play.is_some() { "play" } else { "asset" }),
            );
            o.insert("status".into(), json!(status));
            o.insert("links".into(), json!(links));
            o.insert(
                "bounds".into(),
                json!(bounds.map(|b| json!({"min": b.min.to_array(), "max": b.max.to_array()}))),
            );
            o.insert("bake_at_runtime".into(), json!(surface.bake_at_runtime));
            o.insert(
                "settings".into(),
                serde_json::to_value(surface).unwrap_or(Value::Null),
            );
        }
        v
    }

    /// Deletes the baked assets of every surface, or of the one of `agent_type` (keeping
    /// the surfaces and their settings). Returns the first one's `{path, deleted}` and
    /// every one's in `cleared`.
    pub fn nav_clear(&mut self, agent_type: Option<u32>) -> EditorResult<Value> {
        let surfaces = self.nav_surfaces(agent_type)?;
        let mut cleared = Vec::new();
        for (_, surface) in &surfaces {
            let path = self.surface_path(surface)?;
            let existed = self.assets.exists(&path);
            if existed {
                self.delete_asset(&path)?;
            }
            self.navigation.cache.borrow_mut().remove(&path);
            cleared
                .push(json!({"agent_type": surface.agent_type, "path": path, "deleted": existed}));
        }
        let first = cleared.first().cloned().unwrap_or(Value::Null);
        Ok(json!({
            "path": first["path"],
            "deleted": first["deleted"],
            "cleared": cleared,
        }))
    }

    /// A debug path query on the editor's navmesh (see [`EditorCore::with_nav_mesh_for`]).
    /// With `agent`, that entity's `nav_agent` area mask and agent type are used;
    /// `agent_type` picks the mesh explicitly (default: the agent's, else the default
    /// mesh). Jump links count at their arc length.
    pub fn nav_path(
        &self,
        from: Vec3,
        to: Vec3,
        agent: Option<EntityId>,
        agent_type: Option<u32>,
    ) -> EditorResult<Value> {
        if !from.is_finite() || !to.is_finite() {
            return Err(invalid("`from` and `to` must be finite"));
        }
        let (mask, own_type) = match agent {
            Some(a) => self
                .active_world()
                .get::<NavAgent>(a)
                .map(|c| (c.area_mask, Some(c.agent_type)))
                .ok_or_else(|| invalid(format!("entity {a} has no nav_agent")))?,
            None => (ember_navigation::ALL_AREAS, None),
        };
        let agent_type = agent_type.or(own_type);
        let path = self
            .with_nav_mesh_for(agent_type, |mesh| {
                let mut filter = QueryFilter::for_mesh(mesh);
                filter.include = mask;
                NavQuery::default()
                    .find_path(mesh, from, to, QUERY_EXTENTS, &filter)
                    .map(|p| (p.length_on(mesh), mesh.agent_type(), p))
            })
            .ok_or_else(|| EditorError::State("no navigation mesh yet: bake one first".into()))?;
        Ok(match path {
            Some((length, mesh_type, p)) => json!({
                "found": true,
                "agent_type": mesh_type,
                "partial": p.partial,
                "length": length,
                "points": p.points.iter().map(|c| c.pos.to_array()).collect::<Vec<_>>(),
                "kinds": p.points.iter().map(|c| format!("{:?}", c.kind)).collect::<Vec<_>>(),
                "polygons": p.corridor.len(),
            }),
            None => {
                json!({"found": false, "partial": false, "length": 0.0, "points": [], "kinds": [], "polygons": 0})
            }
        })
    }

    /// World-space debug geometry of the editor's default navmesh (see
    /// [`EditorCore::nav_debug_geometry_for`]).
    pub fn nav_debug_geometry(&self) -> Option<NavDebugGeometry> {
        self.nav_debug_geometry_for(None)
    }

    /// World-space debug geometry of the navmesh of `agent_type` (`None`: the default one):
    /// polygon outlines, tile borders, links (jump arcs as arcs) and obstacles as lines,
    /// detail triangles colored by area, for the viewport overlay. `None` without a
    /// navmesh. It is rebuilt on every call: cache it keyed on
    /// [`EditorCore::nav_revision_for`] (and rebuild each frame in play mode, where
    /// obstacles move).
    pub fn nav_debug_geometry_for(&self, agent_type: Option<u32>) -> Option<NavDebugGeometry> {
        let world = self.active_world();
        self.with_nav_mesh_for(agent_type, |mesh| debug_geometry(mesh, Some(world)))
    }
}

/// A surface with `overrides` (an object of `nav_mesh_surface` fields) applied.
fn apply_overrides(
    stored: &NavMeshSurface,
    overrides: Option<&Value>,
) -> EditorResult<NavMeshSurface> {
    let Some(o) = overrides else {
        return Ok(stored.clone());
    };
    let patch = o
        .as_object()
        .ok_or_else(|| invalid("`settings` must be an object of nav_mesh_surface fields"))?;
    let mut json = serde_json::to_value(stored).map_err(|e| invalid(e.to_string()))?;
    let fields = json
        .as_object_mut()
        .ok_or_else(|| invalid("surface is not an object"))?;
    for (k, v) in patch {
        if k == "agent_type" {
            return Err(invalid(
                "`agent_type` cannot be overridden: pass it as the bake's agent_type",
            ));
        }
        if !fields.contains_key(k) {
            let names: Vec<&str> = fields.keys().map(String::as_str).collect();
            return Err(invalid(format!(
                "unknown nav_mesh_surface field `{k}` (fields: {})",
                names.join(", ")
            )));
        }
        fields.insert(k.clone(), v.clone());
    }
    serde_json::from_value(json).map_err(|e| invalid(format!("invalid settings: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_paths_follow_the_scene_name() {
        assert_eq!(
            default_navmesh_path("scenes/main.scene.ron"),
            "navmesh/main.navmesh"
        );
        assert_eq!(
            default_navmesh_path("level2.scene.ron"),
            "navmesh/level2.navmesh"
        );
        assert_eq!(default_navmesh_path(""), "navmesh/scene.navmesh");
        assert_eq!(
            default_navmesh_path_for("scenes/main.scene.ron", 2),
            "navmesh/main.agent2.navmesh"
        );
    }

    #[test]
    fn overrides_are_checked() {
        let s = NavMeshSurface::default();
        let o = apply_overrides(&s, Some(&json!({"cell_size": 0.1}))).unwrap();
        assert_eq!(o.cell_size, 0.1);
        assert!(apply_overrides(&s, Some(&json!({"bogus": 1}))).is_err());
        assert!(apply_overrides(&s, Some(&json!({"agent_type": 3}))).is_err());
        assert!(apply_overrides(&s, Some(&json!([1]))).is_err());
        assert_eq!(apply_overrides(&s, None).unwrap(), s);
    }
}

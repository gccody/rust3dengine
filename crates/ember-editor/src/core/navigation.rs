//! Editor-side navigation: baking the scene's navmesh into a project asset, inspecting
//! it, debug path queries without play mode, and the debug geometry the viewport draws.
//!
//! A bake reads the *edited* scene (also during play mode, so authors can rebake while
//! testing), writes `<baked_path>` (default `navmesh/<scene>.navmesh`) atomically through
//! the asset writer, and records the path in the surface component as an undoable edit.
//! The loaded mesh is cached and reloaded when the asset file changes on disk; the
//! scene's off-mesh links are re-applied when they change (they are not baked into the
//! asset), so a moved link shows at once. In play
//! mode, queries and the debug view use the running game's navmesh instead, so carving
//! obstacles and links show live.

use std::cell::RefCell;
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
    debug_geometry, load_navmesh, off_mesh_links, surface_entity,
};
use ember_runtime::physics_meshes::AssetMeshProvider;
use serde::Serialize;
use serde_json::{Value, json};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// File identity used to invalidate the cached mesh.
type Stamp = (u64, Option<SystemTime>);

/// Cached navmesh of the edited scene.
#[derive(Debug, Default)]
pub(crate) struct NavEditorState {
    cache: RefCell<Option<CachedMesh>>,
}

/// The loaded asset, the file it came from and the scene links applied to it.
#[derive(Debug)]
struct CachedMesh {
    path: String,
    stamp: Stamp,
    /// The scene's links as collected (before the mesh drops invalid ones), so an unchanged
    /// scene is recognised without touching the mesh.
    links: Vec<OffMeshLink>,
    mesh: Arc<NavMesh>,
}

/// What `nav.bake` did.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NavBakeReport {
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

/// Default asset path for a scene's navmesh: `navmesh/<scene file stem>.navmesh`.
pub fn default_navmesh_path(scene_path: &str) -> String {
    let file = scene_path.rsplit('/').next().unwrap_or(scene_path);
    let stem = file
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("scene");
    format!("navmesh/{stem}.navmesh")
}

impl EditorCore {
    fn file_stamp(&self, path: &str) -> Stamp {
        self.assets
            .full_path(path)
            .ok()
            .and_then(|p| std::fs::metadata(p).ok())
            .map_or((0, None), |m| (m.len(), m.modified().ok()))
    }

    /// The edited scene's surface (lowest-id entity with a `nav_mesh_surface`).
    fn nav_surface(&self) -> EditorResult<(EntityId, NavMeshSurface)> {
        surface_entity(&self.world).ok_or_else(|| {
            invalid(
                "the scene has no nav_mesh_surface: add one to an entity (component.set with \
                 component \"nav_mesh_surface\") to define the navmesh's settings",
            )
        })
    }

    /// Bakes the edited scene's navmesh and saves it as a project asset. `overrides` is a
    /// JSON object of `nav_mesh_surface` fields used for this bake only (e.g.
    /// `{"cell_size": 0.1}`); unknown fields are rejected.
    pub fn nav_bake(&mut self, overrides: Option<&Value>) -> EditorResult<NavBakeReport> {
        let start = Instant::now();
        let (id, stored) = self.nav_surface()?;
        let mut surface = stored.clone();
        if let Some(o) = overrides {
            let patch = o.as_object().ok_or_else(|| {
                invalid("`settings` must be an object of nav_mesh_surface fields")
            })?;
            let mut json = serde_json::to_value(&surface).map_err(|e| invalid(e.to_string()))?;
            let fields = json
                .as_object_mut()
                .ok_or_else(|| invalid("surface is not an object"))?;
            for (k, v) in patch {
                if !fields.contains_key(k) {
                    let names: Vec<&String> = fields.keys().collect();
                    return Err(invalid(format!(
                        "unknown nav_mesh_surface field `{k}` (fields: {})",
                        names
                            .iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
                fields.insert(k.clone(), v.clone());
            }
            surface = serde_json::from_value(json)
                .map_err(|e| invalid(format!("invalid settings: {e}")))?;
        }
        let path = if surface.baked_path.is_empty() {
            default_navmesh_path(&self.scene_path)
        } else {
            normalize_path(&surface.baked_path).map_err(|e| invalid(e.to_string()))?
        };
        if !path.ends_with(".navmesh") {
            return Err(invalid(format!(
                "baked_path `{path}` must end with .navmesh"
            )));
        }
        let provider = AssetMeshProvider::new(self.assets.clone() as Arc<dyn AssetSource>);
        let bake = bake_scene(&self.world, &provider, id, &surface).map_err(invalid)?;
        let t_save = Instant::now();
        let bytes = ember_navigation::encode(&bake.mesh);
        self.write_asset_bytes(&path, &bytes)?;
        let save_ms = t_save.elapsed().as_secs_f64() * 1000.0;
        if stored.baked_path != path {
            if self.play.is_some() {
                // `edit` targets the running game in play mode; the path belongs to the
                // edited scene (play mode keeps no undo history).
                if let Some(mut s) = self.world.get_mut::<NavMeshSurface>(id) {
                    s.baked_path = path.clone();
                }
                self.mark_dirty();
            } else {
                let p = path.clone();
                self.edit("Bake navmesh", move |w, _| {
                    if let Some(mut s) = w.get_mut::<NavMeshSurface>(id) {
                        s.baked_path = p;
                    }
                    Ok(())
                })?;
            }
        }
        let links = bake.mesh.off_mesh_links().len();
        *self.navigation.cache.borrow_mut() = Some(CachedMesh {
            path: path.clone(),
            stamp: self.file_stamp(&path),
            links: off_mesh_links(&self.world),
            mesh: Arc::new(bake.mesh),
        });
        let report = NavBakeReport {
            surface: id.0,
            path: path.clone(),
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
                "baked {path}: {} polygons in {} tiles from {} entities in {:.1} ms",
                report.polys, report.tiles, report.entities, report.total_ms
            ),
        );
        Ok(report)
    }

    /// Runs `f` on the navmesh the editor shows: the running game's in play mode, else
    /// the edited scene's baked asset (cached until the file changes). `None` without one.
    pub fn with_nav_mesh<R>(&self, f: impl FnOnce(&NavMesh) -> R) -> Option<R> {
        if let Some(play) = &self.play {
            return play.sim.state.navigation.mesh().map(f);
        }
        self.edit_mode_mesh().map(|m| f(&m))
    }

    fn edit_mode_mesh(&self) -> Option<Arc<NavMesh>> {
        let (_, surface) = surface_entity(&self.world)?;
        let path = if surface.baked_path.is_empty() {
            default_navmesh_path(&self.scene_path)
        } else {
            normalize_path(&surface.baked_path).ok()?
        };
        let stamp = self.file_stamp(&path);
        let links = off_mesh_links(&self.world);
        let mut cache = self.navigation.cache.borrow_mut();
        if let Some(c) = cache.as_mut()
            && c.path == path
            && c.stamp == stamp
            && stamp.1.is_some()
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
        if !self.assets.exists(&path) {
            return None;
        }
        let mut mesh = load_navmesh(self.assets.as_ref(), &path).ok()?;
        mesh.set_off_mesh_links(links.clone());
        let mesh = Arc::new(mesh);
        *cache = Some(CachedMesh {
            path,
            stamp,
            links,
            mesh: mesh.clone(),
        });
        Some(mesh)
    }

    /// Changes whenever the shown navmesh changes (a rebake, a reload, a carving
    /// obstacle in play mode): `(input fingerprint, mesh version)`.
    pub fn nav_revision(&self) -> Option<(u64, u64)> {
        self.with_nav_mesh(|m| (m.fingerprint(), m.version()))
    }

    /// Navmesh status: surface, settings, asset, polygons, tiles, bounds and whether the
    /// baked asset is out of date with the scene (`stale`). Computing `stale` collects
    /// the scene's geometry, so call this on demand (after edits), not every frame.
    pub fn nav_info(&self) -> EditorResult<Value> {
        let Some((id, surface)) = surface_entity(&self.world) else {
            return Ok(
                json!({"surface": null, "loaded": false, "hint": "add a nav_mesh_surface component to bake a navmesh"}),
            );
        };
        let path = if surface.baked_path.is_empty() {
            default_navmesh_path(&self.scene_path)
        } else {
            surface.baked_path.clone()
        };
        let exists = self.assets.exists(&path);
        let mesh = if self.play.is_some() {
            None
        } else {
            self.edit_mode_mesh()
        };
        let summary = self.with_nav_mesh(|m| {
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
                let geo = collect_geometry(&self.world, &provider, &surface).geometry;
                let bounds = bake_bounds(&self.world, id, &surface);
                Some(
                    NavMeshBuilder::new(bake_config(&surface), geo, bounds)
                        .map_or(true, |b| b.fingerprint() != m.fingerprint()),
                )
            }
            _ => None,
        };
        let (polys, tiles, links, bounds) = summary.unwrap_or((0, 0, 0, None));
        Ok(json!({
            "surface": id.0,
            "baked_path": path,
            "asset_exists": exists,
            "loaded": summary.is_some(),
            "source": if self.play.is_some() { "play" } else { "asset" },
            "status": self.play.as_ref().map(|p| p.sim.state.navigation.status().to_string()),
            "polys": polys,
            "tiles": tiles,
            "links": links,
            "bounds": bounds.map(|b| json!({"min": b.min.to_array(), "max": b.max.to_array()})),
            "stale": stale,
            "bake_at_runtime": surface.bake_at_runtime,
            "settings": serde_json::to_value(&surface).unwrap_or(Value::Null),
            "agents": self.play.as_ref().map(|p| p.sim.state.navigation.crowd().len()),
        }))
    }

    /// Deletes the baked asset (keeping the surface and its settings).
    pub fn nav_clear(&mut self) -> EditorResult<Value> {
        let (_, surface) = self.nav_surface()?;
        let path = if surface.baked_path.is_empty() {
            default_navmesh_path(&self.scene_path)
        } else {
            normalize_path(&surface.baked_path).map_err(|e| invalid(e.to_string()))?
        };
        let existed = self.assets.exists(&path);
        if existed {
            self.delete_asset(&path)?;
        }
        *self.navigation.cache.borrow_mut() = None;
        Ok(json!({"path": path, "deleted": existed}))
    }

    /// A debug path query on the editor's navmesh (see [`EditorCore::nav_mesh`]). With
    /// `agent`, that entity's `nav_agent` area mask is used.
    pub fn nav_path(&self, from: Vec3, to: Vec3, agent: Option<EntityId>) -> EditorResult<Value> {
        if !from.is_finite() || !to.is_finite() {
            return Err(invalid("`from` and `to` must be finite"));
        }
        let mask = match agent {
            Some(a) => self
                .active_world()
                .get::<NavAgent>(a)
                .map(|c| c.area_mask)
                .ok_or_else(|| invalid(format!("entity {a} has no nav_agent")))?,
            None => ember_navigation::ALL_AREAS,
        };
        let path = self
            .with_nav_mesh(|mesh| {
                let mut filter = QueryFilter::for_mesh(mesh);
                filter.include = mask;
                NavQuery::default().find_path(mesh, from, to, QUERY_EXTENTS, &filter)
            })
            .ok_or_else(|| EditorError::State("no navigation mesh yet: bake one first".into()))?;
        Ok(match path {
            Some(p) => json!({
                "found": true,
                "partial": p.partial,
                "length": p.length(),
                "points": p.points.iter().map(|c| c.pos.to_array()).collect::<Vec<_>>(),
                "kinds": p.points.iter().map(|c| format!("{:?}", c.kind)).collect::<Vec<_>>(),
                "polygons": p.corridor.len(),
            }),
            None => {
                json!({"found": false, "partial": false, "length": 0.0, "points": [], "kinds": [], "polygons": 0})
            }
        })
    }

    /// World-space debug geometry of the editor's navmesh (polygon outlines, tile
    /// borders, links and obstacles as lines; detail triangles colored by area) for the
    /// viewport overlay. `None` without a navmesh. It is rebuilt on every call: cache it
    /// keyed on [`EditorCore::nav_revision`] (and rebuild each frame in play mode, where
    /// obstacles move).
    pub fn nav_debug_geometry(&self) -> Option<NavDebugGeometry> {
        let world = self.active_world();
        self.with_nav_mesh(|mesh| debug_geometry(mesh, Some(world)))
    }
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
    }
}

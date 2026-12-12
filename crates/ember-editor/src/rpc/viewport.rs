//! JSON-RPC methods for the scene view: the editor camera (axis and
//! orthographic views, framing, saved views), the grid height, box
//! selection, grid-snapped placement, selection bounds and measuring.
//! They call the same [`crate::core::viewport`] functions as the viewport
//! tools (Alt+J/H/K views, Ctrl+1..9 bookmarks, the placement palette, the
//! ruler), so automation clients see and build what a designer would.
//! Kept in their own table like [`super::level`]; `rpc.methods` and
//! `docs/rpc.md` list it.

use ember_runtime::core::EntityId;
use ember_runtime::core::glam::{Vec2, Vec3};
use serde_json::{Value, json};

use super::methods::{
    MethodDoc, finite_param, from_editor, id_list, opt_bool, opt_id, param, vec3_param,
};
use super::server::RpcError;
use crate::camera::{AxisView, CameraBookmark, EditorCamera};
use crate::core::placement::{Nest, nest_for};
use crate::core::viewport::{BOOKMARK_SLOTS, box_select_targets, measure};
use crate::core::{EditorCore, SurfaceHit};

/// The scene-view methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "camera.get",
        params: "",
        doc: "The editor camera: {focus, yaw_degrees, pitch_degrees, distance, fov_degrees, ortho, ortho_half_height, view (\"Top\", \"Front\", ..., \"Perspective\" or \"Orthographic\"), position}.",
    },
    MethodDoc {
        name: "camera.set",
        params: "focus?: [x,y,z], yaw_degrees?: float, pitch_degrees?: float (-90..=90), distance?: float (0.05..=5000), fov_degrees?: float (20..=120), ortho?: bool",
        doc: "Move the editor camera (only the given fields change; the distance is also the orthographic zoom). Returns camera.get.",
    },
    MethodDoc {
        name: "camera.view",
        params: "view: \"top\"|\"bottom\"|\"front\"|\"back\"|\"right\"|\"left\"|\"perspective\", ortho?: bool (true for axis views)",
        doc: "Look at the focus from an axis side (orthographic unless `ortho: false`) like Alt+J/H/K in the scene view, or `perspective` to return to a perspective projection keeping the angle. Returns camera.get.",
    },
    MethodDoc {
        name: "camera.frame",
        params: "ids?: [int] (default: the selection; with nothing selected, the whole scene)",
        doc: "Frame the objects (the meshes of their whole subtrees, or their origins) like F in the scene view; with no ids and nothing selected, every active top-level object with visible geometry (like F with nothing selected). A level perspective view tilts down to look at them from above, keeping its heading; other views keep their angle. Fails for an empty scene. Returns camera.get.",
    },
    MethodDoc {
        name: "camera.bookmark_save",
        params: "slot: int (1..=9)",
        doc: "Save the current editor view in a bookmark slot (Ctrl+1..9 in the scene view). Saved per project in .ember/viewport.ron. Returns the bookmark {focus, yaw, pitch, distance, ortho}.",
    },
    MethodDoc {
        name: "camera.bookmark_restore",
        params: "slot: int (1..=9)",
        doc: "Move the editor camera to a saved view (1..9 in the scene view). Fails for an empty slot. Returns camera.get.",
    },
    MethodDoc {
        name: "camera.bookmark_clear",
        params: "slot: int (1..=9)",
        doc: "Forget a saved view. Returns {cleared: bool}.",
    },
    MethodDoc {
        name: "camera.bookmarks",
        params: "",
        doc: "Every bookmark slot: {bookmarks: [null | {slot, focus, yaw, pitch, distance, ortho}]} (index 0 is slot 1).",
    },
    MethodDoc {
        name: "camera.layout",
        params: "layout?: \"single\"|\"quad\", pane?: int (0..=3)",
        doc: "The scene view's layout: one view, or four panes (0 perspective, 1 Top, 2 Front, 3 Side, each with a camera of its own; Ctrl+Alt+Q in the scene view). `pane` makes a pane active: its camera is the one camera.* methods, framing and saved views act on, and the single layout shows it. Returns {layout, active, panes: [camera.get of each pane]} (panes is empty until the quad layout was first opened).",
    },
    MethodDoc {
        name: "viewport.grid",
        params: "height?: float (±10000)",
        doc: "Get or set the height of the editor grid, which is also the plane objects are placed on when nothing is under the cursor. Saved per project. Returns {height}.",
    },
    MethodDoc {
        name: "viewport.show_flags",
        params: "flags?: {game_camera_post?, depth_of_field?, post_processing?, fog?, ambient_occlusion?, reflections?, screen_space_gi?, baked_gi?: bool}, reset?: bool",
        doc: "Get or change what the scene view (and render.screenshot with camera \"editor\") renders: the primary game camera's exposure and grading (on) and depth of field (off), and switches that take post-processing, fog, ambient occlusion, screen-space reflections, screen-space GI or the baked GI of irradiance volumes out of the edit view only (all on). `reset` goes back to the game's view first. Saved per project. Returns {flags, differences: [labels of switches that differ from the game's view]}.",
    },
    MethodDoc {
        name: "viewport.local_view",
        params: "ids?: [int], leave?: bool",
        doc: "Local view (Shift+H in the scene view): only the given entities and everything under them are drawn and can be picked or box-selected in the scene view and in render.screenshot with camera \"editor\", for lighting or modelling one prop. View state only: the scene is unchanged, nothing is saved or undone. `ids` isolates them (replacing a local view already on), `leave` ends it and puts the editor camera back; neither: the current state. Playing, opening another scene or deleting everything isolated ends it. Returns {on, ids: [isolated], shown: count drawn}.",
    },
    MethodDoc {
        name: "selection.box",
        params: "min: [x,y], max: [x,y] (viewport pixels), viewport: [w,h], additive?: bool",
        doc: "Box selection through the editor camera: selects every visible object whose origin projects into the rectangle, as a click would given the current selection (an imported model, blockout piece or level folder is selected as a whole only when all of its visible parts are inside; with a group selected the box drills one level into it). `additive` keeps the current selection. Returns selection.get.",
    },
    MethodDoc {
        name: "level.placement_point",
        params: "origin: [x,y,z], direction: [x,y,z], snap?: float (grid step), exclude?: [int]",
        doc: "Where the placement palette would put something along the ray: the nearest visible mesh surface, else the grid plane, else 10 m along the ray; `snap` rounds the point to the grid within the surface (the height on a floor is kept). Returns {entity, point, normal, distance}.",
    },
    MethodDoc {
        name: "level.place_prefab",
        params: "path: string, origin: [x,y,z], direction: [x,y,z], snap?: float, yaw_degrees?: float (0), beside?: int",
        doc: "Placement palette for prefabs: instantiate a linked prefab with its lowest point resting on level.placement_point, turned `yaw_degrees` about +Y from the prefab's own (world-aligned) orientation, uniquely named (`Crate (2)`). With `beside`, it goes where the Place bar puts pieces while that entity is selected: into it when it is a plain group, else right after it among its siblings; otherwise into the active folder (`entity.active_folder`) or at the end of the root list. One undo step. Returns {id, point}.",
    },
    MethodDoc {
        name: "level.bounds",
        params: "ids?: [int] (default: the selection)",
        doc: "World-space bounding box of the objects' visible meshes and descendants (objects without meshes count with their origin), as the scene view's dimension labels show it: {min, max, size, center}.",
    },
    MethodDoc {
        name: "level.measure",
        params: "from: [x,y,z], to: [x,y,z]",
        doc: "Distance between two points, like the scene view's ruler: {distance, horizontal, delta}.",
    },
];

fn req_vec3(p: &Value, name: &str) -> Result<Vec3, RpcError> {
    let v = vec3_param(p, name)?
        .ok_or_else(|| RpcError::invalid_params(format!("missing `{name}` ([x, y, z])")))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(RpcError::invalid_params(format!("`{name}` must be finite")))
    }
}

fn req_vec2(p: &Value, name: &str) -> Result<Vec2, RpcError> {
    let bad = || RpcError::invalid_params(format!("`{name}` must be [x, y] (finite numbers)"));
    let arr = param(p, name).and_then(Value::as_array).ok_or_else(bad)?;
    if arr.len() != 2 {
        return Err(bad());
    }
    let x = arr[0].as_f64().ok_or_else(bad)? as f32;
    let y = arr[1].as_f64().ok_or_else(bad)? as f32;
    let v = Vec2::new(x, y);
    if v.is_finite() { Ok(v) } else { Err(bad()) }
}

fn slot(p: &Value) -> Result<usize, RpcError> {
    let s = param(p, "slot")
        .and_then(Value::as_u64)
        .ok_or_else(|| RpcError::invalid_params("missing integer `slot` (1..=9)"))?;
    usize::try_from(s).map_err(|_| RpcError::invalid_params("`slot` is too large"))
}

fn ids_or_selection(core: &EditorCore, p: &Value) -> Result<Vec<EntityId>, RpcError> {
    if param(p, "ids").is_some() {
        id_list(p, "ids")
    } else {
        Ok(core.selection.ids().to_vec())
    }
}

/// The `camera.layout` result.
fn layout_json(core: &EditorCore) -> Value {
    let panes: Vec<Value> = (0..crate::core::view_panes::PANES)
        .filter_map(|i| core.pane_camera(i))
        .map(|c| camera_json(&c))
        .collect();
    let panes = if panes.len() == crate::core::view_panes::PANES {
        panes
    } else {
        Vec::new()
    };
    json!({
        "layout": if core.view_panes().quad { "quad" } else { "single" },
        "active": core.view_panes().active(),
        "panes": panes,
    })
}

/// The editor camera as JSON (`camera.get`).
pub fn camera_json(c: &EditorCamera) -> Value {
    json!({
        "focus": c.focus.to_array(),
        "yaw_degrees": c.yaw.to_degrees(),
        "pitch_degrees": c.pitch.to_degrees(),
        "distance": c.distance,
        "fov_degrees": c.fov_y_degrees,
        "ortho": c.ortho,
        "ortho_half_height": c.ortho_half_height(),
        "view": c.view_name(),
        "position": c.position().to_array(),
    })
}

fn bookmark_json(slot: usize, b: &CameraBookmark) -> Value {
    json!({
        "slot": slot,
        "focus": b.focus,
        "yaw": b.yaw,
        "pitch": b.pitch,
        "distance": b.distance,
        "ortho": b.ortho,
    })
}

fn hit_json(h: &SurfaceHit) -> Value {
    json!({
        "entity": h.entity.map(|e| e.0),
        "point": h.point.to_array(),
        "normal": h.normal.to_array(),
        "distance": h.distance,
    })
}

fn opt_snap(p: &Value) -> Result<Option<f32>, RpcError> {
    match finite_param(p, "snap")? {
        Some(s) if s <= 0.0 => Err(RpcError::invalid_params("`snap` must be positive")),
        other => Ok(other),
    }
}

/// Handles a scene-view method; `None` when `method` is not one.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "camera.get" => Ok(camera_json(&core.editor_camera)),
        "camera.set" => (|| {
            let mut c = core.editor_camera;
            if let Some(f) = vec3_param(p, "focus")? {
                if !f.is_finite() {
                    return Err(RpcError::invalid_params("`focus` must be finite"));
                }
                c.focus = f;
            }
            if let Some(y) = finite_param(p, "yaw_degrees")? {
                c.yaw = y.to_radians();
            }
            if let Some(v) = finite_param(p, "pitch_degrees")? {
                if !(-90.0..=90.0).contains(&v) {
                    return Err(RpcError::invalid_params(
                        "`pitch_degrees` must be in -90..=90",
                    ));
                }
                c.pitch = v.to_radians();
            }
            if let Some(d) = finite_param(p, "distance")? {
                if !(0.05..=5000.0).contains(&d) {
                    return Err(RpcError::invalid_params(
                        "`distance` must be in 0.05..=5000",
                    ));
                }
                c.distance = d;
            }
            if let Some(f) = finite_param(p, "fov_degrees")? {
                if !(20.0..=120.0).contains(&f) {
                    return Err(RpcError::invalid_params(
                        "`fov_degrees` must be in 20..=120",
                    ));
                }
                c.fov_y_degrees = f;
            }
            if let Some(o) = opt_bool(p, "ortho")? {
                c.ortho = o;
            }
            core.editor_camera = c;
            Ok(camera_json(&core.editor_camera))
        })(),
        "camera.view" => (|| {
            let name = param(p, "view")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing string parameter `view`"))?;
            if name.eq_ignore_ascii_case("perspective") {
                core.editor_camera.ortho = false;
            } else {
                let view = AxisView::from_name(name).ok_or_else(|| {
                    RpcError::invalid_params(format!(
                        "unknown view `{name}`; expected top, bottom, front, back, right, left or perspective"
                    ))
                })?;
                let ortho = opt_bool(p, "ortho")?.unwrap_or(true);
                core.set_axis_view(view, ortho);
            }
            Ok(camera_json(&core.editor_camera))
        })(),
        "camera.frame" => (|| {
            let ids = ids_or_selection(core, p)?;
            if ids.is_empty() {
                let (lo, hi) = core
                    .scene_bounds()
                    .ok_or_else(|| RpcError::invalid_params("nothing to frame (empty scene)"))?;
                // The GUI frames for its viewport's shape; headless, a 16:9 view.
                core.editor_camera.frame_box(lo, hi, 16.0 / 9.0);
            } else {
                let (lo, hi) = core
                    .world_bounds(&ids)
                    .ok_or_else(|| RpcError::invalid_params("none of the entities exist"))?;
                let radius = ((hi - lo).length() * 0.5).max(0.25);
                core.editor_camera.frame((lo + hi) * 0.5, radius);
            }
            Ok(camera_json(&core.editor_camera))
        })(),
        "camera.bookmark_save" => (|| {
            let s = slot(p)?;
            let b = core.save_bookmark(s).map_err(from_editor)?;
            Ok(bookmark_json(s, &b))
        })(),
        "camera.bookmark_restore" => (|| {
            let s = slot(p)?;
            core.restore_bookmark(s).map_err(from_editor)?;
            Ok(camera_json(&core.editor_camera))
        })(),
        "camera.bookmark_clear" => (|| {
            let s = slot(p)?;
            let cleared = core.clear_bookmark(s).map_err(from_editor)?;
            Ok(json!({ "cleared": cleared }))
        })(),
        "camera.bookmarks" => {
            let list: Vec<Value> = core
                .viewport_state()
                .bookmarks
                .iter()
                .enumerate()
                .map(|(i, b)| match b {
                    Some(b) => bookmark_json(i + 1, b),
                    None => Value::Null,
                })
                .collect();
            debug_assert_eq!(list.len(), BOOKMARK_SLOTS);
            Ok(json!({ "bookmarks": list }))
        }
        "camera.layout" => (|| {
            match param(p, "layout").map(|v| v.as_str()) {
                None => {}
                Some(Some("single")) => core.set_quad_view(false),
                Some(Some("quad")) => core.set_quad_view(true),
                Some(_) => {
                    return Err(RpcError::invalid_params(
                        "`layout` must be \"single\" or \"quad\"",
                    ));
                }
            }
            if let Some(v) = param(p, "pane") {
                let pane = v
                    .as_u64()
                    .ok_or_else(|| RpcError::invalid_params("`pane` must be 0..=3"))?;
                core.activate_pane(usize::try_from(pane).unwrap_or(usize::MAX))
                    .map_err(from_editor)?;
            }
            Ok(layout_json(core))
        })(),
        "viewport.grid" => (|| {
            if let Some(h) = finite_param(p, "height")? {
                core.set_grid_height(h).map_err(from_editor)?;
            } else if param(p, "height").is_some() {
                return Err(RpcError::invalid_params("`height` must be a finite number"));
            }
            Ok(json!({ "height": core.grid_height() }))
        })(),
        "viewport.local_view" => (|| {
            let leave = opt_bool(p, "leave")?.unwrap_or(false);
            if leave && param(p, "ids").is_some() {
                return Err(RpcError::invalid_params(
                    "give `ids` to isolate or `leave`, not both",
                ));
            }
            if leave {
                core.leave_local_view();
            } else if param(p, "ids").is_some() {
                let ids = id_list(p, "ids")?;
                core.enter_local_view(&ids).map_err(from_editor)?;
            }
            Ok(local_view_json(core))
        })(),
        "viewport.show_flags" => (|| {
            use crate::core::show_flags::{SHOW_FLAGS, ShowFlags};
            let mut flags = if opt_bool(p, "reset")?.unwrap_or(false) {
                ShowFlags::default()
            } else {
                core.show_flags()
            };
            if let Some(given) = param(p, "flags") {
                let Some(given) = given.as_object() else {
                    return Err(RpcError::invalid_params("`flags` must be an object"));
                };
                for (name, v) in given {
                    let flag = SHOW_FLAGS.iter().find(|f| f.name == name).ok_or_else(|| {
                        RpcError::invalid_params(format!("unknown show flag `{name}`"))
                    })?;
                    let on = v.as_bool().ok_or_else(|| {
                        RpcError::invalid_params(format!("`{name}` must be true or false"))
                    })?;
                    flag.set(&mut flags, on);
                }
            }
            core.set_show_flags(flags);
            let flags = core.show_flags();
            Ok(json!({
                "flags": serde_json::to_value(flags).map_err(|e| RpcError::app(e.to_string()))?,
                "differences": flags.differences(),
            }))
        })(),
        "selection.box" => (|| {
            let min = req_vec2(p, "min")?;
            let max = req_vec2(p, "max")?;
            let size = req_vec2(p, "viewport")?;
            if !(1.0..=16384.0).contains(&size.x) || !(1.0..=16384.0).contains(&size.y) {
                return Err(RpcError::invalid_params(
                    "`viewport` must be within 1..=16384",
                ));
            }
            let additive = opt_bool(p, "additive")?.unwrap_or(false);
            let cam = core.editor_camera.desc();
            let only = core.local_view_entities();
            let hits = box_select_targets(
                core.active_world(),
                &cam,
                size,
                min,
                max,
                core.selection.ids(),
                only.as_ref(),
            );
            if !additive {
                core.selection.clear();
            }
            for h in hits {
                core.selection.add(h);
            }
            Ok(json!({
                "id": core.selection.primary().map(|s| s.0),
                "ids": core.selection.ids().iter().map(|s| s.0).collect::<Vec<_>>(),
            }))
        })(),
        "level.placement_point" => (|| {
            let origin = req_vec3(p, "origin")?;
            let dir = req_vec3(p, "direction")?;
            let snap = opt_snap(p)?;
            let exclude = if param(p, "exclude").is_some() {
                id_list(p, "exclude")?
            } else {
                Vec::new()
            };
            let hit = core
                .placement_point(origin, dir, snap, &exclude)
                .map_err(from_editor)?;
            Ok(hit_json(&hit))
        })(),
        "level.place_prefab" => (|| {
            let path = param(p, "path")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing string parameter `path`"))?
                .to_string();
            let origin = req_vec3(p, "origin")?;
            let dir = req_vec3(p, "direction")?;
            let snap = opt_snap(p)?;
            let yaw = finite_param(p, "yaw_degrees")?.unwrap_or(0.0);
            let nest = match opt_id(p, "beside")? {
                Some(id) if !core.active_world().contains(id) => {
                    return Err(RpcError::invalid_params(format!(
                        "entity {id} does not exist"
                    )));
                }
                Some(id) => nest_for(core.active_world(), Some(id)),
                None => core.active_folder().map_or(Nest::ROOT, |f| Nest {
                    parent: Some(f),
                    index: None,
                }),
            };
            let align = match param(p, "align") {
                None | Some(Value::Null) => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| RpcError::invalid_params("`align` must be a bool"))?,
            };
            let hit = core
                .placement_point(origin, dir, snap, &[])
                .map_err(from_editor)?;
            let id = core
                .place_prefab_in(&path, hit.point, hit.normal, yaw.to_radians(), nest, align)
                .map_err(from_editor)?;
            Ok(json!({ "id": id.0, "point": hit.point.to_array() }))
        })(),
        "level.bounds" => (|| {
            let ids = ids_or_selection(core, p)?;
            let (lo, hi) = core
                .world_bounds(&ids)
                .ok_or_else(|| RpcError::invalid_params("none of the entities exist"))?;
            Ok(json!({
                "min": lo.to_array(),
                "max": hi.to_array(),
                "size": (hi - lo).to_array(),
                "center": ((lo + hi) * 0.5).to_array(),
            }))
        })(),
        "level.measure" => (|| {
            let m = measure(req_vec3(p, "from")?, req_vec3(p, "to")?);
            Ok(json!({
                "distance": m.distance,
                "horizontal": m.horizontal,
                "delta": m.delta.to_array(),
            }))
        })(),
        _ => return None,
    };
    Some(result)
}

/// `viewport.local_view`'s answer: whether a local view is on, what it isolates and how
/// many entities the view draws.
fn local_view_json(core: &EditorCore) -> Value {
    match core.local_view() {
        Some(v) => json!({
            "on": true,
            "ids": v.roots().iter().map(|id| id.0).collect::<Vec<_>>(),
            "shown": core.local_view_entities().map_or(0, |s| s.len()),
        }),
        None => json!({ "on": false, "ids": [], "shown": 0 }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    fn call(core: &mut EditorCore, method: &str, p: Value) -> Result<Value, RpcError> {
        dispatch(core, method, &p).expect("known method")
    }

    #[test]
    fn camera_views_and_bookmarks_round_trip() {
        let (_d, mut core) = project();
        let v = call(&mut core, "camera.view", json!({"view": "top"})).unwrap();
        assert_eq!(v["view"], "Top");
        assert_eq!(v["ortho"], true);
        let v = call(
            &mut core,
            "camera.view",
            json!({"view": "Front", "ortho": false}),
        )
        .unwrap();
        assert_eq!(v["view"], "Perspective");
        assert_eq!(v["ortho"], false);
        assert!(call(&mut core, "camera.view", json!({"view": "sideways"})).is_err());
        assert!(call(&mut core, "camera.view", json!({})).is_err());
        let v = call(
            &mut core,
            "camera.set",
            json!({"focus": [1, 2, 3], "distance": 20, "ortho": true, "pitch_degrees": 90, "yaw_degrees": 0}),
        )
        .unwrap();
        assert_eq!(v["view"], "Top");
        assert_eq!(v["focus"], json!([1.0, 2.0, 3.0]));
        for bad in [
            json!({"distance": 0}),
            json!({"pitch_degrees": 91}),
            json!({"fov_degrees": 5}),
            json!({"focus": [1, 2]}),
        ] {
            assert!(call(&mut core, "camera.set", bad.clone()).is_err(), "{bad}");
        }
        let b = call(&mut core, "camera.bookmark_save", json!({"slot": 2})).unwrap();
        assert_eq!(b["slot"], 2);
        call(&mut core, "camera.view", json!({"view": "perspective"})).unwrap();
        let v = call(&mut core, "camera.bookmark_restore", json!({"slot": 2})).unwrap();
        assert_eq!(v["view"], "Top");
        let list = call(&mut core, "camera.bookmarks", json!({})).unwrap();
        assert_eq!(list["bookmarks"].as_array().unwrap().len(), BOOKMARK_SLOTS);
        assert!(list["bookmarks"][0].is_null());
        assert_eq!(list["bookmarks"][1]["slot"], 2);
        assert!(call(&mut core, "camera.bookmark_restore", json!({"slot": 5})).is_err());
        assert!(call(&mut core, "camera.bookmark_save", json!({"slot": 0})).is_err());
        assert!(call(&mut core, "camera.bookmark_save", json!({})).is_err());
        let c = call(&mut core, "camera.bookmark_clear", json!({"slot": 2})).unwrap();
        assert_eq!(c["cleared"], true);
    }

    #[test]
    fn local_view_over_rpc() {
        let (_d, mut core) = project();
        let off = call(&mut core, "viewport.local_view", json!({})).unwrap();
        assert_eq!(off, json!({"on": false, "ids": [], "shown": 0}));
        let table = core.create_entity("Table", None, None).unwrap();
        core.create_entity("Cup", Some(table), None).unwrap();
        core.create_entity("Chair", None, None).unwrap();
        core.dirty = false;
        let v = call(&mut core, "viewport.local_view", json!({"ids": [table.0]})).unwrap();
        assert_eq!(v, json!({"on": true, "ids": [table.0], "shown": 2}));
        assert_eq!(
            call(&mut core, "viewport.local_view", json!({})).unwrap(),
            v
        );
        for bad in [
            json!({"ids": []}),
            json!({"ids": [999_999]}),
            json!({"ids": "all"}),
            json!({"ids": [table.0], "leave": true}),
            json!({"leave": "yes"}),
        ] {
            assert!(
                call(&mut core, "viewport.local_view", bad.clone()).is_err(),
                "{bad}"
            );
        }
        assert_eq!(
            call(&mut core, "viewport.local_view", json!({})).unwrap()["on"],
            true,
            "a refused call leaves it as it was"
        );
        let left = call(&mut core, "viewport.local_view", json!({"leave": true})).unwrap();
        assert_eq!(left["on"], false);
        assert!(!core.dirty, "view state only");
    }

    #[test]
    fn show_flags_over_rpc() {
        let (_d, mut core) = project();
        let f = call(&mut core, "viewport.show_flags", json!({})).unwrap();
        assert_eq!(f["flags"]["game_camera_post"], true);
        assert_eq!(f["differences"], json!([]));
        let f = call(
            &mut core,
            "viewport.show_flags",
            json!({"flags": {"fog": false, "baked_gi": false}}),
        )
        .unwrap();
        assert_eq!(f["flags"]["fog"], false);
        assert_eq!(f["differences"], json!(["Fog off", "Baked GI off"]));
        assert!(!core.show_flags().baked_gi);
        for bad in [
            json!({"flags": {"sparkles": false}}),
            json!({"flags": {"fog": 1}}),
            json!({"flags": []}),
        ] {
            assert!(
                call(&mut core, "viewport.show_flags", bad.clone()).is_err(),
                "{bad}"
            );
        }
        let f = call(&mut core, "viewport.show_flags", json!({"reset": true})).unwrap();
        assert_eq!(f["differences"], json!([]));
    }

    #[test]
    fn grid_box_selection_placement_and_measuring() {
        let (_d, mut core) = project();
        let g = call(&mut core, "viewport.grid", json!({"height": 1.5})).unwrap();
        assert_eq!(g["height"], 1.5);
        assert!(call(&mut core, "viewport.grid", json!({"height": "high"})).is_err());
        assert_eq!(
            call(&mut core, "viewport.grid", json!({})).unwrap()["height"],
            1.5
        );
        let hit = call(
            &mut core,
            "level.placement_point",
            json!({"origin": [0.3, 10, 0.2], "direction": [0, -1, 0], "snap": 1}),
        )
        .unwrap();
        assert_eq!(hit["point"], json!([0.0, 1.5, 0.0]));
        assert!(
            call(
                &mut core,
                "level.placement_point",
                json!({"origin": [0, 1, 0], "direction": [0, -1, 0], "snap": -1}),
            )
            .is_err()
        );
        // Box selection through the editor camera picks the scene objects.
        let all = call(
            &mut core,
            "selection.box",
            json!({"min": [0, 0], "max": [800, 600], "viewport": [800, 600]}),
        )
        .unwrap();
        let n = all["ids"].as_array().unwrap().len();
        assert!(n > 0, "the default scene has objects in view: {all}");
        assert!(
            call(
                &mut core,
                "selection.box",
                json!({"min": [0, 0], "max": [8, 6], "viewport": [0, 600]}),
            )
            .is_err()
        );
        let b = call(&mut core, "level.bounds", json!({})).unwrap();
        assert_eq!(b["size"].as_array().unwrap().len(), 3);
        assert!(call(&mut core, "level.bounds", json!({"ids": [999999]})).is_err());
        let f = call(&mut core, "camera.frame", json!({})).unwrap();
        assert!(f["distance"].as_f64().unwrap() > 0.0);
        // Front view, back to perspective (Alt+H, Alt+G): the view is level,
        // and framing tilts it down instead of looking along the floor.
        call(&mut core, "camera.view", json!({"view": "front"})).unwrap();
        call(&mut core, "camera.view", json!({"view": "perspective"})).unwrap();
        let f = call(&mut core, "camera.frame", json!({})).unwrap();
        assert_eq!(f["ortho"], json!(false));
        assert!(f["pitch_degrees"].as_f64().unwrap() > 20.0, "{f}");
        // With nothing selected F (and camera.frame) frames the whole scene.
        core.selection.clear();
        let all = call(&mut core, "camera.frame", json!({})).unwrap();
        assert!(all["distance"].as_f64().unwrap() > 0.0, "{all}");
        let m = call(
            &mut core,
            "level.measure",
            json!({"from": [0, 0, 0], "to": [3, 0, 4]}),
        )
        .unwrap();
        assert_eq!(m["distance"], 5.0);
        assert!(call(&mut core, "level.measure", json!({"from": [0, 0, 0]})).is_err());
        assert!(
            call(
                &mut core,
                "level.place_prefab",
                json!({"path": "nope.prefab.ron", "origin": [0, 5, 0], "direction": [0, -1, 0]}),
            )
            .is_err()
        );
    }
}

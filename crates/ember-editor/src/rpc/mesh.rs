//! JSON-RPC methods of the editable-mesh tools: converting pieces to
//! editable meshes, the element operations of the mesh edit mode, per-face
//! materials and UVs, and booleans. Each mirrors a toolbar button of the
//! edit mode and is one undo step. Elements are addressed by index:
//! `mesh.get` lists the vertices, faces and edges.

use serde_json::{Value, json};

use super::methods::{MethodDoc, from_editor, opt_bool, param, req_id, req_str, vec3_param};
use super::server::RpcError;
use crate::core::EditorCore;
use crate::core::mesh_edit::{BooleanOp, MeshOp, MeshSelection};
use ember_runtime::core::EditableMesh;
use ember_runtime::core::glam;

/// The mesh methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "mesh.convert",
        params: "id: int",
        doc: "Convert a blockout piece or built-in shape (cube, wedge, plane, cylinder, cone, sphere, capsule) into an editable mesh that looks the same: a blockout piece becomes the union of its parts, a shape's scale is baked into the vertices, the material, collider settings and children are kept, and a triangle-mesh collider follows the mesh. One undo step. Returns the mesh as mesh.get.",
    },
    MethodDoc {
        name: "mesh.create",
        params: "shape: \"box\" | \"cylinder\", size?: [x,y,z] ([1,1,1]), position?: [x,y,z] (bottom centre, [0,0,0]), sides?: int (16, cylinders), name?: string",
        doc: "Create a solid greybox object that is an editable mesh from the start (what the scene view's Draw Box and Draw Cylinder make): the grid material, a fixed body and a collider that follows the mesh, standing on `position`, in the active folder. One undo step. Returns {id} and the mesh as mesh.get.",
    },
    MethodDoc {
        name: "mesh.get",
        params: "id: int",
        doc: "The editable mesh of an entity: {vertices: [[x,y,z]], faces: [{vertices: [int], material?, smooth?, uv?}], edges: [[a,b]], closed: bool, slots: [material path | null]} (slot 0 is the renderer's material).",
    },
    MethodDoc {
        name: "mesh.op",
        params: "id: int, op: object ({op: \"extrude\", faces, distance} and the other operations below, by snake_case name)",
        doc: "Apply any mesh operation given as an object with an `op` field (translate, set_positions, extrude, extrude_edges, inset, bevel, subdivide, subdivide_edges, loop_cut, merge, weld, delete_faces, flip, set_material, set_uv, set_smooth). One undo step. Returns {selection: {vertices, edges, faces}}: what the operation made.",
    },
    MethodDoc {
        name: "mesh.move",
        params: "id: int, vertices: [int], offset: [x,y,z]",
        doc: "Move vertices by an offset in the mesh's space. One undo step. Returns {selection}.",
    },
    MethodDoc {
        name: "mesh.extrude",
        params: "id: int, faces: [int], distance?: float (0.5)",
        doc: "Extrude faces as one region along their normals (negative pushes in), walling the outline to the rest of the mesh. One undo step. Returns {selection} (the extruded faces).",
    },
    MethodDoc {
        name: "mesh.extrude_edges",
        params: "id: int, edges: [[a,b]], distance?: float (0.5)",
        doc: "Extrude open edges (used by one face) outwards in their face's plane. One undo step. Returns {selection} (the new outer edges).",
    },
    MethodDoc {
        name: "mesh.inset",
        params: "id: int, faces: [int], amount?: float (0.2)",
        doc: "Inset faces: a smaller copy of each face inside a ring of quads. Fails when the amount is wider than a face. One undo step. Returns {selection} (the ring).",
    },
    MethodDoc {
        name: "mesh.bevel",
        params: "id: int, edges: [[a,b]], width?: float (0.1)",
        doc: "Bevel (chamfer) edges between two faces; chains of edges work where three faces meet at each corner. One undo step. Returns {selection} (the bevel faces).",
    },
    MethodDoc {
        name: "mesh.subdivide",
        params: "id: int, faces?: [int], edges?: [[a,b]]",
        doc: "Subdivide faces into quads around their centres (neighbours get the edge midpoints), or edges at their middle. One undo step. Returns {selection}.",
    },
    MethodDoc {
        name: "mesh.loop_cut",
        params: "id: int, edge: [a,b], position?: float (0.5)",
        doc: "Cut a loop through the ring of quads the edge crosses, at `position` along it. One undo step. Returns {selection} (the new edges).",
    },
    MethodDoc {
        name: "mesh.merge",
        params: "id: int, vertices: [int]",
        doc: "Merge vertices into one at their centre (collapsed faces are removed). One undo step. Returns {selection} (the merged vertex).",
    },
    MethodDoc {
        name: "mesh.weld",
        params: "id: int, vertices?: [int] (all), distance?: float (0.01)",
        doc: "Weld vertices closer than `distance` to each other into one. One undo step. Returns {selection}.",
    },
    MethodDoc {
        name: "mesh.delete_faces",
        params: "id: int, faces: [int]",
        doc: "Delete faces (unused vertices go too). One undo step.",
    },
    MethodDoc {
        name: "mesh.flip",
        params: "id: int, faces: [int]",
        doc: "Flip the faces' normals (reverse their winding). One undo step.",
    },
    MethodDoc {
        name: "mesh.set_face_material",
        params: "id: int, faces: [int], material?: string | null",
        doc: "Give faces a material asset (a slot is reused or added in the renderer's material_slots), or the renderer's own material with null. One undo step. Returns {slot}.",
    },
    MethodDoc {
        name: "mesh.set_face_uv",
        params: "id: int, faces: [int], offset?: [u,v] ([0,0]), scale?: [u,v] ([1,1], tiles per metre), rotation?: float (degrees)",
        doc: "Set the faces' texture projection: world-metre box projection on the axis plane each face faces most, then scaled, rotated and offset. One undo step.",
    },
    MethodDoc {
        name: "mesh.boolean",
        params: "target: int, cutter: int, op: \"subtract\"|\"union\"|\"intersect\", keep_cutter?: bool (false)",
        doc: "Boolean between two blockout pieces, built-in shapes or editable meshes (cut a doorway into a deck). The target becomes an editable mesh holding the result (cut faces keep the cutter's materials); the cutter is deleted unless `keep_cutter`. One undo step. Returns the target's mesh as mesh.get.",
    },
];

fn selection_json(s: &MeshSelection) -> Value {
    json!({"selection": s})
}

fn info(core: &EditorCore, id: ember_runtime::core::EntityId) -> Result<Value, RpcError> {
    let info = core.mesh_info(id).map_err(from_editor)?;
    serde_json::to_value(info).map_err(|e| RpcError::app(e.to_string()))
}

/// The operation `tag` built from the call's parameters (everything but
/// `id`), with `defaults` for missing fields.
fn op_from(p: &Value, tag: &str, defaults: &[(&str, Value)]) -> Result<MeshOp, RpcError> {
    let mut obj = p.as_object().cloned().unwrap_or_default();
    obj.remove("id");
    for (k, v) in defaults {
        if obj.get(*k).is_none_or(Value::is_null) {
            obj.insert((*k).to_string(), v.clone());
        }
    }
    obj.insert("op".into(), Value::String(tag.into()));
    serde_json::from_value(Value::Object(obj))
        .map_err(|e| RpcError::invalid_params(format!("{tag}: {e}")))
}

/// Handles a mesh method; `None` when `method` is not one.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let simple: Option<(&str, Vec<(&str, Value)>)> = match method {
        "mesh.move" => Some(("translate", vec![])),
        "mesh.extrude" => Some(("extrude", vec![("distance", json!(0.5))])),
        "mesh.extrude_edges" => Some(("extrude_edges", vec![("distance", json!(0.5))])),
        "mesh.inset" => Some(("inset", vec![("amount", json!(0.2))])),
        "mesh.bevel" => Some(("bevel", vec![("width", json!(0.1))])),
        "mesh.loop_cut" => Some(("loop_cut", vec![])),
        "mesh.merge" => Some(("merge", vec![])),
        "mesh.weld" => Some(("weld", vec![])),
        "mesh.delete_faces" => Some(("delete_faces", vec![])),
        "mesh.flip" => Some(("flip", vec![])),
        _ => None,
    };
    let result = if let Some((tag, defaults)) = simple {
        (|| {
            let id = req_id(p, "id")?;
            let op = op_from(p, tag, &defaults)?;
            let s = core.apply_mesh_op(id, &op).map_err(from_editor)?;
            Ok(selection_json(&s))
        })()
    } else {
        match method {
            "mesh.convert" => (|| {
                let id = req_id(p, "id")?;
                core.convert_to_editable_mesh(id).map_err(from_editor)?;
                info(core, id)
            })(),
            "mesh.get" => (|| info(core, req_id(p, "id")?))(),
            "mesh.create" => (|| {
                let shape = req_str(p, "shape")?;
                let size = vec3_param(p, "size")?.unwrap_or(glam::Vec3::ONE);
                let at = vec3_param(p, "position")?.unwrap_or(glam::Vec3::ZERO);
                if !(size.is_finite()
                    && size.min_element() >= 0.01
                    && size.max_element() <= 10_000.0)
                {
                    return Err(RpcError::invalid_params(
                        "`size` must be between 0.01 and 10000 m on every axis",
                    ));
                }
                let sides = match param(p, "sides") {
                    None => 16,
                    Some(v) => v
                        .as_u64()
                        .filter(|n| (3..=128).contains(n))
                        .ok_or_else(|| RpcError::invalid_params("`sides` must be 3..=128"))?
                        as u32,
                };
                let (default_name, mesh) = match shape {
                    "box" => (
                        "Box",
                        EditableMesh::cuboid(
                            glam::Vec3::new(-size.x * 0.5, 0.0, -size.z * 0.5),
                            glam::Vec3::new(size.x * 0.5, size.y, size.z * 0.5),
                        ),
                    ),
                    "cylinder" => (
                        "Cylinder",
                        EditableMesh::cylinder(
                            glam::Vec2::new(size.x * 0.5, size.z * 0.5),
                            size.y,
                            sides,
                        ),
                    ),
                    other => {
                        return Err(RpcError::invalid_params(format!(
                            "`shape` must be \"box\" or \"cylinder\" (got \"{other}\"); blockout pieces come from level.blockout_create"
                        )));
                    }
                };
                let name = match param(p, "name") {
                    Some(_) => req_str(p, "name")?,
                    None => default_name,
                };
                let nest = core.placement_nest();
                let id = core
                    .create_editable_mesh(
                        name,
                        mesh,
                        ember_runtime::core::Transform::from_translation(at),
                        nest,
                    )
                    .map_err(from_editor)?;
                let mut out = info(core, id)?;
                if let Value::Object(o) = &mut out {
                    o.insert("id".into(), json!(id.0));
                }
                Ok(out)
            })(),
            "mesh.op" => (|| {
                let id = req_id(p, "id")?;
                let op: MeshOp = serde_json::from_value(
                    param(p, "op")
                        .cloned()
                        .ok_or_else(|| RpcError::invalid_params("missing object `op`"))?,
                )
                .map_err(|e| RpcError::invalid_params(format!("`op`: {e}")))?;
                let s = core.apply_mesh_op(id, &op).map_err(from_editor)?;
                Ok(selection_json(&s))
            })(),
            "mesh.subdivide" => (|| {
                let id = req_id(p, "id")?;
                let op = if param(p, "edges").is_some() {
                    op_from(p, "subdivide_edges", &[])?
                } else {
                    op_from(p, "subdivide", &[])?
                };
                let s = core.apply_mesh_op(id, &op).map_err(from_editor)?;
                Ok(selection_json(&s))
            })(),
            "mesh.set_face_material" => (|| {
                let id = req_id(p, "id")?;
                let faces: Vec<u32> =
                    serde_json::from_value(param(p, "faces").cloned().unwrap_or(Value::Null))
                        .map_err(|e| RpcError::invalid_params(format!("`faces`: {e}")))?;
                let material = match param(p, "material") {
                    None => None,
                    Some(_) => Some(req_str(p, "material")?),
                };
                let slot = core
                    .set_face_material(id, &faces, material)
                    .map_err(from_editor)?;
                Ok(json!({"slot": slot}))
            })(),
            "mesh.set_face_uv" => (|| {
                let id = req_id(p, "id")?;
                let mut obj = serde_json::Map::new();
                obj.insert(
                    "faces".into(),
                    param(p, "faces").cloned().unwrap_or(Value::Null),
                );
                let mut uv = serde_json::Map::new();
                for k in ["offset", "scale", "rotation"] {
                    if let Some(v) = param(p, k) {
                        uv.insert(k.into(), v.clone());
                    }
                }
                obj.insert("uv".into(), Value::Object(uv));
                let op = op_from(&Value::Object(obj), "set_uv", &[])?;
                let s = core.apply_mesh_op(id, &op).map_err(from_editor)?;
                Ok(selection_json(&s))
            })(),
            "mesh.boolean" => (|| {
                let target = req_id(p, "target")?;
                let cutter = req_id(p, "cutter")?;
                let op: BooleanOp =
                    serde_json::from_value(param(p, "op").cloned().unwrap_or(json!("subtract")))
                        .map_err(|e| {
                            RpcError::invalid_params(format!(
                                "`op` must be \"subtract\", \"union\" or \"intersect\" ({e})"
                            ))
                        })?;
                let keep = opt_bool(p, "keep_cutter")?.unwrap_or(false);
                core.mesh_boolean(target, cutter, op, keep)
                    .map_err(from_editor)?;
                info(core, target)
            })(),
            _ => return None,
        }
    };
    Some(result)
}

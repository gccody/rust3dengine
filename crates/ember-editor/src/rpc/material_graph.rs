//! JSON-RPC methods for material graphs (`.matgraph` node materials): creating, reading,
//! writing and checking graphs, node-level edits for agents that build a graph step by
//! step, the node catalog, and making material assets from a graph. Kept apart from
//! [`super::methods`] so the subsystem owns its table; `rpc.methods` and `docs/rpc.md`
//! list every table.

use std::collections::BTreeSet;

use ember_runtime::core::glam::{Vec2, Vec4};
use ember_runtime::core::material_graph::{
    MaterialGraph, NodeKind, PinDefault, ValueType, catalog, node_inputs, node_outputs, node_title,
};
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{EditorCore, EditorError};

/// The material graph methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "matgraph.create",
        params: "path: string (ends in .matgraph), graph?: object",
        doc: "Create a material graph asset (fails if it exists): the given graph, else a starter graph (a base colour and a roughness parameter wired to the Material Output). Undoable. Returns {path, graph, check}.",
    },
    MethodDoc {
        name: "matgraph.get",
        params: "path: string",
        doc: "Read a graph: {path, graph: {description, preview, bounds, nodes: [{id, pos, kind, values}], links: [{from, output, to, input}], comments}, check: {errors: [{node, title, pin, message}], params, textures, wgsl, notes}}.",
    },
    MethodDoc {
        name: "matgraph.set",
        params: "path: string, graph: object, label?: string",
        doc: "Write a whole graph (same JSON as matgraph.get; unknown fields are errors). One undo step; materials using it reload. Graphs with errors are saved (the errors come back); only graphs beyond the limits are refused. Returns {path, changed, check}.",
    },
    MethodDoc {
        name: "matgraph.check",
        params: "path: string",
        doc: "Compile and validate a graph: {errors: [{node, title, pin, message}], params: [{name, kind, default, range, group, node}], textures: [{name, kind, default, group, node}], wgsl (the generated custom shader), notes}.",
    },
    MethodDoc {
        name: "matgraph.nodes",
        params: "",
        doc: "The node catalog: [{category, title, kind (the JSON a node's `kind` takes), inputs: [{name, label, default}], outputs: [{name, label, type}]}].",
    },
    MethodDoc {
        name: "matgraph.add_node",
        params: "path: string, kind: object|string, x?: float, y?: float",
        doc: "Add a node (parameters get a free name). Undoable. Returns {id, check}.",
    },
    MethodDoc {
        name: "matgraph.set_node",
        params: "path: string, id: int, kind?: object|string, values?: {pin: [x, y, z, w]}, x?: float, y?: float",
        doc: "Change a node: its kind (e.g. a parameter's name and default), the constants of its unconnected inputs, its position. Undoable. Returns {check}.",
    },
    MethodDoc {
        name: "matgraph.connect",
        params: "path: string, from: int, output: string, to: int, input: string",
        doc: "Link an output pin to an input pin (replacing the input's link; loops are refused). Undoable. Returns {check}.",
    },
    MethodDoc {
        name: "matgraph.disconnect",
        params: "path: string, to: int, input: string",
        doc: "Remove the link into an input pin. Undoable. Returns {removed, check}.",
    },
    MethodDoc {
        name: "matgraph.remove_nodes",
        params: "path: string, ids: [int]",
        doc: "Delete nodes and their links (the Material Output stays). Undoable. Returns {removed, check}.",
    },
    MethodDoc {
        name: "matgraph.create_material",
        params: "graph: string, path?: string (ends in .material.ron)",
        doc: "Make a material asset whose shader is the graph, with the graph's parameters exposed to material instances (grouped), default textures assigned and a fitting alpha mode. Undoable. Returns {path}.",
    },
    MethodDoc {
        name: "matgraph.users",
        params: "path: string",
        doc: "Material assets whose shader is the graph: {materials}.",
    },
    MethodDoc {
        name: "matfunc.create",
        params: "path: string (ends in .matfunc), layer?: bool",
        doc: "Create a material function (fails if it exists): one float input wired to one float output, or with `layer` a material layer (Tint and Roughness inputs into Make Attributes, an attributes output). Edit it with the matgraph.* methods (they take .matfunc paths). Undoable. Returns {path, graph, check}.",
    },
    MethodDoc {
        name: "matfunc.list",
        params: "",
        doc: "The project's material functions with valid interfaces: [{path, layer, inputs: [{name, ty, default}], outputs: [{name, ty}]}].",
    },
    MethodDoc {
        name: "matfunc.users",
        params: "path: string",
        doc: "Material graphs and functions that call the function: {graphs}.",
    },
    MethodDoc {
        name: "matgraph.add_function",
        params: "path: string, function: string, x?: float, y?: float",
        doc: "Add a Function node calling a material function (its pins: in1, in2, … and out1, out2, … in the function's order). Undoable. Returns {id, check}.",
    },
];

fn param<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|v| !v.is_null())
}

fn from_editor(e: EditorError) -> RpcError {
    match e {
        EditorError::Invalid(m) => RpcError::invalid_params(m),
        other => RpcError::app(other.to_string()),
    }
}

fn req_str<'a>(p: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    param(p, name)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("missing string parameter `{name}`")))
}

fn req_u32(p: &Value, name: &str) -> Result<u32, RpcError> {
    param(p, name)
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| RpcError::invalid_params(format!("missing integer parameter `{name}`")))
}

fn opt_f32(p: &Value, name: &str) -> Result<Option<f32>, RpcError> {
    super::methods::finite_param(p, name)
}

fn kind_param(p: &Value) -> Result<NodeKind, RpcError> {
    let v = param(p, "kind")
        .cloned()
        .ok_or_else(|| RpcError::invalid_params("missing parameter `kind`"))?;
    serde_json::from_value(v).map_err(|e| {
        RpcError::invalid_params(format!(
            "`kind` is not a node kind (see matgraph.nodes): {e}"
        ))
    })
}

fn check_json(check: &crate::core::GraphCheck) -> Value {
    serde_json::to_value(check).unwrap_or(Value::Null)
}

/// Reads graph `path`, applies `edit` and writes it as one undo step labelled `label`.
fn edit_graph<T>(
    core: &mut EditorCore,
    path: &str,
    label: &str,
    edit: impl FnOnce(&mut MaterialGraph) -> Result<T, RpcError>,
) -> Result<(T, crate::core::MaterialGraphWrite), RpcError> {
    let mut graph = core.read_material_graph(path).map_err(from_editor)?;
    let out = edit(&mut graph)?;
    let w = core
        .write_material_graph(path, &graph, label)
        .map_err(from_editor)?;
    Ok((out, w))
}

fn catalog_json() -> Value {
    let entries: Vec<Value> = catalog()
        .into_iter()
        .map(|e| {
            let inputs: Vec<Value> = node_inputs(&e.kind)
                .iter()
                .map(|p| {
                    let default = match p.default {
                        PinDefault::Value(v) => json!(v),
                        PinDefault::Uv => json!("uv"),
                        PinDefault::WorldPosition => json!("world_position"),
                        PinDefault::WorldNormal => json!("world_normal"),
                        PinDefault::Time => json!("time"),
                        PinDefault::Required => Value::Null,
                    };
                    json!({"name": p.name, "label": p.label, "default": default})
                })
                .collect();
            let outputs: Vec<Value> = node_outputs(&e.kind)
                .iter()
                .map(|o| {
                    json!({
                        "name": o.name,
                        "label": o.label,
                        "type": o.ty.map_or("generic", ValueType::name),
                    })
                })
                .collect();
            json!({
                "category": e.category,
                "title": e.title,
                "kind": serde_json::to_value(&e.kind).unwrap_or(Value::Null),
                "inputs": inputs,
                "outputs": outputs,
            })
        })
        .collect();
    Value::Array(entries)
}

/// Executes one material graph method, or returns `None` if `method` is not one of
/// [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "matgraph.create" => (|| {
            let path = req_str(p, "path")?;
            let graph: Option<MaterialGraph> = match param(p, "graph") {
                Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| {
                    RpcError::invalid_params(format!("`graph` is not a valid material graph: {e}"))
                })?),
                None => None,
            };
            let path = core
                .create_material_graph(path, graph.as_ref())
                .map_err(from_editor)?;
            let graph = core.read_material_graph(&path).map_err(from_editor)?;
            let check = core.check_graph_at(&path, &graph);
            Ok(json!({"path": path, "graph": graph, "check": check_json(&check)}))
        })(),
        "matgraph.get" => (|| {
            let path = req_str(p, "path")?;
            let graph = core.read_material_graph(path).map_err(from_editor)?;
            let check = core.check_graph_at(path, &graph);
            Ok(json!({"path": path, "graph": graph, "check": check_json(&check)}))
        })(),
        "matgraph.set" => (|| {
            let path = req_str(p, "path")?;
            let graph: MaterialGraph = serde_json::from_value(
                param(p, "graph")
                    .cloned()
                    .ok_or_else(|| RpcError::invalid_params("missing object parameter `graph`"))?,
            )
            .map_err(|e| {
                RpcError::invalid_params(format!("`graph` is not a valid material graph: {e}"))
            })?;
            let label = param(p, "label").and_then(Value::as_str).unwrap_or("");
            let w = core
                .write_material_graph(path, &graph, label)
                .map_err(from_editor)?;
            Ok(serde_json::to_value(w).unwrap_or(Value::Null))
        })(),
        "matgraph.check" => (|| {
            let check = core
                .check_material_graph(req_str(p, "path")?)
                .map_err(from_editor)?;
            Ok(check_json(&check))
        })(),
        "matgraph.nodes" => Ok(catalog_json()),
        "matgraph.add_node" => (|| {
            let path = req_str(p, "path")?;
            let kind = kind_param(p)?;
            let pos = Vec2::new(
                opt_f32(p, "x")?.unwrap_or(0.0),
                opt_f32(p, "y")?.unwrap_or(0.0),
            );
            let label = format!("Add {}", node_title(&kind));
            let (id, w) = edit_graph(core, path, &label, |g| {
                g.add_node(kind, pos)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))
            })?;
            Ok(json!({"id": id, "check": check_json(&w.check)}))
        })(),
        "matgraph.set_node" => (|| {
            let path = req_str(p, "path")?;
            let id = req_u32(p, "id")?;
            let kind = if param(p, "kind").is_some() {
                Some(kind_param(p)?)
            } else {
                None
            };
            let values = match param(p, "values") {
                Some(Value::Object(map)) => {
                    let mut out = Vec::new();
                    for (pin, v) in map {
                        let nums: Vec<f32> = v
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_f64)
                                    .map(|f| f as f32)
                                    .collect()
                            })
                            .or_else(|| v.as_f64().map(|f| vec![f as f32]))
                            .unwrap_or_default();
                        if nums.is_empty() || nums.len() > 4 || !nums.iter().all(|f| f.is_finite())
                        {
                            return Err(RpcError::invalid_params(format!(
                                "value of `{pin}` must be 1 to 4 finite numbers"
                            )));
                        }
                        let mut a = [nums[0]; 4];
                        a[..nums.len()].copy_from_slice(&nums);
                        out.push((pin.clone(), Vec4::from_array(a)));
                    }
                    out
                }
                Some(_) => {
                    return Err(RpcError::invalid_params("`values` must be an object"));
                }
                None => Vec::new(),
            };
            let x = opt_f32(p, "x")?;
            let y = opt_f32(p, "y")?;
            let (_, w) = edit_graph(core, path, "Edit node", |g| {
                let node = g
                    .node_mut(id)
                    .ok_or_else(|| RpcError::invalid_params(format!("there is no node {id}")))?;
                if let Some(kind) = kind {
                    if (kind == NodeKind::Output) != (node.kind == NodeKind::Output) {
                        return Err(RpcError::invalid_params(
                            "the Material Output cannot change kind, and no node can become one",
                        ));
                    }
                    node.kind = kind;
                }
                let pins = node_inputs(&node.kind);
                for (pin, v) in values {
                    if !pins
                        .iter()
                        .any(|s| s.name == pin && matches!(s.default, PinDefault::Value(_)))
                    {
                        return Err(RpcError::invalid_params(format!(
                            "{} has no constant input `{pin}`",
                            node_title(&node.kind)
                        )));
                    }
                    node.values.insert(pin, v);
                }
                if let Some(x) = x {
                    node.pos.x = x;
                }
                if let Some(y) = y {
                    node.pos.y = y;
                }
                g.check_limits()
                    .map_err(|e| RpcError::invalid_params(e.to_string()))
            })?;
            Ok(json!({"check": check_json(&w.check)}))
        })(),
        "matgraph.connect" => (|| {
            let path = req_str(p, "path")?;
            let from = req_u32(p, "from")?;
            let output = req_str(p, "output")?.to_string();
            let to = req_u32(p, "to")?;
            let input = req_str(p, "input")?.to_string();
            let (_, w) = edit_graph(core, path, "Connect", |g| {
                g.connect(from, &output, to, &input)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))
            })?;
            Ok(json!({"check": check_json(&w.check)}))
        })(),
        "matgraph.disconnect" => (|| {
            let path = req_str(p, "path")?;
            let to = req_u32(p, "to")?;
            let input = req_str(p, "input")?.to_string();
            let (removed, w) =
                edit_graph(core, path, "Disconnect", |g| Ok(g.disconnect(to, &input)))?;
            Ok(json!({"removed": removed, "check": check_json(&w.check)}))
        })(),
        "matgraph.remove_nodes" => (|| {
            let path = req_str(p, "path")?;
            let ids: BTreeSet<u32> = param(p, "ids")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::invalid_params("missing array parameter `ids`"))?
                .iter()
                .filter_map(Value::as_u64)
                .filter_map(|v| u32::try_from(v).ok())
                .collect();
            let (removed, w) =
                edit_graph(core, path, "Delete nodes", |g| Ok(g.remove_nodes(&ids)))?;
            Ok(json!({"removed": removed, "check": check_json(&w.check)}))
        })(),
        "matgraph.create_material" => (|| {
            let graph = req_str(p, "graph")?;
            let path = param(p, "path").and_then(Value::as_str);
            let path = core
                .create_material_from_graph(graph, path)
                .map_err(from_editor)?;
            Ok(json!({"path": path}))
        })(),
        "matgraph.users" => (|| {
            let path = req_str(p, "path")?;
            Ok(json!({"materials": core.material_graph_users(path)}))
        })(),
        "matfunc.create" => (|| {
            let path = req_str(p, "path")?;
            let layer = param(p, "layer").and_then(Value::as_bool).unwrap_or(false);
            let path = core
                .create_material_function(path, layer)
                .map_err(from_editor)?;
            let graph = core.read_material_graph(&path).map_err(from_editor)?;
            let check = core.check_graph_at(&path, &graph);
            Ok(json!({"path": path, "graph": graph, "check": check_json(&check)}))
        })(),
        "matfunc.list" => Ok(Value::Array(
            core.material_functions()
                .into_iter()
                .map(|(path, sig)| {
                    let layer = sig.outputs.iter().any(|o| o.ty == ValueType::Attributes);
                    json!({
                        "path": path,
                        "layer": layer,
                        "inputs": sig.inputs,
                        "outputs": sig.outputs.iter().map(|o| json!({"name": o.name, "ty": o.ty})).collect::<Vec<_>>(),
                    })
                })
                .collect(),
        )),
        "matfunc.users" => (|| {
            let path = req_str(p, "path")?;
            Ok(json!({"graphs": core.function_users(path)}))
        })(),
        "matgraph.add_function" => (|| {
            let path = req_str(p, "path")?;
            let function = req_str(p, "function")?;
            let kind = core.function_call(function).map_err(from_editor)?;
            if crate::core::editable_graph_path(path).ok()
                == crate::core::editable_graph_path(function).ok()
            {
                return Err(RpcError::invalid_params("a function cannot call itself"));
            }
            let pos = Vec2::new(
                opt_f32(p, "x")?.unwrap_or(0.0),
                opt_f32(p, "y")?.unwrap_or(0.0),
            );
            let label = format!("Add {}", node_title(&kind));
            let (id, w) = edit_graph(core, path, &label, |g| {
                g.add_node(kind, pos)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))
            })?;
            Ok(json!({"id": id, "check": check_json(&w.check)}))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: &str = "assets/materials/glow.matgraph";

    fn setup() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        (dir, core)
    }

    fn rpc(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
        dispatch(core, method, &params).expect("material graph method")
    }

    fn ok(core: &mut EditorCore, method: &str, params: Value) -> Value {
        rpc(core, method, params).unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }

    #[test]
    fn every_method_is_dispatched() {
        let (_dir, mut core) = setup();
        for m in METHODS {
            assert!(
                dispatch(&mut core, m.name, &json!({})).is_some(),
                "{} not dispatched",
                m.name
            );
        }
        assert!(dispatch(&mut core, "material.write", &json!({})).is_none());
    }

    #[test]
    fn an_agent_builds_a_graph_node_by_node_and_makes_a_material() {
        let (_dir, mut core) = setup();
        let created = ok(&mut core, "matgraph.create", json!({"path": G}));
        assert_eq!(created["path"], G);
        assert_eq!(created["check"]["errors"], json!([]));
        assert_eq!(created["check"]["params"].as_array().unwrap().len(), 2);

        // The catalog tells an agent the JSON of every node kind.
        let nodes = ok(&mut core, "matgraph.nodes", json!({}));
        let titles: Vec<&str> = nodes
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["title"].as_str())
            .collect();
        for t in ["Fresnel", "Voronoi", "Triplanar", "Panner", "Multiply"] {
            assert!(titles.contains(&t), "{t} missing from {titles:?}");
        }

        // Fresnel × a glow colour into Emissive.
        let fresnel = ok(
            &mut core,
            "matgraph.add_node",
            json!({"path": G, "kind": "Fresnel", "x": 0, "y": 300}),
        )["id"]
            .as_u64()
            .unwrap();
        let glow = ok(
            &mut core,
            "matgraph.add_node",
            json!({"path": G, "kind": {"ColorParameter": {"name": "glow", "default": [1.0, 0.4, 0.1], "group": "Glow"}}}),
        )["id"]
            .as_u64()
            .unwrap();
        let mul = ok(
            &mut core,
            "matgraph.add_node",
            json!({"path": G, "kind": {"Math": "Multiply"}}),
        )["id"]
            .as_u64()
            .unwrap();
        ok(
            &mut core,
            "matgraph.connect",
            json!({"path": G, "from": fresnel, "output": "value", "to": mul, "input": "a"}),
        );
        ok(
            &mut core,
            "matgraph.connect",
            json!({"path": G, "from": glow, "output": "rgb", "to": mul, "input": "b"}),
        );
        let res = ok(
            &mut core,
            "matgraph.connect",
            json!({"path": G, "from": mul, "output": "result", "to": 1, "input": "emissive"}),
        );
        assert_eq!(res["check"]["errors"], json!([]), "{res}");
        assert_eq!(core.history.undo_label(), Some("Connect"));
        let wgsl = res["check"]["wgsl"].as_str().unwrap();
        assert!(wgsl.contains("// @param glow: color"), "{wgsl}");
        assert!(wgsl.contains("out.emissive"), "{wgsl}");

        // Unconnected input constants are set with values.
        ok(
            &mut core,
            "matgraph.set_node",
            json!({"path": G, "id": fresnel, "values": {"exponent": [3.0, 0.0, 0.0, 0.0]}}),
        );
        let g = ok(&mut core, "matgraph.get", json!({"path": G}));
        let node = g["graph"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == fresnel)
            .unwrap()
            .clone();
        assert_eq!(node["values"]["exponent"][0], 3.0, "{node}");

        // A type error names the node and pin; disconnecting fixes it.
        let uv = ok(
            &mut core,
            "matgraph.add_node",
            json!({"path": G, "kind": "TexCoord"}),
        )["id"]
            .as_u64()
            .unwrap();
        let bad = ok(
            &mut core,
            "matgraph.connect",
            json!({"path": G, "from": uv, "output": "uv", "to": 1, "input": "base_color"}),
        );
        let errors = bad["check"]["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{bad}");
        assert_eq!(errors[0]["node"], 1);
        assert_eq!(errors[0]["pin"], "Base Color");
        let fixed = ok(
            &mut core,
            "matgraph.disconnect",
            json!({"path": G, "to": 1, "input": "base_color"}),
        );
        assert_eq!(fixed["removed"], true);
        assert_eq!(fixed["check"]["errors"], json!([]));
        let removed = ok(
            &mut core,
            "matgraph.remove_nodes",
            json!({"path": G, "ids": [uv, 1]}),
        );
        assert_eq!(
            removed["removed"], 1,
            "the Material Output stays: {removed}"
        );

        // A material made from the graph exposes its parameters to instances.
        let made = ok(&mut core, "matgraph.create_material", json!({"graph": G}));
        let material = made["path"].as_str().unwrap().to_string();
        assert!(material.ends_with(".material.ron"), "{material}");
        let text = std::fs::read_to_string(core.project_dir.join(&material)).unwrap();
        assert!(text.contains(G), "{text}");
        assert!(text.contains("shader_params.glow"), "{text}");
        let users = ok(&mut core, "matgraph.users", json!({"path": G}));
        assert_eq!(users["materials"], json!([material]));
        let checked = ok(&mut core, "matgraph.check", json!({"path": G}));
        assert_eq!(checked["errors"], json!([]));
    }

    #[test]
    fn bad_requests_are_refused_with_reasons() {
        let (_dir, mut core) = setup();
        let e = rpc(
            &mut core,
            "matgraph.create",
            json!({"path": "../evil.matgraph"}),
        )
        .unwrap_err();
        assert!(
            format!("{e:?}").contains("path") || format!("{e:?}").contains(".."),
            "{e:?}"
        );
        let e = rpc(
            &mut core,
            "matgraph.create",
            json!({"path": "assets/a.material.ron"}),
        )
        .unwrap_err();
        assert!(format!("{e:?}").contains(".matgraph"), "{e:?}");
        ok(&mut core, "matgraph.create", json!({"path": G}));
        assert!(
            rpc(&mut core, "matgraph.create", json!({"path": G})).is_err(),
            "exists"
        );
        let e = rpc(
            &mut core,
            "matgraph.add_node",
            json!({"path": G, "kind": "Teapot"}),
        )
        .unwrap_err();
        assert!(format!("{e:?}").contains("matgraph.nodes"), "{e:?}");
        let e = rpc(
            &mut core,
            "matgraph.add_node",
            json!({"path": G, "kind": "Output"}),
        )
        .unwrap_err();
        assert!(format!("{e:?}").contains("Output"), "{e:?}");
        let e = rpc(
            &mut core,
            "matgraph.connect",
            json!({"path": G, "from": 2, "output": "nope", "to": 1, "input": "base_color"}),
        )
        .unwrap_err();
        assert!(format!("{e:?}").contains("nope"), "{e:?}");
        // Loops are refused.
        let a = ok(
            &mut core,
            "matgraph.add_node",
            json!({"path": G, "kind": {"Math": "Add"}}),
        )["id"]
            .clone();
        let b = ok(
            &mut core,
            "matgraph.add_node",
            json!({"path": G, "kind": {"Math": "Add"}}),
        )["id"]
            .clone();
        ok(
            &mut core,
            "matgraph.connect",
            json!({"path": G, "from": a, "output": "result", "to": b, "input": "a"}),
        );
        assert!(
            rpc(
                &mut core,
                "matgraph.connect",
                json!({"path": G, "from": b, "output": "result", "to": a, "input": "a"})
            )
            .is_err()
        );
        // Positions that are not numbers and unknown graph fields are refused.
        assert!(
            rpc(
                &mut core,
                "matgraph.set_node",
                json!({"path": G, "id": a, "x": "far"})
            )
            .is_err()
        );
        let e = rpc(
            &mut core,
            "matgraph.set",
            json!({"path": G, "graph": {"nodes": [], "teapot": 1}}),
        )
        .unwrap_err();
        assert!(format!("{e:?}").contains("teapot"), "{e:?}");
        assert!(
            rpc(
                &mut core,
                "matgraph.get",
                json!({"path": "assets/none.matgraph"})
            )
            .is_err()
        );
    }

    #[test]
    fn material_functions_and_layers_over_rpc() {
        let (dir, mut core) = setup();
        // A layer and a helper function.
        let made = ok(
            &mut core,
            "matfunc.create",
            json!({"path": "assets/functions/rock.matfunc", "layer": true}),
        );
        assert_eq!(made["check"]["errors"], json!([]), "{made}");
        ok(
            &mut core,
            "matfunc.create",
            json!({"path": "assets/functions/moss.matfunc", "layer": true}),
        );
        ok(
            &mut core,
            "matfunc.create",
            json!({"path": "assets/functions/half.matfunc"}),
        );
        assert!(
            rpc(
                &mut core,
                "matfunc.create",
                json!({"path": "assets/x.matgraph"})
            )
            .is_err()
        );
        let list = ok(&mut core, "matfunc.list", json!({}));
        assert_eq!(list.as_array().unwrap().len(), 3);
        assert_eq!(list[0]["path"], "assets/functions/half.matfunc");
        assert_eq!(list[0]["layer"], false);
        assert_eq!(list[1]["layer"], true);
        assert_eq!(list[1]["outputs"][0]["ty"], "Attributes");

        // A graph: rock and moss blended by how much the surface faces up.
        ok(&mut core, "matgraph.create", json!({"path": G}));
        let rock = ok(
            &mut core,
            "matgraph.add_function",
            json!({"path": G, "function": "assets/functions/rock.matfunc"}),
        )["id"]
            .as_u64()
            .unwrap();
        let moss = ok(
            &mut core,
            "matgraph.add_function",
            json!({"path": G, "function": "assets/functions/moss.matfunc", "x": 0, "y": 200}),
        )["id"]
            .as_u64()
            .unwrap();
        let blend = ok(
            &mut core,
            "matgraph.add_node",
            json!({"path": G, "kind": "BlendAttributes"}),
        )["id"]
            .as_u64()
            .unwrap();
        for (from, output, to, input) in [
            (rock, "out1", blend, "base"),
            (moss, "out1", blend, "layer"),
            (blend, "attributes", 1, "attributes"),
        ] {
            ok(
                &mut core,
                "matgraph.connect",
                json!({"path": G, "from": from, "output": output, "to": to, "input": input}),
            );
        }
        // The starter graph's own colour and roughness stay connected and win.
        let checked = ok(&mut core, "matgraph.check", json!({"path": G}));
        assert_eq!(checked["errors"], json!([]), "{checked}");
        let wgsl = checked["wgsl"].as_str().unwrap();
        assert!(wgsl.contains("_t = saturate("), "{wgsl}");
        assert!(wgsl.contains("out.normal = tangent_to_world"), "{wgsl}");
        assert_eq!(
            ok(
                &mut core,
                "matfunc.users",
                json!({"path": "assets/functions/moss.matfunc"})
            ),
            json!({"graphs": [G]})
        );

        // A function cannot call itself; a broken function shows on the call.
        assert!(
            rpc(
                &mut core,
                "matgraph.add_function",
                json!({"path": "assets/functions/half.matfunc", "function": "assets/functions/half.matfunc"}),
            )
            .is_err()
        );
        std::fs::write(
            dir.path().join("assets/functions/moss.matfunc"),
            "(nodes: [",
        )
        .unwrap();
        let checked = ok(&mut core, "matgraph.check", json!({"path": G}));
        let errors = checked["errors"].as_array().unwrap();
        assert!(errors.iter().any(|e| e["node"] == json!(moss)), "{checked}");
        // Function previews check like graphs.
        let f = ok(
            &mut core,
            "matgraph.check",
            json!({"path": "assets/functions/rock.matfunc"}),
        );
        assert_eq!(f["errors"], json!([]), "{f}");
    }
}

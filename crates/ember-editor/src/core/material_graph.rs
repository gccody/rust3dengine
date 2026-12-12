//! Material graph assets in the editor: creating `.matgraph` files, reading and writing
//! them as undoable file changes, checking them (the graph compiler's errors on their
//! nodes, then the custom shaders' full WGSL validation of the generated code), and
//! making material assets from a graph (with its parameters exposed to material
//! instances, the way Unreal makes material instances from a master material).
//!
//! Graphs are written whole, one undo step per finished edit (a node drag, a link, a
//! value), like animation graphs. A graph that does not compile is still saved (an artist
//! wires a graph over many edits); materials using it render the magenta error material
//! until it compiles again, and the panel shows each error on its node. Every write
//! changes the file, which the scene renderer's change polling picks up, so the viewport
//! and running games show the new material within a moment.

use std::collections::BTreeSet;

use ember_runtime::core::Material;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::core::lookdev;
use ember_runtime::core::material_graph::{
    FunctionCall, FunctionSignature, GraphDiagnostic, GraphParamInfo, GraphShader,
    GraphTextureInfo, MAX_GRAPH_BYTES, MaterialGraph, NodeKind, compile_with_functions,
    function_path, function_preview, graph_path, graph_to_ron, is_function_path, new_function,
    parse_graph, refresh_calls, signature,
};
use ember_runtime::core::material_instance::MaterialParameter;
use ember_runtime::material_shaders::describe_graph;
use ember_runtime::renderer::custom_shader;
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid};
use crate::history::{Change, FileChange};

/// What checking a graph found.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct GraphCheck {
    /// Problems, each on its node where it has one. Empty: the graph compiles.
    pub errors: Vec<GraphDiagnostic>,
    /// Parameters the graph declares (empty when it does not compile).
    pub params: Vec<GraphParamInfo>,
    /// Textures it declares.
    pub textures: Vec<GraphTextureInfo>,
    /// The generated custom shader (empty when the graph does not compile).
    pub wgsl: String,
    /// Notes that are not errors (an Opacity that needs a blended material).
    pub notes: Vec<String>,
    /// The type of every used output pin by `(node, pin)` (what generic pins resolved to).
    #[serde(skip)]
    pub types:
        std::collections::BTreeMap<(u32, String), ember_runtime::core::material_graph::ValueType>,
}

/// What [`EditorCore::write_material_graph`] reports.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MaterialGraphWrite {
    /// The normalized graph path.
    pub path: String,
    /// Whether the file changed.
    pub changed: bool,
    /// The graph's check after the write.
    pub check: GraphCheck,
}

/// A graph or material function path, normalized (`.matgraph` or `.matfunc`).
///
/// # Errors
/// Any other path.
pub fn editable_graph_path(path: &str) -> EditorResult<String> {
    if is_function_path(path) {
        function_path(path).map_err(|e| invalid(e.to_string()))
    } else {
        graph_path(path).map_err(|e| invalid(e.to_string()))
    }
}

/// Checks `graph` without reading material functions (calls are errors); see
/// [`EditorCore::check_graph_at`] for graphs in a project.
#[must_use]
pub fn check_graph(graph: &MaterialGraph) -> GraphCheck {
    check_graph_with(graph, false, &mut |p| {
        Err(format!("{p}: material functions are not available here"))
    })
}

/// Checks `graph` (a material function when `function`: its preview, with its interface
/// checked too), reading the functions it calls through `load`: compiles it and validates
/// the generated shader like a `.wgsl` file. A validation error of the generated code is
/// put on the node it came from (the call node for code of an inlined function).
pub fn check_graph_with(
    graph: &MaterialGraph,
    function: bool,
    load: &mut dyn FnMut(&str) -> Result<MaterialGraph, String>,
) -> GraphCheck {
    if function && let Err(e) = signature(graph) {
        return GraphCheck {
            errors: vec![GraphDiagnostic {
                node: None,
                title: String::new(),
                pin: None,
                message: e,
            }],
            ..GraphCheck::default()
        };
    }
    let compiled: Result<GraphShader, Vec<GraphDiagnostic>> = if function {
        compile_with_functions(&function_preview(graph), load)
    } else {
        compile_with_functions(graph, load)
    };
    let shader = match compiled {
        Ok(s) => s,
        Err(errors) => {
            return GraphCheck {
                errors,
                ..GraphCheck::default()
            };
        }
    };
    let mut check = GraphCheck {
        params: shader.params.clone(),
        textures: shader.textures.clone(),
        types: shader.types.clone(),
        ..GraphCheck::default()
    };
    if shader.uses_opacity {
        check.notes.push(
            "Opacity shows on materials whose Alpha mode is Blend (Create Material sets it)."
                .into(),
        );
    }
    if let Err(e) = custom_shader::compile(&shader.source) {
        let node = e.line().and_then(|l| shader.node_at_line(l));
        let title = node
            .and_then(|id| graph.node(id))
            .map_or_else(String::new, |n| {
                ember_runtime::core::material_graph::node_title(&n.kind)
            });
        let message = describe_graph("", &shader, &e);
        let message = message
            .split_once(": ")
            .map_or(message.as_str(), |(_, m)| m)
            .to_string();
        check.errors.push(GraphDiagnostic {
            node,
            title,
            pin: None,
            message,
        });
        return check;
    }
    check.wgsl = shader.source;
    check
}

/// The graph a new graph asset starts as: a colour and two numbers wired to the output,
/// so the first thing an artist sees is a working, tweakable material.
#[must_use]
pub fn starter_graph() -> MaterialGraph {
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap_or(1);
    let color = g.add_node(
        NodeKind::ColorParameter {
            name: "base_color".into(),
            default: Vec3::new(0.8, 0.8, 0.8),
            group: "Surface".into(),
        },
        Vec2::new(40.0, 0.0),
    );
    let rough = g.add_node(
        NodeKind::ScalarParameter {
            name: "roughness".into(),
            default: 0.5,
            min: 0.0,
            max: 1.0,
            group: "Surface".into(),
        },
        Vec2::new(40.0, 110.0),
    );
    if let (Ok(c), Ok(r)) = (color, rough) {
        let _ = g.connect(c, "rgb", out, "base_color");
        let _ = g.connect(r, "value", out, "roughness");
    }
    g
}

/// The material asset path made from graph `graph` (`materials/lava.matgraph` →
/// `materials/lava.material.ron`).
#[must_use]
pub fn material_path_for(graph: &str) -> String {
    let stem = graph
        .strip_suffix(ember_runtime::core::material_graph::MATERIAL_GRAPH_EXTENSION)
        .unwrap_or(graph);
    format!("{stem}{}", lookdev::MATERIAL_EXTENSION)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl EditorCore {
    /// Reads material function `path` for compiling (any graph path is refused).
    fn load_function(&self, path: &str) -> Result<MaterialGraph, String> {
        let p = function_path(path).map_err(|e| e.to_string())?;
        ember_runtime::material_shaders::read_graph(self.assets.as_ref(), &p)
    }

    /// Checks `graph`, stored at `path` (a material function when the path is a
    /// `.matfunc`), with the project's material functions (see [`check_graph_with`]).
    pub fn check_graph_at(&self, path: &str, graph: &MaterialGraph) -> GraphCheck {
        check_graph_with(graph, is_function_path(path), &mut |p| {
            self.load_function(p)
        })
    }

    /// Updates the interface copies of `graph`'s Function nodes from the current
    /// function files (dropping links to pins that are gone). Returns whether anything
    /// changed.
    pub fn refresh_function_calls(&self, graph: &mut MaterialGraph) -> bool {
        refresh_calls(graph, &mut |p| self.load_function(p))
    }

    /// The project's material functions with their interfaces (functions whose file
    /// cannot be read or whose interface is invalid are left out), sorted by path.
    pub fn material_functions(&self) -> Vec<(String, FunctionSignature)> {
        let mut out: Vec<(String, FunctionSignature)> = self
            .assets
            .list()
            .into_iter()
            .filter(|p| is_function_path(p))
            .filter_map(|p| {
                let sig = self
                    .load_function(&p)
                    .ok()
                    .and_then(|g| signature(&g).ok())?;
                Some((p, sig))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// A Function node kind calling `function` (with its current interface).
    pub fn function_call(&self, function: &str) -> EditorResult<NodeKind> {
        let path = function_path(function).map_err(|e| invalid(e.to_string()))?;
        let g = self.load_function(&path).map_err(invalid)?;
        let sig = signature(&g).map_err(|e| invalid(format!("{path}: {e}")))?;
        Ok(NodeKind::Function(FunctionCall::new(&path, &sig)))
    }

    /// Creates the material function `path`: a pass-through (one input, one output), or a
    /// material layer (a Make Attributes node with tint and roughness inputs feeding an
    /// attributes output). Fails when the file exists. Undoable.
    pub fn create_material_function(&mut self, path: &str, layer: bool) -> EditorResult<String> {
        let path = function_path(path).map_err(|e| invalid(e.to_string()))?;
        if self.assets.exists(&path) {
            return Err(invalid(format!("`{path}` already exists")));
        }
        let label = format!("Create {}", file_name(&path));
        self.write_material_graph(&path, &new_function(layer), &label)?;
        self.log
            .info("editor", format!("created material function {path}"));
        Ok(path)
    }

    /// Reads and parses the material graph or material function `path`.
    pub fn read_material_graph(&self, path: &str) -> EditorResult<MaterialGraph> {
        let path = editable_graph_path(path)?;
        if self
            .assets
            .size(&path)
            .is_some_and(|n| n > MAX_GRAPH_BYTES as u64)
        {
            return Err(invalid(format!("material graph `{path}` is too large")));
        }
        let bytes = self
            .assets
            .read(&path)
            .map_err(|e| invalid(e.to_string()))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| invalid(format!("material graph `{path}` is not UTF-8 text")))?;
        parse_graph(&text).map_err(|e| invalid(format!("{path}: {e}")))
    }

    /// Checks the material graph file `path` (see [`EditorCore::check_graph_at`]).
    pub fn check_material_graph(&self, path: &str) -> EditorResult<GraphCheck> {
        Ok(self.check_graph_at(path, &self.read_material_graph(path)?))
    }

    /// Writes `graph` to `path` as one undo step labelled `label` (empty: "Edit <file>").
    /// Graphs that do not compile are saved; only graphs beyond the size limits are
    /// refused. Returns the check of the written graph.
    pub fn write_material_graph(
        &mut self,
        path: &str,
        graph: &MaterialGraph,
        label: &str,
    ) -> EditorResult<MaterialGraphWrite> {
        let path = editable_graph_path(path)?;
        graph.check_limits().map_err(|e| invalid(e.to_string()))?;
        let text = graph_to_ron(graph).map_err(|e| invalid(e.to_string()))?;
        if text.len() > MAX_GRAPH_BYTES {
            return Err(invalid(format!(
                "the graph is too large ({} bytes, at most {MAX_GRAPH_BYTES})",
                text.len()
            )));
        }
        let before = self.assets.read(&path).ok();
        let changed = before.as_deref() != Some(text.as_bytes());
        if changed {
            self.write_asset_text(&path, &text)?;
            let label = if label.is_empty() {
                format!("Edit {}", file_name(&path))
            } else {
                label.to_string()
            };
            let file = FileChange {
                path: path.clone(),
                before,
                after: Some(text.into_bytes()),
            };
            if let Some(change) = Change::files_only(label, vec![file]) {
                self.history.push(change);
            }
        }
        Ok(MaterialGraphWrite {
            check: self.check_graph_at(&path, graph),
            path,
            changed,
        })
    }

    /// Creates the material graph `path` (the starter graph, or `graph`). Fails when the
    /// file exists. Undoable.
    pub fn create_material_graph(
        &mut self,
        path: &str,
        graph: Option<&MaterialGraph>,
    ) -> EditorResult<String> {
        let path = editable_graph_path(path)?;
        if self.assets.exists(&path) {
            return Err(invalid(format!("`{path}` already exists")));
        }
        let graph = graph.cloned().unwrap_or_else(|| {
            if is_function_path(&path) {
                new_function(false)
            } else {
                starter_graph()
            }
        });
        let label = format!("Create {}", file_name(&path));
        self.write_material_graph(&path, &graph, &label)?;
        self.log
            .info("editor", format!("created material graph {path}"));
        Ok(path)
    }

    /// Makes a material asset that uses graph `graph` (`material`: its path, default next
    /// to the graph): its shader is the graph, its parameters are exposed to material
    /// instances under their groups, texture parameters get their defaults, and the alpha
    /// mode suits the graph (Mask for an Opacity Mask, Blend for an Opacity). Undoable.
    /// Fails when the material exists.
    pub fn create_material_from_graph(
        &mut self,
        graph: &str,
        material: Option<&str>,
    ) -> EditorResult<String> {
        let graph = graph_path(graph).map_err(|e| invalid(e.to_string()))?;
        let g = self.read_material_graph(&graph)?;
        let path = match material.filter(|m| !m.is_empty()) {
            Some(m) => lookdev::material_path(m).map_err(|e| invalid(e.to_string()))?,
            None => {
                let first = material_path_for(&graph);
                if self.assets.exists(&first) {
                    let stem = first
                        .strip_suffix(lookdev::MATERIAL_EXTENSION)
                        .unwrap_or(&first)
                        .to_string();
                    (2..1000)
                        .map(|i| format!("{stem}_{i}{}", lookdev::MATERIAL_EXTENSION))
                        .find(|p| !self.assets.exists(p))
                        .unwrap_or(first)
                } else {
                    first
                }
            }
        };
        if self.assets.exists(&path) {
            return Err(invalid(format!("material asset `{path}` already exists")));
        }
        let shader = compile_with_functions(&g, &mut |p| self.load_function(p)).ok();
        let mut m = Material {
            shader: Some(graph.clone()),
            shader_textures: g.default_textures(),
            ..Material::default()
        };
        if let Some(shader) = &shader {
            if shader.alpha_clip {
                m.alpha_mode = ember_runtime::core::AlphaMode::Mask(0.5);
            } else if shader.uses_opacity {
                m.alpha_mode = ember_runtime::core::AlphaMode::Blend;
            }
            let mut seen = BTreeSet::new();
            for p in &shader.params {
                if seen.insert(p.name.clone()) {
                    m.parameters.push(MaterialParameter::new(
                        &format!("shader_params.{}", p.name),
                        &ember_runtime::core::material_instance::field_label(&p.name),
                        &p.group,
                    ));
                }
            }
            for t in &shader.textures {
                if seen.insert(t.name.clone()) {
                    m.parameters.push(MaterialParameter::new(
                        &format!("shader_textures.{}", t.name),
                        &ember_runtime::core::material_instance::field_label(&t.name),
                        &t.group,
                    ));
                }
            }
        }
        let text = lookdev::material_to_ron(&m).map_err(|e| invalid(e.to_string()))?;
        self.write_asset_text(&path, &text)?;
        let file = FileChange {
            path: path.clone(),
            before: None,
            after: Some(text.into_bytes()),
        };
        if let Some(change) = Change::files_only(format!("Create {}", file_name(&path)), vec![file])
        {
            self.history.push(change);
        }
        self.log
            .info("editor", format!("created material {path} from {graph}"));
        Ok(path)
    }

    /// Material graphs and functions of the project that call function `function`
    /// directly, sorted.
    pub fn function_users(&self, function: &str) -> Vec<String> {
        let Ok(function) = function_path(function) else {
            return Vec::new();
        };
        let mut out: Vec<String> = self
            .assets
            .list()
            .into_iter()
            .filter(|p| {
                ember_runtime::core::material_graph::is_graph_path(p) || is_function_path(p)
            })
            .filter(|p| {
                self.read_material_graph(p).is_ok_and(|g| {
                    g.nodes
                        .iter()
                        .any(|n| matches!(&n.kind, NodeKind::Function(c) if c.path == function))
                })
            })
            .collect();
        out.sort();
        out
    }

    /// Material assets of the project whose shader is graph `graph`.
    pub fn material_graph_users(&self, graph: &str) -> Vec<String> {
        let Ok(graph) = graph_path(graph) else {
            return Vec::new();
        };
        let mut out: Vec<String> = self
            .assets
            .list()
            .into_iter()
            .filter(|p| p.ends_with(lookdev::MATERIAL_EXTENSION))
            .filter(|p| {
                self.read_material(p)
                    .is_ok_and(|m| m.shader.as_deref() == Some(graph.as_str()))
            })
            .collect();
        out.sort();
        out
    }
}

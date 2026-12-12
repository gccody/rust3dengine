//! Material functions (`.matfunc`): reusable pieces of material graphs, the counterpart
//! of Unreal's Material Functions and Shader Graph's Sub Graphs.
//!
//! A technical artist builds "a triplanar rock", "moss on top" or "a heat-haze UV wobble"
//! once and uses it in every material; copying the same twenty nodes into each graph (and
//! fixing each copy) is what made testers ask for functions. A function file is a
//! [`MaterialGraph`] whose interface is its **Function Input** and **Function Output**
//! nodes (in node order, at most [`MAX_FUNCTION_PINS`] of each); a graph uses it through a
//! **Function** node ([`NodeKind::Function`]) whose pins are those inputs and outputs.
//!
//! Functions are *inlined* before compiling ([`expand_functions`]): every call is replaced
//! by a copy of the function's nodes with fresh ids, its inputs fed by what the call's pins
//! were connected to and its outputs feeding what the call's outputs fed. The Function
//! Input and Output nodes stay in the copy as typed pass-throughs, so a value entering a
//! function converts exactly as it would entering the call's pin. Functions may call
//! functions (at most [`MAX_FUNCTION_DEPTH`] deep; a function calling itself is an error),
//! and any problem inside one is reported on the call node in the graph being compiled.
//!
//! **Material layers** build on the same pieces: a function whose output is of type
//! [`ValueType::Attributes`] is a layer (a whole surface: base colour, metallic,
//! roughness, normal, emissive, occlusion), **Layer Blend** mixes two layers by a mask
//! and the Material Output's **Material Attributes** pin takes the result.
//!
//! The call node keeps a copy of the function's interface ([`FunctionCall`]) so a graph
//! shows its pins without reading other files; [`refresh_calls`] brings those copies up
//! to date when a function changes.

use std::collections::{BTreeMap, BTreeSet};

use glam::{Vec2, Vec4};
use serde::{Deserialize, Serialize};

use super::compile::{GraphDiagnostic, GraphShader, compile};
use super::nodes::PinDefault;
use super::{GraphLink, GraphNode, MaterialGraph, MaterialGraphError, NodeKind, ValueType};

/// File extension of material function assets.
pub const MATERIAL_FUNCTION_EXTENSION: &str = ".matfunc";
/// Most inputs (and most outputs) of a material function.
pub const MAX_FUNCTION_PINS: usize = 8;
/// Deepest chain of functions calling functions.
pub const MAX_FUNCTION_DEPTH: usize = 8;
/// Most nodes a graph may have once its functions are inlined.
const MAX_EXPANDED_NODES: usize = 4096;

/// Pin names of a call's inputs, by position.
pub(crate) const IN_PINS: [&str; MAX_FUNCTION_PINS] =
    ["in1", "in2", "in3", "in4", "in5", "in6", "in7", "in8"];
/// Fallback labels of a call's inputs (the panel shows the function's own names).
pub(crate) const IN_LABELS: [&str; MAX_FUNCTION_PINS] = [
    "In 1", "In 2", "In 3", "In 4", "In 5", "In 6", "In 7", "In 8",
];
/// Pin names of a call's outputs, by position.
pub(crate) const OUT_PINS: [&str; MAX_FUNCTION_PINS] = [
    "out1", "out2", "out3", "out4", "out5", "out6", "out7", "out8",
];
/// Fallback labels of a call's outputs.
pub(crate) const OUT_LABELS: [&str; MAX_FUNCTION_PINS] = [
    "Out 1", "Out 2", "Out 3", "Out 4", "Out 5", "Out 6", "Out 7", "Out 8",
];

/// What a function input reads when the call leaves it unconnected.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum FunctionDefault {
    /// A constant (only the input's components are used).
    Value(Vec4),
    /// The mesh's UVs.
    Uv,
    /// The world position.
    WorldPosition,
    /// The world normal.
    WorldNormal,
    /// The time in seconds.
    Time,
}

impl Default for FunctionDefault {
    fn default() -> Self {
        Self::Value(Vec4::ZERO)
    }
}

impl FunctionDefault {
    /// Every choice with its label (the constant first).
    pub const CHOICES: [(Self, &'static str); 5] = [
        (Self::Value(Vec4::ZERO), "Constant"),
        (Self::Uv, "Mesh UVs"),
        (Self::WorldPosition, "World position"),
        (Self::WorldNormal, "World normal"),
        (Self::Time, "Time"),
    ];

    /// The pin default of an input of type `ty` (textures and attributes have none:
    /// they must be connected).
    #[must_use]
    pub fn pin_default(self, ty: ValueType) -> PinDefault {
        if matches!(ty, ValueType::Texture | ValueType::Attributes) {
            return PinDefault::Required;
        }
        match self {
            Self::Value(v) => PinDefault::Value(v.to_array()),
            Self::Uv => PinDefault::Uv,
            Self::WorldPosition => PinDefault::WorldPosition,
            Self::WorldNormal => PinDefault::WorldNormal,
            Self::Time => PinDefault::Time,
        }
    }

    /// The numbers stored (checked for finiteness).
    #[must_use]
    pub fn numbers(self) -> Vec<f32> {
        match self {
            Self::Value(v) => v.to_array().to_vec(),
            _ => Vec::new(),
        }
    }

    /// Index in [`FunctionDefault::CHOICES`].
    #[must_use]
    pub fn choice(self) -> usize {
        match self {
            Self::Value(_) => 0,
            Self::Uv => 1,
            Self::WorldPosition => 2,
            Self::WorldNormal => 3,
            Self::Time => 4,
        }
    }
}

/// One input or output of a material function.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionPin {
    /// Its name.
    pub name: String,
    /// Its type.
    pub ty: ValueType,
    /// What an unconnected input reads (unused for outputs).
    #[serde(default)]
    pub default: FunctionDefault,
}

/// A Function node: which function it calls and the interface it had when the graph
/// last saw it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionCall {
    /// The `.matfunc` (project path).
    pub path: String,
    /// Its inputs, in order (pins `in1`, `in2`, …).
    #[serde(default)]
    pub inputs: Vec<FunctionPin>,
    /// Its outputs, in order (pins `out1`, `out2`, …).
    #[serde(default)]
    pub outputs: Vec<FunctionPin>,
}

impl FunctionCall {
    /// The function's name: its file name without the extension.
    #[must_use]
    pub fn name(&self) -> &str {
        let file = self.path.rsplit('/').next().unwrap_or(&self.path);
        let cut = file.len().saturating_sub(MATERIAL_FUNCTION_EXTENSION.len());
        if is_function_path(file) && file.is_char_boundary(cut) {
            &file[..cut]
        } else {
            file
        }
    }

    /// A call of the function at `path` with the interface `sig`.
    #[must_use]
    pub fn new(path: &str, sig: &FunctionSignature) -> Self {
        Self {
            path: path.to_string(),
            inputs: sig.inputs.clone(),
            outputs: sig.outputs.clone(),
        }
    }

    /// The label of pin `pin` (`in2` → the second input's name), if it is one of the
    /// call's.
    #[must_use]
    pub fn pin_label(&self, pin: &str) -> Option<&str> {
        if let Some(i) = IN_PINS.iter().position(|p| *p == pin) {
            return self.inputs.get(i).map(|p| p.name.as_str());
        }
        let i = OUT_PINS.iter().position(|p| *p == pin)?;
        self.outputs.get(i).map(|p| p.name.as_str())
    }
}

/// The interface of a material function.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FunctionSignature {
    /// Inputs in node order.
    pub inputs: Vec<FunctionPin>,
    /// Outputs in node order.
    pub outputs: Vec<FunctionPin>,
}

/// Whether `path` names a material function (by extension).
#[must_use]
pub fn is_function_path(path: &str) -> bool {
    path.to_ascii_lowercase()
        .ends_with(MATERIAL_FUNCTION_EXTENSION)
}

/// Normalizes `path` and checks that it names a material function.
///
/// # Errors
/// [`MaterialGraphError::BadPath`] otherwise.
pub fn function_path(path: &str) -> Result<String, MaterialGraphError> {
    let p = crate::assets::normalize_path(path)
        .map_err(|_| MaterialGraphError::BadPath(path.to_string()))?;
    let file = p.rsplit('/').next().unwrap_or("");
    if is_function_path(file) && file.len() > MATERIAL_FUNCTION_EXTENSION.len() {
        Ok(p)
    } else {
        Err(MaterialGraphError::BadPath(path.to_string()))
    }
}

/// A new function: one float input wired to one float output, or, for a `layer`, a
/// Make Attributes node (base colour and roughness parameters wired in) feeding an
/// attributes output.
#[must_use]
pub fn new_function(layer: bool) -> MaterialGraph {
    let mut g = MaterialGraph {
        description: String::new(),
        nodes: Vec::new(),
        ..MaterialGraph::default()
    };
    if layer {
        g.description = "A material layer: blend it with others using Layer Blend".into();
        g.nodes.push(GraphNode::new(
            1,
            NodeKind::FunctionInput {
                name: "Tint".into(),
                ty: ValueType::Vec3,
                default: FunctionDefault::Value(Vec4::new(0.8, 0.8, 0.8, 0.0)),
            },
            Vec2::new(0.0, 0.0),
        ));
        g.nodes.push(GraphNode::new(
            2,
            NodeKind::FunctionInput {
                name: "Roughness".into(),
                ty: ValueType::Float,
                default: FunctionDefault::Value(Vec4::splat(0.6)),
            },
            Vec2::new(0.0, 120.0),
        ));
        g.nodes.push(GraphNode::new(
            3,
            NodeKind::MakeAttributes,
            Vec2::new(240.0, 0.0),
        ));
        g.nodes.push(GraphNode::new(
            4,
            NodeKind::FunctionOutput {
                name: "Layer".into(),
                ty: ValueType::Attributes,
            },
            Vec2::new(480.0, 0.0),
        ));
        for (from, to, input) in [(1, 3, "base_color"), (2, 3, "roughness")] {
            g.links.push(GraphLink {
                from,
                output: "value".into(),
                to,
                input: input.into(),
            });
        }
        g.links.push(GraphLink {
            from: 3,
            output: "attributes".into(),
            to: 4,
            input: "value".into(),
        });
    } else {
        g.nodes.push(GraphNode::new(
            1,
            NodeKind::FunctionInput {
                name: "In".into(),
                ty: ValueType::Float,
                default: FunctionDefault::Value(Vec4::splat(0.5)),
            },
            Vec2::new(0.0, 0.0),
        ));
        g.nodes.push(GraphNode::new(
            2,
            NodeKind::FunctionOutput {
                name: "Out".into(),
                ty: ValueType::Float,
            },
            Vec2::new(320.0, 0.0),
        ));
        g.links.push(GraphLink {
            from: 1,
            output: "value".into(),
            to: 2,
            input: "value".into(),
        });
    }
    g
}

/// The interface of a function graph: its Function Input and Output nodes, in node order.
///
/// # Errors
/// No output, more than [`MAX_FUNCTION_PINS`] of either, an empty or repeated name, or a
/// Material Output inside the function.
pub fn signature(graph: &MaterialGraph) -> Result<FunctionSignature, String> {
    let mut sig = FunctionSignature::default();
    for n in &graph.nodes {
        match &n.kind {
            NodeKind::FunctionInput { name, ty, default } => sig.inputs.push(FunctionPin {
                name: name.clone(),
                ty: *ty,
                default: *default,
            }),
            NodeKind::FunctionOutput { name, ty } => sig.outputs.push(FunctionPin {
                name: name.clone(),
                ty: *ty,
                default: FunctionDefault::default(),
            }),
            NodeKind::Output => {
                return Err(
                    "a material function has no Material Output: give it Function Output nodes"
                        .into(),
                );
            }
            _ => {}
        }
    }
    if sig.outputs.is_empty() {
        return Err("the function has no Function Output node".into());
    }
    for (what, pins) in [("inputs", &sig.inputs), ("outputs", &sig.outputs)] {
        if pins.len() > MAX_FUNCTION_PINS {
            return Err(format!(
                "a function has at most {MAX_FUNCTION_PINS} {what} ({} here)",
                pins.len()
            ));
        }
        let mut seen = BTreeSet::new();
        for p in pins {
            if p.name.trim().is_empty() {
                return Err(format!("one of the function's {what} has no name"));
            }
            if !seen.insert(p.name.as_str()) {
                return Err(format!("two {what} are both named `{}`", p.name));
            }
        }
    }
    Ok(sig)
}

/// A graph that previews function `graph`: its first output shown on a Material Output
/// (as the base colour, or as the whole surface for a layer); unconnected inputs read
/// their defaults or previews.
#[must_use]
pub fn function_preview(graph: &MaterialGraph) -> MaterialGraph {
    let mut g = graph.clone();
    g.nodes.retain(|n| n.kind != NodeKind::Output);
    let first = g.nodes.iter().find_map(|n| match &n.kind {
        NodeKind::FunctionOutput { ty, .. } => Some((n.id, *ty)),
        _ => None,
    });
    let out = g.next_id();
    g.nodes
        .push(GraphNode::new(out, NodeKind::Output, Vec2::new(0.0, 0.0)));
    if let Some((id, ty)) = first {
        g.links.push(GraphLink {
            from: id,
            output: "value".into(),
            to: out,
            input: if ty == ValueType::Attributes {
                "attributes".into()
            } else {
                "base_color".into()
            },
        });
    }
    g
}

/// Brings every Function node of `graph` up to date with its function's current
/// interface (read through `load`), dropping links to pins the function no longer has.
/// Calls whose function cannot be read are left alone. Returns whether anything changed.
pub fn refresh_calls(
    graph: &mut MaterialGraph,
    load: &mut dyn FnMut(&str) -> Result<MaterialGraph, String>,
) -> bool {
    let mut changed = false;
    for i in 0..graph.nodes.len() {
        let NodeKind::Function(call) = &graph.nodes[i].kind else {
            continue;
        };
        let Ok(sig) = load(&call.path).and_then(|f| signature(&f)) else {
            continue;
        };
        if call.inputs == sig.inputs && call.outputs == sig.outputs {
            continue;
        }
        let id = graph.nodes[i].id;
        let (n_in, n_out) = (sig.inputs.len(), sig.outputs.len());
        let path = call.path.clone();
        graph.nodes[i].kind = NodeKind::Function(FunctionCall::new(&path, &sig));
        graph.nodes[i]
            .values
            .retain(|k, _| IN_PINS[..n_in].contains(&k.as_str()));
        graph.links.retain(|l| {
            !(l.to == id && !IN_PINS[..n_in].contains(&l.input.as_str())
                || l.from == id && !OUT_PINS[..n_out].contains(&l.output.as_str()))
        });
        changed = true;
    }
    changed
}

/// A graph whose functions were inlined, and where each inlined node came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Expanded {
    /// The graph without Function nodes.
    pub graph: MaterialGraph,
    /// Inlined node id → the call node of the original graph it belongs to.
    pub origin: BTreeMap<u32, u32>,
    /// Every function file read, sorted.
    pub functions: Vec<String>,
}

fn diag(node: u32, title: String, message: impl Into<String>) -> GraphDiagnostic {
    GraphDiagnostic {
        node: Some(node),
        title,
        pin: None,
        message: message.into(),
    }
}

/// Inlines every Function node of `graph` (recursively), reading functions through
/// `load`.
///
/// # Errors
/// Problems on the call nodes: unreadable functions, a function calling itself, chains
/// deeper than [`MAX_FUNCTION_DEPTH`], invalid interfaces, links to pins the function no
/// longer has, graphs grown beyond 4096 nodes.
pub fn expand_functions(
    graph: &MaterialGraph,
    load: &mut dyn FnMut(&str) -> Result<MaterialGraph, String>,
) -> Result<Expanded, Vec<GraphDiagnostic>> {
    let mut functions = BTreeSet::new();
    let mut stack = Vec::new();
    let mut diags = Vec::new();
    let mut out = graph.clone();
    let mut origin = BTreeMap::new();
    let calls: Vec<u32> = graph
        .nodes
        .iter()
        .filter(|n| matches!(n.kind, NodeKind::Function(_)))
        .map(|n| n.id)
        .collect();
    for call in calls {
        let title = graph
            .node(call)
            .map_or_else(String::new, |n| super::node_title(&n.kind));
        match inline_call(&mut out, call, load, &mut stack, &mut functions) {
            Ok(ids) => {
                for id in ids {
                    origin.insert(id, call);
                }
            }
            Err(m) => diags.push(diag(call, title, m)),
        }
    }
    if out.nodes.len() > MAX_EXPANDED_NODES {
        diags.push(GraphDiagnostic {
            node: None,
            title: String::new(),
            pin: None,
            message: format!(
                "with its functions inlined the graph has more than {MAX_EXPANDED_NODES} nodes"
            ),
        });
    }
    if diags.is_empty() {
        Ok(Expanded {
            graph: out,
            origin,
            functions: functions.into_iter().collect(),
        })
    } else {
        Err(diags)
    }
}

/// A function read for inlining: its nodes (its own calls inlined), its interface, and
/// the ids of its Function Input and Output nodes in interface order (the inlined
/// calls' input and output nodes are not part of it).
struct Loaded {
    graph: MaterialGraph,
    sig: FunctionSignature,
    inputs: Vec<u32>,
    outputs: Vec<u32>,
}

/// Reads function `path` with its own calls inlined.
fn load_expanded(
    path: &str,
    load: &mut dyn FnMut(&str) -> Result<MaterialGraph, String>,
    stack: &mut Vec<String>,
    functions: &mut BTreeSet<String>,
) -> Result<Loaded, String> {
    if stack.iter().any(|p| p == path) {
        return Err(format!(
            "{} calls itself ({} → {path})",
            path,
            stack.join(" → ")
        ));
    }
    if stack.len() >= MAX_FUNCTION_DEPTH {
        return Err(format!(
            "functions call functions more than {MAX_FUNCTION_DEPTH} deep"
        ));
    }
    functions.insert(path.to_string());
    let mut f = load(path).map_err(|e| format!("cannot read the function: {e}"))?;
    let sig = signature(&f)?;
    let ids = |pick: fn(&NodeKind) -> bool| -> Vec<u32> {
        f.nodes
            .iter()
            .filter(|n| pick(&n.kind))
            .map(|n| n.id)
            .collect()
    };
    let inputs = ids(|k| matches!(k, NodeKind::FunctionInput { .. }));
    let outputs = ids(|k| matches!(k, NodeKind::FunctionOutput { .. }));
    let calls: Vec<u32> = f
        .nodes
        .iter()
        .filter(|n| matches!(n.kind, NodeKind::Function(_)))
        .map(|n| n.id)
        .collect();
    stack.push(path.to_string());
    let mut result = Ok(());
    for call in calls {
        if let Err(e) = inline_call(&mut f, call, load, stack, functions) {
            result = Err(e);
            break;
        }
        if f.nodes.len() > MAX_EXPANDED_NODES {
            result = Err(format!(
                "inlined, the function has more than {MAX_EXPANDED_NODES} nodes"
            ));
            break;
        }
    }
    stack.pop();
    result.map(|()| Loaded {
        graph: f,
        sig,
        inputs,
        outputs,
    })
}

/// Replaces call node `call` of `g` by the function's nodes. Returns the new node ids.
fn inline_call(
    g: &mut MaterialGraph,
    call: u32,
    load: &mut dyn FnMut(&str) -> Result<MaterialGraph, String>,
    stack: &mut Vec<String>,
    functions: &mut BTreeSet<String>,
) -> Result<Vec<u32>, String> {
    let Some(node) = g.node(call).cloned() else {
        return Ok(Vec::new());
    };
    let NodeKind::Function(c) = &node.kind else {
        return Ok(Vec::new());
    };
    let path = crate::assets::normalize_path(&c.path)
        .map_err(|_| format!("`{}` is not a project path", c.path))?;
    let loaded =
        load_expanded(&path, load, stack, functions).map_err(|e| format!("{}: {e}", c.name()))?;
    let (f, sig) = (&loaded.graph, &loaded.sig);
    // Fresh ids above every id in use.
    let base = g.next_id();
    let remap: BTreeMap<u32, u32> = f
        .nodes
        .iter()
        .zip(base..)
        .map(|(n, id)| (n.id, id))
        .collect();
    let inputs: Vec<u32> = loaded.inputs.iter().map(|i| remap[i]).collect();
    let outputs: Vec<u32> = loaded.outputs.iter().map(|i| remap[i]).collect();
    // What the call's pins were connected to, and the constants it set.
    let mut fed: BTreeMap<usize, GraphLink> = BTreeMap::new();
    for l in g.links.iter().filter(|l| l.to == call) {
        let Some(i) = IN_PINS.iter().position(|p| *p == l.input) else {
            return Err(format!("{} has no input `{}`", c.name(), l.input));
        };
        if i >= sig.inputs.len() {
            return Err(format!(
                "{} has no input {} any more: reconnect the call",
                c.name(),
                i + 1
            ));
        }
        fed.insert(i, l.clone());
    }
    for l in g.links.iter().filter(|l| l.from == call) {
        let Some(i) = OUT_PINS.iter().position(|p| *p == l.output) else {
            return Err(format!("{} has no output `{}`", c.name(), l.output));
        };
        if i >= sig.outputs.len() {
            return Err(format!(
                "{} has no output {} any more: reconnect the call",
                c.name(),
                i + 1
            ));
        }
    }
    let mut new_nodes: Vec<GraphNode> = f
        .nodes
        .iter()
        .map(|n| {
            let mut m = n.clone();
            m.id = remap[&n.id];
            m
        })
        .collect();
    let mut new_links: Vec<GraphLink> = f
        .links
        .iter()
        .filter_map(|l| {
            Some(GraphLink {
                from: *remap.get(&l.from)?,
                output: l.output.clone(),
                to: *remap.get(&l.to)?,
                input: l.input.clone(),
            })
        })
        .collect();
    for (i, input) in inputs.iter().enumerate() {
        let constant = node.values.get(IN_PINS[i]).copied();
        if let Some(outer) = fed.get(&i) {
            // The call's connection replaces the function's preview.
            new_links.retain(|l| !(l.to == *input && l.input == "value"));
            new_links.push(GraphLink {
                from: outer.from,
                output: outer.output.clone(),
                to: *input,
                input: "value".into(),
            });
        } else if let Some(v) = constant {
            new_links.retain(|l| !(l.to == *input && l.input == "value"));
            if let Some(n) = new_nodes.iter_mut().find(|n| n.id == *input) {
                n.values.insert("value".into(), v);
            }
        }
    }
    // The call's outputs now come out of the function's output nodes.
    for l in &mut g.links {
        if l.from == call
            && let Some(i) = OUT_PINS.iter().position(|p| *p == l.output)
            && let Some(o) = outputs.get(i)
        {
            l.from = *o;
            l.output = "value".into();
        }
    }
    g.links.retain(|l| l.to != call);
    g.nodes.retain(|n| n.id != call);
    let ids: Vec<u32> = new_nodes.iter().map(|n| n.id).collect();
    g.nodes.append(&mut new_nodes);
    g.links.append(&mut new_links);
    Ok(ids)
}

/// Compiles `graph` with its material functions (read through `load`) inlined. Problems
/// inside a function are reported on its call node; the generated lines of inlined nodes
/// map to the call node too. The shader lists the functions it read.
///
/// # Errors
/// Every problem found (see [`compile`] and [`expand_functions`]).
pub fn compile_with_functions(
    graph: &MaterialGraph,
    load: &mut dyn FnMut(&str) -> Result<MaterialGraph, String>,
) -> Result<GraphShader, Vec<GraphDiagnostic>> {
    let expanded = expand_functions(graph, load)?;
    let title_of = |id: u32| {
        graph
            .node(id)
            .map_or_else(String::new, |n| super::node_title(&n.kind))
    };
    let to_call = |d: GraphDiagnostic| match d.node.and_then(|n| expanded.origin.get(&n)) {
        Some(&call) => {
            let pin = d.pin.map(|p| format!(" ({p})")).unwrap_or_default();
            diag(
                call,
                title_of(call),
                format!("inside, {}{pin}: {}", d.title, d.message),
            )
        }
        None => d,
    };
    match compile(&expanded.graph) {
        Ok(mut shader) => {
            for n in shader.line_nodes.iter_mut().flatten() {
                if let Some(&call) = expanded.origin.get(n) {
                    *n = call;
                }
            }
            shader.functions = expanded.functions;
            Ok(shader)
        }
        Err(diags) => {
            let mut out: Vec<GraphDiagnostic> = Vec::new();
            for d in diags.into_iter().map(to_call) {
                if !out.contains(&d) {
                    out.push(d);
                }
            }
            Err(out)
        }
    }
}

#[cfg(test)]
#[path = "functions_tests.rs"]
mod tests;

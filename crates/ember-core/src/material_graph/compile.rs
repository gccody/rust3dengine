//! The material graph compiler: type-checks a [`MaterialGraph`] and generates the WGSL of a
//! custom material shader (`docs/custom-shaders.md`) from it.
//!
//! The generated file declares the graph's parameters and textures as `// @param` and
//! `// @texture` lines and defines `surface` (everything but the World Position Offset)
//! and, when the offset is connected, `vertex`. Each node becomes one or a few `let`
//! statements named after the node id, so no statement comes near the custom shaders'
//! per-statement operator limit however large the graph, and every generated line is
//! recorded with the node it came from ([`GraphShader::node_at_line`]), so even an error
//! found later by the WGSL validator points at a node.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use glam::Vec4;
use serde::Serialize;

use super::nodes::{
    self, ATTRIBUTE_PINS, MaterialSlot, MathOp, NoiseKind, OUTPUT_PINS, PinClass, PinDefault,
};
use super::{GraphLink, GraphNode, MaterialGraph, NodeKind, TextureKind, ValueType};

/// Numbers available to a shader's parameters (the custom shaders' limit).
const PARAM_FLOATS: usize = 16;
/// Most textures of a shader (the custom shaders' limit).
const MAX_TEXTURES: usize = 4;
/// Longest parameter name (the custom shaders' limit).
const MAX_PARAM_NAME: usize = 32;

/// WGSL words a parameter cannot be named after.
const RESERVED: &[&str] = &[
    "alias",
    "break",
    "case",
    "const",
    "const_assert",
    "continue",
    "continuing",
    "default",
    "diagnostic",
    "discard",
    "else",
    "enable",
    "false",
    "fn",
    "for",
    "if",
    "let",
    "loop",
    "override",
    "requires",
    "return",
    "struct",
    "switch",
    "true",
    "var",
    "while",
    "f32",
    "f16",
    "i32",
    "u32",
    "bool",
    "vec2",
    "vec3",
    "vec4",
    "mat2x2",
    "mat3x3",
    "mat4x4",
    "array",
    "ptr",
    "sampler",
    "texture",
    "self",
    "super",
    "type",
    "unused",
];

/// A problem of a graph, tied to the node (and input pin) it is about where possible.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GraphDiagnostic {
    /// The node (`None`: the graph as a whole).
    pub node: Option<u32>,
    /// The node's title, for messages.
    pub title: String,
    /// The input pin, if the problem is about one.
    pub pin: Option<String>,
    /// What is wrong, phrased for the artist.
    pub message: String,
}

impl fmt::Display for GraphDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.node, &self.pin) {
            (Some(id), Some(pin)) => {
                write!(
                    f,
                    "{} (node {id}), input {pin}: {}",
                    self.title, self.message
                )
            }
            (Some(id), None) => write!(f, "{} (node {id}): {}", self.title, self.message),
            _ => f.write_str(&self.message),
        }
    }
}

/// A parameter the compiled graph declares.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GraphParamInfo {
    /// Name (the `shader_params` key).
    pub name: String,
    /// The custom-shader parameter kind (`float`, `vec4` or `color`).
    pub kind: &'static str,
    /// Default value.
    pub default: Vec4,
    /// Slider range of a scalar.
    pub range: Option<(f32, f32)>,
    /// Group material instances list it under.
    pub group: String,
    /// The node declaring it.
    pub node: u32,
}

/// A texture the compiled graph declares.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GraphTextureInfo {
    /// Name (the `shader_textures` key).
    pub name: String,
    /// How its texels are stored.
    pub kind: TextureKind,
    /// Texture new materials get.
    pub default: String,
    /// Group material instances list it under.
    pub group: String,
    /// The node declaring it.
    pub node: u32,
}

/// A compiled graph: the custom shader source and what it declares.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GraphShader {
    /// The WGSL custom shader.
    pub source: String,
    /// For each line of `source` (0-based), the node it was generated for.
    pub line_nodes: Vec<Option<u32>>,
    /// Parameters in declaration order.
    pub params: Vec<GraphParamInfo>,
    /// Textures in declaration order.
    pub textures: Vec<GraphTextureInfo>,
    /// The type of every output pin the shader uses, by `(node, pin)`.
    #[serde(skip)]
    pub types: BTreeMap<(u32, String), ValueType>,
    /// Whether the World Position Offset is connected (the shader has a `vertex` hook).
    pub moves_vertices: bool,
    /// Whether the Opacity Mask is connected (the shader cuts holes: `@alpha_clip`).
    pub alpha_clip: bool,
    /// Whether the Opacity is connected (needs a blended material to show).
    pub uses_opacity: bool,
    /// The material functions (`.matfunc`) inlined into it, sorted (see
    /// [`super::compile_with_functions`]); changing one changes the shader.
    pub functions: Vec<String>,
}

impl GraphShader {
    /// The node line `line` (1-based, as validators report it) of the source was
    /// generated for.
    #[must_use]
    pub fn node_at_line(&self, line: u32) -> Option<u32> {
        let i = usize::try_from(line).ok()?.checked_sub(1)?;
        self.line_nodes.get(i).copied().flatten()
    }
}

/// Where a texture is read from.
#[derive(Clone, Debug, PartialEq)]
enum TexRef {
    /// A `// @texture` of the shader (its WGSL constant), and whether it is a normal map.
    Shader { constant: String, normal: bool },
    /// One of the material's own slots.
    Material(MaterialSlot),
}

impl TexRef {
    /// The call sampling it at `uv` in `stage`.
    fn sample(&self, stage: Stage, uv: &str) -> String {
        let (func, slot) = match self {
            Self::Shader { constant, .. } => ("sample_texture", constant.as_str()),
            Self::Material(slot) => ("sample_material", slot.constant()),
        };
        match stage {
            Stage::Surface => format!("{func}({slot}, {uv})"),
            Stage::Vertex => format!("{func}_level({slot}, {uv}, 0.0)"),
        }
    }

    fn is_normal(&self) -> bool {
        match self {
            Self::Shader { normal, .. } => *normal,
            Self::Material(slot) => *slot == MaterialSlot::Normal,
        }
    }
}

/// A value flowing out of a pin.
#[derive(Clone, Debug, PartialEq)]
struct Value {
    ty: ValueType,
    expr: String,
    tex: Option<TexRef>,
}

impl Value {
    fn new(ty: ValueType, expr: impl Into<String>) -> Self {
        Self {
            ty,
            expr: expr.into(),
            tex: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Vertex,
    Surface,
}

/// Helper functions the generated code calls, emitted once when used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Helper {
    Hash,
    Gradient,
    Voronoi,
}

type Outputs = BTreeMap<&'static str, Value>;

/// One stage's generated statements.
struct StageGen {
    stage: Stage,
    lines: Vec<(String, Option<u32>)>,
    done: BTreeMap<u32, Option<Outputs>>,
    visiting: BTreeSet<u32>,
}

impl StageGen {
    fn new(stage: Stage) -> Self {
        Self {
            stage,
            lines: Vec::new(),
            done: BTreeMap::new(),
            visiting: BTreeSet::new(),
        }
    }

    fn emit(&mut self, node: u32, line: String) {
        self.lines.push((format!("    {line}"), Some(node)));
    }
}

struct Compiler<'g> {
    nodes: BTreeMap<u32, &'g GraphNode>,
    links: BTreeMap<(u32, &'g str), &'g GraphLink>,
    diags: Vec<GraphDiagnostic>,
    params: Vec<GraphParamInfo>,
    textures: Vec<GraphTextureInfo>,
    helpers: BTreeSet<Helper>,
    types: BTreeMap<(u32, String), ValueType>,
}

/// A WGSL `f32` literal for `v` (non-finite values become 0). Typed (`0.5f`), so a node
/// made only of constants still has a concrete type.
fn lit(v: f32) -> String {
    let v = if v.is_finite() { v } else { 0.0 };
    let s = format!("{v:?}f");
    if v < 0.0 { format!("({s})") } else { s }
}

/// A WGSL literal of type `ty` from the first components of `v`.
fn lit_of(ty: ValueType, v: Vec4) -> String {
    let a = v.to_array();
    match ty {
        ValueType::Float | ValueType::Texture => lit(a[0]),
        t => {
            let parts: Vec<String> = a[..t.components()].iter().map(|x| lit(*x)).collect();
            format!("{}({})", t.wgsl(), parts.join(", "))
        }
    }
}

/// `x` repeated as type `ty` (`f32(x)` for floats).
fn splat(ty: ValueType, x: f32) -> String {
    format!("{}({})", ty.wgsl(), lit(x))
}

fn var(id: u32) -> String {
    format!("mg_{id}")
}

fn valid_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.starts_with("__")
        && s != "_"
}

/// Finds room for `n` floats that does not cross a `vec4` row (the custom shaders'
/// parameter packing).
fn allocate(used: &mut [bool; PARAM_FLOATS], n: usize) -> bool {
    let start =
        (0..PARAM_FLOATS).find(|&start| start % 4 + n <= 4 && (start..start + n).all(|i| !used[i]));
    if let Some(start) = start {
        used[start..start + n].fill(true);
    }
    start.is_some()
}

impl<'g> Compiler<'g> {
    fn new(graph: &'g MaterialGraph) -> Self {
        Self {
            nodes: graph.nodes.iter().map(|n| (n.id, n)).collect(),
            links: graph
                .links
                .iter()
                .map(|l| ((l.to, l.input.as_str()), l))
                .collect(),
            diags: Vec::new(),
            params: Vec::new(),
            textures: Vec::new(),
            helpers: BTreeSet::new(),
            types: BTreeMap::new(),
        }
    }

    fn diag(&mut self, node: u32, pin: Option<&str>, message: impl Into<String>) {
        let title = self
            .nodes
            .get(&node)
            .map_or_else(String::new, |n| nodes::title(&n.kind));
        let pin_label = self.nodes.get(&node).and_then(|n| {
            let pin = pin?;
            nodes::inputs(&n.kind)
                .iter()
                .find(|p| p.name == pin)
                .map(|p| p.label.to_string())
                .or_else(|| Some(pin.to_string()))
        });
        let d = GraphDiagnostic {
            node: Some(node),
            title,
            pin: pin_label,
            message: message.into(),
        };
        if !self.diags.contains(&d) {
            self.diags.push(d);
        }
    }

    /// Converts `v` for input `pin` of `node` to `target`, reporting a refused conversion.
    fn conv(&mut self, node: u32, pin: &str, v: &Value, target: ValueType) -> Option<String> {
        match v.ty.convert(&v.expr, target) {
            Ok(e) => Some(e),
            Err(m) => {
                self.diag(node, Some(pin), m);
                None
            }
        }
    }

    /// The value arriving at every input of `node` (linked or default), by pin name.
    /// `None` when an upstream node failed or a required pin is unconnected (reported).
    fn inputs(
        &mut self,
        g: &mut StageGen,
        node: &'g GraphNode,
    ) -> Option<BTreeMap<&'static str, Value>> {
        let mut values = BTreeMap::new();
        let mut ok = true;
        for spec in nodes::inputs(&node.kind) {
            if let Some(link) = self.links.get(&(node.id, spec.name)).copied() {
                if !self.nodes.contains_key(&link.from) {
                    self.diag(
                        node.id,
                        Some(spec.name),
                        "is linked from a node that no longer exists",
                    );
                    ok = false;
                    continue;
                }
                match self.eval(g, link.from) {
                    Some(outs) => match outs.get(link.output.as_str()) {
                        Some(v) => {
                            values.insert(spec.name, v.clone());
                        }
                        None => {
                            let from_title = self
                                .nodes
                                .get(&link.from)
                                .map_or_else(String::new, |n| nodes::title(&n.kind));
                            self.diag(
                                node.id,
                                Some(spec.name),
                                format!("{from_title} has no output `{}`", link.output),
                            );
                            ok = false;
                        }
                    },
                    None => ok = false,
                }
                continue;
            }
            let v = match spec.default {
                PinDefault::Value(_) => {
                    let ty = match spec.class {
                        PinClass::Fixed(t) => t,
                        PinClass::Coords => ValueType::Vec3,
                        PinClass::Generic | PinClass::Any => ValueType::Float,
                    };
                    let value = node.input_value(&spec).unwrap_or(Vec4::ZERO);
                    Value::new(ty, lit_of(ty, value))
                }
                PinDefault::Uv => Value::new(ValueType::Vec2, "input.uv"),
                PinDefault::WorldPosition => Value::new(ValueType::Vec3, "input.position"),
                PinDefault::WorldNormal => Value::new(ValueType::Vec3, "input.normal"),
                PinDefault::Time => Value::new(ValueType::Float, "input.time"),
                PinDefault::Required => {
                    if node.kind != NodeKind::Output {
                        self.diag(node.id, Some(spec.name), "must be connected");
                        ok = false;
                    }
                    continue;
                }
            };
            values.insert(spec.name, v);
        }
        ok.then_some(values)
    }

    /// The outputs of node `id` in stage `g` (generating its statements on first use).
    fn eval(&mut self, g: &mut StageGen, id: u32) -> Option<Outputs> {
        if let Some(done) = g.done.get(&id) {
            return done.clone();
        }
        let node = *self.nodes.get(&id)?;
        if !g.visiting.insert(id) {
            self.diag(id, None, "is part of a loop: a node cannot feed itself");
            return None;
        }
        let result = self
            .inputs(g, node)
            .and_then(|ins| self.node(g, node, &ins));
        g.visiting.remove(&id);
        if let Some(outs) = &result {
            for (pin, v) in outs {
                self.types.insert((id, (*pin).to_string()), v.ty);
            }
        }
        g.done.insert(id, result.clone());
        result
    }

    fn register_param(&mut self, node: u32, info: GraphParamInfo) -> bool {
        if !valid_identifier(&info.name) || info.name.len() > MAX_PARAM_NAME {
            self.diag(
                node,
                None,
                format!(
                    "`{}` is not a valid parameter name (letters, digits and _, at most {MAX_PARAM_NAME} characters, not starting with a digit)",
                    info.name
                ),
            );
            return false;
        }
        if RESERVED.contains(&info.name.as_str()) {
            self.diag(
                node,
                None,
                format!("`{}` is a reserved word; choose another name", info.name),
            );
            return false;
        }
        if self.textures.iter().any(|t| t.name == info.name) {
            self.diag(
                node,
                None,
                format!("`{}` is already a texture parameter", info.name),
            );
            return false;
        }
        match self.params.iter().find(|p| p.name == info.name) {
            Some(p) if p.kind != info.kind => {
                self.diag(
                    node,
                    None,
                    format!(
                        "another parameter is called `{}` with a different type",
                        info.name
                    ),
                );
                false
            }
            Some(_) => true,
            None => {
                self.params.push(info);
                true
            }
        }
    }

    fn register_texture(&mut self, node: u32, info: GraphTextureInfo) -> Option<String> {
        if !valid_identifier(&info.name) || info.name.len() > MAX_PARAM_NAME {
            self.diag(
                node,
                None,
                format!(
                    "`{}` is not a valid texture name (letters, digits and _)",
                    info.name
                ),
            );
            return None;
        }
        if self.params.iter().any(|p| p.name == info.name) {
            self.diag(
                node,
                None,
                format!("`{}` is already a parameter", info.name),
            );
            return None;
        }
        let constant = format!("TEXTURE_{}", info.name.to_ascii_uppercase());
        let upper = info.name.to_ascii_uppercase();
        match self
            .textures
            .iter()
            .find(|t| t.name.to_ascii_uppercase() == upper)
        {
            Some(t) if t.name != info.name || t.kind != info.kind => {
                self.diag(
                    node,
                    None,
                    format!("another texture parameter is called `{}`", t.name),
                );
                None
            }
            Some(_) => Some(constant),
            None if self.textures.len() >= MAX_TEXTURES => {
                self.diag(
                    node,
                    None,
                    format!("a material graph uses at most {MAX_TEXTURES} texture parameters"),
                );
                None
            }
            None => {
                self.textures.push(info);
                Some(constant)
            }
        }
    }

    /// Generates node `node` from its input values.
    #[allow(clippy::too_many_lines)]
    fn node(
        &mut self,
        g: &mut StageGen,
        node: &'g GraphNode,
        ins: &BTreeMap<&'static str, Value>,
    ) -> Option<Outputs> {
        use ValueType::{Attributes, Float, Texture, Vec2, Vec3, Vec4 as V4};
        let id = node.id;
        let v = var(id);
        let mut outs = Outputs::new();
        let input = |name: &str| {
            ins.get(name)
                .cloned()
                .unwrap_or_else(|| Value::new(Float, "0.0"))
        };
        let per_pixel = |c: &mut Self, what: &str| {
            c.diag(
                id,
                None,
                format!("{what} exists only per pixel; it cannot feed World Position Offset"),
            );
        };
        match &node.kind {
            NodeKind::Output => return None,
            NodeKind::TexCoord => {
                outs.insert("uv", Value::new(Vec2, "input.uv"));
            }
            NodeKind::WorldPosition => {
                outs.insert("position", Value::new(Vec3, "input.position"));
            }
            NodeKind::ObjectPosition => {
                outs.insert("position", Value::new(Vec3, "input.origin"));
            }
            NodeKind::WorldNormal => {
                outs.insert("normal", Value::new(Vec3, "input.normal"));
            }
            NodeKind::ViewDirection => {
                if g.stage == Stage::Vertex {
                    per_pixel(self, "the view direction");
                    return None;
                }
                outs.insert("direction", Value::new(Vec3, "input.view_dir"));
            }
            NodeKind::Time => {
                outs.insert("time", Value::new(Float, "input.time"));
            }
            NodeKind::VertexColor => {
                outs.insert("rgba", Value::new(V4, "input.color"));
                outs.insert("rgb", Value::new(Vec3, "input.color.rgb"));
                outs.insert("a", Value::new(Float, "input.color.a"));
            }
            NodeKind::CameraDistance => {
                if g.stage == Stage::Vertex {
                    per_pixel(self, "the camera distance");
                    return None;
                }
                outs.insert("distance", Value::new(Float, "input.camera_distance"));
            }
            NodeKind::Scalar(x) => {
                outs.insert("value", Value::new(Float, lit(*x)));
            }
            NodeKind::Vector2(x) => {
                outs.insert(
                    "value",
                    Value::new(Vec2, lit_of(Vec2, x.extend(0.0).extend(0.0))),
                );
            }
            NodeKind::Vector3(x) => {
                outs.insert("value", Value::new(Vec3, lit_of(Vec3, x.extend(0.0))));
            }
            NodeKind::Vector4(x) => {
                outs.insert("value", Value::new(V4, lit_of(V4, *x)));
            }
            NodeKind::Color(x) => {
                outs.insert("rgb", Value::new(Vec3, lit_of(Vec3, x.extend(0.0))));
            }
            NodeKind::ScalarParameter {
                name,
                default,
                min,
                max,
                group,
            } => {
                let info = GraphParamInfo {
                    name: name.clone(),
                    kind: "float",
                    default: Vec4::new(*default, 0.0, 0.0, 0.0),
                    range: (min < max).then_some((*min, *max)),
                    group: group.clone(),
                    node: id,
                };
                if !self.register_param(id, info) {
                    return None;
                }
                outs.insert("value", Value::new(Float, format!("input.params.{name}")));
            }
            NodeKind::VectorParameter {
                name,
                default,
                group,
            } => {
                let info = GraphParamInfo {
                    name: name.clone(),
                    kind: "vec4",
                    default: *default,
                    range: None,
                    group: group.clone(),
                    node: id,
                };
                if !self.register_param(id, info) {
                    return None;
                }
                outs.insert("value", Value::new(V4, format!("input.params.{name}")));
            }
            NodeKind::ColorParameter {
                name,
                default,
                group,
            } => {
                let info = GraphParamInfo {
                    name: name.clone(),
                    kind: "color",
                    default: default.extend(1.0),
                    range: None,
                    group: group.clone(),
                    node: id,
                };
                if !self.register_param(id, info) {
                    return None;
                }
                outs.insert("rgb", Value::new(Vec3, format!("input.params.{name}")));
            }
            NodeKind::TextureParameter {
                name,
                kind,
                default,
                group,
            } => {
                let info = GraphTextureInfo {
                    name: name.clone(),
                    kind: *kind,
                    default: default.clone(),
                    group: group.clone(),
                    node: id,
                };
                let constant = self.register_texture(id, info)?;
                outs.insert(
                    "texture",
                    Value {
                        ty: Texture,
                        expr: String::new(),
                        tex: Some(TexRef::Shader {
                            constant,
                            normal: *kind == TextureKind::Normal,
                        }),
                    },
                );
            }
            NodeKind::MaterialTexture(slot) => {
                outs.insert(
                    "texture",
                    Value {
                        ty: Texture,
                        expr: String::new(),
                        tex: Some(TexRef::Material(*slot)),
                    },
                );
            }
            NodeKind::TextureSample => {
                let tex = input("texture");
                let Some(tex_ref) = tex.tex.clone().filter(|_| tex.ty == Texture) else {
                    self.diag(
                        id,
                        Some("texture"),
                        format!("expects a texture, got a {}", tex.ty.name()),
                    );
                    return None;
                };
                let uv = self.conv(id, "uv", &input("uv"), Vec2)?;
                g.emit(id, format!("let {v} = {};", tex_ref.sample(g.stage, &uv)));
                outs.insert("rgba", Value::new(V4, v.clone()));
                if tex_ref.is_normal() {
                    g.emit(id, format!("let {v}_n = unpack_normal_map({v});"));
                    outs.insert("rgb", Value::new(Vec3, format!("{v}_n")));
                } else {
                    outs.insert("rgb", Value::new(Vec3, format!("{v}.rgb")));
                }
                for c in ["r", "g", "b", "a"] {
                    outs.insert(c, Value::new(Float, format!("{v}.{c}")));
                }
            }
            NodeKind::Triplanar => {
                let tex = input("texture");
                let Some(tex_ref) = tex.tex.clone().filter(|_| tex.ty == Texture) else {
                    self.diag(
                        id,
                        Some("texture"),
                        format!("expects a texture, got a {}", tex.ty.name()),
                    );
                    return None;
                };
                let p = self.conv(id, "position", &input("position"), Vec3);
                let n = self.conv(id, "normal", &input("normal"), Vec3);
                let scale = self.conv(id, "scale", &input("scale"), Float);
                let sharp = self.conv(id, "sharpness", &input("sharpness"), Float);
                let (p, n, scale, sharp) = (p?, n?, scale?, sharp?);
                g.emit(id, format!("let {v}_w = triplanar_weights({n}, {sharp});"));
                g.emit(id, format!("let {v}_p = {p} * {scale};"));
                // Upright on walls, like the built-in triplanar shader: image up is world
                // +Y on the sides and world +Z seen from above.
                let sx = tex_ref.sample(g.stage, &format!("vec2<f32>({v}_p.z, -{v}_p.y)"));
                let sy = tex_ref.sample(g.stage, &format!("vec2<f32>({v}_p.x, -{v}_p.z)"));
                let sz = tex_ref.sample(g.stage, &format!("vec2<f32>({v}_p.x, -{v}_p.y)"));
                g.emit(
                    id,
                    format!("let {v} = {sx} * {v}_w.x + {sy} * {v}_w.y + {sz} * {v}_w.z;"),
                );
                outs.insert("rgba", Value::new(V4, v.clone()));
                outs.insert("rgb", Value::new(Vec3, format!("{v}.rgb")));
            }
            NodeKind::Math(op) => return self.math(g, node, *op, ins),
            NodeKind::FunctionInput { ty, .. } | NodeKind::FunctionOutput { ty, .. } => {
                // A typed pass-through: what enters a function converts as it would
                // entering the call's pin.
                let x = input("value");
                let e = self.conv(id, "value", &x, *ty)?;
                outs.insert(
                    "value",
                    Value {
                        ty: *ty,
                        expr: e,
                        tex: x.tex.clone(),
                    },
                );
            }
            NodeKind::Function(call) => {
                self.diag(
                    id,
                    None,
                    format!(
                        "calls the material function {}, which could not be inlined here",
                        call.path
                    ),
                );
                return None;
            }
            NodeKind::MakeAttributes => {
                let mut parts = Vec::new();
                for (name, _, ty) in ATTRIBUTE_PINS {
                    parts.push((name, self.conv(id, name, &input(name), ty)));
                }
                for (name, e) in parts {
                    g.emit(id, format!("let {v}_{name} = {};", e?));
                }
                outs.insert("attributes", Value::new(Attributes, v.clone()));
            }
            NodeKind::BreakAttributes => {
                let a = self.conv(id, "attributes", &input("attributes"), Attributes)?;
                for (name, _, ty) in ATTRIBUTE_PINS {
                    outs.insert(name, Value::new(ty, format!("{a}_{name}")));
                }
            }
            NodeKind::BlendAttributes => {
                let a = self.conv(id, "base", &input("base"), Attributes);
                let b = self.conv(id, "layer", &input("layer"), Attributes);
                let t = self.conv(id, "alpha", &input("alpha"), Float);
                let (a, b, t) = (a?, b?, t?);
                g.emit(id, format!("let {v}_t = saturate({t});"));
                for (name, _, _) in ATTRIBUTE_PINS {
                    g.emit(
                        id,
                        format!("let {v}_{name} = mix({a}_{name}, {b}_{name}, {v}_t);"),
                    );
                }
                outs.insert("attributes", Value::new(Attributes, v.clone()));
            }
            NodeKind::Split => {
                let x = input("in");
                if matches!(x.ty, Texture | Attributes) {
                    self.diag(
                        id,
                        Some("in"),
                        format!("expects a number or vector, got {}", x.ty.name()),
                    );
                    return None;
                }
                g.emit(id, format!("let {v} = {};", x.expr));
                let n = x.ty.components();
                for (i, c) in ["x", "y", "z", "w"].into_iter().enumerate() {
                    let e = if n == 1 {
                        if i == 0 { v.clone() } else { "0.0".into() }
                    } else if i < n {
                        format!("{v}.{c}")
                    } else {
                        "0.0".into()
                    };
                    outs.insert(c, Value::new(Float, e));
                }
            }
            NodeKind::Combine => {
                let mut parts = Vec::new();
                for c in ["x", "y", "z", "w"] {
                    parts.push(self.conv(id, c, &input(c), Float));
                }
                let parts: Option<Vec<String>> = parts.into_iter().collect();
                g.emit(id, format!("let {v} = vec4<f32>({});", parts?.join(", ")));
                outs.insert("xy", Value::new(Vec2, format!("{v}.xy")));
                outs.insert("xyz", Value::new(Vec3, format!("{v}.xyz")));
                outs.insert("xyzw", Value::new(V4, v.clone()));
            }
            NodeKind::Noise(kind) => {
                let pos = input("position");
                let p = match pos.ty {
                    Float => format!("vec3<f32>({}, 0.0, 0.0)", pos.expr),
                    Vec2 => format!("vec3<f32>({}, 0.0)", pos.expr),
                    Vec3 => pos.expr.clone(),
                    V4 => format!("({}).xyz", pos.expr),
                    Texture | Attributes => {
                        self.diag(
                            id,
                            Some("position"),
                            format!("expects a position, got {}", pos.ty.name()),
                        );
                        return None;
                    }
                };
                let scale = self.conv(id, "scale", &input("scale"), Float)?;
                match kind {
                    NoiseKind::Value => {
                        g.emit(id, format!("let {v} = noise3({p} * {scale});"));
                        outs.insert("value", Value::new(Float, v.clone()));
                    }
                    NoiseKind::Gradient => {
                        self.helpers.insert(Helper::Hash);
                        self.helpers.insert(Helper::Gradient);
                        g.emit(id, format!("let {v} = mg_gradient_noise({p} * {scale});"));
                        outs.insert("value", Value::new(Float, v.clone()));
                    }
                    NoiseKind::Voronoi => {
                        let jitter = self.conv(id, "jitter", &input("jitter"), Float)?;
                        self.helpers.insert(Helper::Hash);
                        self.helpers.insert(Helper::Voronoi);
                        g.emit(
                            id,
                            format!(
                                "let {v} = mg_voronoi({p} * {scale}, clamp({jitter}, 0.0, 1.0));"
                            ),
                        );
                        outs.insert("distance", Value::new(Float, format!("{v}.x")));
                        outs.insert("cell", Value::new(Float, format!("{v}.y")));
                    }
                }
            }
            NodeKind::Fresnel => {
                if g.stage == Stage::Vertex {
                    per_pixel(self, "Fresnel");
                    return None;
                }
                let e = self.conv(id, "exponent", &input("exponent"), Float);
                let b = self.conv(id, "base", &input("base"), Float);
                let n = self.conv(id, "normal", &input("normal"), Vec3);
                let (e, b, n) = (e?, b?, n?);
                g.emit(
                    id,
                    format!("let {v}_d = clamp(dot(normalize({n}), input.view_dir), 0.0, 1.0);"),
                );
                g.emit(
                    id,
                    format!("let {v} = {b} + (1.0 - {b}) * pow(1.0 - {v}_d, max({e}, 0.0001));"),
                );
                outs.insert("value", Value::new(Float, v.clone()));
            }
            NodeKind::NormalBlend => {
                let a = self.conv(id, "a", &input("a"), Vec3);
                let b = self.conv(id, "b", &input("b"), Vec3);
                let (a, b) = (a?, b?);
                g.emit(id, format!("let {v}_a = {a};"));
                g.emit(id, format!("let {v}_b = {b};"));
                g.emit(
                    id,
                    format!(
                        "let {v} = normalize(vec3<f32>({v}_a.xy + {v}_b.xy, {v}_a.z * {v}_b.z) + vec3<f32>(0.0, 0.0, 1e-6));"
                    ),
                );
                outs.insert("normal", Value::new(Vec3, v.clone()));
            }
            NodeKind::Panner => {
                let uv = self.conv(id, "uv", &input("uv"), Vec2);
                let speed = self.conv(id, "speed", &input("speed"), Vec2);
                let time = self.conv(id, "time", &input("time"), Float);
                let (uv, speed, time) = (uv?, speed?, time?);
                g.emit(id, format!("let {v} = {uv} + {speed} * {time};"));
                outs.insert("uv", Value::new(Vec2, v.clone()));
            }
            NodeKind::Rotator => {
                let uv = self.conv(id, "uv", &input("uv"), Vec2);
                let center = self.conv(id, "center", &input("center"), Vec2);
                let speed = self.conv(id, "speed", &input("speed"), Float);
                let time = self.conv(id, "time", &input("time"), Float);
                let (uv, center, speed, time) = (uv?, center?, speed?, time?);
                g.emit(id, format!("let {v}_a = {speed} * {time};"));
                g.emit(id, format!("let {v}_c = cos({v}_a);"));
                g.emit(id, format!("let {v}_s = sin({v}_a);"));
                g.emit(id, format!("let {v}_o = {center};"));
                g.emit(id, format!("let {v}_d = {uv} - {v}_o;"));
                g.emit(
                    id,
                    format!(
                        "let {v} = {v}_o + vec2<f32>({v}_d.x * {v}_c - {v}_d.y * {v}_s, {v}_d.x * {v}_s + {v}_d.y * {v}_c);"
                    ),
                );
                outs.insert("uv", Value::new(Vec2, v.clone()));
            }
        }
        Some(outs)
    }

    /// Generates a math node: generic inputs agree on one type (a `float` goes with any
    /// vector), then the operation.
    fn math(
        &mut self,
        g: &mut StageGen,
        node: &GraphNode,
        op: MathOp,
        ins: &BTreeMap<&'static str, Value>,
    ) -> Option<Outputs> {
        use ValueType::{Attributes, Float, Texture, Vec3};
        let id = node.id;
        let v = var(id);
        let specs = nodes::inputs(&node.kind);
        let mut outs = Outputs::new();
        if op == MathOp::Cross {
            let a = ins
                .get("a")
                .cloned()
                .unwrap_or_else(|| Value::new(Vec3, "vec3<f32>(1.0, 0.0, 0.0)"));
            let b = ins
                .get("b")
                .cloned()
                .unwrap_or_else(|| Value::new(Vec3, "vec3<f32>(0.0, 1.0, 0.0)"));
            let a = self.conv(id, "a", &a, Vec3);
            let b = self.conv(id, "b", &b, Vec3);
            g.emit(id, format!("let {v} = cross({}, {});", a?, b?));
            outs.insert("result", Value::new(Vec3, v));
            return Some(outs);
        }
        // The common type of the generic inputs.
        let mut ty = Float;
        let mut first: Option<&str> = None;
        for spec in &specs {
            let Some(x) = ins.get(spec.name) else {
                continue;
            };
            if matches!(x.ty, Texture | Attributes) {
                self.diag(
                    id,
                    Some(spec.name),
                    format!("expects a number or vector, got {}", x.ty.name()),
                );
                return None;
            }
            if x.ty == Float {
                continue;
            }
            if ty == Float {
                ty = x.ty;
                first = Some(spec.label);
            } else if ty != x.ty {
                self.diag(
                    id,
                    Some(spec.name),
                    format!(
                        "is a {} but {} is a {}: connect vectors of the same size (Split and Combine convert)",
                        x.ty.name(),
                        first.unwrap_or("another input"),
                        ty.name()
                    ),
                );
                return None;
            }
        }
        let mut a = BTreeMap::new();
        for spec in &specs {
            let x = ins
                .get(spec.name)
                .cloned()
                .unwrap_or_else(|| Value::new(Float, "0.0"));
            a.insert(spec.name, self.conv(id, spec.name, &x, ty)?);
        }
        let arg = |n: &str| a.get(n).cloned().unwrap_or_else(|| "0.0".into());
        let one = splat(ty, 1.0);
        let zero = splat(ty, 0.0);
        let mut result_ty = ty;
        let expr = match op {
            MathOp::Add => format!("{} + {}", arg("a"), arg("b")),
            MathOp::Subtract => format!("{} - {}", arg("a"), arg("b")),
            MathOp::Multiply => format!("{} * {}", arg("a"), arg("b")),
            MathOp::Divide => format!("{} / {}", arg("a"), arg("b")),
            MathOp::Min => format!("min({}, {})", arg("a"), arg("b")),
            MathOp::Max => format!("max({}, {})", arg("a"), arg("b")),
            MathOp::Power => format!("pow(max({}, {zero}), {})", arg("base"), arg("exponent")),
            MathOp::Lerp => format!("mix({}, {}, {})", arg("a"), arg("b"), arg("t")),
            MathOp::Clamp => format!("clamp({}, {}, {})", arg("x"), arg("min"), arg("max")),
            MathOp::Saturate => format!("clamp({}, {zero}, {one})", arg("x")),
            MathOp::Smoothstep => {
                format!(
                    "smoothstep({}, {}, {})",
                    arg("edge0"),
                    arg("edge1"),
                    arg("x")
                )
            }
            MathOp::Step => format!("step({}, {})", arg("edge"), arg("x")),
            MathOp::Remap => {
                g.emit(
                    id,
                    format!("let {v}_s = {} - {};", arg("in_max"), arg("in_min")),
                );
                let tiny = splat(ty, 1e-6);
                format!(
                    "{} + ({} - {}) / select({v}_s, {tiny}, abs({v}_s) < {tiny}) * ({} - {})",
                    arg("out_min"),
                    arg("x"),
                    arg("in_min"),
                    arg("out_max"),
                    arg("out_min")
                )
            }
            MathOp::Dot => {
                result_ty = Float;
                if ty == Float {
                    format!("{} * {}", arg("a"), arg("b"))
                } else {
                    format!("dot({}, {})", arg("a"), arg("b"))
                }
            }
            MathOp::Distance => {
                result_ty = Float;
                if ty == Float {
                    format!("abs({} - {})", arg("a"), arg("b"))
                } else {
                    format!("distance({}, {})", arg("a"), arg("b"))
                }
            }
            MathOp::Length => {
                result_ty = Float;
                if ty == Float {
                    format!("abs({})", arg("x"))
                } else {
                    format!("length({})", arg("x"))
                }
            }
            MathOp::Normalize => {
                if ty == Float {
                    format!("sign({})", arg("x"))
                } else {
                    g.emit(id, format!("let {v}_x = {};", arg("x")));
                    format!("{v}_x / max(length({v}_x), 1e-8)")
                }
            }
            MathOp::OneMinus => format!("{one} - {}", arg("x")),
            MathOp::Negate => format!("-({})", arg("x")),
            MathOp::Sin => format!("sin({})", arg("x")),
            MathOp::Cos => format!("cos({})", arg("x")),
            MathOp::Abs => format!("abs({})", arg("x")),
            MathOp::Frac => format!("fract({})", arg("x")),
            MathOp::Floor => format!("floor({})", arg("x")),
            MathOp::Ceil => format!("ceil({})", arg("x")),
            MathOp::Sqrt => format!("sqrt(max({}, {zero}))", arg("x")),
            MathOp::Cross => unreachable_cross(),
        };
        g.emit(id, format!("let {v} = {expr};"));
        outs.insert("result", Value::new(result_ty, v));
        Some(outs)
    }

    /// Generates the output assignments of `stage` (the Material Output's pins) into `g`.
    /// Returns which pins were connected.
    fn outputs(&mut self, g: &mut StageGen, output: u32) -> BTreeSet<&'static str> {
        let mut connected = BTreeSet::new();
        let pins: &[&str] = match g.stage {
            Stage::Vertex => &["world_offset"],
            Stage::Surface => &[
                "base_color",
                "metallic",
                "roughness",
                "normal",
                "emissive",
                "ao",
                "opacity",
                "opacity_mask",
                "clearcoat",
                "clearcoat_roughness",
                "sheen",
            ],
        };
        // Material Attributes (a layer) fill the surface pins not connected separately.
        let attributes = match (g.stage, self.links.get(&(output, "attributes")).copied()) {
            (Stage::Surface, Some(link)) => {
                if self.nodes.contains_key(&link.from) {
                    self.eval(g, link.from).and_then(|outs| {
                        match outs.get(link.output.as_str()).cloned() {
                            Some(v) => self.conv(output, "attributes", &v, ValueType::Attributes),
                            None => {
                                self.diag(
                                    output,
                                    Some("attributes"),
                                    format!("the linked node has no output `{}`", link.output),
                                );
                                None
                            }
                        }
                    })
                } else {
                    self.diag(
                        output,
                        Some("attributes"),
                        "is linked from a node that no longer exists",
                    );
                    None
                }
            }
            _ => None,
        };
        for spec in OUTPUT_PINS.iter().filter(|p| pins.contains(&p.name)) {
            let Some(link) = self.links.get(&(output, spec.name)).copied() else {
                if let Some(a) = &attributes
                    && ATTRIBUTE_PINS.iter().any(|(n, _, _)| *n == spec.name)
                {
                    connected.insert(spec.name);
                    let e = format!("{a}_{}", spec.name);
                    g.emit(output, output_line(spec.name, &e));
                }
                continue;
            };
            connected.insert(spec.name);
            if !self.nodes.contains_key(&link.from) {
                self.diag(
                    output,
                    Some(spec.name),
                    "is linked from a node that no longer exists",
                );
                continue;
            }
            let Some(outs) = self.eval(g, link.from) else {
                continue;
            };
            let Some(value) = outs.get(link.output.as_str()).cloned() else {
                self.diag(
                    output,
                    Some(spec.name),
                    format!("the linked node has no output `{}`", link.output),
                );
                continue;
            };
            let PinClass::Fixed(ty) = spec.class else {
                continue;
            };
            let Some(e) = self.conv(output, spec.name, &value, ty) else {
                continue;
            };
            g.emit(output, output_line(spec.name, &e));
        }
        connected
    }
}

/// The statement assigning expression `e` to the Material Output pin `pin`.
fn output_line(pin: &str, e: &str) -> String {
    match pin {
        "base_color" => format!("out.base_color = {e};"),
        "metallic" => format!("out.metallic = {e};"),
        "roughness" => format!("out.roughness = {e};"),
        "normal" => format!(
            "out.normal = tangent_to_world(input, normalize({e} + vec3<f32>(0.0, 0.0, 1e-6)));"
        ),
        "emissive" => format!("out.emissive = {e};"),
        "ao" => format!("out.occlusion = {e};"),
        "opacity" | "opacity_mask" => format!("out.alpha = {e};"),
        "clearcoat" => format!("out.clearcoat = {e};"),
        "clearcoat_roughness" => format!("out.clearcoat_roughness = {e};"),
        "sheen" => format!("out.sheen = {e};"),
        _ => format!("return input.position + {e};"),
    }
}

/// Cross products are generated before the generic path; this arm is never taken.
fn unreachable_cross() -> String {
    "vec3<f32>(0.0)".into()
}

const HASH: &str = "fn mg_hash33(p: vec3<f32>) -> vec3<f32> {
    var q = fract(p * vec3<f32>(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yxz + 33.33);
    return fract((q.xxy + q.yxx) * q.zyx);
}
";

const GRADIENT: &str = "fn mg_gradient_noise(p: vec3<f32>) -> f32 {
    let mg_i = floor(p);
    let mg_f = fract(p);
    let mg_u = mg_f * mg_f * mg_f * (mg_f * (mg_f * 6.0 - 15.0) + 10.0);
    let g000 = dot(mg_hash33(mg_i) * 2.0 - 1.0, mg_f);
    let g100 = dot(mg_hash33(mg_i + vec3<f32>(1.0, 0.0, 0.0)) * 2.0 - 1.0, mg_f - vec3<f32>(1.0, 0.0, 0.0));
    let g010 = dot(mg_hash33(mg_i + vec3<f32>(0.0, 1.0, 0.0)) * 2.0 - 1.0, mg_f - vec3<f32>(0.0, 1.0, 0.0));
    let g110 = dot(mg_hash33(mg_i + vec3<f32>(1.0, 1.0, 0.0)) * 2.0 - 1.0, mg_f - vec3<f32>(1.0, 1.0, 0.0));
    let g001 = dot(mg_hash33(mg_i + vec3<f32>(0.0, 0.0, 1.0)) * 2.0 - 1.0, mg_f - vec3<f32>(0.0, 0.0, 1.0));
    let g101 = dot(mg_hash33(mg_i + vec3<f32>(1.0, 0.0, 1.0)) * 2.0 - 1.0, mg_f - vec3<f32>(1.0, 0.0, 1.0));
    let g011 = dot(mg_hash33(mg_i + vec3<f32>(0.0, 1.0, 1.0)) * 2.0 - 1.0, mg_f - vec3<f32>(0.0, 1.0, 1.0));
    let g111 = dot(mg_hash33(mg_i + vec3<f32>(1.0, 1.0, 1.0)) * 2.0 - 1.0, mg_f - vec3<f32>(1.0, 1.0, 1.0));
    let x00 = mix(g000, g100, mg_u.x);
    let x10 = mix(g010, g110, mg_u.x);
    let x01 = mix(g001, g101, mg_u.x);
    let x11 = mix(g011, g111, mg_u.x);
    let y0 = mix(x00, x10, mg_u.y);
    let y1 = mix(x01, x11, mg_u.y);
    return clamp(mix(y0, y1, mg_u.z) * 0.6 + 0.5, 0.0, 1.0);
}
";

const VORONOI: &str = "fn mg_voronoi(p: vec3<f32>, jitter: f32) -> vec2<f32> {
    let mg_i = floor(p);
    let mg_f = fract(p);
    var best = 8.0;
    var cell = 0.0;
    for (var cz = -1; cz <= 1; cz++) {
        for (var cy = -1; cy <= 1; cy++) {
            for (var cx = -1; cx <= 1; cx++) {
                let o = vec3<f32>(f32(cx), f32(cy), f32(cz));
                let r = o + mg_hash33(mg_i + o) * jitter - mg_f;
                let d = dot(r, r);
                if d < best {
                    best = d;
                    cell = hash13(mg_i + o);
                }
            }
        }
    }
    return vec2<f32>(sqrt(best), cell);
}
";

/// Compiles `graph` into a custom material shader.
///
/// # Errors
/// Every problem found, each on its node where it has one (missing Material Output,
/// unconnected required inputs, type mismatches, invalid or clashing parameter names,
/// more parameters or textures than a shader holds, per-pixel values feeding the World
/// Position Offset, Opacity and Opacity Mask both connected).
pub fn compile(graph: &MaterialGraph) -> Result<GraphShader, Vec<GraphDiagnostic>> {
    let mut c = Compiler::new(graph);
    let outputs: Vec<u32> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Output)
        .map(|n| n.id)
        .collect();
    let Some(&output) = outputs.first() else {
        return Err(vec![GraphDiagnostic {
            node: None,
            title: String::new(),
            pin: None,
            message: "the graph has no Material Output node".into(),
        }]);
    };
    for &extra in &outputs[1..] {
        c.diag(
            extra,
            None,
            "a graph has one Material Output; delete this one",
        );
    }
    for l in &graph.links {
        if !c.nodes.contains_key(&l.to) {
            c.diags.push(GraphDiagnostic {
                node: None,
                title: String::new(),
                pin: None,
                message: format!("a link goes into node {}, which does not exist", l.to),
            });
        }
    }
    let mut vertex = StageGen::new(Stage::Vertex);
    let vertex_pins = c.outputs(&mut vertex, output);
    let mut surface = StageGen::new(Stage::Surface);
    let surface_pins = c.outputs(&mut surface, output);
    if surface_pins.contains("opacity") && surface_pins.contains("opacity_mask") {
        c.diag(
            output,
            Some("opacity_mask"),
            "connect Opacity (see-through, for blended materials) or Opacity Mask (cut-out), not both",
        );
    }
    // Parameter packing.
    let mut used = [false; PARAM_FLOATS];
    let params = c.params.clone();
    for p in &params {
        let n = match p.kind {
            "float" => 1,
            "color" => 3,
            _ => 4,
        };
        if !allocate(&mut used, n) {
            c.diag(
                p.node,
                None,
                format!(
                    "the parameters need more than the {PARAM_FLOATS} numbers a material holds; `{}` does not fit (use fewer or smaller parameters)",
                    p.name
                ),
            );
        }
    }
    if !c.diags.is_empty() {
        return Err(c.diags);
    }

    let mut lines: Vec<(String, Option<u32>)> = Vec::new();
    lines.push((
        "// Generated from a material graph by the Ember editor. Edit the graph, not this text."
            .into(),
        None,
    ));
    let description: String = graph
        .description
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    if !description.trim().is_empty() {
        lines.push((format!("// @description {}", description.trim()), None));
    }
    for p in &c.params {
        let values: Vec<String> = p.default.to_array()[..match p.kind {
            "float" => 1,
            "color" => 3,
            _ => 4,
        }]
            .iter()
            .map(|x| format!("{x:?}"))
            .collect();
        let range = p
            .range
            .map(|(lo, hi)| format!(" [{lo:?}, {hi:?}]"))
            .unwrap_or_default();
        lines.push((
            format!(
                "// @param {}: {} = {}{range} {}",
                p.name,
                p.kind,
                values.join(", "),
                p.name
            ),
            Some(p.node),
        ));
    }
    for t in &c.textures {
        lines.push((
            format!("// @texture {}: {} {}", t.name, t.kind.keyword(), t.name),
            Some(t.node),
        ));
    }
    let moves = vertex_pins.contains("world_offset");
    if moves {
        lines.push((format!("// @bounds {:?}", graph.bounds), None));
    }
    let alpha_clip = surface_pins.contains("opacity_mask");
    if alpha_clip {
        lines.push(("// @alpha_clip".into(), None));
    }
    lines.push((String::new(), None));
    for h in &c.helpers {
        let text = match h {
            Helper::Hash => HASH,
            Helper::Gradient => GRADIENT,
            Helper::Voronoi => VORONOI,
        };
        lines.extend(text.lines().map(|l| (l.to_string(), None)));
        lines.push((String::new(), None));
    }
    if moves {
        lines.push(("fn vertex(input: VertexInput) -> vec3<f32> {".into(), None));
        lines.append(&mut vertex.lines);
        lines.push(("}".into(), None));
        lines.push((String::new(), None));
    }
    lines.push((
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {".into(),
        None,
    ));
    lines.push(("    var out = s;".into(), None));
    lines.append(&mut surface.lines);
    lines.push(("    return out;".into(), None));
    lines.push(("}".into(), None));

    let mut source = String::new();
    for (l, _) in &lines {
        source.push_str(l);
        source.push('\n');
    }
    Ok(GraphShader {
        source,
        line_nodes: lines.into_iter().map(|(_, n)| n).collect(),
        params: c.params,
        textures: c.textures,
        types: c.types,
        moves_vertices: moves,
        alpha_clip,
        uses_opacity: surface_pins.contains("opacity"),
        functions: Vec::new(),
    })
}

/// How many of the material's parameter numbers `params` use, and how many it holds.
#[must_use]
pub fn param_capacity(params: &[GraphParamInfo]) -> (usize, usize) {
    let used = params
        .iter()
        .map(|p| match p.kind {
            "float" => 1,
            "color" => 3,
            _ => 4,
        })
        .sum();
    (used, PARAM_FLOATS)
}

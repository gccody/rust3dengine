//! Node-based material graphs (`.matgraph` assets): the data an artist builds in the
//! editor's material graph panel, the edits that panel and the RPC server make to it, and the
//! compiler that turns a graph into a custom material shader.
//!
//! Technical artists coming from Unreal's Material Editor, Unity's Shader Graph or Blender's
//! shader nodes expect to wire a material from nodes, not to write code. Ember already has a
//! safe, validated way to change a material with code: the WGSL hooks of custom material
//! shaders (`docs/custom-shaders.md`). A graph therefore *compiles to those hooks*
//! ([`compile`]): the generated WGSL goes through exactly the same sandboxing, validation and
//! hot reload as a hand-written `.wgsl` file, and a material names a graph in its `shader`
//! field just like a `.wgsl` file. Nothing about a graph can do more than a shader file can.
//!
//! The compiler type-checks before it generates anything: every value is a `float`,
//! `vec2`, `vec3`, `vec4` or a texture, inputs convert along fixed promotion rules
//! ([`ValueType::convert`]) and every problem is reported on the node (and pin) it is about,
//! so the panel can show the error on the node rather than a line of generated code.
//! Generation is deterministic: the same graph always produces the same text (nodes are
//! visited from the output's pins in order, helpers are emitted in a fixed order), so an
//! unchanged graph never recompiles a shader and diffs of generated code are stable.
//!
//! Graph files are untrusted like every asset: sizes are bounded ([`MAX_GRAPH_BYTES`],
//! [`MAX_NODES`], [`MAX_LINKS`], [`MAX_COMMENTS`]), every name and number is validated, and
//! malformed graphs are errors, never panics.

mod compile;
mod functions;
mod nodes;

use std::collections::{BTreeMap, BTreeSet};

use glam::{Vec2, Vec3, Vec4};
use serde::{Deserialize, Serialize};

pub use compile::{
    GraphDiagnostic, GraphParamInfo, GraphShader, GraphTextureInfo, compile, param_capacity,
};
pub use functions::{
    FunctionCall, FunctionDefault, FunctionPin, FunctionSignature, MATERIAL_FUNCTION_EXTENSION,
    MAX_FUNCTION_DEPTH, MAX_FUNCTION_PINS, compile_with_functions, expand_functions, function_path,
    function_preview, is_function_path, new_function, refresh_calls, signature,
};
pub use nodes::{
    ATTRIBUTE_PINS, CatalogEntry, MaterialSlot, MathOp, NoiseKind, OutputSpec, PinClass,
    PinDefault, PinSpec, TextureKind, catalog,
};

/// File extension of material graph assets.
pub const MATERIAL_GRAPH_EXTENSION: &str = ".matgraph";
/// Largest graph file accepted (bytes).
pub const MAX_GRAPH_BYTES: usize = 1024 * 1024;
/// Most nodes of one graph.
pub const MAX_NODES: usize = 512;
/// Most links of one graph.
pub const MAX_LINKS: usize = 2048;
/// Most comment boxes of one graph.
pub const MAX_COMMENTS: usize = 128;
/// Longest comment or description text (characters).
pub const MAX_TEXT: usize = 1024;
/// Largest world position offset bound (metres), the custom shaders' `@bounds` limit.
pub const MAX_BOUNDS: f32 = 1000.0;
/// Largest magnitude of any number stored in a graph.
pub const VALUE_LIMIT: f32 = 1.0e6;

/// The mesh the graph panel previews the material on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreviewShape {
    /// A sphere (shows how light and Fresnel wrap around).
    #[default]
    Sphere,
    /// A cube (shows tiling and triplanar seams).
    Cube,
    /// A flat plane facing the camera (shows UV layouts).
    Plane,
}

impl PreviewShape {
    /// Every shape with its label.
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Sphere, "Sphere"),
        (Self::Cube, "Cube"),
        (Self::Plane, "Plane"),
    ];
}

/// A material graph: nodes, the links between their pins, comment boxes and settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaterialGraph {
    /// What the material is for (shown in the shader picker).
    pub description: String,
    /// The mesh the panel previews on.
    pub preview: PreviewShape,
    /// How far (metres) the World Position Offset may move a vertex: bounds of objects using
    /// the material grow by this much so displaced geometry is not culled early.
    pub bounds: f32,
    /// The nodes, in creation order.
    pub nodes: Vec<GraphNode>,
    /// The links, each into one input pin.
    pub links: Vec<GraphLink>,
    /// Comment boxes (groups) drawn behind the nodes.
    pub comments: Vec<GraphComment>,
}

impl Default for MaterialGraph {
    /// A graph with only the Material Output node.
    fn default() -> Self {
        Self {
            description: String::new(),
            preview: PreviewShape::Sphere,
            bounds: 0.0,
            nodes: vec![GraphNode::new(1, NodeKind::Output, Vec2::new(360.0, 0.0))],
            links: Vec::new(),
            comments: Vec::new(),
        }
    }
}

/// One node of a graph.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphNode {
    /// Identifier, unique within the graph and never reused while the node exists.
    pub id: u32,
    /// Position of the node's top-left corner on the canvas.
    pub pos: Vec2,
    /// What the node does.
    pub kind: NodeKind,
    /// Values of unconnected inputs that take a constant (by pin name), when they differ
    /// from the pin's default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, Vec4>,
}

impl GraphNode {
    /// A node of `kind` at `pos`.
    #[must_use]
    pub fn new(id: u32, kind: NodeKind, pos: Vec2) -> Self {
        Self {
            id,
            pos,
            kind,
            values: BTreeMap::new(),
        }
    }

    /// The constant an unconnected input `pin` takes: the node's own value, else the pin's
    /// default (`None` for pins whose default is not a constant).
    #[must_use]
    pub fn input_value(&self, pin: &PinSpec) -> Option<Vec4> {
        match pin.default {
            PinDefault::Value(v) => Some(
                self.values
                    .get(pin.name)
                    .copied()
                    .unwrap_or(Vec4::from_array(v)),
            ),
            _ => None,
        }
    }
}

/// A link from an output pin of one node to an input pin of another.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphLink {
    /// Node the value comes from.
    pub from: u32,
    /// Its output pin.
    pub output: String,
    /// Node the value goes into.
    pub to: u32,
    /// Its input pin.
    pub input: String,
}

/// A comment box: a titled, coloured rectangle grouping nodes (dragging its title moves
/// the nodes inside it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GraphComment {
    /// Title text.
    pub text: String,
    /// Top-left corner.
    pub pos: Vec2,
    /// Size.
    pub size: Vec2,
    /// Colour (sRGB).
    pub color: [u8; 3],
}

impl Default for GraphComment {
    fn default() -> Self {
        Self {
            text: "Comment".into(),
            pos: Vec2::ZERO,
            size: Vec2::new(320.0, 200.0),
            color: [70, 90, 120],
        }
    }
}

/// What a node does. Parameters carry their name, default and slider range; constants
/// their value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum NodeKind {
    /// The material output: base colour, metallic, roughness, normal, emissive, ambient
    /// occlusion, opacity, opacity mask and world position offset.
    Output,
    /// The mesh's first UV set.
    TexCoord,
    /// World-space position of the pixel (or vertex).
    WorldPosition,
    /// World-space position of the object's origin.
    ObjectPosition,
    /// World-space geometric normal.
    WorldNormal,
    /// Unit direction from the surface towards the camera (pixels only).
    ViewDirection,
    /// Seconds since the game started (wraps every 4096 s).
    Time,
    /// The mesh's vertex colour (white without one).
    VertexColor,
    /// Distance from the camera to the pixel (pixels only).
    CameraDistance,
    /// A constant number.
    Scalar(f32),
    /// A constant `vec2`.
    Vector2(Vec2),
    /// A constant `vec3`.
    Vector3(Vec3),
    /// A constant `vec4`.
    Vector4(Vec4),
    /// A constant linear colour.
    Color(Vec3),
    /// A number materials can set (a material-instance parameter).
    ScalarParameter {
        /// Parameter name (what materials and scripts set).
        name: String,
        /// Value when a material does not set it.
        default: f32,
        /// Slider minimum.
        min: f32,
        /// Slider maximum.
        max: f32,
        /// Group instances list it under.
        #[serde(default)]
        group: String,
    },
    /// A `vec4` materials can set.
    VectorParameter {
        /// Parameter name.
        name: String,
        /// Value when a material does not set it.
        default: Vec4,
        /// Group instances list it under.
        #[serde(default)]
        group: String,
    },
    /// A linear colour materials can set.
    ColorParameter {
        /// Parameter name.
        name: String,
        /// Value when a material does not set it.
        default: Vec3,
        /// Group instances list it under.
        #[serde(default)]
        group: String,
    },
    /// A texture materials assign.
    TextureParameter {
        /// Parameter name.
        name: String,
        /// How its texels are stored.
        kind: TextureKind,
        /// Texture new materials made from the graph get (project path, may be empty).
        #[serde(default)]
        default: String,
        /// Group instances list it under.
        #[serde(default)]
        group: String,
    },
    /// One of the material's own texture slots (base colour, normal map, ...).
    MaterialTexture(MaterialSlot),
    /// Samples a texture at a UV.
    TextureSample,
    /// A math operation.
    Math(MathOp),
    /// Splits a vector into its components.
    Split,
    /// Combines numbers into vectors.
    Combine,
    /// Procedural noise.
    Noise(NoiseKind),
    /// How much the surface faces away from the camera (rim light, glass edges).
    Fresnel,
    /// Combines two tangent-space normals (detail normal maps).
    NormalBlend,
    /// Samples a texture projected along the world axes (no UVs needed).
    Triplanar,
    /// Scrolls UVs over time.
    Panner,
    /// Rotates UVs around a centre over time.
    Rotator,
    /// An input of a material function (`.matfunc`): what a call passes in, or its
    /// preview value inside the function.
    FunctionInput {
        /// Name the call node shows.
        name: String,
        /// Its type.
        ty: ValueType,
        /// What it reads when the call leaves it unconnected.
        #[serde(default)]
        default: FunctionDefault,
    },
    /// An output of a material function.
    FunctionOutput {
        /// Name the call node shows.
        name: String,
        /// Its type.
        ty: ValueType,
    },
    /// A call of a material function: its nodes, inlined where the call is.
    Function(FunctionCall),
    /// Builds a set of material attributes (a layer) from separate values.
    MakeAttributes,
    /// Splits material attributes into their values.
    BreakAttributes,
    /// Blends two sets of material attributes (layers) by a mask.
    BlendAttributes,
}

impl NodeKind {
    /// Whether the node is a parameter (its value is set per material).
    #[must_use]
    pub fn is_parameter(&self) -> bool {
        self.parameter_name().is_some()
    }

    /// The parameter name of a parameter node.
    #[must_use]
    pub fn parameter_name(&self) -> Option<&str> {
        match self {
            Self::ScalarParameter { name, .. }
            | Self::VectorParameter { name, .. }
            | Self::ColorParameter { name, .. }
            | Self::TextureParameter { name, .. } => Some(name),
            _ => None,
        }
    }

    /// Mutable parameter name of a parameter node.
    pub fn parameter_name_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::ScalarParameter { name, .. }
            | Self::VectorParameter { name, .. }
            | Self::ColorParameter { name, .. }
            | Self::TextureParameter { name, .. } => Some(name),
            _ => None,
        }
    }
}

/// Why a graph file cannot be read or a graph not stored.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MaterialGraphError {
    /// Larger than [`MAX_GRAPH_BYTES`].
    #[error("material graph is too large ({0} bytes, at most {MAX_GRAPH_BYTES})")]
    TooLarge(usize),
    /// Not valid RON for a graph.
    #[error("material graph is not valid: {0}")]
    Parse(String),
    /// The path is not a `.matgraph` project path.
    #[error(
        "`{0}` is not a material graph path (expected a project path ending in {MATERIAL_GRAPH_EXTENSION})"
    )]
    BadPath(String),
    /// Over a size limit or structurally broken (duplicate ids, ...).
    #[error("{0}")]
    Invalid(String),
    /// An edit refers to a node or pin that does not exist, or would make a cycle.
    #[error("{0}")]
    Edit(String),
}

/// Checks that `path` is a normalized project path ending in [`MATERIAL_GRAPH_EXTENSION`].
///
/// # Errors
/// [`MaterialGraphError::BadPath`] otherwise.
pub fn graph_path(path: &str) -> Result<String, MaterialGraphError> {
    let p = crate::assets::normalize_path(path)
        .map_err(|_| MaterialGraphError::BadPath(path.to_string()))?;
    let file = p.rsplit('/').next().unwrap_or("");
    if file
        .to_ascii_lowercase()
        .ends_with(MATERIAL_GRAPH_EXTENSION)
        && file.len() > MATERIAL_GRAPH_EXTENSION.len()
    {
        Ok(p)
    } else {
        Err(MaterialGraphError::BadPath(path.to_string()))
    }
}

/// Whether `path` names a material graph (by extension).
#[must_use]
pub fn is_graph_path(path: &str) -> bool {
    path.to_ascii_lowercase()
        .ends_with(MATERIAL_GRAPH_EXTENSION)
}

/// Parses graph RON text (size-checked, structure-checked; unknown fields are errors so
/// typos surface).
///
/// # Errors
/// [`MaterialGraphError::TooLarge`], [`MaterialGraphError::Parse`] or
/// [`MaterialGraphError::Invalid`].
pub fn parse_graph(text: &str) -> Result<MaterialGraph, MaterialGraphError> {
    if text.len() > MAX_GRAPH_BYTES {
        return Err(MaterialGraphError::TooLarge(text.len()));
    }
    let graph: MaterialGraph = ron::Options::default()
        .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
        .from_str(text)
        .map_err(|e| MaterialGraphError::Parse(e.to_string()))?;
    graph.check_limits()?;
    Ok(graph)
}

/// The RON text of a graph (pretty, stable field order).
///
/// # Errors
/// [`MaterialGraphError::Parse`] when serialization fails (it does not for valid data).
pub fn graph_to_ron(graph: &MaterialGraph) -> Result<String, MaterialGraphError> {
    let config = ron::ser::PrettyConfig::default()
        .struct_names(false)
        .indentor("  ".to_string())
        .extensions(ron::extensions::Extensions::IMPLICIT_SOME);
    ron::ser::to_string_pretty(graph, config).map_err(|e| MaterialGraphError::Parse(e.to_string()))
}

fn finite_ok(v: f32) -> bool {
    v.is_finite() && v.abs() <= VALUE_LIMIT
}

impl MaterialGraph {
    /// Checks what a stored graph must satisfy: sizes, unique node ids, finite numbers.
    /// Links to missing nodes or pins and type errors are *not* refused (the compiler reports
    /// them on the node), because an artist builds a graph over many edits.
    ///
    /// # Errors
    /// [`MaterialGraphError::Invalid`] naming the first problem.
    pub fn check_limits(&self) -> Result<(), MaterialGraphError> {
        let bad = |m: String| Err(MaterialGraphError::Invalid(m));
        if self.nodes.len() > MAX_NODES {
            return bad(format!("a material graph has at most {MAX_NODES} nodes"));
        }
        if self.links.len() > MAX_LINKS {
            return bad(format!("a material graph has at most {MAX_LINKS} links"));
        }
        if self.comments.len() > MAX_COMMENTS {
            return bad(format!(
                "a material graph has at most {MAX_COMMENTS} comments"
            ));
        }
        if self.description.chars().count() > MAX_TEXT {
            return bad(format!(
                "the description is longer than {MAX_TEXT} characters"
            ));
        }
        if !(0.0..=MAX_BOUNDS).contains(&self.bounds) {
            return bad(format!("bounds must be between 0 and {MAX_BOUNDS} metres"));
        }
        let mut ids = BTreeSet::new();
        for n in &self.nodes {
            if !ids.insert(n.id) {
                return bad(format!("node id {} is used twice", n.id));
            }
            if !(finite_ok(n.pos.x) && finite_ok(n.pos.y)) {
                return bad(format!("node {} has an invalid position", n.id));
            }
            if n.values.len() > 8
                || n.values
                    .iter()
                    .any(|(k, v)| k.len() > 32 || !v.to_array().into_iter().all(finite_ok))
            {
                return bad(format!("node {} has invalid input values", n.id));
            }
            if !nodes::kind_numbers(&n.kind).into_iter().all(finite_ok) {
                return bad(format!("node {} has a number out of range", n.id));
            }
            if let Some(name) = n.kind.parameter_name()
                && name.len() > 64
            {
                return bad(format!(
                    "node {} has a parameter name that is too long",
                    n.id
                ));
            }
            if let NodeKind::FunctionInput { name, .. } | NodeKind::FunctionOutput { name, .. } =
                &n.kind
                && name.chars().count() > 32
            {
                return bad(format!(
                    "node {} has a name longer than 32 characters",
                    n.id
                ));
            }
            if let NodeKind::Function(call) = &n.kind
                && (crate::assets::normalize_path(&call.path).is_err()
                    || call.inputs.len() > MAX_FUNCTION_PINS
                    || call.outputs.len() > MAX_FUNCTION_PINS
                    || call
                        .inputs
                        .iter()
                        .chain(&call.outputs)
                        .any(|p| p.name.chars().count() > 32))
            {
                return bad(format!("node {} calls an invalid material function", n.id));
            }
            if let NodeKind::TextureParameter { default, .. } = &n.kind
                && !default.is_empty()
                && crate::assets::normalize_path(default).is_err()
            {
                return bad(format!(
                    "node {} has a default texture outside the project",
                    n.id
                ));
            }
        }
        for c in &self.comments {
            if c.text.chars().count() > MAX_TEXT
                || ![c.pos.x, c.pos.y, c.size.x, c.size.y]
                    .into_iter()
                    .all(finite_ok)
            {
                return bad("a comment box is invalid".into());
            }
        }
        if self
            .links
            .iter()
            .any(|l| l.output.len() > 32 || l.input.len() > 32)
        {
            return bad("a link names an invalid pin".into());
        }
        Ok(())
    }

    /// The node with id `id`.
    #[must_use]
    pub fn node(&self, id: u32) -> Option<&GraphNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Mutable node with id `id`.
    pub fn node_mut(&mut self, id: u32) -> Option<&mut GraphNode> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    /// The id of the material output node, if the graph has one.
    #[must_use]
    pub fn output_node(&self) -> Option<u32> {
        self.nodes
            .iter()
            .find(|n| n.kind == NodeKind::Output)
            .map(|n| n.id)
    }

    /// An id no node has.
    #[must_use]
    pub fn next_id(&self) -> u32 {
        self.nodes
            .iter()
            .map(|n| n.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// The link into input `input` of node `to`.
    #[must_use]
    pub fn link_into(&self, to: u32, input: &str) -> Option<&GraphLink> {
        self.links.iter().find(|l| l.to == to && l.input == input)
    }

    /// A parameter name no parameter node uses yet, based on `base`.
    #[must_use]
    pub fn free_parameter_name(&self, base: &str) -> String {
        let taken: BTreeSet<&str> = self
            .nodes
            .iter()
            .filter_map(|n| n.kind.parameter_name())
            .collect();
        if !taken.contains(base) {
            return base.to_string();
        }
        (2..)
            .map(|i| format!("{base}_{i}"))
            .find(|n| !taken.contains(n.as_str()))
            .unwrap_or_else(|| base.to_string())
    }

    /// Adds a node of `kind` at `pos` and returns its id. Parameters get a free name; a
    /// second Material Output is refused.
    ///
    /// # Errors
    /// [`MaterialGraphError::Edit`] at [`MAX_NODES`] or for a second output.
    pub fn add_node(&mut self, mut kind: NodeKind, pos: Vec2) -> Result<u32, MaterialGraphError> {
        if self.nodes.len() >= MAX_NODES {
            return Err(MaterialGraphError::Edit(format!(
                "a material graph has at most {MAX_NODES} nodes"
            )));
        }
        if kind == NodeKind::Output && self.output_node().is_some() {
            return Err(MaterialGraphError::Edit(
                "the graph already has a Material Output".into(),
            ));
        }
        if let Some(name) = kind.parameter_name_mut() {
            let base = if name.is_empty() {
                "param".to_string()
            } else {
                name.clone()
            };
            *name = self.free_parameter_name(&base);
        }
        let id = self.next_id();
        self.nodes.push(GraphNode::new(id, kind, pos));
        Ok(id)
    }

    /// Whether node `to` feeds node `from` (so a link `from → to` would close a cycle).
    #[must_use]
    pub fn reaches(&self, from: u32, to: u32) -> bool {
        // Walk upstream from `from`: does `to` appear among its inputs' sources?
        let mut stack = vec![from];
        let mut seen = BTreeSet::new();
        while let Some(n) = stack.pop() {
            if n == to {
                return true;
            }
            if !seen.insert(n) {
                continue;
            }
            stack.extend(self.links.iter().filter(|l| l.to == n).map(|l| l.from));
        }
        false
    }

    /// Links output `output` of node `from` into input `input` of node `to`, replacing
    /// whatever fed that input.
    ///
    /// # Errors
    /// [`MaterialGraphError::Edit`] for unknown nodes or pins, a node linked to itself, or
    /// a link that would make a cycle.
    pub fn connect(
        &mut self,
        from: u32,
        output: &str,
        to: u32,
        input: &str,
    ) -> Result<(), MaterialGraphError> {
        let edit = |m: String| Err(MaterialGraphError::Edit(m));
        let Some(src) = self.node(from) else {
            return edit(format!("there is no node {from}"));
        };
        let Some(dst) = self.node(to) else {
            return edit(format!("there is no node {to}"));
        };
        if !nodes::outputs(&src.kind).iter().any(|o| o.name == output) {
            return edit(format!(
                "{} has no output `{output}`",
                nodes::title(&src.kind)
            ));
        }
        if !nodes::inputs(&dst.kind).iter().any(|i| i.name == input) {
            return edit(format!(
                "{} has no input `{input}`",
                nodes::title(&dst.kind)
            ));
        }
        if from == to || self.reaches(from, to) {
            return edit("that link would make a loop (a node cannot feed itself)".into());
        }
        if self.link_into(to, input).is_none() && self.links.len() >= MAX_LINKS {
            return edit(format!("a material graph has at most {MAX_LINKS} links"));
        }
        self.links.retain(|l| !(l.to == to && l.input == input));
        self.links.push(GraphLink {
            from,
            output: output.to_string(),
            to,
            input: input.to_string(),
        });
        Ok(())
    }

    /// Removes the link into input `input` of node `to`; returns whether there was one.
    pub fn disconnect(&mut self, to: u32, input: &str) -> bool {
        let before = self.links.len();
        self.links.retain(|l| !(l.to == to && l.input == input));
        self.links.len() != before
    }

    /// Removes nodes (never the Material Output) and their links; returns how many nodes
    /// were removed.
    pub fn remove_nodes(&mut self, ids: &BTreeSet<u32>) -> usize {
        let output = self.output_node();
        let doomed: BTreeSet<u32> = ids
            .iter()
            .copied()
            .filter(|id| Some(*id) != output)
            .collect();
        let before = self.nodes.len();
        self.nodes.retain(|n| !doomed.contains(&n.id));
        self.links
            .retain(|l| !doomed.contains(&l.from) && !doomed.contains(&l.to));
        before - self.nodes.len()
    }

    /// The nodes `ids` and the links between them, as a graph fragment (what copy puts on
    /// the clipboard). The Material Output is never copied.
    #[must_use]
    pub fn fragment(&self, ids: &BTreeSet<u32>) -> Self {
        let nodes: Vec<GraphNode> = self
            .nodes
            .iter()
            .filter(|n| ids.contains(&n.id) && n.kind != NodeKind::Output)
            .cloned()
            .collect();
        let kept: BTreeSet<u32> = nodes.iter().map(|n| n.id).collect();
        Self {
            description: String::new(),
            preview: PreviewShape::Sphere,
            bounds: 0.0,
            links: self
                .links
                .iter()
                .filter(|l| kept.contains(&l.from) && kept.contains(&l.to))
                .cloned()
                .collect(),
            nodes,
            comments: Vec::new(),
        }
    }

    /// Pastes a fragment: its nodes get new ids and move by `offset`, parameters get free
    /// names, and the links between them come along. Returns the new ids.
    ///
    /// # Errors
    /// [`MaterialGraphError::Edit`] when the graph would exceed its limits.
    pub fn paste(&mut self, fragment: &Self, offset: Vec2) -> Result<Vec<u32>, MaterialGraphError> {
        let nodes: Vec<&GraphNode> = fragment
            .nodes
            .iter()
            .filter(|n| n.kind != NodeKind::Output)
            .collect();
        if self.nodes.len() + nodes.len() > MAX_NODES
            || self.links.len() + fragment.links.len() > MAX_LINKS
        {
            return Err(MaterialGraphError::Edit(
                "pasting would exceed the graph's size limits".into(),
            ));
        }
        let mut map = BTreeMap::new();
        let mut added = Vec::new();
        for n in nodes {
            let mut node = n.clone();
            node.id = self.next_id();
            node.pos += offset;
            if let Some(name) = node.kind.parameter_name_mut() {
                *name = self.free_parameter_name(name);
            }
            map.insert(n.id, node.id);
            added.push(node.id);
            self.nodes.push(node);
        }
        for l in &fragment.links {
            if let (Some(&from), Some(&to)) = (map.get(&l.from), map.get(&l.to)) {
                self.links.push(GraphLink {
                    from,
                    output: l.output.clone(),
                    to,
                    input: l.input.clone(),
                });
            }
        }
        Ok(added)
    }

    /// The textures new materials made from this graph get: `(parameter name, path)` for
    /// texture parameters with a default.
    #[must_use]
    pub fn default_textures(&self) -> BTreeMap<String, String> {
        self.nodes
            .iter()
            .filter_map(|n| match &n.kind {
                NodeKind::TextureParameter { name, default, .. } if !default.is_empty() => {
                    crate::assets::normalize_path(default)
                        .ok()
                        .map(|p| (name.clone(), p))
                }
                _ => None,
            })
            .collect()
    }
}

/// The inputs of a node kind (name, label, accepted values and default).
#[must_use]
pub fn node_inputs(kind: &NodeKind) -> Vec<PinSpec> {
    nodes::inputs(kind)
}

/// The outputs of a node kind (name, label, type when fixed).
#[must_use]
pub fn node_outputs(kind: &NodeKind) -> Vec<OutputSpec> {
    nodes::outputs(kind)
}

/// The display title of a node kind ("Add", "Texture Sample", "Scalar Parameter").
#[must_use]
pub fn node_title(kind: &NodeKind) -> String {
    nodes::title(kind)
}

/// The catalog category of a node kind ("Math", "Inputs", ...).
#[must_use]
pub fn node_category(kind: &NodeKind) -> &'static str {
    nodes::category(kind)
}

/// The type of a value flowing along a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ValueType {
    /// One number.
    Float,
    /// Two numbers.
    Vec2,
    /// Three numbers (positions, normals, colours).
    Vec3,
    /// Four numbers (colours with alpha).
    Vec4,
    /// A texture (only Texture Sample and Triplanar take one).
    Texture,
    /// Material attributes: base colour, metallic, roughness, normal, emissive and
    /// ambient occlusion travelling together (a material layer).
    Attributes,
}

impl ValueType {
    /// Number of components (0 for textures).
    #[must_use]
    pub fn components(self) -> usize {
        match self {
            Self::Float => 1,
            Self::Vec2 => 2,
            Self::Vec3 => 3,
            Self::Vec4 => 4,
            Self::Texture | Self::Attributes => 0,
        }
    }

    /// The vector type with `n` components.
    #[must_use]
    pub fn with_components(n: usize) -> Self {
        match n {
            1 => Self::Float,
            2 => Self::Vec2,
            3 => Self::Vec3,
            _ => Self::Vec4,
        }
    }

    /// Short name as the panel shows it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::Vec2 => "vec2",
            Self::Vec3 => "vec3",
            Self::Vec4 => "vec4",
            Self::Texture => "texture",
            Self::Attributes => "attributes",
        }
    }

    /// The WGSL type.
    #[must_use]
    pub fn wgsl(self) -> &'static str {
        match self {
            Self::Float => "f32",
            Self::Vec2 => "vec2<f32>",
            Self::Vec3 => "vec3<f32>",
            Self::Vec4 | Self::Texture | Self::Attributes => "vec4<f32>",
        }
    }

    /// Converts expression `expr` of this type to `target` along the promotion rules:
    ///
    /// * a `float` widens to any vector by repeating it (`0.5` → `vec3(0.5)`);
    /// * a vector narrows by dropping trailing components (`vec4` → `.xyz`, any → `.x`);
    /// * a `vec3` widens to a `vec4` with `1` as the fourth component (an opaque colour);
    /// * a `vec2` does not widen (where should the third component come from? use
    ///   Combine), and textures convert to nothing.
    ///
    /// # Errors
    /// A message for conversions the rules do not allow.
    pub fn convert(self, expr: &str, target: Self) -> Result<String, String> {
        use ValueType::{Attributes, Float, Texture, Vec2, Vec3, Vec4};
        Ok(match (self, target) {
            (a, b) if a == b => expr.to_string(),
            (Texture | Attributes, _) | (_, Texture | Attributes) => {
                return Err(format!(
                    "expects a {}, got a {}",
                    target.name(),
                    self.name()
                ));
            }
            (Float, t) => format!("{}({expr})", t.wgsl()),
            (_, Float) => format!("({expr}).x"),
            (Vec3 | Vec4, Vec2) => format!("({expr}).xy"),
            (Vec4, Vec3) => format!("({expr}).xyz"),
            (Vec3, Vec4) => format!("vec4<f32>({expr}, 1.0)"),
            (Vec2, Vec3 | Vec4) | (Vec3 | Vec4 | Vec2, _) => {
                return Err(format!(
                    "expects a {}, got a {} (a {} cannot widen; build one with Combine)",
                    target.name(),
                    self.name(),
                    self.name()
                ));
            }
        })
    }
}

#[cfg(test)]
mod tests;

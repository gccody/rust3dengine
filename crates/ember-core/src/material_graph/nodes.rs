//! What each node kind looks like from outside: its title, category, input pins (what
//! they accept and what an unconnected pin reads) and output pins, plus the catalog the
//! panel's "add node" menu searches.

use glam::{Vec2, Vec3, Vec4};
use serde::{Deserialize, Serialize};

use super::functions::{IN_LABELS, IN_PINS, OUT_LABELS, OUT_PINS};
use super::{NodeKind, ValueType};

/// How a texture parameter's texels are stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextureKind {
    /// sRGB colour (decoded to linear when sampled); unassigned reads white.
    #[default]
    Color,
    /// Linear data (masks, heights); unassigned reads white.
    Linear,
    /// A tangent-space normal map; Texture Sample's `rgb` is the unpacked normal.
    Normal,
}

impl TextureKind {
    /// Every kind with its label.
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Color, "Color"),
        (Self::Linear, "Linear data"),
        (Self::Normal, "Normal map"),
    ];

    /// The custom-shader `// @texture` keyword.
    #[must_use]
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Color => "color",
            Self::Linear => "linear",
            Self::Normal => "normal",
        }
    }
}

/// A texture slot of the material itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MaterialSlot {
    /// Base colour texture.
    #[default]
    BaseColor,
    /// Metallic (B) / roughness (G) texture.
    MetallicRoughness,
    /// Normal map.
    Normal,
    /// Ambient occlusion texture.
    Occlusion,
    /// Emissive texture.
    Emissive,
}

impl MaterialSlot {
    /// Every slot with its label.
    pub const ALL: [(Self, &'static str); 5] = [
        (Self::BaseColor, "Base color"),
        (Self::MetallicRoughness, "Metallic/roughness"),
        (Self::Normal, "Normal map"),
        (Self::Occlusion, "Occlusion"),
        (Self::Emissive, "Emissive"),
    ];

    /// The WGSL slot constant.
    #[must_use]
    pub fn constant(self) -> &'static str {
        match self {
            Self::BaseColor => "SLOT_BASE_COLOR",
            Self::MetallicRoughness => "SLOT_METALLIC_ROUGHNESS",
            Self::Normal => "SLOT_NORMAL",
            Self::Occlusion => "SLOT_OCCLUSION",
            Self::Emissive => "SLOT_EMISSIVE",
        }
    }

    /// The label.
    #[must_use]
    pub fn label(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(s, _)| *s == self)
            .map_or("Base color", |(_, l)| l)
    }
}

/// A procedural noise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NoiseKind {
    /// Smooth value noise in [0, 1].
    #[default]
    Value,
    /// Gradient (Perlin) noise in [0, 1].
    Gradient,
    /// Cellular noise: distance to the nearest cell point and a random value per cell.
    Voronoi,
}

/// A math operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MathOp {
    /// `a + b`.
    Add,
    /// `a - b`.
    Subtract,
    /// `a * b` (per component).
    Multiply,
    /// `a / b` (per component).
    Divide,
    /// Smaller of `a` and `b`.
    Min,
    /// Larger of `a` and `b`.
    Max,
    /// `base` raised to `exponent`.
    Power,
    /// Linear blend from `a` to `b` by `t`.
    Lerp,
    /// `x` limited to `[min, max]`.
    Clamp,
    /// `x` limited to `[0, 1]`.
    Saturate,
    /// Smooth Hermite step of `x` between two edges.
    Smoothstep,
    /// 0 below `edge`, 1 from it.
    Step,
    /// `x` mapped from one range to another.
    Remap,
    /// Dot product.
    Dot,
    /// Cross product of two `vec3`s.
    Cross,
    /// Unit vector in the same direction.
    Normalize,
    /// Length of a vector.
    Length,
    /// Distance between two points.
    Distance,
    /// `1 - x`.
    OneMinus,
    /// `-x`.
    Negate,
    /// Sine (radians).
    Sin,
    /// Cosine (radians).
    Cos,
    /// Absolute value.
    Abs,
    /// Fractional part.
    Frac,
    /// Rounded down.
    Floor,
    /// Rounded up.
    Ceil,
    /// Square root.
    Sqrt,
}

impl MathOp {
    /// Every operation in menu order.
    pub const ALL: [Self; 27] = [
        Self::Add,
        Self::Subtract,
        Self::Multiply,
        Self::Divide,
        Self::Min,
        Self::Max,
        Self::Power,
        Self::Lerp,
        Self::Clamp,
        Self::Saturate,
        Self::Smoothstep,
        Self::Step,
        Self::Remap,
        Self::Dot,
        Self::Cross,
        Self::Normalize,
        Self::Length,
        Self::Distance,
        Self::OneMinus,
        Self::Negate,
        Self::Sin,
        Self::Cos,
        Self::Abs,
        Self::Frac,
        Self::Floor,
        Self::Ceil,
        Self::Sqrt,
    ];

    /// The title.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Add => "Add",
            Self::Subtract => "Subtract",
            Self::Multiply => "Multiply",
            Self::Divide => "Divide",
            Self::Min => "Min",
            Self::Max => "Max",
            Self::Power => "Power",
            Self::Lerp => "Lerp",
            Self::Clamp => "Clamp",
            Self::Saturate => "Saturate",
            Self::Smoothstep => "Smoothstep",
            Self::Step => "Step",
            Self::Remap => "Remap",
            Self::Dot => "Dot",
            Self::Cross => "Cross",
            Self::Normalize => "Normalize",
            Self::Length => "Length",
            Self::Distance => "Distance",
            Self::OneMinus => "One Minus",
            Self::Negate => "Negate",
            Self::Sin => "Sine",
            Self::Cos => "Cosine",
            Self::Abs => "Abs",
            Self::Frac => "Frac",
            Self::Floor => "Floor",
            Self::Ceil => "Ceil",
            Self::Sqrt => "Square Root",
        }
    }

    fn keywords(self) -> &'static str {
        match self {
            Self::Add => "plus sum +",
            Self::Subtract => "minus difference -",
            Self::Multiply => "times product scale *",
            Self::Divide => "quotient /",
            Self::Lerp => "mix blend interpolate linear",
            Self::Clamp => "limit range",
            Self::Saturate => "clamp01",
            Self::Power => "pow exponent",
            Self::OneMinus => "invert 1-x",
            Self::Remap => "map range fit",
            Self::Frac => "fract fraction",
            Self::Smoothstep => "smooth step",
            Self::Sin => "sin wave",
            Self::Cos => "cos wave",
            _ => "",
        }
    }
}

/// What an input pin accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinClass {
    /// Exactly this type (after the promotion rules of [`ValueType::convert`]).
    Fixed(ValueType),
    /// Any number or vector; the node's generic inputs must agree (a `float` goes with
    /// any vector).
    Generic,
    /// A position for noise: a `vec3`, or a `vec2`/`float` padded with zeros.
    Coords,
    /// Any number or vector, kept as it is (Split's input).
    Any,
}

/// What an unconnected input reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PinDefault {
    /// A constant (only the pin's components are used); the node may store its own.
    Value([f32; 4]),
    /// The mesh's UVs.
    Uv,
    /// The world position.
    WorldPosition,
    /// The world normal.
    WorldNormal,
    /// The time in seconds.
    Time,
    /// Nothing: the pin must be connected.
    Required,
}

/// An input pin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PinSpec {
    /// Name (what links and stored values use).
    pub name: &'static str,
    /// Label on the node.
    pub label: &'static str,
    /// What it accepts.
    pub class: PinClass,
    /// What it reads unconnected.
    pub default: PinDefault,
}

/// An output pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputSpec {
    /// Name.
    pub name: &'static str,
    /// Label on the node.
    pub label: &'static str,
    /// Its type when it does not depend on the inputs (`None`: the node's generic type).
    pub ty: Option<ValueType>,
}

/// One entry of the add-node menu.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogEntry {
    /// Menu category.
    pub category: &'static str,
    /// Title.
    pub title: String,
    /// The node it adds.
    pub kind: NodeKind,
    /// Extra search words.
    pub keywords: &'static str,
}

const fn pin(
    name: &'static str,
    label: &'static str,
    class: PinClass,
    default: PinDefault,
) -> PinSpec {
    PinSpec {
        name,
        label,
        class,
        default,
    }
}

const fn value(name: &'static str, label: &'static str, class: PinClass, v: f32) -> PinSpec {
    pin(name, label, class, PinDefault::Value([v, v, v, v]))
}

const fn out(name: &'static str, label: &'static str, ty: Option<ValueType>) -> OutputSpec {
    OutputSpec { name, label, ty }
}

use PinClass::{Coords, Fixed, Generic};
use ValueType::{Attributes, Float, Texture, Vec2 as V2, Vec3 as V3, Vec4 as V4};

/// The material attributes (a layer) in order: `(name, label, type)`. Make Attributes
/// takes them, Break Attributes gives them, and the Material Output's Material
/// Attributes pin fills the ones not connected separately.
pub const ATTRIBUTE_PINS: [(&str, &str, ValueType); 6] = [
    ("base_color", "Base Color", V3),
    ("metallic", "Metallic", Float),
    ("roughness", "Roughness", Float),
    ("normal", "Normal", V3),
    ("emissive", "Emissive", V3),
    ("ao", "Ambient Occlusion", Float),
];

/// The Material Output's pins in order.
pub(crate) const OUTPUT_PINS: [PinSpec; 13] = [
    pin(
        "attributes",
        "Material Attributes",
        Fixed(Attributes),
        PinDefault::Required,
    ),
    pin("base_color", "Base Color", Fixed(V3), PinDefault::Required),
    pin("metallic", "Metallic", Fixed(Float), PinDefault::Required),
    pin("roughness", "Roughness", Fixed(Float), PinDefault::Required),
    pin("normal", "Normal", Fixed(V3), PinDefault::Required),
    pin("emissive", "Emissive", Fixed(V3), PinDefault::Required),
    pin(
        "ao",
        "Ambient Occlusion",
        Fixed(Float),
        PinDefault::Required,
    ),
    pin("opacity", "Opacity", Fixed(Float), PinDefault::Required),
    pin(
        "opacity_mask",
        "Opacity Mask",
        Fixed(Float),
        PinDefault::Required,
    ),
    pin("clearcoat", "Clearcoat", Fixed(Float), PinDefault::Required),
    pin(
        "clearcoat_roughness",
        "Clearcoat Roughness",
        Fixed(Float),
        PinDefault::Required,
    ),
    pin("sheen", "Sheen", Fixed(V3), PinDefault::Required),
    pin(
        "world_offset",
        "World Position Offset",
        Fixed(V3),
        PinDefault::Required,
    ),
];

/// The input pins of `kind`.
#[must_use]
pub fn inputs(kind: &NodeKind) -> Vec<PinSpec> {
    let uv = pin("uv", "UV", Fixed(V2), PinDefault::Uv);
    match kind {
        NodeKind::Output => OUTPUT_PINS.to_vec(),
        NodeKind::TextureSample => vec![
            pin("texture", "Texture", Fixed(Texture), PinDefault::Required),
            uv,
        ],
        NodeKind::Math(op) => math_inputs(*op),
        NodeKind::Split => vec![pin("in", "In", PinClass::Any, PinDefault::Value([0.0; 4]))],
        NodeKind::Combine => vec![
            value("x", "X", Fixed(Float), 0.0),
            value("y", "Y", Fixed(Float), 0.0),
            value("z", "Z", Fixed(Float), 0.0),
            value("w", "W", Fixed(Float), 1.0),
        ],
        NodeKind::Noise(kind) => {
            let mut pins = vec![
                pin("position", "Position", Coords, PinDefault::WorldPosition),
                value("scale", "Scale", Fixed(Float), 1.0),
            ];
            if *kind == NoiseKind::Voronoi {
                pins.push(value("jitter", "Jitter", Fixed(Float), 1.0));
            }
            pins
        }
        NodeKind::Fresnel => vec![
            value("exponent", "Exponent", Fixed(Float), 5.0),
            value("base", "Base Reflect", Fixed(Float), 0.04),
            pin("normal", "Normal", Fixed(V3), PinDefault::WorldNormal),
        ],
        NodeKind::NormalBlend => vec![
            pin(
                "a",
                "Base",
                Fixed(V3),
                PinDefault::Value([0.0, 0.0, 1.0, 0.0]),
            ),
            pin(
                "b",
                "Detail",
                Fixed(V3),
                PinDefault::Value([0.0, 0.0, 1.0, 0.0]),
            ),
        ],
        NodeKind::Triplanar => vec![
            pin("texture", "Texture", Fixed(Texture), PinDefault::Required),
            pin("position", "Position", Fixed(V3), PinDefault::WorldPosition),
            pin("normal", "Normal", Fixed(V3), PinDefault::WorldNormal),
            value("scale", "Scale", Fixed(Float), 1.0),
            value("sharpness", "Sharpness", Fixed(Float), 4.0),
        ],
        NodeKind::Panner => vec![
            uv,
            pin(
                "speed",
                "Speed",
                Fixed(V2),
                PinDefault::Value([0.1, 0.0, 0.0, 0.0]),
            ),
            pin("time", "Time", Fixed(Float), PinDefault::Time),
        ],
        NodeKind::Rotator => vec![
            uv,
            pin(
                "center",
                "Center",
                Fixed(V2),
                PinDefault::Value([0.5, 0.5, 0.0, 0.0]),
            ),
            value("speed", "Speed", Fixed(Float), 1.0),
            pin("time", "Time", Fixed(Float), PinDefault::Time),
        ],
        NodeKind::FunctionInput { ty, default, .. } => {
            vec![pin(
                "value",
                "Preview",
                Fixed(*ty),
                default.pin_default(*ty),
            )]
        }
        NodeKind::FunctionOutput { ty, .. } => {
            vec![pin("value", "Value", Fixed(*ty), PinDefault::Required)]
        }
        NodeKind::Function(call) => call
            .inputs
            .iter()
            .zip(IN_PINS.iter().zip(IN_LABELS))
            .map(|(p, (name, label))| pin(name, label, Fixed(p.ty), p.default.pin_default(p.ty)))
            .collect(),
        NodeKind::MakeAttributes => vec![
            pin(
                "base_color",
                "Base Color",
                Fixed(V3),
                PinDefault::Value([0.8, 0.8, 0.8, 0.0]),
            ),
            value("metallic", "Metallic", Fixed(Float), 0.0),
            value("roughness", "Roughness", Fixed(Float), 0.5),
            pin(
                "normal",
                "Normal",
                Fixed(V3),
                PinDefault::Value([0.0, 0.0, 1.0, 0.0]),
            ),
            value("emissive", "Emissive", Fixed(V3), 0.0),
            value("ao", "Ambient Occlusion", Fixed(Float), 1.0),
        ],
        NodeKind::BreakAttributes => vec![pin(
            "attributes",
            "Attributes",
            Fixed(Attributes),
            PinDefault::Required,
        )],
        NodeKind::BlendAttributes => vec![
            pin("base", "Base", Fixed(Attributes), PinDefault::Required),
            pin("layer", "Layer", Fixed(Attributes), PinDefault::Required),
            value("alpha", "Alpha", Fixed(Float), 0.5),
        ],
        _ => Vec::new(),
    }
}

fn math_inputs(op: MathOp) -> Vec<PinSpec> {
    let a = value("a", "A", Generic, 0.0);
    let b = value("b", "B", Generic, 1.0);
    let x = value("x", "X", Generic, 0.0);
    match op {
        MathOp::Add | MathOp::Subtract => vec![a, value("b", "B", Generic, 0.0)],
        MathOp::Multiply | MathOp::Divide | MathOp::Min | MathOp::Max => {
            vec![value("a", "A", Generic, 1.0), b]
        }
        MathOp::Power => vec![
            value("base", "Base", Generic, 1.0),
            value("exponent", "Exponent", Generic, 2.0),
        ],
        MathOp::Lerp => vec![a, b, value("t", "Alpha", Generic, 0.5)],
        MathOp::Clamp => vec![
            x,
            value("min", "Min", Generic, 0.0),
            value("max", "Max", Generic, 1.0),
        ],
        MathOp::Smoothstep => vec![
            value("edge0", "Edge 0", Generic, 0.0),
            value("edge1", "Edge 1", Generic, 1.0),
            x,
        ],
        MathOp::Step => vec![value("edge", "Edge", Generic, 0.5), x],
        MathOp::Remap => vec![
            x,
            value("in_min", "In Min", Generic, 0.0),
            value("in_max", "In Max", Generic, 1.0),
            value("out_min", "Out Min", Generic, 0.0),
            value("out_max", "Out Max", Generic, 1.0),
        ],
        MathOp::Dot | MathOp::Distance => vec![a, value("b", "B", Generic, 0.0)],
        MathOp::Cross => vec![
            pin("a", "A", Fixed(V3), PinDefault::Value([1.0, 0.0, 0.0, 0.0])),
            pin("b", "B", Fixed(V3), PinDefault::Value([0.0, 1.0, 0.0, 0.0])),
        ],
        _ => vec![x],
    }
}

/// The output pins of `kind`.
#[must_use]
pub fn outputs(kind: &NodeKind) -> Vec<OutputSpec> {
    match kind {
        NodeKind::Output => Vec::new(),
        NodeKind::TexCoord => vec![out("uv", "UV", Some(V2))],
        NodeKind::WorldPosition | NodeKind::ObjectPosition => {
            vec![out("position", "Position", Some(V3))]
        }
        NodeKind::WorldNormal => vec![out("normal", "Normal", Some(V3))],
        NodeKind::ViewDirection => vec![out("direction", "Direction", Some(V3))],
        NodeKind::Time => vec![out("time", "Time", Some(Float))],
        NodeKind::VertexColor => vec![
            out("rgba", "RGBA", Some(V4)),
            out("rgb", "RGB", Some(V3)),
            out("a", "A", Some(Float)),
        ],
        NodeKind::CameraDistance => vec![out("distance", "Distance", Some(Float))],
        NodeKind::Scalar(_) | NodeKind::ScalarParameter { .. } => {
            vec![out("value", "Value", Some(Float))]
        }
        NodeKind::Vector2(_) => vec![out("value", "Value", Some(V2))],
        NodeKind::Vector3(_) => vec![out("value", "Value", Some(V3))],
        NodeKind::Vector4(_) | NodeKind::VectorParameter { .. } => {
            vec![out("value", "Value", Some(V4))]
        }
        NodeKind::Color(_) | NodeKind::ColorParameter { .. } => {
            vec![out("rgb", "RGB", Some(V3))]
        }
        NodeKind::TextureParameter { .. } | NodeKind::MaterialTexture(_) => {
            vec![out("texture", "Texture", Some(Texture))]
        }
        NodeKind::TextureSample => vec![
            out("rgba", "RGBA", Some(V4)),
            out("rgb", "RGB", Some(V3)),
            out("r", "R", Some(Float)),
            out("g", "G", Some(Float)),
            out("b", "B", Some(Float)),
            out("a", "A", Some(Float)),
        ],
        NodeKind::Math(op) => match op {
            MathOp::Dot | MathOp::Length | MathOp::Distance => {
                vec![out("result", "Result", Some(Float))]
            }
            MathOp::Cross => vec![out("result", "Result", Some(V3))],
            _ => vec![out("result", "Result", None)],
        },
        NodeKind::Split => vec![
            out("x", "X", Some(Float)),
            out("y", "Y", Some(Float)),
            out("z", "Z", Some(Float)),
            out("w", "W", Some(Float)),
        ],
        NodeKind::Combine => vec![
            out("xy", "XY", Some(V2)),
            out("xyz", "XYZ", Some(V3)),
            out("xyzw", "XYZW", Some(V4)),
        ],
        NodeKind::Noise(NoiseKind::Voronoi) => vec![
            out("distance", "Distance", Some(Float)),
            out("cell", "Cell", Some(Float)),
        ],
        NodeKind::Noise(_) => vec![out("value", "Value", Some(Float))],
        NodeKind::Fresnel => vec![out("value", "Value", Some(Float))],
        NodeKind::NormalBlend => vec![out("normal", "Normal", Some(V3))],
        NodeKind::Triplanar => vec![out("rgba", "RGBA", Some(V4)), out("rgb", "RGB", Some(V3))],
        NodeKind::Panner | NodeKind::Rotator => vec![out("uv", "UV", Some(V2))],
        NodeKind::FunctionInput { ty, .. } => vec![out("value", "Value", Some(*ty))],
        // The function's result leaves through the call node.
        NodeKind::FunctionOutput { .. } => Vec::new(),
        NodeKind::Function(call) => call
            .outputs
            .iter()
            .zip(OUT_PINS.iter().zip(OUT_LABELS))
            .map(|(p, (name, label))| out(name, label, Some(p.ty)))
            .collect(),
        NodeKind::MakeAttributes | NodeKind::BlendAttributes => {
            vec![out("attributes", "Attributes", Some(Attributes))]
        }
        NodeKind::BreakAttributes => ATTRIBUTE_PINS
            .iter()
            .map(|(name, label, ty)| out(name, label, Some(*ty)))
            .collect(),
    }
}

/// The display title of `kind`.
#[must_use]
pub fn title(kind: &NodeKind) -> String {
    match kind {
        NodeKind::Output => "Material Output".into(),
        NodeKind::TexCoord => "Texture Coordinate".into(),
        NodeKind::WorldPosition => "World Position".into(),
        NodeKind::ObjectPosition => "Object Position".into(),
        NodeKind::WorldNormal => "World Normal".into(),
        NodeKind::ViewDirection => "View Direction".into(),
        NodeKind::Time => "Time".into(),
        NodeKind::VertexColor => "Vertex Color".into(),
        NodeKind::CameraDistance => "Camera Distance".into(),
        NodeKind::Scalar(_) => "Scalar".into(),
        NodeKind::Vector2(_) => "Vector 2".into(),
        NodeKind::Vector3(_) => "Vector 3".into(),
        NodeKind::Vector4(_) => "Vector 4".into(),
        NodeKind::Color(_) => "Color".into(),
        NodeKind::ScalarParameter { name, .. } => format!("Scalar Parameter · {name}"),
        NodeKind::VectorParameter { name, .. } => format!("Vector Parameter · {name}"),
        NodeKind::ColorParameter { name, .. } => format!("Color Parameter · {name}"),
        NodeKind::TextureParameter { name, .. } => format!("Texture Parameter · {name}"),
        NodeKind::MaterialTexture(slot) => format!("Material Texture · {}", slot.label()),
        NodeKind::TextureSample => "Texture Sample".into(),
        NodeKind::Math(op) => op.title().into(),
        NodeKind::Split => "Split".into(),
        NodeKind::Combine => "Combine".into(),
        NodeKind::Noise(NoiseKind::Value) => "Value Noise".into(),
        NodeKind::Noise(NoiseKind::Gradient) => "Gradient Noise".into(),
        NodeKind::Noise(NoiseKind::Voronoi) => "Voronoi".into(),
        NodeKind::Fresnel => "Fresnel".into(),
        NodeKind::NormalBlend => "Normal Blend".into(),
        NodeKind::Triplanar => "Triplanar".into(),
        NodeKind::Panner => "Panner".into(),
        NodeKind::Rotator => "Rotator".into(),
        NodeKind::FunctionInput { name, .. } => format!("Function Input · {name}"),
        NodeKind::FunctionOutput { name, .. } => format!("Function Output · {name}"),
        NodeKind::Function(call) => format!("Function · {}", call.name()),
        NodeKind::MakeAttributes => "Make Attributes".into(),
        NodeKind::BreakAttributes => "Break Attributes".into(),
        NodeKind::BlendAttributes => "Layer Blend".into(),
    }
}

/// The catalog category of `kind`.
#[must_use]
pub fn category(kind: &NodeKind) -> &'static str {
    match kind {
        NodeKind::Output => "Output",
        NodeKind::TexCoord
        | NodeKind::WorldPosition
        | NodeKind::ObjectPosition
        | NodeKind::WorldNormal
        | NodeKind::ViewDirection
        | NodeKind::Time
        | NodeKind::VertexColor
        | NodeKind::CameraDistance => "Inputs",
        NodeKind::Scalar(_)
        | NodeKind::Vector2(_)
        | NodeKind::Vector3(_)
        | NodeKind::Vector4(_)
        | NodeKind::Color(_) => "Constants",
        NodeKind::ScalarParameter { .. }
        | NodeKind::VectorParameter { .. }
        | NodeKind::ColorParameter { .. }
        | NodeKind::TextureParameter { .. } => "Parameters",
        NodeKind::MaterialTexture(_) | NodeKind::TextureSample | NodeKind::Triplanar => "Textures",
        NodeKind::Math(_) | NodeKind::Split | NodeKind::Combine => "Math",
        NodeKind::Noise(_) => "Noise",
        NodeKind::Fresnel | NodeKind::NormalBlend => "Shading",
        NodeKind::Panner | NodeKind::Rotator => "UV",
        NodeKind::FunctionInput { .. }
        | NodeKind::FunctionOutput { .. }
        | NodeKind::Function(_) => "Functions",
        NodeKind::MakeAttributes | NodeKind::BreakAttributes | NodeKind::BlendAttributes => {
            "Layers"
        }
    }
}

/// Every number stored in a node kind (checked for finiteness when a graph is read).
pub(crate) fn kind_numbers(kind: &NodeKind) -> Vec<f32> {
    match kind {
        NodeKind::Scalar(v) => vec![*v],
        NodeKind::Vector2(v) => v.to_array().to_vec(),
        NodeKind::Vector3(v) | NodeKind::Color(v) => v.to_array().to_vec(),
        NodeKind::Vector4(v) => v.to_array().to_vec(),
        NodeKind::ScalarParameter {
            default, min, max, ..
        } => vec![*default, *min, *max],
        NodeKind::VectorParameter { default, .. } => default.to_array().to_vec(),
        NodeKind::ColorParameter { default, .. } => default.to_array().to_vec(),
        NodeKind::FunctionInput { default, .. } => default.numbers(),
        NodeKind::Function(call) => call
            .inputs
            .iter()
            .flat_map(|p| p.default.numbers())
            .collect(),
        _ => Vec::new(),
    }
}

/// Every node the add-node menu offers, grouped by category in menu order. The Material
/// Output is not listed (a graph has exactly one, created with it).
#[must_use]
pub fn catalog() -> Vec<CatalogEntry> {
    let mut entries = Vec::new();
    let mut add = |kind: NodeKind, keywords: &'static str| {
        entries.push(CatalogEntry {
            category: category(&kind),
            title: match &kind {
                NodeKind::ScalarParameter { .. } => "Scalar Parameter".into(),
                NodeKind::VectorParameter { .. } => "Vector Parameter".into(),
                NodeKind::ColorParameter { .. } => "Color Parameter".into(),
                NodeKind::TextureParameter { .. } => "Texture Parameter".into(),
                k => title(k),
            },
            kind,
            keywords,
        });
    };
    add(NodeKind::TexCoord, "uv texcoord coordinates");
    add(NodeKind::WorldPosition, "absolute world position pos");
    add(NodeKind::ObjectPosition, "object origin pivot actor");
    add(NodeKind::WorldNormal, "vertex normal");
    add(NodeKind::ViewDirection, "camera vector eye");
    add(NodeKind::Time, "seconds animate");
    add(NodeKind::VertexColor, "vertex paint colour");
    add(NodeKind::CameraDistance, "depth fade pixel depth");
    add(NodeKind::Scalar(1.0), "constant number float 1");
    add(NodeKind::Vector2(Vec2::ZERO), "constant2 float2");
    add(NodeKind::Vector3(Vec3::ZERO), "constant3 float3");
    add(NodeKind::Vector4(Vec4::ZERO), "constant4 float4");
    add(NodeKind::Color(Vec3::ONE), "colour rgb constant");
    add(
        NodeKind::ScalarParameter {
            name: "amount".into(),
            default: 0.5,
            min: 0.0,
            max: 1.0,
            group: String::new(),
        },
        "float exposed instance",
    );
    add(
        NodeKind::VectorParameter {
            name: "vector".into(),
            default: Vec4::ZERO,
            group: String::new(),
        },
        "vec4 exposed instance",
    );
    add(
        NodeKind::ColorParameter {
            name: "tint".into(),
            default: Vec3::ONE,
            group: String::new(),
        },
        "colour tint exposed instance",
    );
    add(
        NodeKind::TextureParameter {
            name: "texture".into(),
            kind: TextureKind::Color,
            default: String::new(),
            group: String::new(),
        },
        "texture2d map exposed instance",
    );
    add(NodeKind::TextureSample, "sample texture2d image");
    add(
        NodeKind::MaterialTexture(MaterialSlot::BaseColor),
        "albedo diffuse material slot",
    );
    add(NodeKind::Triplanar, "world aligned box projection");
    for op in MathOp::ALL {
        add(NodeKind::Math(op), op.keywords());
    }
    add(NodeKind::Split, "break components swizzle mask");
    add(NodeKind::Combine, "append make vector merge");
    add(NodeKind::Noise(NoiseKind::Value), "random clouds");
    add(NodeKind::Noise(NoiseKind::Gradient), "perlin random");
    add(NodeKind::Noise(NoiseKind::Voronoi), "cellular worley cells");
    add(NodeKind::Fresnel, "rim edge facing");
    add(NodeKind::NormalBlend, "detail normal combine");
    add(NodeKind::Panner, "scroll move uv");
    add(NodeKind::Rotator, "rotate spin uv");
    add(
        NodeKind::MakeAttributes,
        "material layer attributes make set",
    );
    add(
        NodeKind::BreakAttributes,
        "material layer attributes break get split",
    );
    add(
        NodeKind::BlendAttributes,
        "material layer blend mix mask attributes",
    );
    add(
        NodeKind::FunctionInput {
            name: "input".into(),
            ty: Float,
            default: super::FunctionDefault::default(),
        },
        "material function parameter argument in",
    );
    add(
        NodeKind::FunctionOutput {
            name: "result".into(),
            ty: Float,
        },
        "material function result return out",
    );
    entries
}

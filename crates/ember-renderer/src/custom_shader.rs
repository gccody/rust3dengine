//! Custom material shaders: small WGSL functions written by users that change how a
//! material's surface looks (ramps, triplanar mapping, vertex-colour blending, wind,
//! dissolve, ...), compiled into the engine's own mesh shader.
//!
//! Stylised effects need code, and a node graph was out of scope, so a material can name a
//! WGSL file defining up to three functions with fixed signatures:
//!
//! * `fn vertex(input: VertexInput) -> vec3<f32>`: the vertex's new world position;
//! * `fn surface(input: SurfaceInput, s: Surface) -> Surface`: the material at a pixel
//!   (colour, alpha, metallic, roughness, normal, emission, occlusion);
//! * `fn light(input: LightInput, s: Surface) -> vec3<f32>`: the light one lamp reflects
//!   (replacing the PBR response).
//!
//! The functions are spliced into the PBR mesh shader, so they get shadows, every light,
//! fog, the prepass, MSAA, skinning and the shadow pass (displaced vertices cast displaced
//! shadows) for free. `// @param name: float = 0.5 [0, 1] Label` lines declare up to 16
//! numbers of material parameters that materials and scripts set and the shader reads as
//! `input.params.name`. `// @texture name: color Label` lines declare up to
//! [`MAX_SHADER_TEXTURES`] textures of its own (a detail map, a height map, a mask) that
//! materials assign and the shader samples with `sample_texture(TEXTURE_NAME, uv)`.
//!
//! The mesh fragment stage already binds the 16 sampled textures WebGPU guarantees, so the
//! extra textures need a raised device limit: [`crate::GpuContext::required_limits`] asks
//! for [`SHADER_TEXTURE_LIMIT`] where the adapter offers it (every desktop Vulkan, DX12 and
//! Metal adapter does). Only shaders that declare textures use the larger material layout
//! (`Pipelines::textured_layouts`), so other materials bind exactly what they did. On a
//! device without the slots the shader still runs, from a second module compiled with
//! [`compile`] in which every `sample_texture*` call returns what an unassigned texture
//! reads (`TextureKind::fallback`), and a warning is logged.
//!
//! **User code is untrusted.** A broken or hostile shader must never crash the editor or the
//! game or lose the GPU device. [`compile`] therefore checks it in stages, on a worker
//! thread with a [`COMPILE_STACK_BYTES`] stack (never on the caller's thread):
//!
//! 1. A token pre-scan (`custom_shader_scan.rs`) bounds what naga would recurse on: at most
//!    [`MAX_OPERATORS_PER_STATEMENT`] operators per statement, brackets nested at most
//!    [`MAX_NESTING`] deep, at most [`MAX_ELSE_IF`] `else if` branches per function. It also
//!    refuses declarations named after WGSL built-ins, predeclared types and aliases and
//!    reserved words (`fn all`, `alias vec3f`, `let sqrt`), which would otherwise change
//!    what the engine's own code means. It then **bounds every loop**: each call of a user
//!    function runs at most [`MAX_LOOP_ITERATIONS`] loop iterations in total (a counter the
//!    scan inserts breaks out of the loop), and a function that loops may not be called
//!    inside a loop, so iteration bounds never multiply. A loop that never ends therefore
//!    ends; a heavy loop body can still make a frame slow (the cost is the user's), but it
//!    cannot hang the GPU.
//! 2. The snippet is validated *in isolation*: together with the API it is allowed to see
//!    (`custom_types.wgsl` and placeholder bodies of the binding helpers), nothing else, so
//!    any reference to the engine's internals (lights, draw data, bind groups) is an
//!    unknown identifier. The isolated module must declare no module-scope variables,
//!    bindings, overrides or entry points, stay below size limits (source bytes, functions,
//!    expressions, the size of every type it creates, and [`MAX_INLINED_EXPRESSIONS`] for
//!    a function with every call it makes inlined, which stops call trees whose size
//!    doubles with each level) and its declarations must not reuse names of the engine's
//!    shader.
//! 3. Only then is it composed into the real mesh module, which naga validates again
//!    (stage rules, uniformity). The validated naga module is what the renderer hands to
//!    wgpu (`ShaderSource::Naga`), so no WGSL is parsed again on the render thread.
//!
//! On the GPU side the renderer creates the module and every pipeline inside wgpu error
//! scopes (pipelines on worker threads, see `renderer/custom.rs`), so an error no CPU check
//! caught is reported instead of reaching wgpu's panicking default handler. A material
//! whose shader failed renders with the built-in shading (the runtime additionally shows an
//! unmistakable error material) and the error, with the user's line number, is reported.
//! Non-finite results of the functions are replaced on the GPU by the material's own
//! values, so a division by zero cannot poison the HDR image.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, OnceLock};

use glam::Vec4;

use crate::gpu_util::src;

#[path = "custom_shader_scan.rs"]
mod scan;

pub use scan::{MAX_ELSE_IF, MAX_LOOP_ITERATIONS, MAX_NESTING, MAX_OPERATORS_PER_STATEMENT};

/// Largest accepted shader source in bytes.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// Numbers available to a shader's parameters (four `vec4`s per draw).
pub const MAX_PARAM_FLOATS: usize = 16;
/// Most functions a shader may define.
pub const MAX_USER_FUNCTIONS: usize = 64;
/// Most expressions over all functions of a shader (bounds the work per pixel).
pub const MAX_USER_EXPRESSIONS: usize = 16_384;
/// Most expressions of one function counting every function it calls, inlined (a call tree
/// in which each function calls the previous one twice doubles per level).
pub const MAX_INLINED_EXPRESSIONS: u64 = 65_536;
/// Stack of the thread [`compile`] runs naga on.
pub const COMPILE_STACK_BYTES: usize = 64 * 1024 * 1024;
/// Largest size in bytes of any type a shader creates (e.g. a local array).
pub const MAX_TYPE_BYTES: u32 = 4096;
/// Largest culling margin (`// @bounds`) in world units.
pub const MAX_BOUNDS_PADDING: f32 = 1000.0;
/// Parameter values are clamped to `±PARAM_LIMIT`.
pub const PARAM_LIMIT: f32 = 1.0e6;
/// Longest parameter name.
pub const MAX_PARAM_NAME: usize = 32;
/// Most `// @texture` declarations of a shader.
pub const MAX_SHADER_TEXTURES: usize = 4;
/// Sampled textures per shader stage a device needs for shaders' own textures: the
/// forward pipelines' 16 plus [`MAX_SHADER_TEXTURES`].
pub const SHADER_TEXTURE_LIMIT: u32 = 16 + MAX_SHADER_TEXTURES as u32;
/// Material group binding of the shader textures' sampler; the textures follow it.
pub(crate) const SHADER_TEXTURE_BINDING: u32 = 15;

/// The three functions a shader may define, with their required signatures.
pub const HOOK_SIGNATURES: [(&str, &str); 3] = [
    ("vertex", "fn vertex(input: VertexInput) -> vec3<f32>"),
    (
        "surface",
        "fn surface(input: SurfaceInput, s: Surface) -> Surface",
    ),
    (
        "light",
        "fn light(input: LightInput, s: Surface) -> vec3<f32>",
    ),
];

/// Handle to a custom shader created with [`crate::Renderer::create_custom_shader`].
/// Generational like [`crate::MeshHandle`]: a destroyed shader's handle renders with the
/// built-in shading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CustomShaderHandle {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

/// A material's custom shader, its packed parameter values ([`CustomShaderInfo::pack`])
/// and its textures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CustomShading {
    /// The shader.
    pub shader: CustomShaderHandle,
    /// Parameter values, packed as the shader's `Params` expects them.
    pub params: [Vec4; 4],
    /// The shader's `// @texture`s in declaration order ([`CustomShaderInfo::textures`]);
    /// `None` (and a stale handle) reads [`TextureKind::fallback`]. Entries past the
    /// shader's declarations are ignored.
    pub textures: [Option<crate::frame::TextureHandle>; MAX_SHADER_TEXTURES],
}

impl CustomShading {
    /// A shader with packed parameters and no textures assigned.
    #[must_use]
    pub fn new(shader: CustomShaderHandle, params: [Vec4; 4]) -> Self {
        Self {
            shader,
            params,
            textures: [None; MAX_SHADER_TEXTURES],
        }
    }
}

impl CustomShading {
    /// The parameters as the GPU reads them: non-finite values become 0, the rest is
    /// clamped to `±PARAM_LIMIT`.
    pub(crate) fn packed_params(&self) -> [[f32; 4]; 4] {
        self.params.map(|v| {
            v.to_array().map(|x| {
                if x.is_finite() {
                    x.clamp(-PARAM_LIMIT, PARAM_LIMIT)
                } else {
                    0.0
                }
            })
        })
    }
}

/// Type of a shader parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ParamKind {
    /// `f32`.
    Float,
    /// `vec2<f32>`.
    Vec2,
    /// `vec3<f32>`.
    Vec3,
    /// `vec4<f32>`.
    Vec4,
    /// A linear RGB colour (`vec3<f32>`, edited with a colour picker).
    Color,
    /// A linear RGBA colour (`vec4<f32>`).
    Color4,
}

impl ParamKind {
    /// Every kind with its `@param` keyword.
    pub const ALL: [(Self, &'static str); 6] = [
        (Self::Float, "float"),
        (Self::Vec2, "vec2"),
        (Self::Vec3, "vec3"),
        (Self::Vec4, "vec4"),
        (Self::Color, "color"),
        (Self::Color4, "color4"),
    ];

    /// Number of floats.
    #[must_use]
    pub fn components(self) -> usize {
        match self {
            Self::Float => 1,
            Self::Vec2 => 2,
            Self::Vec3 | Self::Color => 3,
            Self::Vec4 | Self::Color4 => 4,
        }
    }

    /// The `@param` keyword.
    #[must_use]
    pub fn keyword(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(k, _)| *k == self)
            .map_or("float", |(_, w)| w)
    }

    fn wgsl(self) -> &'static str {
        match self.components() {
            1 => "f32",
            2 => "vec2<f32>",
            3 => "vec3<f32>",
            _ => "vec4<f32>",
        }
    }

    fn default_value(self) -> [f32; 4] {
        match self {
            Self::Color | Self::Color4 => [1.0; 4],
            _ => [0.0; 4],
        }
    }
}

/// One `// @param` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct ShaderParam {
    /// Field name in `Params`.
    pub name: String,
    /// Type.
    pub kind: ParamKind,
    /// Value used when a material does not set it (unused components are 0).
    pub default: [f32; 4],
    /// Slider range for editors (values are not clamped to it).
    pub range: Option<(f32, f32)>,
    /// Display name (the name when no label is given).
    pub label: String,
    /// First float of the parameter in the packed block (`row * 4 + component`).
    pub offset: usize,
}

/// How a shader texture's texels are stored, which decides how a material's image is
/// loaded and what an unassigned texture reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum TextureKind {
    /// sRGB colour (decoded to linear when sampled); unassigned: white.
    #[default]
    Color,
    /// Linear data (masks, heights, flow maps); unassigned: white.
    Linear,
    /// A tangent-space normal map (read it with `unpack_normal_map`); unassigned: flat.
    Normal,
}

impl TextureKind {
    /// Every kind, in header-keyword order.
    pub const ALL: [Self; 3] = [Self::Color, Self::Linear, Self::Normal];

    /// The `// @texture` keyword.
    #[must_use]
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Color => "color",
            Self::Linear => "linear",
            Self::Normal => "normal",
        }
    }

    /// Whether images for this kind are sRGB-encoded.
    #[must_use]
    pub fn srgb(self) -> bool {
        self == Self::Color
    }

    /// What sampling an unassigned texture of this kind returns.
    #[must_use]
    pub fn fallback(self) -> [f32; 4] {
        match self {
            Self::Color | Self::Linear => [1.0; 4],
            Self::Normal => [0.5, 0.5, 1.0, 1.0],
        }
    }
}

/// One `// @texture` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct ShaderTexture {
    /// Name; the shader reads it through the constant [`Self::constant`].
    pub name: String,
    /// How its texels are stored.
    pub kind: TextureKind,
    /// Display name (the name when no label is given).
    pub label: String,
}

impl ShaderTexture {
    /// The WGSL constant naming its slot: `TEXTURE_` and the upper-cased name.
    #[must_use]
    pub fn constant(&self) -> String {
        format!("TEXTURE_{}", self.name.to_ascii_uppercase())
    }
}

/// Which of the three functions a shader defines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShaderHooks {
    /// `fn vertex`.
    pub vertex: bool,
    /// `fn surface`.
    pub surface: bool,
    /// `fn light`.
    pub light: bool,
}

/// What a compiled shader declares about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomShaderInfo {
    /// `// @description` text (lines joined with spaces).
    pub description: String,
    /// Parameters in declaration order.
    pub params: Vec<ShaderParam>,
    /// Textures in declaration order (at most [`MAX_SHADER_TEXTURES`]).
    pub textures: Vec<ShaderTexture>,
    /// `// @bounds`: how far `vertex` may move a vertex (world units). Draws are culled
    /// with their bounds grown by this much.
    pub bounds_padding: f32,
    /// `// @alpha_clip`: the surface alpha cuts holes even into opaque materials (the
    /// runtime renders them alpha-tested).
    pub alpha_clip: bool,
    /// The functions defined.
    pub hooks: ShaderHooks,
}

impl CustomShaderInfo {
    /// The parameter called `name`.
    #[must_use]
    pub fn param(&self, name: &str) -> Option<&ShaderParam> {
        self.params.iter().find(|p| p.name == name)
    }

    /// The slot of the texture called `name` ([`CustomShading::textures`] index).
    #[must_use]
    pub fn texture(&self, name: &str) -> Option<usize> {
        self.textures.iter().position(|t| t.name == name)
    }

    /// Bit `i` set when texture slot `i` is a normal map (what the renderer binds for an
    /// unassigned slot).
    pub(crate) fn normal_slots(&self) -> u8 {
        self.textures
            .iter()
            .enumerate()
            .filter(|(_, t)| t.kind == TextureKind::Normal)
            .fold(0, |bits, (i, _)| bits | 1 << i)
    }

    /// Packs parameter values for [`CustomShading::params`]: `value` gives a parameter's
    /// value (only its first `components` are used), `None` or a value with non-finite
    /// components takes the declared default.
    #[must_use]
    pub fn pack(&self, value: impl Fn(&ShaderParam) -> Option<Vec4>) -> [Vec4; 4] {
        let mut floats = [0.0f32; MAX_PARAM_FLOATS];
        for p in &self.params {
            let v = value(p)
                .map(|v| v.to_array())
                .filter(|v| v[..p.kind.components()].iter().all(|x| x.is_finite()))
                .unwrap_or(p.default);
            for (i, x) in v.iter().take(p.kind.components()).enumerate() {
                if let Some(slot) = floats.get_mut(p.offset + i) {
                    *slot = x.clamp(-PARAM_LIMIT, PARAM_LIMIT);
                }
            }
        }
        std::array::from_fn(|row| Vec4::from_slice(&floats[row * 4..row * 4 + 4]))
    }
}

/// A position in the user's shader file and what is wrong there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderDiagnostic {
    /// 1-based line in the user's file (`None`: not tied to a line).
    pub line: Option<u32>,
    /// 1-based column.
    pub column: Option<u32>,
    /// What is wrong.
    pub message: String,
}

impl ShaderDiagnostic {
    fn at(line: Option<u32>, column: Option<u32>, message: impl Into<String>) -> Self {
        Self {
            line,
            column,
            message: message.into(),
        }
    }

    fn general(message: impl Into<String>) -> Self {
        Self::at(None, None, message)
    }
}

impl fmt::Display for ShaderDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.line, self.column) {
            (Some(l), Some(c)) => write!(f, "line {l}, column {c}: {}", self.message),
            (Some(l), None) => write!(f, "line {l}: {}", self.message),
            _ => f.write_str(&self.message),
        }
    }
}

/// Why a custom shader cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CustomShaderError {
    /// The source exceeds [`MAX_SOURCE_BYTES`].
    #[error("the shader is {bytes} bytes; at most {max} are allowed")]
    TooLarge {
        /// Size of the source.
        bytes: usize,
        /// The limit.
        max: usize,
    },
    /// A `// @` directive is malformed.
    #[error("{0}")]
    Header(ShaderDiagnostic),
    /// The WGSL does not parse.
    #[error("{0}")]
    Syntax(ShaderDiagnostic),
    /// The WGSL parses but is not valid (types, stages, uniformity).
    #[error("{0}")]
    Invalid(ShaderDiagnostic),
    /// The shader uses something custom shaders may not (loops, bindings, engine names,
    /// sizes beyond the limits, wrong function signatures).
    #[error("{0}")]
    Forbidden(ShaderDiagnostic),
    /// The GPU driver rejected the shader or one of its pipelines.
    #[error("the GPU rejected the shader: {0}")]
    Gpu(String),
    /// The compiler itself failed (no thread could be started, or naga panicked on the
    /// shader). The shader is not used.
    #[error("the shader compiler failed: {0}")]
    Internal(String),
}

impl CustomShaderError {
    /// The diagnostic with its position, for errors tied to the source.
    #[must_use]
    pub fn diagnostic(&self) -> Option<&ShaderDiagnostic> {
        match self {
            Self::Header(d) | Self::Syntax(d) | Self::Invalid(d) | Self::Forbidden(d) => Some(d),
            Self::TooLarge { .. } | Self::Gpu(_) | Self::Internal(_) => None,
        }
    }

    /// The 1-based line in the user's file the error is about, if any.
    #[must_use]
    pub fn line(&self) -> Option<u32> {
        self.diagnostic().and_then(|d| d.line)
    }
}

/// A shader that passed every CPU check, ready for
/// [`crate::Renderer::create_custom_shader`].
#[derive(Clone, Debug)]
pub struct CompiledShader {
    info: CustomShaderInfo,
    /// The complete mesh module (engine code with the user's functions).
    pub(crate) source: String,
    /// `source` parsed and validated: what the GPU module is created from.
    pub(crate) module: Arc<naga::Module>,
    /// Line of the composed source where the user's file starts (1-based).
    pub(crate) user_line: u32,
    /// Number of lines of the user's file.
    pub(crate) user_lines: u32,
    /// For a shader with `// @texture`s: the module whose texture reads return the
    /// fallbacks, and its user line (for devices below [`SHADER_TEXTURE_LIMIT`]).
    pub(crate) unbound: Option<(Arc<naga::Module>, u32)>,
}

/// Equal when made from the same source (the module is derived from it).
impl PartialEq for CompiledShader {
    fn eq(&self, other: &Self) -> bool {
        self.info == other.info
            && self.source == other.source
            && self.user_line == other.user_line
            && self.user_lines == other.user_lines
    }
}

impl CompiledShader {
    /// What the shader declares.
    #[must_use]
    pub fn info(&self) -> &CustomShaderInfo {
        &self.info
    }
}

/// Maps a line of a composed module whose user code starts at `user_line` and spans
/// `user_lines` lines to the user's file.
pub(crate) fn user_line_of(user_line: u32, user_lines: u32, composed: u32) -> Option<u32> {
    let line = composed.checked_sub(user_line)? + 1;
    (line <= user_lines).then_some(line)
}

// ---------------------------------------------------------------------------------------
// Header (`// @` directives).

/// WGSL keywords and reserved words a parameter must not be named after (the common
/// ones; anything else the generated code rejects is reported on the parameter's line too).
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

fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.starts_with("__")
        && s != "_"
}

/// Parses a run of numbers separated by commas/whitespace from the start of `s`; returns
/// them and the rest.
fn parse_numbers(mut s: &str) -> Result<(Vec<f32>, &str), String> {
    let mut out = Vec::new();
    loop {
        let t = s.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        let len = t
            .find(|c: char| !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')))
            .unwrap_or(t.len());
        if len == 0 || !t.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '.'))
        {
            return Ok((out, s));
        }
        let token = &t[..len];
        let v: f32 = token
            .parse()
            .map_err(|_| format!("`{token}` is not a number"))?;
        if !v.is_finite() {
            return Err(format!("`{token}` is not a finite number"));
        }
        out.push(v);
        s = &t[len..];
        if out.len() > 4 {
            return Err("too many values (at most 4)".into());
        }
    }
}

fn parse_param(rest: &str) -> Result<ShaderParam, String> {
    let (name, rest) = rest
        .split_once(':')
        .ok_or("expected `@param name: type`, e.g. `@param amount: float = 0.5 [0, 1]`")?;
    let name = name.trim();
    if !is_identifier(name) || name.len() > MAX_PARAM_NAME {
        return Err(format!(
            "`{name}` is not a valid parameter name (letters, digits and _, at most {MAX_PARAM_NAME} characters)"
        ));
    }
    if RESERVED.contains(&name) {
        return Err(format!("`{name}` is a reserved word; choose another name"));
    }
    let rest = rest.trim_start();
    let word_len = rest
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(rest.len());
    let (word, mut rest) = rest.split_at(word_len);
    let kind = ParamKind::ALL
        .iter()
        .find(|(_, w)| *w == word)
        .map(|(k, _)| *k)
        .ok_or_else(|| {
            format!(
                "unknown parameter type `{word}` (use float, vec2, vec3, vec4, color or color4)"
            )
        })?;
    let mut default = kind.default_value();
    rest = rest.trim_start();
    if let Some(r) = rest.strip_prefix('=') {
        let (values, r) = parse_numbers(r)?;
        if values.len() != kind.components() {
            return Err(format!(
                "a {} needs {} value(s) after `=`, found {}",
                kind.keyword(),
                kind.components(),
                values.len()
            ));
        }
        default = kind.default_value();
        default[..values.len()].copy_from_slice(&values);
        rest = r.trim_start();
    }
    let mut range = None;
    if let Some(r) = rest.strip_prefix('[') {
        let (inside, r) = r
            .split_once(']')
            .ok_or("expected `]` closing the range `[min, max]`")?;
        let (values, tail) = parse_numbers(inside)?;
        if values.len() != 2 || !tail.trim().is_empty() {
            return Err("a range is `[min, max]` with two numbers".into());
        }
        if values[0] >= values[1] {
            return Err("the range minimum must be below its maximum".into());
        }
        range = Some((values[0], values[1]));
        rest = r.trim_start();
    }
    let label = rest.trim().trim_matches('"').trim();
    Ok(ShaderParam {
        name: name.to_string(),
        kind,
        default,
        range,
        label: if label.is_empty() {
            name.to_string()
        } else {
            label.chars().take(64).collect()
        },
        offset: 0,
    })
}

fn parse_texture(rest: &str) -> Result<ShaderTexture, String> {
    let (name, rest) = rest
        .split_once(':')
        .ok_or("expected `@texture name: kind`, e.g. `@texture detail: color Detail map`")?;
    let name = name.trim();
    if !is_identifier(name) || name.len() > MAX_PARAM_NAME {
        return Err(format!(
            "`{name}` is not a valid texture name (letters, digits and _, at most {MAX_PARAM_NAME} characters)"
        ));
    }
    let rest = rest.trim_start();
    let word_len = rest
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(rest.len());
    let (word, rest) = rest.split_at(word_len);
    let kind = TextureKind::ALL
        .into_iter()
        .find(|k| k.keyword() == word)
        .ok_or_else(|| format!("unknown texture kind `{word}` (use color, linear or normal)"))?;
    let label = rest.trim().trim_matches('"').trim();
    Ok(ShaderTexture {
        name: name.to_string(),
        kind,
        label: if label.is_empty() {
            name.to_string()
        } else {
            label.chars().take(64).collect()
        },
    })
}

/// Finds a place for `n` floats that does not cross a `vec4` row.
fn allocate(used: &mut [bool; MAX_PARAM_FLOATS], n: usize) -> Option<usize> {
    (0..MAX_PARAM_FLOATS).find(|&start| {
        let fits = start % 4 + n <= 4 && (start..start + n).all(|i| !used[i]);
        if fits {
            used[start..start + n].fill(true);
        }
        fits
    })
}

/// Reads the `// @` directives of `source` (any line whose comment starts with `@`).
fn parse_header(source: &str) -> Result<CustomShaderInfo, CustomShaderError> {
    let mut info = CustomShaderInfo::default();
    let mut used = [false; MAX_PARAM_FLOATS];
    let mut seen = BTreeSet::new();
    for (i, line) in source.lines().enumerate() {
        let line_no = Some(u32::try_from(i + 1).unwrap_or(u32::MAX));
        let err = |m: String| CustomShaderError::Header(ShaderDiagnostic::at(line_no, None, m));
        let Some(comment) = line.trim_start().strip_prefix("//") else {
            check_directive_free(line).map_err(err)?;
            continue;
        };
        let Some(directive) = comment.trim_start().strip_prefix('@') else {
            continue;
        };
        let (word, rest) = directive
            .split_once(char::is_whitespace)
            .unwrap_or((directive, ""));
        match word {
            "param" => {
                let mut p = parse_param(rest).map_err(err)?;
                if !seen.insert(p.name.clone()) {
                    return Err(err(format!("parameter `{}` is declared twice", p.name)));
                }
                p.offset = allocate(&mut used, p.kind.components()).ok_or_else(|| {
                    err(format!(
                        "the parameters need more than {MAX_PARAM_FLOATS} numbers; `{}` does not fit",
                        p.name
                    ))
                })?;
                info.params.push(p);
            }
            "texture" => {
                let t = parse_texture(rest).map_err(err)?;
                let constant = t.constant();
                if info.textures.iter().any(|o| o.constant() == constant) {
                    return Err(err(format!(
                        "texture `{}` is declared twice (names differing only in case clash)",
                        t.name
                    )));
                }
                if info.textures.len() == MAX_SHADER_TEXTURES {
                    return Err(err(format!(
                        "a shader declares at most {MAX_SHADER_TEXTURES} textures"
                    )));
                }
                info.textures.push(t);
            }
            "bounds" => {
                let (values, tail) = parse_numbers(rest).map_err(err)?;
                match values.as_slice() {
                    [v] if tail.trim().is_empty() && (0.0..=MAX_BOUNDS_PADDING).contains(v) => {
                        info.bounds_padding = *v;
                    }
                    _ => {
                        return Err(err(format!(
                            "`@bounds` takes one distance between 0 and {MAX_BOUNDS_PADDING}"
                        )));
                    }
                }
            }
            "alpha_clip" => {
                if !rest.trim().is_empty() {
                    return Err(err("`@alpha_clip` takes no value".into()));
                }
                info.alpha_clip = true;
            }
            "description" => {
                if !info.description.is_empty() {
                    info.description.push(' ');
                }
                info.description.push_str(rest.trim());
                if info.description.len() > 1024 {
                    return Err(err("the description is longer than 1024 characters".into()));
                }
            }
            other => {
                return Err(err(format!(
                    "unknown directive `@{other}` (known: @param, @texture, @bounds, @alpha_clip, @description)"
                )));
            }
        }
    }
    Ok(info)
}

/// Rejects WGSL global directives (`enable`, `requires`, `diagnostic`): a shader cannot
/// switch on language extensions of its own.
fn check_directive_free(line: &str) -> Result<(), String> {
    let t = line.trim_start();
    for d in ["enable", "requires", "diagnostic"] {
        if t.strip_prefix(d)
            .is_some_and(|r| r.starts_with(|c: char| c.is_whitespace() || c == '('))
        {
            return Err(format!(
                "`{d}` directives are not allowed in custom shaders"
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Composition.

fn params_struct(info: &CustomShaderInfo) -> String {
    let mut s = String::from("struct Params {\n");
    if info.params.is_empty() {
        s.push_str("    unused: f32,\n");
    }
    for p in &info.params {
        s.push_str(&format!("    {}: {},\n", p.name, p.kind.wgsl()));
    }
    s.push_str("};\n");
    s
}

fn component(i: usize) -> String {
    format!("c[{}].{}", i / 4, ["x", "y", "z", "w"][i % 4])
}

fn vec4_literal(v: [f32; 4]) -> String {
    format!("vec4<f32>({:?}, {:?}, {:?}, {:?})", v[0], v[1], v[2], v[3])
}

/// The slot constants and `sample_texture*` functions of a shader's `// @texture`s (empty
/// without any). `bound`: they sample the material group's shader textures; otherwise
/// (the isolated module and devices without the slots) they return each kind's fallback,
/// keeping the derivatives of `sample_texture` so uniformity rules are the same.
fn texture_functions(info: &CustomShaderInfo, bound: bool) -> String {
    if info.textures.is_empty() {
        return String::new();
    }
    let mut s = String::new();
    for (i, t) in info.textures.iter().enumerate() {
        s.push_str(&format!("const {}: u32 = {i}u;\n", t.constant()));
    }
    if bound {
        s.push_str(&format!(
            "@group(1) @binding({SHADER_TEXTURE_BINDING}) var s_shader_texture: sampler;\n"
        ));
        for i in 0..info.textures.len() {
            s.push_str(&format!(
                "@group(1) @binding({}) var t_shader_{i}: texture_2d<f32>;\n",
                SHADER_TEXTURE_BINDING + 1 + i as u32
            ));
        }
    }
    let switch = |sample: &dyn Fn(usize) -> String| {
        let mut body = String::from("    switch slot {\n");
        for i in 0..info.textures.len() {
            body.push_str(&format!(
                "        case {i}u: {{\n            return {};\n        }}\n",
                sample(i)
            ));
        }
        body.push_str("        default: {\n            return vec4<f32>(0.0);\n        }\n    }\n");
        body
    };
    let fallback = |i: usize| vec4_literal(info.textures[i].kind.fallback());
    s.push_str(
        "fn sample_texture(slot: u32, uv: vec2<f32>) -> vec4<f32> {\n    let dx = dpdx(uv);\n    let dy = dpdy(uv);\n    return sample_texture_grad(slot, uv, dx, dy);\n}\n",
    );
    s.push_str("fn sample_texture_grad(slot: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {\n");
    if bound {
        s.push_str(&switch(&|i| {
            format!("textureSampleGrad(t_shader_{i}, s_shader_texture, uv, dx, dy)")
        }));
    } else {
        s.push_str("    _ = uv + dx + dy;\n");
        s.push_str(&switch(&fallback));
    }
    s.push_str("}\n");
    s.push_str("fn sample_texture_level(slot: u32, uv: vec2<f32>, level: f32) -> vec4<f32> {\n");
    if bound {
        s.push_str("    let lod = clamp(level, 0.0, 16.0);\n");
        s.push_str(&switch(&|i| {
            format!("textureSampleLevel(t_shader_{i}, s_shader_texture, uv, lod)")
        }));
    } else {
        s.push_str("    _ = uv * level;\n");
        s.push_str(&switch(&fallback));
    }
    s.push_str("}\n");
    s
}

/// Engine-side generated code: the parameter loader, the texture functions, the hook
/// wrappers and their flags.
fn generated_engine(info: &CustomShaderInfo, bound: bool) -> String {
    let mut s = params_struct(info);
    s.push_str(&texture_functions(info, bound));
    s.push_str("fn material_params(draw: u32) -> Params {\n    let c = draws[draw].custom;\n");
    if info.params.is_empty() {
        s.push_str("    return Params(c[0].x);\n}\n");
    } else {
        let fields: Vec<String> = info
            .params
            .iter()
            .map(|p| {
                let parts: Vec<String> = (0..p.kind.components())
                    .map(|i| component(p.offset + i))
                    .collect();
                if parts.len() == 1 {
                    parts[0].clone()
                } else {
                    format!("{}({})", p.kind.wgsl(), parts.join(", "))
                }
            })
            .collect();
        s.push_str(&format!("    return Params({});\n}}\n", fields.join(", ")));
    }
    let h = info.hooks;
    s.push_str(&format!(
        "const CUSTOM_VERTEX: bool = {};\nconst CUSTOM_SURFACE: bool = {};\nconst CUSTOM_LIGHT: bool = {};\n",
        h.vertex, h.surface, h.light
    ));
    s.push_str(if h.vertex {
        "fn custom_vertex(input: VertexInput) -> vec3<f32> {\n    return vertex(input);\n}\n"
    } else {
        "fn custom_vertex(input: VertexInput) -> vec3<f32> {\n    return input.position;\n}\n"
    });
    s.push_str(if h.surface {
        "fn custom_surface(input: SurfaceInput, s: Surface) -> Surface {\n    return surface(input, s);\n}\n"
    } else {
        "fn custom_surface(input: SurfaceInput, s: Surface) -> Surface {\n    return s;\n}\n"
    });
    s.push_str(if h.light {
        "fn custom_light(input: LightInput, s: Surface) -> vec3<f32> {\n    return light(input, s);\n}\n"
    } else {
        "fn custom_light(input: LightInput, s: Surface) -> vec3<f32> {\n    return vec3<f32>(0.0);\n}\n"
    });
    s
}

/// Joins parts with newlines and returns the 1-based line where the last part starts.
fn join_with_last_line(parts: &[&str]) -> (String, u32) {
    let mut s = String::new();
    for p in &parts[..parts.len() - 1] {
        s.push_str(p);
        if !p.ends_with('\n') {
            s.push('\n');
        }
    }
    let line = u32::try_from(s.matches('\n').count() + 1).unwrap_or(u32::MAX);
    s.push_str(parts[parts.len() - 1]);
    s.push('\n');
    (s, line)
}

/// The engine's mesh module with `user` (and its generated glue) spliced in; returns the
/// source and the line where `user` starts. `bound`: see [`texture_functions`].
fn compose_engine(info: &CustomShaderInfo, user: &str, bound: bool) -> (String, u32) {
    let generated = generated_engine(info, bound);
    let mut parts = src::LIT_PRELUDE.to_vec();
    parts.extend([src::CUSTOM_TYPES, src::CUSTOM_BIND, &generated, user]);
    let (mut s, line) = join_with_last_line(&parts);
    s.push_str(src::DECAL_APPLY);
    s.push('\n');
    s.push_str(src::NORMAL_PACK);
    s.push('\n');
    s.push_str(src::MESH);
    (s, line)
}

/// The built-in mesh module (no custom functions).
pub(crate) fn builtin_mesh_source() -> String {
    compose_engine(&CustomShaderInfo::default(), "", true).0
}

/// The isolated module a user shader is validated in, and the line where `user` starts.
fn compose_sandbox(info: &CustomShaderInfo, user: &str) -> (String, u32) {
    let mut generated = params_struct(info);
    generated.push_str(&texture_functions(info, false));
    join_with_last_line(&[src::CUSTOM_TYPES, src::CUSTOM_BIND_STUB, &generated, user])
}

// ---------------------------------------------------------------------------------------
// Validation.

/// Capabilities the engine's own mesh module needs (cube-map arrays for the reflection
/// probe atlas). User code gets nothing beyond them.
fn capabilities() -> naga::valid::Capabilities {
    naga::valid::Capabilities::CUBE_ARRAY_TEXTURES
}

fn validator() -> naga::valid::Validator {
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities())
}

/// Maps a byte span of a composed source to a user position.
struct Mapper<'a> {
    source: &'a str,
    user_line: u32,
    user_lines: u32,
}

impl Mapper<'_> {
    fn position(&self, span: naga::Span) -> (Option<u32>, Option<u32>) {
        if !span.is_defined() {
            return (None, None);
        }
        let loc = span.location(self.source);
        match loc.line_number.checked_sub(self.user_line) {
            Some(l) if l < self.user_lines => (Some(l + 1), Some(loc.line_position)),
            _ => (None, None),
        }
    }

    fn in_user(&self, span: naga::Span) -> bool {
        self.position(span).0.is_some()
    }

    fn diagnostic(&self, span: naga::Span, message: impl Into<String>) -> ShaderDiagnostic {
        let (line, column) = self.position(span);
        ShaderDiagnostic::at(line, column, message)
    }
}

/// An error's message with its causes ("function `surface` is invalid: ...").
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !s.contains(&text) {
            s.push_str(": ");
            s.push_str(&text);
        }
        source = cause.source();
    }
    s
}

fn parse(source: &str, map: &Mapper<'_>) -> Result<naga::Module, CustomShaderError> {
    naga::front::wgsl::parse_str(source).map_err(|e| {
        // The first label in the user's code (some labels have no span, e.g. "a value of
        // type Surface is required here"), else the first one.
        let span = e
            .labels()
            .map(|(span, _)| span)
            .find(|span| map.in_user(*span))
            .or_else(|| e.labels().next().map(|(span, _)| span))
            .unwrap_or(naga::Span::UNDEFINED);
        let mut message = e.message().to_string();
        for (_, label) in e.labels() {
            if !label.is_empty() && !message.contains(label) {
                message.push_str(&format!(" ({label})"));
            }
        }
        let d = map.diagnostic(span, message);
        if d.line.is_none() {
            // Outside the user's lines: the generated parameter block or a name clash
            // with the engine's code.
            CustomShaderError::Syntax(ShaderDiagnostic::general(format!(
                "{} (in code generated from the @param lines or the engine's shader; check parameter names and that no function, struct or constant reuses an engine name)",
                d.message
            )))
        } else {
            CustomShaderError::Syntax(d)
        }
    })
}

fn validate(module: &naga::Module, map: &Mapper<'_>) -> Result<(), CustomShaderError> {
    validator().validate(module).map(drop).map_err(|e| {
        // The innermost span in the user's code (spans go from the function down to the
        // offending expression).
        let span = e
            .spans()
            .map(|(span, _)| *span)
            .filter(|s| map.in_user(*s))
            .last()
            .or_else(|| e.spans().next().map(|(span, _)| *span))
            .unwrap_or(naga::Span::UNDEFINED);
        CustomShaderError::Invalid(map.diagnostic(span, error_chain(e.as_inner())))
    })
}

/// Names declared at module scope (functions, named types, constants, globals, overrides).
fn declared_names(module: &naga::Module) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    names.extend(module.functions.iter().filter_map(|(_, f)| f.name.clone()));
    names.extend(module.types.iter().filter_map(|(_, t)| t.name.clone()));
    names.extend(module.constants.iter().filter_map(|(_, c)| c.name.clone()));
    names.extend(
        module
            .global_variables
            .iter()
            .filter_map(|(_, g)| g.name.clone()),
    );
    names.extend(module.overrides.iter().filter_map(|(_, o)| o.name.clone()));
    names
}

/// Names of the engine's mesh module that user declarations must not reuse.
fn engine_names() -> &'static BTreeSet<String> {
    static NAMES: OnceLock<BTreeSet<String>> = OnceLock::new();
    NAMES.get_or_init(
        || match naga::front::wgsl::parse_str(&builtin_mesh_source()) {
            Ok(m) => declared_names(&m),
            Err(e) => {
                // The engine's own shader is tested to parse; keep custom shaders usable anyway.
                log::error!("the built-in mesh shader does not parse: {}", e.message());
                BTreeSet::new()
            }
        },
    )
}

/// Statements custom shaders may use (no barriers, atomics, stores to images...; loops are
/// bounded by the counter `scan::guard_loops` inserts).
fn check_block(block: &naga::Block, map: &Mapper<'_>) -> Result<(), CustomShaderError> {
    use naga::Statement as S;
    for (statement, span) in block.span_iter() {
        let forbid = |what: &str| {
            Err(CustomShaderError::Forbidden(map.diagnostic(
                *span,
                format!("{what} are not allowed in custom shaders"),
            )))
        };
        match statement {
            S::Emit(_) | S::Break | S::Continue | S::Return { .. } | S::Kill | S::Store { .. } => {}
            S::Call { .. } => {}
            S::Block(b) => check_block(b, map)?,
            S::If { accept, reject, .. } => {
                check_block(accept, map)?;
                check_block(reject, map)?;
            }
            S::Switch { cases, .. } => {
                for case in cases {
                    check_block(&case.body, map)?;
                }
            }
            S::Loop {
                body, continuing, ..
            } => {
                check_block(body, map)?;
                check_block(continuing, map)?;
            }
            S::ControlBarrier(_) | S::MemoryBarrier(_) | S::WorkGroupUniformLoad { .. } => {
                return forbid("barriers");
            }
            S::Atomic { .. } | S::ImageAtomic { .. } => return forbid("atomics"),
            S::ImageStore { .. } => return forbid("texture stores"),
            _ => return forbid("this kind of statement"),
        }
    }
    Ok(())
}

fn check_sandbox(
    module: &naga::Module,
    map: &Mapper<'_>,
) -> Result<ShaderHooks, CustomShaderError> {
    let forbidden =
        |span: naga::Span, m: String| CustomShaderError::Forbidden(map.diagnostic(span, m));
    if let Some((h, _)) = module.global_variables.iter().next() {
        return Err(forbidden(
            module.global_variables.get_span(h),
            "module-scope variables and bindings are not allowed; use `let`/`var` inside functions and `// @param` for inputs".into(),
        ));
    }
    if let Some((h, _)) = module.overrides.iter().next() {
        return Err(forbidden(
            module.overrides.get_span(h),
            "`override` declarations are not allowed".into(),
        ));
    }
    if let Some(ep) = module.entry_points.first() {
        return Err(CustomShaderError::Forbidden(ShaderDiagnostic::general(
            format!(
                "entry points (`@vertex`, `@fragment`, `@compute` fn {}) are not allowed; define fn vertex, fn surface or fn light",
                ep.name
            ),
        )));
    }
    let engine = engine_names();
    let clash = |name: &Option<String>, span: naga::Span| match name {
        Some(n) if engine.contains(n) => Err(forbidden(
            span,
            format!("`{n}` is a name the engine's shader uses; rename it"),
        )),
        _ => Ok(()),
    };
    for (h, c) in module.constants.iter() {
        let span = module.constants.get_span(h);
        if map.in_user(span) {
            clash(&c.name, span)?;
        }
    }
    let mut layouter = naga::proc::Layouter::default();
    layouter
        .update(module.to_ctx())
        .map_err(|e| CustomShaderError::Invalid(ShaderDiagnostic::general(error_chain(&e))))?;
    for (h, t) in module.types.iter() {
        let span = module.types.get_span(h);
        if map.in_user(span) {
            clash(&t.name, span)?;
        }
        if let naga::TypeInner::Array {
            size: naga::ArraySize::Dynamic,
            ..
        } = t.inner
        {
            return Err(forbidden(
                span,
                "runtime-sized arrays are not allowed".into(),
            ));
        }
        let size = layouter[h].size;
        if size > MAX_TYPE_BYTES {
            return Err(forbidden(
                span,
                format!("a type of {size} bytes is too large (at most {MAX_TYPE_BYTES})"),
            ));
        }
    }
    let mut hooks = ShaderHooks::default();
    let mut functions = 0;
    let mut expressions = 0;
    for (h, f) in module.functions.iter() {
        let span = module.functions.get_span(h);
        if !map.in_user(span) {
            continue;
        }
        functions += 1;
        if functions > MAX_USER_FUNCTIONS {
            return Err(forbidden(
                span,
                format!("more than {MAX_USER_FUNCTIONS} functions"),
            ));
        }
        clash(&f.name, span)?;
        expressions += f.expressions.len();
        if expressions > MAX_USER_EXPRESSIONS {
            return Err(forbidden(
                span,
                format!("the shader is too complex (more than {MAX_USER_EXPRESSIONS} expressions)"),
            ));
        }
        check_block(&f.body, map)?;
        let name = f.name.as_deref().unwrap_or_default();
        if let Some((_, signature)) = HOOK_SIGNATURES.iter().find(|(n, _)| *n == name) {
            if !hook_signature_matches(module, f, name) {
                return Err(forbidden(
                    span,
                    format!("`{name}` must be declared as `{signature}`"),
                ));
            }
            match name {
                "vertex" => hooks.vertex = true,
                "surface" => hooks.surface = true,
                _ => hooks.light = true,
            }
        }
    }
    check_inlined_size(module, map)?;
    check_loop_calls(module, map)?;
    if !(hooks.vertex || hooks.surface || hooks.light) {
        return Err(CustomShaderError::Forbidden(ShaderDiagnostic::general(
            "define at least one of `fn vertex`, `fn surface` or `fn light` (see the presets)",
        )));
    }
    Ok(hooks)
}

/// Functions called by the statements of `block` (once per call site).
fn calls(block: &naga::Block, out: &mut Vec<naga::Handle<naga::Function>>) {
    use naga::Statement as S;
    for statement in block.iter() {
        match statement {
            S::Call { function, .. } => out.push(*function),
            S::Block(b) => calls(b, out),
            S::If { accept, reject, .. } => {
                calls(accept, out);
                calls(reject, out);
            }
            S::Switch { cases, .. } => {
                for case in cases {
                    calls(&case.body, out);
                }
            }
            S::Loop {
                body, continuing, ..
            } => {
                calls(body, out);
                calls(continuing, out);
            }
            _ => {}
        }
    }
}

/// Whether `block` contains a loop.
fn has_loop(block: &naga::Block) -> bool {
    use naga::Statement as S;
    block.iter().any(|statement| match statement {
        S::Loop { .. } => true,
        S::Block(b) => has_loop(b),
        S::If { accept, reject, .. } => has_loop(accept) || has_loop(reject),
        S::Switch { cases, .. } => cases.iter().any(|c| has_loop(&c.body)),
        _ => false,
    })
}

/// Functions called inside the loops of `block` (the loop bodies and continuing blocks,
/// nested statements included).
fn calls_in_loops(block: &naga::Block, out: &mut Vec<naga::Handle<naga::Function>>) {
    use naga::Statement as S;
    for statement in block.iter() {
        match statement {
            S::Loop {
                body, continuing, ..
            } => {
                calls(body, out);
                calls(continuing, out);
            }
            S::Block(b) => calls_in_loops(b, out),
            S::If { accept, reject, .. } => {
                calls_in_loops(accept, out);
                calls_in_loops(reject, out);
            }
            S::Switch { cases, .. } => {
                for case in cases {
                    calls_in_loops(&case.body, out);
                }
            }
            _ => {}
        }
    }
}

/// Refuses calling a function that loops (itself or through its callees) inside a loop:
/// each call is bounded by [`MAX_LOOP_ITERATIONS`], so such a call would multiply the
/// bounds (1024 × 1024 iterations per pixel is a hang in all but name).
fn check_loop_calls(module: &naga::Module, map: &Mapper<'_>) -> Result<(), CustomShaderError> {
    // naga orders functions so callees come first.
    let mut loops = vec![false; module.functions.len()];
    let mut callees = Vec::new();
    for (h, f) in module.functions.iter() {
        callees.clear();
        calls(&f.body, &mut callees);
        let looping = has_loop(&f.body)
            || callees
                .iter()
                .any(|c| loops.get(c.index()).copied().unwrap_or(true));
        if let Some(slot) = loops.get_mut(h.index()) {
            *slot = looping;
        }
        callees.clear();
        calls_in_loops(&f.body, &mut callees);
        let span = module.functions.get_span(h);
        if let Some(callee) = callees
            .iter()
            .find(|c| loops.get(c.index()).copied().unwrap_or(true))
            && map.in_user(span)
        {
            let name = f.name.as_deref().unwrap_or("?");
            let callee = module.functions[*callee].name.as_deref().unwrap_or("?");
            return Err(CustomShaderError::Forbidden(map.diagnostic(
                span,
                format!(
                    "`{name}` calls `{callee}`, which loops, inside a loop; loops may not nest through calls (each call runs at most {MAX_LOOP_ITERATIONS} iterations) — inline the inner loop"
                ),
            )));
        }
    }
    Ok(())
}

/// Refuses a function whose expressions, with every call inlined, exceed
/// [`MAX_INLINED_EXPRESSIONS`]. Backends and drivers inline calls, so a tree of 64
/// functions that each call the previous one twice is 2^64 expressions to them, although
/// naga's arena holds only a few hundred.
fn check_inlined_size(module: &naga::Module, map: &Mapper<'_>) -> Result<(), CustomShaderError> {
    let mut size: Vec<Option<u64>> = vec![None; module.functions.len()];
    // WGSL forbids recursion and naga orders functions so callees come first; a callee
    // that is somehow not sized yet counts as over the budget.
    let mut callees = Vec::new();
    for (h, f) in module.functions.iter() {
        callees.clear();
        calls(&f.body, &mut callees);
        let mut total = u64::try_from(f.expressions.len()).unwrap_or(u64::MAX);
        for callee in &callees {
            let callee_size = size
                .get(callee.index())
                .copied()
                .flatten()
                .unwrap_or(u64::MAX);
            total = total.saturating_add(callee_size);
        }
        if let Some(slot) = size.get_mut(h.index()) {
            *slot = Some(total);
        }
        let span = module.functions.get_span(h);
        if total > MAX_INLINED_EXPRESSIONS && map.in_user(span) {
            let name = f.name.as_deref().unwrap_or("?");
            let amount = if total == u64::MAX {
                "too many".to_string()
            } else {
                format!("{total}")
            };
            return Err(CustomShaderError::Forbidden(map.diagnostic(
                span,
                format!(
                    "`{name}` is too large once the functions it calls are inlined ({amount} expressions, at most {MAX_INLINED_EXPRESSIONS}); call fewer functions or call them fewer times"
                ),
            )));
        }
    }
    Ok(())
}

fn named_type(module: &naga::Module, name: &str) -> Option<naga::Handle<naga::Type>> {
    module
        .types
        .iter()
        .find(|(_, t)| t.name.as_deref() == Some(name))
        .map(|(h, _)| h)
}

fn is_vec3_f32(module: &naga::Module, ty: naga::Handle<naga::Type>) -> bool {
    matches!(
        module.types[ty].inner,
        naga::TypeInner::Vector {
            size: naga::VectorSize::Tri,
            scalar: naga::Scalar::F32,
        }
    )
}

fn hook_signature_matches(module: &naga::Module, f: &naga::Function, name: &str) -> bool {
    let ty = |n: &str| named_type(module, n);
    let args: Vec<naga::Handle<naga::Type>> = f.arguments.iter().map(|a| a.ty).collect();
    let result = f.result.as_ref().map(|r| r.ty);
    match name {
        "vertex" => {
            args.len() == 1
                && Some(args[0]) == ty("VertexInput")
                && result.is_some_and(|r| is_vec3_f32(module, r))
        }
        "surface" => {
            args.len() == 2
                && Some(args[0]) == ty("SurfaceInput")
                && Some(args[1]) == ty("Surface")
                && result.is_some()
                && result == ty("Surface")
        }
        "light" => {
            args.len() == 2
                && Some(args[0]) == ty("LightInput")
                && Some(args[1]) == ty("Surface")
                && result.is_some_and(|r| is_vec3_f32(module, r))
        }
        _ => true,
    }
}

/// Validates a user shader and composes it into the engine's mesh module (CPU only; see
/// the module docs for every check). The result goes to
/// [`crate::Renderer::create_custom_shader`].
///
/// The work runs on a new thread with a [`COMPILE_STACK_BYTES`] stack, which this call
/// waits for (a few milliseconds): naga recurses over expression trees, and the caller's
/// stack (the editor's or the game's main thread) must never be what bounds that.
///
/// # Errors
/// [`CustomShaderError`] with the user's line and column where the problem is tied to one;
/// [`CustomShaderError::Internal`] when no thread could be started or naga panicked.
pub fn compile(source: &str) -> Result<CompiledShader, CustomShaderError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(CustomShaderError::TooLarge {
            bytes: source.len(),
            max: MAX_SOURCE_BYTES,
        });
    }
    let owned = source.to_owned();
    let worker = std::thread::Builder::new()
        .name("ember-shader-compiler".into())
        .stack_size(COMPILE_STACK_BYTES)
        .spawn(move || compile_here(&owned))
        .map_err(|e| CustomShaderError::Internal(format!("could not start a thread: {e}")))?;
    worker.join().unwrap_or_else(|_| {
        Err(CustomShaderError::Internal(
            "naga panicked on this shader".into(),
        ))
    })
}

/// [`compile`] on the current thread (which must have a large stack).
fn compile_here(source: &str) -> Result<CompiledShader, CustomShaderError> {
    let mut info = parse_header(source)?;
    scan::prescan(source)?;
    let user_lines = u32::try_from(source.lines().count().max(1)).unwrap_or(u32::MAX);
    // Loop bounds go in on the lines they belong to (the line count stays).
    let guarded = scan::guard_loops(source);
    let source = guarded.as_str();

    // 1. In isolation: only the API is visible.
    let (sandbox, sandbox_line) = compose_sandbox(&info, source);
    let map = Mapper {
        source: &sandbox,
        user_line: sandbox_line,
        user_lines,
    };
    let module = parse(&sandbox, &map)?;
    validate(&module, &map)?;
    info.hooks = check_sandbox(&module, &map)?;

    // 2. Composed into the real mesh module: stage rules, uniformity, name clashes.
    let engine = |bound: bool| {
        let (composed, user_line) = compose_engine(&info, source, bound);
        let map = Mapper {
            source: &composed,
            user_line,
            user_lines,
        };
        let module = parse(&composed, &map)?;
        validate(&module, &map)?;
        Ok::<_, CustomShaderError>((composed, module, user_line))
    };
    let (composed, module, user_line) = engine(true)?;
    // Devices without the sampled-texture slots run the shader without its textures.
    let unbound = if info.textures.is_empty() {
        None
    } else {
        let (_, module, line) = engine(false)?;
        Some((Arc::new(module), line))
    };
    Ok(CompiledShader {
        info,
        source: composed,
        module: Arc::new(module),
        user_line,
        user_lines,
        unbound,
    })
}

/// Reads only the `// @` directives of a shader (what an editor shows for parameters
/// without compiling).
///
/// # Errors
/// [`CustomShaderError::Header`] for a malformed directive.
pub fn parse_info(source: &str) -> Result<CustomShaderInfo, CustomShaderError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(CustomShaderError::TooLarge {
            bytes: source.len(),
            max: MAX_SOURCE_BYTES,
        });
    }
    parse_header(source)
}

/// A shader shipped with the engine (the starting points for the common stylised looks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaderPreset {
    /// Stable id (materials refer to `builtin:<id>`).
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// The WGSL source (with its `// @` directives).
    pub source: &'static str,
}

/// The built-in shaders: ramp (toon) lighting, triplanar mapping, vertex-colour blending,
/// wind, dissolve and the blockout grid.
pub const PRESETS: [ShaderPreset; 6] = [
    ShaderPreset {
        id: "ramp",
        name: "Toon ramp",
        source: include_str!("shaders/presets/ramp.wgsl"),
    },
    ShaderPreset {
        id: "triplanar",
        name: "Triplanar mapping",
        source: include_str!("shaders/presets/triplanar.wgsl"),
    },
    ShaderPreset {
        id: "vertex_blend",
        name: "Vertex colour blend",
        source: include_str!("shaders/presets/vertex_blend.wgsl"),
    },
    ShaderPreset {
        id: "wind",
        name: "Wind sway",
        source: include_str!("shaders/presets/wind.wgsl"),
    },
    ShaderPreset {
        id: "dissolve",
        name: "Dissolve",
        source: include_str!("shaders/presets/dissolve.wgsl"),
    },
    ShaderPreset {
        id: "grid",
        name: "Blockout grid",
        source: include_str!("shaders/presets/grid.wgsl"),
    },
];

/// The built-in shader with `id`.
#[must_use]
pub fn preset(id: &str) -> Option<&'static ShaderPreset> {
    PRESETS.iter().find(|p| p.id == id)
}

#[cfg(test)]
#[path = "custom_shader_tests.rs"]
mod tests;

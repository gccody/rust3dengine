//! Token pre-scan of custom shader sources, run before naga sees them.
//!
//! naga parses an operator chain such as `a + a + a + ...` in a loop, but lowers and
//! validates the resulting left-nested expression tree recursively, one stack frame per
//! operator. A 60 KB chain therefore overflows any thread's stack, and a stack overflow
//! aborts the process instead of returning an error. Postfix chains (`v.xyz.xyz...`),
//! unary chains (`------x`) and deep bracket nesting have the same shape. This scan walks
//! the user's tokens and refuses any statement with more than
//! [`MAX_OPERATORS_PER_STATEMENT`] operators, brackets nested deeper than [`MAX_NESTING`]
//! and very long `else if` chains, so every recursion naga, wgpu and the backends do on
//! user code stays shallow. (Compilation additionally runs on a thread with a large stack,
//! see [`super::compile`], as a second line of defence.)
//!
//! It also refuses declarations named after WGSL built-ins (functions such as `sqrt` or
//! `textureDimensions`, types and their aliases such as `vec3f`, reserved words): WGSL
//! lets a user function shadow `all` or `exp2`, which silently changes what the engine's
//! own code means once the snippet is composed into the mesh module.
//!
//! Finally it **bounds loops** ([`guard_loops`]): a loop that never ends would hang the GPU
//! until the driver resets it (a lost device), so every function with a loop gets a local
//! iteration counter and every loop body starts by counting and breaking out after
//! [`MAX_LOOP_ITERATIONS`] iterations of that function call in total. The counter is a
//! function-local variable, so naga's uniformity analysis treats loops with uniform
//! conditions as uniform (texture sampling inside them stays allowed). The insertions stay
//! on the lines they belong to, so diagnostics keep the user's line numbers.

use super::{CustomShaderError, ShaderDiagnostic};

/// Most operators (binary, unary, member access and indexing) in one statement.
pub const MAX_OPERATORS_PER_STATEMENT: usize = 256;
/// Deepest nesting of `(`, `[` and `{`.
pub const MAX_NESTING: usize = 32;
/// Most `else if` branches in one function.
pub const MAX_ELSE_IF: usize = 64;
/// Most loop iterations one call of a user function runs, over all its loops together
/// (loops of nested calls are refused, see `custom_shader::check_loop_calls`).
pub const MAX_LOOP_ITERATIONS: u32 = 1024;
/// The iteration counter [`guard_loops`] declares (user code may not name it).
pub(super) const LOOP_COUNTER: &str = "ember_loop_count";

/// What a token is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Ident,
    Number,
    /// An operator that builds an expression (`+`, `<<`, `!`, `.`, `[`...).
    Operator,
    /// Any other punctuation (`(`, `)`, `{`, `}`, `;`, `,`, `:`, `=`, `->`, `@`).
    Punct,
}

#[derive(Clone, Copy, Debug)]
struct Token<'a> {
    kind: Kind,
    text: &'a str,
    /// Byte offset in the source.
    offset: usize,
    line: u32,
    column: u32,
}

/// Splits WGSL into tokens, skipping whitespace and comments (block comments nest).
fn tokenize(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut line = 1u32;
    let mut line_start = 0usize;
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            line_start = i;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let mut depth = 0usize;
            while i < bytes.len() {
                if bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if bytes[i] == b'\n' {
                        line += 1;
                        line_start = i + 1;
                    }
                    i += 1;
                }
            }
            continue;
        }
        let start = i;
        let column = u32::try_from(
            source
                .get(line_start..start)
                .map_or(0, |s| s.chars().count()),
        )
        .unwrap_or(u32::MAX)
        .saturating_add(1);
        let kind = if b.is_ascii_digit()
            || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            while i < bytes.len() && (is_ident(bytes[i]) || bytes[i] == b'.') {
                let exponent = matches!(bytes[i], b'e' | b'E' | b'p' | b'P');
                i += 1;
                if exponent && matches!(bytes.get(i), Some(b'+' | b'-')) {
                    i += 1;
                }
            }
            Kind::Number
        } else if is_ident(b) {
            while i < bytes.len() && is_ident(bytes[i]) {
                i += 1;
            }
            Kind::Ident
        } else {
            const LONG: [&str; 16] = [
                "<<=", ">>=", "->", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "+=", "-=",
                "*=", "/=", "%=",
            ];
            let long = LONG
                .iter()
                .find(|op| bytes[i..].starts_with(op.as_bytes()))
                .map(|op| op.len());
            let len = long.unwrap_or_else(|| {
                // One whole character (never split a multi-byte one).
                source[i..].chars().next().map_or(1, char::len_utf8)
            });
            i += len;
            let text = &source[start..i];
            if matches!(
                text,
                "->" | "(" | ")" | "{" | "}" | ";" | "," | ":" | "=" | "@"
            ) {
                Kind::Punct
            } else {
                Kind::Operator
            }
        };
        tokens.push(Token {
            kind,
            text: &source[start..i],
            offset: start,
            line,
            column,
        });
    }
    tokens
}

fn refuse(token: &Token<'_>, message: String) -> CustomShaderError {
    CustomShaderError::Forbidden(ShaderDiagnostic::at(
        Some(token.line),
        Some(token.column),
        message,
    ))
}

/// Checks the limits and declaration names described in the module docs. Line numbers are
/// the user's (the scan sees only the user's source).
pub(super) fn prescan(source: &str) -> Result<(), CustomShaderError> {
    let tokens = tokenize(source);
    let mut operators = 0usize;
    let mut first_operator = None;
    let mut nesting = 0usize;
    let mut else_ifs = 0usize;
    for (i, token) in tokens.iter().enumerate() {
        match (token.kind, token.text) {
            (Kind::Punct, ";" | "{" | "}") => {
                operators = 0;
                first_operator = None;
            }
            (Kind::Operator, _) => {
                operators += 1;
                first_operator.get_or_insert(*token);
                if operators > MAX_OPERATORS_PER_STATEMENT {
                    let at = first_operator.unwrap_or(*token);
                    return Err(refuse(
                        &at,
                        format!(
                            "this statement has more than {MAX_OPERATORS_PER_STATEMENT} operators; split it with `let` steps"
                        ),
                    ));
                }
            }
            _ => {}
        }
        match token.text {
            "(" | "[" | "{" => {
                nesting += 1;
                if nesting > MAX_NESTING {
                    return Err(refuse(
                        token,
                        format!(
                            "brackets and blocks are nested more than {MAX_NESTING} levels deep"
                        ),
                    ));
                }
            }
            ")" | "]" | "}" => nesting = nesting.saturating_sub(1),
            _ => {}
        }
        if token.kind != Kind::Ident {
            continue;
        }
        if token.text == LOOP_COUNTER {
            return Err(refuse(
                token,
                format!("`{LOOP_COUNTER}` is reserved for the engine's loop bound; rename it"),
            ));
        }
        match token.text {
            "fn" => {
                else_ifs = 0;
                check_function_names(&tokens, i)?;
            }
            "else" if tokens.get(i + 1).is_some_and(|t| t.text == "if") => {
                else_ifs += 1;
                if else_ifs > MAX_ELSE_IF {
                    return Err(refuse(
                        token,
                        format!(
                            "more than {MAX_ELSE_IF} `else if` branches in one function; use a `switch` or `select`"
                        ),
                    ));
                }
            }
            "struct" | "alias" | "const" | "let" | "var" | "override" => {
                let mut j = i + 1;
                if tokens.get(j).is_some_and(|t| t.text == "<") {
                    while tokens.get(j).is_some_and(|t| t.text != ">") {
                        j += 1;
                    }
                    j += 1;
                }
                if let Some(name) = tokens.get(j) {
                    check_name(name)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Index of the first token at or after `from` whose text is `text`.
fn find(tokens: &[Token<'_>], from: usize, text: &str) -> Option<usize> {
    (from..tokens.len()).find(|&k| tokens[k].text == text)
}

/// Index of the token closing the bracket opened at `open` (`(` or `{`).
fn matching(tokens: &[Token<'_>], open: usize) -> Option<usize> {
    let (o, c) = match tokens.get(open)?.text {
        "(" => ("(", ")"),
        "{" => ("{", "}"),
        _ => return None,
    };
    let mut depth = 0usize;
    for (k, token) in tokens.iter().enumerate().skip(open) {
        if token.text == o {
            depth += 1;
        } else if token.text == c {
            depth -= 1;
            if depth == 0 {
                return Some(k);
            }
        }
    }
    None
}

/// Inserts the loop bound described in the module docs: in every function containing a
/// loop, `var ember_loop_count = 0u;` after the body's `{`, and in every loop body (`loop`,
/// `while`, `for`) a count and `break` after its `{`. Run after [`prescan`] (which refuses
/// user uses of the counter's name); a source it cannot make sense of is returned with the
/// loops it found guarded, and naga reports the syntax error.
pub(super) fn guard_loops(source: &str) -> String {
    let tokens = tokenize(source);
    // (byte offset, text) insertions.
    let mut inserts: Vec<(usize, String)> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if !(tokens[i].kind == Kind::Ident && tokens[i].text == "fn") {
            i += 1;
            continue;
        }
        // The body: the first `{` after the parameter list.
        let Some(params) = find(&tokens, i, "(") else {
            break;
        };
        let Some(open) = matching(&tokens, params).and_then(|close| find(&tokens, close, "{"))
        else {
            break;
        };
        let close = matching(&tokens, open).unwrap_or(tokens.len());
        let mut has_loop = false;
        let mut k = open + 1;
        while k < close {
            let body = match (tokens[k].kind, tokens[k].text) {
                (Kind::Ident, "loop" | "while") => find(&tokens, k + 1, "{"),
                (Kind::Ident, "for") => find(&tokens, k + 1, "(")
                    .and_then(|p| matching(&tokens, p))
                    .and_then(|p| find(&tokens, p, "{")),
                _ => None,
            };
            if let Some(body) = body.filter(|&b| b < close) {
                has_loop = true;
                inserts.push((
                    tokens[body].offset + 1,
                    format!(
                        " {LOOP_COUNTER} += 1u; if {LOOP_COUNTER} > {MAX_LOOP_ITERATIONS}u {{ break; }}"
                    ),
                ));
            }
            k += 1;
        }
        if has_loop {
            inserts.push((
                tokens[open].offset + 1,
                format!(" var {LOOP_COUNTER}: u32 = 0u;"),
            ));
        }
        i = close.max(i + 1);
    }
    inserts.sort_by_key(|(at, _)| *at);
    let mut out = String::with_capacity(source.len() + inserts.len() * 64);
    let mut last = 0;
    for (at, text) in inserts {
        out.push_str(&source[last..at]);
        out.push_str(&text);
        last = at;
    }
    out.push_str(&source[last..]);
    out
}

/// Checks the name of the function whose `fn` keyword is `tokens[at]` and of its
/// parameters (identifiers directly before a `:` inside the parameter list).
fn check_function_names(tokens: &[Token<'_>], at: usize) -> Result<(), CustomShaderError> {
    let Some(name) = tokens.get(at + 1) else {
        return Ok(());
    };
    check_name(name)?;
    if tokens.get(at + 2).is_none_or(|t| t.text != "(") {
        return Ok(());
    }
    let mut depth = 0usize;
    for (k, token) in tokens.iter().enumerate().skip(at + 2) {
        match token.text {
            "(" => depth += 1,
            ")" => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ if depth == 1
                && token.kind == Kind::Ident
                && tokens.get(k + 1).is_some_and(|t| t.text == ":") =>
            {
                check_name(token)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_name(token: &Token<'_>) -> Result<(), CustomShaderError> {
    if token.kind == Kind::Ident && is_builtin_name(token.text) {
        return Err(refuse(
            token,
            format!(
                "`{}` is a WGSL built-in or reserved name and cannot be declared; rename it",
                token.text
            ),
        ));
    }
    Ok(())
}

/// Whether `name` is a WGSL built-in function, predeclared type, type alias, enumerant,
/// keyword or reserved word.
pub(super) fn is_builtin_name(name: &str) -> bool {
    BUILTIN_FUNCTIONS.contains(&name)
        || BUILTIN_TYPES.contains(&name)
        || KEYWORDS.contains(&name)
        || RESERVED_WORDS.contains(&name)
        || ENUMERANTS.contains(&name)
        || is_type_alias(name)
}

/// `vec3f`, `vec2h`, `mat4x4f`... (the predeclared aliases).
fn is_type_alias(name: &str) -> bool {
    let Some(last) = name.chars().last() else {
        return false;
    };
    let stem = &name[..name.len() - last.len_utf8()];
    match last {
        'f' | 'h' | 'i' | 'u' if ["vec2", "vec3", "vec4"].contains(&stem) => true,
        'f' | 'h' => {
            stem.len() == 6
                && stem.starts_with("mat")
                && matches!(stem.as_bytes()[3], b'2'..=b'4')
                && stem.as_bytes()[4] == b'x'
                && matches!(stem.as_bytes()[5], b'2'..=b'4')
        }
        _ => false,
    }
}

/// Built-in functions of the WGSL specification (and naga's extensions).
const BUILTIN_FUNCTIONS: &[&str] = &[
    "bitcast",
    "all",
    "any",
    "select",
    "arrayLength",
    "abs",
    "acos",
    "acosh",
    "asin",
    "asinh",
    "atan",
    "atanh",
    "atan2",
    "ceil",
    "clamp",
    "cos",
    "cosh",
    "countLeadingZeros",
    "countOneBits",
    "countTrailingZeros",
    "cross",
    "degrees",
    "determinant",
    "distance",
    "dot",
    "dot4U8Packed",
    "dot4I8Packed",
    "exp",
    "exp2",
    "extractBits",
    "faceForward",
    "firstLeadingBit",
    "firstTrailingBit",
    "floor",
    "fma",
    "fract",
    "frexp",
    "insertBits",
    "inverseSqrt",
    "inverse",
    "ldexp",
    "length",
    "log",
    "log2",
    "max",
    "min",
    "mix",
    "modf",
    "normalize",
    "outerProduct",
    "pow",
    "quantizeToF16",
    "radians",
    "reflect",
    "refract",
    "reverseBits",
    "round",
    "saturate",
    "sign",
    "sin",
    "sinh",
    "smoothstep",
    "sqrt",
    "step",
    "tan",
    "tanh",
    "transpose",
    "trunc",
    "dpdx",
    "dpdxCoarse",
    "dpdxFine",
    "dpdy",
    "dpdyCoarse",
    "dpdyFine",
    "fwidth",
    "fwidthCoarse",
    "fwidthFine",
    "textureDimensions",
    "textureGather",
    "textureGatherCompare",
    "textureLoad",
    "textureNumLayers",
    "textureNumLevels",
    "textureNumSamples",
    "textureSample",
    "textureSampleBias",
    "textureSampleCompare",
    "textureSampleCompareLevel",
    "textureSampleGrad",
    "textureSampleLevel",
    "textureSampleBaseClampToEdge",
    "textureStore",
    "textureAtomicMin",
    "textureAtomicMax",
    "textureAtomicAdd",
    "textureAtomicAnd",
    "textureAtomicOr",
    "textureAtomicXor",
    "atomicLoad",
    "atomicStore",
    "atomicAdd",
    "atomicSub",
    "atomicMax",
    "atomicMin",
    "atomicAnd",
    "atomicOr",
    "atomicXor",
    "atomicExchange",
    "atomicCompareExchangeWeak",
    "pack4x8snorm",
    "pack4x8unorm",
    "pack4xI8",
    "pack4xU8",
    "pack4xI8Clamp",
    "pack4xU8Clamp",
    "pack2x16snorm",
    "pack2x16unorm",
    "pack2x16float",
    "unpack4x8snorm",
    "unpack4x8unorm",
    "unpack4xI8",
    "unpack4xU8",
    "unpack2x16snorm",
    "unpack2x16unorm",
    "unpack2x16float",
    "storageBarrier",
    "textureBarrier",
    "workgroupBarrier",
    "workgroupUniformLoad",
    "subgroupBarrier",
    "subgroupBallot",
    "subgroupElect",
    "subgroupAll",
    "subgroupAny",
    "subgroupAdd",
    "subgroupMul",
    "subgroupMin",
    "subgroupMax",
    "subgroupAnd",
    "subgroupOr",
    "subgroupXor",
    "subgroupExclusiveAdd",
    "subgroupExclusiveMul",
    "subgroupInclusiveAdd",
    "subgroupInclusiveMul",
    "subgroupBroadcast",
    "subgroupBroadcastFirst",
    "subgroupShuffle",
    "subgroupShuffleDown",
    "subgroupShuffleUp",
    "subgroupShuffleXor",
    "quadBroadcast",
    "quadSwapX",
    "quadSwapY",
    "quadSwapDiagonal",
    "rayQueryInitialize",
    "rayQueryProceed",
    "rayQueryGetCommittedIntersection",
    "rayQueryGetCandidateIntersection",
];

/// Predeclared types (and type generators).
const BUILTIN_TYPES: &[&str] = &[
    "bool",
    "f16",
    "f32",
    "f64",
    "i32",
    "u32",
    "i64",
    "u64",
    "vec2",
    "vec3",
    "vec4",
    "mat2x2",
    "mat2x3",
    "mat2x4",
    "mat3x2",
    "mat3x3",
    "mat3x4",
    "mat4x2",
    "mat4x3",
    "mat4x4",
    "array",
    "atomic",
    "ptr",
    "sampler",
    "sampler_comparison",
    "texture_1d",
    "texture_2d",
    "texture_2d_array",
    "texture_3d",
    "texture_cube",
    "texture_cube_array",
    "texture_multisampled_2d",
    "texture_depth_multisampled_2d",
    "texture_external",
    "texture_storage_1d",
    "texture_storage_2d",
    "texture_storage_2d_array",
    "texture_storage_3d",
    "texture_depth_2d",
    "texture_depth_2d_array",
    "texture_depth_cube",
    "texture_depth_cube_array",
    "binding_array",
    "acceleration_structure",
    "ray_query",
    "RayDesc",
    "RayIntersection",
    "frexp_result_f32",
    "modf_result_f32",
    "__frexp_result_f32",
    "__modf_result_f32",
];

/// WGSL keywords.
const KEYWORDS: &[&str] = &[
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
];

/// Predeclared enumerants (address spaces, access modes, texel formats, interpolation).
const ENUMERANTS: &[&str] = &[
    "function",
    "private",
    "workgroup",
    "uniform",
    "storage",
    "handle",
    "immediate",
    "read",
    "write",
    "read_write",
    "rgba8unorm",
    "rgba8snorm",
    "rgba8uint",
    "rgba8sint",
    "rgba16uint",
    "rgba16sint",
    "rgba16float",
    "r32uint",
    "r32sint",
    "r32float",
    "rg32uint",
    "rg32sint",
    "rg32float",
    "rgba32uint",
    "rgba32sint",
    "rgba32float",
    "bgra8unorm",
    "perspective",
    "linear",
    "flat",
    "center",
    "centroid",
    "sample",
    "first",
    "either",
];

/// Words WGSL reserves for future use.
const RESERVED_WORDS: &[&str] = &[
    "NULL",
    "Self",
    "abstract",
    "active",
    "alignas",
    "alignof",
    "as",
    "asm",
    "asm_fragment",
    "async",
    "attribute",
    "auto",
    "await",
    "become",
    "cast",
    "catch",
    "class",
    "co_await",
    "co_return",
    "co_yield",
    "coherent",
    "column_major",
    "common",
    "compile",
    "compile_fragment",
    "concept",
    "const_cast",
    "consteval",
    "constexpr",
    "constinit",
    "crate",
    "debugger",
    "decltype",
    "delete",
    "demote",
    "demote_to_helper",
    "do",
    "dynamic_cast",
    "enum",
    "explicit",
    "export",
    "extends",
    "extern",
    "external",
    "fallthrough",
    "filter",
    "final",
    "finally",
    "friend",
    "from",
    "fxgroup",
    "get",
    "goto",
    "groupshared",
    "highp",
    "impl",
    "implements",
    "import",
    "inline",
    "instanceof",
    "interface",
    "layout",
    "lowp",
    "macro",
    "macro_rules",
    "match",
    "mediump",
    "meta",
    "mod",
    "module",
    "move",
    "mut",
    "mutable",
    "namespace",
    "new",
    "nil",
    "noexcept",
    "noinline",
    "nointerpolation",
    "non_coherent",
    "noncoherent",
    "noperspective",
    "null",
    "nullptr",
    "of",
    "operator",
    "package",
    "packoffset",
    "partition",
    "pass",
    "patch",
    "pixelfragment",
    "precise",
    "precision",
    "premerge",
    "priv",
    "protected",
    "pub",
    "public",
    "readonly",
    "ref",
    "regardless",
    "register",
    "reinterpret_cast",
    "require",
    "resource",
    "restrict",
    "self",
    "set",
    "shared",
    "sizeof",
    "smooth",
    "snorm",
    "static",
    "static_assert",
    "static_cast",
    "std",
    "subroutine",
    "super",
    "target",
    "template",
    "this",
    "thread_local",
    "throw",
    "trait",
    "try",
    "type",
    "typedef",
    "typeid",
    "typename",
    "typeof",
    "union",
    "unless",
    "unorm",
    "unsafe",
    "unsized",
    "use",
    "using",
    "varying",
    "virtual",
    "volatile",
    "wgsl",
    "where",
    "with",
    "writeonly",
    "yield",
];

//! Watch expressions: the debugger evaluates Spark expressions against a
//! paused call without running any code that could change the game.
//!
//! # What a watch can contain, and why not more
//!
//! Users type into the watch list what they would write in the script
//! (`other.name`, `enemies[i].hp * 2`, `pos.distance(target) < 3.0`), so
//! the evaluator reads the expression with the language's own lexer (every
//! literal, escape and `f"..."` string reads as in a script) and follows its
//! grammar and semantics (precedence, int/float widening, wrapping int
//! arithmetic, vector maths, `and`/`or` short-circuiting). It is an
//! interpreter of its own rather than the compiler because a paused call
//! must not be disturbed: compiling and running a snippet would need
//! registers on the VM's stack, which holds the parked frames.
//!
//! A watch must never change state, so it refuses anything that could:
//! script functions and methods, host functions and methods
//! (`world.spawn()`, `e.apply_force()`), and the builtins the compiler
//! also keeps out of constants (`Builtin::is_pure`: `push`, `pop`,
//! `math.random`, ...). Host **properties** (`other.name`,
//! `self.position`) are read through a callback the host provides, because
//! property getters only read (hosts that register getters with side
//! effects should not offer them to watches).
//!
//! What works: literals, `f"..."` strings (with `{x:.2}`), variables,
//! `self`, the script's constants (`MAX_HP`; the compiler inlines them, so
//! the module keeps a copy) and enum variants (`State.Idle`,
//! `State.Hit(2.0)`), fields, vector components, payload indices (`.0`),
//! indexing, `.len` (also without parentheses), the operators, the pure
//! builtin methods (`length()`, `dot()`, `contains()`, `get()`, `join()`,
//! ...), the pure `math` / `vec2` / `vec3` / `quat` functions and
//! constants, and `int()` / `float()` / `str()` / `vec2()` / `vec3()` /
//! `quat()`. Not supported: array, map and struct literals, and names from
//! imported modules (`util.MAX`). Types are checked as values are computed
//! (a container's element type is its first element's), so an error names
//! the value that did not fit instead of failing to compile.

use std::rc::Rc;

use crate::builtins::{self, Builtin, Sig};
use crate::debug::{MAX_WATCH_LEN, kind_of, summary, watch_too_long};
use crate::lexer::{TokenKind, tokenize};
use crate::meter::Meter;
use crate::parser::MAX_PRECISION;
use crate::rng::Rng;
use crate::types::{EnumType, Type};
use crate::value::{MapKey, Value};
use crate::vm::VmConfig;

/// Deepest nesting of a watch expression (parentheses, operands, indices).
const MAX_DEPTH: u32 = 32;

/// Work and memory one watch may spend (string building, deep copies).
const WATCH_BUDGET: u64 = 1 << 20;

/// What watches support, appended to the refusal of a call.
const SUPPORTED: &str = "watches read variables, fields, entity properties (`other.name`), \
     indexing, operators and pure builtins (`v.length()`, `math.sqrt(x)`, `str(n)`)";

/// Reads a host property (`receiver.name`) for a watch: `None` when the
/// receiver has no such property, `Some(Err)` when reading it failed
/// (a destroyed entity, say).
pub type PropertyReader<'a> = dyn FnMut(&Value, &str) -> Option<Result<Value, String>> + 'a;

/// Start of the error for a name that is not in scope at the paused line
/// (see [`is_unknown_name`]).
pub const UNKNOWN_NAME: &str = "no variable named";

/// Did a watch fail only because a name it uses is not in scope here (a
/// local of another function, a variable declared further down)?
/// Debuggers show such watches as "not in scope" rather than as errors.
#[must_use]
pub fn is_unknown_name(error: &str) -> bool {
    error.starts_with(UNKNOWN_NAME)
}

/// Evaluates a watch expression. `lookup` resolves a variable name (locals,
/// globals, `self`); `property` reads host properties. See the module
/// documentation for what is supported.
///
/// # Errors
/// Returns a message for syntax errors, unknown names, missing fields or
/// keys, out-of-range indices, type mismatches and refused calls.
pub fn eval(
    expr: &str,
    lookup: &dyn Fn(&str) -> Option<Value>,
    property: &mut PropertyReader<'_>,
) -> Result<Value, String> {
    eval_in(expr, lookup, property, &[])
}

/// [`eval`] that also knows the script's enum types (`State.Idle`,
/// `State.Hit(3)`). The script's constants come through `lookup`.
pub(crate) fn eval_in(
    expr: &str,
    lookup: &dyn Fn(&str) -> Option<Value>,
    property: &mut PropertyReader<'_>,
    enums: &[Rc<EnumType>],
) -> Result<Value, String> {
    if watch_too_long(expr) {
        return Err(format!(
            "watch expression too long (the limit is {MAX_WATCH_LEN} characters)"
        ));
    }
    let tokens = lex(expr)?;
    if tokens.is_empty() {
        return Err("empty watch expression".to_string());
    }
    let mut p = Parser {
        tokens: &tokens,
        pos: 0,
        depth: 0,
    };
    let node = p.expr()?;
    if let Some(t) = tokens.get(p.pos) {
        return Err(format!("unexpected `{}` at column {}", t.text, t.col));
    }
    let config = VmConfig {
        instruction_budget: Some(WATCH_BUDGET),
        max_allocation_bytes: Some(WATCH_BUDGET),
        ..VmConfig::default()
    };
    let mut ev = Evaluator {
        lookup,
        property,
        enums,
        meter: Meter::new(&config, 0),
        rng: Rng::new(0),
    };
    ev.eval(&node)
}

// ---------------------------------------------------------------- lexer

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    /// Always non-negative, like the language's literal; `-9223372036854775808`
    /// is folded by the parser.
    Int(u64),
    Float(f64),
    Str(String),
    /// Operators, punctuation and keywords (`and`, `or`, `not`, `if`, ...).
    Punct(&'static str),
    /// `f"`
    FStrStart,
    /// The closing `"` of a format string.
    FStrEnd,
    /// `{` of an interpolation.
    InterpStart,
    /// `}` of an interpolation.
    InterpEnd,
    /// `.2` in `{x:.2}`.
    FmtSpec(String),
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    text: String,
    /// 1-based column (characters).
    col: usize,
}

/// Splits a watch into tokens with the language's own lexer, so literals
/// (`0xFF`, `.5`, `1e3`, escapes, `f"..."`) read exactly as in a script.
fn lex(src: &str) -> Result<Vec<Token>, String> {
    let (tokens, diags) = tokenize(src);
    if let Some(d) = diags.iter().find(|d| d.is_error()) {
        return Err(format!("{} at column {}", d.message, d.span.col));
    }
    let mut out = Vec::with_capacity(tokens.len());
    for t in tokens {
        let text = src
            .get(t.span.start as usize..t.span.end as usize)
            .unwrap_or_default()
            .to_string();
        let tok = match t.kind {
            TokenKind::Newline | TokenKind::Eof => continue,
            TokenKind::Int(i) => Tok::Int(i),
            TokenKind::Float(f) => Tok::Float(f),
            TokenKind::Str(s) => Tok::Str(s),
            TokenKind::Ident(w) => Tok::Ident(w),
            k @ (TokenKind::True | TokenKind::False | TokenKind::SelfKw) => {
                Tok::Ident(k.symbol().to_string())
            }
            TokenKind::FStrStart => Tok::FStrStart,
            TokenKind::FStrEnd => Tok::FStrEnd,
            TokenKind::InterpStart => Tok::InterpStart,
            TokenKind::InterpEnd => Tok::InterpEnd,
            TokenKind::FmtSpec(spec) => Tok::FmtSpec(spec),
            other => Tok::Punct(other.symbol()),
        };
        out.push(Token {
            tok,
            text,
            col: t.span.col as usize,
        });
    }
    Ok(out)
}

/// `.0` after a value: the lexer reads a payload index as a float.
fn payload_index(text: &str) -> Option<&str> {
    text.strip_prefix('.')
        .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

// ---------------------------------------------------------------- parser

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    BitOr,
    BitXor,
    BitAnd,
    Shl,
    Shr,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl BinOp {
    fn symbol(self) -> &'static str {
        use BinOp as B;
        match self {
            B::Or => "or",
            B::And => "and",
            B::Eq => "==",
            B::Ne => "!=",
            B::Lt => "<",
            B::Le => "<=",
            B::Gt => ">",
            B::Ge => ">=",
            B::BitOr => "|",
            B::BitXor => "^",
            B::BitAnd => "&",
            B::Shl => "<<",
            B::Shr => ">>",
            B::Add => "+",
            B::Sub => "-",
            B::Mul => "*",
            B::Div => "/",
            B::Rem => "%",
        }
    }
}

#[derive(Clone, Debug)]
enum Node {
    Lit(Value),
    /// A bare name (variable, or a builtin module before `.`).
    Name(String),
    Member(Box<Node>, String),
    Index(Box<Node>, Box<Node>),
    /// `name(args)` or `receiver.name(args)`.
    Call {
        receiver: Option<Box<Node>>,
        name: String,
        args: Vec<Node>,
    },
    Neg(Box<Node>),
    Not(Box<Node>),
    Binary(BinOp, Box<Node>, Box<Node>),
    /// `f"..."`: literal text and interpolations with their precision.
    Format(Vec<FormatPart>),
}

#[derive(Clone, Debug)]
enum FormatPart {
    Lit(String),
    Expr(Node, Option<u8>),
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    depth: u32,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos).map(|t| &t.tok)
    }

    fn at_punct(&self, p: &str) -> bool {
        matches!(self.peek(), Some(Tok::Punct(q)) if *q == p)
    }

    fn expect(&mut self, p: &str) -> Result<(), String> {
        if self.at_punct(p) {
            self.pos += 1;
            Ok(())
        } else {
            Err(match self.tokens.get(self.pos) {
                Some(t) => format!("expected `{p}` at column {}, found `{}`", t.col, t.text),
                None => format!("expected `{p}` at the end"),
            })
        }
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("watch expression nested too deeply".to_string());
        }
        Ok(())
    }

    fn expr(&mut self) -> Result<Node, String> {
        self.enter()?;
        let n = self.or();
        self.depth -= 1;
        n
    }

    fn or(&mut self) -> Result<Node, String> {
        let mut l = self.and()?;
        while self.at_punct("or") {
            self.pos += 1;
            let r = self.and()?;
            l = Node::Binary(BinOp::Or, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and(&mut self) -> Result<Node, String> {
        let mut l = self.not()?;
        while self.at_punct("and") {
            self.pos += 1;
            let r = self.not()?;
            l = Node::Binary(BinOp::And, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn not(&mut self) -> Result<Node, String> {
        if self.at_punct("not") {
            self.pos += 1;
            self.enter()?;
            let n = self.not();
            self.depth -= 1;
            return Ok(Node::Not(Box::new(n?)));
        }
        self.cmp()
    }

    fn cmp(&mut self) -> Result<Node, String> {
        let l = self.binary(0)?;
        let op = match self.peek() {
            Some(Tok::Punct("==")) => BinOp::Eq,
            Some(Tok::Punct("!=")) => BinOp::Ne,
            Some(Tok::Punct("<")) => BinOp::Lt,
            Some(Tok::Punct("<=")) => BinOp::Le,
            Some(Tok::Punct(">")) => BinOp::Gt,
            Some(Tok::Punct(">=")) => BinOp::Ge,
            _ => return Ok(l),
        };
        self.pos += 1;
        let r = self.binary(0)?;
        if matches!(
            self.peek(),
            Some(Tok::Punct("==" | "!=" | "<" | "<=" | ">" | ">="))
        ) {
            return Err("comparisons cannot be chained: write `a < b and b < c`".to_string());
        }
        Ok(Node::Binary(op, Box::new(l), Box::new(r)))
    }

    /// Binary levels 5–10 of the precedence table (`|` lowest, `* / %`
    /// highest), all left associative.
    fn binary(&mut self, level: usize) -> Result<Node, String> {
        const LEVELS: &[&[(&str, BinOp)]] = &[
            &[("|", BinOp::BitOr)],
            &[("^", BinOp::BitXor)],
            &[("&", BinOp::BitAnd)],
            &[("<<", BinOp::Shl), (">>", BinOp::Shr)],
            &[("+", BinOp::Add), ("-", BinOp::Sub)],
            &[("*", BinOp::Mul), ("/", BinOp::Div), ("%", BinOp::Rem)],
        ];
        let Some(ops) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut l = self.binary(level + 1)?;
        loop {
            let Some(op) = ops
                .iter()
                .find(|(sym, _)| self.at_punct(sym))
                .map(|(_, op)| *op)
            else {
                return Ok(l);
            };
            self.pos += 1;
            let r = self.binary(level + 1)?;
            l = Node::Binary(op, Box::new(l), Box::new(r));
        }
    }

    fn unary(&mut self) -> Result<Node, String> {
        // The one literal only reachable through `-`, as in the language.
        if self.at_punct("-")
            && matches!(self.tokens.get(self.pos + 1), Some(Token { tok: Tok::Int(n), .. }) if *n == 1 << 63)
        {
            self.pos += 2;
            return Ok(Node::Lit(Value::Int(i64::MIN)));
        }
        if self.at_punct("-") {
            self.pos += 1;
            self.enter()?;
            let n = self.unary();
            self.depth -= 1;
            return Ok(Node::Neg(Box::new(n?)));
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Node, String> {
        let mut n = self.primary()?;
        loop {
            // `pair.0`: the lexer reads `.0` as a float.
            if let Some(Token {
                tok: Tok::Float(_),
                text,
                ..
            }) = self.tokens.get(self.pos)
                && let Some(i) = payload_index(text)
            {
                n = Node::Member(Box::new(n), i.to_string());
                self.pos += 1;
            } else if self.at_punct(".") {
                self.pos += 1;
                let name = match self.tokens.get(self.pos) {
                    Some(Token {
                        tok: Tok::Ident(f), ..
                    }) => f.clone(),
                    // Enum payload index: `.0`.
                    Some(Token {
                        tok: Tok::Int(i), ..
                    }) => i.to_string(),
                    Some(t) => {
                        return Err(format!(
                            "expected a field name at column {}, found `{}`",
                            t.col, t.text
                        ));
                    }
                    None => return Err("expected a field name at the end".to_string()),
                };
                self.pos += 1;
                if self.at_punct("(") {
                    let args = self.args()?;
                    n = Node::Call {
                        receiver: Some(Box::new(n)),
                        name,
                        args,
                    };
                } else {
                    n = Node::Member(Box::new(n), name);
                }
            } else if self.at_punct("[") {
                self.pos += 1;
                let key = self.expr()?;
                self.expect("]")?;
                n = Node::Index(Box::new(n), Box::new(key));
            } else {
                return Ok(n);
            }
        }
    }

    fn args(&mut self) -> Result<Vec<Node>, String> {
        self.expect("(")?;
        let mut args = Vec::new();
        if self.at_punct(")") {
            self.pos += 1;
            return Ok(args);
        }
        loop {
            args.push(self.expr()?);
            if self.at_punct(",") {
                self.pos += 1;
                continue;
            }
            self.expect(")")?;
            return Ok(args);
        }
    }

    fn primary(&mut self) -> Result<Node, String> {
        let Some(t) = self.tokens.get(self.pos) else {
            return Err("expected a value at the end".to_string());
        };
        self.pos += 1;
        Ok(match &t.tok {
            Tok::Int(i) => Node::Lit(Value::Int(i64::try_from(*i).map_err(|_| {
                format!(
                    "integer literal `{}` is too large at column {}",
                    t.text, t.col
                )
            })?)),
            Tok::Float(f) => Node::Lit(Value::Float(*f)),
            Tok::Str(s) => Node::Lit(Value::str(s)),
            Tok::Ident(w) if w == "true" => Node::Lit(Value::Bool(true)),
            Tok::Ident(w) if w == "false" => Node::Lit(Value::Bool(false)),
            Tok::Ident(w) => {
                if self.at_punct("(") {
                    let args = self.args()?;
                    Node::Call {
                        receiver: None,
                        name: w.clone(),
                        args,
                    }
                } else {
                    Node::Name(w.clone())
                }
            }
            Tok::Punct("(") => {
                let n = self.expr()?;
                self.expect(")")?;
                n
            }
            Tok::FStrStart => self.format()?,
            _ => {
                return Err(format!(
                    "expected a variable name at column {}, found `{}`",
                    t.col, t.text
                ));
            }
        })
    }

    /// The rest of `f"...{x:.2}..."` after `f"` (the language's grammar).
    fn format(&mut self) -> Result<Node, String> {
        let mut parts = Vec::new();
        loop {
            let Some(t) = self.tokens.get(self.pos) else {
                return Err("unterminated format string".to_string());
            };
            self.pos += 1;
            match &t.tok {
                Tok::FStrEnd => return Ok(Node::Format(parts)),
                Tok::Str(s) => parts.push(FormatPart::Lit(s.clone())),
                Tok::InterpStart => {
                    let e = self.expr()?;
                    let precision = match self.tokens.get(self.pos) {
                        Some(Token {
                            tok: Tok::FmtSpec(spec),
                            ..
                        }) => {
                            self.pos += 1;
                            Some(precision(spec)?)
                        }
                        _ => None,
                    };
                    match self.tokens.get(self.pos) {
                        Some(Token {
                            tok: Tok::InterpEnd,
                            ..
                        }) => self.pos += 1,
                        Some(t) => {
                            return Err(format!(
                                "expected `}}` in format string at column {}, found `{}`",
                                t.col, t.text
                            ));
                        }
                        None => return Err("unterminated format string".to_string()),
                    }
                    parts.push(FormatPart::Expr(e, precision));
                }
                _ => {
                    return Err(format!(
                        "unexpected `{}` in format string at column {}",
                        t.text, t.col
                    ));
                }
            }
        }
    }
}

/// A format specification (`.N`), checked like the compiler does.
fn precision(spec: &str) -> Result<u8, String> {
    let digits = spec.trim().strip_prefix('.');
    match digits.and_then(|d| d.parse::<u8>().ok()) {
        Some(n) if n <= MAX_PRECISION && digits.is_some_and(|d| d.len() <= 2) => Ok(n),
        _ => Err(format!(
            "invalid format specification `{spec}`: expected `.N`, the number of digits \
             after the decimal point (0 to {MAX_PRECISION})"
        )),
    }
}

// ---------------------------------------------------------------- evaluator

struct Evaluator<'a, 'b> {
    lookup: &'a dyn Fn(&str) -> Option<Value>,
    property: &'a mut PropertyReader<'b>,
    enums: &'a [Rc<EnumType>],
    meter: Meter,
    rng: Rng,
}

/// Modules of builtin functions and constants.
const MODULES: &[&str] = &["math", "vec2", "vec3", "quat"];

/// Builtins that change state or are not repeatable: never run by a watch.
/// The same list the compiler uses for constant initializers.
fn impure(b: Builtin) -> bool {
    !b.is_pure()
}

/// The static type of a value, for picking a builtin method (`join` exists
/// only on `[str]`) and checking its arguments. A container's element type
/// is its first element's; an empty one's is unknown ([`Type::Unit`]).
fn type_of(v: &Value) -> Type {
    match v {
        Value::Unit => Type::Unit,
        Value::Bool(_) => Type::Bool,
        Value::Int(_) => Type::Int,
        Value::Float(_) => Type::Float,
        Value::Vec2(_) => Type::Vec2,
        Value::Vec3(_) => Type::Vec3,
        Value::Quat(_) => Type::Quat,
        Value::Entity(_) => Type::Entity,
        Value::Str(_) => Type::Str,
        Value::Array(a) => {
            let elem = a
                .try_borrow()
                .ok()
                .and_then(|a| a.first().map(|v| type_of(&v)));
            Type::Array(Box::new(elem.unwrap_or(Type::Unit)))
        }
        Value::Map(m) => {
            let kv = m.try_borrow().ok().and_then(|m| {
                m.iter()
                    .next()
                    .map(|(k, v)| (type_of(&k.to_value()), type_of(v)))
            });
            Type::Map(Box::new(kv.unwrap_or((Type::Unit, Type::Unit))))
        }
        Value::Struct(s) => Type::Struct(Rc::clone(&s.ty)),
        Value::Enum(e) => Type::Enum(Rc::clone(&e.ty)),
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        #[allow(clippy::cast_precision_loss)]
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    }
}

#[allow(clippy::cast_possible_truncation)]
fn f32_of(v: f64) -> f32 {
    v as f32
}

impl Evaluator<'_, '_> {
    fn eval(&mut self, n: &Node) -> Result<Value, String> {
        self.meter.charge_work(1)?;
        match n {
            Node::Lit(v) => Ok(v.clone()),
            Node::Name(name) => (self.lookup)(name).ok_or_else(|| {
                if MODULES.contains(&name.as_str()) {
                    format!("`{name}` is a module: use `{name}.<name>`")
                } else if self.enum_named(name).is_some() {
                    format!("`{name}` is an enum: use `{name}.<variant>`")
                } else {
                    format!("{UNKNOWN_NAME} `{name}`")
                }
            }),
            Node::Member(recv, field) => {
                if let Node::Name(m) = &**recv
                    && (self.lookup)(m).is_none()
                {
                    if MODULES.contains(&m.as_str()) {
                        return self.module_call(m, field, &[], false);
                    }
                    if let Some(e) = self.enum_named(m) {
                        return variant(&e, field, None);
                    }
                }
                let v = self.eval(recv)?;
                self.member(&v, field, recv)
            }
            Node::Index(recv, key) => {
                let v = self.eval(recv)?;
                let k = self.eval(key)?;
                index(&v, &k).map_err(|e| format!("`{}`: {e}", shown(recv)))
            }
            Node::Call {
                receiver,
                name,
                args,
            } => self.call(receiver.as_deref(), name, args),
            Node::Neg(x) => {
                let v = self.eval(x)?;
                match v {
                    Value::Int(i) => Ok(Value::Int(i.wrapping_neg())),
                    Value::Float(f) => Ok(Value::Float(-f)),
                    Value::Vec2(v) => Ok(Value::Vec2(-v)),
                    Value::Vec3(v) => Ok(Value::Vec3(-v)),
                    other => Err(format!("cannot negate a {}", kind_of(&other))),
                }
            }
            Node::Not(x) => match self.eval(x)? {
                Value::Bool(b) => Ok(Value::Bool(!b)),
                other => Err(format!("`not` needs a bool, not a {}", kind_of(&other))),
            },
            Node::Binary(op @ (BinOp::And | BinOp::Or), l, r) => {
                let want = *op == BinOp::Or;
                match self.eval(l)? {
                    Value::Bool(b) if b == want => Ok(Value::Bool(b)),
                    Value::Bool(_) => match self.eval(r)? {
                        Value::Bool(b) => Ok(Value::Bool(b)),
                        other => Err(format!(
                            "`{}` needs bools, not a {}",
                            op.symbol(),
                            kind_of(&other)
                        )),
                    },
                    other => Err(format!(
                        "`{}` needs bools, not a {}",
                        op.symbol(),
                        kind_of(&other)
                    )),
                }
            }
            Node::Binary(op, l, r) => {
                let a = self.eval(l)?;
                let b = self.eval(r)?;
                self.binary(*op, &a, &b)
            }
            Node::Format(parts) => self.format(parts),
        }
    }

    /// The script's enum type called `name`.
    fn enum_named(&self, name: &str) -> Option<Rc<EnumType>> {
        self.enums.iter().find(|e| e.name == name).cloned()
    }

    /// `f"..."`, formatted like the compiled script: `str(x)` for each
    /// interpolation, `.N` digits for numbers and vectors.
    fn format(&mut self, parts: &[FormatPart]) -> Result<Value, String> {
        let mut out = String::new();
        for part in parts {
            let text = match part {
                FormatPart::Lit(s) => Value::str(s),
                FormatPart::Expr(e, precision) => {
                    let v = self.eval(e)?;
                    match (precision, &v) {
                        (_, Value::Unit) => {
                            return Err("cannot format a value of type `unit`".to_string());
                        }
                        (Some(p), Value::Int(_)) => {
                            let f = Value::Float(num(&v).unwrap_or(0.0));
                            self.exec(Builtin::ToStrPrec, &[f, Value::Int(i64::from(*p))])?
                        }
                        (
                            Some(p),
                            Value::Float(_) | Value::Vec2(_) | Value::Vec3(_) | Value::Quat(_),
                        ) => self.exec(Builtin::ToStrPrec, &[v, Value::Int(i64::from(*p))])?,
                        (Some(_), other) => {
                            return Err(format!(
                                "a precision can only be applied to numbers and vectors, not a {}",
                                kind_of(other)
                            ));
                        }
                        (None, _) => self.exec(Builtin::ToStr, &[v])?,
                    }
                }
            };
            if let Value::Str(s) = &text {
                self.meter.alloc(s.len())?;
                out.push_str(s);
            }
        }
        Ok(Value::str(&out))
    }

    fn member(&mut self, v: &Value, field: &str, recv: &Node) -> Result<Value, String> {
        if let Some(m) = member(v, field) {
            return Ok(m);
        }
        if let Some(r) = (self.property)(v, field) {
            return r.map_err(|e| format!("`{}.{field}`: {e}", shown(recv)));
        }
        let what = if matches!(v, Value::Entity(_)) {
            "property"
        } else {
            "member"
        };
        Err(format!(
            "`{}` ({}) has no {what} `{field}`",
            shown(recv),
            kind_of(v)
        ))
    }

    fn call(
        &mut self,
        receiver: Option<&Node>,
        name: &str,
        args: &[Node],
    ) -> Result<Value, String> {
        // `math.sqrt(x)` and friends.
        if let Some(Node::Name(m)) = receiver
            && (self.lookup)(m).is_none()
            && MODULES.contains(&m.as_str())
        {
            let vals = self.eval_all(args)?;
            return self.module_call(m, name, &vals, true);
        }
        let Some(recv) = receiver else {
            let vals = self.eval_all(args)?;
            return self.free_call(name, &vals);
        };
        // `State.Hit(3)`: building an enum value changes nothing.
        if let Node::Name(m) = recv
            && (self.lookup)(m).is_none()
            && let Some(e) = self.enum_named(m)
        {
            let vals = self.eval_all(args)?;
            return variant(&e, name, Some(vals));
        }
        // `world.find(…)`, `input.key_down(…)`: host modules.
        if let Node::Name(m) = recv
            && (self.lookup)(m).is_none()
        {
            return Err(format!(
                "`{m}.{name}()`: watches do not call script or host functions \
                 (they could change the game); {SUPPORTED}"
            ));
        }
        let r = self.eval(recv)?;
        let vals = self.eval_all(args)?;
        let ty = type_of(&r);
        let sig = builtins::method(&ty, name).or_else(|| {
            // An empty array's element type is unknown: `[str]` methods
            // (`join`) still apply.
            (ty == Type::array(Type::Unit))
                .then(|| builtins::method(&Type::array(Type::Str), name))
                .flatten()
        });
        match sig {
            Some(Sig::Call {
                builtin, params, ..
            }) if !impure(builtin) => {
                let mut all = Vec::with_capacity(vals.len() + 1);
                all.push(r);
                all.extend(coerce(name, &params, vals)?);
                self.exec(builtin, &all)
            }
            Some(_) => Err(format!(
                "`{}.{name}()` changes its value or is random: {SUPPORTED}",
                shown(recv)
            )),
            None => Err(format!(
                "`{}.{name}()`: watches do not call script or host methods \
                 (they could change the game); {SUPPORTED}",
                shown(recv)
            )),
        }
    }

    fn eval_all(&mut self, args: &[Node]) -> Result<Vec<Value>, String> {
        args.iter().map(|a| self.eval(a)).collect()
    }

    fn free_call(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        let one = || match args {
            [v] => Ok(v),
            _ => Err(format!("`{name}()` takes one argument")),
        };
        match name {
            "int" => match one()? {
                Value::Int(i) => Ok(Value::Int(*i)),
                v @ Value::Float(_) => self.exec(Builtin::FloatToInt, std::slice::from_ref(v)),
                v @ Value::Bool(_) => self.exec(Builtin::BoolToInt, std::slice::from_ref(v)),
                v @ Value::Str(_) => self.exec(Builtin::StrToInt, std::slice::from_ref(v)),
                other => Err(format!("cannot convert a {} to int", kind_of(other))),
            },
            "float" => match one()? {
                v @ (Value::Int(_) | Value::Float(_)) => Ok(Value::Float(num(v).unwrap_or(0.0))),
                v @ Value::Bool(_) => self.exec(Builtin::BoolToFloat, std::slice::from_ref(v)),
                v @ Value::Str(_) => self.exec(Builtin::StrToFloat, std::slice::from_ref(v)),
                other => Err(format!("cannot convert a {} to float", kind_of(other))),
            },
            "str" => {
                let v = one()?.clone();
                self.exec(Builtin::ToStr, &[v])
            }
            _ => match builtins::global_fn(name, args.len()) {
                Some(Sig::Call {
                    builtin, params, ..
                }) if !impure(builtin) => {
                    let vals = coerce(name, &params, args.to_vec())?;
                    self.exec(builtin, &vals)
                }
                _ => Err(format!(
                    "`{name}()`: watches do not call script or host functions \
                     (they could change the game); {SUPPORTED}"
                )),
            },
        }
    }

    fn module_call(
        &mut self,
        module: &str,
        name: &str,
        args: &[Value],
        called: bool,
    ) -> Result<Value, String> {
        let types: Vec<Type> = args.iter().map(type_of).collect();
        match builtins::module_fn(module, name, &types) {
            // Constants read with or without `()` (`math.pi`).
            Some(Sig::Const(v, _)) if args.is_empty() => Ok(v),
            Some(Sig::Call {
                builtin, params, ..
            }) if called && !impure(builtin) => {
                let vals = coerce(&format!("{module}.{name}"), &params, args.to_vec())?;
                self.exec(builtin, &vals)
            }
            Some(Sig::Call { builtin, .. }) if impure(builtin) => Err(format!(
                "`{module}.{name}()` is random or changes state: {SUPPORTED}"
            )),
            Some(_) if !called => Err(format!("`{module}.{name}` is a function: call it")),
            _ => Err(format!("`{module}` has no function or constant `{name}`")),
        }
    }

    fn exec(&mut self, b: Builtin, args: &[Value]) -> Result<Value, String> {
        builtins::exec(b, args, &mut self.rng, &mut self.meter)
    }

    #[allow(clippy::too_many_lines)]
    fn binary(&mut self, op: BinOp, a: &Value, b: &Value) -> Result<Value, String> {
        use BinOp as B;
        use Value as V;
        let mismatch = || {
            Err(format!(
                "cannot apply `{}` to {} and {}",
                op.symbol(),
                kind_of(a),
                kind_of(b)
            ))
        };
        match op {
            B::Eq | B::Ne => {
                let eq = match (num(a), num(b)) {
                    (Some(x), Some(y)) if !(matches!((a, b), (V::Int(_), V::Int(_)))) => x == y,
                    _ => {
                        if std::mem::discriminant(a) != std::mem::discriminant(b) {
                            return mismatch();
                        }
                        let mut steps = WATCH_BUDGET;
                        a.eq_bounded(b, &mut steps)
                            .ok_or_else(|| "values too large to compare".to_string())?
                    }
                };
                Ok(V::Bool(eq == (op == B::Eq)))
            }
            B::Lt | B::Le | B::Gt | B::Ge => {
                let ord = match (a, b) {
                    (V::Int(x), V::Int(y)) => x.partial_cmp(y),
                    _ => match (num(a), num(b)) {
                        (Some(x), Some(y)) => x.partial_cmp(&y),
                        _ => return mismatch(),
                    },
                };
                let r = match ord {
                    None => false,
                    Some(o) => match op {
                        B::Lt => o.is_lt(),
                        B::Le => o.is_le(),
                        B::Gt => o.is_gt(),
                        _ => o.is_ge(),
                    },
                };
                Ok(V::Bool(r))
            }
            B::BitOr | B::BitXor | B::BitAnd | B::Shl | B::Shr => {
                let (V::Int(x), V::Int(y)) = (a, b) else {
                    return mismatch();
                };
                Ok(V::Int(match op {
                    B::BitOr => x | y,
                    B::BitXor => x ^ y,
                    B::BitAnd => x & y,
                    _ => {
                        let n = u32::try_from(*y)
                            .ok()
                            .filter(|n| *n <= 63)
                            .ok_or_else(|| format!("shift count {y} out of range 0..=63"))?;
                        if op == B::Shl { x << n } else { x >> n }
                    }
                }))
            }
            B::Add | B::Sub | B::Mul | B::Div | B::Rem => match (a, b) {
                (V::Int(x), V::Int(y)) => Ok(V::Int(match op {
                    B::Add => x.wrapping_add(*y),
                    B::Sub => x.wrapping_sub(*y),
                    B::Mul => x.wrapping_mul(*y),
                    B::Div if *y == 0 => return Err("division by zero".to_string()),
                    B::Rem if *y == 0 => return Err("remainder by zero".to_string()),
                    B::Div => x.wrapping_div(*y),
                    _ => x.wrapping_rem(*y),
                })),
                (V::Str(x), V::Str(y)) if op == B::Add => {
                    self.meter.alloc(x.len() + y.len())?;
                    Ok(V::str(&format!("{x}{y}")))
                }
                (V::Vec2(x), V::Vec2(y)) => vec_op(op, *x, *y).map(V::Vec2).ok_or(()),
                (V::Vec3(x), V::Vec3(y)) => vec_op(op, *x, *y).map(V::Vec3).ok_or(()),
                (V::Vec2(v), s) if matches!(op, B::Mul | B::Div) && num(s).is_some() => {
                    let s = f32_of(num(s).unwrap_or(0.0));
                    Ok(V::Vec2(if op == B::Mul { *v * s } else { *v / s }))
                }
                (V::Vec3(v), s) if matches!(op, B::Mul | B::Div) && num(s).is_some() => {
                    let s = f32_of(num(s).unwrap_or(0.0));
                    Ok(V::Vec3(if op == B::Mul { *v * s } else { *v / s }))
                }
                (s, V::Vec2(v)) if op == B::Mul && num(s).is_some() => {
                    Ok(V::Vec2(f32_of(num(s).unwrap_or(0.0)) * *v))
                }
                (s, V::Vec3(v)) if op == B::Mul && num(s).is_some() => {
                    Ok(V::Vec3(f32_of(num(s).unwrap_or(0.0)) * *v))
                }
                (V::Quat(x), V::Quat(y)) if op == B::Mul => Ok(V::Quat(*x * *y)),
                (V::Quat(q), V::Vec3(v)) if op == B::Mul => Ok(V::Vec3(*q * *v)),
                _ => match (num(a), num(b)) {
                    (Some(x), Some(y)) => Ok(V::Float(match op {
                        B::Add => x + y,
                        B::Sub => x - y,
                        B::Mul => x * y,
                        B::Div => x / y,
                        _ => x % y,
                    })),
                    _ => Err(()),
                },
            }
            .or_else(|()| mismatch()),
            B::And | B::Or => mismatch(),
        }
    }
}

/// Component-wise vector arithmetic (`%` is not defined on vectors).
fn vec_op<T>(op: BinOp, x: T, y: T) -> Option<T>
where
    T: std::ops::Add<Output = T>
        + std::ops::Sub<Output = T>
        + std::ops::Mul<Output = T>
        + std::ops::Div<Output = T>,
{
    Some(match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => x * y,
        BinOp::Div => x / y,
        _ => return None,
    })
}

/// Coerces call arguments to a builtin's parameter types (`int` → `float`).
fn coerce(name: &str, params: &[Type], args: Vec<Value>) -> Result<Vec<Value>, String> {
    if params.len() != args.len() {
        return Err(format!(
            "`{name}()` takes {} argument(s), got {}",
            params.len(),
            args.len()
        ));
    }
    args.into_iter()
        .zip(params)
        .map(|(v, ty)| {
            let kind = kind_of(&v);
            // The element type of an empty container is not known here:
            // the builtin checks those itself.
            if !known(ty) {
                return Ok(v);
            }
            v.coerce_to(ty)
                .ok_or_else(|| format!("`{name}()` expects {ty}, not a {kind}"))
        })
        .collect()
}

/// Whether `ty` is fully known (no element type of an empty container).
fn known(ty: &Type) -> bool {
    match ty {
        Type::Unit => false,
        Type::Array(e) => known(e),
        Type::Map(kv) => known(&kv.0) && known(&kv.1),
        _ => true,
    }
}

/// `State.Idle` (`payload` `None`) or `State.Hit(3)`, checked like the
/// compiler checks a variant.
fn variant(e: &Rc<EnumType>, name: &str, payload: Option<Vec<Value>>) -> Result<Value, String> {
    let Some(tag) = e.variant_index(name) else {
        return Err(format!("enum `{}` has no variant `{name}`", e.name));
    };
    let fields = e.variants.get(tag).map_or(&[][..], |v| &v.fields[..]);
    let payload = match payload {
        None if fields.is_empty() => Vec::new(),
        None => {
            return Err(format!(
                "variant `{}.{name}` holds values: write `{}.{name}(...)`",
                e.name, e.name
            ));
        }
        Some(vals) => coerce(&format!("{}.{name}", e.name), fields, vals)?,
    };
    let tag = u32::try_from(tag).map_err(|_| "too many variants".to_string())?;
    Ok(e.make(tag, &payload))
}

/// How a node reads in an error message (`enemies[…].hp`).
fn shown(n: &Node) -> String {
    match n {
        Node::Name(s) => s.clone(),
        Node::Member(r, f) => format!("{}.{f}", shown(r)),
        Node::Index(r, k) => match &**k {
            Node::Lit(v) => format!("{}[{}]", shown(r), summary(v)),
            Node::Name(s) => format!("{}[{s}]", shown(r)),
            _ => format!("{}[…]", shown(r)),
        },
        Node::Call {
            receiver: Some(r),
            name,
            ..
        } => format!("{}.{name}(…)", shown(r)),
        Node::Call { name, .. } => format!("{name}(…)"),
        Node::Lit(v) => summary(v),
        _ => "(…)".to_string(),
    }
}

/// `v.name`: struct field, vector component, enum payload index or `len`.
fn member(v: &Value, name: &str) -> Option<Value> {
    let comp = |c: f32| Some(Value::Float(f64::from(c)));
    match (v, name) {
        (Value::Vec2(v), "x") => comp(v.x),
        (Value::Vec2(v), "y") => comp(v.y),
        (Value::Vec3(v), "x") => comp(v.x),
        (Value::Vec3(v), "y") => comp(v.y),
        (Value::Vec3(v), "z") => comp(v.z),
        (Value::Quat(q), "x") => comp(q.x),
        (Value::Quat(q), "y") => comp(q.y),
        (Value::Quat(q), "z") => comp(q.z),
        (Value::Quat(q), "w") => comp(q.w),
        (Value::Struct(s), f) => s.field(f).cloned(),
        (Value::Enum(e), f) => f
            .parse::<usize>()
            .ok()
            .and_then(|i| e.payload.get(i).cloned()),
        (Value::Array(a), "len") => {
            Some(Value::Int(i64::try_from(a.try_borrow().ok()?.len()).ok()?))
        }
        (Value::Map(m), "len") => Some(Value::Int(i64::try_from(m.try_borrow().ok()?.len()).ok()?)),
        // Characters, like the script's `len()`.
        (Value::Str(s), "len") => Some(Value::Int(i64::try_from(s.chars().count()).ok()?)),
        _ => None,
    }
}

/// `v[key]` for arrays (int index) and maps.
fn index(v: &Value, key: &Value) -> Result<Value, String> {
    match v {
        Value::Array(a) => {
            let Value::Int(i) = key else {
                return Err(format!(
                    "array index must be an int, not {}",
                    key.kind_name()
                ));
            };
            let items = a.try_borrow().map_err(|_| "array is in use".to_string())?;
            usize::try_from(*i)
                .ok()
                .and_then(|i| items.get(i))
                .ok_or_else(|| format!("index {i} out of range (length {})", items.len()))
        }
        Value::Map(m) => {
            let k = MapKey::from_value(key)
                .ok_or_else(|| format!("a {} cannot be a map key", key.kind_name()))?;
            let map = m.try_borrow().map_err(|_| "map is in use".to_string())?;
            map.get(&k)
                .cloned()
                .ok_or_else(|| format!("no key {}", summary(key)))
        }
        other => Err(format!("cannot index a {}", kind_of(other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::VariantDef;
    use glam::{Quat, Vec2, Vec3};

    fn vars(n: &str) -> Option<Value> {
        match n {
            "arr" => Some(Value::array(vec![Value::Int(10), Value::Int(20)])),
            "map" => Some(Value::map([(Value::str("bob"), Value::Float(1.5))])),
            "i" => Some(Value::Int(1)),
            "f" => Some(Value::Float(0.5)),
            "p" => Some(Value::Vec3(Vec3::new(1.0, 2.0, 3.0))),
            "q" => Some(Value::from(Quat::IDENTITY)),
            "v2" => Some(Value::Vec2(Vec2::new(3.0, 4.0))),
            "name" => Some(Value::str("héllo")),
            "other" => Some(Value::Entity(7)),
            "self" => Some(Value::Entity(3)),
            "ok" => Some(Value::Bool(true)),
            "flags" => Some(Value::Int(0x1F0)),
            "names" => Some(Value::array(vec![Value::str("a"), Value::str("b")])),
            "none" => Some(Value::array(Vec::new())),
            "floats" => Some(Value::array(vec![Value::Float(1.5)])),
            _ => None,
        }
    }

    fn host(v: &Value, name: &str) -> Option<Result<Value, String>> {
        match (v, name) {
            (Value::Entity(7), "name") => Some(Ok(Value::str("Ball"))),
            (Value::Entity(3), "name") => Some(Ok(Value::str("Pickup"))),
            (Value::Entity(_), "position") => Some(Ok(Value::Vec3(Vec3::new(0.0, 1.0, 0.0)))),
            (Value::Entity(99), _) => Some(Err("entity 99 was destroyed".into())),
            _ => None,
        }
    }

    fn ev(expr: &str) -> Result<Value, String> {
        eval(expr, &vars, &mut host)
    }

    #[test]
    fn host_properties_read_like_in_the_script() {
        assert_eq!(ev("other.name"), Ok(Value::str("Ball")));
        assert_eq!(ev("self.name"), Ok(Value::str("Pickup")));
        assert_eq!(ev("other.position.y"), Ok(Value::Float(1.0)));
        assert_eq!(ev("self.name + \"!\""), Ok(Value::str("Pickup!")));
        let e = ev("other.hp").unwrap_err();
        assert!(e.contains("has no property `hp`"), "{e}");
        // Without a host, properties are unknown members.
        let e = eval("other.name", &vars, &mut |_, _| None).unwrap_err();
        assert!(e.contains("no property"), "{e}");
    }

    #[test]
    fn operators_follow_the_language() {
        assert_eq!(ev("1 + 2 * 3"), Ok(Value::Int(7)));
        assert_eq!(ev("(1 + 2) * 3"), Ok(Value::Int(9)));
        assert_eq!(ev("7 / 2"), Ok(Value::Int(3)));
        assert_eq!(ev("-7 % 2"), Ok(Value::Int(-1)));
        assert_eq!(ev("i + f"), Ok(Value::Float(1.5)));
        assert_eq!(ev("1 << 4 | 1"), Ok(Value::Int(17)));
        assert_eq!(ev("arr[i] * 2 > 30"), Ok(Value::Bool(true)));
        assert_eq!(ev("i == 1.0"), Ok(Value::Bool(true)));
        assert_eq!(ev("name == \"héllo\" and ok"), Ok(Value::Bool(true)));
        assert_eq!(ev("not ok or i != 1"), Ok(Value::Bool(false)));
        // As in a script, `!`, `&&` and `||` are refused with the language's hint.
        assert!(ev("!ok").unwrap_err().contains("use `not`"));
        assert!(ev("ok || ok").unwrap_err().contains("use `or`"));
        assert_eq!(ev("p * 2"), Ok(Value::Vec3(Vec3::new(2.0, 4.0, 6.0))));
        assert_eq!(ev("2 * p - p"), Ok(Value::Vec3(Vec3::new(1.0, 2.0, 3.0))));
        assert_eq!(ev("q * p"), Ok(Value::Vec3(Vec3::new(1.0, 2.0, 3.0))));
        assert_eq!(ev("-v2"), Ok(Value::Vec2(Vec2::new(-3.0, -4.0))));
        assert_eq!(ev("1.5e1"), Ok(Value::Float(15.0)));
        assert_eq!(ev("9223372036854775807 + 1"), Ok(Value::Int(i64::MIN)));
        assert_eq!(ev("other == self"), Ok(Value::Bool(false)));
        // Short-circuit: the right side's error is never reached.
        assert_eq!(ev("i > 5 and arr[9] == 0"), Ok(Value::Bool(false)));
        assert!(ev("1 / 0").unwrap_err().contains("division by zero"));
        assert!(ev("1 < 2 < 3").unwrap_err().contains("chained"));
        assert!(ev("name + 1").unwrap_err().contains("cannot apply `+`"));
        assert!(ev("1 << 64").unwrap_err().contains("shift count"));
        assert!(ev("ok and 1").unwrap_err().contains("needs bools"));
        assert!(ev("p == 1").unwrap_err().contains("cannot apply `==`"));
    }

    #[test]
    fn pure_builtins_run_and_impure_calls_are_refused() {
        assert_eq!(ev("v2.length()"), Ok(Value::Float(5.0)));
        assert_eq!(ev("p.dot(p)"), Ok(Value::Float(14.0)));
        assert_eq!(ev("arr.len()"), Ok(Value::Int(2)));
        assert_eq!(ev("arr.contains(20)"), Ok(Value::Bool(true)));
        assert_eq!(ev("map.get(\"x\", 2.0)"), Ok(Value::Float(2.0)));
        assert_eq!(ev("map.has(\"bob\")"), Ok(Value::Bool(true)));
        assert_eq!(ev("name.to_upper()"), Ok(Value::str("HÉLLO")));
        assert_eq!(ev("math.sqrt(16)"), Ok(Value::Float(4.0)));
        assert_eq!(ev("math.max(i, 4)"), Ok(Value::Int(4)));
        assert_eq!(ev("math.pi"), Ok(Value::Float(std::f64::consts::PI)));
        assert_eq!(ev("vec3.up.y"), Ok(Value::Float(1.0)));
        assert_eq!(ev("vec3(1, 0, 0).x"), Ok(Value::Float(1.0)));
        assert_eq!(ev("str(i) + \"x\""), Ok(Value::str("1x")));
        assert_eq!(ev("int(2.9) + int(\"3\")"), Ok(Value::Int(5)));
        assert_eq!(ev("float(i)"), Ok(Value::Float(1.0)));
        assert!(ev("other.valid()").is_ok());
        for refused in [
            "arr.push(1)",
            "arr.pop()",
            "map.clear()",
            "math.random()",
            "other.has_tag(\"player\")",
            "spawn()",
            "world.find(\"x\")",
        ] {
            let e = ev(refused).unwrap_err();
            assert!(
                e.contains("watches read") || e.contains("no variable"),
                "{refused}: {e}"
            );
        }
        // Nothing was pushed.
        assert_eq!(ev("arr.len"), Ok(Value::Int(2)));
        assert!(ev("math.sqrt(\"x\")").unwrap_err().contains("expects"));
        assert!(ev("math.nope(1)").unwrap_err().contains("no function"));
        assert!(ev("math").unwrap_err().contains("is a module"));
    }

    #[test]
    fn host_errors_and_syntax_errors_are_reported() {
        let e = eval(
            "e.name",
            &|n| (n == "e").then_some(Value::Entity(99)),
            &mut host,
        )
        .unwrap_err();
        assert!(e.contains("destroyed") && e.contains("`e.name`"), "{e}");
        for bad in ["arr[", "arr)", "", "1 +", "@", "\"x", "a.", "f(1,", "1 2"] {
            assert!(ev(bad).is_err(), "{bad}");
        }
        let deep = format!("{}1{}", "(".repeat(40), ")".repeat(40));
        assert!(ev(&deep).unwrap_err().contains("deeply"));
        let negs = format!("{}1", "-".repeat(40));
        assert!(ev(&negs).unwrap_err().contains("deeply"));
    }

    fn enum_type(name: &str, variants: &[(&str, &[Type])]) -> Rc<EnumType> {
        Rc::new(EnumType::new(
            name.into(),
            "t.spk".into(),
            variants
                .iter()
                .map(|(n, f)| VariantDef {
                    name: (*n).into(),
                    fields: f.to_vec(),
                })
                .collect(),
        ))
    }

    #[test]
    fn literals_read_like_in_the_language() {
        assert_eq!(ev("flags & 0xFF"), Ok(Value::Int(0xF0)));
        assert_eq!(ev("0b101"), Ok(Value::Int(5)));
        assert_eq!(ev("1_000"), Ok(Value::Int(1000)));
        assert_eq!(ev(".5"), Ok(Value::Float(0.5)));
        assert_eq!(ev("1."), Ok(Value::Float(1.0)));
        assert_eq!(ev("2E+2"), Ok(Value::Float(200.0)));
        assert_eq!(ev("-9223372036854775808"), Ok(Value::Int(i64::MIN)));
        assert!(ev("9223372036854775808").unwrap_err().contains("too large"));
        assert_eq!(ev(r#""a\rb""#), Ok(Value::str("a\rb")));
        assert_eq!(ev(r#""\0""#), Ok(Value::str("\0")));
        assert_eq!(ev(r#""it\'s""#), Ok(Value::str("it's")));
        assert_eq!(ev(r#""\u{41}""#), Ok(Value::str("A")));
        assert!(ev(r#""\q""#).is_err());
        // Format strings, precision included.
        assert_eq!(ev(r#"f"x {flags} y""#), Ok(Value::str("x 496 y")));
        assert_eq!(
            ev(r#"f"{f:.2}|{i:.1}|{name}""#),
            Ok(Value::str("0.50|1.0|héllo"))
        );
        assert_eq!(ev(r#"f"{{{i + 1}}}""#), Ok(Value::str("{2}")));
        assert!(ev(r#"f"{name:.2}""#).unwrap_err().contains("precision"));
        assert!(
            ev(r#"f"{f:x}""#)
                .unwrap_err()
                .contains("format specification")
        );
        // Payload indices still read as members.
        let two = enum_type("P", &[("Two", &[Type::Int, Type::Int])]);
        let pair = |n: &str| (n == "pair").then(|| two.make(0, &[Value::Int(4), Value::Int(5)]));
        assert_eq!(eval("pair.1", &pair, &mut host), Ok(Value::Int(5)));
        assert_eq!(eval("pair.0 + pair.1", &pair, &mut host), Ok(Value::Int(9)));
    }

    #[test]
    fn array_methods_see_the_element_type() {
        assert_eq!(ev(r#"names.join(",")"#), Ok(Value::str("a,b")));
        assert_eq!(ev(r#"none.join(",")"#), Ok(Value::str("")));
        assert_eq!(ev("floats.contains(1.5)"), Ok(Value::Bool(true)));
        assert!(ev(r#"arr.join(",")"#).is_err(), "no join on [int]");
        assert!(
            ev(r#"arr.contains("x")"#)
                .unwrap_err()
                .contains("expects int")
        );
    }

    #[test]
    fn enums_and_purity_come_from_the_language() {
        let state = enum_type("State", &[("Idle", &[]), ("Hit", &[Type::Float])]);
        let s = state.make(0, &[]);
        let lookup = |n: &str| (n == "s").then(|| s.clone());
        let enums = [Rc::clone(&state)];
        let e = |x: &str| eval_in(x, &lookup, &mut host, &enums);
        assert_eq!(e("s == State.Idle"), Ok(Value::Bool(true)));
        assert_eq!(e("State.Hit(2) == State.Hit(2.0)"), Ok(Value::Bool(true)));
        assert_eq!(e("State.Hit(2).0"), Ok(Value::Float(2.0)));
        assert!(e("State.Nope").unwrap_err().contains("no variant"));
        assert!(e("State.Hit").unwrap_err().contains("holds values"));
        assert!(
            e(r#"State.Hit("x")"#)
                .unwrap_err()
                .contains("expects float")
        );
        assert!(e("State").unwrap_err().contains("is an enum"));
        // The compiler's list of impure builtins: `int("3")` (explicit
        // conversion) runs, the method form of a refused builtin does not.
        assert!(impure(Builtin::StrToInt) && impure(Builtin::ArrayPush));
        assert_eq!(ev(r#"int("3")"#), Ok(Value::Int(3)));
    }

    #[test]
    fn work_is_bounded() {
        // String building is metered, so a watch cannot allocate without
        // limit (each `+` doubles the string).
        let mut expr = "name".to_string();
        for _ in 0..30 {
            expr = format!("({expr} + {expr})");
            if watch_too_long(&expr) {
                break;
            }
        }
        // Too long or within budget: never a hang or a huge allocation.
        let _ = ev(&expr);
    }
}

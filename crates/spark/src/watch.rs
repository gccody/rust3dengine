//! Watch expressions: the debugger evaluates Spark expressions against a
//! paused call without running any code that could change the game.
//!
//! # What a watch can contain, and why not more
//!
//! Users type into the watch list what they would write in the script
//! (`other.name`, `enemies[i].hp * 2`, `pos.distance(target) < 3.0`), so
//! the evaluator follows the language's expression grammar and semantics
//! (precedence, int/float widening, wrapping int arithmetic, vector maths,
//! `and`/`or` short-circuiting). It is an interpreter of its own rather than
//! the compiler because a paused call must not be disturbed: compiling and
//! running a snippet would need registers on the VM's stack, which holds the
//! parked frames.
//!
//! A watch must never change state, so it refuses anything that could:
//! script functions and methods, host functions and methods
//! (`world.spawn()`, `e.apply_force()`), and the impure builtins (`push`,
//! `pop`, `math.random`, ...). Host **properties** (`other.name`,
//! `self.position`) are read through a callback the host provides, because
//! property getters only read (hosts that register getters with side
//! effects should not offer them to watches). Everything else the compiler
//! accepts in an expression works: literals, variables, `self`, fields,
//! vector components, indexing, `.len` (also without parentheses), the
//! operators, the pure builtin methods (`length()`, `dot()`, `contains()`,
//! `get()`, ...), the pure `math` / `vec2` / `vec3` / `quat` functions and
//! constants, and `int()` / `float()` / `str()` / `vec2()` / `vec3()` /
//! `quat()`. Types are checked as values are computed, so an error names
//! the value that did not fit instead of failing to compile.

use std::rc::Rc;

use crate::builtins::{self, Builtin, Sig};
use crate::debug::{MAX_WATCH_LEN, kind_of, summary, watch_too_long};
use crate::meter::Meter;
use crate::rng::Rng;
use crate::types::Type;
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
        meter: Meter::new(&config, 0),
        rng: Rng::new(0),
    };
    ev.eval(&node)
}

// ---------------------------------------------------------------- lexer

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    Punct(&'static str),
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    text: String,
    /// 1-based column (characters).
    col: usize,
}

/// Operators, longest first so `<=` is not read as `<`.
const PUNCT: &[&str] = &[
    "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "+", "-", "*", "/", "%", "<", ">", "(", ")",
    "[", "]", ".", ",", "&", "|", "^", "!",
];

fn lex(src: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(&(start, c)) = chars.get(i) {
        let col = i + 1;
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let end_of = |j: usize| chars.get(j).map_or(src.len(), |(b, _)| *b);
        if c.is_ascii_alphabetic() || c == '_' {
            let mut j = i;
            while chars
                .get(j)
                .is_some_and(|(_, c)| c.is_ascii_alphanumeric() || *c == '_')
            {
                j += 1;
            }
            let word = &src[start..end_of(j)];
            out.push(Token {
                tok: Tok::Ident(word.to_string()),
                text: word.to_string(),
                col,
            });
            i = j;
        } else if c.is_ascii_digit() {
            let mut j = i;
            // `pair.0.1` is two payload indices, not the float `0.1`.
            let after_dot = matches!(
                out.last(),
                Some(Token {
                    tok: Tok::Punct("."),
                    ..
                })
            );
            let mut float = after_dot;
            while let Some(&(_, d)) = chars.get(j) {
                let next_digit = chars.get(j + 1).is_some_and(|(_, n)| n.is_ascii_digit());
                if d.is_ascii_digit() || d == '_' {
                    j += 1;
                } else if d == '.' && !float && next_digit {
                    float = true;
                    j += 1;
                } else if (d == 'e' || d == 'E')
                    && (next_digit
                        || (chars
                            .get(j + 1)
                            .is_some_and(|(_, n)| *n == '-' || *n == '+')
                            && chars.get(j + 2).is_some_and(|(_, n)| n.is_ascii_digit())))
                {
                    float = true;
                    j += 2;
                } else {
                    break;
                }
            }
            let text = &src[start..end_of(j)];
            let clean: String = text.chars().filter(|c| *c != '_').collect();
            let tok = if float && !after_dot {
                Tok::Float(
                    clean
                        .parse()
                        .map_err(|_| format!("invalid number `{text}` at column {col}"))?,
                )
            } else {
                Tok::Int(
                    clean
                        .parse()
                        .map_err(|_| format!("invalid number `{text}` at column {col}"))?,
                )
            };
            out.push(Token {
                tok,
                text: text.to_string(),
                col,
            });
            i = j;
        } else if c == '"' {
            let mut s = String::new();
            let mut j = i + 1;
            loop {
                let Some(&(_, ch)) = chars.get(j) else {
                    return Err("unterminated string".to_string());
                };
                match ch {
                    '"' => break,
                    '\\' => {
                        s.push(match chars.get(j + 1).map(|(_, e)| *e) {
                            Some('n') => '\n',
                            Some('t') => '\t',
                            Some('"') => '"',
                            Some('\\') => '\\',
                            _ => return Err("invalid escape in string".to_string()),
                        });
                        j += 2;
                    }
                    other => {
                        s.push(other);
                        j += 1;
                    }
                }
            }
            out.push(Token {
                tok: Tok::Str(s),
                text: src[start..end_of(j + 1)].to_string(),
                col,
            });
            i = j + 1;
        } else {
            let rest = &src[start..];
            let Some(p) = PUNCT.iter().find(|p| rest.starts_with(**p)) else {
                return Err(format!("unexpected `{c}` at column {col}"));
            };
            out.push(Token {
                tok: Tok::Punct(p),
                text: (*p).to_string(),
                col,
            });
            i += p.chars().count();
        }
    }
    Ok(out)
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

    fn at_word(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(q)) if q == w)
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
        while self.at_word("or") || self.at_punct("||") {
            self.pos += 1;
            let r = self.and()?;
            l = Node::Binary(BinOp::Or, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and(&mut self) -> Result<Node, String> {
        let mut l = self.not()?;
        while self.at_word("and") || self.at_punct("&&") {
            self.pos += 1;
            let r = self.not()?;
            l = Node::Binary(BinOp::And, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn not(&mut self) -> Result<Node, String> {
        if self.at_word("not") || self.at_punct("!") {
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
            if self.at_punct(".") {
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
            Tok::Int(i) => Node::Lit(Value::Int(*i)),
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
            Tok::Punct(_) => {
                return Err(format!(
                    "expected a variable name at column {}, found `{}`",
                    t.col, t.text
                ));
            }
        })
    }
}

// ---------------------------------------------------------------- evaluator

struct Evaluator<'a, 'b> {
    lookup: &'a dyn Fn(&str) -> Option<Value>,
    property: &'a mut PropertyReader<'b>,
    meter: Meter,
    rng: Rng,
}

/// Modules of builtin functions and constants.
const MODULES: &[&str] = &["math", "vec2", "vec3", "quat"];

/// Builtins that change state or are not repeatable: never run by a watch.
fn impure(b: Builtin) -> bool {
    use Builtin as B;
    matches!(
        b,
        B::Random
            | B::RandomRangeInt
            | B::RandomRangeFloat
            | B::Seed
            | B::Assert
            | B::AssertMsg
            | B::ArrayPush
            | B::ArrayPop
            | B::ArrayClear
            | B::ArrayInsert
            | B::ArrayRemove
            | B::MapSet
            | B::MapRemove
            | B::MapClear
    )
}

/// The static type of a value as far as builtin resolution needs it (array
/// and map element types are not needed to pick a builtin).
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
        Value::Array(_) => Type::Array(Box::new(Type::Unit)),
        Value::Map(_) => Type::Map(Box::new((Type::Unit, Type::Unit))),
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
                } else {
                    format!("no variable named `{name}`")
                }
            }),
            Node::Member(recv, field) => {
                if let Node::Name(m) = &**recv
                    && (self.lookup)(m).is_none()
                    && MODULES.contains(&m.as_str())
                {
                    return self.module_call(m, field, &[], false);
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
        }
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
        let sig = builtins::method(&type_of(&r), name);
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
            // Element types of arrays and maps are not known here: the
            // builtin checks those itself.
            if matches!(ty, Type::Unit) {
                return Ok(v);
            }
            v.coerce_to(ty)
                .ok_or_else(|| format!("`{name}()` expects {ty}, not a {kind}"))
        })
        .collect()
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
                .and_then(|i| items.get(i).cloned())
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
    use glam::{Quat, Vec2, Vec3};

    fn vars(n: &str) -> Option<Value> {
        match n {
            "arr" => Some(Value::array(vec![Value::Int(10), Value::Int(20)])),
            "map" => Some(Value::map([(Value::str("bob"), Value::Float(1.5))])),
            "i" => Some(Value::Int(1)),
            "f" => Some(Value::Float(0.5)),
            "p" => Some(Value::Vec3(Vec3::new(1.0, 2.0, 3.0))),
            "q" => Some(Value::Quat(Quat::IDENTITY)),
            "v2" => Some(Value::Vec2(Vec2::new(3.0, 4.0))),
            "name" => Some(Value::str("héllo")),
            "other" => Some(Value::Entity(7)),
            "self" => Some(Value::Entity(3)),
            "ok" => Some(Value::Bool(true)),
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
        assert_eq!(ev("!ok || true"), Ok(Value::Bool(true)));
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

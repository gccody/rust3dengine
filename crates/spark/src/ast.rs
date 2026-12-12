//! Untyped abstract syntax tree produced by the [parser](crate::parser).
//!
//! Every node carries a [`Span`]. Expression nodes additionally record their
//! tree height, which the parser uses to bound nesting so that later
//! recursive passes can never overflow the Rust stack.

use crate::span::Span;

/// A whole source file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Program {
    /// Functions and variables (including `const`s) in source order.
    pub items: Vec<Item>,
    /// `import` declarations in source order.
    pub imports: Vec<ImportDecl>,
    /// `struct` and `enum` declarations in source order.
    pub types: Vec<TypeDecl>,
    /// `signal` declarations in source order.
    pub signals: Vec<SignalDecl>,
    /// `interface` declarations in source order.
    pub interfaces: Vec<InterfaceDecl>,
    /// `implements` declarations in source order.
    pub implements: Vec<ImplementsDecl>,
}

/// `interface Name { fn method(params) -> ret ... }`: functions a script
/// promises to have as `pub fn`s (see `implements`), so handles of the
/// interface reach any script that implements it.
#[derive(Clone, Debug, PartialEq)]
pub struct InterfaceDecl {
    /// Interface name.
    pub name: Ident,
    /// Required functions (bodies are not allowed).
    pub methods: Vec<InterfaceMethod>,
    /// Span of the whole declaration.
    pub span: Span,
}

/// One function of an [`InterfaceDecl`].
#[derive(Clone, Debug, PartialEq)]
pub struct InterfaceMethod {
    /// Function name.
    pub name: Ident,
    /// Parameters.
    pub params: Vec<Param>,
    /// Result type (`None`: nothing).
    pub ret: Option<TypeExpr>,
    /// Span of the signature.
    pub span: Span,
}

/// `implements Name` / `implements module.Name` in a script.
#[derive(Clone, Debug, PartialEq)]
pub struct ImplementsDecl {
    /// The interface (one name, or a module alias and a name).
    pub path: Vec<Ident>,
    /// Span of the whole declaration.
    pub span: Span,
}

impl Program {
    /// Removes the `test` blocks (code that is not being tested compiles
    /// without them).
    pub fn strip_tests(&mut self) {
        self.items.retain(|i| !matches!(i, Item::Fn(f) if f.test));
    }

    /// The `test` blocks: `(name as written, declaration)` in source order.
    pub fn tests(&self) -> impl Iterator<Item = (&str, &FnDecl)> {
        self.items.iter().filter_map(|i| match i {
            Item::Fn(f) if f.test => Some((test_name(&f.name.name), f)),
            _ => None,
        })
    }

    /// Is the file a *script* — something attached to entities, with
    /// per-instance state — rather than a module of shared functions,
    /// constants and types? A script declares a variable (`var`,
    /// `export var`, `pub var`), a `signal` or a `pub fn`. Importing a
    /// script gives the importer its handle type instead of its code.
    #[must_use]
    pub fn is_script(&self) -> bool {
        !self.signals.is_empty()
            || !self.implements.is_empty()
            || self.items.iter().any(|i| match i {
                Item::Fn(f) => f.public,
                Item::Global(g) => !g.constant && (g.mutable || g.export || g.public),
            })
    }
}

/// The name of a test as its author wrote it, from its function name
/// (`test "adds up"` gives `adds up`); other names are returned as they
/// are.
#[must_use]
pub fn test_name(function: &str) -> &str {
    function
        .strip_prefix("test \"")
        .and_then(|n| n.strip_suffix('"'))
        .unwrap_or(function)
}

/// The function name of the test called `name` (`test "name"`).
#[must_use]
pub fn test_function_name(name: &str) -> String {
    format!("test \"{name}\"")
}

/// `signal name(params)`: an event the script emits (`name.emit(...)`) and
/// other scripts connect functions to.
#[derive(Clone, Debug, PartialEq)]
pub struct SignalDecl {
    /// Signal name.
    pub name: Ident,
    /// Parameters passed to connected functions.
    pub params: Vec<Param>,
    /// Span of the whole declaration.
    pub span: Span,
}

/// A top-level function or variable.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// `fn name(params) -> ret { ... }`
    Fn(FnDecl),
    /// `[export] var|let name [: type] [= init]` or `const name = init`
    Global(GlobalDecl),
}

/// A top-level type declaration.
#[derive(Clone, Debug, PartialEq)]
pub enum TypeDecl {
    /// `struct Name { fields and methods }`
    Struct(StructDecl),
    /// `enum Name { variants and methods }`
    Enum(EnumDecl),
}

impl TypeDecl {
    /// The declared type name.
    #[must_use]
    pub fn name(&self) -> &Ident {
        match self {
            TypeDecl::Struct(s) => &s.name,
            TypeDecl::Enum(e) => &e.name,
        }
    }

    /// Span of the whole declaration.
    #[must_use]
    pub fn span(&self) -> Span {
        match self {
            TypeDecl::Struct(s) => s.span,
            TypeDecl::Enum(e) => e.span,
        }
    }

    /// The methods declared in the type's body.
    #[must_use]
    pub fn methods(&self) -> &[MethodDecl] {
        match self {
            TypeDecl::Struct(s) => &s.methods,
            TypeDecl::Enum(e) => &e.methods,
        }
    }
}

/// `import "scripts/util.spk" [as alias]`.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportDecl {
    /// The path as written.
    pub path: String,
    /// Span of the path literal.
    pub path_span: Span,
    /// Optional `as alias`.
    pub alias: Option<Ident>,
    /// Span of the whole declaration.
    pub span: Span,
}

/// A method declared inside a `struct` or `enum` body.
#[derive(Clone, Debug, PartialEq)]
pub struct MethodDecl {
    /// `mut fn`: the method may modify `this`.
    pub mutating: bool,
    /// The function (its implicit receiver `this` is not listed).
    pub func: FnDecl,
}

/// A field of a `struct` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldDecl {
    /// Field name.
    pub name: Ident,
    /// Field type.
    pub ty: TypeExpr,
    /// Optional default (a constant expression).
    pub default: Option<Expr>,
}

/// `struct Name { x: float = 0.0, y: float  fn len() -> float { ... } }`.
#[derive(Clone, Debug, PartialEq)]
pub struct StructDecl {
    /// Type name.
    pub name: Ident,
    /// Type parameters of a generic struct (`struct Stack<T>`); empty for
    /// ordinary structs.
    pub type_params: Vec<Ident>,
    /// Fields in declaration order.
    pub fields: Vec<FieldDecl>,
    /// Methods.
    pub methods: Vec<MethodDecl>,
    /// Span of the whole declaration.
    pub span: Span,
}

/// A variant of an `enum` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct VariantDecl {
    /// Variant name.
    pub name: Ident,
    /// Payload types (`Hit(int, vec3)`); empty for unit variants.
    pub fields: Vec<TypeExpr>,
    /// Span of the variant.
    pub span: Span,
}

/// `enum Name { A, B(int)  fn m() { ... } }`.
#[derive(Clone, Debug, PartialEq)]
pub struct EnumDecl {
    /// Type name.
    pub name: Ident,
    /// Variants in declaration order.
    pub variants: Vec<VariantDecl>,
    /// Methods.
    pub methods: Vec<MethodDecl>,
    /// Span of the whole declaration.
    pub span: Span,
}

/// An identifier with its location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ident {
    /// The identifier text.
    pub name: String,
    /// Where it appears.
    pub span: Span,
}

/// A type annotation as written in source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeExpr {
    /// The shape of the annotation.
    pub kind: TypeExprKind,
    /// Where it appears.
    pub span: Span,
}

/// Shape of a [`TypeExpr`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeExprKind {
    /// A named type such as `float`, `vec3` or a struct/enum name.
    Named(String),
    /// A type from an imported module: `util.Point`.
    Qualified(Box<(Ident, Ident)>),
    /// A generic struct with type arguments: `Stack<int>`,
    /// `util.Pair<str, float>` (`base` is `Named` or `Qualified`).
    Applied {
        /// The generic type's name.
        base: Box<TypeExpr>,
        /// The type arguments, at least one.
        args: Vec<TypeExpr>,
    },
    /// An array type `[T]`.
    Array(Box<TypeExpr>),
    /// A map type `{K: V}`.
    Map(Box<TypeExpr>, Box<TypeExpr>),
    /// A function type `fn(int, str) -> bool` (`ret` is `None` for
    /// functions returning nothing).
    Func {
        /// Parameter types.
        params: Vec<TypeExpr>,
        /// Result type.
        ret: Option<Box<TypeExpr>>,
    },
}

/// A function declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct FnDecl {
    /// `pub fn`: callable through the script's handle by other scripts
    /// (top-level functions of scripts only).
    pub public: bool,
    /// A `test "name" { ... }` block: a function without parameters that
    /// only the test runner calls. Its `name` is `test "name"` (spanning
    /// the string), which no code can call, and it is compiled only when
    /// tests are asked for (see `CompileOptions::tests`).
    pub test: bool,
    /// Function name.
    pub name: Ident,
    /// Type parameters of a generic function (`fn max<T>(a: T, b: T)`);
    /// empty for ordinary functions.
    pub type_params: Vec<Ident>,
    /// Parameters (types are mandatory).
    pub params: Vec<Param>,
    /// Declared return type; `None` means `unit`.
    pub ret: Option<TypeExpr>,
    /// Function body.
    pub body: Block,
    /// Span of the whole declaration.
    pub span: Span,
}

/// A function parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    /// Parameter name.
    pub name: Ident,
    /// Parameter type.
    pub ty: TypeExpr,
}

/// A global (per-instance) variable declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobalDecl {
    /// `export var` — visible to and editable by the host/editor.
    pub export: bool,
    /// `pub var` / `pub let` — readable (and, for `var`, writable) by other
    /// scripts through the script's handle. Exported variables are public
    /// too.
    pub public: bool,
    /// `var` (true) or `let`/`const` (false).
    pub mutable: bool,
    /// `const`: the initializer must be a compile-time constant.
    pub constant: bool,
    /// Variable name.
    pub name: Ident,
    /// Optional type annotation.
    pub ty: Option<TypeExpr>,
    /// Optional initializer.
    pub init: Option<Expr>,
    /// Span of the whole declaration.
    pub span: Span,
}

/// A `{ ... }` block.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Statements in order.
    pub stmts: Vec<Stmt>,
    /// Span from `{` to `}`.
    pub span: Span,
}

/// A statement.
#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    /// What kind of statement.
    pub kind: StmtKind,
    /// Where it appears.
    pub span: Span,
}

/// Compound/plain assignment operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AssignOp {
    /// `=`
    Assign,
    /// `+=`
    Add,
    /// `-=`
    Sub,
    /// `*=`
    Mul,
    /// `/=`
    Div,
    /// `%=`
    Rem,
    /// `&=`
    BitAnd,
    /// `|=`
    BitOr,
    /// `^=`
    BitXor,
    /// `<<=`
    Shl,
    /// `>>=`
    Shr,
}

impl AssignOp {
    /// The binary operator a compound assignment applies, if any.
    #[must_use]
    pub fn binary(self) -> Option<BinaryOp> {
        Some(match self {
            AssignOp::Assign => return None,
            AssignOp::Add => BinaryOp::Add,
            AssignOp::Sub => BinaryOp::Sub,
            AssignOp::Mul => BinaryOp::Mul,
            AssignOp::Div => BinaryOp::Div,
            AssignOp::Rem => BinaryOp::Rem,
            AssignOp::BitAnd => BinaryOp::BitAnd,
            AssignOp::BitOr => BinaryOp::BitOr,
            AssignOp::BitXor => BinaryOp::BitXor,
            AssignOp::Shl => BinaryOp::Shl,
            AssignOp::Shr => BinaryOp::Shr,
        })
    }

    /// Source spelling.
    #[must_use]
    pub fn symbol(self) -> &'static str {
        match self {
            AssignOp::Assign => "=",
            AssignOp::Add => "+=",
            AssignOp::Sub => "-=",
            AssignOp::Mul => "*=",
            AssignOp::Div => "/=",
            AssignOp::Rem => "%=",
            AssignOp::BitAnd => "&=",
            AssignOp::BitOr => "|=",
            AssignOp::BitXor => "^=",
            AssignOp::Shl => "<<=",
            AssignOp::Shr => ">>=",
        }
    }
}

/// The iterable part of a `for` loop.
#[derive(Clone, Debug, PartialEq)]
pub enum ForIter {
    /// `start..end` (exclusive integer range).
    Range(Expr, Expr),
    /// `start..end step k` (boxed: rare, and it keeps statements small).
    SteppedRange {
        /// First value.
        start: Box<Expr>,
        /// Exclusive bound.
        end: Box<Expr>,
        /// Increment (may be negative, must not be zero).
        step: Box<Expr>,
    },
    /// Iteration over the elements of an array or the entries of a map.
    Each(Expr),
}

/// A `match` pattern.
#[derive(Clone, Debug, PartialEq)]
pub struct Pattern {
    /// The shape of the pattern.
    pub kind: PatternKind,
    /// Where it appears.
    pub span: Span,
}

/// Shapes of [`Pattern`]s.
#[derive(Clone, Debug, PartialEq)]
pub enum PatternKind {
    /// `_` — matches anything.
    Wildcard,
    /// An integer literal (possibly negative).
    Int(i64),
    /// A string literal.
    Str(String),
    /// `true` / `false`.
    Bool(bool),
    /// An enum variant: `Idle`, `State.Idle`, `util.State.Hit(dmg, _)`.
    Variant {
        /// The (possibly qualified) variant name.
        path: Vec<Ident>,
        /// Payload bindings (`None` when written without parentheses).
        /// `_` ignores a payload value.
        bindings: Option<Vec<Ident>>,
    },
}

/// One arm of a `match` statement.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchArm {
    /// Alternatives (`A | B => ...`).
    pub patterns: Vec<Pattern>,
    /// The arm's body (single statements are wrapped in a block).
    pub body: Block,
    /// Span of the arm.
    pub span: Span,
}

/// Statement kinds.
#[derive(Clone, Debug, PartialEq)]
pub enum StmtKind {
    /// `let`/`var` local declaration.
    Let {
        /// `var` (true) or `let` (false).
        mutable: bool,
        /// Variable name.
        name: Ident,
        /// Optional annotation.
        ty: Option<TypeExpr>,
        /// Optional initializer.
        init: Option<Expr>,
    },
    /// `target op value`
    Assign {
        /// The place being assigned.
        target: Expr,
        /// Which assignment operator.
        op: AssignOp,
        /// Right-hand side.
        value: Expr,
    },
    /// An expression evaluated for its side effects.
    Expr(Expr),
    /// `if c { } else if c2 { } else { }` (flattened chain).
    If {
        /// `(condition, block)` for the `if` and every `else if`.
        branches: Vec<(Expr, Block)>,
        /// Final `else` block.
        else_block: Option<Block>,
    },
    /// `while cond { }`
    While {
        /// Loop condition.
        cond: Expr,
        /// Loop body.
        body: Block,
    },
    /// `for var in iter { }` / `for a, b in iter { }`
    For {
        /// Loop variable (the index for `for i, x in array`, the key for
        /// maps).
        var: Ident,
        /// Second loop variable: the element (arrays) or value (maps).
        second: Option<Box<Ident>>,
        /// What is iterated.
        iter: ForIter,
        /// Loop body.
        body: Block,
    },
    /// `match value { pattern => body ... }`
    Match {
        /// The value matched against.
        value: Expr,
        /// Arms in order.
        arms: Vec<MatchArm>,
    },
    /// `return [value]`
    Return(Option<Expr>),
    /// `break`
    Break,
    /// `continue`
    Continue,
    /// A nested block.
    Block(Block),
}

/// Unary operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    /// Arithmetic negation `-x`.
    Neg,
    /// Logical negation `not x`.
    Not,
}

/// Binary operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `and` (short-circuit)
    And,
    /// `or` (short-circuit)
    Or,
    /// `&` (bitwise and of `int`s)
    BitAnd,
    /// `|` (bitwise or of `int`s)
    BitOr,
    /// `^` (bitwise exclusive or of `int`s)
    BitXor,
    /// `<<` (shift left; the count must be in `0..=63`)
    Shl,
    /// `>>` (arithmetic shift right; the count must be in `0..=63`)
    Shr,
}

impl BinaryOp {
    /// Source spelling.
    #[must_use]
    pub fn symbol(self) -> &'static str {
        match self {
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Rem => "%",
            BinaryOp::Eq => "==",
            BinaryOp::Ne => "!=",
            BinaryOp::Lt => "<",
            BinaryOp::Le => "<=",
            BinaryOp::Gt => ">",
            BinaryOp::Ge => ">=",
            BinaryOp::And => "and",
            BinaryOp::Or => "or",
            BinaryOp::BitAnd => "&",
            BinaryOp::BitOr => "|",
            BinaryOp::BitXor => "^",
            BinaryOp::Shl => "<<",
            BinaryOp::Shr => ">>",
        }
    }

    /// Returns `true` for `== != < <= > >=`.
    #[must_use]
    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
        )
    }
}

/// An expression.
#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    /// What kind of expression.
    pub kind: ExprKind,
    /// Where it appears.
    pub span: Span,
    /// Height of the expression tree rooted here (leaves have height 1).
    pub height: u32,
}

impl Expr {
    /// Creates an expression node, computing its height from its children.
    #[must_use]
    pub fn new(kind: ExprKind, span: Span) -> Self {
        let child_height = match &kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_)
            | ExprKind::Ident(_)
            | ExprKind::SelfRef => 0,
            ExprKind::Lambda(l) => l.body_height,
            ExprKind::CallValue { callee, args } => callee.height.max(max_height(args)),
            ExprKind::Unary(_, e) => e.height,
            ExprKind::Binary(_, a, b) => a.height.max(b.height),
            ExprKind::Call { args, .. } | ExprKind::Array(args) => max_height(args),
            ExprKind::MethodCall { receiver, args, .. } => receiver.height.max(max_height(args)),
            ExprKind::Field { object, .. } => object.height,
            ExprKind::Index { object, index } => object.height.max(index.height),
            ExprKind::StructLit { fields, .. } => fields
                .iter()
                .filter_map(|(_, e)| e.as_ref().map(|e| e.height))
                .max()
                .unwrap_or(0),
            ExprKind::Map(entries) => entries
                .iter()
                .map(|(k, v)| k.height.max(v.height))
                .max()
                .unwrap_or(0),
            ExprKind::Format(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    FormatPart::Expr { expr, .. } => Some(expr.height),
                    FormatPart::Lit(_) => None,
                })
                .max()
                .unwrap_or(0),
        };
        Self {
            kind,
            span,
            height: child_height.saturating_add(1),
        }
    }
}

fn max_height(exprs: &[Expr]) -> u32 {
    exprs.iter().map(|e| e.height).max().unwrap_or(0)
}

/// Expression kinds.
#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    /// Integer literal (already range checked; may be `i64::MIN` when folded
    /// with a unary minus).
    Int(i64),
    /// Float literal.
    Float(f64),
    /// String literal.
    Str(String),
    /// `true` / `false`.
    Bool(bool),
    /// A bare name.
    Ident(String),
    /// `self`.
    SelfRef,
    /// `-x` / `not x`.
    Unary(UnaryOp, Box<Expr>),
    /// `a op b`.
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    /// `name(args)`.
    Call {
        /// Called function name.
        callee: Ident,
        /// Explicit type arguments of a generic function (`max<int>(a, b)`);
        /// usually empty (inferred from the arguments).
        type_args: Vec<TypeExpr>,
        /// Arguments.
        args: Vec<Expr>,
    },
    /// `receiver.method(args)`; also used for module calls like `math.sin(x)`.
    MethodCall {
        /// Receiver expression (or module name as an identifier).
        receiver: Box<Expr>,
        /// Method name.
        method: Ident,
        /// Explicit type arguments (`util.max<int>(a, b)`); usually empty.
        type_args: Vec<TypeExpr>,
        /// Arguments.
        args: Vec<Expr>,
    },
    /// `object.field`.
    Field {
        /// Object expression.
        object: Box<Expr>,
        /// Field name.
        field: Ident,
    },
    /// `object[index]`.
    Index {
        /// Array expression.
        object: Box<Expr>,
        /// Index expression.
        index: Box<Expr>,
    },
    /// `[a, b, c]`.
    Array(Vec<Expr>),
    /// `Point { x: 1.0, y }` / `util.Point { ... }`.
    StructLit {
        /// The (possibly qualified) type name.
        path: Vec<Ident>,
        /// Type arguments of a generic struct (`Stack<int> { ... }`); empty
        /// when there are none or they come from the expected type.
        type_args: Vec<TypeExpr>,
        /// Field initializers; `None` is the shorthand `Point { x }` that
        /// reads the variable `x`.
        fields: Vec<(Ident, Option<Expr>)>,
    },
    /// `{key: value, ...}`.
    Map(Vec<(Expr, Expr)>),
    /// `f"text {expr} {x:.2}"`.
    Format(Vec<FormatPart>),
    /// A lambda: `fn(x: int) -> int { return x * 2 }` or
    /// `fn(x) => x * 2`.
    Lambda(Box<Lambda>),
    /// A call of a function value that is not a plain name:
    /// `handlers[i](x)`, `make_adder(2)(3)`, `(f)(x)`.
    CallValue {
        /// The expression producing the function value.
        callee: Box<Expr>,
        /// Arguments.
        args: Vec<Expr>,
    },
}

/// A lambda expression (an anonymous function that captures the variables
/// it uses by value).
#[derive(Clone, Debug, PartialEq)]
pub struct Lambda {
    /// Parameters; a type may be left out where the lambda's function type
    /// is known from context (`list.sort_by(fn(a, b) => a < b)`).
    pub params: Vec<LambdaParam>,
    /// Declared return type (`-> T`).
    pub ret: Option<TypeExpr>,
    /// The body.
    pub body: LambdaBody,
    /// Span of the `fn` keyword.
    pub fn_span: Span,
    /// Height of the deepest expression in the body: the lambda counts as
    /// that deep, which keeps the nesting bound of the whole expression
    /// (see [`Expr::height`]) meaningful.
    pub body_height: u32,
}

/// A lambda parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct LambdaParam {
    /// Parameter name.
    pub name: Ident,
    /// Parameter type, if written.
    pub ty: Option<TypeExpr>,
}

/// The body of a [`Lambda`].
#[derive(Clone, Debug, PartialEq)]
pub enum LambdaBody {
    /// `{ statements }`.
    Block(Block),
    /// `=> expr`: returns the expression's value.
    Expr(Box<Expr>),
}

/// A piece of a format string.
#[derive(Clone, Debug, PartialEq)]
pub enum FormatPart {
    /// Literal text.
    Lit(String),
    /// An interpolated expression with an optional precision (`{x:.2}`).
    Expr {
        /// The expression.
        expr: Box<Expr>,
        /// Digits after the decimal point for floats and vectors.
        precision: Option<u8>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heights_are_computed_from_children() {
        let s = Span::default();
        let leaf = Expr::new(ExprKind::Int(1), s);
        assert_eq!(leaf.height, 1);
        let neg = Expr::new(ExprKind::Unary(UnaryOp::Neg, Box::new(leaf.clone())), s);
        assert_eq!(neg.height, 2);
        let bin = Expr::new(
            ExprKind::Binary(BinaryOp::Add, Box::new(neg), Box::new(leaf.clone())),
            s,
        );
        assert_eq!(bin.height, 3);
        let call = Expr::new(
            ExprKind::Call {
                callee: Ident {
                    name: "f".into(),
                    span: s,
                },
                type_args: Vec::new(),
                args: vec![bin, leaf],
            },
            s,
        );
        assert_eq!(call.height, 4);
    }

    #[test]
    fn assign_op_mapping() {
        assert_eq!(AssignOp::Assign.binary(), None);
        assert_eq!(AssignOp::Rem.binary(), Some(BinaryOp::Rem));
        assert_eq!(AssignOp::Div.symbol(), "/=");
        assert!(BinaryOp::Ge.is_comparison());
        assert!(!BinaryOp::And.is_comparison());
    }
}

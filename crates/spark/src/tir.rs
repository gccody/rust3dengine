//! Typed intermediate representation produced by the type checker and
//! consumed by code generation.
//!
//! In the TIR every name is resolved (locals to ids, globals/functions/host
//! bindings to indices), every implicit conversion is explicit
//! ([`TExprKind::IntToFloat`]) and every operator is specialized to its
//! operand types ([`BinOp`]), so code generation is a direct translation.

use crate::builtins::Builtin;
use crate::span::Span;
use crate::types::Type;
use crate::value::Value;

/// Index of a local variable within its function (dense, per function).
pub(crate) type LocalId = u32;

/// Type-specialized unary operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnOp {
    NegInt,
    NegFloat,
    NegVec2,
    NegVec3,
    Not,
}

/// Type-specialized binary operators (short-circuit `and`/`or` are separate
/// expression kinds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinOp {
    AddInt,
    SubInt,
    MulInt,
    DivInt,
    RemInt,
    AddFloat,
    SubFloat,
    MulFloat,
    DivFloat,
    RemFloat,
    LtInt,
    LeInt,
    GtInt,
    GeInt,
    EqInt,
    NeInt,
    LtFloat,
    LeFloat,
    GtFloat,
    GeFloat,
    EqFloat,
    NeFloat,
    /// Generic equality for bool/str/vectors/quat/entity.
    Eq,
    /// Generic inequality for bool/str/vectors/quat/entity.
    Ne,
    AddVec2,
    SubVec2,
    MulVec2,
    DivVec2,
    MulVec2Float,
    MulFloatVec2,
    DivVec2Float,
    AddVec3,
    SubVec3,
    MulVec3,
    DivVec3,
    MulVec3Float,
    MulFloatVec3,
    DivVec3Float,
    MulQuat,
    MulQuatVec3,
    Concat,
}

/// A typed expression.
#[derive(Clone, Debug)]
pub(crate) struct TExpr {
    pub(crate) kind: TExprKind,
    pub(crate) ty: Type,
    pub(crate) span: Span,
}

impl TExpr {
    pub(crate) fn error(span: Span) -> Self {
        Self {
            kind: TExprKind::Error,
            ty: Type::Unit,
            span,
        }
    }

    pub(crate) fn is_error(&self) -> bool {
        matches!(self.kind, TExprKind::Error)
    }
}

/// Typed expression kinds.
#[derive(Clone, Debug)]
pub(crate) enum TExprKind {
    /// A compile-time constant (scalars, strings, vectors, quaternions).
    Const(Value),
    Local(LocalId),
    Global(u32),
    SelfEntity,
    IntToFloat(Box<TExpr>),
    Unary(UnOp, Box<TExpr>),
    Binary(BinOp, Box<TExpr>, Box<TExpr>),
    And(Box<TExpr>, Box<TExpr>),
    Or(Box<TExpr>, Box<TExpr>),
    /// Script function call by function index.
    Call(u32, Vec<TExpr>),
    /// Host call by module import index (receiver first for methods).
    CallHost(u32, Vec<TExpr>),
    /// Builtin call (receiver first for methods).
    CallBuiltin(Builtin, Vec<TExpr>),
    Print(Vec<TExpr>),
    /// Component read (`v.x`).
    Comp(Box<TExpr>, u8),
    Index(Box<TExpr>, Box<TExpr>),
    Array(Vec<TExpr>),
    /// Placeholder for an expression that failed to type check.
    Error,
}

/// An assignable location.
#[derive(Clone, Debug)]
pub(crate) enum TPlace {
    Local(LocalId),
    Global(u32),
    Index {
        array: TExpr,
        index: TExpr,
    },
    /// Host property; `getter`/`setter` are module import indices.
    Prop {
        object: TExpr,
        getter: u32,
        setter: u32,
    },
    /// Component of a vector/quat stored in another place.
    Comp {
        inner: Box<TPlace>,
        comp: u8,
    },
}

/// A typed statement.
#[derive(Clone, Debug)]
pub(crate) enum TStmt {
    Let {
        local: LocalId,
        init: TExpr,
    },
    Assign {
        place: TPlace,
        value: TExpr,
        span: Span,
    },
    /// `place op= rhs`; `op` is already specialized and its result type
    /// equals the place type.
    Compound {
        place: TPlace,
        op: BinOp,
        rhs: TExpr,
        span: Span,
    },
    Expr(TExpr),
    If {
        branches: Vec<(TExpr, Vec<TStmt>)>,
        else_block: Option<Vec<TStmt>>,
    },
    While {
        cond: TExpr,
        body: Vec<TStmt>,
    },
    ForRange {
        var: LocalId,
        start: TExpr,
        end: TExpr,
        body: Vec<TStmt>,
    },
    ForEach {
        var: LocalId,
        array: TExpr,
        body: Vec<TStmt>,
        span: Span,
    },
    Return(Option<TExpr>, Span),
    Break(Span),
    Continue(Span),
    Block(Vec<TStmt>),
}

/// A typed function.
#[derive(Clone, Debug)]
pub(crate) struct TFunction {
    pub(crate) name: String,
    pub(crate) params: Vec<Type>,
    pub(crate) ret: Type,
    pub(crate) body: Vec<TStmt>,
    pub(crate) span: Span,
}

/// How a global gets its initial value.
#[derive(Clone, Debug)]
pub(crate) enum TGlobalInit {
    /// The type's default value.
    Default,
    /// A compile-time constant.
    Const(Value),
    /// An expression evaluated by `Instance::init_globals`.
    Expr(TExpr),
}

/// A typed global variable.
#[derive(Clone, Debug)]
pub(crate) struct TGlobal {
    pub(crate) name: String,
    pub(crate) ty: Type,
    pub(crate) mutable: bool,
    pub(crate) exported: bool,
    pub(crate) init: TGlobalInit,
}

/// Output of the type checker.
#[derive(Debug)]
pub(crate) struct TProgram {
    pub(crate) globals: Vec<TGlobal>,
    pub(crate) functions: Vec<TFunction>,
    /// Registry entry ids, indexed by module import index.
    pub(crate) imports: Vec<u32>,
    /// `(hook id, function index)` for every hook the script defines.
    pub(crate) hooks: Vec<(u32, u32)>,
}

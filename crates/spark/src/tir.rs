//! Typed intermediate representation produced by the type checker and
//! consumed by code generation.
//!
//! In the TIR every name is resolved (locals to ids, globals/functions/host
//! bindings to indices), every implicit conversion is explicit
//! ([`TExprKind::IntToFloat`]) and every operator is specialized to its
//! operand types ([`BinOp`]), so code generation is a direct translation.

use crate::builtins::Builtin;
use crate::span::Span;
use crate::types::{EnumType, StructType, Type};
use crate::value::Value;
use std::rc::Rc;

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
    BitAndInt,
    BitOrInt,
    BitXorInt,
    ShlInt,
    ShrInt,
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
    /// Struct construction: struct type index, field values in declaration
    /// order (omitted fields are already filled with their defaults).
    NewStruct(u32, Vec<TExpr>),
    /// Enum variant construction: constructor index, tag, payload values.
    NewVariant(u32, u32, Vec<TExpr>),
    /// Struct field read.
    Field(Box<TExpr>, u16),
    /// Map literal: `(key, value)` pairs.
    NewMap(Vec<(TExpr, TExpr)>),
    /// `map[key]` (faults if the key is missing).
    MapGet(Box<TExpr>, Box<TExpr>),
    /// Format string: every part has type `str`.
    Format(Vec<TExpr>),
    /// Call of a `mut fn` method: the receiver place is passed as the first
    /// argument and written back when the method returns.
    CallMut {
        func: u32,
        place: Box<TPlace>,
        args: Vec<TExpr>,
    },
    /// `target.send(message)`.
    Send(Box<TExpr>, Box<TExpr>),
    /// `broadcast(message)`.
    Broadcast(Box<TExpr>),
    /// A signal as the receiver of `emit`/`connect`/`disconnect`: an index
    /// into the checker's pending signal references. Consumed by the
    /// method call; never reaches code generation.
    SignalRef(u32),
    /// A function as the argument of `connect`: an index into the
    /// checker's pending function references (never reaches code
    /// generation).
    FnRef(u32),
    /// `wait(s)`, `wait_realtime(s)`, `wait_frames(n)`: suspends the
    /// coroutine ([`crate::bytecode::WaitKind`] code, operand).
    Wait(u8, Box<TExpr>),
    /// `wait_until(cond)`: re-evaluates `cond` once per frame until it
    /// holds.
    WaitUntil(Box<TExpr>),
    /// `wait_signal(sig)`: the emitting entity and the index of the
    /// signal in [`TProgram::wait_signals`].
    WaitSignal(Box<TExpr>, u32),
    /// `start(f, args...)`: function index and arguments.
    StartCo(u32, Vec<TExpr>),
    /// A coroutine handle operation ([`crate::bytecode::CoOp`] code) on
    /// the handle (`None` for `stop_coroutines()`).
    CoOp(u8, Option<Box<TExpr>>),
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
    /// Field of a struct stored in another place.
    Field {
        inner: Box<TPlace>,
        field: u16,
    },
    /// Entry of a map (`m[k] = v` inserts or replaces). Boxed so that
    /// `TPlace` (and every assignment statement) stays as small as before.
    MapEntry {
        map: Box<TExpr>,
        key: Box<TExpr>,
    },
}

impl TPlace {
    /// Returns `true` if the place is (a component or field of) a local
    /// variable. Such places are invisible to every other frame, which lets
    /// code generation move values out of them temporarily.
    pub(crate) fn is_local_rooted(&self) -> bool {
        match self {
            TPlace::Local(_) => true,
            TPlace::Comp { inner, .. } | TPlace::Field { inner, .. } => inner.is_local_rooted(),
            _ => false,
        }
    }
}

/// One arm of a `match` on an enum.
#[derive(Clone, Debug)]
pub(crate) struct TEnumArm {
    /// Variant tags this arm handles.
    pub(crate) tags: Vec<u32>,
    /// `(local, payload index)` bindings, per tag (parallel to `tags`).
    pub(crate) bindings: Vec<Vec<(LocalId, u16)>>,
    pub(crate) body: Vec<TStmt>,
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
        step: Option<Box<TExpr>>,
        body: Vec<TStmt>,
    },
    ForEach {
        var: LocalId,
        /// `for i, x in array`: the index variable.
        index: Option<LocalId>,
        array: TExpr,
        body: Vec<TStmt>,
        span: Span,
    },
    ForMap {
        key: LocalId,
        value: Option<LocalId>,
        map: TExpr,
        body: Vec<TStmt>,
        span: Span,
    },
    /// `match` on an enum value: a jump table over the variant tags.
    MatchEnum {
        value: TExpr,
        arms: Vec<TEnumArm>,
        default: Option<Vec<TStmt>>,
        variants: u32,
        span: Span,
    },
    /// `match` on an `int`, `str` or `bool`: a chain of comparisons.
    MatchValue {
        value: TExpr,
        arms: Vec<(Vec<Value>, Vec<TStmt>)>,
        default: Option<Vec<TStmt>>,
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
    /// Path of the source file declaring the function.
    pub(crate) path: Rc<str>,
    pub(crate) params: Vec<Type>,
    pub(crate) ret: Type,
    pub(crate) body: Vec<TStmt>,
    pub(crate) span: Span,
    /// A `mut fn` method: register 0 (`this`) survives the return so the
    /// caller can write it back.
    pub(crate) keep_receiver: bool,
    /// Name and (if known) type of every local, indexed by [`LocalId`]
    /// (parameters first). Debug information only.
    pub(crate) locals: Vec<(String, Option<Type>)>,
    /// The function waits or calls a function that does (set by the
    /// checker's suspension pass once every body is known).
    pub(crate) suspends: bool,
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
    /// The host asset type an exported variable was declared with
    /// (`export var enemy: prefab`).
    pub(crate) asset: Option<String>,
    pub(crate) init: TGlobalInit,
}

/// The script's message handler (`fn on_message(msg: T[, from: entity])`).
#[derive(Clone, Debug)]
pub(crate) struct TMessageHandler {
    pub(crate) func: u32,
    pub(crate) ty: Type,
    pub(crate) with_sender: bool,
}

/// Output of the type checker.
#[derive(Debug)]
pub(crate) struct TProgram {
    pub(crate) globals: Vec<TGlobal>,
    /// Every function of every module, indexed by function index.
    pub(crate) functions: Vec<TFunction>,
    /// Indices of the root script's top-level functions, in declaration
    /// order.
    pub(crate) root_functions: Vec<u32>,
    /// Registry entry ids (and, for generic functions, the type the call is
    /// instantiated at) or script-handle operations, indexed by module
    /// import index.
    pub(crate) imports: Vec<crate::check::ImportKey>,
    /// What other scripts see of the root script.
    pub(crate) interface: crate::interface::ScriptInterface,
    /// `(hook id, function index)` for every hook the script defines.
    pub(crate) hooks: Vec<(u32, u32)>,
    /// Struct types referenced by `NewStruct`, by index.
    pub(crate) struct_types: Vec<Rc<StructType>>,
    /// Enum variant constructors referenced by `NewVariant`, by index.
    pub(crate) variant_ctors: Vec<(Rc<EnumType>, u32)>,
    /// The message handlers (one per message type), in declaration order.
    pub(crate) message_handlers: Vec<TMessageHandler>,
    /// The root script's constants by name (sorted), for watch expressions:
    /// uses are inlined, so nothing else keeps them.
    pub(crate) consts: Vec<(String, Value)>,
    /// The root script's enum types by name (sorted), for watch
    /// expressions (`State.Idle`).
    pub(crate) enums: Vec<Rc<EnumType>>,
    /// The root script's own (non-generic) struct types by name (sorted),
    /// for hosts that build values of them (data files).
    pub(crate) structs: Vec<Rc<StructType>>,
    /// Signals awaited by `wait_signal`: `(script path, signal name)`.
    pub(crate) wait_signals: Vec<(Rc<str>, Rc<str>)>,
    /// String constants the root script passes where a host function
    /// expects a name (see [`crate::host::HostRegistry::name_arg`]).
    pub(crate) named_literals: Vec<crate::host::NamedLiteral>,
}

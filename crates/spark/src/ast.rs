//! Untyped abstract syntax tree produced by the [parser](crate::parser).
//!
//! Every node carries a [`Span`]. Expression nodes additionally record their
//! tree height, which the parser uses to bound nesting so that later
//! recursive passes can never overflow the Rust stack.

use crate::span::Span;

/// A whole source file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Program {
    /// Top-level items in source order.
    pub items: Vec<Item>,
}

/// A top-level item.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// `fn name(params) -> ret { ... }`
    Fn(FnDecl),
    /// `[export] var|let name [: type] [= init]`
    Global(GlobalDecl),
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
    /// A named type such as `float` or `vec3`.
    Named(String),
    /// An array type `[T]`.
    Array(Box<TypeExpr>),
}

/// A function declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct FnDecl {
    /// Function name.
    pub name: Ident,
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
    /// `var` (true) or `let` (false).
    pub mutable: bool,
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
        }
    }
}

/// The iterable part of a `for` loop.
#[derive(Clone, Debug, PartialEq)]
pub enum ForIter {
    /// `start..end` (exclusive integer range).
    Range(Expr, Expr),
    /// Iteration over the elements of an array.
    Each(Expr),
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
    /// `for var in iter { }`
    For {
        /// Loop variable.
        var: Ident,
        /// What is iterated.
        iter: ForIter,
        /// Loop body.
        body: Block,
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
            ExprKind::Unary(_, e) => e.height,
            ExprKind::Binary(_, a, b) => a.height.max(b.height),
            ExprKind::Call { args, .. } | ExprKind::Array(args) => max_height(args),
            ExprKind::MethodCall { receiver, args, .. } => receiver.height.max(max_height(args)),
            ExprKind::Field { object, .. } => object.height,
            ExprKind::Index { object, index } => object.height.max(index.height),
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
        /// Arguments.
        args: Vec<Expr>,
    },
    /// `receiver.method(args)`; also used for module calls like `math.sin(x)`.
    MethodCall {
        /// Receiver expression (or module name as an identifier).
        receiver: Box<Expr>,
        /// Method name.
        method: Ident,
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

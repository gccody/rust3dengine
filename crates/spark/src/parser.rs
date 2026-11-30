//! Recursive-descent parser producing an [`ast::Program`](crate::ast::Program).
//!
//! The parser recovers from errors at statement and item boundaries so that a
//! single run reports as many problems as possible. Nesting of blocks and
//! expressions is bounded by [`MAX_NESTING`], which guarantees that every
//! later recursive pass (type checking, code generation) has bounded stack
//! usage regardless of the input.

use crate::ast::{
    AssignOp, BinaryOp, Block, Expr, ExprKind, FnDecl, ForIter, GlobalDecl, Ident, Item, Param,
    Program, Stmt, StmtKind, TypeExpr, TypeExprKind, UnaryOp,
};
use crate::diagnostic::Diagnostic;
use crate::lexer::{Token, TokenKind, tokenize};
use crate::span::Span;

/// Maximum nesting depth of blocks/expressions and maximum expression tree
/// height accepted by the parser.
pub const MAX_NESTING: u32 = 128;

/// Lexes and parses `source`.
///
/// Returns the (possibly partial) program and all lexical and syntactic
/// diagnostics. The program is only meaningful if no error was reported.
#[must_use]
pub fn parse(source: &str) -> (Program, Vec<Diagnostic>) {
    let (tokens, mut diags) = tokenize(source);
    let (program, parse_diags) = parse_tokens(&tokens);
    diags.extend(parse_diags);
    (program, diags)
}

/// Parses an already tokenized source. `tokens` must end with
/// [`TokenKind::Eof`] (as produced by [`tokenize`]); a missing terminator is
/// tolerated.
#[must_use]
pub fn parse_tokens(tokens: &[Token]) -> (Program, Vec<Diagnostic>) {
    let eof = Token {
        kind: TokenKind::Eof,
        span: tokens.last().map(|t| t.span).unwrap_or_default(),
    };
    let mut parser = Parser {
        toks: tokens,
        eof,
        pos: 0,
        diags: Vec::new(),
        depth: 0,
    };
    let program = parser.program();
    (program, parser.diags)
}

/// Marker for "an error was reported; unwind to the nearest recovery point".
#[derive(Debug)]
struct Abort;

type PResult<T> = Result<T, Abort>;

struct Parser<'t> {
    toks: &'t [Token],
    eof: Token,
    pos: usize,
    diags: Vec<Diagnostic>,
    depth: u32,
}

impl Parser<'_> {
    // ----------------------------------------------------------------------
    // Token helpers
    // ----------------------------------------------------------------------

    fn tok(&self) -> &Token {
        self.toks.get(self.pos).unwrap_or(&self.eof)
    }

    fn peek(&self) -> &TokenKind {
        &self.tok().kind
    }

    fn peek_nth(&self, n: usize) -> &TokenKind {
        &self.toks.get(self.pos + n).unwrap_or(&self.eof).kind
    }

    fn span(&self) -> Span {
        self.tok().span
    }

    fn prev_span(&self) -> Span {
        if self.pos == 0 {
            return self.span();
        }
        self.toks
            .get(self.pos - 1)
            .map_or_else(|| self.span(), |t| t.span)
    }

    fn bump(&mut self) -> Span {
        let span = self.span();
        if self.pos < self.toks.len() && self.tok().kind != TokenKind::Eof {
            self.pos += 1;
        }
        span
    }

    fn at(&self, kind: &TokenKind) -> bool {
        self.peek() == kind
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn error(&mut self, message: impl Into<String>, span: Span) {
        self.push_diag(Diagnostic::error(message, span));
    }

    /// Records a diagnostic, ignoring it once more than
    /// [`MAX_DIAGNOSTICS`](crate::MAX_DIAGNOSTICS) have been collected.
    fn push_diag(&mut self, d: Diagnostic) {
        if self.diags.len() <= crate::MAX_DIAGNOSTICS {
            self.diags.push(d);
        }
    }

    fn expect(&mut self, kind: &TokenKind) -> PResult<Span> {
        if self.at(kind) {
            return Ok(self.bump());
        }
        let found = self.peek().describe();
        let span = self.span();
        self.error(format!("expected {}, found {found}", kind.describe()), span);
        Err(Abort)
    }

    fn expect_ident(&mut self, what: &str) -> PResult<Ident> {
        if let TokenKind::Ident(name) = self.peek() {
            let name = name.clone();
            let span = self.bump();
            return Ok(Ident { name, span });
        }
        let found = self.peek().describe();
        let span = self.span();
        let hint = if TokenKind::keyword(self.peek().symbol()).is_some() {
            " (keywords cannot be used as names)"
        } else {
            ""
        };
        self.error(format!("expected {what}, found {found}{hint}"), span);
        Err(Abort)
    }

    fn skip_newlines(&mut self) {
        while self.at(&TokenKind::Newline) {
            self.bump();
        }
    }

    fn skip_terminators(&mut self) {
        while matches!(self.peek(), TokenKind::Newline | TokenKind::Semi) {
            self.bump();
        }
    }

    fn at_terminator(&self) -> bool {
        matches!(
            self.peek(),
            TokenKind::Newline | TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof
        )
    }

    fn expect_terminator(&mut self) -> PResult<()> {
        match self.peek() {
            TokenKind::Newline | TokenKind::Semi => {
                self.bump();
                Ok(())
            }
            TokenKind::RBrace | TokenKind::Eof => Ok(()),
            other => {
                let msg = format!(
                    "expected newline or `;` after statement, found {}",
                    other.describe()
                );
                let span = self.span();
                self.error(msg, span);
                Err(Abort)
            }
        }
    }

    fn enter(&mut self) -> PResult<()> {
        if self.depth >= MAX_NESTING {
            let span = self.span();
            self.error(
                format!("code is nested too deeply (the limit is {MAX_NESTING} levels)"),
                span,
            );
            return Err(Abort);
        }
        self.depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn mk(&mut self, kind: ExprKind, span: Span) -> PResult<Expr> {
        let e = Expr::new(kind, span);
        if e.height > MAX_NESTING {
            self.error(
                format!("expression is too complex (nesting limit of {MAX_NESTING} exceeded)"),
                span,
            );
            return Err(Abort);
        }
        Ok(e)
    }

    // ----------------------------------------------------------------------
    // Recovery
    // ----------------------------------------------------------------------

    /// Skips to the next plausible top-level item.
    fn sync_item(&mut self) {
        let start = self.pos;
        let mut depth = 0u32;
        loop {
            let kind = self.peek();
            if *kind == TokenKind::Eof {
                return;
            }
            let item_start = matches!(
                kind,
                TokenKind::Fn | TokenKind::Export | TokenKind::Var | TokenKind::Let
            );
            if depth == 0 && self.pos > start && item_start {
                let prev = self.toks.get(self.pos - 1).map(|t| &t.kind);
                if matches!(
                    prev,
                    Some(TokenKind::Newline | TokenKind::Semi | TokenKind::RBrace)
                ) {
                    return;
                }
            }
            match kind {
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.bump();
        }
    }

    /// Skips to the end of the current statement.
    fn sync_stmt(&mut self) {
        let mut depth = 0u32;
        loop {
            match self.peek() {
                TokenKind::Eof => return,
                TokenKind::Newline | TokenKind::Semi if depth == 0 => {
                    self.bump();
                    return;
                }
                TokenKind::RBrace if depth == 0 => return,
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => depth -= 1,
                _ => {}
            }
            self.bump();
        }
    }

    // ----------------------------------------------------------------------
    // Items
    // ----------------------------------------------------------------------

    fn program(&mut self) -> Program {
        let mut items = Vec::new();
        loop {
            self.skip_terminators();
            match self.peek() {
                TokenKind::Eof => break,
                TokenKind::Fn => match self.fn_decl() {
                    Ok(f) => items.push(Item::Fn(f)),
                    Err(Abort) => self.sync_item(),
                },
                TokenKind::Export | TokenKind::Var | TokenKind::Let => match self.global_decl() {
                    Ok(g) => items.push(Item::Global(g)),
                    Err(Abort) => self.sync_item(),
                },
                other => {
                    let msg = format!(
                        "expected `fn`, `var`, `let` or `export` at top level, found {}",
                        other.describe()
                    );
                    let span = self.span();
                    self.error(msg, span);
                    self.sync_item();
                }
            }
        }
        Program { items }
    }

    fn fn_decl(&mut self) -> PResult<FnDecl> {
        let start = self.expect(&TokenKind::Fn)?;
        let name = self.expect_ident("function name")?;
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        loop {
            if self.eat(&TokenKind::RParen) {
                break;
            }
            let pname = self.expect_ident("parameter name")?;
            if !self.at(&TokenKind::Colon) {
                let span = self.span();
                self.error(
                    format!("parameter `{}` needs a type annotation", pname.name),
                    span,
                );
                return Err(Abort);
            }
            self.bump();
            let ty = self.type_expr()?;
            params.push(Param { name: pname, ty });
            if !self.eat(&TokenKind::Comma) {
                self.expect(&TokenKind::RParen)?;
                break;
            }
        }
        let ret = if self.eat(&TokenKind::Arrow) {
            Some(self.type_expr()?)
        } else {
            None
        };
        self.skip_newlines();
        let body = self.block()?;
        let span = start.to(body.span);
        Ok(FnDecl {
            name,
            params,
            ret,
            body,
            span,
        })
    }

    fn type_expr(&mut self) -> PResult<TypeExpr> {
        match self.peek().clone() {
            TokenKind::Ident(name) => {
                let span = self.bump();
                Ok(TypeExpr {
                    kind: TypeExprKind::Named(name),
                    span,
                })
            }
            TokenKind::LBracket => {
                let open = self.bump();
                self.enter()?;
                let inner = self.type_expr();
                self.leave();
                let inner = inner?;
                let close = self.expect(&TokenKind::RBracket)?;
                Ok(TypeExpr {
                    kind: TypeExprKind::Array(Box::new(inner)),
                    span: open.to(close),
                })
            }
            other => {
                let span = self.span();
                self.error(format!("expected a type, found {}", other.describe()), span);
                Err(Abort)
            }
        }
    }

    fn global_decl(&mut self) -> PResult<GlobalDecl> {
        let start = self.span();
        let export = self.eat(&TokenKind::Export);
        let mutable = match self.peek() {
            TokenKind::Var => {
                self.bump();
                true
            }
            TokenKind::Let => {
                let span = self.bump();
                if export {
                    self.error(
                        "exported variables must be declared with `var`, not `let`",
                        span,
                    );
                }
                false
            }
            other => {
                let msg = format!("expected `var` after `export`, found {}", other.describe());
                let span = self.span();
                self.error(msg, span);
                return Err(Abort);
            }
        };
        let (name, ty, init) = self.binding_tail()?;
        let span = start.to(self.prev_span());
        self.expect_terminator()?;
        Ok(GlobalDecl {
            export,
            mutable,
            name,
            ty,
            init,
            span,
        })
    }

    /// Parses `name [: type] [= expr]` shared by globals and locals.
    fn binding_tail(&mut self) -> PResult<(Ident, Option<TypeExpr>, Option<Expr>)> {
        let name = self.expect_ident("variable name")?;
        let ty = if self.eat(&TokenKind::Colon) {
            Some(self.type_expr()?)
        } else {
            None
        };
        let init = if self.eat(&TokenKind::Assign) {
            self.skip_newlines();
            Some(self.expr()?)
        } else {
            None
        };
        Ok((name, ty, init))
    }

    // ----------------------------------------------------------------------
    // Statements
    // ----------------------------------------------------------------------

    fn block(&mut self) -> PResult<Block> {
        let open = self.expect(&TokenKind::LBrace)?;
        self.enter()?;
        let mut stmts = Vec::new();
        let close;
        loop {
            self.skip_terminators();
            match self.peek() {
                TokenKind::RBrace => {
                    close = self.bump();
                    break;
                }
                TokenKind::Eof => {
                    self.error("unclosed `{`", open);
                    close = self.span();
                    break;
                }
                _ => match self.stmt() {
                    Ok(s) => stmts.push(s),
                    Err(Abort) => self.sync_stmt(),
                },
            }
        }
        self.leave();
        Ok(Block {
            stmts,
            span: open.to(close),
        })
    }

    fn stmt(&mut self) -> PResult<Stmt> {
        let start = self.span();
        let kind = match self.peek() {
            TokenKind::Let | TokenKind::Var => {
                let mutable = self.at(&TokenKind::Var);
                self.bump();
                let (name, ty, init) = self.binding_tail()?;
                let span = start.to(self.prev_span());
                self.expect_terminator()?;
                return Ok(Stmt {
                    kind: StmtKind::Let {
                        mutable,
                        name,
                        ty,
                        init,
                    },
                    span,
                });
            }
            TokenKind::Export => {
                self.error("`export` is only allowed on top-level variables", start);
                return Err(Abort);
            }
            TokenKind::Fn => {
                self.error(
                    "nested functions are not supported; declare functions at the top level",
                    start,
                );
                return Err(Abort);
            }
            TokenKind::If => return self.if_stmt(),
            TokenKind::While => {
                self.bump();
                let cond = self.expr()?;
                self.skip_newlines();
                let body = self.block()?;
                let span = start.to(body.span);
                return Ok(Stmt {
                    kind: StmtKind::While { cond, body },
                    span,
                });
            }
            TokenKind::For => return self.for_stmt(),
            TokenKind::LBrace => {
                let block = self.block()?;
                let span = block.span;
                return Ok(Stmt {
                    kind: StmtKind::Block(block),
                    span,
                });
            }
            TokenKind::Return => {
                self.bump();
                let value = if self.at_terminator() {
                    None
                } else {
                    Some(self.expr()?)
                };
                StmtKind::Return(value)
            }
            TokenKind::Break => {
                self.bump();
                StmtKind::Break
            }
            TokenKind::Continue => {
                self.bump();
                StmtKind::Continue
            }
            _ => {
                let target = self.expr()?;
                let op = match self.peek() {
                    TokenKind::Assign => Some(AssignOp::Assign),
                    TokenKind::PlusAssign => Some(AssignOp::Add),
                    TokenKind::MinusAssign => Some(AssignOp::Sub),
                    TokenKind::StarAssign => Some(AssignOp::Mul),
                    TokenKind::SlashAssign => Some(AssignOp::Div),
                    TokenKind::PercentAssign => Some(AssignOp::Rem),
                    _ => None,
                };
                match op {
                    Some(op) => {
                        self.bump();
                        self.skip_newlines();
                        let value = self.expr()?;
                        StmtKind::Assign { target, op, value }
                    }
                    None => StmtKind::Expr(target),
                }
            }
        };
        let span = start.to(self.prev_span());
        self.expect_terminator()?;
        Ok(Stmt { kind, span })
    }

    fn if_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect(&TokenKind::If)?;
        let mut branches = Vec::new();
        let cond = self.expr()?;
        self.skip_newlines();
        let block = self.block()?;
        let mut end = block.span;
        branches.push((cond, block));
        let mut else_block = None;
        loop {
            let save = self.pos;
            self.skip_newlines();
            if !self.eat(&TokenKind::Else) {
                self.pos = save;
                break;
            }
            self.skip_newlines();
            if self.eat(&TokenKind::If) {
                let cond = self.expr()?;
                self.skip_newlines();
                let block = self.block()?;
                end = block.span;
                branches.push((cond, block));
            } else {
                let block = self.block()?;
                end = block.span;
                else_block = Some(block);
                break;
            }
        }
        Ok(Stmt {
            kind: StmtKind::If {
                branches,
                else_block,
            },
            span: start.to(end),
        })
    }

    fn for_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect(&TokenKind::For)?;
        let var = self.expect_ident("loop variable name")?;
        self.expect(&TokenKind::In)?;
        let first = self.expr()?;
        let iter = if self.eat(&TokenKind::DotDot) {
            ForIter::Range(first, self.expr()?)
        } else {
            ForIter::Each(first)
        };
        self.skip_newlines();
        let body = self.block()?;
        let span = start.to(body.span);
        Ok(Stmt {
            kind: StmtKind::For { var, iter, body },
            span,
        })
    }

    // ----------------------------------------------------------------------
    // Expressions
    // ----------------------------------------------------------------------

    fn expr(&mut self) -> PResult<Expr> {
        self.enter()?;
        let result = self.or_expr();
        self.leave();
        result
    }

    fn binary(&mut self, op: BinaryOp, lhs: Expr, rhs: Expr) -> PResult<Expr> {
        let span = lhs.span.to(rhs.span);
        self.mk(ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)), span)
    }

    fn or_expr(&mut self) -> PResult<Expr> {
        let mut lhs = self.and_expr()?;
        while self.eat(&TokenKind::Or) {
            self.skip_newlines();
            let rhs = self.and_expr()?;
            lhs = self.binary(BinaryOp::Or, lhs, rhs)?;
        }
        Ok(lhs)
    }

    fn and_expr(&mut self) -> PResult<Expr> {
        let mut lhs = self.not_expr()?;
        while self.eat(&TokenKind::And) {
            self.skip_newlines();
            let rhs = self.not_expr()?;
            lhs = self.binary(BinaryOp::And, lhs, rhs)?;
        }
        Ok(lhs)
    }

    fn not_expr(&mut self) -> PResult<Expr> {
        if self.at(&TokenKind::Not) {
            let start = self.bump();
            self.enter()?;
            let operand = self.not_expr();
            self.leave();
            let operand = operand?;
            let span = start.to(operand.span);
            return self.mk(ExprKind::Unary(UnaryOp::Not, Box::new(operand)), span);
        }
        self.cmp_expr()
    }

    fn cmp_op(&self) -> Option<BinaryOp> {
        Some(match self.peek() {
            TokenKind::EqEq => BinaryOp::Eq,
            TokenKind::NotEq => BinaryOp::Ne,
            TokenKind::Lt => BinaryOp::Lt,
            TokenKind::Le => BinaryOp::Le,
            TokenKind::Gt => BinaryOp::Gt,
            TokenKind::Ge => BinaryOp::Ge,
            _ => return None,
        })
    }

    fn cmp_expr(&mut self) -> PResult<Expr> {
        let lhs = self.add_expr()?;
        let Some(op) = self.cmp_op() else {
            return Ok(lhs);
        };
        self.bump();
        self.skip_newlines();
        let rhs = self.add_expr()?;
        let e = self.binary(op, lhs, rhs)?;
        if self.cmp_op().is_some() {
            let span = self.span();
            self.push_diag(
                Diagnostic::error("comparison operators cannot be chained", span)
                    .with_note("use `and` to combine comparisons, e.g. `a < b and b < c`"),
            );
            return Err(Abort);
        }
        Ok(e)
    }

    fn add_expr(&mut self) -> PResult<Expr> {
        let mut lhs = self.mul_expr()?;
        loop {
            let op = match self.peek() {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => return Ok(lhs),
            };
            self.bump();
            self.skip_newlines();
            let rhs = self.mul_expr()?;
            lhs = self.binary(op, lhs, rhs)?;
        }
    }

    fn mul_expr(&mut self) -> PResult<Expr> {
        let mut lhs = self.unary_expr()?;
        loop {
            let op = match self.peek() {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Rem,
                _ => return Ok(lhs),
            };
            self.bump();
            self.skip_newlines();
            let rhs = self.unary_expr()?;
            lhs = self.binary(op, lhs, rhs)?;
        }
    }

    fn unary_expr(&mut self) -> PResult<Expr> {
        if !self.at(&TokenKind::Minus) {
            return self.postfix_expr();
        }
        let start = self.bump();
        // Fold `-<int literal>` so that `-9223372036854775808` is representable.
        if let TokenKind::Int(v) = *self.peek() {
            let followed_by_postfix = matches!(
                self.peek_nth(1),
                TokenKind::Dot | TokenKind::LBracket | TokenKind::LParen
            );
            if !followed_by_postfix {
                let lit = self.bump();
                let span = start.to(lit);
                let value = match i64::try_from(-i128::from(v)) {
                    Ok(value) => value,
                    Err(_) => {
                        self.error("integer literal is too large", span);
                        0
                    }
                };
                return self.mk(ExprKind::Int(value), span);
            }
        }
        self.enter()?;
        let operand = self.unary_expr();
        self.leave();
        let operand = operand?;
        let span = start.to(operand.span);
        self.mk(ExprKind::Unary(UnaryOp::Neg, Box::new(operand)), span)
    }

    fn postfix_expr(&mut self) -> PResult<Expr> {
        let mut e = self.primary_expr()?;
        loop {
            match self.peek() {
                TokenKind::Dot => {
                    self.bump();
                    let name = self.expect_ident("field or method name after `.`")?;
                    if self.at(&TokenKind::LParen) {
                        let (args, close) = self.call_args()?;
                        let span = e.span.to(close);
                        e = self.mk(
                            ExprKind::MethodCall {
                                receiver: Box::new(e),
                                method: name,
                                args,
                            },
                            span,
                        )?;
                    } else {
                        let span = e.span.to(name.span);
                        e = self.mk(
                            ExprKind::Field {
                                object: Box::new(e),
                                field: name,
                            },
                            span,
                        )?;
                    }
                }
                TokenKind::LBracket => {
                    self.bump();
                    let index = self.expr()?;
                    let close = self.expect(&TokenKind::RBracket)?;
                    let span = e.span.to(close);
                    e = self.mk(
                        ExprKind::Index {
                            object: Box::new(e),
                            index: Box::new(index),
                        },
                        span,
                    )?;
                }
                TokenKind::LParen => {
                    let span = self.span();
                    self.error(
                        "only named functions can be called (e.g. `f(x)` or `v.method(x)`)",
                        span,
                    );
                    return Err(Abort);
                }
                _ => return Ok(e),
            }
        }
    }

    fn call_args(&mut self) -> PResult<(Vec<Expr>, Span)> {
        self.expect(&TokenKind::LParen)?;
        let mut args = Vec::new();
        loop {
            if self.at(&TokenKind::RParen) {
                return Ok((args, self.bump()));
            }
            args.push(self.expr()?);
            if !self.eat(&TokenKind::Comma) {
                let close = self.expect(&TokenKind::RParen)?;
                return Ok((args, close));
            }
        }
    }

    fn primary_expr(&mut self) -> PResult<Expr> {
        let span = self.span();
        match self.peek().clone() {
            TokenKind::Int(v) => {
                self.bump();
                let value = match i64::try_from(v) {
                    Ok(value) => value,
                    Err(_) => {
                        self.error("integer literal is too large", span);
                        0
                    }
                };
                self.mk(ExprKind::Int(value), span)
            }
            TokenKind::Float(v) => {
                self.bump();
                self.mk(ExprKind::Float(v), span)
            }
            TokenKind::Str(s) => {
                self.bump();
                self.mk(ExprKind::Str(s), span)
            }
            TokenKind::True => {
                self.bump();
                self.mk(ExprKind::Bool(true), span)
            }
            TokenKind::False => {
                self.bump();
                self.mk(ExprKind::Bool(false), span)
            }
            TokenKind::SelfKw => {
                self.bump();
                self.mk(ExprKind::SelfRef, span)
            }
            TokenKind::Ident(name) => {
                self.bump();
                if self.at(&TokenKind::LParen) {
                    let (args, close) = self.call_args()?;
                    let callee = Ident { name, span };
                    self.mk(ExprKind::Call { callee, args }, span.to(close))
                } else {
                    self.mk(ExprKind::Ident(name), span)
                }
            }
            TokenKind::LParen => {
                self.bump();
                let inner = self.expr()?;
                self.expect(&TokenKind::RParen)?;
                Ok(inner)
            }
            TokenKind::LBracket => {
                self.bump();
                let mut elems = Vec::new();
                let close = loop {
                    if self.at(&TokenKind::RBracket) {
                        break self.bump();
                    }
                    elems.push(self.expr()?);
                    if !self.eat(&TokenKind::Comma) {
                        break self.expect(&TokenKind::RBracket)?;
                    }
                };
                self.mk(ExprKind::Array(elems), span.to(close))
            }
            other => {
                self.error(
                    format!("expected expression, found {}", other.describe()),
                    span,
                );
                Err(Abort)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(src: &str) -> Program {
        let (p, d) = parse(src);
        assert!(d.is_empty(), "unexpected diagnostics: {d:#?}");
        p
    }

    fn first_fn_body(p: &Program) -> &[Stmt] {
        match &p.items[0] {
            Item::Fn(f) => &f.body.stmts,
            Item::Global(_) => panic!("expected fn"),
        }
    }

    #[test]
    fn precedence_mul_over_add() {
        let p = parse_ok("fn f() { x = 1 + 2 * 3 }");
        let StmtKind::Assign { value, .. } = &first_fn_body(&p)[0].kind else {
            panic!()
        };
        let ExprKind::Binary(BinaryOp::Add, _, rhs) = &value.kind else {
            panic!("{value:?}")
        };
        assert!(matches!(rhs.kind, ExprKind::Binary(BinaryOp::Mul, _, _)));
    }

    #[test]
    fn negative_literal_folding() {
        let p = parse_ok("let a = -9223372036854775808");
        let Item::Global(g) = &p.items[0] else {
            panic!()
        };
        assert_eq!(g.init.as_ref().unwrap().kind, ExprKind::Int(i64::MIN));
        let (_, d) = parse("let a = 9223372036854775808");
        assert_eq!(d[0].message, "integer literal is too large");
    }

    #[test]
    fn deep_nesting_is_rejected_not_crashing() {
        let src = format!("let a = {}1{}", "(".repeat(500), ")".repeat(500));
        let (_, d) = parse(&src);
        assert!(d.iter().any(|d| d.message.contains("nested too deeply")));
        let src = format!("let a = 1{}", " + 1".repeat(1000));
        let (_, d) = parse(&src);
        assert!(d.iter().any(|d| d.message.contains("too complex")));
    }
}

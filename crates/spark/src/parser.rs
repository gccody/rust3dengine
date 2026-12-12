//! Recursive-descent parser producing an [`ast::Program`](crate::ast::Program).
//!
//! The parser recovers from errors at statement and item boundaries so that a
//! single run reports as many problems as possible. Nesting of blocks and
//! expressions is bounded by [`MAX_NESTING`], which guarantees that every
//! later recursive pass (type checking, code generation) has bounded stack
//! usage regardless of the input.

use crate::ast::{
    AssignOp, BinaryOp, Block, EnumDecl, Expr, ExprKind, FieldDecl, FnDecl, ForIter, FormatPart,
    GlobalDecl, Ident, ImplementsDecl, ImportDecl, InterfaceDecl, InterfaceMethod, Item, Lambda,
    LambdaBody, LambdaParam, MatchArm, MethodDecl, Param, Pattern, PatternKind, Program,
    SignalDecl, Stmt, StmtKind, StructDecl, TypeDecl, TypeExpr, TypeExprKind, UnaryOp, VariantDecl,
};
use crate::diagnostic::Diagnostic;
use crate::lexer::{Token, TokenKind, tokenize};
use crate::span::Span;

/// Maximum nesting depth of blocks/expressions and maximum expression tree
/// height accepted by the parser.
pub const MAX_NESTING: u32 = 128;

/// Longest test name (`test "name" { }`), in bytes.
pub const MAX_TEST_NAME: usize = 200;

/// Most type parameters of one generic function or struct, and most type
/// arguments in one `Name<...>`.
pub const MAX_TYPE_PARAMS: usize = 8;

/// How many tokens the expression parser looks ahead to decide whether
/// `name<` starts type arguments (`max<int>(...)`) or a comparison.
const TYPE_ARGS_LOOKAHEAD: usize = 64;

/// A bitwise operator and its precedence (0 = loosest).
fn bit_op(t: &TokenKind) -> Option<(BinaryOp, u8)> {
    Some(match t {
        TokenKind::Pipe => (BinaryOp::BitOr, 0),
        TokenKind::Caret => (BinaryOp::BitXor, 1),
        TokenKind::Amp => (BinaryOp::BitAnd, 2),
        TokenKind::Shl => (BinaryOp::Shl, 3),
        TokenKind::Shr => (BinaryOp::Shr, 3),
        _ => return None,
    })
}

/// `true` if the rightmost operand of `e` is a capitalised name (`P`,
/// `util.P`): what a struct literal's type would be.
fn ends_with_type_name(e: &Expr) -> bool {
    let mut e = e;
    loop {
        match &e.kind {
            ExprKind::Binary(_, _, r) | ExprKind::Unary(_, r) => e = r,
            ExprKind::Ident(name) => return name.starts_with(|c: char| c.is_ascii_uppercase()),
            ExprKind::Field { field, .. } => {
                return field.name.starts_with(|c: char| c.is_ascii_uppercase());
            }
            _ => return false,
        }
    }
}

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
        no_struct: false,
        arm_comma: false,
        max_height: 0,
        split_shr: None,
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
    /// Set while parsing the header of `if`, `while`, `for` and `match`,
    /// where `{` starts the body: `Name {` is then not a struct literal and
    /// `{` not a map literal (parenthesize them to use them there).
    no_struct: bool,
    /// Set while parsing a single-statement `match` arm, which may end with
    /// `,` instead of a newline.
    arm_comma: bool,
    /// Height of the tallest expression built since the start of the
    /// innermost lambda body being parsed.
    max_height: u32,
    /// Position of a `>>` token whose first `>` closed a nested type
    /// argument list (`Stack<Stack<int>>`); the second closes the outer one.
    split_shr: Option<usize>,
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
        ) || (self.arm_comma && self.at(&TokenKind::Comma))
    }

    /// Runs `f` with struct/map literals disallowed (`true`) or allowed.
    fn with_no_struct<T>(
        &mut self,
        no_struct: bool,
        f: impl FnOnce(&mut Self) -> PResult<T>,
    ) -> PResult<T> {
        let saved = std::mem::replace(&mut self.no_struct, no_struct);
        let r = f(self);
        self.no_struct = saved;
        r
    }

    /// Parses the expression in the header of `if`/`while`/`for`/`match`.
    fn header_expr(&mut self) -> PResult<Expr> {
        let e = self.with_no_struct(true, Self::expr)?;
        if self.at(&TokenKind::Assign) {
            let span = self.span();
            self.push_diag(
                Diagnostic::error("expected `{`, found `=`", span)
                    .with_note("help: use `==` to compare values (`=` assigns)"),
            );
            return Err(Abort);
        }
        if self.at(&TokenKind::LBrace) && self.struct_body_ahead() && ends_with_type_name(&e) {
            let span = self.span();
            self.push_diag(
                Diagnostic::error(
                    "struct literals in a condition must be written in parentheses",
                    span,
                )
                .with_note(
                    "help: `{` after a name here starts the block; write `if (p == P { x: 0 }) { ... }`",
                ),
            );
            return Err(Abort);
        }
        Ok(e)
    }

    /// After a header expression, the `{` at the cursor opens what looks
    /// like a struct literal body (`{ x: ...` or `{ } {`), not a block.
    fn struct_body_ahead(&self) -> bool {
        let kind = |i: usize| self.toks.get(self.pos + i).map(|t| &t.kind);
        matches!(
            (kind(1), kind(2)),
            (Some(TokenKind::Ident(_)), Some(TokenKind::Colon))
                | (Some(TokenKind::RBrace), Some(TokenKind::LBrace))
        )
    }

    fn expect_terminator(&mut self) -> PResult<()> {
        match self.peek() {
            TokenKind::Newline | TokenKind::Semi => {
                self.bump();
                Ok(())
            }
            TokenKind::Comma if self.arm_comma => {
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
        self.max_height = self.max_height.max(e.height);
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
                TokenKind::Fn
                    | TokenKind::Export
                    | TokenKind::Var
                    | TokenKind::Let
                    | TokenKind::Const
                    | TokenKind::Struct
                    | TokenKind::Enum
                    | TokenKind::Import
            ) || matches!(kind, TokenKind::Ident(w) if w == "pub" || w == "signal" || w == "test");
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
        let mut imports = Vec::new();
        let mut types = Vec::new();
        let mut signals = Vec::new();
        let mut interfaces = Vec::new();
        let mut implements = Vec::new();
        loop {
            self.skip_terminators();
            match self.peek() {
                TokenKind::Eof => break,
                TokenKind::Fn => match self.fn_decl() {
                    Ok(f) => items.push(Item::Fn(f)),
                    Err(Abort) => self.sync_item(),
                },
                TokenKind::Ident(w) if w == "pub" => match self.pub_item() {
                    Ok(item) => items.push(item),
                    Err(Abort) => self.sync_item(),
                },
                TokenKind::Ident(w)
                    if w == "interface"
                        && matches!(self.peek_nth(1), TokenKind::Ident(_))
                        && matches!(self.peek_nth(2), TokenKind::LBrace) =>
                {
                    match self.interface_decl() {
                        Ok(i) => interfaces.push(i),
                        Err(Abort) => self.sync_item(),
                    }
                }
                TokenKind::Ident(w)
                    if w == "implements" && matches!(self.peek_nth(1), TokenKind::Ident(_)) =>
                {
                    match self.implements_decl() {
                        Ok(i) => implements.push(i),
                        Err(Abort) => self.sync_item(),
                    }
                }
                TokenKind::Ident(w)
                    if w == "signal" && matches!(self.peek_nth(1), TokenKind::Ident(_)) =>
                {
                    match self.signal_decl() {
                        Ok(sig) => signals.push(sig),
                        Err(Abort) => self.sync_item(),
                    }
                }
                TokenKind::Ident(w)
                    if w == "test" && matches!(self.peek_nth(1), TokenKind::Str(_)) =>
                {
                    match self.test_decl() {
                        Ok(f) => items.push(Item::Fn(f)),
                        Err(Abort) => self.sync_item(),
                    }
                }
                TokenKind::Export | TokenKind::Var | TokenKind::Let | TokenKind::Const => {
                    match self.global_decl() {
                        Ok(g) => items.push(Item::Global(g)),
                        Err(Abort) => self.sync_item(),
                    }
                }
                TokenKind::Import => match self.import_decl() {
                    Ok(i) => imports.push(i),
                    Err(Abort) => self.sync_item(),
                },
                TokenKind::Struct => match self.struct_decl() {
                    Ok(s) => types.push(TypeDecl::Struct(s)),
                    Err(Abort) => self.sync_item(),
                },
                TokenKind::Enum => match self.enum_decl() {
                    Ok(e) => types.push(TypeDecl::Enum(e)),
                    Err(Abort) => self.sync_item(),
                },
                other => {
                    let msg = format!(
                        "expected `fn`, `var`, `let` or `export` at top level, found {}",
                        other.describe()
                    );
                    let span = self.span();
                    self.push_diag(Diagnostic::error(msg, span).with_note(
                        "other top-level items are `const`, `struct`, `enum`, `import`, `signal`, `interface`, `implements`, `pub fn` and `test \"name\" { }`",
                    ));
                    self.sync_item();
                }
            }
        }
        Program {
            items,
            imports,
            types,
            signals,
            interfaces,
            implements,
        }
    }

    /// `interface Name { fn f(params) -> ret ... }` (`interface` is
    /// contextual).
    fn interface_decl(&mut self) -> PResult<InterfaceDecl> {
        let start = self.bump();
        let name = self.expect_ident("interface name")?;
        self.expect(&TokenKind::LBrace)?;
        let mut methods = Vec::new();
        let close = loop {
            self.skip_member_separators();
            match self.peek() {
                TokenKind::RBrace => break self.bump(),
                TokenKind::Eof => {
                    self.error("unclosed `{`", start);
                    return Err(Abort);
                }
                TokenKind::Fn => {
                    let fstart = self.bump();
                    let mname = self.expect_ident("function name")?;
                    self.expect(&TokenKind::LParen)?;
                    let params = self.param_list()?;
                    let ret = if self.eat(&TokenKind::Arrow) {
                        Some(self.type_expr()?)
                    } else {
                        None
                    };
                    if self.at(&TokenKind::LBrace) {
                        let span = self.span();
                        self.push_diag(
                            Diagnostic::error("interface functions have no body", span)
                                .with_note("an interface lists the `pub fn`s a script must have; write the body in the script that `implements` it"),
                        );
                        return Err(Abort);
                    }
                    methods.push(InterfaceMethod {
                        name: mname,
                        params,
                        ret,
                        span: fstart.to(self.prev_span()),
                    });
                }
                other => {
                    let span = self.span();
                    let found = other.describe();
                    self.push_diag(
                        Diagnostic::error(
                            format!("expected `fn` or `}}` in an interface, found {found}"),
                            span,
                        )
                        .with_note("example: `interface Damageable { fn hurt(amount: float) }`"),
                    );
                    return Err(Abort);
                }
            }
        };
        Ok(InterfaceDecl {
            name,
            methods,
            span: start.to(close),
        })
    }

    /// `implements Name` or `implements module.Name`.
    fn implements_decl(&mut self) -> PResult<ImplementsDecl> {
        let start = self.bump();
        let mut path = vec![self.expect_ident("interface name")?];
        if self.eat(&TokenKind::Dot) {
            path.push(self.expect_ident("interface name")?);
        }
        let span = start.to(self.prev_span());
        self.expect_terminator()?;
        Ok(ImplementsDecl { path, span })
    }

    /// `pub fn ...`, `pub var ...` or `pub let ...` (`pub` is contextual).
    fn pub_item(&mut self) -> PResult<Item> {
        let start = self.bump();
        match self.peek() {
            TokenKind::Fn => {
                let mut f = self.fn_decl()?;
                f.public = true;
                f.span = start.to(f.span);
                Ok(Item::Fn(f))
            }
            TokenKind::Var | TokenKind::Let => {
                let mut g = self.global_decl()?;
                g.public = true;
                g.span = start.to(g.span);
                Ok(Item::Global(g))
            }
            TokenKind::Export => {
                let span = self.span();
                self.push_diag(
                    Diagnostic::error(
                        "`pub export` is redundant: exported variables are public",
                        span,
                    )
                    .with_note("help: write `export var`"),
                );
                Err(Abort)
            }
            other => {
                let msg = format!(
                    "expected `fn`, `var` or `let` after `pub`, found {}",
                    other.describe()
                );
                let span = self.span();
                self.push_diag(Diagnostic::error(msg, span).with_note(
                    "`pub` makes a function or variable reachable through the script's handle (`e.script(name).member`)",
                ));
                Err(Abort)
            }
        }
    }

    /// `signal name(param: type, ...)` (`signal` is contextual).
    /// `test "name" { body }` (`test` is contextual): a unit test.
    fn test_decl(&mut self) -> PResult<FnDecl> {
        let start = self.bump();
        let TokenKind::Str(text) = self.peek().clone() else {
            return Err(Abort);
        };
        let name_span = self.bump();
        if text.trim().is_empty() || text.contains(['\n', '\r', '"']) || text.len() > MAX_TEST_NAME
        {
            self.push_diag(
                Diagnostic::error("a test needs a name on one line", name_span).with_note(format!(
                    "write a short description without quotes, at most {MAX_TEST_NAME} bytes: `test \"jump reaches the ledge\" {{ ... }}`"
                )),
            );
        }
        self.skip_newlines();
        if !self.at(&TokenKind::LBrace) {
            let span = self.span();
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "expected `{{` after the test name, found {}",
                        self.peek().describe()
                    ),
                    span,
                )
                .with_note("a test is a block: `test \"name\" { assert_eq(1 + 1, 2) }`"),
            );
            return Err(Abort);
        }
        let body = self.block()?;
        let span = start.to(body.span);
        Ok(FnDecl {
            public: false,
            test: true,
            name: Ident {
                name: crate::ast::test_function_name(&text),
                span: name_span,
            },
            type_params: Vec::new(),
            params: Vec::new(),
            ret: None,
            body,
            span,
        })
    }

    fn signal_decl(&mut self) -> PResult<SignalDecl> {
        let start = self.bump();
        let name = self.expect_ident("signal name")?;
        let params = if self.at(&TokenKind::LParen) {
            self.bump();
            self.param_list()?
        } else {
            Vec::new()
        };
        let span = start.to(self.prev_span());
        self.expect_terminator()?;
        Ok(SignalDecl { name, params, span })
    }

    fn import_decl(&mut self) -> PResult<ImportDecl> {
        let start = self.expect(&TokenKind::Import)?;
        let (path, path_span) = match self.peek().clone() {
            TokenKind::Str(s) => (s, self.bump()),
            other => {
                let span = self.span();
                self.push_diag(
                    Diagnostic::error(
                        format!(
                            "expected a string path after `import`, found {}",
                            other.describe()
                        ),
                        span,
                    )
                    .with_note("example: `import \"scripts/util.spk\"`"),
                );
                return Err(Abort);
            }
        };
        let alias = if matches!(self.peek(), TokenKind::Ident(w) if w == "as") {
            self.bump();
            Some(self.expect_ident("module alias after `as`")?)
        } else {
            None
        };
        let span = start.to(self.prev_span());
        self.expect_terminator()?;
        Ok(ImportDecl {
            path,
            path_span,
            alias,
            span,
        })
    }

    /// Skips separators between members of a `struct`/`enum` body.
    fn skip_member_separators(&mut self) {
        while matches!(
            self.peek(),
            TokenKind::Newline | TokenKind::Semi | TokenKind::Comma
        ) {
            self.bump();
        }
    }

    /// Skips to the end of a malformed `struct`/`enum` member.
    fn sync_member(&mut self) {
        let mut depth = 0u32;
        loop {
            match self.peek() {
                TokenKind::Eof => return,
                TokenKind::Newline | TokenKind::Semi | TokenKind::Comma if depth == 0 => {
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

    /// Parses `[mut] fn ...` inside a type body, if present.
    fn method_decl(&mut self) -> Option<PResult<MethodDecl>> {
        let mutating = match self.peek() {
            TokenKind::Fn => false,
            TokenKind::Ident(w) if w == "mut" && *self.peek_nth(1) == TokenKind::Fn => {
                self.bump();
                true
            }
            _ => return None,
        };
        Some(self.fn_decl().map(|func| MethodDecl { mutating, func }))
    }

    fn struct_decl(&mut self) -> PResult<StructDecl> {
        let start = self.expect(&TokenKind::Struct)?;
        let name = self.expect_ident("struct name")?;
        let type_params = self.type_params()?;
        self.skip_newlines();
        let open = self.expect(&TokenKind::LBrace)?;
        self.enter()?;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        let close = loop {
            self.skip_member_separators();
            if let Some(m) = self.method_decl() {
                match m {
                    Ok(m) => methods.push(m),
                    Err(Abort) => self.sync_member(),
                }
                continue;
            }
            match self.peek().clone() {
                TokenKind::RBrace => break self.bump(),
                TokenKind::Eof => {
                    self.error("unclosed `{`", open);
                    break self.span();
                }
                TokenKind::Ident(_) => match self.field_decl() {
                    Ok(f) => fields.push(f),
                    Err(Abort) => self.sync_member(),
                },
                other => {
                    let span = self.span();
                    self.error(
                        format!(
                            "expected a field or a method in struct `{}`, found {}",
                            name.name,
                            other.describe()
                        ),
                        span,
                    );
                    self.sync_member();
                }
            }
        };
        self.leave();
        Ok(StructDecl {
            name,
            type_params,
            fields,
            methods,
            span: start.to(close),
        })
    }

    fn field_decl(&mut self) -> PResult<FieldDecl> {
        let name = self.expect_ident("field name")?;
        if !self.eat(&TokenKind::Colon) {
            let span = self.span();
            self.error(
                format!(
                    "field `{}` needs a type annotation (`{}: T`)",
                    name.name, name.name
                ),
                span,
            );
            return Err(Abort);
        }
        let ty = self.type_expr()?;
        let default = if self.eat(&TokenKind::Assign) {
            self.skip_newlines();
            Some(self.expr()?)
        } else {
            None
        };
        match self.peek() {
            TokenKind::Newline | TokenKind::Semi | TokenKind::Comma | TokenKind::RBrace => {}
            other => {
                let msg = format!(
                    "expected newline or `,` after a field, found {}",
                    other.describe()
                );
                let span = self.span();
                self.error(msg, span);
                return Err(Abort);
            }
        }
        Ok(FieldDecl { name, ty, default })
    }

    fn enum_decl(&mut self) -> PResult<EnumDecl> {
        let start = self.expect(&TokenKind::Enum)?;
        let name = self.expect_ident("enum name")?;
        self.skip_newlines();
        let open = self.expect(&TokenKind::LBrace)?;
        self.enter()?;
        let mut variants = Vec::new();
        let mut methods = Vec::new();
        let close = loop {
            self.skip_member_separators();
            if let Some(m) = self.method_decl() {
                match m {
                    Ok(m) => methods.push(m),
                    Err(Abort) => self.sync_member(),
                }
                continue;
            }
            match self.peek().clone() {
                TokenKind::RBrace => break self.bump(),
                TokenKind::Eof => {
                    self.error("unclosed `{`", open);
                    break self.span();
                }
                TokenKind::Ident(_) => match self.variant_decl() {
                    Ok(v) => variants.push(v),
                    Err(Abort) => self.sync_member(),
                },
                other => {
                    let span = self.span();
                    self.error(
                        format!(
                            "expected a variant or a method in enum `{}`, found {}",
                            name.name,
                            other.describe()
                        ),
                        span,
                    );
                    self.sync_member();
                }
            }
        };
        self.leave();
        Ok(EnumDecl {
            name,
            variants,
            methods,
            span: start.to(close),
        })
    }

    fn variant_decl(&mut self) -> PResult<VariantDecl> {
        let name = self.expect_ident("variant name")?;
        let mut fields = Vec::new();
        let mut span = name.span;
        if self.eat(&TokenKind::LParen) {
            loop {
                if self.at(&TokenKind::RParen) {
                    span = span.to(self.bump());
                    break;
                }
                fields.push(self.type_expr()?);
                if !self.eat(&TokenKind::Comma) {
                    span = span.to(self.expect(&TokenKind::RParen)?);
                    break;
                }
            }
        }
        match self.peek() {
            TokenKind::Newline | TokenKind::Semi | TokenKind::Comma | TokenKind::RBrace => {}
            other => {
                let msg = format!(
                    "expected newline or `,` after a variant, found {}",
                    other.describe()
                );
                let span = self.span();
                self.error(msg, span);
                return Err(Abort);
            }
        }
        Ok(VariantDecl { name, fields, span })
    }

    fn fn_decl(&mut self) -> PResult<FnDecl> {
        let start = self.expect(&TokenKind::Fn)?;
        let name = self.expect_ident("function name")?;
        let type_params = self.type_params()?;
        self.expect(&TokenKind::LParen)?;
        let params = self.param_list()?;
        let ret = if self.eat(&TokenKind::Arrow) {
            Some(self.type_expr()?)
        } else {
            None
        };
        self.skip_newlines();
        let body = self.block()?;
        let span = start.to(body.span);
        Ok(FnDecl {
            public: false,
            test: false,
            name,
            type_params,
            params,
            ret,
            body,
            span,
        })
    }

    /// The type parameters of a generic function or struct after its name
    /// (`<T, U>`), or none.
    fn type_params(&mut self) -> PResult<Vec<Ident>> {
        if !self.at(&TokenKind::Lt) {
            return Ok(Vec::new());
        }
        let open = self.bump();
        let mut params: Vec<Ident> = Vec::new();
        loop {
            let p = self.expect_ident("type parameter name")?;
            if params.iter().any(|q| q.name == p.name) {
                self.error(format!("duplicate type parameter `{}`", p.name), p.span);
            } else {
                params.push(p);
            }
            if !self.eat(&TokenKind::Comma) {
                self.close_angle()?;
                break;
            }
        }
        if params.len() > MAX_TYPE_PARAMS {
            self.error(
                format!("too many type parameters (the limit is {MAX_TYPE_PARAMS})"),
                open,
            );
        }
        Ok(params)
    }

    /// Type arguments after a generic type or function name, from `<` up
    /// to and including the matching `>`.
    fn type_args(&mut self) -> PResult<Vec<TypeExpr>> {
        let open = self.expect(&TokenKind::Lt)?;
        self.enter()?;
        let args = (|| {
            let mut args = Vec::new();
            loop {
                args.push(self.type_expr()?);
                if !self.eat(&TokenKind::Comma) {
                    self.close_angle()?;
                    return Ok(args);
                }
            }
        })();
        self.leave();
        let args = args?;
        if args.len() > MAX_TYPE_PARAMS {
            self.error(
                format!("too many type arguments (the limit is {MAX_TYPE_PARAMS})"),
                open,
            );
        }
        Ok(args)
    }

    /// Consumes the `>` closing type parameters or arguments; `>>` closes
    /// two nested lists (`Stack<Stack<int>>`).
    fn close_angle(&mut self) -> PResult<Span> {
        if self.split_shr == Some(self.pos) {
            self.split_shr = None;
            return Ok(self.bump());
        }
        match self.peek() {
            TokenKind::Shr => {
                self.split_shr = Some(self.pos);
                Ok(self.span())
            }
            _ => self.expect(&TokenKind::Gt),
        }
    }

    /// Whether the `<` at the current token starts type arguments followed
    /// by `(` (a generic call) or, where struct literals are allowed, `{`
    /// (a generic struct literal) rather than being a comparison. As in
    /// C#, `a < b, c > (d)` is therefore a generic call: write `(c > d)`
    /// for the comparisons. Only looks ahead; consumes nothing.
    fn type_args_ahead(&self) -> bool {
        if !self.at(&TokenKind::Lt) {
            return false;
        }
        let mut stack: Vec<&TokenKind> = Vec::new();
        for i in 0..TYPE_ARGS_LOOKAHEAD {
            let k = self.peek_nth(i);
            match k {
                TokenKind::Lt | TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                    stack.push(k);
                }
                TokenKind::Gt | TokenKind::Shr => {
                    let n = if *k == TokenKind::Shr { 2 } else { 1 };
                    for _ in 0..n {
                        if stack.pop() != Some(&TokenKind::Lt) {
                            return false;
                        }
                    }
                }
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    let open = match k {
                        TokenKind::RParen => TokenKind::LParen,
                        TokenKind::RBracket => TokenKind::LBracket,
                        _ => TokenKind::LBrace,
                    };
                    if stack.pop() != Some(&open) {
                        return false;
                    }
                }
                TokenKind::Ident(_)
                | TokenKind::Dot
                | TokenKind::Comma
                | TokenKind::Colon
                | TokenKind::Arrow
                | TokenKind::Fn => {}
                _ => return false,
            }
            if i > 0 && stack.is_empty() {
                return match self.peek_nth(i + 1) {
                    TokenKind::LParen => true,
                    TokenKind::LBrace => !self.no_struct,
                    _ => false,
                };
            }
        }
        false
    }

    /// Parameters after `(` up to and including `)`.
    fn param_list(&mut self) -> PResult<Vec<Param>> {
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
        Ok(params)
    }

    fn type_expr(&mut self) -> PResult<TypeExpr> {
        match self.peek().clone() {
            TokenKind::Ident(name) => {
                let span = self.bump();
                let base = if self.at(&TokenKind::Dot) {
                    self.bump();
                    let member = self.expect_ident("type name after `.`")?;
                    let full = span.to(member.span);
                    TypeExpr {
                        kind: TypeExprKind::Qualified(Box::new((Ident { name, span }, member))),
                        span: full,
                    }
                } else {
                    TypeExpr {
                        kind: TypeExprKind::Named(name),
                        span,
                    }
                };
                if !self.at(&TokenKind::Lt) {
                    return Ok(base);
                }
                let args = self.type_args()?;
                let full = base.span.to(self.prev_span());
                Ok(TypeExpr {
                    kind: TypeExprKind::Applied {
                        base: Box::new(base),
                        args,
                    },
                    span: full,
                })
            }
            TokenKind::LBrace => {
                let open = self.bump();
                self.enter()?;
                let parts = (|| {
                    let key = self.type_expr()?;
                    self.expect(&TokenKind::Colon)?;
                    let value = self.type_expr()?;
                    Ok((key, value))
                })();
                self.leave();
                let (key, value) = parts?;
                let close = self.expect(&TokenKind::RBrace)?;
                Ok(TypeExpr {
                    kind: TypeExprKind::Map(Box::new(key), Box::new(value)),
                    span: open.to(close),
                })
            }
            TokenKind::Fn => {
                let open = self.bump();
                self.expect(&TokenKind::LParen)?;
                self.enter()?;
                let parts = (|| {
                    let mut params = Vec::new();
                    let close = loop {
                        if self.at(&TokenKind::RParen) {
                            break self.bump();
                        }
                        params.push(self.type_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break self.expect(&TokenKind::RParen)?;
                        }
                    };
                    let ret = if self.eat(&TokenKind::Arrow) {
                        Some(Box::new(self.type_expr()?))
                    } else {
                        None
                    };
                    Ok((params, ret, close))
                })();
                self.leave();
                let (params, ret, close) = parts?;
                let end = ret.as_ref().map_or(close, |r| r.span);
                Ok(TypeExpr {
                    kind: TypeExprKind::Func { params, ret },
                    span: open.to(end),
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
        if self.at(&TokenKind::Const) {
            self.bump();
            let (name, ty, init) = self.binding_tail()?;
            let span = start.to(self.prev_span());
            if init.is_none() {
                self.error(
                    format!("constant `{}` must be initialized", name.name),
                    name.span,
                );
                return Err(Abort);
            }
            self.expect_terminator()?;
            return Ok(GlobalDecl {
                export: false,
                public: false,
                mutable: false,
                constant: true,
                name,
                ty,
                init,
                span,
            });
        }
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
            public: false,
            mutable,
            constant: false,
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
        let saved = std::mem::replace(&mut self.arm_comma, false);
        let r = self.block_inner();
        self.arm_comma = saved;
        r
    }

    fn block_inner(&mut self) -> PResult<Block> {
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
            TokenKind::Fn if !matches!(self.peek_nth(1), TokenKind::LParen) => {
                self.push_diag(
                    Diagnostic::error(
                        "nested functions are not supported; declare functions at the top level",
                        start,
                    )
                    .with_note(
                        "help: or store a lambda in a variable: `let double = fn(x: int) => x * 2`",
                    ),
                );
                return Err(Abort);
            }
            TokenKind::Struct | TokenKind::Enum | TokenKind::Import => {
                let what = self.peek().symbol();
                self.error(
                    format!("`{what}` declarations are only allowed at the top level"),
                    start,
                );
                return Err(Abort);
            }
            TokenKind::Const => {
                self.push_diag(
                    Diagnostic::error("`const` is only allowed at the top level", start)
                        .with_note("help: use `let` for a local constant"),
                );
                return Err(Abort);
            }
            TokenKind::Match => return self.match_stmt(),
            TokenKind::If => return self.if_stmt(),
            TokenKind::While => {
                self.bump();
                let cond = self.header_expr()?;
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
                    TokenKind::AmpAssign => Some(AssignOp::BitAnd),
                    TokenKind::PipeAssign => Some(AssignOp::BitOr),
                    TokenKind::CaretAssign => Some(AssignOp::BitXor),
                    TokenKind::ShlAssign => Some(AssignOp::Shl),
                    TokenKind::ShrAssign => Some(AssignOp::Shr),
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
        let cond = self.header_expr()?;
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
                let cond = self.header_expr()?;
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
        let second = if self.eat(&TokenKind::Comma) {
            Some(Box::new(self.expect_ident("second loop variable name")?))
        } else {
            None
        };
        self.expect(&TokenKind::In)?;
        let first = self.header_expr()?;
        let iter = if self.eat(&TokenKind::DotDot) {
            let end = self.header_expr()?;
            if matches!(self.peek(), TokenKind::Ident(w) if w == "step") {
                self.bump();
                ForIter::SteppedRange {
                    start: Box::new(first),
                    end: Box::new(end),
                    step: Box::new(self.header_expr()?),
                }
            } else {
                ForIter::Range(first, end)
            }
        } else {
            ForIter::Each(first)
        };
        self.skip_newlines();
        let body = self.block()?;
        let span = start.to(body.span);
        Ok(Stmt {
            kind: StmtKind::For {
                var,
                second,
                iter,
                body,
            },
            span,
        })
    }

    fn match_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect(&TokenKind::Match)?;
        let value = self.header_expr()?;
        self.skip_newlines();
        let open = self.expect(&TokenKind::LBrace)?;
        self.enter()?;
        let mut arms = Vec::new();
        let close = loop {
            while matches!(
                self.peek(),
                TokenKind::Newline | TokenKind::Semi | TokenKind::Comma
            ) {
                self.bump();
            }
            match self.peek() {
                TokenKind::RBrace => break self.bump(),
                TokenKind::Eof => {
                    self.error("unclosed `{`", open);
                    break self.span();
                }
                _ => match self.match_arm() {
                    Ok(arm) => arms.push(arm),
                    Err(Abort) => self.sync_stmt(),
                },
            }
        };
        self.leave();
        Ok(Stmt {
            kind: StmtKind::Match { value, arms },
            span: start.to(close),
        })
    }

    fn match_arm(&mut self) -> PResult<MatchArm> {
        let mut patterns = vec![self.pattern()?];
        while self.eat(&TokenKind::Pipe) {
            self.skip_newlines();
            patterns.push(self.pattern()?);
        }
        if !self.at(&TokenKind::FatArrow) {
            let found = self.peek().describe();
            let span = self.span();
            self.error(
                format!("expected `=>` after a match pattern, found {found}"),
                span,
            );
            return Err(Abort);
        }
        self.bump();
        self.skip_newlines();
        let body = if self.at(&TokenKind::LBrace) {
            let b = self.block()?;
            self.eat(&TokenKind::Comma);
            b
        } else {
            let saved = std::mem::replace(&mut self.arm_comma, true);
            let s = self.stmt();
            self.arm_comma = saved;
            let s = s?;
            Block {
                span: s.span,
                stmts: vec![s],
            }
        };
        let span = patterns[0].span.to(body.span);
        Ok(MatchArm {
            patterns,
            body,
            span,
        })
    }

    fn pattern(&mut self) -> PResult<Pattern> {
        let span = self.span();
        let kind = match self.peek().clone() {
            TokenKind::Ident(name) if name == "_" => {
                self.bump();
                PatternKind::Wildcard
            }
            TokenKind::Int(v) => {
                self.bump();
                PatternKind::Int(self.int_literal(i128::from(v), span))
            }
            TokenKind::Minus => {
                self.bump();
                let TokenKind::Int(v) = *self.peek() else {
                    let found = self.peek().describe();
                    let span = self.span();
                    self.error(
                        format!("expected an integer after `-`, found {found}"),
                        span,
                    );
                    return Err(Abort);
                };
                let lit = self.bump();
                return Ok(Pattern {
                    kind: PatternKind::Int(self.int_literal(-i128::from(v), span.to(lit))),
                    span: span.to(lit),
                });
            }
            TokenKind::Str(s) => {
                self.bump();
                PatternKind::Str(s)
            }
            TokenKind::True => {
                self.bump();
                PatternKind::Bool(true)
            }
            TokenKind::False => {
                self.bump();
                PatternKind::Bool(false)
            }
            TokenKind::Ident(name) => {
                self.bump();
                let mut path = vec![Ident { name, span }];
                let mut end = span;
                while self.eat(&TokenKind::Dot) {
                    let seg = self.expect_ident("variant name after `.`")?;
                    end = seg.span;
                    path.push(seg);
                }
                let bindings = if self.at(&TokenKind::LParen) {
                    self.bump();
                    let mut names = Vec::new();
                    loop {
                        if self.at(&TokenKind::RParen) {
                            end = self.bump();
                            break;
                        }
                        match self.peek().clone() {
                            TokenKind::Ident(n) => {
                                let s = self.bump();
                                names.push(Ident { name: n, span: s });
                            }
                            other => {
                                let s = self.span();
                                self.error(
                                    format!(
                                        "expected a name or `_` to bind a payload value, found {}",
                                        other.describe()
                                    ),
                                    s,
                                );
                                return Err(Abort);
                            }
                        }
                        if !self.eat(&TokenKind::Comma) {
                            end = self.expect(&TokenKind::RParen)?;
                            break;
                        }
                    }
                    Some(names)
                } else {
                    None
                };
                return Ok(Pattern {
                    kind: PatternKind::Variant { path, bindings },
                    span: span.to(end),
                });
            }
            other => {
                self.error(
                    format!("expected a pattern, found {}", other.describe()),
                    span,
                );
                return Err(Abort);
            }
        };
        Ok(Pattern { kind, span })
    }

    /// Range-checks an integer literal value.
    fn int_literal(&mut self, v: i128, span: Span) -> i64 {
        match i64::try_from(v) {
            Ok(v) => v,
            Err(_) => {
                self.error("integer literal is too large", span);
                0
            }
        }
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
        let lhs = self.bitor_expr()?;
        let Some(op) = self.cmp_op() else {
            return Ok(lhs);
        };
        self.bump();
        self.skip_newlines();
        let rhs = self.bitor_expr()?;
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

    /// Bitwise operators bind tighter than comparisons and looser than
    /// arithmetic, from loosest to tightest: `|`, `^`, `&`, `<< >>` (as in
    /// Rust, so `flags & MASK == 0` means `(flags & MASK) == 0`).
    ///
    /// Precedence climbing keeps the common case (no bitwise operator
    /// after an operand) to a single token check.
    fn bitor_expr(&mut self) -> PResult<Expr> {
        let lhs = self.add_expr()?;
        if bit_op(self.peek()).is_none() {
            return Ok(lhs);
        }
        self.bit_climb(lhs, 0)
    }

    /// Folds bitwise operators of precedence `min` or higher into `lhs`.
    /// Recursion is bounded by the four precedence levels.
    fn bit_climb(&mut self, mut lhs: Expr, min: u8) -> PResult<Expr> {
        while let Some((op, prec)) = bit_op(self.peek())
            && prec >= min
        {
            self.bump();
            self.skip_newlines();
            let mut rhs = self.add_expr()?;
            while let Some((_, next)) = bit_op(self.peek())
                && next > prec
            {
                rhs = self.bit_climb(rhs, prec + 1)?;
            }
            lhs = self.binary(op, lhs, rhs)?;
        }
        Ok(lhs)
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
                    let type_args = if self.type_args_ahead() {
                        self.type_args()?
                    } else {
                        Vec::new()
                    };
                    if self.at(&TokenKind::LParen) {
                        let (args, close) = self.call_args()?;
                        let span = e.span.to(close);
                        e = self.mk(
                            ExprKind::MethodCall {
                                receiver: Box::new(e),
                                method: name,
                                type_args,
                                args,
                            },
                            span,
                        )?;
                    } else if !self.no_struct
                        && self.at(&TokenKind::LBrace)
                        && let ExprKind::Ident(module) = &e.kind
                    {
                        // `util.Point { ... }`
                        let path = vec![
                            Ident {
                                name: module.clone(),
                                span: e.span,
                            },
                            name,
                        ];
                        e = self.struct_lit(path, type_args, e.span)?;
                    } else {
                        if let Some(first) = type_args.first() {
                            self.error(
                                "type arguments must be followed by a call or a struct literal",
                                first.span,
                            );
                        }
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
                    let index = self.with_no_struct(false, Self::expr)?;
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
                    let (args, close) = self.call_args()?;
                    let span = e.span.to(close);
                    e = self.mk(
                        ExprKind::CallValue {
                            callee: Box::new(e),
                            args,
                        },
                        span,
                    )?;
                }
                _ => return Ok(e),
            }
        }
    }

    fn call_args(&mut self) -> PResult<(Vec<Expr>, Span)> {
        self.with_no_struct(false, Self::call_args_inner)
    }

    fn call_args_inner(&mut self) -> PResult<(Vec<Expr>, Span)> {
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
                let type_args = if self.type_args_ahead() {
                    self.type_args()?
                } else {
                    Vec::new()
                };
                if self.at(&TokenKind::LParen) {
                    let (args, close) = self.call_args()?;
                    let callee = Ident { name, span };
                    self.mk(
                        ExprKind::Call {
                            callee,
                            type_args,
                            args,
                        },
                        span.to(close),
                    )
                } else if !self.no_struct && self.at(&TokenKind::LBrace) {
                    self.struct_lit(vec![Ident { name, span }], type_args, span)
                } else {
                    self.mk(ExprKind::Ident(name), span)
                }
            }
            TokenKind::LParen => {
                self.bump();
                let inner = self.with_no_struct(false, Self::expr)?;
                self.expect(&TokenKind::RParen)?;
                Ok(inner)
            }
            TokenKind::LBracket => {
                self.bump();
                self.with_no_struct(false, |p| {
                    let mut elems = Vec::new();
                    let close = loop {
                        if p.at(&TokenKind::RBracket) {
                            break p.bump();
                        }
                        elems.push(p.expr()?);
                        if !p.eat(&TokenKind::Comma) {
                            break p.expect(&TokenKind::RBracket)?;
                        }
                    };
                    p.mk(ExprKind::Array(elems), span.to(close))
                })
            }
            TokenKind::LBrace if !self.no_struct => self.map_lit(),
            TokenKind::FStrStart => self.format_string(),
            TokenKind::Fn => self.lambda(),
            other => {
                self.error(
                    format!("expected expression, found {}", other.describe()),
                    span,
                );
                Err(Abort)
            }
        }
    }

    /// `fn(params) [-> type] { body }` or `fn(params) [-> type] => expr`.
    fn lambda(&mut self) -> PResult<Expr> {
        let fn_span = self.expect(&TokenKind::Fn)?;
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        loop {
            if self.eat(&TokenKind::RParen) {
                break;
            }
            let name = self.expect_ident("parameter name")?;
            let ty = if self.eat(&TokenKind::Colon) {
                Some(self.type_expr()?)
            } else {
                None
            };
            params.push(LambdaParam { name, ty });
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
        let saved_height = std::mem::replace(&mut self.max_height, 0);
        let saved_arm = std::mem::replace(&mut self.arm_comma, false);
        let body = if self.eat(&TokenKind::FatArrow) {
            self.skip_newlines();
            self.with_no_struct(false, Self::expr)
                .map(|e| LambdaBody::Expr(Box::new(e)))
        } else {
            if !self.at(&TokenKind::LBrace) {
                let span = self.span();
                let found = self.peek().describe();
                self.push_diag(
                    Diagnostic::error(
                        format!(
                            "expected `{{` or `=>` after the lambda's parameters, found {found}"
                        ),
                        span,
                    )
                    .with_note(
                        "example: `fn(x: int) -> int { return x * 2 }` or `fn(x: int) => x * 2`",
                    ),
                );
                self.arm_comma = saved_arm;
                self.max_height = saved_height;
                return Err(Abort);
            }
            self.with_no_struct(false, Self::block)
                .map(LambdaBody::Block)
        };
        self.arm_comma = saved_arm;
        let body_height = self.max_height.saturating_add(1);
        self.max_height = saved_height;
        let body = body?;
        let end = match &body {
            LambdaBody::Block(b) => b.span,
            LambdaBody::Expr(e) => e.span,
        };
        self.mk(
            ExprKind::Lambda(Box::new(Lambda {
                params,
                ret,
                body,
                fn_span,
                body_height,
            })),
            fn_span.to(end),
        )
    }

    /// Parses `{ field: expr, field, ... }` after a struct name.
    fn struct_lit(
        &mut self,
        path: Vec<Ident>,
        type_args: Vec<TypeExpr>,
        start: Span,
    ) -> PResult<Expr> {
        self.expect(&TokenKind::LBrace)?;
        self.enter()?;
        let r = self.with_no_struct(false, |p| {
            let mut fields = Vec::new();
            let close = loop {
                p.skip_newlines();
                if p.at(&TokenKind::RBrace) {
                    break p.bump();
                }
                let name = p.expect_ident("field name")?;
                let value = if p.eat(&TokenKind::Colon) {
                    p.skip_newlines();
                    Some(p.expr()?)
                } else {
                    None
                };
                fields.push((name, value));
                p.skip_newlines();
                if !p.eat(&TokenKind::Comma) {
                    p.skip_newlines();
                    break p.expect(&TokenKind::RBrace)?;
                }
            };
            p.mk(
                ExprKind::StructLit {
                    path,
                    type_args,
                    fields,
                },
                start.to(close),
            )
        });
        self.leave();
        r
    }

    /// Parses `{ key: value, ... }`.
    fn map_lit(&mut self) -> PResult<Expr> {
        let open = self.expect(&TokenKind::LBrace)?;
        self.enter()?;
        let r = self.with_no_struct(false, |p| {
            let mut entries = Vec::new();
            let close = loop {
                p.skip_newlines();
                if p.at(&TokenKind::RBrace) {
                    break p.bump();
                }
                let key = p.expr()?;
                if !p.at(&TokenKind::Colon) {
                    let found = p.peek().describe();
                    let span = p.span();
                    p.error(format!("expected `:` after a map key, found {found}"), span);
                    return Err(Abort);
                }
                p.bump();
                p.skip_newlines();
                let value = p.expr()?;
                entries.push((key, value));
                p.skip_newlines();
                if !p.eat(&TokenKind::Comma) {
                    p.skip_newlines();
                    break p.expect(&TokenKind::RBrace)?;
                }
            };
            p.mk(ExprKind::Map(entries), open.to(close))
        });
        self.leave();
        r
    }

    /// Parses the tokens of `f"..."` (see the lexer).
    fn format_string(&mut self) -> PResult<Expr> {
        let open = self.expect(&TokenKind::FStrStart)?;
        self.with_no_struct(false, |p| {
            let mut parts = Vec::new();
            let close = loop {
                match p.peek().clone() {
                    TokenKind::Str(s) => {
                        p.bump();
                        parts.push(FormatPart::Lit(s));
                    }
                    TokenKind::InterpStart => {
                        p.bump();
                        let expr = p.expr()?;
                        let precision = if let TokenKind::FmtSpec(spec) = p.peek().clone() {
                            let span = p.bump();
                            Some(p.precision(&spec, span)?)
                        } else {
                            None
                        };
                        p.expect(&TokenKind::InterpEnd)?;
                        parts.push(FormatPart::Expr {
                            expr: Box::new(expr),
                            precision,
                        });
                    }
                    TokenKind::FStrEnd => break p.bump(),
                    other => {
                        let span = p.span();
                        p.error(
                            format!("expected `}}` in format string, found {}", other.describe()),
                            span,
                        );
                        return Err(Abort);
                    }
                }
            };
            p.mk(ExprKind::Format(parts), open.to(close))
        })
    }

    /// Parses a format specification: `.N` digits after the decimal point.
    fn precision(&mut self, spec: &str, span: Span) -> PResult<u8> {
        let digits = spec.trim().strip_prefix('.');
        match digits.and_then(|d| d.parse::<u8>().ok()) {
            Some(n) if n <= MAX_PRECISION && digits.is_some_and(|d| d.len() <= 2) => Ok(n),
            _ => {
                self.push_diag(
                    Diagnostic::error(format!("invalid format specification `{spec}`"), span)
                        .with_note(format!(
                            "expected `.N`: the number of digits after the decimal point (0 to {MAX_PRECISION}), e.g. `{{speed:.1}}`"
                        )),
                );
                Err(Abort)
            }
        }
    }
}

/// Largest precision accepted by a format specification (`{x:.17}`).
pub const MAX_PRECISION: u8 = 17;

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
            _ => panic!("expected fn"),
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

    #[test]
    fn type_declarations_and_imports() {
        let p = parse_ok(
            "import \"scripts/util.spk\" as u\nconst MAX = 3\n\
             struct P {\n  x: float = 1.0, y: float\n  hp: [int]\n  fn len() -> float { return this.x }\n  mut fn bump() { this.x += 1.0 }\n}\n\
             enum S { Idle, Hit(int, vec3)\n Dead\n fn name() -> str { return \"s\" } }\n\
             var m: {str: u.P}",
        );
        assert_eq!(p.items.len(), 2);
        assert_eq!(p.imports.len(), 1);
        assert_eq!(p.types.len(), 2);
        let i = &p.imports[0];
        assert_eq!(i.path, "scripts/util.spk");
        assert_eq!(i.alias.as_ref().unwrap().name, "u");
        let Item::Global(c) = &p.items[0] else {
            panic!()
        };
        assert!(c.constant && !c.mutable);
        let TypeDecl::Struct(s) = &p.types[0] else {
            panic!()
        };
        assert_eq!(s.fields.len(), 3);
        assert!(s.fields[0].default.is_some() && s.fields[1].default.is_none());
        assert_eq!(s.methods.len(), 2);
        assert!(!s.methods[0].mutating && s.methods[1].mutating);
        let TypeDecl::Enum(e) = &p.types[1] else {
            panic!()
        };
        assert_eq!(e.variants.len(), 3);
        assert_eq!(e.variants[1].fields.len(), 2);
        assert_eq!(e.methods.len(), 1);
        assert_eq!(p.types[1].name().name, "S");
        let Item::Global(g) = &p.items[1] else {
            panic!()
        };
        let TypeExprKind::Map(k, v) = &g.ty.as_ref().unwrap().kind else {
            panic!()
        };
        assert_eq!(k.kind, TypeExprKind::Named("str".into()));
        assert!(matches!(v.kind, TypeExprKind::Qualified(..)));
    }

    #[test]
    fn struct_literals_are_not_parsed_in_headers() {
        // `p {` in a header starts the block; parentheses allow a literal.
        let p = parse_ok(
            "fn f() {\n if p { }\n if (q == P { x: 1 }) { }\n let a = P { x: 1, y }\n let m = {\"a\": 1,\n \"b\": 2}\n}",
        );
        let body = first_fn_body(&p);
        let StmtKind::If { branches, .. } = &body[0].kind else {
            panic!()
        };
        assert!(matches!(branches[0].0.kind, ExprKind::Ident(_)));
        let StmtKind::Let { init: Some(e), .. } = &body[2].kind else {
            panic!()
        };
        let ExprKind::StructLit { path, fields, .. } = &e.kind else {
            panic!("{e:?}")
        };
        assert_eq!(path[0].name, "P");
        assert!(fields[1].1.is_none(), "shorthand field");
        let StmtKind::Let { init: Some(m), .. } = &body[3].kind else {
            panic!()
        };
        assert!(matches!(&m.kind, ExprKind::Map(e) if e.len() == 2));
    }

    #[test]
    fn match_for_step_and_format_strings() {
        let p = parse_ok(
            "fn f() {\n match s {\n  S.Idle | S.Dead => { }\n  Hit(d, _) => x = d,\n  -1 => return\n  _ => { }\n }\n for i in 0..10 step 2 { }\n for k, v in m { }\n let t = f\"{a:.2} b\"\n}",
        );
        let body = first_fn_body(&p);
        let StmtKind::Match { arms, .. } = &body[0].kind else {
            panic!()
        };
        assert_eq!(arms.len(), 4);
        assert_eq!(arms[0].patterns.len(), 2);
        assert!(matches!(
            &arms[1].patterns[0].kind,
            PatternKind::Variant { bindings: Some(b), .. } if b.len() == 2
        ));
        assert_eq!(arms[2].patterns[0].kind, PatternKind::Int(-1));
        assert_eq!(arms[3].patterns[0].kind, PatternKind::Wildcard);
        let StmtKind::For {
            iter: ForIter::SteppedRange { .. },
            ..
        } = &body[1].kind
        else {
            panic!()
        };
        let StmtKind::For {
            second: Some(v), ..
        } = &body[2].kind
        else {
            panic!()
        };
        assert_eq!(v.name, "v");
        let StmtKind::Let { init: Some(t), .. } = &body[3].kind else {
            panic!()
        };
        let ExprKind::Format(parts) = &t.kind else {
            panic!()
        };
        assert!(matches!(
            parts[0],
            FormatPart::Expr {
                precision: Some(2),
                ..
            }
        ));
    }

    #[test]
    fn new_syntax_errors() {
        let cases: &[(&str, &str)] = &[
            ("fn f() {\n if x = 1 { }\n}", "expected `{`, found `=`"),
            (
                "fn f() {\n struct A { }\n}",
                "`struct` declarations are only allowed",
            ),
            (
                "fn f() {\n const A = 1\n}",
                "`const` is only allowed at the top level",
            ),
            ("const A", "constant `A` must be initialized"),
            ("import util", "expected a string path after `import`"),
            ("struct A { x }", "field `x` needs a type annotation"),
            (
                "fn f() {\n match x {\n  A B\n }\n}",
                "expected `=>` after a match pattern",
            ),
            (
                "fn f() {\n match x {\n  A(1) => { }\n }\n}",
                "expected a name or `_`",
            ),
            (
                "fn f() {\n let a = f\"{x:abc}\"\n}",
                "invalid format specification `abc`",
            ),
            (
                "fn f() {\n let m = {1 2}\n}",
                "expected `:` after a map key",
            ),
            (
                "enum E { A(int) B }",
                "expected newline or `,` after a variant",
            ),
        ];
        for (src, needle) in cases {
            let (_, d) = parse(src);
            assert!(
                d.iter().any(|d| d.message.contains(needle)),
                "{src:?}: no {needle:?} in {d:#?}"
            );
        }
    }
}

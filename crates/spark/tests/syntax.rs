//! Lexer and parser: tokens, literals, precedence, statements, newline rules
//! and error recovery.

mod common;

use common::*;
use spark::ast::{BinaryOp, ExprKind, ForIter, Item, Program, StmtKind, UnaryOp};
use spark::lexer::{TokenKind, tokenize};
use spark::parser::parse;
use spark::{Diagnostic, Value};

fn kinds(src: &str) -> Vec<TokenKind> {
    let (toks, diags) = tokenize(src);
    assert!(diags.is_empty(), "{diags:?}");
    toks.into_iter().map(|t| t.kind).collect()
}

fn lex_errors(src: &str) -> Vec<Diagnostic> {
    tokenize(src).1
}

fn parse_ok(src: &str) -> Program {
    let (p, d) = parse(src);
    assert!(d.is_empty(), "{d:#?}");
    p
}

fn parse_errors(src: &str) -> Vec<Diagnostic> {
    let (_, d) = parse(src);
    assert!(!d.is_empty(), "expected syntax errors in:\n{src}");
    d
}

/// Parses `fn f() { <body> }` and returns the first statement's kind.
fn first_stmt(body: &str) -> StmtKind {
    let p = parse_ok(&format!("fn f() {{\n{body}\n}}"));
    let Item::Fn(f) = &p.items[0] else {
        panic!("expected fn")
    };
    f.body.stmts[0].kind.clone()
}

/// Parses `x = <expr>` and returns the expression.
fn expr(src: &str) -> ExprKind {
    match first_stmt(&format!("x = {src}")) {
        StmtKind::Assign { value, .. } => value.kind,
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[test]
fn lexes_every_keyword() {
    let src =
        "fn let var export if else while for in return break continue true false and or not self";
    let k = kinds(src);
    assert_eq!(
        k,
        vec![
            TokenKind::Fn,
            TokenKind::Let,
            TokenKind::Var,
            TokenKind::Export,
            TokenKind::If,
            TokenKind::Else,
            TokenKind::While,
            TokenKind::For,
            TokenKind::In,
            TokenKind::Return,
            TokenKind::Break,
            TokenKind::Continue,
            TokenKind::True,
            TokenKind::False,
            TokenKind::And,
            TokenKind::Or,
            TokenKind::Not,
            TokenKind::SelfKw,
            TokenKind::Eof
        ]
    );
}

#[test]
fn lexes_every_operator_and_punctuation() {
    let k = kinds("+ - * / % = == != < <= > >= += -= *= /= %= ( ) { } [ ] , . .. : ; ->");
    assert_eq!(
        k,
        vec![
            TokenKind::Plus,
            TokenKind::Minus,
            TokenKind::Star,
            TokenKind::Slash,
            TokenKind::Percent,
            TokenKind::Assign,
            TokenKind::EqEq,
            TokenKind::NotEq,
            TokenKind::Lt,
            TokenKind::Le,
            TokenKind::Gt,
            TokenKind::Ge,
            TokenKind::PlusAssign,
            TokenKind::MinusAssign,
            TokenKind::StarAssign,
            TokenKind::SlashAssign,
            TokenKind::PercentAssign,
            TokenKind::LParen,
            TokenKind::RParen,
            TokenKind::LBrace,
            TokenKind::RBrace,
            TokenKind::LBracket,
            TokenKind::RBracket,
            TokenKind::Comma,
            TokenKind::Dot,
            TokenKind::DotDot,
            TokenKind::Colon,
            TokenKind::Semi,
            TokenKind::Arrow,
            TokenKind::Eof
        ]
    );
}

#[test]
fn lexes_identifiers_and_literals() {
    assert_eq!(
        kinds("_a b2 snake_case \"s\" 12 3.5 .25 7. 1e3 1E-2 1_000_000 0xFF 0b1010"),
        vec![
            TokenKind::Ident("_a".into()),
            TokenKind::Ident("b2".into()),
            TokenKind::Ident("snake_case".into()),
            TokenKind::Str("s".into()),
            TokenKind::Int(12),
            TokenKind::Float(3.5),
            TokenKind::Float(0.25),
            TokenKind::Float(7.0),
            TokenKind::Float(1000.0),
            TokenKind::Float(0.01),
            TokenKind::Int(1_000_000),
            TokenKind::Int(255),
            TokenKind::Int(10),
            TokenKind::Eof
        ]
    );
}

#[test]
fn comments_are_skipped_including_nested_block_comments() {
    assert_eq!(
        kinds("a // line comment\n/* block /* nested */ still comment */ b"),
        vec![
            TokenKind::Ident("a".into()),
            TokenKind::Newline,
            TokenKind::Ident("b".into()),
            TokenKind::Eof
        ]
    );
    assert_eq!(
        kinds("a /* multi\nline */ b"),
        vec![
            TokenKind::Ident("a".into()),
            TokenKind::Ident("b".into()),
            TokenKind::Eof
        ]
    );
}

#[test]
fn crlf_line_endings() {
    let (toks, d) = tokenize("a\r\nb\r\n");
    assert!(d.is_empty());
    assert_eq!(toks[2].kind, TokenKind::Ident("b".into()));
    assert_eq!((toks[2].span.line, toks[2].span.col), (2, 1));
}

#[test]
fn lexer_errors() {
    let d = lex_errors("let s = \"abc");
    assert_eq!(d[0].message, "unterminated string literal");
    assert_eq!((d[0].span.line, d[0].span.col), (1, 9));
    let d = lex_errors("let s = \"abc\nlet t = 1");
    assert_eq!(d[0].message, "unterminated string literal");
    let d = lex_errors("a /* never closed");
    assert_eq!(d[0].message, "unterminated block comment");
    assert_eq!((d[0].span.line, d[0].span.col), (1, 3));
    let d = lex_errors("a @ b # c");
    assert_eq!(d.len(), 2);
    assert_eq!(d[0].message, "unexpected character `@`");
    assert_eq!(d[1].message, "unexpected character `#`");
    assert_eq!(lex_errors("a && b")[0].message, "use `and` instead of `&&`");
    assert_eq!(lex_errors("a || b")[0].message, "use `or` instead of `||`");
    assert_eq!(
        lex_errors("!a")[0].message,
        "use `not` instead of `!` for logical negation"
    );
    assert!(lex_errors("1.5x")[0].message.contains("invalid suffix `x`"));
}

#[test]
fn lexer_errors_surface_through_compile() {
    assert_error(
        "fn f() {\n    let s = \"oops\n}",
        "unterminated string literal",
        2,
        13,
    );
}

// ---------------------------------------------------------------------------
// Parser: expressions
// ---------------------------------------------------------------------------

#[test]
fn precedence_of_arithmetic() {
    let ExprKind::Binary(BinaryOp::Sub, lhs, _) = expr("a + b * c - d") else {
        panic!()
    };
    let ExprKind::Binary(BinaryOp::Add, _, mul) = lhs.kind else {
        panic!()
    };
    assert!(matches!(mul.kind, ExprKind::Binary(BinaryOp::Mul, _, _)));
    let ExprKind::Binary(BinaryOp::Mul, neg, _) = expr("-a * b") else {
        panic!()
    };
    assert!(matches!(neg.kind, ExprKind::Unary(UnaryOp::Neg, _)));
    let ExprKind::Binary(BinaryOp::Rem, _, _) = expr("a * b % c") else {
        panic!()
    };
}

#[test]
fn precedence_of_logic_and_comparison() {
    let ExprKind::Binary(BinaryOp::Or, _, rhs) = expr("a or b and c") else {
        panic!()
    };
    assert!(matches!(rhs.kind, ExprKind::Binary(BinaryOp::And, _, _)));
    let ExprKind::Unary(UnaryOp::Not, inner) = expr("not a == b") else {
        panic!()
    };
    assert!(matches!(inner.kind, ExprKind::Binary(BinaryOp::Eq, _, _)));
    let ExprKind::Binary(BinaryOp::Lt, l, r) = expr("a + 1 < b * 2") else {
        panic!()
    };
    assert!(matches!(l.kind, ExprKind::Binary(BinaryOp::Add, _, _)));
    assert!(matches!(r.kind, ExprKind::Binary(BinaryOp::Mul, _, _)));
    let ExprKind::Binary(BinaryOp::And, l, _) = expr("a < b and b >= c") else {
        panic!()
    };
    assert!(matches!(l.kind, ExprKind::Binary(BinaryOp::Lt, _, _)));
}

#[test]
fn postfix_chains() {
    let ExprKind::Field { object, field } = expr("a.b().c[0].d") else {
        panic!()
    };
    assert_eq!(field.name, "d");
    let ExprKind::Index { object, .. } = object.kind else {
        panic!()
    };
    let ExprKind::Field { object, field } = object.kind else {
        panic!()
    };
    assert_eq!(field.name, "c");
    assert!(matches!(object.kind, ExprKind::MethodCall { .. }));
    assert!(matches!(expr("[1, 2, 3,]"), ExprKind::Array(v) if v.len() == 3));
    assert!(matches!(expr("f(1, 2,)"), ExprKind::Call { args, .. } if args.len() == 2));
    assert!(matches!(expr("self.position"), ExprKind::Field { .. }));
    assert!(matches!(expr("(1)"), ExprKind::Int(1)));
}

#[test]
fn comparison_chaining_is_an_error() {
    let d = parse_errors("fn f() {\n    x = a < b < c\n}");
    assert_eq!(d[0].message, "comparison operators cannot be chained");
    assert_eq!((d[0].span.line, d[0].span.col), (2, 15));
    assert!(d[0].notes[0].contains("and"));
}

// ---------------------------------------------------------------------------
// Parser: statements and items
// ---------------------------------------------------------------------------

#[test]
fn parses_every_statement_kind() {
    assert!(matches!(
        first_stmt("let a = 1"),
        StmtKind::Let { mutable: false, .. }
    ));
    assert!(matches!(
        first_stmt("var a: int"),
        StmtKind::Let {
            mutable: true,
            init: None,
            ..
        }
    ));
    assert!(matches!(first_stmt("a += 1"), StmtKind::Assign { .. }));
    assert!(matches!(first_stmt("f()"), StmtKind::Expr(_)));
    assert!(
        matches!(first_stmt("if a { } else if b { } else { }"), StmtKind::If { branches, else_block: Some(_) } if branches.len() == 2)
    );
    assert!(matches!(first_stmt("while a { }"), StmtKind::While { .. }));
    assert!(matches!(
        first_stmt("for i in 0..10 { }"),
        StmtKind::For {
            iter: ForIter::Range(..),
            ..
        }
    ));
    assert!(matches!(
        first_stmt("for x in xs { }"),
        StmtKind::For {
            iter: ForIter::Each(_),
            ..
        }
    ));
    assert!(matches!(first_stmt("return"), StmtKind::Return(None)));
    assert!(matches!(first_stmt("return 1"), StmtKind::Return(Some(_))));
    assert!(matches!(first_stmt("break"), StmtKind::Break));
    assert!(matches!(first_stmt("continue"), StmtKind::Continue));
    assert!(matches!(first_stmt("{ }"), StmtKind::Block(_)));
}

#[test]
fn parses_items() {
    let p = parse_ok(
        "export var speed: float = 5.0\nexport var target: entity\nvar timer = 0.0\nlet G = 9.81\nfn helper(a: float, b: [int],) -> float { return a }\nfn on_start() { }",
    );
    assert_eq!(p.items.len(), 6);
    let Item::Global(g) = &p.items[0] else {
        panic!()
    };
    assert!(g.export && g.mutable && g.ty.is_some() && g.init.is_some());
    let Item::Global(g) = &p.items[3] else {
        panic!()
    };
    assert!(!g.export && !g.mutable);
    let Item::Fn(f) = &p.items[4] else { panic!() };
    assert_eq!(f.params.len(), 2);
    assert!(f.ret.is_some());
}

#[test]
fn newline_rules() {
    // Continuation after binary operators, commas and `=`; Allman braces;
    // `else` on its own line; `;` separators.
    let src = "
fn f(a: int,
     b: int) -> int
{
    let x = a +
        b
    let y =
        x * 2
    let z = max2(
        x,
        y
    )
    var r = 0; r += 1; r += 2
    if x > 100
    {
        r = 1
    }
    else
    {
        r += z
    }
    return r
}
fn max2(a: int, b: int) -> int { if a > b { return a } else { return b } }
";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("f", &[Value::Int(1), Value::Int(2)]),
        Value::Int(9)
    );
}

#[test]
fn statements_need_terminators() {
    let d = parse_errors("fn f() {\n    let a = 1 let b = 2\n}");
    assert_eq!(
        d[0].message,
        "expected newline or `;` after statement, found `let`"
    );
    assert_eq!((d[0].span.line, d[0].span.col), (2, 15));
}

#[test]
fn syntax_error_messages() {
    let cases: &[(&str, &str, u32, u32)] = &[
        (
            "x = 1",
            "expected `fn`, `var`, `let` or `export` at top level, found identifier `x`",
            1,
            1,
        ),
        (
            "fn f() {\n    fn g() { }\n}",
            "nested functions are not supported",
            2,
            5,
        ),
        (
            "fn f() {\n    export var a = 1\n}",
            "`export` is only allowed on top-level variables",
            2,
            5,
        ),
        ("fn f(a) { }", "parameter `a` needs a type annotation", 1, 7),
        (
            "fn f() {\n    let a = )\n}",
            "expected expression, found `)`",
            2,
            13,
        ),
        (
            "fn f() {\n    let g = fn(x: int) x\n}",
            "expected `{` or `=>` after the lambda's parameters",
            2,
            24,
        ),
        ("fn () { }", "expected function name, found `(`", 1, 4),
        (
            "fn if() { }",
            "expected function name, found `if` (keywords cannot be used as names)",
            1,
            4,
        ),
        (
            "fn f() {\n    let a = [1, 2\n}",
            "expected `]`, found `}`",
            3,
            1,
        ),
        (
            "export fn f() { }",
            "expected `var` after `export`, found `fn`",
            1,
            8,
        ),
        (
            "export let A = 1",
            "exported variables must be declared with `var`, not `let`",
            1,
            8,
        ),
        (
            "fn f() {\n    for in xs { }\n}",
            "expected loop variable name, found `in`",
            2,
            9,
        ),
        (
            "fn f() {\n    let a: = 1\n}",
            "expected a type, found `=`",
            2,
            12,
        ),
        (
            "fn f() {\n    x = 99999999999999999999\n}",
            "integer literal is too large",
            2,
            9,
        ),
        (
            "fn f() {\n    x = a.\n}",
            "expected field or method name after `.`, found newline",
            2,
            11,
        ),
    ];
    for (src, msg, line, col) in cases {
        let d = parse_errors(src);
        let found = d
            .iter()
            .find(|d| d.message.contains(msg))
            .unwrap_or_else(|| panic!("no {msg:?} for {src:?}; got {d:#?}"));
        assert_eq!((found.span.line, found.span.col), (*line, *col), "{src:?}");
    }
}

#[test]
fn unclosed_brace_is_reported_at_the_opening_brace() {
    let d = parse_errors("fn f() {\n    if true {\n        x = 1\n");
    let msgs: Vec<_> = d
        .iter()
        .map(|d| (d.message.as_str(), d.span.line))
        .collect();
    assert_eq!(msgs, vec![("unclosed `{`", 2), ("unclosed `{`", 1)]);
}

#[test]
fn recovery_reports_multiple_errors() {
    let src = "
fn a() {
    let x = )
    let y = 1
    y = = 2
    let z = 3 4
}
var g = ]
fn b() {
    let ok = 1
    let bad = (1 +
}
fn c() { return 1 }
";
    let (program, diags) = parse(src);
    assert!(diags.len() >= 5, "{diags:#?}");
    let lines: Vec<u32> = diags.iter().map(|d| d.span.line).collect();
    for expected in [3, 5, 6, 8] {
        assert!(
            lines.contains(&expected),
            "missing error on line {expected}: {diags:#?}"
        );
    }
    // Items after the errors were still parsed.
    let names: Vec<String> = program
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Fn(f) => Some(f.name.name.clone()),
            Item::Global(_) => None,
        })
        .collect();
    assert!(names.contains(&"c".to_string()), "{names:?}");
    // The compiler surfaces all of them at once.
    let errs = compile_errs(src);
    assert!(errs.len() >= 5);
}

#[test]
fn nesting_limits_produce_diagnostics_not_crashes() {
    let deep = format!(
        "fn f() {{\n    x = {}1{}\n}}",
        "(".repeat(5000),
        ")".repeat(5000)
    );
    let d = compile_errs(&deep);
    assert!(d[0].message.contains("nested too deeply"), "{d:?}");
    let long = format!("fn f() {{\n    x = 1{}\n}}", " + 1".repeat(50_000));
    let d = compile_errs(&long);
    assert!(d[0].message.contains("too complex"), "{d:?}");
    let blocks = format!("fn f() {{\n{}{}\n}}", "{".repeat(5000), "}".repeat(5000));
    let d = compile_errs(&blocks);
    assert!(d.iter().any(|d| d.message.contains("nested too deeply")));
    let unary = format!("fn f() {{\n    x = {}1\n}}", "- ".repeat(5000));
    assert!(
        compile_errs(&unary)[0]
            .message
            .contains("nested too deeply")
    );
    let nots = format!("fn f() {{\n    x = {}true\n}}", "not ".repeat(5000));
    assert!(compile_errs(&nots)[0].message.contains("nested too deeply"));
    let types = format!("var a: {}int{}", "[".repeat(5000), "]".repeat(5000));
    assert!(
        compile_errs(&types)[0]
            .message
            .contains("nested too deeply")
    );
    let fields = format!("fn f() {{\n    x = a{}\n}}", ".b".repeat(5000));
    assert!(compile_errs(&fields)[0].message.contains("too complex"));
    let elif = format!(
        "fn f(x: int) -> int {{\n    if x == 0 {{ return 0 }}{} else {{ return -1 }}\n}}",
        (1..3000)
            .map(|i| format!(" else if x == {i} {{ return {i} }}"))
            .collect::<String>()
    );
    // Long `else if` chains are flat, not nested: this compiles and runs.
    let mut h = Harness::new(&elif);
    assert_eq!(h.call_ok("f", &[Value::Int(2999)]), Value::Int(2999));
    assert_eq!(h.call_ok("f", &[Value::Int(5000)]), Value::Int(-1));
}

#[test]
fn diagnostics_render_like_rustc() {
    let src = "fn f() {\n    let a = nope + 1\n}\n";
    let d = compile_errs(src);
    let rendered = d[0].render(src, "scripts/player.spark");
    assert_eq!(
        rendered,
        "error: unknown variable `nope`\n --> scripts/player.spark:2:13\n  |\n2 |     let a = nope + 1\n  |             ^^^^\n"
    );
}

//! Lexical analysis: turns source text into [`Token`]s.
//!
//! The lexer never fails: malformed input produces [`Diagnostic`]s and the
//! lexer recovers by skipping the offending characters, so the parser can
//! still report further errors.
//!
//! Newlines are significant statement terminators. They are emitted as
//! [`TokenKind::Newline`] except inside `(...)` and `[...]`, where they are
//! suppressed. Consecutive newlines collapse into a single token.

use crate::diagnostic::Diagnostic;
use crate::span::Span;
use std::fmt;

/// The kind (and payload) of a token.
#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    /// Integer literal (always non-negative; the parser handles `-`).
    Int(u64),
    /// Floating point literal.
    Float(f64),
    /// String literal with escapes already processed.
    Str(String),
    /// Identifier.
    Ident(String),

    /// `fn`
    Fn,
    /// `let`
    Let,
    /// `var`
    Var,
    /// `export`
    Export,
    /// `if`
    If,
    /// `else`
    Else,
    /// `while`
    While,
    /// `for`
    For,
    /// `in`
    In,
    /// `return`
    Return,
    /// `break`
    Break,
    /// `continue`
    Continue,
    /// `true`
    True,
    /// `false`
    False,
    /// `and`
    And,
    /// `or`
    Or,
    /// `not`
    Not,
    /// `self`
    SelfKw,
    /// `struct`
    Struct,
    /// `enum`
    Enum,
    /// `match`
    Match,
    /// `import`
    Import,
    /// `const`
    Const,

    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `*`
    Star,
    /// `/`
    Slash,
    /// `%`
    Percent,
    /// `=`
    Assign,
    /// `==`
    EqEq,
    /// `!=`
    NotEq,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `+=`
    PlusAssign,
    /// `-=`
    MinusAssign,
    /// `*=`
    StarAssign,
    /// `/=`
    SlashAssign,
    /// `%=`
    PercentAssign,
    /// `&`
    Amp,
    /// `^`
    Caret,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
    /// `&=`
    AmpAssign,
    /// `|=`
    PipeAssign,
    /// `^=`
    CaretAssign,
    /// `<<=`
    ShlAssign,
    /// `>>=`
    ShrAssign,
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `,`
    Comma,
    /// `.`
    Dot,
    /// `..`
    DotDot,
    /// `:`
    Colon,
    /// `;`
    Semi,
    /// `->`
    Arrow,
    /// `=>`
    FatArrow,
    /// `|`
    Pipe,
    /// Start of a format string (`f"`).
    FStrStart,
    /// End of a format string (the closing `"`).
    FStrEnd,
    /// `{` opening an interpolated expression inside a format string.
    InterpStart,
    /// `}` closing an interpolated expression inside a format string.
    InterpEnd,
    /// The format specification after `:` in an interpolation
    /// (`{x:.2}` → `.2`).
    FmtSpec(String),
    /// A significant line break.
    Newline,
    /// End of input (always the last token).
    Eof,
}

impl TokenKind {
    /// Looks up the keyword for an identifier-like word.
    #[must_use]
    pub fn keyword(word: &str) -> Option<TokenKind> {
        // Dispatch on the first byte so that the (very common) identifiers
        // are rejected after at most a few comparisons.
        let kw = |k: &str, t: TokenKind| (word == k).then_some(t);
        match word.as_bytes().first()? {
            b'a' => kw("and", TokenKind::And),
            b'b' => kw("break", TokenKind::Break),
            b'c' => match word {
                "continue" => Some(TokenKind::Continue),
                "const" => Some(TokenKind::Const),
                _ => None,
            },
            b'e' => match word {
                "else" => Some(TokenKind::Else),
                "export" => Some(TokenKind::Export),
                "enum" => Some(TokenKind::Enum),
                _ => None,
            },
            b'f' => match word {
                "fn" => Some(TokenKind::Fn),
                "for" => Some(TokenKind::For),
                "false" => Some(TokenKind::False),
                _ => None,
            },
            b'i' => match word {
                "if" => Some(TokenKind::If),
                "in" => Some(TokenKind::In),
                "import" => Some(TokenKind::Import),
                _ => None,
            },
            b'l' => kw("let", TokenKind::Let),
            b'm' => kw("match", TokenKind::Match),
            b'n' => kw("not", TokenKind::Not),
            b'o' => kw("or", TokenKind::Or),
            b'r' => kw("return", TokenKind::Return),
            b's' => match word {
                "self" => Some(TokenKind::SelfKw),
                "struct" => Some(TokenKind::Struct),
                _ => None,
            },
            b't' => kw("true", TokenKind::True),
            b'v' => kw("var", TokenKind::Var),
            b'w' => kw("while", TokenKind::While),
            _ => None,
        }
    }

    /// Human readable description used in diagnostics.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            TokenKind::Int(v) => format!("integer `{v}`"),
            TokenKind::Float(v) => format!("float `{v:?}`"),
            TokenKind::Str(_) => "string literal".to_string(),
            TokenKind::Ident(name) => format!("identifier `{name}`"),
            TokenKind::FStrStart => "format string".to_string(),
            TokenKind::FStrEnd => "end of format string".to_string(),
            TokenKind::InterpStart => "`{` in format string".to_string(),
            TokenKind::InterpEnd => "`}` in format string".to_string(),
            TokenKind::FmtSpec(s) => format!("format specification `{s}`"),
            TokenKind::Newline => "newline".to_string(),
            TokenKind::Eof => "end of file".to_string(),
            other => format!("`{}`", other.symbol()),
        }
    }

    /// The literal spelling of punctuation and keyword tokens.
    #[must_use]
    pub fn symbol(&self) -> &'static str {
        match self {
            TokenKind::Fn => "fn",
            TokenKind::Let => "let",
            TokenKind::Var => "var",
            TokenKind::Export => "export",
            TokenKind::If => "if",
            TokenKind::Else => "else",
            TokenKind::While => "while",
            TokenKind::For => "for",
            TokenKind::In => "in",
            TokenKind::Return => "return",
            TokenKind::Break => "break",
            TokenKind::Continue => "continue",
            TokenKind::True => "true",
            TokenKind::False => "false",
            TokenKind::And => "and",
            TokenKind::Or => "or",
            TokenKind::Not => "not",
            TokenKind::SelfKw => "self",
            TokenKind::Struct => "struct",
            TokenKind::Enum => "enum",
            TokenKind::Match => "match",
            TokenKind::Import => "import",
            TokenKind::Const => "const",
            TokenKind::Plus => "+",
            TokenKind::Minus => "-",
            TokenKind::Star => "*",
            TokenKind::Slash => "/",
            TokenKind::Percent => "%",
            TokenKind::Assign => "=",
            TokenKind::EqEq => "==",
            TokenKind::NotEq => "!=",
            TokenKind::Lt => "<",
            TokenKind::Le => "<=",
            TokenKind::Gt => ">",
            TokenKind::Ge => ">=",
            TokenKind::PlusAssign => "+=",
            TokenKind::MinusAssign => "-=",
            TokenKind::StarAssign => "*=",
            TokenKind::SlashAssign => "/=",
            TokenKind::PercentAssign => "%=",
            TokenKind::Amp => "&",
            TokenKind::Caret => "^",
            TokenKind::Shl => "<<",
            TokenKind::Shr => ">>",
            TokenKind::AmpAssign => "&=",
            TokenKind::PipeAssign => "|=",
            TokenKind::CaretAssign => "^=",
            TokenKind::ShlAssign => "<<=",
            TokenKind::ShrAssign => ">>=",
            TokenKind::LParen => "(",
            TokenKind::RParen => ")",
            TokenKind::LBrace => "{",
            TokenKind::RBrace => "}",
            TokenKind::LBracket => "[",
            TokenKind::RBracket => "]",
            TokenKind::Comma => ",",
            TokenKind::Dot => ".",
            TokenKind::DotDot => "..",
            TokenKind::Colon => ":",
            TokenKind::Semi => ";",
            TokenKind::Arrow => "->",
            TokenKind::FatArrow => "=>",
            TokenKind::Pipe => "|",
            TokenKind::FStrStart => "f\"",
            TokenKind::FStrEnd => "\"",
            TokenKind::InterpStart => "{",
            TokenKind::InterpEnd => "}",
            TokenKind::FmtSpec(_) => "<format spec>",
            TokenKind::Newline => "\\n",
            TokenKind::Eof => "<eof>",
            TokenKind::Int(_) => "<int>",
            TokenKind::Float(_) => "<float>",
            TokenKind::Str(_) => "<string>",
            TokenKind::Ident(_) => "<ident>",
        }
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

/// A token with its source location.
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    /// What the token is.
    pub kind: TokenKind,
    /// Where it is.
    pub span: Span,
}

/// Tokenizes `source`.
///
/// Always returns a token list terminated by [`TokenKind::Eof`], plus any
/// lexical diagnostics encountered.
#[must_use]
pub fn tokenize(source: &str) -> (Vec<Token>, Vec<Diagnostic>) {
    let mut lexer = Lexer {
        src: source,
        bytes: source.as_bytes(),
        pos: 0,
        line: 1,
        col: 1,
        tokens: Vec::with_capacity(source.len() / 3 + 1),
        diags: Vec::new(),
        brackets: Vec::new(),
        open_counts: [0; 3],
        fstring_depth: 0,
    };
    lexer.run();
    (lexer.tokens, lexer.diags)
}

/// Maximum nesting of format strings inside interpolations
/// (`f"{f"{x}"}"`), which bounds the lexer's recursion.
const MAX_FSTRING_NESTING: u32 = 8;

struct Lexer<'s> {
    src: &'s str,
    bytes: &'s [u8],
    pos: usize,
    line: u32,
    col: u32,
    tokens: Vec<Token>,
    diags: Vec<Diagnostic>,
    /// Stack of open brackets (`(`, `[`, `{`) for newline suppression.
    brackets: Vec<u8>,
    /// Number of `(`, `[` and `{` currently on `brackets`, so that a closer
    /// without any matching opener is rejected in O(1) (keeps lexing linear
    /// even for adversarial input such as `((((...}}}}`).
    open_counts: [usize; 3],
    /// Current nesting of format strings (bounded by
    /// [`MAX_FSTRING_NESTING`]).
    fstring_depth: u32,
}

fn bracket_slot(b: u8) -> usize {
    match b {
        b'(' => 0,
        b'[' => 1,
        _ => 2,
    }
}

#[derive(Clone, Copy)]
struct Mark {
    pos: usize,
    line: u32,
    col: u32,
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

impl Lexer<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else if b & 0xC0 != 0x80 {
            self.col += 1;
        }
        Some(b)
    }

    fn bump_char(&mut self) -> Option<char> {
        let c = self.src.get(self.pos..)?.chars().next()?;
        for _ in 0..c.len_utf8() {
            self.bump();
        }
        Some(c)
    }

    fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            line: self.line,
            col: self.col,
        }
    }

    fn span_from(&self, m: Mark) -> Span {
        Span::new(clamp_u32(m.pos), clamp_u32(self.pos), m.line, m.col)
    }

    fn push(&mut self, kind: TokenKind, m: Mark) {
        let span = self.span_from(m);
        self.tokens.push(Token { kind, span });
    }

    fn error(&mut self, msg: impl Into<String>, span: Span) {
        // Stop collecting once the compiler would truncate anyway; one extra
        // diagnostic lets it report "too many errors".
        if self.diags.len() <= crate::MAX_DIAGNOSTICS {
            self.diags.push(Diagnostic::error(msg, span));
        }
    }

    fn run(&mut self) {
        while let Some(b) = self.peek() {
            self.token(b);
        }
        let m = self.mark();
        self.push(TokenKind::Eof, m);
    }

    /// Lexes one token (or skips whitespace/comments) starting with byte `b`.
    #[inline(always)]
    fn token(&mut self, b: u8) {
        let m = self.mark();
        match b {
            b' ' | b'\t' | b'\r' => {
                self.bump();
            }
            b'\n' => {
                self.bump();
                let suppressed = matches!(self.brackets.last(), Some(b'(' | b'['));
                let redundant = matches!(
                    self.tokens.last().map(|t| &t.kind),
                    None | Some(TokenKind::Newline)
                );
                if !suppressed && !redundant {
                    self.push(TokenKind::Newline, m);
                }
            }
            b'/' if self.peek_at(1) == Some(b'/') => {
                while let Some(c) = self.peek() {
                    if c == b'\n' {
                        break;
                    }
                    self.bump();
                }
            }
            b'/' if self.peek_at(1) == Some(b'*') => self.block_comment(m),
            b'"' => self.string(m),
            b'f' if self.peek_at(1) == Some(b'"') => self.format_string(m),
            b'0'..=b'9' => self.number(m),
            b'.' if matches!(self.peek_at(1), Some(b'0'..=b'9')) => self.number(m),
            _ if is_ident_start(b) => self.ident(m),
            _ => self.punct(m, b),
        }
    }

    /// Lexes `f"text {expr} {x:.2} {{literal}}"`.
    ///
    /// Emits `FStrStart`, then `Str` tokens for literal text and
    /// `InterpStart`, the expression's tokens, an optional `FmtSpec` and
    /// `InterpEnd` for every interpolation, and finally `FStrEnd`. Lexing the
    /// interpolated expressions inline keeps their spans exact.
    fn format_string(&mut self, m: Mark) {
        self.bump(); // f
        self.bump(); // "
        self.push(TokenKind::FStrStart, m);
        if self.fstring_depth >= MAX_FSTRING_NESTING {
            let span = self.span_from(m);
            self.error(
                format!("format strings are nested too deeply (the limit is {MAX_FSTRING_NESTING} levels)"),
                span,
            );
            self.skip_format_string();
            let end = self.mark();
            self.push(TokenKind::FStrEnd, end);
            return;
        }
        self.fstring_depth += 1;
        let mut text = String::new();
        let mut text_start = self.mark();
        loop {
            let Some(c) = self.peek() else {
                let span = self.span_from(m);
                self.error("unterminated format string", span);
                self.flush_text(&mut text, text_start);
                let end = self.mark();
                self.push(TokenKind::FStrEnd, end);
                break;
            };
            match c {
                b'"' => {
                    self.flush_text(&mut text, text_start);
                    let end = self.mark();
                    self.bump();
                    self.push(TokenKind::FStrEnd, end);
                    break;
                }
                b'\n' => {
                    let span = self.span_from(m);
                    self.error("unterminated format string", span);
                    self.flush_text(&mut text, text_start);
                    let end = self.mark();
                    self.push(TokenKind::FStrEnd, end);
                    break;
                }
                b'{' if self.peek_at(1) == Some(b'{') => {
                    self.bump();
                    self.bump();
                    text.push('{');
                }
                b'}' if self.peek_at(1) == Some(b'}') => {
                    self.bump();
                    self.bump();
                    text.push('}');
                }
                b'}' => {
                    let s = self.mark();
                    self.bump();
                    let span = self.span_from(s);
                    self.error(
                        "unmatched `}` in format string; write `}}` for a literal brace",
                        span,
                    );
                }
                b'{' => {
                    self.flush_text(&mut text, text_start);
                    let s = self.mark();
                    self.bump();
                    self.push(TokenKind::InterpStart, s);
                    if !self.interpolation(s) {
                        let end = self.mark();
                        self.push(TokenKind::FStrEnd, end);
                        break;
                    }
                    text_start = self.mark();
                }
                b'\\' => self.escape(&mut text),
                _ => {
                    if let Some(ch) = self.bump_char() {
                        text.push(ch);
                    }
                }
            }
        }
        self.fstring_depth -= 1;
    }

    /// Skips the rest of a format string that is nested too deeply, with an
    /// explicit stack instead of recursion, so that the enclosing format
    /// strings continue at the right place and report nothing more. Stops
    /// at the end of the line (the enclosing string reports that).
    fn skip_format_string(&mut self) {
        // `true`: format string text; `false`: inside `{ ... }`.
        let mut stack = vec![true];
        while let Some(&in_text) = stack.last() {
            let Some(c) = self.peek() else { return };
            if c == b'\n' {
                return;
            }
            match (in_text, c) {
                (true, b'"') | (false, b'}') => {
                    stack.pop();
                }
                (true, b'{' | b'}') if self.peek_at(1) == Some(c) => {
                    self.bump();
                }
                (true, b'{') | (false, b'{') => stack.push(false),
                (true, b'\\') => {
                    self.bump();
                }
                (false, b'f') if self.peek_at(1) == Some(b'"') => {
                    self.bump();
                    stack.push(true);
                }
                (false, b'"') => {
                    // A plain string inside an interpolation.
                    self.bump();
                    while let Some(s) = self.peek() {
                        if s == b'"' || s == b'\n' {
                            break;
                        }
                        if s == b'\\' {
                            self.bump();
                        }
                        self.bump();
                    }
                    if self.peek() != Some(b'"') {
                        return;
                    }
                }
                _ => {}
            }
            self.bump();
        }
    }

    /// Pushes the pending literal text of a format string as a `Str` token.
    fn flush_text(&mut self, text: &mut String, start: Mark) {
        if !text.is_empty() {
            let value = std::mem::take(text);
            self.push(TokenKind::Str(value), start);
        }
    }

    /// Lexes the tokens of one interpolated expression up to its closing
    /// `}`. Returns `false` if the format string ended early (an error was
    /// reported).
    fn interpolation(&mut self, open: Mark) -> bool {
        // Newlines are rejected below; the bracket keeps the shared
        // bracket stack consistent with the `}` that closes the expression.
        self.push_bracket(b'(');
        let mut depth = 0u32;
        let ok = loop {
            let Some(b) = self.peek() else {
                let span = self.span_from(open);
                self.error("unterminated interpolation in format string", span);
                break false;
            };
            match b {
                b'\n' => {
                    let span = self.span_from(open);
                    self.error(
                        "unterminated interpolation in format string (it must end on the same line)",
                        span,
                    );
                    break false;
                }
                b'}' if depth == 0 => {
                    let m = self.mark();
                    self.bump();
                    self.push(TokenKind::InterpEnd, m);
                    break true;
                }
                b':' if depth == 0 => {
                    let m = self.mark();
                    self.bump();
                    let start = self.pos;
                    while self
                        .peek()
                        .is_some_and(|c| !matches!(c, b'}' | b'"' | b'\n' | b'{'))
                    {
                        self.bump();
                    }
                    let spec = self.src[start..self.pos].to_string();
                    self.push(TokenKind::FmtSpec(spec), m);
                }
                b'{' => {
                    depth += 1;
                    self.token(b);
                }
                b'}' => {
                    depth -= 1;
                    self.token(b);
                }
                // `{items[\"sword\"]}`: quotes escaped out of habit (C#,
                // JSON, Python before 3.12). One error saying how to write
                // it, and the string is read as meant so nothing follows.
                b'\\' if self.peek_at(1) == Some(b'"') => self.escaped_quote_string(),
                _ => self.token(b),
            }
        };
        self.pop_bracket(b'(');
        ok
    }

    /// Reads `\"text\"` inside an interpolation as the string `text`, with
    /// one error: quotes inside `{ }` are written plainly
    /// (`f"{items["sword"]}"`), as in Python 3.12 and Spark's grammar.
    fn escaped_quote_string(&mut self) {
        let m = self.mark();
        self.bump(); // \
        self.bump(); // "
        let start = self.pos;
        let mut end = None;
        while let Some(c) = self.peek() {
            match c {
                b'\\' if self.peek_at(1) == Some(b'"') => {
                    end = Some(self.pos);
                    self.bump();
                    self.bump();
                    break;
                }
                b'"' | b'\n' => break,
                _ => {
                    self.bump_char();
                }
            }
        }
        let text = self.src[start..end.unwrap_or(self.pos)].to_string();
        let span = self.span_from(m);
        self.error(
            format!(
                "quotes inside `{{ }}` of a format string need no backslash: write \"{text}\", not \\\"{text}\\\""
            ),
            span,
        );
        self.push(TokenKind::Str(text), m);
    }

    fn block_comment(&mut self, m: Mark) {
        self.bump();
        self.bump();
        let mut depth = 1u32;
        while depth > 0 {
            match (self.peek(), self.peek_at(1)) {
                (Some(b'*'), Some(b'/')) => {
                    self.bump();
                    self.bump();
                    depth -= 1;
                }
                (Some(b'/'), Some(b'*')) => {
                    self.bump();
                    self.bump();
                    depth += 1;
                }
                (Some(_), _) => {
                    self.bump();
                }
                (None, _) => {
                    let span = Span::new(clamp_u32(m.pos), clamp_u32(m.pos + 2), m.line, m.col);
                    self.error("unterminated block comment", span);
                    return;
                }
            }
        }
    }

    fn ident(&mut self, m: Mark) {
        while self.peek().is_some_and(is_ident_continue) {
            self.bump();
        }
        let word = &self.src[m.pos..self.pos];
        let kind = TokenKind::keyword(word).unwrap_or_else(|| TokenKind::Ident(word.to_string()));
        self.push(kind, m);
    }

    fn string(&mut self, m: Mark) {
        self.bump(); // opening quote
        let mut value = String::new();
        loop {
            let Some(c) = self.peek() else {
                let span = self.span_from(m);
                self.error("unterminated string literal", span);
                break;
            };
            match c {
                b'"' => {
                    self.bump();
                    break;
                }
                b'\n' => {
                    let span = self.span_from(m);
                    self.error("unterminated string literal", span);
                    break;
                }
                b'\\' => self.escape(&mut value),
                _ => {
                    if let Some(ch) = self.bump_char() {
                        value.push(ch);
                    }
                }
            }
        }
        self.push(TokenKind::Str(value), m);
    }

    /// Lexes an escape sequence (the current byte is the backslash).
    fn escape(&mut self, value: &mut String) {
        let esc = self.mark();
        self.bump();
        match self.peek() {
            Some(b'n') => {
                self.bump();
                value.push('\n');
            }
            Some(b't') => {
                self.bump();
                value.push('\t');
            }
            Some(b'r') => {
                self.bump();
                value.push('\r');
            }
            Some(b'0') => {
                self.bump();
                value.push('\0');
            }
            Some(b'\\') => {
                self.bump();
                value.push('\\');
            }
            Some(b'"') => {
                self.bump();
                value.push('"');
            }
            Some(b'\'') => {
                self.bump();
                value.push('\'');
            }
            Some(b'u') => {
                self.bump();
                self.unicode_escape(esc, value);
            }
            Some(b'\n') | None => {
                // Let the caller report the unterminated string.
            }
            Some(_) => {
                let ch = self.bump_char().unwrap_or('?');
                let span = self.span_from(esc);
                self.error(format!("unknown escape sequence `\\{ch}`"), span);
            }
        }
    }

    /// Parses the `{XXXX}` part of a `\u{XXXX}` escape.
    fn unicode_escape(&mut self, esc: Mark, value: &mut String) {
        if self.peek() != Some(b'{') {
            let span = self.span_from(esc);
            self.error("invalid unicode escape: expected `\\u{XXXX}`", span);
            return;
        }
        self.bump();
        let digits_start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_hexdigit()) {
            self.bump();
        }
        let digits = &self.src[digits_start..self.pos];
        if self.peek() != Some(b'}') {
            let span = self.span_from(esc);
            self.error("invalid unicode escape: expected `\\u{XXXX}`", span);
            return;
        }
        self.bump();
        let span = self.span_from(esc);
        if digits.is_empty() || digits.len() > 6 {
            self.error("invalid unicode escape: expected 1 to 6 hex digits", span);
            return;
        }
        match u32::from_str_radix(digits, 16)
            .ok()
            .and_then(char::from_u32)
        {
            Some(ch) => value.push(ch),
            None => self.error(
                format!("invalid unicode escape: `{digits}` is not a valid code point"),
                span,
            ),
        }
    }

    fn number(&mut self, m: Mark) {
        // Hexadecimal / binary integers.
        if self.peek() == Some(b'0') && matches!(self.peek_at(1), Some(b'x' | b'X' | b'b' | b'B')) {
            let radix = if matches!(self.peek_at(1), Some(b'x' | b'X')) {
                16
            } else {
                2
            };
            self.bump();
            self.bump();
            let start = self.pos;
            while self
                .peek()
                .is_some_and(|b| b == b'_' || (b as char).is_digit(radix))
            {
                self.bump();
            }
            let digits: String = self.src[start..self.pos]
                .chars()
                .filter(|&c| c != '_')
                .collect();
            self.reject_suffix(m);
            let span = self.span_from(m);
            if digits.is_empty() {
                self.error("missing digits after integer base prefix", span);
                self.push(TokenKind::Int(0), m);
                return;
            }
            match u64::from_str_radix(&digits, radix) {
                Ok(v) => self.push(TokenKind::Int(v), m),
                Err(_) => {
                    self.error("integer literal is too large", span);
                    self.push(TokenKind::Int(0), m);
                }
            }
            return;
        }

        let mut is_float = false;
        while self.peek().is_some_and(|b| b.is_ascii_digit() || b == b'_') {
            self.bump();
        }
        if self.peek() == Some(b'.') {
            let next = self.peek_at(1);
            // `1..2` is a range and `1.foo` is a member access, not a float.
            let is_range = next == Some(b'.');
            let is_member = next.is_some_and(is_ident_start);
            if !is_range && !is_member {
                is_float = true;
                self.bump();
                while self.peek().is_some_and(|b| b.is_ascii_digit() || b == b'_') {
                    self.bump();
                }
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let has_digits = match self.peek_at(1) {
                Some(b'0'..=b'9') => true,
                Some(b'+' | b'-') => matches!(self.peek_at(2), Some(b'0'..=b'9')),
                _ => false,
            };
            if has_digits {
                is_float = true;
                self.bump();
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.bump();
                }
                while self.peek().is_some_and(|b| b.is_ascii_digit() || b == b'_') {
                    self.bump();
                }
            }
        }
        let text: String = self.src[m.pos..self.pos]
            .chars()
            .filter(|&c| c != '_')
            .collect();
        self.reject_suffix(m);
        let span = self.span_from(m);
        if is_float {
            let mut normalized = text;
            if normalized.starts_with('.') {
                normalized.insert(0, '0');
            }
            if let Some(dot) = normalized.find('.') {
                let after = normalized.as_bytes().get(dot + 1).copied();
                if !after.is_some_and(|b| b.is_ascii_digit()) {
                    normalized.insert(dot + 1, '0');
                }
            }
            match normalized.parse::<f64>() {
                Ok(v) => self.push(TokenKind::Float(v), m),
                Err(_) => {
                    self.error("invalid float literal", span);
                    self.push(TokenKind::Float(0.0), m);
                }
            }
        } else {
            match text.parse::<u64>() {
                Ok(v) => self.push(TokenKind::Int(v), m),
                Err(_) => {
                    self.error("integer literal is too large", span);
                    self.push(TokenKind::Int(0), m);
                }
            }
        }
    }

    /// Reports and skips identifier characters glued to a number (`12abc`).
    fn reject_suffix(&mut self, m: Mark) {
        if self.peek().is_some_and(is_ident_start) {
            let suffix_start = self.mark();
            while self.peek().is_some_and(is_ident_continue) {
                self.bump();
            }
            let suffix = self.src[suffix_start.pos..self.pos].to_string();
            let span = self.span_from(m);
            self.error(format!("invalid suffix `{suffix}` on number literal"), span);
        }
    }

    fn punct(&mut self, m: Mark, b: u8) {
        let next = self.peek_at(1);
        let third = self.peek_at(2);
        let (kind, len) = match (b, next) {
            (b'<', Some(b'<')) if third == Some(b'=') => (TokenKind::ShlAssign, 3),
            (b'>', Some(b'>')) if third == Some(b'=') => (TokenKind::ShrAssign, 3),
            (b'<', Some(b'<')) => (TokenKind::Shl, 2),
            (b'>', Some(b'>')) => (TokenKind::Shr, 2),
            (b'&', Some(b'=')) => (TokenKind::AmpAssign, 2),
            (b'|', Some(b'=')) => (TokenKind::PipeAssign, 2),
            (b'^', Some(b'=')) => (TokenKind::CaretAssign, 2),
            (b'+', Some(b'=')) => (TokenKind::PlusAssign, 2),
            (b'-', Some(b'=')) => (TokenKind::MinusAssign, 2),
            (b'*', Some(b'=')) => (TokenKind::StarAssign, 2),
            (b'/', Some(b'=')) => (TokenKind::SlashAssign, 2),
            (b'%', Some(b'=')) => (TokenKind::PercentAssign, 2),
            (b'=', Some(b'=')) => (TokenKind::EqEq, 2),
            (b'!', Some(b'=')) => (TokenKind::NotEq, 2),
            (b'<', Some(b'=')) => (TokenKind::Le, 2),
            (b'>', Some(b'=')) => (TokenKind::Ge, 2),
            (b'-', Some(b'>')) => (TokenKind::Arrow, 2),
            (b'=', Some(b'>')) => (TokenKind::FatArrow, 2),
            (b'.', Some(b'.')) => (TokenKind::DotDot, 2),
            (b'&', Some(b'&')) => (TokenKind::And, 2),
            (b'|', Some(b'|')) => (TokenKind::Or, 2),
            (b'+', _) => (TokenKind::Plus, 1),
            (b'-', _) => (TokenKind::Minus, 1),
            (b'*', _) => (TokenKind::Star, 1),
            (b'/', _) => (TokenKind::Slash, 1),
            (b'%', _) => (TokenKind::Percent, 1),
            (b'=', _) => (TokenKind::Assign, 1),
            (b'<', _) => (TokenKind::Lt, 1),
            (b'>', _) => (TokenKind::Gt, 1),
            (b'!', _) => (TokenKind::Not, 1),
            (b'|', _) => (TokenKind::Pipe, 1),
            (b'&', _) => (TokenKind::Amp, 1),
            (b'^', _) => (TokenKind::Caret, 1),
            (b'(', _) => (TokenKind::LParen, 1),
            (b')', _) => (TokenKind::RParen, 1),
            (b'{', _) => (TokenKind::LBrace, 1),
            (b'}', _) => (TokenKind::RBrace, 1),
            (b'[', _) => (TokenKind::LBracket, 1),
            (b']', _) => (TokenKind::RBracket, 1),
            (b',', _) => (TokenKind::Comma, 1),
            (b'.', _) => (TokenKind::Dot, 1),
            (b':', _) => (TokenKind::Colon, 1),
            (b';', _) => (TokenKind::Semi, 1),
            _ => {
                let ch = self.bump_char().unwrap_or('?');
                let span = self.span_from(m);
                self.error(format!("unexpected character `{ch}`"), span);
                return;
            }
        };
        for _ in 0..len {
            self.bump();
        }
        let span = self.span_from(m);
        match (b, len) {
            (b'&', 2) if kind == TokenKind::And => self.error("use `and` instead of `&&`", span),
            (b'|', 2) if kind == TokenKind::Or => self.error("use `or` instead of `||`", span),
            (b'!', 1) => self.error("use `not` instead of `!` for logical negation", span),
            _ => {}
        }
        match kind {
            TokenKind::LParen => self.push_bracket(b'('),
            TokenKind::LBracket => self.push_bracket(b'['),
            TokenKind::LBrace => self.push_bracket(b'{'),
            TokenKind::RParen => self.pop_bracket(b'('),
            TokenKind::RBracket => self.pop_bracket(b'['),
            TokenKind::RBrace => self.pop_bracket(b'{'),
            _ => {}
        }
        self.tokens.push(Token { kind, span });
    }

    /// Pops the matching opener; tolerates mismatches (the parser reports them).
    ///
    /// Amortized O(1): a search only happens when a matching opener exists,
    /// and every entry it scans past is removed.
    fn pop_bracket(&mut self, open: u8) {
        if self.open_counts[bracket_slot(open)] == 0 {
            return;
        }
        while let Some(b) = self.brackets.pop() {
            self.open_counts[bracket_slot(b)] -= 1;
            if b == open {
                break;
            }
        }
    }

    fn push_bracket(&mut self, open: u8) {
        self.brackets.push(open);
        self.open_counts[bracket_slot(open)] += 1;
    }
}

fn clamp_u32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<TokenKind> {
        let (toks, diags) = tokenize(src);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        toks.into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn empty_source_is_just_eof() {
        assert_eq!(kinds(""), vec![TokenKind::Eof]);
        assert_eq!(kinds("  \n\n // c\n"), vec![TokenKind::Eof]);
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds("1 1. .5 1e3 1.5e-3 1_000 0x1F 0b101 2E+2"),
            vec![
                TokenKind::Int(1),
                TokenKind::Float(1.0),
                TokenKind::Float(0.5),
                TokenKind::Float(1000.0),
                TokenKind::Float(0.0015),
                TokenKind::Int(1000),
                TokenKind::Int(31),
                TokenKind::Int(5),
                TokenKind::Float(200.0),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn range_and_member_after_int() {
        assert_eq!(
            kinds("0..10"),
            vec![
                TokenKind::Int(0),
                TokenKind::DotDot,
                TokenKind::Int(10),
                TokenKind::Eof
            ]
        );
        assert_eq!(
            kinds("1.x"),
            vec![
                TokenKind::Int(1),
                TokenKind::Dot,
                TokenKind::Ident("x".into()),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn newline_suppressed_in_parens_but_not_braces() {
        assert_eq!(
            kinds("f(1,\n2)\n{\na\n}"),
            vec![
                TokenKind::Ident("f".into()),
                TokenKind::LParen,
                TokenKind::Int(1),
                TokenKind::Comma,
                TokenKind::Int(2),
                TokenKind::RParen,
                TokenKind::Newline,
                TokenKind::LBrace,
                TokenKind::Newline,
                TokenKind::Ident("a".into()),
                TokenKind::Newline,
                TokenKind::RBrace,
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn line_and_column_tracking() {
        let (toks, _) = tokenize("a\n  bé c");
        assert_eq!(toks[0].span, Span::new(0, 1, 1, 1));
        assert_eq!(toks[2].span.line, 2);
        assert_eq!(toks[2].span.col, 3);
        // `bé` is 3 bytes but 2 columns wide.
        assert_eq!(toks[2].kind, TokenKind::Ident("b".into()));
    }

    #[test]
    fn invalid_suffix_and_big_ints() {
        let (_, d) = tokenize("12abc");
        assert_eq!(d.len(), 1);
        assert!(d[0].message.contains("invalid suffix `abc`"));
        let (_, d) = tokenize("99999999999999999999999");
        assert_eq!(d[0].message, "integer literal is too large");
        let (_, d) = tokenize("0x");
        assert_eq!(d[0].message, "missing digits after integer base prefix");
    }

    #[test]
    fn escapes() {
        assert_eq!(
            kinds(r#""a\n\t\r\0\\\"\'\u{41}\u{1F600}""#),
            vec![
                TokenKind::Str("a\n\t\r\0\\\"'A\u{1F600}".into()),
                TokenKind::Eof
            ]
        );
        let (_, d) = tokenize(r#""\q""#);
        assert_eq!(d[0].message, "unknown escape sequence `\\q`");
        let (_, d) = tokenize(r#""\u{110000}""#);
        assert!(d[0].message.contains("not a valid code point"));
        let (_, d) = tokenize(r#""\u41""#);
        assert!(d[0].message.contains("invalid unicode escape"));
    }

    #[test]
    fn new_keywords_and_punctuation() {
        assert_eq!(
            kinds("struct enum match import const => | step mut as"),
            vec![
                TokenKind::Struct,
                TokenKind::Enum,
                TokenKind::Match,
                TokenKind::Import,
                TokenKind::Const,
                TokenKind::FatArrow,
                TokenKind::Pipe,
                TokenKind::Ident("step".into()),
                TokenKind::Ident("mut".into()),
                TokenKind::Ident("as".into()),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn bitwise_operators() {
        use TokenKind as K;
        assert_eq!(
            kinds("& | ^ << >> &= |= ^= <<= >>= < <= > >= << = >>="),
            vec![
                K::Amp,
                K::Pipe,
                K::Caret,
                K::Shl,
                K::Shr,
                K::AmpAssign,
                K::PipeAssign,
                K::CaretAssign,
                K::ShlAssign,
                K::ShrAssign,
                K::Lt,
                K::Le,
                K::Gt,
                K::Ge,
                K::Shl,
                K::Assign,
                K::ShrAssign,
                K::Eof
            ]
        );
        // `&=` and `|=` are not mistaken for `&&` and `||`.
        assert!(tokenize("a &= b |= c").1.is_empty());
        assert_eq!(tokenize("a && b").1[0].message, "use `and` instead of `&&`");
        assert_eq!(tokenize("a || b").1[0].message, "use `or` instead of `||`");
    }

    #[test]
    fn format_strings() {
        assert_eq!(
            kinds(r#"f"hp {hp} / {max:.1} {{x}}""#),
            vec![
                TokenKind::FStrStart,
                TokenKind::Str("hp ".into()),
                TokenKind::InterpStart,
                TokenKind::Ident("hp".into()),
                TokenKind::InterpEnd,
                TokenKind::Str(" / ".into()),
                TokenKind::InterpStart,
                TokenKind::Ident("max".into()),
                TokenKind::FmtSpec(".1".into()),
                TokenKind::InterpEnd,
                TokenKind::Str(" {x}".into()),
                TokenKind::FStrEnd,
                TokenKind::Eof
            ]
        );
        // Nested strings, braces and format strings inside interpolations.
        let k = kinds(r#"f"{name + "!"} {m["k"]} {f"{x}"}""#);
        assert_eq!(k.iter().filter(|t| **t == TokenKind::FStrStart).count(), 2);
        assert!(k.contains(&TokenKind::Str("!".into())));
        // Spans of interpolated tokens point into the source.
        let (toks, _) = tokenize("f\"a{bc}\"");
        let bc = toks
            .iter()
            .find(|t| t.kind == TokenKind::Ident("bc".into()))
            .unwrap();
        assert_eq!((bc.span.start, bc.span.col), (4, 5));
    }

    #[test]
    fn escaped_quotes_in_an_interpolation_are_one_clear_error() {
        // Plain quotes inside `{}` are the way to write it (no error).
        let (toks, d) = tokenize(r#"f"Sword: {items["sword"]} {m.get("a", 0)}""#);
        assert!(d.is_empty(), "{d:?}");
        assert!(
            toks.iter()
                .any(|t| t.kind == TokenKind::Str("sword".into()))
        );
        // Backslash-escaped quotes: exactly one error, and the tokens are
        // what was meant, so nothing cascades.
        let src = "f\"Sword: {items[\\\"sword\\\"]} left\"\nlet x = 1";
        let (toks, d) = tokenize(src);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(
            d[0].message.contains("need no backslash"),
            "{}",
            d[0].message
        );
        assert!(
            d[0].message.contains(r#"write "sword""#),
            "{}",
            d[0].message
        );
        let (plain, _) = tokenize("f\"Sword: {items[\"sword\"]} left\"\nlet x = 1");
        let kinds = |t: &[Token]| t.iter().map(|t| t.kind.clone()).collect::<Vec<_>>();
        assert_eq!(kinds(&toks), kinds(&plain));
    }

    #[test]
    fn format_string_errors() {
        let (_, d) = tokenize("f\"abc");
        assert_eq!(d[0].message, "unterminated format string");
        let (_, d) = tokenize("f\"a{x\n\"");
        assert!(d[0].message.contains("unterminated interpolation"));
        let (_, d) = tokenize("f\"a}b\"");
        assert!(d[0].message.contains("unmatched `}`"));
        let deep = format!("{}x{}", "f\"{".repeat(20), "}\"".repeat(20));
        let (_, d) = tokenize(&deep);
        assert!(d.iter().any(|d| d.message.contains("nested too deeply")));
    }

    #[test]
    fn too_deep_format_strings_report_one_error_and_resynchronise() {
        // The skipped part holds strings, escapes, doubled braces and
        // nested blocks; lexing continues after the outermost string.
        let deep = format!(
            "{}f\"{{{{ \\\" {{ {{ \"}}\" }} }}\"{} y\nz",
            "f\"{".repeat(8),
            "}\"".repeat(8)
        );
        let (toks, d) = tokenize(&deep);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].message.contains("the limit is 8 levels"));
        let tail: Vec<&TokenKind> = toks.iter().rev().take(4).map(|t| &t.kind).collect();
        assert_eq!(
            tail,
            [
                &TokenKind::Eof,
                &TokenKind::Ident("z".into()),
                &TokenKind::Newline,
                &TokenKind::Ident("y".into())
            ]
        );
    }
}

//! The Spark source formatter: consistent indentation and whitespace,
//! never a different program.
//!
//! Editors ("Format Document" in VS Code, the language server's
//! `textDocument/formatting`) need one canonical layout so a team's
//! scripts look the same whoever wrote them. This formatter is
//! deliberately conservative: it only changes the whitespace *between
//! lines* — the indentation of each line, trailing spaces, runs of blank
//! lines (at most one is kept, none right after an opening or before a
//! closing bracket) and the final newline — and never touches the tokens or the
//! spacing inside a line. That makes it safe by construction: the token
//! stream before and after is identical (tests check this on every script
//! in the repository), so a formatted script always means exactly what it
//! meant before.
//!
//! Indentation follows the brackets: a line inside `{`, `(` or `[` is one
//! level (four spaces) deeper than the line that opened the innermost of
//! them, however many brackets that line opened; a line starting with a
//! closing bracket lines up with the line that opened it (`} else {`); a
//! line continuing an expression after a trailing binary operator (`a +`,
//! `x and`, `=`) is one level deeper. Lines inside a block comment are
//! left exactly as written. Scripts that do not lex, or whose brackets do
//! not balance, are not formatted (`None`): guessing at broken code would
//! only move the error.

use crate::lexer::{Token, TokenKind, tokenize};

/// Spaces per indentation level.
pub const INDENT: usize = 4;

fn is_open(k: &TokenKind) -> bool {
    matches!(
        k,
        TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace
    )
}

fn is_close(k: &TokenKind) -> bool {
    matches!(
        k,
        TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace
    )
}

fn closes(open: &TokenKind, close: &TokenKind) -> bool {
    matches!(
        (open, close),
        (TokenKind::LParen, TokenKind::RParen)
            | (TokenKind::LBracket, TokenKind::RBracket)
            | (TokenKind::LBrace, TokenKind::RBrace)
    )
}

/// Does a line ending with `k` continue on the next line (a binary
/// operator, after which the language ignores the newline)?
fn continues(k: &TokenKind) -> bool {
    use TokenKind as K;
    matches!(
        k,
        K::Plus
            | K::Minus
            | K::Star
            | K::Slash
            | K::Percent
            | K::Assign
            | K::EqEq
            | K::NotEq
            | K::Lt
            | K::Le
            | K::Gt
            | K::Ge
            | K::PlusAssign
            | K::MinusAssign
            | K::StarAssign
            | K::SlashAssign
            | K::PercentAssign
            | K::Amp
            | K::Caret
            | K::Shl
            | K::Shr
            | K::AmpAssign
            | K::PipeAssign
            | K::CaretAssign
            | K::ShlAssign
            | K::ShrAssign
            | K::Pipe
            | K::And
            | K::Or
            | K::Arrow
            | K::FatArrow
    )
}

/// Does `line` end with the `>` closing type arguments (`var s: Stack<int>`)
/// rather than a comparison operator? A `<` written right after a name
/// (`Stack<`) opens type arguments; `a < b` has a space.
fn ends_type_args(line: &[&Token]) -> bool {
    let mut open = 0usize;
    for (i, t) in line.iter().enumerate() {
        match t.kind {
            TokenKind::Lt
                if i > 0
                    && matches!(line[i - 1].kind, TokenKind::Ident(_))
                    && line[i - 1].span.end == t.span.start =>
            {
                open += 1;
            }
            TokenKind::Gt | TokenKind::Shr if open > 0 => {
                open = open.saturating_sub(if t.kind == TokenKind::Shr { 2 } else { 1 });
                if i + 1 == line.len() {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Byte ranges of the block comments of `source` (nested comments are one
/// range), found in the gaps between `tokens`.
fn block_comments(source: &str, tokens: &[Token]) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut gap_start = 0usize;
    let scan = |from: usize, to: usize, out: &mut Vec<(usize, usize)>| {
        let mut i = from;
        while i + 1 < to.max(from + 1) && i + 1 < bytes.len() {
            match (bytes[i], bytes[i + 1]) {
                (b'/', b'/') => {
                    while i < to && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
                (b'/', b'*') => {
                    let start = i;
                    let mut depth = 0usize;
                    while i < bytes.len() {
                        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                            depth += 1;
                            i += 2;
                        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                            depth -= 1;
                            i += 2;
                            if depth == 0 {
                                break;
                            }
                        } else {
                            i += 1;
                        }
                    }
                    out.push((start, i));
                }
                _ => i += 1,
            }
        }
    };
    for t in tokens {
        let (s, e) = (t.span.start as usize, t.span.end as usize);
        if s > gap_start {
            scan(gap_start, s, &mut out);
        }
        gap_start = gap_start.max(e);
    }
    scan(gap_start, source.len(), &mut out);
    out
}

/// Pushes an opening bracket (opened on a line at `level`) or pops the
/// one a closing bracket closes; `false` when they do not match.
fn track<'a>(stack: &mut Vec<(&'a TokenKind, usize)>, k: &'a TokenKind, level: usize) -> bool {
    if is_open(k) {
        stack.push((k, level));
    } else if is_close(k) {
        return matches!(stack.pop(), Some((open, _)) if closes(open, k));
    }
    true
}

/// Formats `source` (see the module docs). `None` when it does not lex
/// cleanly or its brackets do not balance; otherwise the formatted text,
/// which is `source` itself when nothing changes.
#[must_use]
pub fn format_source(source: &str) -> Option<String> {
    let (tokens, diags) = tokenize(source);
    if diags.iter().any(crate::Diagnostic::is_error) {
        return None;
    }
    let tokens: Vec<&Token> = tokens
        .iter()
        .filter(|t| !matches!(t.kind, TokenKind::Newline | TokenKind::Eof))
        .collect();
    let all: Vec<Token> = tokens.iter().map(|t| (*t).clone()).collect();
    let comments = block_comments(source, &all);
    let crlf = source.contains("\r\n");
    let newline = if crlf { "\r\n" } else { "\n" };

    // (bracket, indentation level of the line that opened it)
    let mut stack: Vec<(&TokenKind, usize)> = Vec::new();
    let mut next = 0usize; // next token
    let mut prev_last: Option<&TokenKind> = None; // last token of the previous code line
    let mut prev_type_args = false; // ... and it closed type arguments
    let mut out = String::with_capacity(source.len() + source.len() / 8);
    let mut blank_run = 0usize;
    let mut wrote_code = false;
    let mut line_start = 0usize;
    while line_start <= source.len() {
        let rest = &source[line_start..];
        let (line_len, has_nl) = match rest.find('\n') {
            Some(i) => (i, true),
            None => (rest.len(), false),
        };
        if !has_nl && rest.is_empty() {
            break;
        }
        let line_end = line_start + line_len;
        let raw = source[line_start..line_end]
            .strip_suffix('\r')
            .unwrap_or(&source[line_start..line_end]);
        // Tokens on this line.
        let first = next;
        while next < tokens.len() && (tokens[next].span.start as usize) < line_end.max(line_start) {
            next += 1;
        }
        let line_tokens = &tokens[first..next];
        let protected = comments
            .iter()
            .any(|&(a, b)| a < line_start && line_start < b);
        if protected {
            for t in line_tokens {
                if !track(&mut stack, &t.kind, 0) {
                    return None;
                }
            }
            if let Some(t) = line_tokens.last() {
                prev_last = Some(&t.kind);
                prev_type_args = ends_type_args(line_tokens);
            }
            out.push_str(raw);
            out.push_str(newline);
            blank_run = 0;
            wrote_code = true;
        } else if raw.trim().is_empty() {
            blank_run += 1;
        } else {
            let closers = line_tokens.iter().take_while(|t| is_close(&t.kind)).count();
            let level = if closers > 0 {
                // Lines up with the line that opened what it closes.
                stack.last().map_or(0, |&(_, l)| l)
            } else if line_tokens.is_empty() {
                // A comment: at the level of the code around it.
                stack.last().map_or(0, |&(_, l)| l + 1)
            } else {
                let cont = usize::from(prev_last.is_some_and(continues) && !prev_type_args);
                stack.last().map_or(0, |&(_, l)| l + 1) + cont
            };
            for t in line_tokens {
                if !track(&mut stack, &t.kind, level) {
                    return None;
                }
            }
            // One blank line at most, and none just inside a bracket.
            let after_open = prev_last.is_some_and(is_open);
            if wrote_code && blank_run > 0 && closers == 0 && !after_open {
                out.push_str(newline);
            }
            if let Some(t) = line_tokens.last() {
                prev_last = Some(&t.kind);
                prev_type_args = ends_type_args(line_tokens);
            }
            blank_run = 0;
            wrote_code = true;
            out.push_str(&" ".repeat(level * INDENT));
            out.push_str(raw.trim());
            out.push_str(newline);
        }
        if !has_nl {
            break;
        }
        line_start = line_end + 1;
    }
    if !stack.is_empty() || next != tokens.len() {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(s: &str) -> Vec<TokenKind> {
        tokenize(s)
            .0
            .into_iter()
            .map(|t| t.kind)
            .filter(|k| !matches!(k, TokenKind::Newline | TokenKind::Eof))
            .collect()
    }

    #[test]
    fn reindents_blocks_calls_and_continuations() {
        let src = "fn on_update(dt: float) {\n  if x > 1 {\n print(\"a\")\n      } else {\n  let v = foo(1,\n2)\n  let ok = a and\nb\n}   \n\n\n\n  // done\n}\n\n";
        let out = format_source(src).unwrap();
        assert_eq!(
            out,
            "fn on_update(dt: float) {\n    if x > 1 {\n        print(\"a\")\n    } else {\n        let v = foo(1,\n            2)\n        let ok = a and\n            b\n    }\n\n    // done\n}\n"
        );
        assert_eq!(format_source(&out).unwrap(), out, "idempotent");
        assert_eq!(kinds(src), kinds(&out));
    }

    #[test]
    fn a_line_ending_in_type_arguments_does_not_continue() {
        let src =
            "var s: Stack<int>\nvar t: Pair<int, Stack<str>>\nfn f() {\nlet big = a >\nb\n}\n";
        assert_eq!(
            format_source(src).unwrap(),
            "var s: Stack<int>\nvar t: Pair<int, Stack<str>>\nfn f() {\n    let big = a >\n        b\n}\n"
        );
    }

    #[test]
    fn several_brackets_on_one_line_indent_once() {
        let src = "fn f() {\nfoo(bar([\n1,\n]))\n}\n";
        assert_eq!(
            format_source(src).unwrap(),
            "fn f() {\n    foo(bar([\n        1,\n    ]))\n}\n"
        );
    }

    #[test]
    fn block_comments_and_crlf_are_kept() {
        let src = "/* keep\n      this */\nfn f() {\n\tx()  /* a\n  b */ y()\n}\n";
        let out = format_source(src).unwrap();
        assert_eq!(
            out,
            "/* keep\n      this */\nfn f() {\n    x()  /* a\n  b */ y()\n}\n"
        );
        let crlf = "fn f() {\r\n\tx()\r\n}\r\n";
        assert_eq!(format_source(crlf).unwrap(), "fn f() {\r\n    x()\r\n}\r\n");
    }

    #[test]
    fn broken_code_is_not_formatted() {
        assert!(format_source("fn f() {\n").is_none());
        assert!(format_source("fn f() )\n").is_none());
        assert!(format_source("let s = \"open\n").is_none());
        assert_eq!(format_source("").unwrap(), "");
    }
}

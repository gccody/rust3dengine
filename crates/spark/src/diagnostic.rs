//! Compile-time diagnostics (errors and warnings) and their rustc-style
//! rendering.

use crate::span::Span;
use std::fmt;

/// How serious a [`Diagnostic`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Severity {
    /// The program is invalid; compilation fails.
    Error,
    /// Suspicious but valid code; compilation succeeds.
    Warning,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        })
    }
}

/// A message about a region of source code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// Error or warning.
    pub severity: Severity,
    /// Primary message, e.g. ``unknown variable `x` ``.
    pub message: String,
    /// The source region the message is about.
    pub span: Span,
    /// Additional free-form notes rendered below the snippet.
    pub notes: Vec<String>,
    /// Text that would replace the source under [`Diagnostic::span`] to fix
    /// the problem: the "did you mean" candidate for a misspelt name, whose
    /// span then covers exactly that name. Editors offer it as a quick fix;
    /// the human-readable form is also among the notes.
    pub suggestion: Option<String>,
    /// The code under the span does nothing (an unused variable, a result
    /// nobody reads): editors draw it faded, like other editors' "unused"
    /// hints, instead of underlining it.
    pub unnecessary: bool,
    /// A region whose deletion fixes the problem without changing what the
    /// script does (a whole `let` statement whose variable is never used
    /// and whose initializer only computes a value). Editors offer it as a
    /// "remove" quick fix.
    pub removal: Option<Span>,
}

impl Diagnostic {
    /// Creates an error diagnostic.
    #[must_use]
    pub fn error(message: impl Into<String>, span: Span) -> Self {
        Self {
            severity: Severity::Error,
            message: message.into(),
            span,
            notes: Vec::new(),
            suggestion: None,
            unnecessary: false,
            removal: None,
        }
    }

    /// Creates a warning diagnostic.
    #[must_use]
    pub fn warning(message: impl Into<String>, span: Span) -> Self {
        Self {
            severity: Severity::Warning,
            message: message.into(),
            span,
            notes: Vec::new(),
            suggestion: None,
            unnecessary: false,
            removal: None,
        }
    }

    /// Adds a note (builder style).
    #[must_use]
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Records a replacement for the text under the span (builder style);
    /// see [`Diagnostic::suggestion`].
    #[must_use]
    pub fn with_replacement(mut self, replacement: impl Into<String>) -> Self {
        self.suggestion = Some(replacement.into());
        self
    }

    /// Marks the code as doing nothing (builder style); see
    /// [`Diagnostic::unnecessary`].
    #[must_use]
    pub fn unnecessary(mut self) -> Self {
        self.unnecessary = true;
        self
    }

    /// Records a region whose deletion fixes the problem (builder style);
    /// see [`Diagnostic::removal`].
    #[must_use]
    pub fn with_removal(mut self, span: Span) -> Self {
        self.removal = Some(span);
        self
    }

    /// Returns `true` for [`Severity::Error`].
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    /// Renders the diagnostic in a rustc-like format:
    ///
    /// ```text
    /// error: unknown variable `foo`
    ///  --> scripts/player.spark:3:5
    ///   |
    /// 3 |     foo + 1
    ///   |     ^^^
    ///   = note: ...
    /// ```
    ///
    /// `source` must be the text the diagnostic was produced from; out-of-range
    /// spans are clamped rather than causing a panic.
    #[must_use]
    pub fn render(&self, source: &str, path: &str) -> String {
        render_snippet(
            &self.severity.to_string(),
            &self.message,
            self.span,
            &self.notes,
            source,
            path,
        )
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} at {}:{}",
            self.severity, self.message, self.span.line, self.span.col
        )
    }
}

impl std::error::Error for Diagnostic {}

/// Renders a list of diagnostics, separated by blank lines.
#[must_use]
pub fn render_all(diagnostics: &[Diagnostic], source: &str, path: &str) -> String {
    let mut out = String::new();
    for (i, d) in diagnostics.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&d.render(source, path));
    }
    out
}

/// Shared snippet renderer used by compile diagnostics and runtime errors.
pub(crate) fn render_snippet(
    label: &str,
    message: &str,
    span: Span,
    notes: &[String],
    source: &str,
    path: &str,
) -> String {
    use fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(out, "{label}: {message}");
    let line_no = span.line.max(1);
    let gutter = line_no.to_string().len();
    let pad = " ".repeat(gutter);
    let _ = writeln!(out, "{pad}--> {path}:{}:{}", line_no, span.col.max(1));

    if let Some((line_start, line_text)) = find_line(source, line_no) {
        let line_end = line_start + line_text.len();
        let start = floor_char_boundary(source, (span.start as usize).clamp(line_start, line_end));
        let end = floor_char_boundary(source, (span.end as usize).clamp(start, line_end));
        // Only show a window of the line around the span so that very long
        // (e.g. minified or generated) lines cannot blow up the output.
        let before = source.get(line_start..start).unwrap_or("");
        let win_start = before
            .char_indices()
            .rev()
            .nth(SNIPPET_CONTEXT_BEFORE - 1)
            .map_or(line_start, |(i, _)| line_start + i);
        let after = source.get(start..line_end).unwrap_or("");
        let win_end = after
            .char_indices()
            .nth(SNIPPET_CONTEXT_AFTER)
            .map_or(line_end, |(i, _)| start + i);
        let left_cut = win_start > line_start;
        let right_cut = win_end < line_end;
        let shown = source.get(win_start..win_end).unwrap_or("");
        let _ = writeln!(out, "{pad} |");
        let _ = writeln!(
            out,
            "{line_no} | {}{shown}{}",
            if left_cut { "..." } else { "" },
            if right_cut { "..." } else { "" }
        );
        // Column prefix: reproduce tabs so the caret lines up in terminals.
        let mut prefix = String::from(if left_cut { "   " } else { "" });
        prefix.extend(
            source
                .get(win_start..start)
                .unwrap_or("")
                .chars()
                .map(|c| if c == '\t' { '\t' } else { ' ' }),
        );
        let width = source
            .get(start..end.min(win_end).max(start))
            .map_or(0, |s| s.chars().count())
            .max(1);
        let _ = writeln!(out, "{pad} | {prefix}{}", "^".repeat(width));
    }
    for note in notes {
        match note.strip_prefix("help: ") {
            Some(help) => {
                let _ = writeln!(out, "{pad} = help: {help}");
            }
            None => {
                let _ = writeln!(out, "{pad} = note: {note}");
            }
        }
    }
    out
}

/// Characters of context shown before the start of a span.
const SNIPPET_CONTEXT_BEFORE: usize = 80;
/// Characters shown from the start of a span onwards.
const SNIPPET_CONTEXT_AFTER: usize = 120;

/// Finds the byte offset and text (without the line terminator) of a 1-based
/// line number.
fn find_line(source: &str, line_no: u32) -> Option<(usize, &str)> {
    let mut offset = 0usize;
    for (i, raw) in source.split('\n').enumerate() {
        if i + 1 == line_no as usize {
            let text = raw.strip_suffix('\r').unwrap_or(raw);
            return Some((offset, text));
        }
        offset += raw.len() + 1;
    }
    None
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_points_at_span() {
        let src = "let a = 1\nlet b = foo + 1\n";
        let start = src.find("foo").unwrap() as u32;
        let d = Diagnostic::error("unknown variable `foo`", Span::new(start, start + 3, 2, 9))
            .with_note("declare it first");
        let r = d.render(src, "test.spark");
        let expected = "error: unknown variable `foo`\n --> test.spark:2:9\n  |\n2 | let b = foo + 1\n  |         ^^^\n  = note: declare it first\n";
        assert_eq!(r, expected);
    }

    #[test]
    fn render_keeps_tabs_and_handles_eof_span() {
        let src = "fn f() {\n\tx\n}";
        let start = src.find('x').unwrap() as u32;
        let d = Diagnostic::warning("w", Span::new(start, start + 1, 2, 2));
        let r = d.render(src, "p");
        assert!(r.contains("2 | \tx\n  | \t^\n"), "{r}");
        // Span past the end of the source must not panic.
        let d = Diagnostic::error("eof", Span::new(999, 1000, 3, 2));
        let r = d.render(src, "p");
        assert!(r.contains("3 | }"), "{r}");
        assert!(r.contains('^'));
    }

    #[test]
    fn render_multi_line_span_underlines_first_line_only() {
        let src = "abc\ndef";
        let d = Diagnostic::error("m", Span::new(1, 6, 1, 2));
        let r = d.render(src, "p");
        assert!(r.contains("1 | abc\n  |  ^^\n"), "{r}");
    }

    #[test]
    fn render_unicode_columns() {
        let src = "let é = ü";
        let start = src.find('ü').unwrap() as u32;
        let d = Diagnostic::error("m", Span::new(start, start + 2, 1, 9));
        let r = d.render(src, "p");
        assert!(r.contains("  |         ^\n"), "{r}");
    }

    #[test]
    fn long_lines_are_windowed() {
        let src = format!("{}bad{}", "a".repeat(5_000_000), "b".repeat(5_000_000));
        let d = Diagnostic::error("m", Span::new(5_000_000, 5_000_003, 1, 5_000_001));
        let r = d.render(&src, "p");
        assert!(r.len() < 1000, "rendered {} bytes", r.len());
        let lines: Vec<&str> = r.lines().collect();
        assert!(
            lines[3].starts_with("1 | ...") && lines[3].ends_with("..."),
            "{r}"
        );
        let caret_col = lines[4].find('^').unwrap();
        assert_eq!(&lines[3][caret_col..caret_col + 3], "bad", "{r}");
        assert_eq!(lines[4].matches('^').count(), 3);
    }

    #[test]
    fn missing_line_renders_header_only() {
        let d = Diagnostic::error("m", Span::new(0, 0, 50, 1));
        let r = d.render("one line", "p");
        assert_eq!(r, "error: m\n  --> p:50:1\n");
    }

    #[test]
    fn render_all_and_display() {
        let a = Diagnostic::error("a", Span::new(0, 1, 1, 1));
        let b = Diagnostic::warning("b", Span::new(0, 1, 1, 1));
        let r = render_all(&[a.clone(), b], "x", "p");
        assert!(r.contains("error: a") && r.contains("warning: b"));
        assert_eq!(a.to_string(), "error: a at 1:1");
        assert!(a.is_error());
    }
}

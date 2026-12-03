//! How the script editor presents compile diagnostics: which text each one
//! underlines, what hovering it shows, and the "did you mean" quick fix.
//!
//! The compiler reports a diagnostic as a line, a start column and an end
//! column (counted in characters) plus help notes and an optional
//! replacement. The editor works in character indices into the whole buffer
//! (that is what egui's galley speaks), so these pure functions translate
//! between the two and stay unit-testable without a GUI. A diagnostic whose
//! position no longer fits the buffer (the text changed since it was
//! produced) simply has no range: nothing is underlined and the quick fix is
//! not offered, rather than editing the wrong text.

use egui::Color32;
use ember_runtime::ScriptDiagnostic;

use super::theme::PALETTE;

/// Character index of the start of each line of `text` (line 1 at index 0).
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (i, c) in text.chars().enumerate() {
        if c == '\n' {
            starts.push(i + 1);
        }
    }
    starts
}

/// The characters of `text` a diagnostic underlines, as a character-index
/// range into the whole text. At least one character wide (an empty span,
/// such as "expected `}`" at the end of a line, marks the character before
/// the line end), never past the end of its line. `None` when the position
/// does not exist in `text`.
#[must_use]
pub fn char_range(text: &str, d: &ScriptDiagnostic) -> Option<(usize, usize)> {
    if d.line == 0 || d.col == 0 {
        return None;
    }
    let starts = line_starts(text);
    let line_start = *starts.get(d.line as usize - 1)?;
    let total = text.chars().count();
    // The line's length without its newline.
    let line_end = starts
        .get(d.line as usize)
        .map_or(total, |next| next.saturating_sub(1));
    let start = line_start + (d.col as usize - 1);
    if start > line_end {
        return None;
    }
    let width = d.end_col.saturating_sub(d.col).max(1) as usize;
    let end = (start + width).min(line_end);
    if end > start {
        Some((start, end))
    } else if start > line_start {
        // Empty span at the end of the line: mark the last character.
        Some((start - 1, start))
    } else {
        // Empty line: nothing to underline.
        None
    }
}

/// The diagnostic whose underline `marks` (its text's rect in the view)
/// contains the pointer `p` (errors before warnings when they overlap), for
/// the hover tooltip.
#[must_use]
pub fn hovered<'a>(
    marks: &[(egui::Rect, &'a ScriptDiagnostic)],
    p: egui::Pos2,
) -> Option<&'a ScriptDiagnostic> {
    let hit = |(r, _): &&(egui::Rect, &ScriptDiagnostic)| r.contains(p);
    marks
        .iter()
        .filter(|(_, d)| d.is_error())
        .find(hit)
        .or_else(|| marks.iter().find(hit))
        .map(|(_, d)| *d)
}

/// The most serious diagnostic on each line (errors win, then the first
/// reported), for the gutter marks and their tooltips.
#[must_use]
pub fn by_line(diags: &[ScriptDiagnostic]) -> std::collections::BTreeMap<usize, &ScriptDiagnostic> {
    let mut out = std::collections::BTreeMap::new();
    for d in diags {
        out.entry(d.line as usize)
            .and_modify(|cur: &mut &ScriptDiagnostic| {
                if d.is_error() && !cur.is_error() {
                    *cur = d;
                }
            })
            .or_insert(d);
    }
    out
}

/// The text of a diagnostic's tooltip: its message and every help line.
#[must_use]
pub fn tooltip(d: &ScriptDiagnostic) -> String {
    let mut s = format!("{}: {}", severity_label(d), d.message);
    for h in &d.help {
        s.push_str("\nhelp: ");
        s.push_str(h);
    }
    s
}

/// One line for the diagnostics strip: position, message and the help
/// joined after it.
#[must_use]
pub fn strip_line(d: &ScriptDiagnostic) -> String {
    let mut s = format!("Ln {}, Col {}   {}", d.line, d.col, d.message);
    for h in &d.help {
        s.push_str("  — ");
        s.push_str(h);
    }
    s
}

/// "error" or "warning".
#[must_use]
pub fn severity_label(d: &ScriptDiagnostic) -> &'static str {
    if d.is_error() { "error" } else { "warning" }
}

/// The colour a diagnostic is drawn in.
#[must_use]
pub fn color(d: &ScriptDiagnostic) -> Color32 {
    if d.is_error() {
        PALETTE.error
    } else {
        PALETTE.warning
    }
}

/// Numbers of errors and warnings.
#[must_use]
pub fn counts(diags: &[ScriptDiagnostic]) -> (usize, usize) {
    let errors = diags.iter().filter(|d| d.is_error()).count();
    (errors, diags.len() - errors)
}

/// The toolbar summary: "No problems", "2 errors", "1 warning",
/// "1 error, 2 warnings".
#[must_use]
pub fn summary(diags: &[ScriptDiagnostic]) -> String {
    let plural = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    match counts(diags) {
        (0, 0) => "No problems".to_string(),
        (e, 0) => plural(e, "error"),
        (0, w) => plural(w, "warning"),
        (e, w) => format!("{}, {}", plural(e, "error"), plural(w, "warning")),
    }
}

/// Applies a diagnostic's quick fix to `text`: the underlined name becomes
/// the suggestion. Returns the new text and the 1-based line and column
/// (in characters) just past the replacement, where the cursor goes; `None`
/// when the diagnostic has no suggestion or no longer matches the text (the
/// region no longer holds the text the fix was made for).
#[must_use]
pub fn apply_fix(text: &str, d: &ScriptDiagnostic) -> Option<(String, (usize, usize))> {
    let fix = d.suggestion.as_deref()?;
    // Only an exact span (not the widened mark of an empty one) is replaced.
    if d.end_col <= d.col {
        return None;
    }
    let (a, b) = char_range(text, d)?;
    if b - a != (d.end_col - d.col) as usize {
        return None;
    }
    let byte = |chars: usize| {
        text.char_indices()
            .nth(chars)
            .map_or(text.len(), |(i, _)| i)
    };
    let (ba, bb) = (byte(a), byte(b));
    if d.replaces.as_deref().is_some_and(|r| r != &text[ba..bb]) {
        return None;
    }
    let mut out = String::with_capacity(text.len() + fix.len());
    out.push_str(&text[..ba]);
    out.push_str(fix);
    out.push_str(&text[bb..]);
    Some((out, (d.line as usize, d.col as usize + fix.chars().count())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::ScriptSeverity;

    fn diag(line: u32, col: u32, end_col: u32, severity: ScriptSeverity) -> ScriptDiagnostic {
        ScriptDiagnostic {
            path: "scripts/t.spk".into(),
            line,
            col,
            end_col,
            severity,
            message: "unknown variable `sped`".into(),
            help: vec!["did you mean `speed`?".into()],
            suggestion: Some("speed".into()),
            replaces: Some("sped".into()),
            rendered: String::new(),
        }
    }

    const SRC: &str = "fn f() {\n    print(sped)\n}\n";

    #[test]
    fn ranges_cover_the_reported_columns() {
        let d = diag(2, 11, 15, ScriptSeverity::Error);
        let (a, b) = char_range(SRC, &d).unwrap();
        let text: String = SRC.chars().skip(a).take(b - a).collect();
        assert_eq!(text, "sped");
    }

    #[test]
    fn ranges_stay_on_their_line_and_inside_the_text() {
        // Wider than the line: clamped to its end.
        let d = diag(2, 11, 99, ScriptSeverity::Error);
        let (a, b) = char_range(SRC, &d).unwrap();
        let text: String = SRC.chars().skip(a).take(b - a).collect();
        assert_eq!(text, "sped)");
        // An empty span at the end of a line marks its last character.
        let d = diag(2, 16, 16, ScriptSeverity::Error);
        let (a, b) = char_range(SRC, &d).unwrap();
        assert_eq!(SRC.chars().nth(a), Some(')'));
        assert_eq!(b, a + 1);
        // Positions that no longer exist (the text changed): no range.
        assert_eq!(char_range(SRC, &diag(9, 1, 2, ScriptSeverity::Error)), None);
        assert_eq!(
            char_range(SRC, &diag(1, 40, 41, ScriptSeverity::Error)),
            None
        );
        assert_eq!(char_range(SRC, &diag(0, 0, 0, ScriptSeverity::Error)), None);
        assert_eq!(char_range("", &diag(1, 1, 1, ScriptSeverity::Error)), None);
    }

    #[test]
    fn ranges_count_characters_not_bytes() {
        let src = "let s = \"é\" + nme\n";
        let d = diag(1, 15, 18, ScriptSeverity::Error);
        let (a, b) = char_range(src, &d).unwrap();
        let text: String = src.chars().skip(a).take(b - a).collect();
        assert_eq!(text, "nme");
    }

    #[test]
    fn hovering_finds_the_diagnostic_under_the_pointer() {
        let warning = diag(2, 5, 16, ScriptSeverity::Warning);
        let error = diag(2, 11, 15, ScriptSeverity::Error);
        let r =
            |x0: f32, x1: f32| egui::Rect::from_min_max(egui::pos2(x0, 10.0), egui::pos2(x1, 24.0));
        let marks = vec![(r(0.0, 100.0), &warning), (r(40.0, 70.0), &error)];
        // Inside both: the error wins.
        assert!(hovered(&marks, egui::pos2(50.0, 15.0)).unwrap().is_error());
        // Only inside the warning.
        assert!(!hovered(&marks, egui::pos2(10.0, 15.0)).unwrap().is_error());
        // Past the end of the underlined text, or on another row: nothing.
        assert!(hovered(&marks, egui::pos2(150.0, 15.0)).is_none());
        assert!(hovered(&marks, egui::pos2(50.0, 40.0)).is_none());
    }

    #[test]
    fn the_gutter_shows_the_most_serious_diagnostic_per_line() {
        let diags = vec![
            diag(2, 5, 6, ScriptSeverity::Warning),
            diag(2, 11, 15, ScriptSeverity::Error),
            diag(3, 1, 2, ScriptSeverity::Warning),
        ];
        let lines = by_line(&diags);
        assert_eq!(lines.len(), 2);
        assert!(lines[&2].is_error());
        assert!(!lines[&3].is_error());
    }

    #[test]
    fn tooltips_and_the_strip_show_the_help() {
        let d = diag(2, 11, 15, ScriptSeverity::Error);
        assert_eq!(
            tooltip(&d),
            "error: unknown variable `sped`\nhelp: did you mean `speed`?"
        );
        assert_eq!(
            strip_line(&d),
            "Ln 2, Col 11   unknown variable `sped`  — did you mean `speed`?"
        );
        let w = diag(1, 4, 12, ScriptSeverity::Warning);
        assert!(tooltip(&w).starts_with("warning: "));
        assert_eq!(color(&w), PALETTE.warning);
        assert_eq!(color(&d), PALETTE.error);
    }

    #[test]
    fn summaries_count_errors_and_warnings() {
        let e = diag(1, 1, 2, ScriptSeverity::Error);
        let w = diag(1, 1, 2, ScriptSeverity::Warning);
        assert_eq!(summary(&[]), "No problems");
        assert_eq!(summary(std::slice::from_ref(&e)), "1 error");
        assert_eq!(summary(&[e.clone(), e.clone()]), "2 errors");
        assert_eq!(summary(std::slice::from_ref(&w)), "1 warning");
        assert_eq!(summary(&[e, w.clone(), w]), "1 error, 2 warnings");
    }

    #[test]
    fn quick_fixes_replace_the_misspelt_name() {
        let d = diag(2, 11, 15, ScriptSeverity::Error);
        let (fixed, cursor) = apply_fix(SRC, &d).unwrap();
        assert_eq!(fixed, "fn f() {\n    print(speed)\n}\n");
        // Line 2, just past `speed`: the `)`.
        assert_eq!(cursor, (2, 16));
        assert_eq!(fixed.lines().nth(1).unwrap().chars().nth(15), Some(')'));
        // Unicode before the name.
        let src = "let s = \"é\" + nme\n";
        let mut d = diag(1, 15, 18, ScriptSeverity::Error);
        d.suggestion = Some("name".into());
        d.replaces = Some("nme".into());
        assert_eq!(apply_fix(src, &d).unwrap().0, "let s = \"é\" + name\n");
    }

    #[test]
    fn quick_fixes_refuse_stale_or_missing_suggestions() {
        let mut d = diag(2, 11, 15, ScriptSeverity::Error);
        d.suggestion = None;
        assert!(apply_fix(SRC, &d).is_none());
        // The line got shorter since the check: the span no longer fits.
        let d = diag(2, 11, 15, ScriptSeverity::Error);
        assert!(apply_fix("fn f() {\n    p(sp)\n}\n", &d).is_none());
        // Same length, but other text there now (edited since the check).
        assert!(apply_fix("fn f() {\n    print(spud)\n}\n", &d).is_none());
        // Empty spans are never replaced.
        let d = diag(2, 11, 11, ScriptSeverity::Error);
        assert!(apply_fix(SRC, &d).is_none());
    }

    #[test]
    fn real_compiler_diagnostics_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let core = crate::core::EditorCore::open(dir.path(), true).unwrap();
        let src = "fn on_start() {\n    let speed = 1.0\n    print(sped)\n}\n";
        let diags = core.lint_script_source("scripts/t.spk", src);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].replaces.as_deref(), Some("sped"));
        let (fixed, _) = apply_fix(src, &diags[0]).unwrap();
        assert!(core.lint_script_source("scripts/t.spk", &fixed).is_empty());
        // A hook typo is a warning, shown live although the script compiles.
        let diags = core.lint_script_source("scripts/t.spk", "fn on_updte(dt: float) { }\n");
        assert_eq!(counts(&diags), (0, 1));
        assert!(
            core.check_script_source("scripts/t.spk", "fn on_updte(dt: float) { }\n")
                .is_empty()
        );
    }
}

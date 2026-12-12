//! The script editor's line commands and extra cursors, the way VS Code
//! has them: delete lines (Ctrl+Shift+K), move lines (Alt+Up / Alt+Down),
//! copy lines (Shift+Alt+Up / Shift+Alt+Down), select the line (Ctrl+L)
//! and add the next occurrence of the selection as another cursor (Ctrl+D).
//!
//! People who write code elsewhere press these keys without thinking; an
//! editor that ignores them (or, worse, moves the caret for Alt+Up) breaks
//! their flow on every line. The edits are pure functions over the text and
//! char-indexed selections (what egui's text cursor uses), so they are
//! tested here without a GUI; `script_editor` applies them before the text
//! widget sees the keys, as one undo step each.
//!
//! egui's text field has a single cursor, so the extra cursors Ctrl+D adds
//! are the editor's own: typed text, pasted text, Backspace and Delete go
//! to every cursor ([`apply_multi`]); any other key or a click drops back to
//! the main cursor (Esc too), as when VS Code's cursors leave a line.

/// A line command of the script editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEdit {
    /// Delete the selected lines (Ctrl+Shift+K).
    DeleteLines,
    /// Move the selected lines one line up (Alt+Up).
    MoveUp,
    /// Move the selected lines one line down (Alt+Down).
    MoveDown,
    /// Copy the selected lines above themselves (Shift+Alt+Up).
    CopyUp,
    /// Copy the selected lines below themselves (Shift+Alt+Down).
    CopyDown,
    /// Select the whole line; again, the next one too (Ctrl+L).
    SelectLine,
    /// Select the word at the caret; with a selection, add its next
    /// occurrence as another cursor (Ctrl+D).
    SelectNextOccurrence,
}

/// A selection: anchor and caret, as char indices.
pub type Sel = (usize, usize);

/// What a line command did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The new text (`None`: unchanged).
    pub text: Option<String>,
    /// The new main selection.
    pub sel: Sel,
    /// The extra cursors after it.
    pub extra: Vec<Sel>,
}

fn byte_of(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(b, _)| b)
}

fn chars_of(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

/// Byte range of the whole lines a selection touches, without the final
/// newline. A selection that ends at the start of a line (whole lines
/// selected with Shift+Down, or Ctrl+L) does not take that line.
fn line_block(text: &str, sel: Sel) -> (usize, usize) {
    let lo = byte_of(text, sel.0.min(sel.1));
    let mut hi = byte_of(text, sel.0.max(sel.1));
    if hi > lo && text[..hi].ends_with('\n') {
        hi -= 1;
    }
    let start = text[..lo].rfind('\n').map_or(0, |p| p + 1);
    let end = text[hi..].find('\n').map_or(text.len(), |p| hi + p);
    (start, end.max(start))
}

/// Applies `op` to `text` with the main selection `sel` and the extra
/// cursors `extra` (line commands act on the main selection and drop the
/// extra cursors; Select Next Occurrence keeps and grows them). `None`
/// when the command has nothing to do (moving the first line up).
pub fn apply(text: &str, sel: Sel, extra: &[Sel], op: LineEdit) -> Option<Outcome> {
    let shift = |s: Sel, by: isize| -> Sel {
        (
            (s.0 as isize + by).max(0) as usize,
            (s.1 as isize + by).max(0) as usize,
        )
    };
    let (start, end) = line_block(text, sel);
    let block = &text[start..end];
    let block_chars = block.chars().count() as isize;
    let changed = |t: String, sel: Sel| {
        Some(Outcome {
            text: Some(t),
            sel,
            extra: Vec::new(),
        })
    };
    match op {
        LineEdit::DeleteLines => {
            let (cut_a, cut_b) = if end < text.len() {
                (start, end + 1)
            } else if start > 0 {
                (start - 1, end)
            } else {
                (start, end)
            };
            if cut_a == cut_b {
                return None;
            }
            let caret_b = byte_of(text, sel.1);
            let caret_line = text[..caret_b].rfind('\n').map_or(0, |p| p + 1);
            let col = text[caret_line..caret_b].chars().count();
            let new = format!("{}{}", &text[..cut_a], &text[cut_b..]);
            // The caret keeps its column on the line that moved up into
            // the deleted lines' place (the line above, after the last).
            let line_start = if end < text.len() {
                start
            } else {
                new[..cut_a].rfind('\n').map_or(0, |p| p + 1)
            };
            let line_len = new[line_start..]
                .find('\n')
                .unwrap_or(new.len() - line_start);
            let caret = chars_of(&new, line_start)
                + col.min(new[line_start..line_start + line_len].chars().count());
            changed(new, (caret, caret))
        }
        LineEdit::MoveUp => {
            if start == 0 {
                return None;
            }
            let prev_start = text[..start - 1].rfind('\n').map_or(0, |p| p + 1);
            let prev = &text[prev_start..start - 1];
            let new = format!("{}{block}\n{prev}{}", &text[..prev_start], &text[end..]);
            changed(new, shift(sel, -(prev.chars().count() as isize + 1)))
        }
        LineEdit::MoveDown => {
            if end >= text.len() {
                return None;
            }
            let next_end = text[end + 1..]
                .find('\n')
                .map_or(text.len(), |p| end + 1 + p);
            let next = &text[end + 1..next_end];
            let new = format!("{}{next}\n{block}{}", &text[..start], &text[next_end..]);
            changed(new, shift(sel, next.chars().count() as isize + 1))
        }
        LineEdit::CopyUp => {
            // The selection stays on the upper copy.
            let new = format!("{}{block}\n{}", &text[..start], &text[start..]);
            changed(new, sel)
        }
        LineEdit::CopyDown => {
            // The selection moves to the lower copy, like the caret
            // following the line it made.
            let new = format!("{}\n{block}{}", &text[..end], &text[end..]);
            changed(new, shift(sel, block_chars + 1))
        }
        LineEdit::SelectLine => {
            let lo = sel.0.min(sel.1);
            let hi = sel.0.max(sel.1);
            let lo_b = byte_of(text, lo);
            let hi_b = byte_of(text, hi);
            let at_line_start = |b: usize| b == 0 || text[..b].ends_with('\n');
            // Again on whole selected lines: take the next line as well.
            let from = if hi > lo && at_line_start(lo_b) {
                lo_b
            } else {
                text[..lo_b].rfind('\n').map_or(0, |p| p + 1)
            };
            let line_end = |b: usize| text[b..].find('\n').map_or(text.len(), |p| b + p + 1);
            let to = if hi > lo && at_line_start(hi_b) && at_line_start(lo_b) {
                if hi_b >= text.len() {
                    return None;
                }
                line_end(hi_b)
            } else {
                line_end(hi_b.max(from))
            };
            let sel_new = (chars_of(text, from), chars_of(text, to));
            // Already every line down to the end.
            if sel_new == (lo, hi) {
                return None;
            }
            Some(Outcome {
                text: None,
                sel: sel_new,
                extra: Vec::new(),
            })
        }
        LineEdit::SelectNextOccurrence => select_next(text, sel, extra),
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Ctrl+D: an empty selection takes the word at the caret; a selection
/// adds the next occurrence of its text (after the last cursor, wrapping
/// around) as the main selection, the old one becoming an extra cursor.
fn select_next(text: &str, sel: Sel, extra: &[Sel]) -> Option<Outcome> {
    let lo = sel.0.min(sel.1);
    let hi = sel.0.max(sel.1);
    if lo == hi {
        let b = byte_of(text, lo);
        let before = text[..b].chars().rev().take_while(|c| is_word(*c)).count();
        let after = text[b..].chars().take_while(|c| is_word(*c)).count();
        if before + after == 0 {
            return None;
        }
        return Some(Outcome {
            text: None,
            sel: (lo - before, lo + after),
            extra: extra.to_vec(),
        });
    }
    let needle: String = text.chars().skip(lo).take(hi - lo).collect();
    let taken: Vec<(usize, usize)> = std::iter::once(sel)
        .chain(extra.iter().copied())
        .map(|(a, c)| (a.min(c), a.max(c)))
        .collect();
    let last_end = taken.iter().map(|r| r.1).max().unwrap_or(hi);
    let from = byte_of(text, last_end);
    let starts = text[from..]
        .match_indices(&needle)
        .map(|(b, _)| from + b)
        .chain(text[..from].match_indices(&needle).map(|(b, _)| b));
    for b in starts {
        let a = chars_of(text, b);
        let r = (a, a + (hi - lo));
        if taken.iter().any(|t| r.0 < t.1 && t.0 < r.1) {
            continue;
        }
        let mut more = extra.to_vec();
        more.push(sel);
        // The new selection points the same way as the one it copies.
        let new_sel = if sel.0 <= sel.1 { r } else { (r.1, r.0) };
        return Some(Outcome {
            text: None,
            sel: new_sel,
            extra: more,
        });
    }
    None
}

/// An edit typed with several cursors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MultiOp {
    /// Typed or pasted text replaces each selection.
    Insert(String),
    /// Backspace: removes each selection, or the character before each
    /// cursor.
    Backspace,
    /// Delete: removes each selection, or the character after each cursor.
    Delete,
}

/// Applies `op` at every cursor (`sels`: the main one first). Returns the
/// new text and the cursors, in the same order. Overlapping cursors merge
/// into one.
pub fn apply_multi(text: &str, sels: &[Sel], op: &MultiOp) -> (String, Vec<Sel>) {
    let total = text.chars().count();
    // Ranges to replace, in text order, with their cursor's index.
    let mut ranges: Vec<(usize, usize, usize)> = sels
        .iter()
        .enumerate()
        .map(|(i, &(a, c))| {
            let (lo, hi) = (a.min(c).min(total), a.max(c).min(total));
            let (lo, hi) = match op {
                MultiOp::Backspace if lo == hi => (lo.saturating_sub(1), hi),
                MultiOp::Delete if lo == hi => (lo, (hi + 1).min(total)),
                _ => (lo, hi),
            };
            (lo, hi, i)
        })
        .collect();
    ranges.sort_by_key(|r| (r.0, r.1));
    let insert = match op {
        MultiOp::Insert(s) => s.as_str(),
        _ => "",
    };
    let ins_chars = insert.chars().count();
    let mut out = String::with_capacity(text.len() + ranges.len() * insert.len());
    let mut new_sels = vec![(0, 0); sels.len()];
    let mut chars = text.chars();
    let mut at = 0usize;
    let mut written = 0usize;
    let mut last_end = 0usize;
    for (lo, hi, i) in ranges {
        let lo = lo.max(last_end);
        let hi = hi.max(lo);
        while at < lo {
            if let Some(c) = chars.next() {
                out.push(c);
                written += 1;
            }
            at += 1;
        }
        while at < hi {
            chars.next();
            at += 1;
        }
        out.push_str(insert);
        written += ins_chars;
        new_sels[i] = (written, written);
        last_end = hi;
    }
    out.extend(chars);
    let mut merged: Vec<Sel> = Vec::with_capacity(new_sels.len());
    for s in new_sels {
        if !merged.contains(&s) {
            merged.push(s);
        }
    }
    (out, merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, sel: Sel, op: LineEdit) -> (String, Sel) {
        let o = apply(text, sel, &[], op).expect("did something");
        (o.text.unwrap_or_else(|| text.to_string()), o.sel)
    }

    #[test]
    fn lines_are_deleted_keeping_the_caret_column() {
        let t = "one\ntwo\nthree";
        assert_eq!(
            run(t, (5, 5), LineEdit::DeleteLines),
            ("one\nthree".into(), (5, 5))
        );
        // The last line: the caret goes up to the line before.
        assert_eq!(
            run(t, (10, 10), LineEdit::DeleteLines),
            ("one\ntwo".into(), (6, 6))
        );
        // A selection over two lines deletes both.
        assert_eq!(
            run(t, (1, 5), LineEdit::DeleteLines),
            ("three".into(), (1, 1))
        );
        // Whole lines selected down to the next line's start: not that line.
        assert_eq!(
            run(t, (0, 4), LineEdit::DeleteLines),
            ("two\nthree".into(), (0, 0))
        );
        assert_eq!(
            run("only", (2, 2), LineEdit::DeleteLines),
            (String::new(), (0, 0))
        );
        assert!(apply("", (0, 0), &[], LineEdit::DeleteLines).is_none());
    }

    #[test]
    fn lines_move_up_and_down_with_their_selection() {
        let t = "a\nbb\nccc";
        assert_eq!(
            run(t, (3, 3), LineEdit::MoveUp),
            ("bb\na\nccc".into(), (1, 1))
        );
        assert_eq!(
            run(t, (3, 3), LineEdit::MoveDown),
            ("a\nccc\nbb".into(), (7, 7))
        );
        // Two lines move together.
        assert_eq!(
            run(t, (0, 3), LineEdit::MoveDown),
            ("ccc\na\nbb".into(), (4, 7))
        );
        assert!(apply(t, (0, 0), &[], LineEdit::MoveUp).is_none());
        assert!(apply(t, (7, 7), &[], LineEdit::MoveDown).is_none());
        // Moving back restores the text.
        let (down, sel) = run(t, (3, 3), LineEdit::MoveDown);
        assert_eq!(run(&down, sel, LineEdit::MoveUp), (t.to_string(), (3, 3)));
    }

    #[test]
    fn lines_are_copied_above_or_below() {
        let t = "a\nbb\nccc";
        assert_eq!(
            run(t, (3, 3), LineEdit::CopyDown),
            ("a\nbb\nbb\nccc".into(), (6, 6))
        );
        assert_eq!(
            run(t, (3, 3), LineEdit::CopyUp),
            ("a\nbb\nbb\nccc".into(), (3, 3))
        );
        assert_eq!(
            run(t, (7, 7), LineEdit::CopyDown),
            ("a\nbb\nccc\nccc".into(), (11, 11))
        );
    }

    #[test]
    fn select_line_takes_the_line_then_the_next() {
        let t = "a\nbb\nccc";
        let (_, s) = run(t, (3, 3), LineEdit::SelectLine);
        assert_eq!(s, (2, 5), "bb and its newline");
        let (_, s) = run(t, s, LineEdit::SelectLine);
        assert_eq!(s, (2, 8), "and the last line");
        assert!(apply(t, s, &[], LineEdit::SelectLine).is_none());
    }

    #[test]
    fn select_next_occurrence_adds_cursors_and_wraps() {
        let t = "hp = hp + max_hp\nhp -= 1";
        // No selection: the word at the caret.
        let o = apply(t, (1, 1), &[], LineEdit::SelectNextOccurrence).unwrap();
        assert_eq!((o.sel, o.extra.clone()), ((0, 2), vec![]));
        // Then the next "hp" (inside max_hp too, like VS Code without a
        // whole-word search).
        let o = apply(t, o.sel, &o.extra, LineEdit::SelectNextOccurrence).unwrap();
        assert_eq!((o.sel, o.extra.clone()), ((5, 7), vec![(0, 2)]));
        let o = apply(t, o.sel, &o.extra, LineEdit::SelectNextOccurrence).unwrap();
        assert_eq!(o.sel, (14, 16));
        let o = apply(t, o.sel, &o.extra, LineEdit::SelectNextOccurrence).unwrap();
        assert_eq!(o.sel, (17, 19));
        // Every occurrence is taken: nothing more.
        assert!(apply(t, o.sel, &o.extra, LineEdit::SelectNextOccurrence).is_none());
        // Wrapping to the start.
        let o = apply(t, (17, 19), &[], LineEdit::SelectNextOccurrence).unwrap();
        assert_eq!(o.sel, (0, 2));
        assert!(apply("  ", (1, 1), &[], LineEdit::SelectNextOccurrence).is_none());
    }

    #[test]
    fn typing_with_several_cursors_edits_at_each() {
        let t = "hp = hp + 1";
        let sels = [(5, 7), (0, 2)];
        let (out, s) = apply_multi(t, &sels, &MultiOp::Insert("health".into()));
        assert_eq!(out, "health = health + 1");
        assert_eq!(s, vec![(15, 15), (6, 6)]);
        let (out, s) = apply_multi(&out, &s, &MultiOp::Backspace);
        assert_eq!(out, "healt = healt + 1");
        assert_eq!(s, vec![(13, 13), (5, 5)]);
        let (out, s) = apply_multi(&out, &[(0, 0), (8, 8)], &MultiOp::Delete);
        assert_eq!(out, "ealt = ealt + 1");
        assert_eq!(s, vec![(0, 0), (7, 7)]);
        // Cursors that meet merge.
        let (out, s) = apply_multi("ab", &[(1, 1), (2, 2)], &MultiOp::Backspace);
        assert_eq!(out, "");
        assert_eq!(s, vec![(0, 0)]);
        // Non-ASCII text keeps char indices right.
        let (out, s) = apply_multi("é é", &[(0, 1), (2, 3)], &MultiOp::Insert("ü".into()));
        assert_eq!(out, "ü ü");
        assert_eq!(s, vec![(1, 1), (3, 3)]);
    }
}

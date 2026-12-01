//! Single-line text editing: caret, selection, insertion and deletion with a length limit.
//!
//! Positions are *character* indices (Unicode scalar values), never byte offsets, so editing
//! multibyte UTF-8 text can never split a character. This is a pure data structure: the
//! interaction code feeds it key presses and typed text, and the draw pass reads the caret
//! and selection back.

use ember_core::ui::UiContentType;

/// Hard limit on a text field's length in characters.
pub const MAX_FIELD_CHARS: usize = 1024;

/// Editing state of the focused text field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextEdit {
    text: String,
    /// Caret position (character index).
    caret: usize,
    /// Selection anchor (character index); the selection spans anchor..caret.
    anchor: usize,
    max_chars: usize,
    content: UiContentType,
}

fn byte_index(s: &str, char_index: usize) -> usize {
    s.char_indices().nth(char_index).map_or(s.len(), |(b, _)| b)
}

impl TextEdit {
    /// Starts editing `text` with the caret at the end. `max_chars` 0 means
    /// [`MAX_FIELD_CHARS`].
    pub fn new(text: &str, max_chars: usize, content: UiContentType) -> Self {
        let max_chars = if max_chars == 0 {
            MAX_FIELD_CHARS
        } else {
            max_chars.min(MAX_FIELD_CHARS)
        };
        let mut e = Self {
            text: String::new(),
            caret: 0,
            anchor: 0,
            max_chars,
            content,
        };
        e.text = text.chars().take(max_chars).collect();
        e.caret = e.len();
        e.anchor = e.caret;
        e
    }

    /// The text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Length in characters.
    pub fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// Is the text empty?
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Caret position (characters).
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Selection as an ordered character range (empty when nothing is selected).
    pub fn selection(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }

    /// Is any text selected?
    pub fn has_selection(&self) -> bool {
        self.caret != self.anchor
    }

    /// The selected text.
    pub fn selected_text(&self) -> &str {
        let (a, b) = self.selection();
        &self.text[byte_index(&self.text, a)..byte_index(&self.text, b)]
    }

    /// Text before character index `i` (for caret placement).
    pub fn prefix(&self, i: usize) -> &str {
        &self.text[..byte_index(&self.text, i)]
    }

    /// Replaces the text (keeps the caret within bounds, clears the selection).
    pub fn set_text(&mut self, text: &str) {
        self.text = text.chars().take(self.max_chars).collect();
        self.caret = self.caret.min(self.len());
        self.anchor = self.caret;
    }

    fn delete_range(&mut self, a: usize, b: usize) {
        let (ba, bb) = (byte_index(&self.text, a), byte_index(&self.text, b));
        self.text.replace_range(ba..bb, "");
        self.caret = a;
        self.anchor = a;
    }

    /// Deletes the selection; returns whether anything was selected.
    pub fn delete_selection(&mut self) -> bool {
        if !self.has_selection() {
            return false;
        }
        let (a, b) = self.selection();
        self.delete_range(a, b);
        true
    }

    fn accepts(&self, c: char, at: usize, current: &str) -> bool {
        if c.is_control() {
            return false;
        }
        match self.content {
            UiContentType::Standard => true,
            UiContentType::Integer => {
                c.is_ascii_digit() || (c == '-' && at == 0 && !current.starts_with('-'))
            }
            UiContentType::Decimal => {
                c.is_ascii_digit()
                    || (c == '-' && at == 0 && !current.starts_with('-'))
                    || (c == '.' && !current.contains('.'))
            }
        }
    }

    /// Inserts typed text at the caret (replacing the selection). Control characters and
    /// characters the content type rejects are dropped; insertion stops at the length limit.
    /// Returns whether the text changed.
    pub fn insert(&mut self, s: &str) -> bool {
        let mut changed = self.delete_selection();
        for c in s.chars() {
            if self.len() >= self.max_chars {
                break;
            }
            let current = self.text.clone();
            if !self.accepts(c, self.caret, &current) {
                continue;
            }
            let b = byte_index(&self.text, self.caret);
            self.text.insert(b, c);
            self.caret += 1;
            self.anchor = self.caret;
            changed = true;
        }
        changed
    }

    /// Backspace: deletes the selection or the character before the caret.
    pub fn backspace(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        if self.caret == 0 {
            return false;
        }
        self.delete_range(self.caret - 1, self.caret);
        true
    }

    /// Delete: deletes the selection or the character after the caret.
    pub fn delete(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        if self.caret >= self.len() {
            return false;
        }
        self.delete_range(self.caret, self.caret + 1);
        true
    }

    fn move_to(&mut self, i: usize, select: bool) {
        self.caret = i.min(self.len());
        if !select {
            self.anchor = self.caret;
        }
    }

    /// Caret one character left (collapsing a selection to its start without `select`).
    pub fn left(&mut self, select: bool) {
        if !select && self.has_selection() {
            let (a, _) = self.selection();
            self.move_to(a, false);
        } else {
            self.move_to(self.caret.saturating_sub(1), select);
        }
    }

    /// Caret one character right (collapsing a selection to its end without `select`).
    pub fn right(&mut self, select: bool) {
        if !select && self.has_selection() {
            let (_, b) = self.selection();
            self.move_to(b, false);
        } else {
            self.move_to(self.caret + 1, select);
        }
    }

    /// Caret to the start.
    pub fn home(&mut self, select: bool) {
        self.move_to(0, select);
    }

    /// Caret to the end.
    pub fn end(&mut self, select: bool) {
        self.move_to(self.len(), select);
    }

    /// Selects everything.
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.len();
    }

    /// Places the caret at character `i` (extending the selection with `select`).
    pub fn set_caret(&mut self, i: usize, select: bool) {
        self.move_to(i, select);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insertion_deletion_and_caret() {
        let mut e = TextEdit::new("", 0, UiContentType::Standard);
        assert!(e.insert("helo"));
        e.left(false);
        e.insert("l");
        assert_eq!(e.text(), "hello");
        assert_eq!(e.caret(), 4);
        e.end(false);
        assert!(e.backspace());
        assert_eq!(e.text(), "hell");
        e.home(false);
        assert!(e.delete());
        assert_eq!(e.text(), "ell");
        assert!(!e.backspace(), "nothing before the caret");
        e.end(false);
        assert!(!e.delete(), "nothing after the caret");
    }

    #[test]
    fn selection_editing() {
        let mut e = TextEdit::new("hello world", 0, UiContentType::Standard);
        e.home(false);
        for _ in 0..5 {
            e.right(true);
        }
        assert_eq!(e.selected_text(), "hello");
        e.insert("bye");
        assert_eq!(e.text(), "bye world");
        e.select_all();
        assert_eq!(e.selected_text(), "bye world");
        assert!(e.backspace());
        assert!(e.is_empty());
        // Collapsing a selection with the arrows.
        let mut e = TextEdit::new("abcdef", 0, UiContentType::Standard);
        e.set_caret(1, false);
        e.set_caret(4, true);
        assert_eq!(e.selection(), (1, 4));
        e.left(false);
        assert_eq!((e.caret(), e.has_selection()), (1, false));
        e.set_caret(4, true);
        e.right(false);
        assert_eq!(e.caret(), 4);
        e.end(true);
        e.home(true);
        assert_eq!(e.selection(), (0, 4));
    }

    #[test]
    fn max_length_and_filtering() {
        let mut e = TextEdit::new("abcdefgh", 5, UiContentType::Standard);
        assert_eq!(e.text(), "abcde", "initial text is truncated");
        assert!(!e.insert("x"));
        e.backspace();
        assert!(e.insert("xyz"));
        assert_eq!(e.text(), "abcdx");
        let mut e = TextEdit::new("", 0, UiContentType::Standard);
        e.insert("a\u{7}b\nc\t");
        assert_eq!(e.text(), "abc", "control characters are dropped");
        let mut n = TextEdit::new("", 0, UiContentType::Integer);
        n.insert("-12a-3.5");
        assert_eq!(n.text(), "-1235");
        let mut d = TextEdit::new("", 0, UiContentType::Decimal);
        d.insert("3.1.4x-");
        assert_eq!(d.text(), "3.14");
        let huge = "z".repeat(MAX_FIELD_CHARS * 2);
        let e = TextEdit::new(&huge, 0, UiContentType::Standard);
        assert_eq!(e.len(), MAX_FIELD_CHARS);
    }

    #[test]
    fn multibyte_utf8() {
        let mut e = TextEdit::new("héllo", 0, UiContentType::Standard);
        assert_eq!(e.len(), 5);
        e.set_caret(2, false);
        assert_eq!(e.prefix(2), "hé");
        assert!(e.backspace());
        assert_eq!(e.text(), "hllo");
        e.insert("€😀");
        assert_eq!(e.text(), "h€😀llo");
        assert_eq!(e.caret(), 3);
        e.left(true);
        e.left(true);
        assert_eq!(e.selected_text(), "€😀");
        assert!(e.delete());
        assert_eq!(e.text(), "hllo");
        let mut capped = TextEdit::new("", 2, UiContentType::Standard);
        capped.insert("日本語");
        assert_eq!(capped.text(), "日本", "limit counts characters, not bytes");
        capped.set_text("ñandú");
        assert_eq!(capped.text(), "ña");
        assert!(capped.caret() <= capped.len());
    }
}

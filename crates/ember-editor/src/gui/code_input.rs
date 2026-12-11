//! Typing into the script editor: the keys of a frame, applied in the order
//! they arrived, with the editor's indentation rules.
//!
//! egui hands a frame's input over as one list, and a fast typist (or a
//! busy frame, or an automation tool typing at 80 keys per second) puts
//! several letters, Enters and Tabs into the same list. The editor used to
//! take Enter out of the list with `consume_key`, which removes *every*
//! Enter of the frame and inserted one newline for all of them, after the
//! letters typed before it but before those typed between them: a typed
//! blank line vanished and text landed on the wrong line. This module
//! walks the events in order instead and applies each one, so the editor
//! never drops or reorders a typed character or newline. Events it does
//! not understand (Backspace, arrows, clipboard copy, shortcuts, clicks)
//! end the walk and stay, with everything after them, for the text widget,
//! which then applies them in their original order.
//!
//! Indentation follows the rule people who type their own indentation
//! expect: Enter copies the line's indentation (one level more after `{`),
//! but that indentation is *soft*. Spaces the user types on that fresh,
//! empty line replace it instead of adding to it, so code typed from a
//! tutorial line by line never turns into a staircase, and a `}` typed
//! there moves one level left (only then: a `}` after indentation the user
//! typed stays where they put it). The Tab key always indents: on a fresh
//! line it adds a level on top of the automatic indentation, never less.
//! Pasted code keeps its own shape: the block's common indentation is
//! re-based to where it lands and line breaks are normalised; tabs in the
//! indentation become spaces, nothing else is touched or re-indented.
//!
//! Brackets and quotes close themselves the way VS Code and Rider do it:
//! typing `(`, `[` or `"` in code (not in a comment or a string) before
//! whitespace, the end of the line or a closing bracket inserts the pair
//! with the caret between, and typing the closing character over one the
//! editor inserted steps over it instead of doubling it (so typing a whole
//! line from a tutorial, closers included, gives exactly that line).
//! Backspace between an empty pair the editor inserted removes both. A
//! completed call (`audio.play()`, see `script_editor`) leaves the caret
//! between its parentheses and swallows a `(` typed right after it.

use std::hash::{Hash, Hasher};

use egui::{Event, Key};

/// Spaces per indentation level.
pub const INDENT: usize = 4;

/// Indentation the editor inserted after Enter, still untouched by the
/// user: the caret sits right after it on an otherwise empty line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoIndent {
    /// Caret position (chars) right after the indentation.
    pub at: usize,
    /// Number of spaces inserted.
    pub len: usize,
    /// Hash of the whole text when it was inserted: any other edit
    /// (through the text widget, undo, a reload) invalidates the mark.
    pub text_hash: u64,
}

/// Closing characters the editor inserted itself (auto-closed brackets
/// and quotes, the parentheses of a completed call): typing the same
/// character over one of them steps over it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutoPairs {
    /// Char positions of the inserted closers, ascending.
    closers: Vec<usize>,
    /// Typing this character with the caret at this position does nothing
    /// (the `(` of a call the completion list just inserted).
    swallow: Option<(usize, char)>,
    /// Hash of the text the positions belong to: an edit the editor did not
    /// make (the text widget, undo, a reload) forgets them.
    text_hash: u64,
}

impl AutoPairs {
    /// The marks after a completion inserted text ending at `caret` (chars)
    /// of `text`: `closer` is the position of a `)` it inserted, `swallow`
    /// a character typing which right there is ignored.
    pub fn after_completion(
        text: &str,
        closer: Option<usize>,
        swallow: Option<(usize, char)>,
    ) -> Self {
        Self {
            closers: closer.into_iter().collect(),
            swallow,
            text_hash: hash_text(text),
        }
    }

    /// Is a closer the editor inserted at char position `at`?
    pub fn has_closer(&self, at: usize) -> bool {
        self.closers.contains(&at)
    }

    /// Keeps the positions only while they still describe `text`.
    fn validate(&mut self, text: &str) {
        if (!self.closers.is_empty() || self.swallow.is_some()) && hash_text(text) != self.text_hash
        {
            *self = Self::default();
        }
    }

    /// Moves the positions for chars `a..b` replaced by `n` chars.
    fn shift(&mut self, a: usize, b: usize, n: usize) {
        self.closers.retain(|&p| p < a || p >= b);
        for p in &mut self.closers {
            if *p >= b {
                *p = *p - (b - a) + n;
            }
        }
        self.swallow = None;
    }
}

/// Everything the editor remembers between frames about its own edits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditState {
    /// The soft indentation of a fresh line (see the module docs).
    pub indent: Option<AutoIndent>,
    /// Closers the editor inserted.
    pub pairs: AutoPairs,
}

/// Where the caret is, lexically, judged from the text of its line before
/// it (strings and `//` comments end with their line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineContext {
    /// In code.
    Code,
    /// Inside a string literal.
    Str,
    /// In a `//` comment.
    Comment,
}

/// The lexical context at the end of `prefix` (the line before the caret).
pub fn line_context(prefix: &str) -> LineContext {
    let mut in_str = false;
    let mut chars = prefix.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if in_str => {
                chars.next();
            }
            '"' => in_str = !in_str,
            '/' if !in_str && chars.peek() == Some(&'/') => return LineContext::Comment,
            _ => {}
        }
    }
    if in_str {
        LineContext::Str
    } else {
        LineContext::Code
    }
}

/// The closer of an opener the editor closes itself.
fn closer_of(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '"' => Some('"'),
        _ => None,
    }
}

/// What [`apply`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The new selection (anchor, caret) in chars, when anything was
    /// applied.
    pub selection: Option<(usize, usize)>,
    /// The text changed.
    pub changed: bool,
}

/// Where [`apply`] stops walking the events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Until {
    /// Apply everything it understands.
    End,
    /// Stop before the first Enter or Tab press (the completion list
    /// decides about that key first).
    Confirm,
}

fn hash_text(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Byte offset of char index `chars` (the end when past it).
pub fn byte_at(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(b, _)| b)
}

fn char_at(text: &str, byte: usize) -> usize {
    text[..byte].chars().count()
}

fn line_start(text: &str, byte: usize) -> usize {
    text[..byte].rfind('\n').map_or(0, |p| p + 1)
}

fn line_end(text: &str, byte: usize) -> usize {
    text[byte..].find('\n').map_or(text.len(), |p| byte + p)
}

fn leading_spaces(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

/// Expands tabs to spaces up to the next indentation stop, counting
/// columns from `col` (the column the text starts at).
pub fn expand_tabs(text: &str, col: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut c = col;
    for ch in text.chars() {
        match ch {
            '\t' => {
                let n = INDENT - c % INDENT;
                out.extend(std::iter::repeat_n(' ', n));
                c += n;
            }
            '\n' => {
                out.push('\n');
                c = 0;
            }
            _ => {
                out.push(ch);
                c += 1;
            }
        }
    }
    out
}

/// Is the caret (chars) at the end of its line?
fn at_line_end(text: &str, caret: usize) -> bool {
    let b = byte_at(text, caret);
    text[b..].is_empty() || text[b..].starts_with('\n')
}

/// Is the mark still describing `text` and the caret, on a line holding
/// nothing but the automatic indentation?
fn auto_valid(auto: &AutoIndent, text: &str, sel: (usize, usize)) -> bool {
    sel.0 == sel.1
        && sel.1 == auto.at
        && auto.at >= auto.len
        && hash_text(text) == auto.text_hash
        && at_line_end(text, auto.at)
}

/// Width (columns, tabs to the next stop) of `line`'s leading whitespace,
/// and the rest of the line.
fn split_indent(line: &str) -> (usize, &str) {
    let mut width = 0;
    for (i, c) in line.char_indices() {
        match c {
            ' ' => width += 1,
            '\t' => width += INDENT - width % INDENT,
            _ => return (width, &line[i..]),
        }
    }
    (width, "")
}

/// The text to insert for a paste of `pasted` at a caret whose line holds
/// `prefix` before it: line breaks normalised, indentation tabs expanded
/// (tabs after a line's first character, in strings say, are kept), blank
/// lines emptied, and the block's common indentation re-based to where it
/// lands (the caret's column when only indentation precedes it, else the
/// line's indentation for the lines after the first). Relative indentation
/// is kept exactly.
///
/// A selection made with the mouse usually starts at the first word of its
/// first line, so that line arrives without the indentation it had. When
/// the first line has none but the lines after it do, its indentation is
/// taken to be the next line's (one level less when the first line opens
/// a block with `{`): a block copied from inside a function lands with the
/// shape it had there instead of shifted by the caret's column.
pub fn rebase_paste(prefix: &str, pasted: &str) -> String {
    let text = pasted.replace("\r\n", "\n").replace('\r', "\n");
    let raw: Vec<&str> = text.split('\n').collect();
    let lines: Vec<(usize, &str)> = raw.iter().map(|l| split_indent(l)).collect();
    let at_indent = prefix.chars().all(|c| c == ' ' || c == '\t');
    let base = split_indent(prefix).0;
    let blank = |rest: &str| rest.trim().is_empty();
    let mut later = lines[1..]
        .iter()
        .filter(|(_, r)| !blank(r))
        .map(|(w, _)| *w);
    let next = later.next();
    let rest_min = next.into_iter().chain(later).min();
    let (first_w, first_rest) = lines[0];
    let first_indent = match next {
        Some(n) if first_w == 0 && !blank(first_rest) => {
            if first_rest.trim_end().ends_with('{') {
                n.saturating_sub(INDENT)
            } else {
                n
            }
        }
        _ => first_w,
    };
    // The first line counts towards the common indentation only when it
    // starts the line (pasted at the indentation); after code it continues
    // that line and is inserted as it is.
    let first = (at_indent && !blank(first_rest)).then_some(first_indent);
    let common = first.into_iter().chain(rest_min).min().unwrap_or(0);
    let mut out = String::with_capacity(text.len() + lines.len() * base);
    for (i, (w, rest)) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if blank(rest) {
            // Blank lines carry no indentation (no trailing spaces); a
            // whitespace-only paste is kept as typed.
            if lines.len() == 1 {
                out.push_str(raw[0]);
            }
            continue;
        }
        if i == 0 && !at_indent {
            out.push_str(raw[0]);
            continue;
        }
        let pad = if i == 0 {
            first_indent.saturating_sub(common)
        } else {
            base + w.saturating_sub(common)
        };
        out.extend(std::iter::repeat_n(' ', pad));
        out.push_str(rest);
    }
    out
}

/// The editor's buffer while events are applied.
struct Buf<'a> {
    text: &'a mut String,
    /// (anchor, caret) in chars.
    sel: (usize, usize),
    auto: &'a mut Option<AutoIndent>,
    pairs: &'a mut AutoPairs,
    changed: bool,
}

impl Buf<'_> {
    fn range(&self) -> (usize, usize) {
        (self.sel.0.min(self.sel.1), self.sel.0.max(self.sel.1))
    }

    /// Replaces the chars `a..b` with `s` and puts the caret after it.
    fn replace(&mut self, a: usize, b: usize, s: &str) {
        let (ba, bb) = (byte_at(self.text, a), byte_at(self.text, b));
        self.text.replace_range(ba..bb, s);
        let n = s.chars().count();
        self.pairs.shift(a, b, n);
        let c = a + n;
        self.sel = (c, c);
        self.changed = true;
    }

    /// The char at char position `at`, if any.
    fn char_at_pos(&self, at: usize) -> Option<char> {
        self.text[byte_at(self.text, at)..].chars().next()
    }

    /// Typing one character with an empty selection: swallowed after a
    /// completed call, stepping over a closer the editor inserted, or
    /// opening an auto-closed pair. Returns `false` to type it normally.
    fn typed_pair(&mut self, c: char) -> bool {
        let (a, b) = self.range();
        if a != b {
            return false;
        }
        if self.pairs.swallow.take() == Some((a, c)) {
            return true;
        }
        if matches!(c, ')' | ']' | '"')
            && self.pairs.has_closer(a)
            && self.char_at_pos(a) == Some(c)
        {
            self.pairs.closers.retain(|&p| p != a);
            self.sel = (a + 1, a + 1);
            return true;
        }
        let Some(close) = closer_of(c) else {
            return false;
        };
        let ba = byte_at(self.text, a);
        let prefix = &self.text[line_start(self.text, ba)..ba];
        if line_context(prefix) != LineContext::Code {
            return false;
        }
        // Only where a pair makes sense: before nothing, space or a closer.
        let next_ok = self
            .char_at_pos(a)
            .is_none_or(|n| n.is_whitespace() || matches!(n, ')' | ']' | '}' | ',' | ';' | ':'));
        let prev = prefix.chars().last();
        let prev_ok =
            c != '"' || !prev.is_some_and(|p| p.is_alphanumeric() || p == '_' || p == '"');
        if !next_ok || !prev_ok {
            return false;
        }
        self.auto.take();
        let mut pair = String::new();
        pair.push(c);
        pair.push(close);
        self.replace(a, a, &pair);
        self.sel = (a + 1, a + 1);
        let at = a + 1;
        let i = self.pairs.closers.partition_point(|&p| p < at);
        self.pairs.closers.insert(i, at);
        true
    }

    /// Backspace between an empty pair the editor inserted: removes both.
    fn delete_pair(&mut self) -> bool {
        let (a, b) = self.range();
        if a != b || a == 0 || !self.pairs.has_closer(a) {
            return false;
        }
        let (Some(open), Some(close)) = (self.char_at_pos(a - 1), self.char_at_pos(a)) else {
            return false;
        };
        if closer_of(open) != Some(close) {
            return false;
        }
        self.auto.take();
        self.replace(a - 1, a + 1, "");
        true
    }

    /// The valid soft-indentation mark, taken (any edit ends it).
    fn take_auto(&mut self) -> Option<AutoIndent> {
        let auto = self.auto.take()?;
        auto_valid(&auto, self.text, self.sel).then_some(auto)
    }

    fn typed(&mut self, t: &str) {
        let mut one = t.chars();
        if let (Some(c), None) = (one.next(), one.next())
            && self.typed_pair(c)
        {
            return;
        }
        let auto = self.take_auto();
        let (mut a, b) = self.range();
        if let Some(auto) = auto {
            if t.starts_with([' ', '\t']) {
                // The user's own indentation replaces the automatic one.
                a -= auto.len;
            } else if t.starts_with('}') {
                a -= auto.len.min(INDENT);
            }
        }
        let col = {
            let ba = byte_at(self.text, a);
            self.text[line_start(self.text, ba)..ba].chars().count()
        };
        let t = expand_tabs(t, col);
        self.replace(a, b, &t);
    }

    fn newline(&mut self) {
        let auto = self.take_auto();
        let (mut a, b) = self.range();
        let ba = byte_at(self.text, a);
        let ls = line_start(self.text, ba);
        let before = self.text[ls..ba].to_string();
        let mut indent = leading_spaces(&before);
        if let Some(auto) = auto {
            // Leaving an untouched fresh line: it keeps no trailing spaces,
            // and the next line gets the same indentation.
            a -= auto.len;
            indent = auto.len;
        }
        let opens = before.trim_end().ends_with('{');
        if opens {
            indent += INDENT;
        }
        let bb = byte_at(self.text, b);
        let closes_next = opens && self.text[bb..].starts_with('}');
        let pad = " ".repeat(indent);
        if closes_next {
            // `{|}`: the brace goes to its own line below the caret.
            let outer = " ".repeat(indent - INDENT);
            self.replace(a, b, &format!("\n{pad}\n{outer}"));
            let c = a + 1 + indent;
            self.sel = (c, c);
        } else {
            self.replace(a, b, &format!("\n{pad}"));
        }
        // Soft only on an empty line: Enter inside a line carries the rest
        // of it along, and what is typed there adds to the indentation.
        if indent > 0 && at_line_end(self.text, self.sel.1) {
            *self.auto = Some(AutoIndent {
                at: self.sel.1,
                len: indent,
                text_hash: hash_text(self.text),
            });
        }
    }

    /// Lines (byte starts) the selection touches.
    fn selected_lines(&self) -> Vec<usize> {
        let (a, b) = self.range();
        let (ba, bb) = (byte_at(self.text, a), byte_at(self.text, b));
        let mut starts = vec![line_start(self.text, ba)];
        let mut p = starts[0];
        while let Some(off) = self.text[p..].find('\n') {
            let next = p + off + 1;
            // A selection ending at a line's start does not include it.
            if next >= bb {
                break;
            }
            starts.push(next);
            p = next;
        }
        starts
    }

    fn multi_line(&self) -> bool {
        let (a, b) = self.range();
        a != b && {
            let (ba, bb) = (byte_at(self.text, a), byte_at(self.text, b));
            self.text[ba..bb].contains('\n')
        }
    }

    /// Indents (`by > 0`) or dedents every selected line by one level,
    /// keeping the selection on the same text.
    fn shift_lines(&mut self, indent: bool) {
        self.auto.take();
        let starts = self.selected_lines();
        let (mut anchor, mut caret) = self.sel;
        // From the last line up, so earlier offsets stay valid.
        for &s in starts.iter().rev() {
            let line_char = char_at(self.text, s);
            let delta: isize = if indent {
                if line_end(self.text, s) == s && starts.len() > 1 {
                    continue; // empty lines stay empty
                }
                self.text.insert_str(s, &" ".repeat(INDENT));
                INDENT as isize
            } else {
                let n = leading_spaces(&self.text[s..]).min(INDENT);
                if n == 0 {
                    continue;
                }
                self.text.replace_range(s..s + n, "");
                -(n as isize)
            };
            self.changed = true;
            let shift = |p: usize| -> usize {
                if p < line_char {
                    p
                } else if delta >= 0 {
                    p + delta as usize
                } else {
                    // Positions inside the removed spaces move to the
                    // line's new start.
                    let removed = delta.unsigned_abs();
                    if p < line_char + removed {
                        line_char
                    } else {
                        p - removed
                    }
                }
            };
            anchor = shift(anchor);
            caret = shift(caret);
        }
        self.sel = (anchor, caret);
    }

    fn tab(&mut self, shift: bool) {
        if shift {
            self.shift_lines(false);
        } else if self.multi_line() {
            self.shift_lines(true);
        } else {
            // Spaces to the next stop. On a fresh line this adds a level on
            // top of the automatic indentation: Tab always indents.
            self.auto.take();
            let (a, b) = self.range();
            let ba = byte_at(self.text, a);
            let col = self.text[line_start(self.text, ba)..ba].chars().count();
            self.replace(a, b, &" ".repeat(INDENT - col % INDENT));
        }
    }

    fn paste(&mut self, pasted: &str) {
        self.auto.take();
        let (a, b) = self.range();
        let ba = byte_at(self.text, a);
        let prefix = self.text[line_start(self.text, ba)..ba].to_string();
        let insert = rebase_paste(&prefix, pasted);
        self.replace(a, b, &insert);
    }
}

/// What an event means for the walk.
enum Step<'e> {
    Text(&'e str),
    Enter,
    Tab {
        shift: bool,
    },
    Paste(&'e str),
    /// Plain Backspace: the walk removes an empty auto-closed pair itself,
    /// anything else is the text widget's.
    Backspace,
    /// Changes nothing (letter key presses next to their text, releases,
    /// pointer movement): stays in the list for others.
    Skip,
    /// Something the text widget must apply: the walk ends here.
    Stop,
}

fn step(e: &Event) -> Step<'_> {
    match e {
        // The text widget ignores bare line breaks as text (Enter types
        // them), and so does the walk.
        Event::Text(t) if t.is_empty() || t == "\n" || t == "\r" => Step::Skip,
        Event::Text(t) => Step::Text(t),
        Event::Paste(t) if t.is_empty() => Step::Skip,
        Event::Paste(t) => Step::Paste(t),
        Event::Key { pressed: false, .. } => Step::Skip,
        Event::Key { key, modifiers, .. } => {
            let shortcut = modifiers.ctrl || modifiers.command || modifiers.mac_cmd;
            let plain = !shortcut && !modifiers.alt;
            match key {
                Key::Enter if plain => Step::Enter,
                Key::Tab if plain => Step::Tab {
                    shift: modifiers.shift,
                },
                Key::Backspace if plain && !modifiers.shift => Step::Backspace,
                // Escape closes the editor's popups (the editor keeps the
                // keyboard): the walk leaves it to them.
                Key::Escape
                | Key::Enter
                | Key::Tab
                | Key::Backspace
                | Key::Delete
                | Key::ArrowLeft
                | Key::ArrowRight
                | Key::ArrowUp
                | Key::ArrowDown
                | Key::Home
                | Key::End
                | Key::PageUp
                | Key::PageDown
                | Key::Insert
                | Key::Cut
                | Key::Copy
                | Key::Paste => Step::Stop,
                // Option/Alt types characters on many layouts (`{ } [ ] | @`
                // on German and French Macs); the character follows as
                // text. Only Ctrl/Command chords are shortcuts.
                _ if !shortcut => Step::Skip,
                _ => Step::Stop,
            }
        }
        Event::PointerMoved(_)
        | Event::MouseMoved(_)
        | Event::ModifiersChanged(_)
        | Event::MouseWheel { .. }
        | Event::WindowFocused(true) => Step::Skip,
        _ => Step::Stop,
    }
}

/// Applies the typing at the start of `events` to `text` with the
/// selection `sel` (anchor, caret; chars), in order, and removes what it
/// applied from `events`. Stops at the first event the text widget must
/// handle (see the module docs), or before the first Enter or Tab with
/// [`Until::Confirm`]. `auto` is the document's soft-indentation mark.
pub fn apply(
    text: &mut String,
    sel: (usize, usize),
    state: &mut EditState,
    events: &mut Vec<Event>,
    until: Until,
) -> Applied {
    let n = text.chars().count();
    state.pairs.validate(text);
    let mut buf = Buf {
        text,
        sel: (sel.0.min(n), sel.1.min(n)),
        auto: &mut state.indent,
        pairs: &mut state.pairs,
        changed: false,
    };
    let mut applied = false;
    let mut i = 0;
    while i < events.len() {
        let s = step(&events[i]);
        if until == Until::Confirm && matches!(s, Step::Enter | Step::Tab { .. }) {
            break;
        }
        match s {
            Step::Text(t) => buf.typed(t),
            Step::Enter => buf.newline(),
            Step::Tab { shift } => buf.tab(shift),
            Step::Paste(t) => buf.paste(t),
            Step::Backspace => {
                if !buf.delete_pair() {
                    break;
                }
            }
            Step::Skip => {
                i += 1;
                continue;
            }
            Step::Stop => break,
        }
        applied = true;
        events.remove(i);
    }
    if buf.changed {
        buf.pairs.text_hash = hash_text(buf.text);
    }
    Applied {
        selection: applied.then_some(buf.sel),
        changed: buf.changed,
    }
}

/// Removes the first press of `key` (plain, or with Shift) from `events`;
/// returns whether there was one. `InputState::consume_key` removes every
/// press of the frame, which loses the second of two quick Enters.
pub fn consume_first_press(events: &mut Vec<Event>, key: Key) -> bool {
    let found = events.iter().position(|e| {
        matches!(
            e,
            Event::Key { key: k, pressed: true, modifiers, .. }
                if *k == key && !modifiers.ctrl && !modifiers.command && !modifiers.alt && !modifiers.mac_cmd
        )
    });
    if let Some(i) = found {
        events.remove(i);
    }
    found.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Modifiers;

    fn key(k: Key) -> Event {
        Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    fn shift_key(k: Key) -> Event {
        Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::SHIFT,
        }
    }

    fn text(t: &str) -> Event {
        Event::Text(t.into())
    }

    /// Keyboard events for `s` the way egui-winit reports typing: a key
    /// press and its text per character, Enter as a key only.
    fn keyboard(s: &str) -> Vec<Event> {
        let mut out = Vec::new();
        for c in s.chars() {
            match c {
                '\n' => out.push(key(Key::Enter)),
                '\t' => out.push(key(Key::Tab)),
                ' ' => {
                    out.push(key(Key::Space));
                    out.push(text(" "));
                }
                c => {
                    if let Some(k) = Key::from_name(&c.to_ascii_uppercase().to_string()) {
                        out.push(key(k));
                    }
                    out.push(text(&c.to_string()));
                }
            }
        }
        out
    }

    /// Applies `events` one frame at a time (`per_frame` events each) to
    /// `text` with the caret at its end.
    fn run(text: &str, events: Vec<Event>, per_frame: usize) -> String {
        let mut t = text.to_string();
        let mut caret = t.chars().count();
        let mut auto = EditState::default();
        for chunk in events.chunks(per_frame.max(1)) {
            let mut ev = chunk.to_vec();
            let r = apply(&mut t, (caret, caret), &mut auto, &mut ev, Until::End);
            if let Some((_, c)) = r.selection {
                caret = c;
            }
            assert!(
                ev.iter()
                    .all(|e| !matches!(e, Event::Text(_) | Event::Paste(_))),
                "typing left behind: {ev:?}"
            );
        }
        t
    }

    const BLOCK: &str = "fn on_start() {\n    score = 1\n    if score > 0 {\n        score = 2\n    }\n}\n\nfn on_update(dt: float) {\n    let left = 3\n}";

    #[test]
    fn typing_own_indentation_never_staircases() {
        // Every frame size: one key per frame up to the whole text in one.
        for per_frame in [1, 2, 3, 7, 1000] {
            assert_eq!(run("", keyboard(BLOCK), per_frame), BLOCK, "{per_frame}");
        }
    }

    #[test]
    fn typing_without_indentation_is_indented_for_you() {
        let bare = "fn on_start() {\nscore = 1\nif score > 0 {\nscore = 2\n}\n}";
        let want =
            "fn on_start() {\n    score = 1\n    if score > 0 {\n        score = 2\n    }\n}";
        for per_frame in [1, 5, 1000] {
            assert_eq!(run("", keyboard(bare), per_frame), want);
        }
    }

    #[test]
    fn tab_after_enter_indents_one_more_level() {
        // Inside a function and an `if`: the automatic 8, Tab makes 12
        // (it used to replace the 8 with 4 and leave the block).
        let mut t = "fn f() {\n    if a {".to_string();
        let mut auto = EditState::default();
        let n = t.chars().count();
        let mut ev = vec![key(Key::Enter), key(Key::Tab), text("x")];
        apply(&mut t, (n, n), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "fn f() {\n    if a {\n            x");
        // At depth 1 Tab indents too (it used to do nothing).
        assert_eq!(run("", keyboard("fn f() {\n\tx"), 1), "fn f() {\n        x");
        // Never below the automatic indentation, however it arrives.
        for per_frame in [1, 1000] {
            let out = run("fn f() {\n    if a {", keyboard("\n\t\tx"), per_frame);
            assert_eq!(out, "fn f() {\n    if a {\n                x");
        }
        // Spaces still replace it (the user's own indentation).
        assert_eq!(
            run("fn f() {\n    if a {", keyboard("\n        x"), 1),
            "fn f() {\n    if a {\n        x"
        );
    }

    #[test]
    fn enter_inside_a_line_is_not_soft() {
        // Enter before `b` carries `b` along: a space typed there adds to
        // the indentation instead of replacing it.
        let mut t = "    total = a +b".to_string();
        let mut auto = EditState::default();
        let mut ev = vec![key(Key::Enter)];
        let r = apply(&mut t, (15, 15), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "    total = a +\n    b");
        assert!(auto.indent.is_none(), "no soft mark on a line with text");
        let c = r.selection.unwrap().1;
        let mut ev = vec![text(" ")];
        apply(&mut t, (c, c), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "    total = a +\n     b");
        // A mark made stale by text after the caret is ignored too.
        let mut t = "fn f() {".to_string();
        let mut ev = vec![key(Key::Enter)];
        apply(&mut t, (8, 8), &mut auto, &mut ev, Until::End);
        let mark = auto.indent.unwrap();
        assert!(auto_valid(&mark, &t, (13, 13)));
        let mut moved = t.clone();
        moved.push('z');
        assert!(!auto_valid(&mark, &moved, (13, 13)));
    }

    #[test]
    fn option_typed_characters_keep_the_walk_going() {
        // Option+8/9 type `{`/`}` on German Macs: the key carries `alt`
        // and the character follows as text.
        let alt = |k| Event::Key {
            key: k,
            physical_key: Some(k),
            pressed: true,
            repeat: false,
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::NONE
            },
        };
        let mut ev = keyboard("fn f() ");
        ev.extend([alt(Key::Num8), text("{")]);
        ev.extend(keyboard("\nx\n"));
        ev.extend([alt(Key::Num9), text("}"), text("!")]);
        for per_frame in [1, 1000] {
            assert_eq!(
                run("", ev.clone(), per_frame),
                "fn f() {\n    x\n}!",
                "{per_frame}"
            );
        }
        // Alt+Enter and Ctrl/Command chords still stop it.
        let mut t = String::new();
        let mut auto = EditState::default();
        let mut ev = vec![alt(Key::Enter), text("x")];
        assert_eq!(
            apply(&mut t, (0, 0), &mut auto, &mut ev, Until::End),
            Applied::default()
        );
    }

    #[test]
    fn escape_is_left_to_the_popups() {
        let mut t = String::new();
        let mut auto = EditState::default();
        let mut ev = vec![text("a"), key(Key::Escape), text("b")];
        apply(&mut t, (0, 0), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "a");
        assert_eq!(ev.len(), 2, "Escape and what follows are handled after it");
    }

    #[test]
    fn brackets_and_quotes_close_themselves_and_are_typed_over() {
        // Typing a whole line, closers included, gives exactly that line,
        // at any frame split.
        for line in [
            "print(\"hi\")",
            "let a = f(g(x), [1, 2])",
            "audio.play(\"assets/a.wav\")",
            "let s = \"a(b\"",
        ] {
            for per_frame in [1, 3, 1000] {
                assert_eq!(
                    run("", keyboard(line), per_frame),
                    line,
                    "{line} {per_frame}"
                );
            }
        }
        // The pair is inserted with the caret between.
        let mut t = String::new();
        let mut st = EditState::default();
        let mut ev = vec![text("f"), text("(")];
        let r = apply(&mut t, (0, 0), &mut st, &mut ev, Until::End);
        assert_eq!(t, "f()");
        assert_eq!(r.selection, Some((2, 2)));
        // Backspace between them removes both.
        let mut ev = vec![key(Key::Backspace)];
        let r = apply(&mut t, (2, 2), &mut st, &mut ev, Until::End);
        assert_eq!(t, "f");
        assert_eq!(r.selection, Some((1, 1)));
        assert!(ev.is_empty());
        // Not before a word, and not in comments or strings.
        assert_eq!(run("", keyboard("(x"), 1), "(x)");
        let mut t = "x".to_string();
        let mut st = EditState::default();
        let mut ev = vec![text("(")];
        apply(&mut t, (0, 0), &mut st, &mut ev, Until::End);
        assert_eq!(t, "(x", "before a word");
        assert_eq!(run("// note ", keyboard("("), 1), "// note (");
        assert_eq!(run("let s = \"a ", keyboard("("), 1), "let s = \"a (");
        // A `)` the user typed earlier is not stepped over.
        let mut t = "f()".to_string();
        let mut st = EditState::default();
        let mut ev = vec![text(")")];
        apply(&mut t, (2, 2), &mut st, &mut ev, Until::End);
        assert_eq!(t, "f())");
        // An edit by someone else (the widget, undo) forgets the closers.
        let mut t = String::new();
        let mut st = EditState::default();
        let mut ev = vec![text("(")];
        apply(&mut t, (0, 0), &mut st, &mut ev, Until::End);
        t.insert(0, 'z');
        let mut ev = vec![text(")")];
        apply(&mut t, (2, 2), &mut st, &mut ev, Until::End);
        assert_eq!(t, "z())");
    }

    #[test]
    fn a_completed_call_swallows_the_typed_parenthesis() {
        // The completion inserted `play()` with the caret inside.
        let mut t = "audio.play()".to_string();
        let mut st = EditState {
            indent: None,
            pairs: AutoPairs::after_completion("audio.play()", Some(11), Some((11, '('))),
        };
        let mut ev = keyboard("(\"a\")");
        apply(&mut t, (11, 11), &mut st, &mut ev, Until::End);
        assert_eq!(t, "audio.play(\"a\")");
        // Only right away: after other typing `(` is typed.
        let mut t = "f()".to_string();
        let mut st = EditState {
            indent: None,
            pairs: AutoPairs::after_completion("f()", Some(2), Some((2, '('))),
        };
        let mut ev = keyboard("x(");
        apply(&mut t, (2, 2), &mut st, &mut ev, Until::End);
        assert_eq!(t, "f(x())");
    }

    #[test]
    fn line_context_sees_strings_and_comments() {
        assert_eq!(line_context("let a = "), LineContext::Code);
        assert_eq!(line_context("let a = \"x"), LineContext::Str);
        assert_eq!(line_context("let a = \"x\\\"y"), LineContext::Str);
        assert_eq!(line_context("let a = \"x\" "), LineContext::Code);
        assert_eq!(line_context("x = 1 // an"), LineContext::Comment);
        assert_eq!(line_context("x = \"//\" + "), LineContext::Code);
    }

    #[test]
    fn blank_lines_survive_any_frame_split() {
        let src = "var total = 0\nvar elapsed = 0.0\n\nfn on_start() {\n    total = 1\n}\n";
        for per_frame in [1, 2, 4, 1000] {
            assert_eq!(run("", keyboard(src), per_frame), src, "{per_frame}");
        }
        // Two Enters alone in one frame make two lines.
        assert_eq!(
            run("var a = 1", vec![key(Key::Enter), key(Key::Enter)], 2),
            "var a = 1\n\n"
        );
        // Letters between Enters land between them.
        let ev = vec![
            text("x"),
            key(Key::Enter),
            text("y"),
            key(Key::Enter),
            text("z"),
        ];
        assert_eq!(run("", ev, 5), "x\ny\nz");
    }

    #[test]
    fn a_blank_line_inside_a_block_keeps_no_trailing_spaces() {
        let ev = keyboard("fn f() {\na = 1\n\nb = 2");
        assert_eq!(run("", ev, 1), "fn f() {\n    a = 1\n\n    b = 2");
    }

    #[test]
    fn closing_brace_dedents_only_automatic_indentation() {
        // On the automatic indentation, `}` moves one level left.
        assert_eq!(
            run("", keyboard("fn f() {\nif a {\nb = 1\n}\n}"), 1),
            "fn f() {\n    if a {\n        b = 1\n    }\n}"
        );
        // Typed indentation is where the user wants the brace.
        assert_eq!(
            run("    if a {\n        b = 1", keyboard("\n    }"), 1),
            "    if a {\n        b = 1\n    }"
        );
    }

    #[test]
    fn enter_between_braces_opens_the_block() {
        let mut t = "fn f() {}".to_string();
        let mut auto = EditState::default();
        let mut ev = vec![key(Key::Enter)];
        let r = apply(&mut t, (8, 8), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "fn f() {\n    \n}");
        assert_eq!(r.selection, Some((13, 13)), "caret on the inner line");
        let mut ev = keyboard("x = 1");
        let r = apply(&mut t, (13, 13), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "fn f() {\n    x = 1\n}");
        assert!(r.changed);
    }

    #[test]
    fn the_soft_indentation_ends_with_any_other_edit() {
        let mut t = "fn f() {".to_string();
        let mut auto = EditState::default();
        let mut ev = vec![key(Key::Enter)];
        apply(&mut t, (8, 8), &mut auto, &mut ev, Until::End);
        assert!(auto.indent.is_some());
        // The text changed elsewhere (the widget, an undo): spaces add.
        t.insert(0, ' ');
        let mut ev = vec![text(" ")];
        apply(&mut t, (14, 14), &mut auto, &mut ev, Until::End);
        assert_eq!(t, " fn f() {\n     ");
        assert!(auto.indent.is_none());
        // A caret moved away: spaces add.
        let mut t = "fn f() {".to_string();
        let mut ev = vec![key(Key::Enter)];
        apply(&mut t, (8, 8), &mut auto, &mut ev, Until::End);
        let mut ev = vec![text(" ")];
        apply(&mut t, (0, 0), &mut auto, &mut ev, Until::End);
        assert_eq!(t, " fn f() {\n    ");
    }

    #[test]
    fn stops_at_what_the_text_widget_handles() {
        let mut t = String::new();
        let mut auto = EditState::default();
        let mut ev = vec![text("ab"), key(Key::Backspace), text("c"), key(Key::Enter)];
        let r = apply(&mut t, (0, 0), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "ab");
        assert_eq!(r.selection, Some((2, 2)));
        assert_eq!(ev.len(), 3, "Backspace and what follows stay in order");
        // Shortcuts stop the walk too.
        let mut ev = vec![
            Event::Key {
                key: Key::Z,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            },
            text("x"),
        ];
        let r = apply(&mut t, (2, 2), &mut auto, &mut ev, Until::End);
        assert_eq!(r, Applied::default());
        assert_eq!(ev.len(), 2);
        // Until::Confirm leaves Enter and Tab for the completion list.
        let mut ev = vec![text("n"), key(Key::Enter), text("x")];
        let r = apply(&mut t, (2, 2), &mut auto, &mut ev, Until::Confirm);
        assert_eq!(t, "abn");
        assert!(r.changed);
        assert!(matches!(
            ev[0],
            Event::Key {
                key: Key::Enter,
                ..
            }
        ));
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut t = "let a = 1".to_string();
        let mut auto = EditState::default();
        let mut ev = vec![text("b")];
        let r = apply(&mut t, (5, 4), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "let b = 1");
        assert_eq!(r.selection, Some((5, 5)));
        let mut ev = vec![key(Key::Enter)];
        apply(&mut t, (5, 9), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "let b\n");
    }

    #[test]
    fn paste_keeps_the_shape_and_rebases_it() {
        let block = "fn on_start() {\n    print(\"hi\")\n}\n";
        // At column 0: exactly as copied.
        assert_eq!(rebase_paste("", block), block);
        // At the indentation of a block: every line moves by that much.
        assert_eq!(
            rebase_paste("    ", block),
            "fn on_start() {\n        print(\"hi\")\n    }\n"
        );
        // Copied with its indentation from a deeper level.
        assert_eq!(
            rebase_paste(
                "    ",
                "        a = 1\n        if a {\n            b()\n        }"
            ),
            "a = 1\n    if a {\n        b()\n    }"
        );
        // After code: the first line continues it, the rest follow the
        // line's indentation.
        assert_eq!(
            rebase_paste("    x = ", "foo(\n    1,\n)"),
            "foo(\n        1,\n    )"
        );
        // One line pasted at the indentation loses its own indentation.
        assert_eq!(rebase_paste("    ", "    x = 1"), "x = 1");
        // Mid-line, one line is verbatim.
        assert_eq!(rebase_paste("a", "  b"), "  b");
        // Windows line breaks, tabs and blank lines with spaces.
        assert_eq!(
            rebase_paste("", "if a {\r\n\tb()\r\n   \r\n}"),
            "if a {\n    b()\n\n}"
        );
        // Spaces alone are pasted as they are.
        assert_eq!(rebase_paste("", "    "), "    ");
    }

    #[test]
    fn a_selection_from_the_first_word_keeps_its_shape() {
        // Copied from `if` inside a function: `if` lost its indentation,
        // the rest kept theirs. At depth 1 it lands as it was.
        let copied = "if a {\n        b()\n    }";
        assert_eq!(rebase_paste("    ", copied), "if a {\n        b()\n    }");
        // At column 0 the block moves left as a whole.
        assert_eq!(rebase_paste("", copied), "if a {\n    b()\n}");
        // Deeper.
        assert_eq!(
            rebase_paste("        ", copied),
            "if a {\n            b()\n        }"
        );
        // A first line that does not open a block sits at the next line's
        // indentation.
        assert_eq!(
            rebase_paste("    ", "x = 1\n        y = 2\n        z = 3"),
            "x = 1\n    y = 2\n    z = 3"
        );
        // A whole function copied from column 0 is unchanged.
        let f = "fn f() {\n    x()\n}";
        assert_eq!(rebase_paste("", f), f);
        assert_eq!(rebase_paste("    ", f), "fn f() {\n        x()\n    }");
        // After code, the lines below follow the line's indentation.
        assert_eq!(
            rebase_paste("    let f = ", "fn() {\n        b()\n    }"),
            "fn() {\n        b()\n    }"
        );
    }

    #[test]
    fn paste_keeps_tabs_inside_lines() {
        assert_eq!(rebase_paste("", "print(\"a\tb\")"), "print(\"a\tb\")");
        // Indentation tabs become spaces, the tab in the string stays.
        assert_eq!(
            rebase_paste("", "if a {\n\tprint(\"x\ty\")\n}"),
            "if a {\n    print(\"x\ty\")\n}"
        );
        // Mid-line, the first line is inserted exactly.
        assert_eq!(rebase_paste("x = ", "\"a\tb\""), "\"a\tb\"");
        assert_eq!(rebase_paste("x = ", "\t1\n\t2"), "\t1\n2");
    }

    #[test]
    fn paste_through_events() {
        let mut t = "fn f() {".to_string();
        let mut auto = EditState::default();
        // Enter (automatic indentation), then paste indented code.
        let mut ev = vec![
            key(Key::Enter),
            Event::Paste("    let a = 1\n    if a > 0 {\n        print(a)\n    }".into()),
        ];
        let r = apply(&mut t, (8, 8), &mut auto, &mut ev, Until::End);
        assert_eq!(
            t,
            "fn f() {\n    let a = 1\n    if a > 0 {\n        print(a)\n    }"
        );
        assert_eq!(r.selection.unwrap().1, t.chars().count());
        assert!(ev.is_empty());
        assert!(auto.indent.is_none());
    }

    #[test]
    fn tab_and_shift_tab_shift_selected_lines() {
        let mut t = "a\nb\n\nc".to_string();
        let mut auto = EditState::default();
        let mut ev = vec![key(Key::Tab)];
        let r = apply(&mut t, (0, 6), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "    a\n    b\n\n    c");
        assert_eq!(r.selection, Some((4, 18)));
        let mut ev = vec![shift_key(Key::Tab)];
        let r = apply(&mut t, (4, 18), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "a\nb\n\nc");
        assert_eq!(r.selection, Some((0, 6)));
        // Shift+Tab on one line, with fewer spaces than a level.
        let mut t = "  x".to_string();
        let mut ev = vec![shift_key(Key::Tab)];
        apply(&mut t, (3, 3), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "x");
        // Tab in the middle of a line goes to the next stop.
        let mut t = "ab".to_string();
        let mut ev = vec![key(Key::Tab)];
        apply(&mut t, (2, 2), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "ab  ");
    }

    #[test]
    fn unicode_text_keeps_char_positions() {
        let mut t = "// héllo ✓".to_string();
        let mut auto = EditState::default();
        let n = t.chars().count();
        let mut ev = keyboard("\nvar é = 1");
        let r = apply(&mut t, (n, n), &mut auto, &mut ev, Until::End);
        assert_eq!(t, "// héllo ✓\nvar é = 1");
        assert_eq!(r.selection.unwrap().1, t.chars().count());
        // A selection past the end is clamped, not a panic.
        let mut ev = vec![text("!")];
        apply(&mut t, (999, 999), &mut auto, &mut ev, Until::End);
        assert!(t.ends_with('!'));
    }

    #[test]
    fn consume_first_press_takes_one() {
        let mut ev = vec![key(Key::Enter), text("a"), key(Key::Enter)];
        assert!(consume_first_press(&mut ev, Key::Enter));
        assert_eq!(ev.len(), 2);
        assert!(matches!(
            ev[1],
            Event::Key {
                key: Key::Enter,
                ..
            }
        ));
        assert!(consume_first_press(&mut ev, Key::Enter));
        assert!(!consume_first_press(&mut ev, Key::Enter));
    }
}

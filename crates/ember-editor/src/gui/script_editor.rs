//! The Spark code editor: one dock tab per open script.
//!
//! It highlights with the real Spark lexer (so colours always agree with
//! the compiler), shows line numbers and error markers in a gutter,
//! underlines the exact text of each error and warning (hover it for the
//! message and its "did you mean" help, see [`super::script_diagnostics`]),
//! lists diagnostics in a fixed strip (clicking one jumps to it, and a
//! misspelt name has a one-click fix), auto-indents,
//! converts tabs to spaces, has a find & replace bar (see [`super::find`])
//! and type-aware completion (see [`super::completion`]), and never silently
//! loses work: files changed on disk reload automatically when there are no
//! local edits and raise a conflict banner when there are.
//!
//! The gutter is also the debugger's: clicking it toggles a breakpoint
//! (saved with the project, see `core::debugger`), and while a script is
//! paused the line it stopped at is highlighted. Breakpoints shown in a
//! buffer follow its edits; the saved ones stay relative to the file on
//! disk (the code the game runs) and take the buffer's positions on save,
//! so discarding edits never leaves them moved.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{Color32, FontId, RichText, TextBuffer, Ui};
use ember_runtime::core::assets::AssetSource;
use spark::lexer::{TokenKind, tokenize};

use super::find::{self, FindRequest, FindState};
use super::icons;
use super::line_edits::LineEdit;
use super::script_diagnostics as diag;
use super::state::{ScriptDoc, Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::debugger::{LineShift, shift_breakpoints};
use crate::core::{EditorCore, EditorError};

/// Code colours.
mod syntax {
    use egui::Color32;
    pub const KEYWORD: Color32 = Color32::from_rgb(0xc6, 0x8a, 0xe6);
    pub const TYPE: Color32 = Color32::from_rgb(0x5f, 0xc4, 0xc0);
    pub const FUNCTION: Color32 = Color32::from_rgb(0x82, 0xaa, 0xf0);
    pub const HOOK: Color32 = Color32::from_rgb(0xf2, 0xa4, 0x5a);
    pub const STRING: Color32 = Color32::from_rgb(0x9c, 0xcc, 0x7a);
    pub const NUMBER: Color32 = Color32::from_rgb(0xe8, 0xb4, 0x6a);
    pub const COMMENT: Color32 = Color32::from_rgb(0x6e, 0x75, 0x80);
    pub const PUNCT: Color32 = Color32::from_rgb(0xa8, 0xae, 0xb8);
    pub const TEXT: Color32 = Color32::from_rgb(0xdc, 0xdf, 0xe4);
    pub const SELF_KW: Color32 = Color32::from_rgb(0xe0, 0x6c, 0x75);
}

const TYPE_NAMES: &[&str] = &[
    "unit",
    "bool",
    "int",
    "float",
    "str",
    "vec2",
    "vec3",
    "quat",
    "entity",
    "coroutine",
];

fn is_hook(name: &str) -> bool {
    name.starts_with("on_")
}

/// Type argument and parameter lists (`Stack<int>`, `fn max_of<T>`): a
/// `<` written right after a name, closed by a matching `>` with only
/// type syntax in between. Returns, per token, whether it is inside such
/// a list, and per name before one, whether the list is followed by `(`
/// (a generic call).
fn type_arg_lists(tokens: &[spark::lexer::Token]) -> (Vec<bool>, Vec<bool>) {
    use TokenKind as K;
    let mut inside = vec![false; tokens.len()];
    let mut calls = vec![false; tokens.len()];
    for i in 0..tokens.len() {
        let (K::Ident(_), Some(lt)) = (&tokens[i].kind, tokens.get(i + 1)) else {
            continue;
        };
        if lt.kind != K::Lt || tokens[i].span.end != lt.span.start {
            continue;
        }
        let mut depth = 0i32;
        let mut close = None;
        for (j, t) in tokens.iter().enumerate().skip(i + 1).take(48) {
            match t.kind {
                K::Lt => depth += 1,
                K::Gt => depth -= 1,
                K::Shr => depth -= 2,
                K::Ident(_)
                | K::Comma
                | K::Dot
                | K::Colon
                | K::Arrow
                | K::Fn
                | K::LParen
                | K::RParen
                | K::LBracket
                | K::RBracket
                | K::LBrace
                | K::RBrace => {}
                _ => break,
            }
            if depth <= 0 {
                close = (depth == 0 || t.kind == K::Shr).then_some(j);
                break;
            }
        }
        let Some(close) = close else { continue };
        for flag in &mut inside[i + 2..close] {
            *flag = true;
        }
        calls[i] = tokens.get(close + 1).is_some_and(|t| t.kind == K::LParen);
    }
    (inside, calls)
}

/// Background of find matches.
const MATCH_BG: Color32 = Color32::from_rgba_premultiplied(0x55, 0x31, 0x0e, 90);
/// Background of the current find match.
const CURRENT_MATCH_BG: Color32 = Color32::from_rgba_premultiplied(0xc2, 0x6e, 0x1f, 200);

/// Words that are keywords only at the start of a top-level item.
const CONTEXTUAL_KEYWORDS: [&str; 5] = ["pub", "signal", "interface", "implements", "test"];

/// Builds a syntax-highlighted layout job for Spark source. `marks` are byte
/// ranges to highlight (find matches); `current` is drawn more strongly.
/// `font` draws the code; strings and comments always use the plain
/// monospace font of its size, so ligatures (see
/// [`super::theme::code_ligatures_family`]) never change text.
pub fn highlight(
    source: &str,
    font: FontId,
    marks: &[(usize, usize)],
    current: Option<(usize, usize)>,
) -> LayoutJob {
    let (tokens, _) = tokenize(source);
    let (in_type_args, generic_call) = type_arg_lists(&tokens);
    let mut job = LayoutJob::default();
    // Strings and comments are text, not code: drawn without ligatures
    // even when `font` has them (`"a -> b"` shows the `->` typed).
    let plain = FontId::new(font.size, egui::FontFamily::Monospace);
    let fmt = |color: Color32| {
        let f = if color == syntax::STRING || color == syntax::COMMENT {
            plain.clone()
        } else {
            font.clone()
        };
        TextFormat::simple(f, color)
    };
    let mut pos = 0usize;
    let mut prev_kind: Option<&TokenKind> = None;
    let len = source.len();
    let push = |job: &mut LayoutJob, from: usize, to: usize, color: Color32| {
        if from >= to || to > len || !source.is_char_boundary(from) || !source.is_char_boundary(to)
        {
            return;
        }
        // Split around find marks (sorted and disjoint): only the marks
        // overlapping `from..to` are visited, so highlighting stays linear
        // in tokens + matches.
        let mut cur = from;
        let first = marks.partition_point(|&(_, me)| me <= from);
        for &(ms, me) in marks[first..].iter().take_while(|&&(ms, _)| ms < to) {
            let (s, e) = (ms.max(cur), me.min(to));
            if s >= e || !source.is_char_boundary(s) || !source.is_char_boundary(e) {
                continue;
            }
            if cur < s {
                job.append(&source[cur..s], 0.0, fmt(color));
            }
            let mut f = fmt(color);
            f.background = if current == Some((ms, me)) {
                CURRENT_MATCH_BG
            } else {
                MATCH_BG
            };
            job.append(&source[s..e], 0.0, f);
            cur = e;
        }
        if cur < to {
            job.append(&source[cur..to], 0.0, fmt(color));
        }
    };
    for (i, t) in tokens.iter().enumerate() {
        let (s, e) = (t.span.start as usize, t.span.end as usize);
        if matches!(t.kind, TokenKind::Eof) {
            break;
        }
        if s > pos {
            // Gaps hold whitespace and comments.
            let gap = &source[pos.min(len)..s.min(len)];
            let color = if gap.trim().is_empty() {
                syntax::TEXT
            } else {
                syntax::COMMENT
            };
            push(&mut job, pos, s, color);
        }
        if matches!(t.kind, TokenKind::Newline) {
            push(&mut job, s.max(pos), e, syntax::TEXT);
            pos = e.max(pos);
            prev_kind = Some(&t.kind);
            continue;
        }
        let next_is_call = tokens
            .get(i + 1)
            .is_some_and(|n| matches!(n.kind, TokenKind::LParen))
            || generic_call[i];
        let color = match &t.kind {
            TokenKind::Int(_) | TokenKind::Float(_) => syntax::NUMBER,
            TokenKind::Str(_) => syntax::STRING,
            TokenKind::SelfKw => syntax::SELF_KW,
            TokenKind::True | TokenKind::False => syntax::NUMBER,
            TokenKind::Ident(name) => {
                // Asset and value types (`prefab`, `sound`, `color`) are
                // ordinary words elsewhere: a type only after `:` or `->`.
                let asset_type = matches!(prev_kind, Some(TokenKind::Colon | TokenKind::Arrow))
                    && (ember_runtime::bindings::asset_type_extensions(name).is_some()
                        || ember_runtime::bindings::is_value_type(name));
                // Contextual keywords (`pub`, `signal`, `interface`,
                // `implements`) start a top-level item and are followed
                // by a name or a declaration keyword; anywhere else they
                // are ordinary names.
                let at_item_start = matches!(
                    prev_kind,
                    None | Some(TokenKind::Newline | TokenKind::Semi | TokenKind::RBrace)
                ) || (name != "pub"
                    && matches!(prev_kind, Some(TokenKind::Ident(p)) if p == "pub"));
                let next_starts_item = tokens.get(i + 1).is_some_and(|n| {
                    if name == "test" {
                        // `test "name" { ... }`
                        return matches!(n.kind, TokenKind::Str(_));
                    }
                    matches!(
                        n.kind,
                        TokenKind::Ident(_) | TokenKind::Fn | TokenKind::Var | TokenKind::Let
                    )
                });
                if TYPE_NAMES.contains(&name.as_str()) || asset_type || in_type_args[i] {
                    syntax::TYPE
                } else if at_item_start
                    && next_starts_item
                    && CONTEXTUAL_KEYWORDS.contains(&name.as_str())
                {
                    syntax::KEYWORD
                } else if matches!(prev_kind, Some(TokenKind::Fn)) && is_hook(name) {
                    syntax::HOOK
                } else if matches!(prev_kind, Some(TokenKind::Fn)) || next_is_call {
                    syntax::FUNCTION
                } else {
                    syntax::TEXT
                }
            }
            k if TokenKind::keyword(&k.describe().replace('`', "")).is_some() => syntax::KEYWORD,
            TokenKind::Fn
            | TokenKind::Let
            | TokenKind::Var
            | TokenKind::Export
            | TokenKind::If
            | TokenKind::Else
            | TokenKind::While
            | TokenKind::For
            | TokenKind::In
            | TokenKind::Return
            | TokenKind::Break
            | TokenKind::Continue
            | TokenKind::And
            | TokenKind::Or
            | TokenKind::Not => syntax::KEYWORD,
            _ => syntax::PUNCT,
        };
        push(&mut job, s.max(pos), e, color);
        pos = e.max(pos);
        prev_kind = Some(&t.kind);
    }
    if pos < len {
        let rest = &source[pos..];
        let color = if rest.trim().is_empty() {
            syntax::TEXT
        } else {
            syntax::COMMENT
        };
        push(&mut job, pos, len, color);
    }
    job
}

fn mtime(core: &EditorCore, path: &str) -> Option<SystemTime> {
    std::fs::metadata(core.project_dir.join(path))
        .and_then(|m| m.modified())
        .ok()
}

/// The 1-based line of the cursor in an open script's editor.
pub fn cursor_line(ctx: &egui::Context, ui: &UiState, path: &str) -> Option<usize> {
    let doc = ui.scripts.get(path)?;
    let state = egui::TextEdit::load_state(ctx, editor_id(path))?;
    let index = state.cursor.char_range()?.primary.index.0;
    Some(line_of(&doc.text, byte_index(&doc.text, index)))
}

/// The 1-based line containing byte offset `byte`.
fn line_of(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].matches('\n').count() + 1
}

/// The line under a vertical position, given the top of every line
/// (ascending, from [`line_tops`]) and the bottom of the last row; the
/// inverse of looking a line's top up in `tops`.
fn gutter_line(y: f32, tops: &[f32], bottom: f32) -> Option<usize> {
    if tops.first().is_none_or(|t| y < *t) || y >= bottom {
        return None;
    }
    Some(tops.partition_point(|t| *t <= y))
}

/// Opens a script tab (loading it if needed) and optionally moves the
/// cursor to (line, column).
pub fn open_at(core: &mut EditorCore, ui: &mut UiState, path: &str, goto: Option<(usize, usize)>) {
    if !load(core, ui, path) {
        return;
    }
    if let Some(doc) = ui.scripts.get_mut(path) {
        doc.goto = goto.or(doc.goto);
        doc.goto_reveal_only = false;
    }
    ui.open_tab(Tab::Script(path.to_string()));
    // The opened script owns the keyboard: Undo, Ctrl+G and F12 act on it.
    ui.focus.scope = Some(Tab::Script(path.to_string()));
}

/// Shows a script at a line without giving it the keyboard: the tab comes
/// to the front, scrolled to the line with the caret on it, but keyboard
/// focus (and the panel that owns the keyboard) stays where it was. Used
/// when something other than the user opens a script (the debugger
/// stopping at a breakpoint): keys meant for the game must never type into
/// the code, and the code takes the keyboard only when the user clicks it.
pub fn reveal_at(core: &mut EditorCore, ui: &mut UiState, path: &str, line: usize, col: usize) {
    if !load(core, ui, path) {
        return;
    }
    if let Some(doc) = ui.scripts.get_mut(path) {
        doc.goto = Some((line, col));
        doc.goto_reveal_only = true;
    }
    ui.open_tab(Tab::Script(path.to_string()));
}

/// Loads a script's document from disk unless it is loaded already,
/// without opening or focusing a tab. Returns whether it is loaded.
fn load(core: &EditorCore, ui: &mut UiState, path: &str) -> bool {
    if ui.scripts.contains_key(path) {
        return true;
    }
    match core.assets.read_string(path) {
        Ok(text) => {
            let doc = ScriptDoc {
                saved: text.clone(),
                text,
                disk_mtime: mtime(core, path),
                ..Default::default()
            };
            ui.scripts.insert(path.to_string(), doc);
            true
        }
        Err(e) => {
            ui.error(format!("Cannot open {path}: {e}"));
            false
        }
    }
}

/// Closes a script tab right away, after the close dialog's Save or Don't
/// save: the document is dropped and the tab leaves the dock in the same
/// frame, so nothing reloads the file into a tab the user just closed.
pub fn close(core: &mut EditorCore, ui: &mut UiState, path: &str, save_first: bool) {
    if save_first {
        save(core, ui, path);
        if ui.scripts.get(path).is_some_and(ScriptDoc::dirty) {
            // The save failed (and said why): keep the work open.
            return;
        }
    }
    ui.scripts.remove(path);
    ui.close_tab_now(&Tab::Script(path.to_string()));
}

/// Opens a script tab.
pub fn open(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    open_at(core, ui, path, None);
}

/// Brings a document's derived state up to date with its text: the
/// diagnostics, and the breakpoints shown for it (they follow edits, and
/// pick up changes of the saved breakpoints made elsewhere — the Debug
/// panel, RPC). Cheap when nothing changed: no copies, one comparison.
pub fn refresh_doc(core: &EditorCore, path: &str, doc: &mut ScriptDoc) {
    let edited = doc.text != doc.last_checked;
    // Another script, scene or prefab changed the names and tags there are,
    // or a script changed (an imported module's exports may have).
    let scripts = core.scripts_version();
    if edited || doc.names_version != core.project_names_version() || doc.scripts_version != scripts
    {
        doc.scripts_version = scripts;
        if edited {
            doc.breakpoints = shift_breakpoints(&doc.last_checked, &doc.text, &doc.breakpoints);
        }
        (doc.diagnostics, doc.code_lines) = core.check_script_lines(path, &doc.text);
        doc.names_version = core.project_names_version();
        if edited {
            doc.last_checked = doc.text.clone();
        }
    }
    let generation = core.breakpoint_generation();
    if doc.bp_generation != Some(generation) {
        doc.bp_generation = Some(generation);
        // The saved breakpoints are relative to the saved text.
        doc.breakpoints = shift_breakpoints(&doc.saved, &doc.text, &core.breakpoints_in(path));
    }
}

/// A breakpoint at `line` cannot stop: the script compiles and the line
/// has no code (when it does not compile, nothing is known).
fn unverified(code_lines: Option<&std::collections::BTreeSet<u32>>, line: u32) -> bool {
    code_lines.is_some_and(|c| !c.contains(&line))
}

/// Replaces a document's text with the file's new content from disk
/// (reload, external change): the saved breakpoints move with the change
/// and the document shows them again.
fn take_disk_text(core: &mut EditorCore, path: &str, doc: &mut ScriptDoc, text: String) {
    core.rebase_breakpoints(path, &doc.saved, &text);
    doc.text = text.clone();
    doc.saved = text;
    doc.bp_generation = None;
}

/// Saves a script document (compiling it; saving with errors is allowed
/// and reported). The breakpoints shown for the buffer become the saved
/// ones. A file that changed on disk since the document was loaded or
/// saved is not replaced: the tab raises its conflict banner (Reload from
/// disk / Keep my version) instead, and saving again after "Keep my
/// version" replaces the file.
pub fn save(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    let Some(doc) = ui.scripts.get_mut(path) else {
        return;
    };
    refresh_doc(core, path, doc);
    let text = doc.text.clone();
    let shown: Vec<u32> = doc.breakpoints.iter().copied().collect();
    let r = core.save_script_buffer(path, &text, true, &doc.saved);
    if let Err(EditorError::Conflict(_)) = &r {
        if !doc.conflict {
            // As if the disk check had noticed it: the saved breakpoints
            // follow the file, the buffer keeps its own.
            if let Ok(disk) = core.assets.read_string(path) {
                core.rebase_breakpoints(path, &doc.saved, &disk);
            }
            doc.bp_generation = Some(core.breakpoint_generation());
            doc.disk_mtime = mtime(core, path);
            doc.conflict = true;
        }
        ui.toast(
            ember_runtime::LogLevel::Warn,
            format!(
                "{path} changed on disk after you opened it, so it was not saved: choose Reload from disk or Keep my version in its tab"
            ),
        );
        return;
    }
    let playing = core.is_playing();
    // Paused on a breakpoint or error: the new code takes over when the
    // game continues, before the rest of the frame runs.
    let paused = core.is_debug_paused();
    if let Some(diags) = ui.report(r, |d| {
        if d.iter().any(|d| d.is_error()) {
            format!("Saved {path} with {}", diag::summary(d))
        } else {
            format!(
                "Saved {path}{}",
                if paused {
                    " (applies when you continue)"
                } else if playing {
                    " (hot reloaded)"
                } else {
                    ""
                }
            )
        }
    }) && let Some(doc) = ui.scripts.get_mut(path)
    {
        doc.saved = text;
        // A save that compiles reports nothing; keep the live warnings.
        if !diags.is_empty() {
            doc.diagnostics = diags;
        }
        doc.conflict = false;
        doc.disk_mtime = mtime(core, path);
        if let Err(e) = core.set_breakpoints(path, &shown) {
            ui.error(format!("Breakpoints of {path}: {e}"));
        } else if let Some(doc) = ui.scripts.get_mut(path) {
            doc.bp_generation = None;
        }
    }
}

/// "Keep my version" in a conflict banner: the buffer now builds on the
/// file's current version, so the next save replaces it (the user chose
/// so); until then nothing is written.
pub fn keep_my_version(core: &EditorCore, ui: &mut UiState, path: &str) {
    let Some(doc) = ui.scripts.get_mut(path) else {
        return;
    };
    if let Ok(disk) = core.assets.read_string(path) {
        doc.saved = disk;
    }
    doc.disk_mtime = mtime(core, path);
    doc.conflict = false;
}

/// Checks open documents against the files on disk: clean documents reload,
/// edited ones are flagged as conflicts. Saved breakpoints follow the
/// change on disk either way. Called about once a second.
pub fn sync_with_disk(core: &mut EditorCore, ui: &mut UiState) {
    let mut reloaded = Vec::new();
    for (path, doc) in ui.scripts.iter_mut() {
        let now = mtime(core, path);
        if now.is_none() || now == doc.disk_mtime {
            continue;
        }
        let Ok(text) = core.assets.read_string(path) else {
            continue;
        };
        doc.disk_mtime = now;
        if text == doc.saved {
            continue;
        }
        if doc.dirty() {
            // The buffer keeps its own breakpoint positions until the user
            // picks a version.
            core.rebase_breakpoints(path, &doc.saved, &text);
            doc.bp_generation = Some(core.breakpoint_generation());
            doc.conflict = true;
        } else {
            take_disk_text(core, path, doc, text);
            reloaded.push(path.clone());
        }
    }
    for p in reloaded {
        ui.status(format!("Reloaded {p} (changed on disk)"));
    }
}

/// Unsaved script documents.
pub fn dirty_scripts(ui: &UiState) -> Vec<String> {
    ui.scripts
        .iter()
        .filter(|(_, d)| d.dirty())
        .map(|(p, _)| p.clone())
        .collect()
}

/// Closes a script tab like its close button does (Ctrl+W): a document
/// with unsaved edits asks first, a clean one closes now.
pub fn request_close(ui: &mut UiState, path: &str) {
    if ui.scripts.get(path).is_some_and(|d| d.dirty()) {
        ui.dialog = Some(super::state::Dialog::CloseScript(path.to_string()));
        return;
    }
    // The document is dropped with the tab (`UiState::apply_tab_requests`).
    ui.tab_close_requests.push(Tab::Script(path.to_string()));
}

/// Toggles `// ` line comments on the lines touched by the char range
/// `a..b`: comments them all unless they already all are. Returns the new
/// text and the adjusted range.
pub fn toggle_comment(text: &str, a: usize, b: usize) -> (String, usize, usize) {
    let ba = byte_index(text, a);
    let bb = byte_index(text, b);
    let start = text[..ba].rfind('\n').map_or(0, |p| p + 1);
    let end = text[bb..].find('\n').map_or(text.len(), |p| bb + p);
    let block = &text[start..end];
    let lines: Vec<&str> = block.split('\n').collect();
    let all_commented = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .all(|l| l.trim_start().starts_with("//"));
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut delta_first: isize = 0;
    let mut delta_total: isize = 0;
    let new_lines: Vec<String> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if l.trim().is_empty() {
                return l.to_string();
            }
            let out = if all_commented {
                let pos = l.find("//").unwrap_or(0);
                let mut s = l.to_string();
                let remove = if l[pos..].starts_with("// ") { 3 } else { 2 };
                s.replace_range(pos..pos + remove, "");
                s
            } else {
                let mut s = l.to_string();
                s.insert_str(indent.min(l.len()), "// ");
                s
            };
            let d = out.chars().count() as isize - l.chars().count() as isize;
            if i == 0 {
                delta_first = d;
            }
            delta_total += d;
            out
        })
        .collect();
    let new_block = new_lines.join("\n");
    let new_text = format!("{}{}{}", &text[..start], new_block, &text[end..]);
    let na = (a as isize + delta_first).max(char_index(text, start) as isize) as usize;
    let nb = (b as isize + delta_total).max(na as isize) as usize;
    (new_text, na, nb)
}

/// Byte offset of 1-based (line, col) in `text`.
pub fn offset_of(text: &str, line: usize, col: usize) -> usize {
    let mut off = 0;
    for (i, l) in text.split_inclusive('\n').enumerate() {
        if i + 1 == line {
            let l_trim = l.trim_end_matches('\n');
            let mut c = 0;
            for (n, (bi, _)) in l_trim.char_indices().enumerate() {
                if n + 1 == col {
                    return off + bi;
                }
                c = bi + l_trim[bi..].chars().next().map_or(0, char::len_utf8);
            }
            return off + c.min(l_trim.len());
        }
        off += l.len();
    }
    text.len()
}

fn char_index(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

fn byte_index(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(b, _)| b)
}

/// Applies editor conveniences after an edit the text widget made itself
/// (typing normally goes through [`super::code_input`]; the widget only
/// sees keys after one it must handle in the same frame, such as
/// Backspace): tabs become four spaces, and a single new line copies the
/// previous indentation (plus one level after `{`). Returns the new cursor
/// (chars).
pub fn post_edit(before: &str, text: &mut String, cursor: usize) -> usize {
    let mut cursor = cursor;
    // A Tab the widget just typed → spaces. Tabs already in the text (in a
    // string, or a file indented with tabs) are left alone.
    if cursor > 0 && text.matches('\t').count() > before.matches('\t').count() {
        let cb = byte_index(text, cursor);
        if text[..cb].ends_with('\t') {
            text.replace_range(cb - 1..cb, "    ");
            cursor += 3;
        }
    }
    let inserted = text.chars().count() as isize - before.chars().count() as isize;
    if inserted != 1 || cursor == 0 {
        return cursor;
    }
    let cb = byte_index(text, cursor);
    if text[..cb].ends_with('\n') {
        let line_start = text[..cb - 1].rfind('\n').map_or(0, |p| p + 1);
        let prev_line = &text[line_start..cb - 1];
        let mut indent: String = prev_line.chars().take_while(|c| *c == ' ').collect();
        if prev_line.trim_end().ends_with('{') {
            indent.push_str("    ");
        }
        if !indent.is_empty() {
            text.insert_str(cb, &indent);
            cursor += indent.chars().count();
        }
    }
    cursor
}

/// Does Enter accept the highlighted completion rather than insert a
/// newline? Only after the user picked an item with the arrow keys: Enter
/// at the end of a word is a new line, always, so a list that popped up on
/// its own (after a few letters, or a word inside a comment) never eats a
/// line break or rewrites the word. Tab takes the highlighted item.
pub fn enter_accepts(navigated: bool) -> bool {
    navigated
}

/// Where completion may pop up on its own: in code, not in a comment or a
/// string literal. `cursor` is a byte offset.
pub fn completes_here(text: &str, cursor: usize) -> bool {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return false;
    }
    let start = text[..cursor].rfind('\n').map_or(0, |p| p + 1);
    super::code_input::line_context(&text[start..cursor]) == super::code_input::LineContext::Code
        && !in_block_comment(&text[..cursor])
}

/// Is the end of `prefix` inside an unterminated `/* */` comment?
fn in_block_comment(prefix: &str) -> bool {
    match prefix.rfind("/*") {
        Some(open) => !prefix[open..].contains("*/"),
        None => false,
    }
}

/// Inserts completion `item` over the word that ends at the caret (`caret`,
/// in chars) and returns the new caret. A call is inserted with both
/// parentheses and the caret between them (a `(` typed right after it is
/// swallowed, a `)` steps over the inserted one), unless the text already
/// continues with `(`; a module name brings its dot, and a `.` typed right
/// after it is swallowed.
pub fn insert_completion(
    doc: &mut ScriptDoc,
    item: &super::completion::Item,
    caret: usize,
) -> usize {
    use super::code_input::AutoPairs;
    let cur = byte_index(&doc.text, caret);
    let (start, _, _) = super::completion::word_at(&doc.text, cur);
    let start_chars = char_index(&doc.text, start);
    let followed_by_paren = doc.text[cur..].starts_with('(');
    let (insert, caret_after, closer, swallow) = match item.insert.strip_suffix('(') {
        Some(name) if followed_by_paren => {
            let n = name.chars().count();
            (name.to_string(), start_chars + n, None, None)
        }
        Some(name) => {
            let inside = start_chars + name.chars().count() + 1;
            (
                format!("{name}()"),
                inside,
                Some(inside),
                Some((inside, '(')),
            )
        }
        None => {
            let n = item.insert.chars().count();
            let end = start_chars + n;
            let swallow = item.insert.ends_with('.').then_some((end, '.'));
            (item.insert.clone(), end, None, swallow)
        }
    };
    doc.text.replace_range(start..cur, &insert);
    doc.typing.indent = None;
    doc.typing.pairs = AutoPairs::after_completion(&doc.text, closer, swallow);
    caret_after
}

/// Did this frame's events type text before pressing `key`? egui hands a
/// frame's events over together, so a fast typist's last letter and Enter
/// can arrive in one frame, before the document holds that letter.
pub fn text_before_key(events: &[egui::Event], key: egui::Key) -> bool {
    let mut typed = false;
    for e in events {
        match e {
            egui::Event::Text(t) if !t.is_empty() => typed = true,
            egui::Event::Key {
                key: k,
                pressed: true,
                ..
            } if *k == key => return typed,
            _ => {}
        }
    }
    false
}

/// Applies the frame's typing to `doc` in the order it arrived (see
/// [`super::code_input`]) and moves the editor's caret after it. Returns
/// whether the text changed.
fn apply_typing(
    u: &Ui,
    editor: egui::Id,
    doc: &mut ScriptDoc,
    until: super::code_input::Until,
) -> bool {
    let Some(mut state) = egui::TextEdit::load_state(u.ctx(), editor) else {
        return false;
    };
    let Some(r) = state.cursor.char_range() else {
        return false;
    };
    let sel = (r.secondary.index.0, r.primary.index.0);
    let before = doc.text.clone();
    let applied = u.input_mut(|i| {
        super::code_input::apply(&mut doc.text, sel, &mut doc.typing, &mut i.events, until)
    });
    if applied.changed {
        // This edit happens before the text widget feeds its undoer this
        // frame. With no history yet (the first keystroke after the editor
        // got focus), the widget's first undo point would be the text
        // *after* the edit and Ctrl+Z could never remove it: record the
        // text before it.
        let current = (r, doc.text.clone());
        if !state.undoer().has_undo(&current) {
            let mut undoer = state.undoer();
            undoer.add_undo(&(r, before));
            state.set_undoer(undoer);
        }
    }
    if let Some((anchor, caret)) = applied.selection {
        let range = if anchor == caret {
            CCursorRange::one(CCursor::new(caret))
        } else {
            CCursorRange::two(CCursor::new(anchor), CCursor::new(caret))
        };
        state.cursor.set_char_range(Some(range));
    }
    if applied.changed || applied.selection.is_some() {
        state.store(u.ctx(), editor);
    }
    applied.changed
}

/// Draws one script tab.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, path: &str) {
    if !ui.scripts.contains_key(path) {
        // The tab survived a restart (saved layout): load the document. It
        // is only loaded: opening the tab here would bring back a tab that
        // is being closed.
        if !load(core, ui, path) {
            widgets::empty_state(u, icons::WARNING, "Script not found", path);
            return;
        }
    }
    let mut do_save = false;
    let mut status_after: Option<String> = None;
    let mut reload = false;
    let mut keep_mine = false;
    {
        let doc = ui.scripts.get_mut(path).expect("document loaded");
        // Live diagnostics and breakpoint positions.
        refresh_doc(core, path, doc);
        // Toolbar.
        u.horizontal(|u| {
            u.label(RichText::new(icons::FILE_CODE).color(PALETTE.text_dim));
            u.label(RichText::new(path).monospace().color(PALETTE.text_dim));
            if doc.dirty() {
                u.label(RichText::new("● unsaved").color(PALETTE.accent).small());
            }
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                u.menu_button(RichText::new(icons::DOTS_THREE_VERTICAL).size(14.0), |m| {
                    view_options_menu(m, &mut ui.prefs, &mut ui.prefs_save_now);
                })
                .response
                .on_hover_text("Script editor options: soft wrap, font ligatures");
                if widgets::icon_text_button(u, icons::FLOPPY_DISK, "Save")
                    .on_hover_text(super::commands::Command::Save.tip(u.ctx(), "Save and compile"))
                    .clicked()
                {
                    do_save = true;
                }
                if widgets::icon_button(
                    u,
                    icons::MAGNIFYING_GLASS,
                    &format!(
                        "{} · {}",
                        super::commands::Command::Find.tip(u.ctx(), "Find"),
                        super::commands::Command::Replace.tip(u.ctx(), "Replace")
                    ),
                )
                .clicked()
                {
                    if doc.find.is_some() {
                        doc.find = None;
                    } else {
                        doc.find_request = Some(FindRequest::Find);
                    }
                }
                let summary = diag::summary(&doc.diagnostics);
                match diag::counts(&doc.diagnostics) {
                    (0, 0) => u.label(
                        RichText::new(format!("{} {summary}", icons::CHECK_CIRCLE))
                            .color(PALETTE.success),
                    ),
                    (0, _) => u.label(
                        RichText::new(format!("{} {summary}", icons::WARNING))
                            .color(PALETTE.warning),
                    ),
                    _ => u.label(
                        RichText::new(format!("{} {summary}", icons::WARNING_CIRCLE))
                            .color(PALETTE.error),
                    ),
                };
            });
        });
        if doc.conflict {
            egui::Frame::new()
                .fill(PALETTE.accent_bg)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .corner_radius(4)
                .show(u, |u| {
                    u.horizontal(|u| {
                        u.label(format!(
                            "{}  This file changed on disk and you have unsaved edits.",
                            icons::WARNING
                        ));
                        if u.button("Reload from disk").clicked() {
                            reload = true;
                        }
                        if u
                            .button("Keep my version")
                            .on_hover_text(
                                "Keep editing your version; saving it then replaces the file on disk",
                            )
                            .clicked()
                        {
                            keep_mine = true;
                        }
                    });
                });
        }
    }
    if reload
        && let Ok(text) = core.assets.read_string(path)
        && let Some(doc) = ui.scripts.get_mut(path)
    {
        // The saved breakpoints already follow the disk version.
        doc.text = text.clone();
        doc.saved = text;
        doc.bp_generation = None;
        doc.conflict = false;
    }
    if keep_mine {
        keep_my_version(core, ui, path);
    }

    let editor_id = editor_id(path);
    // Saving from the keyboard is the keymap's Save command (it saves the
    // focused script), so a remapped Save works here too.
    let has_focus = u.ctx().memory(|m| m.has_focus(editor_id));
    if has_focus {
        ui.debug.last_script = Some(path.to_string());
    }
    let soft_wrap = ui.prefs.code_soft_wrap;
    let font = code_font(ui.prefs.code_ligatures);
    let mut toggle_line: Option<usize> = None;
    let mut add_watch: Option<String> = None;
    // Gutter menu: edit the breakpoint at a line (`true`: as a logpoint).
    let mut edit_line: Option<(usize, bool)> = None;
    let mut nav: Option<super::code_nav::NavRequest> = None;
    // This document, and the others' text (unsaved buffers stand in for
    // their files when completion resolves an `import`).
    let mut this = None;
    let mut others: Vec<(&str, &str)> = Vec::new();
    for (p, d) in ui.scripts.iter_mut() {
        if p == path {
            this = Some(d);
        } else {
            others.push((p.as_str(), d.text.as_str()));
        }
    }
    let doc = this.expect("document loaded");
    // Debugger marks: breakpoints and, while paused, the execution line
    // (the running code is the saved text; unsaved edits move it).
    let breakpoints = doc.breakpoints.clone();
    // Breakpoints with a rule, by shown line (`true`: a logpoint).
    let rule_marks: BTreeMap<u32, bool> = {
        let shift = doc.dirty().then(|| LineShift::new(&doc.saved, &doc.text));
        core.breakpoint_rules_in(path)
            .into_iter()
            .filter_map(|(l, r)| {
                let l = match &shift {
                    Some(s) => s.map(l)?,
                    None => l,
                };
                Some((l, r.log.is_some()))
            })
            .collect()
    };
    // While paused in this script, hovering a name shows its value.
    let paused_here = core
        .debug_pause()
        .and_then(|p| p.frames.get(ui.debug.frame).map(|f| f.path == path))
        .unwrap_or(false);
    let debug_frame = ui.debug.frame;
    let code_lines = doc.code_lines.clone();
    let mut exec = super::debugger::exec_marks(core.debug_pause().as_ref(), ui.debug.frame, path);
    if doc.dirty() && (exec.current.is_some() || exec.selected.is_some()) {
        let map = |l: Option<u32>| {
            l.and_then(|l| {
                shift_breakpoints(&doc.saved, &doc.text, &std::iter::once(l).collect())
                    .first()
                    .copied()
            })
        };
        exec.current = map(exec.current);
        exec.selected = map(exec.selected);
    }
    // The frame's typing up to its first Enter or Tab reaches the document
    // first, in order, so the completion rule below sees the finished word
    // (and letters land before the newline, not after); the rest is applied
    // after the completion list had its say about that key.
    // Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y are the editor's own (one step per
    // edit group, never a step that only moves the caret), and an edit
    // that starts a new group marks an undo point first.
    let mut edit_kind = None;
    if !has_focus && u.input(|i| i.pointer.any_pressed()) {
        // A click elsewhere ends the extra cursors, as in VS Code.
        doc.extra_cursors.clear();
    }
    if has_focus {
        if let Some(redo) = u.input_mut(|i| take_undo_key(&mut i.events)) {
            doc.extra_cursors.clear();
            status_after = Some(undo_doc(u.ctx(), editor_id, doc, path, redo));
        }
        // Line commands (Alt+Up, Ctrl+Shift+K, Ctrl+D…) before the text
        // widget, which would take Alt+Up as a caret move.
        let keymap = super::keymap::current(u.ctx());
        let ops: Vec<LineEdit> = u.input_mut(|i| {
            let mut ops = Vec::new();
            for &cmd in super::commands::Command::ALL {
                let Some(op) = cmd.line_edit() else {
                    continue;
                };
                for s in keymap.bindings(cmd) {
                    if super::keymap::consume_exact(i, s) {
                        ops.push(op);
                    }
                }
            }
            ops
        });
        for op in ops {
            line_edit_doc(u.ctx(), editor_id, doc, op);
        }
        if !doc.extra_cursors.is_empty() {
            // The events leave the input first: the cursor state lives in
            // the context, which `input_mut` keeps locked.
            let mut events = u.input_mut(|i| std::mem::take(&mut i.events));
            multi_cursor_typing(u.ctx(), editor_id, doc, &mut events);
            u.input_mut(|i| i.events = events);
        }
        edit_kind = u.input(|i| first_edit_kind(&i.events));
        if let Some(kind) = edit_kind {
            let sel = egui::TextEdit::load_state(u.ctx(), editor_id)
                .and_then(|s| s.cursor.char_range())
                .map(|r| (r.secondary.index.0, r.primary.index.0));
            if undo_boundary(doc.undo_group.as_ref(), kind, sel) {
                record_undo_point(u.ctx(), editor_id, &doc.text);
            }
        }
    }
    let text_at_start = (doc.text.len(), edit_kind.is_some());
    let flushed = has_focus && apply_typing(u, editor_id, doc, super::code_input::Until::Confirm);
    let mut typed_now = flushed;
    let cursor_state = egui::TextEdit::load_state(u.ctx(), editor_id)
        .and_then(|s| s.cursor.char_range())
        .map(|r| {
            (
                byte_index(&doc.text, r.primary.index.0.min(r.secondary.index.0)),
                byte_index(&doc.text, r.primary.index.0.max(r.secondary.index.0)),
                byte_index(&doc.text, r.primary.index.0),
            )
        });
    // Ctrl+F / Ctrl+H (editor commands) open the bar, pre-filled with the
    // selected text.
    if let Some(req) = doc.find_request.take() {
        let selection = cursor_state.map(|(a, b, _)| doc.text[a..b].to_string());
        doc.find = Some(FindState::open(doc.find.take(), req, selection.as_deref()));
        doc.focus_find = true;
    }
    if has_focus
        && doc.completion.is_none()
        && doc.nav.active_call.is_some()
        && u.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        doc.nav.active_call = None;
    }
    if has_focus
        && doc.completion.is_none()
        && doc.find.is_some()
        && u.input(|i| i.key_pressed(egui::Key::Escape))
    {
        doc.find = None;
    }
    let bar = find_bar(u, doc, editor_id, cursor_state.map_or(0, |c| c.2));
    if let Some(msg) = bar.message {
        status_after = Some(msg);
    }
    if let Some(target) = goto_line_bar(u, doc, editor_id) {
        doc.goto = Some(target);
    }
    let (marks, current) = (bar.marks, bar.current);

    // Diagnostics strip: a fixed height so the code never jumps while
    // typing, which the user sets by dragging the handle above it (kept
    // with the editor's memory for every script).
    let avail = u.available_height();
    let strip_h = strip_height(u.ctx(), avail, doc.diagnostics.len());
    let code_h = (avail - strip_h - 8.0 - SPLIT_H).max(80.0);

    let row_h = u.fonts_mut(|f| f.row_height(&font));
    // The diagnostics belong to the text last checked; the buffer is edited
    // below, so keep a copy (ranges that no longer fit are skipped).
    let diagnostics = doc.diagnostics.clone();
    let error_lines = diag::by_line(&diagnostics);
    let goto = doc.goto.take();
    let goto_focus = goto.is_some() && !std::mem::take(&mut doc.goto_reveal_only);
    let select = doc
        .select
        .take()
        .filter(|&(a, b)| a <= b && b <= doc.text.len())
        .filter(|&(a, b)| doc.text.is_char_boundary(a) && doc.text.is_char_boundary(b));

    // Completion list navigation (before the text widget sees the keys).
    let mut force_complete = false;
    let mut accept: Option<super::completion::Item> = None;
    if has_focus {
        if u.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::Space,
            ))
        }) {
            force_complete = true;
        }
        if let Some((items, index)) = &mut doc.completion {
            let n = items.len();
            let partial = cursor_state
                .map(|c| super::completion::word_at(&doc.text, c.2).2)
                .unwrap_or_default();
            // Text typed earlier in this same frame (a fast typist on a
            // busy frame) has not reached the document yet: `partial` and
            // the list are stale, so Enter and Tab are left to the text
            // (accepting would complete the old word and then append the
            // new letters, `retur` + `n` giving `returnn`).
            let (stale_enter, stale_tab) = u.input(|i| {
                (
                    text_before_key(&i.events, egui::Key::Enter),
                    text_before_key(&i.events, egui::Key::Tab),
                )
            });
            let enter_ok =
                !stale_enter && items.get(*index).is_some() && enter_accepts(doc.completion_nav);
            // After letters typed in this frame the list was built for the
            // word before them: Tab takes the item only if it still fits.
            let tab_ok = !stale_tab
                && items.get(*index).is_some_and(|it| {
                    !flushed || it.label.to_lowercase().starts_with(&partial.to_lowercase())
                });
            // Only the first Enter or Tab of the frame can take the item;
            // the others stay typing (two quick Enters are two newlines).
            let (down, up, enter, tab, esc, pressed) = u.input_mut(|i| {
                let pressed = i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Tab);
                (
                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                    // Enter belongs to the list only after the user picked
                    // an item (see `enter_accepts`); otherwise it stays a
                    // newline.
                    enter_ok
                        && super::code_input::consume_first_press(&mut i.events, egui::Key::Enter),
                    tab_ok && super::code_input::consume_first_press(&mut i.events, egui::Key::Tab),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
                    pressed,
                )
            });
            if (down || up) && n > 0 {
                doc.completion_nav = true;
            }
            if down && n > 0 {
                *index = (*index + 1) % n;
            }
            if up && n > 0 {
                *index = (*index + n - 1) % n;
            }
            if enter || tab {
                accept = items.get(*index).cloned();
            }
            if esc || pressed {
                doc.completion = None;
            }
        }
    }
    if let Some(item) = accept
        && let Some(mut state) = egui::TextEdit::load_state(u.ctx(), editor_id)
        && let Some(r) = state.cursor.char_range()
    {
        let nc = insert_completion(doc, &item, r.primary.index.0);
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(nc))));
        state.store(u.ctx(), editor_id);
    }
    // The rest of the frame's typing, in order: Enter indents (one level
    // more after `{`), typed indentation replaces the automatic one, pasted
    // code keeps its shape (see `code_input`).
    if has_focus && apply_typing(u, editor_id, doc, super::code_input::Until::End) {
        typed_now = true;
    }
    let before = doc.text.clone();
    let mut layouter = |ui: &Ui, buf: &dyn TextBuffer, wrap: f32| -> Arc<egui::Galley> {
        let mut job = highlight(buf.as_str(), font.clone(), &marks, current);
        if soft_wrap {
            // Long lines continue on the next row, under the code (the
            // gutter numbers only the first row of each line).
            job.wrap.max_width = wrap;
        }
        // Code that does nothing (an unused variable) is faded.
        diag::fade(&mut job, &diag::faded_ranges(buf.as_str(), &diagnostics));
        ui.fonts_mut(|f| f.layout_job(job))
    };
    let mut new_cursor: Option<usize> = None;
    let mut scroll_to: Option<egui::Rect> = None;
    egui::ScrollArea::new([!soft_wrap, true])
        .id_salt(("script_scroll", path))
        .max_height(code_h)
        .auto_shrink([false, false])
        .show(u, |u| {
            u.horizontal_top(|u| {
                // Gutter: breakpoint column, then line numbers.
                let lines = doc.text.split('\n').count().max(1);
                let digits = lines.to_string().len().max(3);
                let gutter_w = digits as f32 * 8.0 + 30.0;
                let (gutter, gutter_resp) = u.allocate_exact_size(
                    egui::vec2(gutter_w, lines as f32 * row_h + 4.0),
                    egui::Sense::click(),
                );
                let gutter_resp = gutter_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                // Execution-line backgrounds go under the text.
                let line_bg = u.painter().add(egui::Shape::Noop);
                let te = egui::TextEdit::multiline(&mut doc.text)
                    .id(editor_id)
                    .code_editor()
                    // Tab indents and Escape stays in the editor (it only
                    // closes the editor's popups and find bar).
                    .event_filter(egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    })
                    .desired_width(f32::INFINITY)
                    .desired_rows(((code_h / row_h) as usize).max(4))
                    .frame(egui::Frame::NONE)
                    .layouter(&mut layouter);
                let out = te.show(u);
                paint_extra_cursors(u, &out, &doc.extra_cursors);
                let cursor_line = out.cursor_range.map(|r| {
                    let b = byte_index(&doc.text, r.primary.index.0);
                    doc.text[..b].matches('\n').count() + 1
                });
                // Paint the gutter aligned to the galley rows (rows are
                // pixel-rounded, so `line * row_h` drifts in long files).
                let painter = u.painter_at(gutter.expand2(egui::vec2(0.0, 2.0)));
                let top = out.galley_pos.y;
                // One mapping both ways: line -> y for painting, y -> line
                // for clicks and hovers (relative to the galley).
                let tops = line_tops(&out.galley);
                let bottom = out.galley.rows.last().map_or(row_h, |r| r.rect().max.y);
                let line_y = |line: usize| {
                    top + tops
                        .get(line.saturating_sub(1))
                        .copied()
                        .unwrap_or(line.saturating_sub(1) as f32 * row_h)
                };
                let line_at = |y: f32| gutter_line(y - top, &tops, bottom);
                let mark_x = gutter.min.x + 8.0;
                let hovered_line = u
                    .ctx()
                    .pointer_hover_pos()
                    .filter(|p| gutter.contains(*p))
                    .and_then(|p| line_at(p.y));
                if gutter_resp.clicked()
                    && let Some(p) = gutter_resp.interact_pointer_pos()
                {
                    toggle_line = line_at(p.y);
                }
                // Right-click: the line is remembered while its menu is open.
                let menu_id = editor_id.with("gutter_menu_line");
                if gutter_resp.secondary_clicked()
                    && let Some(p) = gutter_resp.interact_pointer_pos()
                {
                    let line = line_at(p.y);
                    u.ctx().data_mut(|d| d.insert_temp(menu_id, line));
                }
                let menu_line: Option<usize> = u.ctx().data(|d| d.get_temp(menu_id)).flatten();
                gutter_resp.context_menu(|m| {
                    let Some(line) = menu_line else {
                        m.close();
                        return;
                    };
                    let line_no = u32::try_from(line).unwrap_or(u32::MAX);
                    let has_bp = breakpoints.contains(&line_no);
                    let label = if has_bp {
                        "Remove Breakpoint"
                    } else {
                        "Add Breakpoint"
                    };
                    if m.button(format!("{}  {label}", icons::RECORD)).clicked() {
                        toggle_line = Some(line);
                        m.close();
                    }
                    let edit = if has_bp {
                        "Edit Breakpoint…"
                    } else {
                        "Add Conditional Breakpoint…"
                    };
                    if m.button(format!("{}  {edit}", icons::PENCIL_SIMPLE))
                        .on_hover_text("Stop only when a condition holds, or only on some hits")
                        .clicked()
                    {
                        edit_line = Some((line, false));
                        m.close();
                    }
                    if !rule_marks.get(&line_no).copied().unwrap_or(false)
                        && m.button(format!("{}  Add Logpoint…", icons::DIAMOND))
                            .on_hover_text(
                                "Log a message with values from this line instead of stopping",
                            )
                            .clicked()
                    {
                        edit_line = Some((line, true));
                        m.close();
                    }
                });
                let mut bgs = Vec::new();
                for (line, color) in [
                    (exec.selected, super::debugger::FRAME_LINE),
                    (exec.current, super::debugger::EXEC_LINE),
                ] {
                    if let Some(line) = line {
                        let y = line_y(line as usize);
                        bgs.push(egui::Shape::rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(out.galley_pos.x - 2.0, y),
                                egui::pos2(u.clip_rect().max.x, y + row_h),
                            ),
                            0.0,
                            color,
                        ));
                    }
                }
                u.painter().set(line_bg, egui::Shape::Vec(bgs));
                for line in 1..=lines {
                    let y = line_y(line);
                    if y > u.clip_rect().max.y || y + row_h < u.clip_rect().min.y {
                        continue;
                    }
                    let err = error_lines.get(&line);
                    let color = if let Some(d) = err {
                        diag::color(d)
                    } else if cursor_line == Some(line) {
                        PALETTE.text
                    } else {
                        PALETTE.text_faint
                    };
                    painter.text(
                        egui::pos2(gutter.max.x - 10.0, y + row_h / 2.0),
                        egui::Align2::RIGHT_CENTER,
                        line.to_string(),
                        FontId::monospace(12.0),
                        color,
                    );
                    let mid = egui::pos2(mark_x, y + row_h / 2.0);
                    let line_no = u32::try_from(line).unwrap_or(u32::MAX);
                    let has_bp = breakpoints.contains(&line_no);
                    if has_bp && unverified(code_lines.as_ref(), line_no) {
                        // On a line without code (the script changed, or it
                        // does not compile): it cannot stop there.
                        painter.circle_stroke(
                            mid,
                            4.5,
                            egui::Stroke::new(1.5, super::debugger::BREAKPOINT),
                        );
                    } else if has_bp && rule_marks.get(&line_no) == Some(&true) {
                        // A logpoint: a diamond.
                        let r = 5.5;
                        painter.add(egui::Shape::convex_polygon(
                            vec![
                                egui::pos2(mid.x, mid.y - r),
                                egui::pos2(mid.x + r, mid.y),
                                egui::pos2(mid.x, mid.y + r),
                                egui::pos2(mid.x - r, mid.y),
                            ],
                            super::debugger::BREAKPOINT,
                            egui::Stroke::NONE,
                        ));
                    } else if has_bp {
                        painter.circle_filled(mid, 5.0, super::debugger::BREAKPOINT);
                        if rule_marks.contains_key(&line_no) {
                            // Conditional or counted: an "=" in the dot.
                            for dy in [-1.5, 1.5] {
                                painter.line_segment(
                                    [
                                        egui::pos2(mid.x - 2.5, mid.y + dy),
                                        egui::pos2(mid.x + 2.5, mid.y + dy),
                                    ],
                                    egui::Stroke::new(1.2, PALETTE.bg_deep),
                                );
                            }
                        }
                    } else if hovered_line == Some(line) {
                        painter.circle_filled(
                            mid,
                            5.0,
                            super::debugger::BREAKPOINT.gamma_multiply(0.35),
                        );
                    }
                    if u32::try_from(line).ok() == exec.current {
                        // The execution arrow, drawn over a breakpoint.
                        let (h, w) = (5.0, 7.0);
                        painter.add(egui::Shape::convex_polygon(
                            vec![
                                egui::pos2(mid.x - w / 2.0, mid.y - h),
                                egui::pos2(mid.x + w / 2.0 + 1.0, mid.y),
                                egui::pos2(mid.x - w / 2.0, mid.y + h),
                            ],
                            super::debugger::EXEC_ARROW,
                            egui::Stroke::new(1.0, PALETTE.bg_deep),
                        ));
                    }
                    if let Some(d) = err
                        && !has_bp
                    {
                        painter.circle_filled(mid, 3.0, diag::color(d));
                    }
                }
                // Squiggles under exactly the text each diagnostic is about;
                // hovering the squiggled text shows its message and help.
                let origin = out.galley_pos.to_vec2();
                let mut marks = Vec::new();
                for d in &diagnostics {
                    let Some((a, b)) = diag::char_range(&doc.text, d) else {
                        continue;
                    };
                    let ra = out.galley.pos_from_cursor(CCursor::new(a));
                    let rb = out.galley.pos_from_cursor(CCursor::new(b));
                    // A range wrapped onto the next row ends at its row's end.
                    let x1 = if (rb.min.y - ra.min.y).abs() < 1.0 {
                        rb.min.x
                    } else {
                        out.galley
                            .rows
                            .iter()
                            .find(|r| (r.rect().min.y - ra.min.y).abs() < 1.0)
                            .map_or(ra.max.x, |r| r.rect().max.x)
                    };
                    let mark = egui::Rect::from_min_max(
                        ra.min + origin,
                        egui::pos2(
                            (x1 + origin.x).max(ra.min.x + origin.x + 6.0),
                            ra.max.y + origin.y,
                        ),
                    );
                    // Faded code needs no underline (hovering it still
                    // tells why).
                    if !d.unnecessary {
                        squiggle(
                            u.painter(),
                            mark.min.x,
                            mark.max.x,
                            mark.max.y - 1.0,
                            diag::color(d),
                        );
                    }
                    marks.push((mark, d));
                }
                // (Not over an open completion list.)
                if doc.completion.is_none()
                    && let Some(p) = out.response.hover_pos()
                    && let Some(d) = diag::hovered(&marks, p)
                {
                    diagnostic_tooltip(u, "code_diag_tip", d);
                }
                // Hover a gutter error dot / line number for its message.
                if let Some(p) = u.ctx().pointer_hover_pos()
                    && gutter.contains(p)
                {
                    let line = line_at(p.y).unwrap_or(0);
                    if let Some(d) = error_lines.get(&line) {
                        diagnostic_tooltip(u, "gutter_tip", d);
                    }
                }
                // Editor conveniences.
                if doc.text != before
                    && let Some(r) = out.cursor_range
                {
                    let c = post_edit(&before, &mut doc.text, r.primary.index.0);
                    if c != r.primary.index.0
                        || doc.text.chars().count() != before.chars().count() + 1
                    {
                        new_cursor = Some(c);
                    }
                }
                // The edit group continues from where this edit left the
                // caret.
                if let Some(kind) = edit_kind
                    && text_at_start.1
                    && (typed_now || doc.text != before)
                    && let Some(r) = out.cursor_range
                {
                    doc.undo_group = Some(UndoGroup {
                        kind,
                        caret: new_cursor.unwrap_or(r.primary.index.0),
                    });
                }
                // Completion: refresh the list after typing (or Ctrl+Space)
                // and show it under the cursor.
                if let Some(r) = out.cursor_range
                    && out.response.has_focus()
                {
                    let typed = typed_now || doc.text != before;
                    if typed || force_complete {
                        let cur = byte_index(&doc.text, r.primary.index.0);
                        let last = doc.text[..cur].chars().last();
                        let word_char =
                            last.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
                        // Never in comments and strings, not even forced.
                        let items =
                            if (word_char || force_complete) && completes_here(&doc.text, cur) {
                                let text = &doc.text;
                                let cache = &mut doc.member_probe;
                                super::completion::complete_typed(text, cur, force_complete, |at| {
                                    // Parsing and checking runs once per dot,
                                    // not on every letter of the member name.
                                    cache.get(text, at, cur, || {
                                        let overrides: HashMap<String, String> = others
                                            .iter()
                                            .map(|&(p, t)| (p.to_string(), t.to_string()))
                                            .collect();
                                        core.script_members_at(path, text, at, &overrides)
                                            .ok()
                                            .flatten()
                                    })
                                })
                            } else {
                                Vec::new()
                            };
                        doc.completion = (!items.is_empty()).then_some((items, 0));
                        doc.completion_nav = false;
                    }
                    if let Some((items, index)) = &doc.completion {
                        let cursor_rect = out.galley.pos_from_cursor(r.primary);
                        let pos = out.galley_pos
                            + cursor_rect.left_bottom().to_vec2()
                            + egui::vec2(0.0, 2.0);
                        let mut clicked: Option<usize> = None;
                        egui::Area::new(egui::Id::unique(("completion", path)))
                            .order(egui::Order::Foreground)
                            .fixed_pos(pos)
                            .show(u.ctx(), |a| {
                                egui::Frame::popup(a.style()).inner_margin(4).show(a, |a| {
                                    a.set_min_width(260.0);
                                    for (i, it) in items.iter().take(12).enumerate() {
                                        let sel = i == *index;
                                        let resp = a
                                            .horizontal(|a| {
                                                let r = a.selectable_label(
                                                    sel,
                                                    RichText::new(&it.label).monospace(),
                                                );
                                                a.label(
                                                    RichText::new(&it.detail)
                                                        .small()
                                                        .color(PALETTE.text_faint)
                                                        .monospace(),
                                                );
                                                r
                                            })
                                            .inner;
                                        if resp.clicked() {
                                            clicked = Some(i);
                                        }
                                    }
                                    if let Some(it) = items.get(*index)
                                        && !it.doc.is_empty()
                                    {
                                        a.separator();
                                        a.set_max_width(360.0);
                                        a.label(
                                            RichText::new(&it.doc).small().color(PALETTE.text_dim),
                                        );
                                    }
                                    a.separator();
                                    a.label(
                                        RichText::new("Tab inserts · ↑↓ then Enter · Esc closes")
                                            .small()
                                            .color(PALETTE.text_faint),
                                    );
                                });
                            });
                        if let Some(i) = clicked {
                            let item = items[i].clone();
                            new_cursor = Some(insert_completion(doc, &item, r.primary.index.0));
                            doc.completion = None;
                        }
                    }
                } else if !out.response.has_focus() {
                    doc.completion = None;
                }
                // Signature help: open while typing a call's arguments (or
                // on Ctrl+Shift+Space), above the cursor, until Escape or
                // the cursor leaves the call.
                if let Some(r) = out.cursor_range
                    && out.response.has_focus()
                {
                    let cur = byte_index(&doc.text, r.primary.index.0);
                    let call = super::code_nav::call_context(&doc.text, cur).map(|c| c.0);
                    let typed = typed_now || doc.text != before;
                    if call.is_none() {
                        doc.nav.active_call = None;
                    } else if (typed || doc.signature_forced) && completes_here(&doc.text, cur) {
                        doc.nav.active_call = call;
                    }
                    if doc.nav.active_call != call {
                        doc.nav.active_call = None;
                    }
                    let forced = std::mem::take(&mut doc.signature_forced);
                    if doc.nav.active_call.is_some() {
                        let overrides = overrides_of(&others);
                        match super::code_nav::signature_help(core, doc, path, &overrides, cur) {
                            Some(sig) => {
                                let rect = out.galley.pos_from_cursor(r.primary);
                                let pos = out.galley_pos + rect.left_top().to_vec2()
                                    - egui::vec2(0.0, 2.0);
                                super::code_nav::signature_popup(u.ctx(), path, pos, &sig);
                            }
                            None if forced => {
                                status_after = Some("No call to show parameters for here".into());
                            }
                            None => {}
                        }
                    } else if forced {
                        status_after = Some("Put the cursor inside a call's parentheses".into());
                    }
                } else {
                    doc.nav.active_call = None;
                }
                // Hover a name for what it is (not over a squiggle or an
                // open list), after the pointer rests a moment.
                let resting = u.input(|i| i.pointer.time_since_last_movement() > 0.35);
                if doc.completion.is_none()
                    && let Some(p) = out.response.hover_pos()
                    && diag::hovered(&marks, p).is_none()
                {
                    if resting {
                        let c = out.galley.cursor_from_pos(p - out.galley_pos);
                        let at = byte_index(&doc.text, c.index.0);
                        // While paused here: the value, as debuggers show
                        // it (the saved text is what runs; unsaved edits
                        // may name things the game does not have yet).
                        let value = paused_here
                            .then(|| super::debugger::hover_expression(&doc.text, at))
                            .flatten()
                            .and_then(|e| core.debug_evaluate(debug_frame, e).ok());
                        let overrides = overrides_of(&others);
                        if let Some(v) = &value {
                            super::debugger::value_tooltip(u, v);
                        } else if let Some(info) =
                            super::code_nav::hover(core, doc, path, &overrides, at)
                        {
                            super::code_nav::hover_tooltip(u, &info);
                        }
                    } else {
                        u.ctx().request_repaint_after(Duration::from_millis(400));
                    }
                }
                // Ctrl+click goes to the definition.
                if out.response.clicked()
                    && u.input(|i| i.modifiers.command)
                    && let Some(p) = out.response.interact_pointer_pos()
                {
                    let c = out.galley.cursor_from_pos(p - out.galley_pos);
                    nav = Some(super::code_nav::NavRequest::Definition(byte_index(
                        &doc.text, c.index.0,
                    )));
                }
                // The right-click menu acts where it was opened.
                if out.response.secondary_clicked()
                    && let Some(p) = out.response.interact_pointer_pos()
                {
                    let c = out.galley.cursor_from_pos(p - out.galley_pos);
                    let at = byte_index(&doc.text, c.index.0);
                    doc.context_at = Some((at, line_of(&doc.text, at)));
                    let selected = out.cursor_range.map(|r| {
                        let (a, b) = (r.primary.index.0, r.secondary.index.0);
                        (
                            byte_index(&doc.text, a.min(b)),
                            byte_index(&doc.text, a.max(b)),
                        )
                    });
                    doc.context_watch = watch_expression(&doc.text, selected, at);
                }
                if let Some((at, line)) = doc.context_at {
                    let expr = doc.context_watch.clone();
                    out.response.context_menu(|m| {
                        super::code_nav::context_menu(
                            m,
                            path,
                            at,
                            line,
                            &mut nav,
                            &mut toggle_line,
                            (expr.as_deref(), &mut add_watch),
                        );
                    });
                }

                if let Some((line, col)) = goto {
                    let b = offset_of(&doc.text, line, col);
                    let ci = char_index(&doc.text, b);
                    new_cursor = Some(ci);
                    let y = line_y(line);
                    scroll_to = Some(egui::Rect::from_min_size(
                        egui::pos2(out.galley_pos.x, y),
                        egui::vec2(10.0, row_h),
                    ));
                }
                if let Some(c) = new_cursor {
                    let mut state = out.state.clone();
                    state
                        .cursor
                        .set_char_range(Some(CCursorRange::one(CCursor::new(c))));
                    state.store(u.ctx(), editor_id);
                    if goto_focus {
                        u.memory_mut(|m| m.request_focus(editor_id));
                    }
                }
                // A find match to select (focus stays in the find bar).
                if let Some((a, b)) = select {
                    let (line, _) = crate::core::line_col(&doc.text, a);
                    let mut state = out.state.clone();
                    state.cursor.set_char_range(Some(CCursorRange::two(
                        CCursor::new(char_index(&doc.text, a)),
                        CCursor::new(char_index(&doc.text, b)),
                    )));
                    state.store(u.ctx(), editor_id);
                    let y = line_y(line);
                    scroll_to = Some(egui::Rect::from_min_size(
                        egui::pos2(out.galley_pos.x, y),
                        egui::vec2(10.0, row_h),
                    ));
                }
            });
            if let Some(r) = scroll_to {
                u.scroll_to_rect(r, Some(egui::Align::Center));
            }
        });

    if doc.diagnostics.is_empty() {
        // One quiet line: nothing to resize.
        u.add_space(SPLIT_H);
    } else {
        problems_splitter(u, avail, strip_h);
    }
    // Diagnostics strip.
    let mut jump = None;
    let mut fix = None;
    let mut remove = None;
    egui::Frame::new()
        .fill(PALETTE.bg_deep)
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(u, |u| {
            u.set_min_height(strip_h - 8.0);
            egui::ScrollArea::vertical()
                .id_salt(("diag", path))
                .max_height(strip_h - 8.0)
                .auto_shrink([false, true])
                .show(u, |u| {
                    if doc.diagnostics.is_empty() {
                        u.label(
                            RichText::new(format!("{}  No problems in this script.", icons::CHECK))
                                .color(PALETTE.text_faint),
                        );
                    }
                    for d in &doc.diagnostics {
                        let icon = if d.is_error() {
                            icons::WARNING_CIRCLE
                        } else {
                            icons::WARNING
                        };
                        let text = RichText::new(format!("{icon}  {}", diag::strip_line(d)))
                            .color(diag::color(d))
                            .monospace();
                        // Long messages wrap to the strip's width
                        // instead of running off its edge.
                        u.horizontal_top(|u| {
                            if let Some(s) = &d.suggestion
                                && diag::apply_fix(&doc.text, d).is_some()
                                && u.small_button(format!("Change to {s}"))
                                    .on_hover_text(format!(
                                        "Replace the underlined name with `{s}`"
                                    ))
                                    .clicked()
                            {
                                fix = Some(d.clone());
                            }
                            if diag::apply_removal(&doc.text, d).is_some()
                                && u.small_button("Remove")
                                    .on_hover_text(
                                        "Delete the statement: the variable is never used and its value only computes something",
                                    )
                                    .clicked()
                            {
                                remove = Some(d.clone());
                            }
                            if u.add(egui::Label::new(text).wrap().sense(egui::Sense::click()))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text("Go to this line")
                                .clicked()
                            {
                                jump = Some((d.line as usize, d.col as usize));
                            }
                        });
                    }
                });
        });
    if let Some(j) = jump {
        doc.goto = Some(j);
    }
    if let Some(d) = remove
        && let Some((text, cursor)) = diag::apply_removal(&doc.text, &d)
    {
        doc.text = text;
        doc.goto = Some(cursor);
        status_after = Some("Removed the unused statement".to_string());
    }
    if let Some(d) = fix
        && let Some((text, cursor)) = diag::apply_fix(&doc.text, &d)
    {
        doc.text = text;
        // Back to the code, typing on right after the fixed name.
        doc.goto = Some(cursor);
        status_after = Some(format!(
            "Changed to `{}`",
            d.suggestion.as_deref().unwrap_or_default()
        ));
    }
    if let Some(msg) = status_after {
        ui.status(msg);
    }
    if let Some(line) = toggle_line {
        super::debugger::toggle(core, ui, path, line);
    }
    if let Some(expr) = add_watch {
        super::debugger::add_watch(core, ui, &expr);
    }
    if let Some((line, logpoint)) = edit_line {
        let line = u32::try_from(line).unwrap_or(u32::MAX);
        let edit = super::debugger::BreakpointEdit::for_shown_line(core, ui, path, line, logpoint);
        ui.dialog = Some(super::state::Dialog::Breakpoint(Box::new(edit)));
    }
    if do_save {
        save(core, ui, path);
    }
    if let Some(req) = nav {
        let ctx = u.ctx().clone();
        super::code_nav::handle(req, &ctx, core, ui, path);
    }
}

/// What "Add to Watch" in the right-click menu watches: the selected
/// text (`selected`: byte range) when it is one line of a sensible
/// length, otherwise the expression under the pointer (`at`).
pub fn watch_expression(text: &str, selected: Option<(usize, usize)>, at: usize) -> Option<String> {
    if let Some((a, b)) = selected
        && a < b
        && let Some(sel) = text.get(a..b)
    {
        let sel = sel.trim();
        if !sel.is_empty() && !sel.contains('\n') && !spark::debug::watch_too_long(sel) {
            return Some(sel.to_string());
        }
    }
    super::debugger::hover_expression(text, at).map(str::to_string)
}

/// `text` cut to `max` characters with an ellipsis (menu labels).
pub fn short_label(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// The other open scripts' text as import overrides.
fn overrides_of(others: &[(&str, &str)]) -> HashMap<String, String> {
    others
        .iter()
        .map(|&(p, t)| (p.to_string(), t.to_string()))
        .collect()
}

/// Draws a wavy underline from `x0` to `x1` at baseline `y`.
fn squiggle(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    let mut pts = Vec::new();
    let mut x = x0;
    let mut up = true;
    while x < x1 {
        pts.push(egui::pos2(x, if up { y - 1.5 } else { y + 0.5 }));
        x += 3.0;
        up = !up;
    }
    pts.push(egui::pos2(x1, if up { y - 1.5 } else { y + 0.5 }));
    painter.add(egui::Shape::line(pts, egui::Stroke::new(1.0, color)));
}

/// A tooltip at the pointer with a diagnostic's message and help.
fn diagnostic_tooltip(u: &Ui, id: &str, d: &ember_runtime::ScriptDiagnostic) {
    egui::Tooltip::always_open(
        u.ctx().clone(),
        u.layer_id(),
        egui::Id::unique(id),
        egui::PopupAnchor::Pointer,
    )
    .show(|u| {
        let mut lines = diag::tooltip(d)
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let first = lines.remove(0);
        u.label(RichText::new(first).color(diag::color(d)));
        for help in lines {
            u.label(RichText::new(help).color(PALETTE.text));
        }
    });
}

/// The top of every logical line, relative to the galley (wrapped rows
/// belong to the line they continue).
pub fn line_tops(galley: &egui::Galley) -> Vec<f32> {
    let mut out = Vec::new();
    let mut new_line = true;
    for row in &galley.rows {
        if new_line {
            out.push(row.pos.y);
        }
        new_line = row.ends_with_newline;
    }
    out
}

/// The egui id of a script's text editor.
pub fn editor_id(path: &str) -> egui::Id {
    egui::Id::unique(("script_editor", path))
}

/// Widget ids of the find and replace fields of the script whose editor
/// is `editor`.
fn find_field_ids(editor: egui::Id) -> [egui::Id; 2] {
    [editor.with("find_field"), editor.with("replace_field")]
}

/// Is `focused` (a widget id) part of the script editor of `path`: the code
/// editor or its find and replace fields?
pub fn owns_focus(path: &str, focused: egui::Id) -> bool {
    let editor = editor_id(path);
    focused == editor || find_field_ids(editor).contains(&focused)
}

/// What the find bar produced this frame.
#[derive(Debug, Default)]
struct FindBarOutcome {
    /// Matches to highlight.
    marks: Arc<[(usize, usize)]>,
    /// The current match.
    current: Option<(usize, usize)>,
    /// Status bar message (e.g. after Replace All).
    message: Option<String>,
}

/// Draws the find & replace bar of `doc` and applies what the user did
/// (moving between matches, replacing). `editor` is the code editor's
/// widget id, `cursor` its cursor (byte offset).
fn find_bar(u: &mut Ui, doc: &mut ScriptDoc, editor: egui::Id, cursor: usize) -> FindBarOutcome {
    let focus = std::mem::take(&mut doc.focus_find);
    let Some(st) = doc.find.as_mut() else {
        return FindBarOutcome::default();
    };
    let [field_id, replace_id] = find_field_ids(editor);
    // Tab / Shift+Tab switch between the find and replace fields (instead
    // of walking through the toggle buttons).
    let tab_to = u.memory(|m| m.focused()).and_then(|f| match () {
        _ if !st.show_replace => None,
        _ if f == field_id => Some(replace_id),
        _ if f == replace_id => Some(field_id),
        _ => None,
    });
    if let Some(target) = tab_to
        && u.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab))
    {
        u.memory_mut(|m| {
            m.request_focus(target);
            // egui already queued its own Tab focus move this frame.
            m.move_focus(egui::FocusDirection::None);
        });
    }
    let mut nav: Option<bool> = None;
    let mut replace_one = false;
    let mut replace_every = false;
    let mut close = false;
    let before = st.clone();
    let marks = doc.find_matches.get(st, &doc.text);
    if st.current.is_some_and(|c| marks.binary_search(&c).is_err()) {
        st.current = None;
    }
    let (enter, shift, esc, f3) = u.input(|i| {
        (
            i.key_pressed(egui::Key::Enter),
            i.modifiers.shift,
            i.key_pressed(egui::Key::Escape),
            i.key_pressed(egui::Key::F3),
        )
    });
    egui::Frame::new()
        .fill(PALETTE.bg_deep)
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 3))
        .show(u, |u| {
            u.horizontal(|u| {
                let r = u.add(
                    egui::TextEdit::singleline(&mut st.query)
                        .id(field_id)
                        .hint_text("Find")
                        .desired_width(220.0),
                );
                if focus {
                    r.request_focus();
                }
                if r.lost_focus() && enter {
                    nav = Some(!shift);
                    r.request_focus();
                }
                if (r.has_focus() || r.lost_focus()) && esc {
                    close = true;
                }
                let toggle = |u: &mut Ui, on: &mut bool, text: RichText, tip: &str| {
                    if u.add(
                        egui::Button::new(text)
                            .selected(*on)
                            .frame_when_inactive(false),
                    )
                    .on_hover_text(tip)
                    .clicked()
                    {
                        *on = !*on;
                    }
                };
                toggle(
                    u,
                    &mut st.case_sensitive,
                    RichText::new(icons::TEXT_AA),
                    "Match case",
                );
                toggle(
                    u,
                    &mut st.whole_word,
                    RichText::new("ab").underline().monospace(),
                    "Match whole word",
                );
                if widgets::icon_button(u, icons::ARROW_UP, "Previous match (Shift+Enter)")
                    .clicked()
                {
                    nav = Some(false);
                }
                if widgets::icon_button(u, icons::ARROW_DOWN, "Next match (Enter, F3)").clicked() {
                    nav = Some(true);
                }
                let label = if st.query.is_empty() {
                    String::new()
                } else {
                    find::match_label(marks.len(), st.current_index(&marks))
                };
                u.label(RichText::new(label).small().color(
                    if marks.is_empty() && !st.query.is_empty() {
                        PALETTE.error
                    } else {
                        PALETTE.text_faint
                    },
                ));
                u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                    if widgets::icon_button(u, icons::X, "Close (Esc)").clicked() {
                        close = true;
                    }
                    let tip = if st.show_replace {
                        "Hide replace".to_owned()
                    } else {
                        super::commands::Command::Replace.tip(u.ctx(), "Replace")
                    };
                    if u.add(
                        egui::Button::new(RichText::new(icons::PENCIL_SIMPLE))
                            .selected(st.show_replace)
                            .frame_when_inactive(false),
                    )
                    .on_hover_text(tip)
                    .clicked()
                    {
                        st.show_replace = !st.show_replace;
                    }
                });
            });
            if st.show_replace {
                u.horizontal(|u| {
                    let r = u.add(
                        egui::TextEdit::singleline(&mut st.replacement)
                            .id(replace_id)
                            .hint_text("Replace")
                            .desired_width(220.0),
                    );
                    if r.lost_focus() && enter {
                        replace_one = true;
                        r.request_focus();
                    }
                    if (r.has_focus() || r.lost_focus()) && esc {
                        close = true;
                    }
                    if u.add_enabled(!marks.is_empty(), egui::Button::new("Replace"))
                        .on_hover_text("Replace this match and go to the next (Enter)")
                        .clicked()
                    {
                        replace_one = true;
                    }
                    if u.add_enabled(!marks.is_empty(), egui::Button::new("Replace All"))
                        .on_hover_text("Replace every match in this script")
                        .clicked()
                    {
                        replace_every = true;
                    }
                });
            }
        });
    if close {
        doc.find = None;
        // Back to the code, like closing VS Code's find widget.
        u.memory_mut(|m| m.request_focus(editor));
        return FindBarOutcome::default();
    }
    if f3 {
        nav = Some(!shift);
    }
    let mut message = None;
    // Typing in the find field (or toggling an option) jumps to the first
    // match at or after the current one, like an incremental search.
    let query_changed = st.query != before.query
        || st.case_sensitive != before.case_sensitive
        || st.whole_word != before.whole_word;
    if query_changed {
        let anchor = before.current.map_or(cursor, |(a, _)| a);
        st.current = None;
        let marks = doc.find_matches.get(st, &doc.text);
        if let Some(m) = find::step(&marks, anchor, None, true) {
            st.current = Some(m);
            doc.select = Some(m);
        }
    }
    if replace_every {
        let (text, n) = find::replace_every(&doc.text, st);
        if n > 0 {
            record_undo_point(u.ctx(), editor, &doc.text);
            doc.text = text;
            st.current = None;
            message = Some(format!(
                "Replaced {n} occurrence{}",
                if n == 1 { "" } else { "s" }
            ));
        }
    } else if replace_one {
        match st
            .current
            .and_then(|c| find::replace_current(&doc.text, st, c))
        {
            Some((text, next)) => {
                record_undo_point(u.ctx(), editor, &doc.text);
                doc.text = text;
                st.current = next;
                doc.select = next;
            }
            None => nav = Some(true),
        }
    }
    if let Some(forward) = nav {
        let marks = doc.find_matches.get(st, &doc.text);
        if let Some(m) = find::step(&marks, cursor, st.current, forward) {
            st.current = Some(m);
            doc.select = Some(m);
        }
    }
    FindBarOutcome {
        marks: doc.find_matches.get(st, &doc.text),
        current: st.current,
        message,
    }
}

/// Height of the handle between the code and the problems strip.
const SPLIT_H: f32 = 6.0;
/// Problems strip height when the user never set one (about four lines).
const DEFAULT_PROBLEMS_H: f32 = 84.0;
/// Smallest problems strip (one line and its margins).
const MIN_PROBLEMS_H: f32 = 32.0;
/// Height of one problem line in the strip.
const PROBLEM_ROW_H: f32 = 22.0;
/// Size of the script editor's code font.
pub const CODE_FONT_SIZE: f32 = 13.0;

/// The script editor's code font: JetBrains Mono, with ligatures when
/// Preferences → Font ligatures is on.
pub fn code_font(ligatures: bool) -> FontId {
    if ligatures {
        FontId::new(CODE_FONT_SIZE, super::theme::code_ligatures_family())
    } else {
        FontId::monospace(CODE_FONT_SIZE)
    }
}

/// The script editor's ⋮ menu: soft wrap and font ligatures (also in
/// Preferences and the command palette).
fn view_options_menu(m: &mut Ui, prefs: &mut super::state::Prefs, save: &mut bool) {
    let wrap = super::commands::Command::ToggleSoftWrap.shortcut_text(m.ctx());
    if m.checkbox(&mut prefs.code_soft_wrap, format!("Soft wrap  {wrap}"))
        .on_hover_text("Wrap long lines at the editor's edge instead of scrolling sideways")
        .changed()
    {
        *save = true;
    }
    if m.checkbox(&mut prefs.code_ligatures, "Font ligatures")
        .on_hover_text(
            "Draw -> != >= … as joined symbols in code (never inside strings or comments)",
        )
        .changed()
    {
        *save = true;
    }
}

/// The problems strip's height for `count` problems: one line when there
/// are none (the code gets the room), otherwise the user's height
/// ([`problems_height`]) but no taller than the problems need.
pub fn strip_height(ctx: &egui::Context, avail: f32, count: usize) -> f32 {
    if count == 0 {
        return MIN_PROBLEMS_H;
    }
    let need = 8.0 + (count as f32 + 1.0) * PROBLEM_ROW_H;
    problems_height(ctx, avail).min(need.max(MIN_PROBLEMS_H))
}

fn problems_height_id() -> egui::Id {
    egui::Id::unique("script_problems_height")
}

/// The problems strip's height: the user's (dragged) height, kept within
/// the editor's `avail`able height so the code keeps at least 120 points.
pub fn problems_height(ctx: &egui::Context, avail: f32) -> f32 {
    let h = ctx
        .data_mut(|d| d.get_persisted::<f32>(problems_height_id()))
        .unwrap_or(DEFAULT_PROBLEMS_H);
    let max = (avail - 120.0 - SPLIT_H).max(MIN_PROBLEMS_H);
    h.clamp(MIN_PROBLEMS_H, max)
}

/// The drag handle above the problems strip (`shown` high now): drag up
/// for more problem lines, down for more code; a double click goes back
/// to the default.
fn problems_splitter(u: &mut Ui, avail: f32, shown: f32) {
    let (rect, resp) = u.allocate_exact_size(
        egui::vec2(u.available_width(), SPLIT_H),
        egui::Sense::click_and_drag(),
    );
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::ResizeVertical)
        .on_hover_text("Drag to resize the problems list (double-click: default size)");
    let color = if resp.hovered() || resp.dragged() {
        PALETTE.accent
    } else {
        PALETTE.border
    };
    u.painter().line_segment(
        [
            egui::pos2(rect.center().x - 16.0, rect.center().y),
            egui::pos2(rect.center().x + 16.0, rect.center().y),
        ],
        egui::Stroke::new(2.0, color),
    );
    let ctx = u.ctx().clone();
    if resp.double_clicked() {
        ctx.data_mut(|d| d.insert_persisted(problems_height_id(), DEFAULT_PROBLEMS_H));
    } else if resp.dragged() {
        let h = shown - resp.drag_delta().y;
        let max = (avail - 120.0 - SPLIT_H).max(MIN_PROBLEMS_H);
        ctx.data_mut(|d| d.insert_persisted(problems_height_id(), h.clamp(MIN_PROBLEMS_H, max)));
    }
}

/// Draws the Go to Line bar of `doc` (when open) and returns the (line,
/// column) to jump to once the user pressed Enter. Escape or the close
/// button hide it; either way the code editor gets the keyboard back.
fn goto_line_bar(u: &mut Ui, doc: &mut ScriptDoc, editor: egui::Id) -> Option<(usize, usize)> {
    let focus = std::mem::take(&mut doc.focus_goto_line);
    let lines = doc.text.split('\n').count();
    let input = doc.goto_line.as_mut()?;
    let field = editor.with("goto_line_field");
    let (enter, esc) = u.input(|i| {
        (
            i.key_pressed(egui::Key::Enter),
            i.key_pressed(egui::Key::Escape),
        )
    });
    let mut close = false;
    let mut target = None;
    egui::Frame::new()
        .fill(PALETTE.bg_deep)
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 3))
        .show(u, |u| {
            u.horizontal(|u| {
                u.label(RichText::new("Go to line").color(PALETTE.text_dim));
                let r = u.add(
                    egui::TextEdit::singleline(input)
                        .id(field)
                        .hint_text(format!("1–{lines}, or line:column"))
                        .desired_width(160.0),
                );
                if focus {
                    r.request_focus();
                }
                let valid = parse_goto_line(input, lines);
                if r.lost_focus() && enter {
                    match valid {
                        Some(t) => target = Some(t),
                        None => {
                            r.request_focus();
                        }
                    }
                }
                if (r.has_focus() || r.lost_focus()) && esc {
                    close = true;
                }
                if !input.trim().is_empty() && valid.is_none() {
                    u.label(
                        RichText::new("type a line number")
                            .small()
                            .color(PALETTE.error),
                    );
                }
                u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                    if widgets::icon_button(u, icons::X, "Close (Esc)").clicked() {
                        close = true;
                    }
                });
            });
        });
    if close || target.is_some() {
        doc.goto_line = None;
        // The code editor takes the keyboard back in this frame and is
        // drawn after the bar: it must not see the Enter (a new line at
        // the caret) or the Escape that closed the bar.
        u.input_mut(|i| {
            i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
            i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        });
        u.memory_mut(|m| m.request_focus(editor));
    }
    target
}

/// Makes a programmatic edit (Replace / Replace All, made from the find
/// bar while the code editor is not focused, so egui's undoer never sees
/// it) one step of the editor's own Ctrl+Z history. Call it with the text
/// *before* the edit: that state becomes an undo point (committing any
/// typing still in flux). No point is pushed for the text after the edit:
/// egui adds it itself once the editor shows the new text, and a point
/// pushed here would carry a cursor the user then moves, making the first
/// Ctrl+Z restore only the cursor.
pub(crate) fn record_undo_point(ctx: &egui::Context, editor: egui::Id, before: &str) {
    let mut state = egui::TextEdit::load_state(ctx, editor).unwrap_or_default();
    let n = before.chars().count();
    let cursor = state.cursor.char_range().map_or_else(
        || CCursorRange::one(CCursor::new(n)),
        |r| {
            CCursorRange::two(
                CCursor::new(r.secondary.index.0.min(n)),
                CCursor::new(r.primary.index.0.min(n)),
            )
        },
    );
    let mut undoer = state.undoer();
    undoer.add_undo(&(cursor, before.to_owned()));
    state.set_undoer(undoer);
    state.store(ctx, editor);
}

/// What an edit does, for grouping edits into undo steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    /// Typing characters.
    Insert,
    /// Backspace or Delete.
    Delete,
    /// A new line.
    Newline,
    /// Paste, Cut or an indentation change: always a step of its own.
    Block,
}

/// The run of edits one Ctrl+Z undoes: same kind, each continuing at the
/// caret where the previous one left it (VS Code's grouping). Moving the
/// caret, selecting, switching between typing and deleting, a new line or
/// a paste starts a new group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UndoGroup {
    /// What the group's edits do.
    pub kind: EditKind,
    /// Caret (char index) after the group's last edit.
    pub caret: usize,
}

/// The kind of the first edit among a frame's events, if any.
pub fn first_edit_kind(events: &[egui::Event]) -> Option<EditKind> {
    events.iter().find_map(|e| match e {
        egui::Event::Text(t) if t == "\n" || t == "\r\n" => Some(EditKind::Newline),
        egui::Event::Text(t) if t.contains('\n') => Some(EditKind::Block),
        egui::Event::Text(t) if !t.is_empty() => Some(EditKind::Insert),
        egui::Event::Paste(_) | egui::Event::Cut => Some(EditKind::Block),
        egui::Event::Key {
            key, pressed: true, ..
        } => match key {
            egui::Key::Backspace | egui::Key::Delete => Some(EditKind::Delete),
            egui::Key::Enter => Some(EditKind::Newline),
            egui::Key::Tab => Some(EditKind::Block),
            _ => None,
        },
        _ => None,
    })
}

/// Does an edit of `kind` at selection `sel` (anchor, caret) start a new
/// undo step after `group`?
pub fn undo_boundary(
    group: Option<&UndoGroup>,
    kind: EditKind,
    sel: Option<(usize, usize)>,
) -> bool {
    let Some(g) = group else {
        return true;
    };
    match sel {
        Some((anchor, caret)) => {
            matches!(kind, EditKind::Newline | EditKind::Block)
                || g.kind != kind
                || anchor != caret
                || caret != g.caret
        }
        None => true,
    }
}

/// Takes the frame's first Undo (`Some(false)`) or Redo (`Some(true)`)
/// key press out of `events` (Ctrl/Cmd+Z, Ctrl/Cmd+Shift+Z, Ctrl/Cmd+Y),
/// so the text widget's own undo never runs.
pub fn take_undo_key(events: &mut Vec<egui::Event>) -> Option<bool> {
    let at = events.iter().position(|e| {
        matches!(e, egui::Event::Key { key: egui::Key::Z | egui::Key::Y, pressed: true, modifiers, .. } if modifiers.command)
    })?;
    let egui::Event::Key { key, modifiers, .. } = events.remove(at) else {
        return None;
    };
    // Later presses of the same keys this frame are dropped too: one
    // step per frame, like the text widget.
    events.retain(|e| {
        !matches!(e, egui::Event::Key { key: egui::Key::Z | egui::Key::Y, modifiers, .. } if modifiers.command)
    });
    Some(key == egui::Key::Y || modifiers.shift)
}

/// Undoes (`redo`: redoes) one step of `doc`'s text in the editor `editor`.
/// Points that differ from the current text only by the caret (egui
/// records the caret with the text) are passed over, so every Undo changes
/// the text. Returns the status line to show.
fn undo_doc(
    ctx: &egui::Context,
    editor: egui::Id,
    doc: &mut ScriptDoc,
    path: &str,
    redo: bool,
) -> String {
    let mut state = egui::TextEdit::load_state(ctx, editor).unwrap_or_default();
    let n = doc.text.chars().count();
    let mut current = (
        state
            .cursor
            .char_range()
            .unwrap_or_else(|| CCursorRange::one(CCursor::new(n))),
        doc.text.clone(),
    );
    let mut undoer = state.undoer();
    let mut target = None;
    // Bounded by the undoer's size (it keeps at most 100 points).
    for _ in 0..256 {
        let next = if redo {
            undoer.redo(&current).cloned()
        } else {
            undoer.undo(&current).cloned()
        };
        let Some(next) = next else { break };
        let changed = next.1 != doc.text;
        current = next.clone();
        target = Some(next);
        if changed {
            break;
        }
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    doc.undo_group = None;
    let message = match target.filter(|t| t.1 != doc.text) {
        Some((cursor, text)) => {
            // Only a step that changes the text is kept: passing over
            // caret-only points without finding one leaves the history as
            // it was (Redo still works after a Ctrl+Z with nothing left).
            state.set_undoer(undoer);
            doc.text = text;
            state.cursor.set_char_range(Some(cursor));
            format!(
                "{} in {name}",
                if redo { "Redid typing" } else { "Undid typing" }
            )
        }
        None => format!(
            "Nothing to {} in {name} (scene changes are undone from the Scene view, Hierarchy or Inspector)",
            if redo { "redo" } else { "undo" }
        ),
    };
    state.store(ctx, editor);
    message
}

/// The editor's undo state for `path`: its undoer and the current
/// (selection, text) as the undoer sees it.
fn text_undo_state(
    ctx: &egui::Context,
    ui: &UiState,
    path: &str,
) -> Option<(egui::text_edit::TextEditState, (CCursorRange, String))> {
    let doc = ui.scripts.get(path)?;
    let state = egui::TextEdit::load_state(ctx, editor_id(path)).unwrap_or_default();
    let n = doc.text.chars().count();
    let cursor = state
        .cursor
        .char_range()
        .unwrap_or_else(|| CCursorRange::one(CCursor::new(n)));
    Some((state, (cursor, doc.text.clone())))
}

/// Is there text to undo (`redo`: redo) in the script editor of `path`?
pub fn can_undo_text(ctx: &egui::Context, ui: &UiState, path: &str, redo: bool) -> bool {
    text_undo_state(ctx, ui, path).is_some_and(|(state, current)| {
        let undoer = state.undoer();
        if redo {
            undoer.has_redo(&current)
        } else {
            undoer.has_undo(&current)
        }
    })
}

/// Undoes (`redo`: redoes) the last text edit of the script editor of
/// `path`, as Ctrl+Z in its text does, and gives the editor the keyboard
/// back. Used when the keyboard is on the script tab but not in its text
/// (after a click on the tab, from the Edit menu): Undo in a script tab
/// never reaches the scene's history.
pub fn undo_text(ctx: &egui::Context, ui: &mut UiState, path: &str, redo: bool) {
    let Some(doc) = ui.scripts.get_mut(path) else {
        return;
    };
    let message = undo_doc(ctx, editor_id(path), doc, path, redo);
    ui.status(message);
    ctx.memory_mut(|m| m.request_focus(editor_id(path)));
}

/// What Edit → Undo / Redo act on, for their labels: the text of the
/// script owning the keyboard, or the scene's history.
pub fn undo_menu_label(ctx: &egui::Context, core: &EditorCore, ui: &UiState, redo: bool) -> String {
    let verb = if redo { "Redo" } else { "Undo" };
    if let Some(path) = super::commands::script_scope(ui) {
        let name = path.rsplit('/').next().unwrap_or(&path);
        if super::code_nav::history_owns_undo(core, ui, &path, redo) {
            let label = if redo {
                core.history.redo_label()
            } else {
                core.history.undo_label()
            };
            return format!("{verb} {}", label.unwrap_or_default());
        }
        return if can_undo_text(ctx, ui, &path, redo) {
            format!("{verb} Typing in {name}")
        } else {
            format!("{verb} (nothing in {name})")
        };
    }
    let label = if redo {
        core.history.redo_label()
    } else {
        core.history.undo_label()
    };
    match label {
        Some(l) => format!("{verb} {l}"),
        None => verb.to_string(),
    }
}

/// Opens the Go to Line bar of `path` (Ctrl+G in the script editor).
pub fn open_goto_line(ui: &mut UiState, path: &str) {
    if let Some(doc) = ui.scripts.get_mut(path) {
        doc.goto_line = Some(String::new());
        doc.focus_goto_line = true;
    }
}

/// Parses the Go to Line field: `line` or `line:col` (1-based), clamped
/// to the text's `lines`.
pub fn parse_goto_line(input: &str, lines: usize) -> Option<(usize, usize)> {
    let input = input.trim();
    let (line, col) = match input.split_once([':', ',']) {
        Some((l, c)) => (l.trim(), c.trim()),
        None => (input, "1"),
    };
    let line: usize = line.parse().ok()?;
    let col: usize = if col.is_empty() { 1 } else { col.parse().ok()? };
    Some((line.clamp(1, lines.max(1)), col.max(1)))
}

/// Runs a line command (see [`super::line_edits`]) on `doc`, the text of
/// the editor `editor`: one undo step when it changes the text. Returns
/// whether it did anything.
fn line_edit_doc(ctx: &egui::Context, editor: egui::Id, doc: &mut ScriptDoc, op: LineEdit) -> bool {
    let n = doc.text.chars().count();
    let r = egui::TextEdit::load_state(ctx, editor)
        .and_then(|st| st.cursor.char_range())
        .unwrap_or_else(|| CCursorRange::one(CCursor::new(n)));
    let sel = (r.secondary.index.0.min(n), r.primary.index.0.min(n));
    let Some(o) = super::line_edits::apply(&doc.text, sel, &doc.extra_cursors, op) else {
        return false;
    };
    if let Some(text) = o.text {
        record_undo_point(ctx, editor, &doc.text);
        doc.text = text;
        doc.undo_group = None;
        // Positions the typing rules remembered belong to the old text.
        doc.typing = Default::default();
    }
    let mut state = egui::TextEdit::load_state(ctx, editor).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(
        CCursor::new(o.sel.0),
        CCursor::new(o.sel.1),
    )));
    state.store(ctx, editor);
    doc.extra_cursors = o.extra;
    doc.multi_edit_started = false;
    true
}

/// Runs a line command on the script `path` (from the menu, the palette
/// or a key pressed while its editor is not focused) and gives the editor
/// the keyboard.
pub fn line_edit_in(ctx: &egui::Context, ui: &mut UiState, path: &str, op: LineEdit) {
    let Some(doc) = ui.scripts.get_mut(path) else {
        return;
    };
    let id = editor_id(path);
    let did = line_edit_doc(ctx, id, doc, op);
    if !did && op == LineEdit::SelectNextOccurrence {
        ui.status("No more occurrences of the selection");
    }
    ctx.memory_mut(|m| m.request_focus(id));
}

/// Typing with extra cursors: text, pastes, Enter, Backspace and Delete go
/// to every cursor; Esc, a caret move, a shortcut or a click ends them
/// (that event then does its usual work at the main cursor).
fn multi_cursor_typing(
    ctx: &egui::Context,
    editor: egui::Id,
    doc: &mut ScriptDoc,
    events: &mut Vec<egui::Event>,
) {
    use super::line_edits::{MultiOp, apply_multi};
    use egui::{Event, Key};
    let Some(r) = egui::TextEdit::load_state(ctx, editor).and_then(|s| s.cursor.char_range())
    else {
        doc.extra_cursors.clear();
        return;
    };
    let mut sels = vec![(r.secondary.index.0, r.primary.index.0)];
    sels.extend(doc.extra_cursors.iter().copied());
    let before = doc.text.clone();
    let mut ended = false;
    let mut changed = false;
    let mut keep = Vec::with_capacity(events.len());
    for e in events.drain(..) {
        if ended {
            keep.push(e);
            continue;
        }
        let op = match &e {
            Event::Text(t) => Some(MultiOp::Insert(t.clone())),
            Event::Paste(t) => Some(MultiOp::Insert(t.replace("\r\n", "\n"))),
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => match key {
                Key::Backspace => Some(MultiOp::Backspace),
                Key::Delete => Some(MultiOp::Delete),
                Key::Enter if modifiers.is_none() => Some(MultiOp::Insert("\n".into())),
                Key::Escape => {
                    ended = true;
                    continue;
                }
                _ if modifiers.command
                    || modifiers.alt
                    || matches!(
                        key,
                        Key::ArrowLeft
                            | Key::ArrowRight
                            | Key::ArrowUp
                            | Key::ArrowDown
                            | Key::Home
                            | Key::End
                            | Key::PageUp
                            | Key::PageDown
                            | Key::Enter
                            | Key::Tab
                    ) =>
                {
                    ended = true;
                    keep.push(e);
                    continue;
                }
                _ => None,
            },
            Event::Cut | Event::PointerButton { pressed: true, .. } => {
                ended = true;
                keep.push(e);
                continue;
            }
            _ => None,
        };
        match op {
            Some(op) => {
                let (text, next) = apply_multi(&doc.text, &sels, &op);
                doc.text = text;
                sels = next;
                changed = true;
            }
            None => keep.push(e),
        }
    }
    *events = keep;
    if changed {
        // One undo step for everything typed with these cursors.
        if !doc.multi_edit_started {
            record_undo_point(ctx, editor, &before);
            doc.multi_edit_started = true;
        }
        doc.undo_group = None;
        doc.typing = Default::default();
    }
    let mut state = egui::TextEdit::load_state(ctx, editor).unwrap_or_default();
    let main = sels[0];
    state.cursor.set_char_range(Some(CCursorRange::two(
        CCursor::new(main.0),
        CCursor::new(main.1),
    )));
    state.store(ctx, editor);
    doc.extra_cursors = if ended || sels.len() < 2 {
        Vec::new()
    } else {
        sels[1..].to_vec()
    };
}

/// Draws the extra cursors over the code: their selections and carets.
fn paint_extra_cursors(u: &Ui, out: &egui::text_edit::TextEditOutput, extra: &[(usize, usize)]) {
    if extra.is_empty() {
        return;
    }
    let painter = u.painter_at(out.response.rect);
    let visuals = u.visuals();
    let origin = out.galley_pos.to_vec2();
    for &(a, c) in extra {
        let (lo, hi) = (a.min(c), a.max(c));
        let start = out
            .galley
            .pos_from_cursor(CCursor::new(lo))
            .translate(origin);
        let end = out
            .galley
            .pos_from_cursor(CCursor::new(hi))
            .translate(origin);
        if hi > lo && (start.min.y - end.min.y).abs() < 1.0 {
            painter.rect_filled(
                egui::Rect::from_min_max(start.min, egui::pos2(end.min.x, end.max.y)),
                1.0,
                visuals.selection.bg_fill,
            );
        }
        let caret = out
            .galley
            .pos_from_cursor(CCursor::new(c))
            .translate(origin);
        painter.line_segment(
            [caret.center_top(), caret.center_bottom()],
            egui::Stroke::new(2.0, visuals.text_cursor.stroke.color),
        );
    }
}

/// Comments or uncomments the selected lines of `path` (Ctrl+/).
pub fn toggle_comment_in(ctx: &egui::Context, ui: &mut UiState, path: &str) {
    let Some(doc) = ui.scripts.get_mut(path) else {
        return;
    };
    let id = editor_id(path);
    let n = doc.text.chars().count();
    let r = egui::TextEdit::load_state(ctx, id)
        .and_then(|st| st.cursor.char_range())
        .unwrap_or_else(|| CCursorRange::one(CCursor::new(n)));
    let (a, b) = (
        r.primary.index.0.min(r.secondary.index.0),
        r.primary.index.0.max(r.secondary.index.0),
    );
    // One undo step, also when the text field is not focused.
    record_undo_point(ctx, id, &doc.text);
    let (text, na, nb) = toggle_comment(&doc.text, a, b);
    doc.text = text;
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(CCursorRange::two(CCursor::new(na), CCursor::new(nb))));
    state.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
}

/// Tab title for a script ("player.spk ●" when dirty).
pub fn title(ui: &UiState, path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let dirty = ui.scripts.get(path).is_some_and(ScriptDoc::dirty);
    format!(
        "{}  {name}{}",
        icons::FILE_CODE,
        if dirty { " ●" } else { "" }
    )
}

/// Seconds between disk checks.
pub const DISK_POLL: Duration = Duration::from_millis(800);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_to_watch_takes_the_selection_or_the_name_under_the_pointer() {
        let text = "let d = other.pos.x + hp * 2\nlet e = 1";
        let at = text.find("pos").unwrap() + 1;
        // No selection: the expression up to the hovered name.
        assert_eq!(
            watch_expression(text, None, at).as_deref(),
            Some("other.pos")
        );
        // A selection wins (trimmed).
        let a = text.find("hp").unwrap();
        assert_eq!(
            watch_expression(text, Some((a - 1, a + 6)), at).as_deref(),
            Some("hp * 2")
        );
        // A selection over several lines is not an expression.
        assert_eq!(
            watch_expression(text, Some((0, text.len())), at).as_deref(),
            Some("other.pos")
        );
        assert_eq!(watch_expression(text, None, text.find('=').unwrap()), None);
        assert_eq!(short_label("short", 32), "short");
        assert_eq!(short_label("abcdefghij", 5), "abcd…");
    }

    #[test]
    fn line_tops_follow_the_galley_rows() {
        let ctx = egui::Context::default();
        let mut tops = Vec::new();
        let mut rows = Vec::new();
        let text: String = (0..300).map(|i| format!("line {i}\n")).collect();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let g = ui.fonts_mut(|f| {
                f.layout_no_wrap(text.clone(), FontId::monospace(13.0), Color32::WHITE)
            });
            tops = line_tops(&g);
            rows = g.rows.iter().map(|r| r.pos.y).collect::<Vec<f32>>();
        });
        out.textures_delta.clear();
        // 300 lines plus the empty one after the last newline.
        assert_eq!(tops.len(), 301);
        assert_eq!(tops, rows);
        assert!(tops.windows(2).all(|w| w[1] > w[0]));
    }

    fn has_tab(ui: &UiState, path: &str) -> bool {
        let tab = Tab::Script(path.to_string());
        ui.dock.iter_all_tabs().any(|(_, t)| *t == tab)
    }

    #[test]
    fn dont_save_closes_a_modified_script_tab() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/close_me.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        ui.apply_tab_requests();
        assert!(has_tab(&ui, path));
        ui.scripts
            .get_mut(path)
            .unwrap()
            .text
            .push_str("// unsaved\n");

        close(&mut core, &mut ui, path, false);
        assert!(!has_tab(&ui, path), "the tab closes in the same frame");
        assert!(!ui.scripts.contains_key(path));
        // Later frames do not bring it back.
        ui.apply_tab_requests();
        assert!(!has_tab(&ui, path));
        assert_eq!(
            core.assets.read_string(path).unwrap(),
            "fn on_start() {\n}\n",
            "nothing was saved"
        );
    }

    #[test]
    fn saving_over_an_outside_change_asks_instead_of_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/shared.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        let mine = "fn on_start() {\n    print(\"mine\")\n}\n";
        ui.scripts.get_mut(path).unwrap().text = mine.to_string();
        // Changed elsewhere within one disk poll: the tab does not know yet.
        let theirs = "fn on_start() {\n    print(\"theirs\")\n}\n";
        std::fs::write(dir.path().join(path), theirs).unwrap();
        save(&mut core, &mut ui, path);
        assert_eq!(core.assets.read_string(path).unwrap(), theirs, "kept");
        let doc = &ui.scripts[path];
        assert!(doc.conflict, "the tab shows Reload / Keep my version");
        assert!(doc.dirty(), "the buffer keeps the user's work");
        // Saving again without choosing still does not overwrite.
        save(&mut core, &mut ui, path);
        assert_eq!(core.assets.read_string(path).unwrap(), theirs);
        // "Keep my version", then save: replaces the file, deliberately.
        keep_my_version(&core, &mut ui, path);
        assert!(!ui.scripts[path].conflict);
        assert!(ui.scripts[path].dirty());
        save(&mut core, &mut ui, path);
        assert_eq!(core.assets.read_string(path).unwrap(), mine);
        assert!(!ui.scripts[path].dirty());
    }

    #[test]
    fn save_and_close_writes_then_closes() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/close_me.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        ui.apply_tab_requests();
        let edited = "fn on_start() {\n    print(\"x\")\n}\n";
        ui.scripts.get_mut(path).unwrap().text = edited.into();
        close(&mut core, &mut ui, path, true);
        assert!(!has_tab(&ui, path));
        assert_eq!(core.assets.read_string(path).unwrap(), edited);
    }

    #[test]
    fn loading_a_restored_tab_does_not_reopen_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/a.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        assert!(load(&core, &mut ui, path));
        assert!(ui.scripts.contains_key(path));
        assert!(ui.tab_requests.is_empty());
        assert!(!load(&core, &mut ui, "scripts/missing.spk"));
    }

    #[test]
    fn enter_accepts_only_a_picked_item() {
        assert!(!enter_accepts(false), "Enter after typing is a newline");
        assert!(enter_accepts(true), "picked with the arrows");
        // A fresh list starts un-navigated.
        assert!(!ScriptDoc::default().completion_nav);
    }

    #[test]
    fn completion_stays_out_of_comments_and_strings() {
        let t = "// an\nlet s = \"pri\"\nlet x = pri\n/* ab\nfn f() {}";
        let at = |needle: &str| t.find(needle).unwrap() + needle.len();
        assert!(!completes_here(t, at("// an")));
        assert!(!completes_here(t, at("\"pri")));
        assert!(completes_here(t, at("x = pri")));
        assert!(!completes_here(t, at("/* ab")));
        assert!(completes_here("a */ b", 6));
    }

    #[test]
    fn completing_a_call_inserts_both_parentheses() {
        use super::super::completion::Item;
        let item = |insert: &str| Item {
            label: insert.trim_end_matches(['(', '.']).into(),
            insert: insert.into(),
            detail: String::new(),
            doc: String::new(),
        };
        let mut doc = ScriptDoc {
            text: "audio.pl\n".into(),
            ..Default::default()
        };
        let caret = insert_completion(&mut doc, &item("play("), 8);
        assert_eq!(doc.text, "audio.play()\n");
        assert_eq!(caret, 11, "between the parentheses");
        // Typing `("a.wav")` there gives one pair of parentheses.
        let mut ev: Vec<egui::Event> = "(\"a.wav\")"
            .chars()
            .map(|c| egui::Event::Text(c.to_string()))
            .collect();
        super::super::code_input::apply(
            &mut doc.text,
            (caret, caret),
            &mut doc.typing,
            &mut ev,
            super::super::code_input::Until::End,
        );
        assert_eq!(doc.text, "audio.play(\"a.wav\")\n");
        // Before an existing `(` only the name is inserted.
        let mut doc = ScriptDoc {
            text: "pl(x)".into(),
            ..Default::default()
        };
        let caret = insert_completion(&mut doc, &item("play("), 2);
        assert_eq!((doc.text.as_str(), caret), ("play(x)", 4));
        // A module brings its dot; a typed dot is swallowed.
        let mut doc = ScriptDoc {
            text: "inp".into(),
            ..Default::default()
        };
        let caret = insert_completion(&mut doc, &item("input."), 3);
        let mut ev = vec![egui::Event::Text(".".into()), egui::Event::Text("k".into())];
        super::super::code_input::apply(
            &mut doc.text,
            (caret, caret),
            &mut doc.typing,
            &mut ev,
            super::super::code_input::Until::End,
        );
        assert_eq!(doc.text, "input.k");
    }

    #[test]
    fn letters_typed_before_enter_in_one_frame_are_noticed() {
        use egui::{Event, Key, Modifiers};
        let key = |k| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let events = vec![
            key(Key::N),
            Event::Text("n".into()),
            key(Key::Enter),
            Event::Text("x".into()),
        ];
        assert!(text_before_key(&events, Key::Enter));
        assert!(!text_before_key(&events, Key::Tab));
        let events = vec![key(Key::Enter), Event::Text("x".into())];
        assert!(!text_before_key(&events, Key::Enter));
    }

    fn colors(job: &LayoutJob, source: &str, needle: &str) -> Color32 {
        let at = source.find(needle).unwrap();
        job.sections
            .iter()
            .find(|s| s.byte_range.start.0 <= at && at < s.byte_range.end.0)
            .map(|s| s.format.color)
            .unwrap()
    }

    #[test]
    fn ligatures_never_reach_strings_or_comments() {
        let src = "let s = \"a -> b\" // x -> y\nif a != b { }";
        let job = highlight(src, code_font(true), &[], None);
        let family_of = |needle: &str| {
            let at = src.find(needle).unwrap();
            let section = job
                .sections
                .iter()
                .find(|s| s.byte_range.start.0 <= at && at < s.byte_range.end.0)
                .unwrap();
            section.format.font_id.family.clone()
        };
        let ligatures = crate::gui::theme::code_ligatures_family();
        assert_eq!(family_of("!="), ligatures, "code may join");
        assert_eq!(
            family_of("a -> b"),
            egui::FontFamily::Monospace,
            "strings never"
        );
        assert_eq!(
            family_of("x -> y"),
            egui::FontFamily::Monospace,
            "comments never"
        );
        // Off (the default): plain everywhere.
        let job = highlight(src, code_font(false), &[], None);
        assert!(
            job.sections
                .iter()
                .all(|s| s.format.font_id.family == egui::FontFamily::Monospace)
        );
    }

    #[test]
    fn the_problems_strip_is_one_line_without_problems() {
        let ctx = egui::Context::default();
        assert_eq!(strip_height(&ctx, 600.0, 0), MIN_PROBLEMS_H);
        let one = strip_height(&ctx, 600.0, 1);
        assert!(one > MIN_PROBLEMS_H && one <= DEFAULT_PROBLEMS_H, "{one}");
        // Many problems get the user's height, never squeezing the code.
        assert_eq!(strip_height(&ctx, 600.0, 40), DEFAULT_PROBLEMS_H);
        assert!(strip_height(&ctx, 200.0, 40) <= 200.0 - 120.0);
    }

    #[test]
    fn highlights_keywords_types_hooks_strings_and_comments() {
        let src = "// hello\nexport var speed: float = 2.0\nfn on_update(dt: float) {\n    print(\"hi\")\n    self.x = 1\n}\n";
        let job = highlight(src, FontId::monospace(13.0), &[], None);
        let total: String = job
            .sections
            .iter()
            .map(|s| &src[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(total, src, "every byte is covered exactly once");
        assert_eq!(colors(&job, src, "// hello"), syntax::COMMENT);
        assert_eq!(colors(&job, src, "export"), syntax::KEYWORD);
        assert_eq!(colors(&job, src, "float"), syntax::TYPE);
        assert_eq!(colors(&job, src, "on_update"), syntax::HOOK);
        assert_eq!(colors(&job, src, "print"), syntax::FUNCTION);
        assert_eq!(colors(&job, src, "\"hi\""), syntax::STRING);
        assert_eq!(colors(&job, src, "2.0"), syntax::NUMBER);
        assert_eq!(colors(&job, src, "self"), syntax::SELF_KW);
    }

    #[test]
    fn type_arguments_are_types_and_generic_calls_are_calls() {
        let src = "struct Stack<Item> { items: [Item] }\nfn pick<T>(a: T) -> T { return a }\nfn f(n: int) {\n    let s = Stack<Score> { items: [] }\n    let x = pick<Hit>(h)\n    let less = n < limit\n}\n";
        let job = highlight(src, FontId::monospace(13.0), &[], None);
        for ty in ["Item", "Score", "Hit"] {
            assert_eq!(colors(&job, src, ty), syntax::TYPE, "{ty}");
        }
        assert_eq!(colors(&job, src, "pick<Hit>"), syntax::FUNCTION);
        assert_eq!(colors(&job, src, "limit"), syntax::TEXT, "a comparison");
    }

    #[test]
    fn asset_types_are_types_only_in_type_position() {
        let src =
            "export var enemy: prefab = \"a\"\nvar scene = 1\nfn f() -> sound { return \"\" }\n";
        let job = highlight(src, FontId::monospace(13.0), &[], None);
        assert_eq!(colors(&job, src, "prefab"), syntax::TYPE);
        assert_eq!(colors(&job, src, "sound"), syntax::TYPE);
        assert_eq!(colors(&job, src, "scene"), syntax::TEXT, "a variable");
    }

    #[test]
    fn highlights_new_language_keywords() {
        let src = "import \"scripts/lib/u.spk\"\nstruct P { x: int }\nenum S { A, B }\nconst N = 1\nfn f(s: S) {\n    match s {\n        S.A => {}\n        S.B => {}\n    }\n}\n";
        let job = highlight(src, FontId::monospace(13.0), &[], None);
        for kw in ["import", "struct", "enum", "const", "match"] {
            assert_eq!(colors(&job, src, kw), syntax::KEYWORD, "{kw}");
        }
    }

    #[test]
    fn highlights_contextual_keywords_only_where_they_start_items() {
        let src = "import \"shared.spk\"\nimplements shared.Damageable\ninterface Usable {\n    fn use(by: entity)\n}\nsignal died()\npub fn hurt(amount: float) {\n    let signal = 1\n    let f = fn(x: int) => x\n}\ntest \"hurts\" {\n    let test = 2\n}\n";
        let job = highlight(src, FontId::monospace(13.0), &[], None);
        // The first occurrence of each word is the item keyword.
        for kw in ["implements", "interface", "signal", "pub", "test"] {
            assert_eq!(colors(&job, src, kw), syntax::KEYWORD, "{kw}");
        }
        let local = src.find("let signal").unwrap() + 4;
        let color = job
            .sections
            .iter()
            .find(|s| s.byte_range.start.0 <= local && local < s.byte_range.end.0)
            .map(|s| s.format.color);
        assert_eq!(
            color,
            Some(syntax::TEXT),
            "a local named `signal` is a name"
        );
        let local = src.find("let test").unwrap() + 4;
        let color = job
            .sections
            .iter()
            .find(|s| s.byte_range.start.0 <= local && local < s.byte_range.end.0)
            .map(|s| s.format.color);
        assert_eq!(color, Some(syntax::TEXT), "a local named `test` is a name");
    }

    #[test]
    fn highlight_survives_garbage_and_unicode() {
        for src in [
            "",
            "@@@ ### \u{1F600}",
            "fn (((",
            "\"unterminated",
            "/* open comment",
            "é = 1 // ü",
        ] {
            let job = highlight(src, FontId::monospace(13.0), &[(0, 1)], None);
            let total: String = job
                .sections
                .iter()
                .map(|s| &src[s.byte_range.start.0..s.byte_range.end.0])
                .collect();
            assert_eq!(total, src);
        }
    }

    #[test]
    fn find_marks_split_sections() {
        let src = "let speed = 1\nspeed = 2\n";
        let job = highlight(
            src,
            FontId::monospace(13.0),
            &[(4, 9), (14, 19)],
            Some((14, 19)),
        );
        let marked: Vec<(&str, Color32)> = job
            .sections
            .iter()
            .filter(|s| s.format.background != Color32::TRANSPARENT)
            .map(|s| {
                (
                    &src[s.byte_range.start.0..s.byte_range.end.0],
                    s.format.background,
                )
            })
            .collect();
        assert_eq!(
            marked,
            vec![("speed", MATCH_BG), ("speed", CURRENT_MATCH_BG)],
            "the current match stands out"
        );
    }

    #[test]
    fn many_marks_and_marks_spanning_tokens_are_all_drawn() {
        // 20k matches: every one is marked exactly once, the text is kept,
        // and a match spanning several tokens is split across them.
        let src = "x = y\n".repeat(10_000);
        let marks: Vec<(usize, usize)> = (0..10_000)
            .flat_map(|i| [(i * 6, i * 6 + 1), (i * 6 + 2, i * 6 + 5)])
            .collect();
        let job = highlight(&src, FontId::monospace(13.0), &marks, None);
        assert_eq!(job.text, src);
        let marked: String = job
            .sections
            .iter()
            .filter(|s| s.format.background == MATCH_BG)
            .map(|s| &src[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(marked, "x= y".repeat(10_000));
    }

    #[test]
    fn widget_newlines_are_indented() {
        let before = "fn f() {";
        let mut t = "fn f() {\n".to_string();
        let c = post_edit(before, &mut t, 9);
        assert_eq!(t, "fn f() {\n    ");
        assert_eq!(c, 13);
        // A brace is left where it was typed (dedenting automatic
        // indentation is `code_input`'s, which knows whose it is).
        let before = t.clone();
        let mut t = format!("{before}}}");
        let c = post_edit(&before, &mut t, 14);
        assert_eq!(t, "fn f() {\n    }");
        assert_eq!(c, 14);
        // Keeps indentation of the previous line.
        let before = "    x = 1";
        let mut t = "    x = 1\n".to_string();
        post_edit(before, &mut t, 10);
        assert_eq!(t, "    x = 1\n    ");
    }

    #[test]
    fn toggle_comment_round_trips() {
        let t = "fn f() {\n    x = 1\n\n    y = 2\n}\n";
        let (c, a, b) = toggle_comment(t, t.find("x =").unwrap(), t.find("y =").unwrap());
        assert!(
            c.contains("    // x = 1") && c.contains("    // y = 2"),
            "{c}"
        );
        assert!(!c.contains("// }"), "{c}");
        let (u, _, _) = toggle_comment(&c, a, b);
        assert_eq!(u, t);
        let (one, a, b) = toggle_comment("abc", 1, 1);
        assert_eq!(one, "// abc");
        assert_eq!((a, b), (4, 4));
    }

    #[test]
    fn tabs_become_spaces() {
        let before = "a";
        let mut t = "a\t".to_string();
        let c = post_edit(before, &mut t, 2);
        assert_eq!(t, "a    ");
        assert_eq!(c, 5);
        // Tabs that were there (a string, a tab-indented file) stay when
        // the widget edits something else.
        let before = "print(\"a\tb\")x";
        let mut t = "print(\"a\tb\")".to_string();
        let c = post_edit(before, &mut t, 12);
        assert_eq!(t, "print(\"a\tb\")");
        assert_eq!(c, 12);
    }

    #[test]
    fn gutter_rows_map_to_lines() {
        let tops = [10.0, 26.5, 43.0];
        assert_eq!(gutter_line(5.0, &tops, 59.5), None);
        assert_eq!(gutter_line(10.0, &tops, 59.5), Some(1));
        assert_eq!(gutter_line(26.4, &tops, 59.5), Some(1));
        assert_eq!(gutter_line(26.5, &tops, 59.5), Some(2));
        assert_eq!(gutter_line(59.0, &tops, 59.5), Some(3));
        assert_eq!(gutter_line(59.5, &tops, 59.5), None);
        assert_eq!(gutter_line(20.0, &[], 59.5), None);
        assert_eq!(line_of("a\nb\nc", 0), 1);
        assert_eq!(line_of("a\nb\nc", 2), 2);
        assert_eq!(line_of("a\nb\nc", 99), 3);
    }

    #[test]
    fn offsets_of_lines_and_columns() {
        let t = "ab\ncdé\nf";
        assert_eq!(offset_of(t, 1, 1), 0);
        assert_eq!(offset_of(t, 2, 3), 5);
        assert_eq!(offset_of(t, 2, 99), 7);
        assert_eq!(offset_of(t, 9, 1), t.len());
        assert_eq!(char_index(t, 7), 6);
    }

    #[test]
    fn breakpoints_follow_the_buffer_but_stay_saved_against_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let src = "fn on_update(dt: float) {\n    let a = 1\n\n    let b = 2\n}\n";
        let path = "scripts/a.spk";
        core.write_script(path, src, false).unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        let shown = |ui: &mut UiState, core: &EditorCore| {
            let doc = ui.scripts.get_mut(path).unwrap();
            refresh_doc(core, path, doc);
            doc.breakpoints.iter().copied().collect::<Vec<u32>>()
        };
        let saved = |core: &EditorCore| core.breakpoints_in(path).into_iter().collect::<Vec<u32>>();
        let file = || std::fs::read_to_string(dir.path().join(".ember/debug.json")).unwrap();
        // The blank line 3 snaps to the next line with code.
        super::super::debugger::toggle(&mut core, &mut ui, path, 3);
        assert_eq!(saved(&core), [4]);
        assert_eq!(shown(&mut ui, &core), [4]);
        let on_disk = file();

        // Unsaved edits move what is shown, not what is saved (no writes).
        ui.scripts
            .get_mut(path)
            .unwrap()
            .text
            .insert_str(0, "// one\n// two\n");
        assert_eq!(shown(&mut ui, &core), [6]);
        assert_eq!(saved(&core), [4]);
        assert_eq!(file(), on_disk);

        // A breakpoint toggled in the dirty buffer maps onto the saved text.
        super::super::debugger::toggle(&mut core, &mut ui, path, 4);
        assert_eq!(shown(&mut ui, &core), [4, 6]);
        assert_eq!(saved(&core), [2, 4]);

        // Discarding the edits shows the saved positions again.
        ui.scripts.remove(path);
        open(&mut core, &mut ui, path);
        assert_eq!(shown(&mut ui, &core), [2, 4]);

        // Saving re-anchors the saved breakpoints on the buffer's positions.
        ui.scripts
            .get_mut(path)
            .unwrap()
            .text
            .insert_str(0, "// top\n");
        assert_eq!(shown(&mut ui, &core), [3, 5]);
        save(&mut core, &mut ui, path);
        assert_eq!(saved(&core), [3, 5]);
        assert_eq!(shown(&mut ui, &core), [3, 5]);

        // A change on disk moves them too.
        let doc = ui.scripts.get_mut(path).unwrap();
        doc.disk_mtime = Some(SystemTime::UNIX_EPOCH);
        let changed = format!("// external\n{}", doc.saved);
        std::fs::write(dir.path().join(path), changed).unwrap();
        sync_with_disk(&mut core, &mut ui);
        assert_eq!(saved(&core), [4, 6]);
        assert_eq!(shown(&mut ui, &core), [4, 6]);

        // Removing one elsewhere (Debug panel, RPC) shows up in the buffer.
        core.set_breakpoints(path, &[6]).unwrap();
        assert_eq!(shown(&mut ui, &core), [6]);

        // A breakpoint left on a line without code is shown as unverified.
        let doc = ui.scripts.get_mut(path).unwrap();
        assert!(!unverified(doc.code_lines.as_ref(), 6));
        doc.text = doc.text.replace("    let b = 2", "");
        refresh_doc(&core, path, doc);
        assert!(doc.breakpoints.contains(&6));
        assert!(unverified(doc.code_lines.as_ref(), 6));
        doc.text.push_str("nope(");
        refresh_doc(&core, path, doc);
        assert!(!unverified(doc.code_lines.as_ref(), 6), "unknown");
    }

    #[test]
    fn name_warnings_follow_scripts_other_programs_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        let path = "scripts/hunt.spk";
        core.write_script(
            path,
            "fn on_start() {\n    let b = world.find(\"Boss\")\n}\n",
            false,
        )
        .unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        let doc = ui.scripts.get_mut(path).unwrap();
        refresh_doc(&core, path, doc);
        let boss = |d: &ScriptDoc| d.diagnostics.iter().any(|d| d.message.contains("\"Boss\""));
        assert!(boss(doc), "{:?}", doc.diagnostics);
        // Another program writes the script that spawns the boss; the open
        // script is checked again without being edited.
        std::fs::write(
            dir.path().join("scripts/spawner.spk"),
            "fn on_start() {\n    world.spawn(\"Boss\")\n}\n",
        )
        .unwrap();
        assert!(core.watch_project_names());
        let doc = ui.scripts.get_mut(path).unwrap();
        refresh_doc(&core, path, doc);
        assert!(!boss(doc), "{:?}", doc.diagnostics);
        assert!(!doc.dirty());
    }

    #[test]
    fn disk_sync_reloads_clean_and_flags_dirty_docs() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
            .unwrap();
        core.write_script("scripts/b.spk", "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, "scripts/a.spk");
        open(&mut core, &mut ui, "scripts/b.spk");
        ui.scripts
            .get_mut("scripts/b.spk")
            .unwrap()
            .text
            .push_str("// mine\n");
        // Make sure the modification time changes.
        for d in ui.scripts.values_mut() {
            d.disk_mtime = Some(SystemTime::UNIX_EPOCH);
        }
        std::fs::write(dir.path().join("scripts/a.spk"), "// external a\n").unwrap();
        std::fs::write(dir.path().join("scripts/b.spk"), "// external b\n").unwrap();
        sync_with_disk(&mut core, &mut ui);
        assert_eq!(ui.scripts["scripts/a.spk"].text, "// external a\n");
        assert!(!ui.scripts["scripts/a.spk"].conflict);
        assert!(ui.scripts["scripts/b.spk"].conflict);
        assert!(ui.scripts["scripts/b.spk"].text.contains("// mine"));
        assert_eq!(dirty_scripts(&ui), vec!["scripts/b.spk".to_string()]);
    }

    /// Lena's report: after deleting a `match` arm and clicking elsewhere,
    /// the first Ctrl+Z only moved the caret back (egui records the caret
    /// with the text); and quick typing was one step with everything
    /// before it.
    #[test]
    fn every_ctrl_z_undoes_one_edit_group_and_changes_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/a.spk";
        let original = "fn f() {\n}\n";
        core.write_script(path, original, false).unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        let ctx = egui::Context::default();
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let mut t = 0.0;
        let mut frame = |events: Vec<egui::Event>, dt: f64, ui: &mut UiState| {
            t += dt;
            ctx.memory_mut(|m| m.request_focus(editor_id(path)));
            let input = egui::RawInput {
                events,
                time: Some(t),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |root| show(root, &mut core, ui, path));
            out.textures_delta.clear();
        };
        let place = |ctx: &egui::Context, a: usize, b: usize| {
            let mut st = egui::TextEdit::load_state(ctx, editor_id(path)).unwrap();
            st.cursor
                .set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
            st.store(ctx, editor_id(path));
        };
        let text = |ui: &UiState| ui.scripts[path].text.clone();
        frame(vec![], 0.1, &mut ui);
        place(&ctx, 8, 8);
        // Type two arms quickly (no pause between the edits).
        frame(vec![egui::Event::Text("\n".into())], 0.1, &mut ui);
        for c in ["A", " ", "=", ">", " ", "a"] {
            frame(vec![egui::Event::Text(c.into())], 0.1, &mut ui);
        }
        frame(vec![egui::Event::Text("\n".into())], 0.1, &mut ui);
        for c in ["B", " ", "=", ">", " ", "b"] {
            frame(vec![egui::Event::Text(c.into())], 0.1, &mut ui);
        }
        let typed = text(&ui);
        assert!(
            typed.contains("A => a") && typed.contains("B => b"),
            "{typed}"
        );
        // Pause, select the second arm and delete it, then click away and
        // pause again (egui records the clicked caret with the text).
        frame(vec![], 2.0, &mut ui);
        frame(vec![], 0.1, &mut ui);
        let b_at = typed.chars().collect::<String>().find("B => b").unwrap();
        place(&ctx, b_at, b_at + 6);
        frame(vec![], 0.1, &mut ui);
        frame(
            vec![key(egui::Key::Backspace, egui::Modifiers::NONE)],
            0.1,
            &mut ui,
        );
        let deleted = text(&ui);
        assert!(!deleted.contains("B => b"), "{deleted}");
        place(&ctx, 0, 0);
        frame(vec![], 0.1, &mut ui);
        frame(vec![], 2.0, &mut ui);
        frame(vec![], 0.1, &mut ui);
        // The first Ctrl+Z brings the arm back.
        frame(
            vec![key(egui::Key::Z, egui::Modifiers::COMMAND)],
            0.1,
            &mut ui,
        );
        assert_eq!(text(&ui), typed, "the deleted arm is back");
        // The next one undoes the second arm's typing only.
        frame(
            vec![key(egui::Key::Z, egui::Modifiers::COMMAND)],
            0.1,
            &mut ui,
        );
        let step = text(&ui);
        assert!(
            step.contains("A => a") && !step.contains("B => b"),
            "{step}"
        );
        // Undo all the way, then redo once: every step changes the text.
        let mut seen = vec![step.clone()];
        for _ in 0..10 {
            frame(
                vec![key(egui::Key::Z, egui::Modifiers::COMMAND)],
                0.1,
                &mut ui,
            );
            if text(&ui) == *seen.last().unwrap() {
                break;
            }
            seen.push(text(&ui));
        }
        assert_eq!(seen.last().unwrap(), original, "{seen:#?}");
        frame(
            vec![key(egui::Key::Y, egui::Modifiers::COMMAND)],
            0.1,
            &mut ui,
        );
        assert_ne!(text(&ui), original, "redo changes the text");
        assert_eq!(text(&ui), seen[seen.len() - 2]);
    }

    #[test]
    fn find_bar_replacements_are_single_undo_steps() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/a.spk";
        let original = "var hp = 1\nfn f() {\n    hp = hp + 2\n}\n";
        core.write_script(path, original, false).unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        let ctx = egui::Context::default();
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let mut frame = |events: Vec<egui::Event>, time: f64, ui: &mut UiState| {
            ctx.memory_mut(|m| m.request_focus(editor_id(path)));
            let input = egui::RawInput {
                events,
                time: Some(time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |root| show(root, &mut core, ui, path));
            out.textures_delta.clear();
        };
        frame(vec![], 0.0, &mut ui);
        frame(vec![], 0.1, &mut ui);
        // Replace one, then Replace All, as the find bar does them.
        let st = FindState {
            query: "hp".into(),
            replacement: "health".into(),
            ..Default::default()
        };
        let doc = ui.scripts.get_mut(path).unwrap();
        let (one, _) = find::replace_current(&doc.text, &st, (4, 6)).unwrap();
        record_undo_point(&ctx, editor_id(path), &doc.text);
        doc.text = one.clone();
        frame(vec![], 0.2, &mut ui);
        let doc = ui.scripts.get_mut(path).unwrap();
        let (all, n) = find::replace_every(&doc.text, &st);
        assert_eq!(n, 2);
        record_undo_point(&ctx, editor_id(path), &doc.text);
        doc.text = all.clone();
        frame(vec![], 0.3, &mut ui);
        let text = |ui: &UiState| ui.scripts[path].text.clone();
        assert_eq!(
            text(&ui),
            "var health = 1\nfn f() {\n    health = health + 2\n}\n"
        );
        // Each Ctrl+Z undoes exactly one replacement; redo brings it back.
        frame(
            vec![key(egui::Key::Z, egui::Modifiers::COMMAND)],
            0.4,
            &mut ui,
        );
        assert_eq!(text(&ui), one);
        frame(
            vec![key(egui::Key::Z, egui::Modifiers::COMMAND)],
            0.5,
            &mut ui,
        );
        assert_eq!(text(&ui), original);
        frame(
            vec![key(
                egui::Key::Z,
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            )],
            0.6,
            &mut ui,
        );
        assert_eq!(text(&ui), one);
    }
}

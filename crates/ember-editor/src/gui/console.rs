//! The console panel: engine and game log with level filters, search,
//! collapsing of repeated messages and clickable script locations.
//!
//! Collapse mode groups repeated messages within one play session,
//! including the same script error reported by many entities or with other
//! values each frame (see [`crate::core::group_entries_by_session`]): one
//! line with a count badge, expandable into the entities it came from. A
//! new Play starts new groups, so counts never add up across runs; **Clear
//! on Play** (on by default, like Unity's) empties the console instead.
//!
//! A line shows the first line of its message, cut to the panel width. The
//! whole text is one hover away (the tooltip), in the details pane under the
//! list (click a line; it is selectable and has Copy), or in every row at
//! once with **Wrap**. Rows carry ids derived from their group, not their
//! position, so a tooltip stays open while new output scrolls the list.

use std::collections::BTreeSet;

use egui::{Color32, RichText, Ui};
use ember_runtime::core::EntityId;
use ember_runtime::{LogEntry, LogLevel};

use super::icons;
use super::state::{ConsoleState, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::{EditorCore, LogGroup, group_entries_by_session};

/// Key of a console line: (level, source, grouping key).
pub type GroupKey = (LogLevel, String, String);

/// The key of a group (stable while the group grows).
pub fn group_key(g: &LogGroup) -> GroupKey {
    (g.level, g.source.clone(), g.key.clone())
}

/// The tooltip of a console line: the full message, and for a group how
/// often it happened.
pub fn hover_text(g: &LogGroup) -> String {
    let mut out = g.message.clone();
    if g.count > 1 {
        out.push_str(&format!("\n\n{} times", g.count));
        if g.varies {
            out.push_str(" with different values (the latest are shown)");
        }
        match g.entities.len() {
            0 | 1 => {}
            n => out.push_str(&format!(", from {n} entities")),
        }
    }
    out
}

/// One console row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// A message (or a group of identical messages): index into the lines.
    Line(usize),
    /// An entity of an expanded group.
    Entity(usize, EntityId),
}

/// A "sound started" line (`[audio] Playing …`), shown with the Sounds
/// toggle only. Audio warnings are not.
pub fn is_sound_line(e: &LogEntry) -> bool {
    e.level == LogLevel::Info && e.source == crate::core::SOUND_LOG_SOURCE
}

/// Does an entry pass the level toggles and the text filter (lowercase)?
pub fn passes(st: &ConsoleState, e: &LogEntry, filter: &str) -> bool {
    let shown = match e.level {
        LogLevel::Info if is_sound_line(e) => st.info && st.sounds,
        LogLevel::Info => st.info,
        LogLevel::Warn => st.warn,
        LogLevel::Error => st.error,
    };
    shown
        && (filter.is_empty()
            || e.message.to_lowercase().contains(filter)
            || e.source.to_lowercase().contains(filter))
}

/// The console lines for the visible entries: grouped in collapse mode,
/// one per entry otherwise.
pub fn console_lines<'a>(
    st: &ConsoleState,
    entries: impl IntoIterator<Item = &'a LogEntry>,
) -> Vec<LogGroup> {
    console_lines_by_session(st, entries, &[])
}

/// [`console_lines`] whose groups stay within one play session
/// (`session_starts`: see [`EditorCore::play_session_starts`]).
pub fn console_lines_by_session<'a>(
    st: &ConsoleState,
    entries: impl IntoIterator<Item = &'a LogEntry>,
    session_starts: &[u64],
) -> Vec<LogGroup> {
    let filter = st.filter.to_lowercase();
    let visible = entries.into_iter().filter(|e| passes(st, e, &filter));
    if st.collapse {
        group_entries_by_session(visible, session_starts)
    } else {
        visible
            .map(|e| LogGroup {
                level: e.level,
                source: e.source.clone(),
                message: e.message.clone(),
                varies: false,
                count: 1,
                entities: Vec::new(),
                first_seq: e.seq,
                last_seq: e.seq,
                key: format!("#{}", e.seq),
            })
            .collect()
    }
}

/// The rows to draw: every line, followed by its entities when the group
/// has several and is expanded.
pub fn rows(lines: &[LogGroup], expanded: &BTreeSet<GroupKey>) -> Vec<Row> {
    let mut out = Vec::with_capacity(lines.len());
    for (i, g) in lines.iter().enumerate() {
        out.push(Row::Line(i));
        if g.entities.len() > 1 && expanded.contains(&group_key(g)) {
            out.extend(g.entities.iter().map(|&e| Row::Entity(i, e)));
        }
    }
    out
}

/// A `path.spk:line:col` (or `path.spk:line`) location found in a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLocation {
    /// Project-relative script path.
    pub path: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column.
    pub col: usize,
}

/// Finds the first script location mentioned in a log message.
pub fn find_location(text: &str) -> Option<SourceLocation> {
    for (i, _) in text.match_indices(".spk:") {
        let start = text[..i]
            .rfind(|c: char| {
                c.is_whitespace() || c == '(' || c == '[' || c == '\'' || c == '`' || c == '"'
            })
            .map(|p| p + 1)
            .unwrap_or(0);
        let path = text[start..i + 4].trim_start_matches("./").to_string();
        let rest = &text[i + 5..];
        let line_digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let Ok(line) = line_digits.parse::<usize>() else {
            continue;
        };
        let after = &rest[line_digits.len()..];
        let col = after
            .strip_prefix(':')
            .map(|r| {
                r.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
            })
            .and_then(|d| d.parse::<usize>().ok())
            .unwrap_or(1);
        if !path.is_empty() && line > 0 {
            return Some(SourceLocation { path, line, col });
        }
    }
    // Messages whose *source* is the script path: "[scripts/a.spk] line 3: ..."
    None
}

/// Every script location in a message, one per line at most, in order and
/// without repeats (a runtime error and its stack trace).
pub fn find_locations(text: &str) -> Vec<SourceLocation> {
    let mut out: Vec<SourceLocation> = Vec::new();
    for line in text.lines() {
        if let Some(l) = find_location(line)
            && !out.contains(&l)
        {
            out.push(l);
        }
    }
    out
}

/// Short `file.spk:line` text for a location link.
fn link_text(l: &SourceLocation) -> String {
    format!(
        "{}:{}",
        l.path.rsplit('/').next().unwrap_or(&l.path),
        l.line
    )
}

fn level_color(level: LogLevel, ui: &Ui) -> Color32 {
    match level {
        LogLevel::Info => ui.visuals().text_color(),
        LogLevel::Warn => PALETTE.warning,
        LogLevel::Error => PALETTE.error,
    }
}

fn level_icon(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Info => icons::INFO,
        LogLevel::Warn => icons::WARNING,
        LogLevel::Error => icons::WARNING_CIRCLE,
    }
}

/// Draws the console.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    ui.console.seen_seq = core.log.last_seq();
    let (mut n_info, mut n_warn, mut n_err, mut n_sound) = (0usize, 0usize, 0usize, 0usize);
    for e in core.log.entries() {
        match e.level {
            LogLevel::Info if is_sound_line(e) => n_sound += 1,
            LogLevel::Info => n_info += 1,
            LogLevel::Warn => n_warn += 1,
            LogLevel::Error => n_err += 1,
        }
    }
    u.horizontal(|u| {
        if widgets::icon_button(u, icons::TRASH, "Clear the console").clicked() {
            core.log.clear();
        }
        u.separator();
        let toggle =
            |u: &mut Ui, on: &mut bool, icon: &str, n: usize, color: Color32, tip: &str| {
                let text = RichText::new(format!("{icon} {n}")).color(if *on {
                    color
                } else {
                    PALETTE.text_faint
                });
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
            &mut ui.console.info,
            icons::INFO,
            n_info,
            PALETTE.text,
            "Show messages",
        );
        toggle(
            u,
            &mut ui.console.warn,
            icons::WARNING,
            n_warn,
            PALETTE.warning,
            "Show warnings",
        );
        toggle(
            u,
            &mut ui.console.error,
            icons::WARNING_CIRCLE,
            n_err,
            PALETTE.error,
            "Show errors",
        );
        toggle(
            u,
            &mut ui.console.sounds,
            icons::SPEAKER_HIGH,
            n_sound,
            PALETTE.text,
            "Show a line for every sound the game plays (\"Playing sounds/coin.wav\"), to check that a sound started",
        );
        u.separator();
        u.checkbox(&mut ui.console.collapse, "Collapse")
            .on_hover_text("Show repeated messages once with a count");
        u.checkbox(&mut ui.console.wrap, "Wrap")
            .on_hover_text("Show every message in full, wrapped to the panel width");
        if u.checkbox(&mut ui.prefs.console_clear_on_play, "Clear on Play")
            .on_hover_text("Empty the console when Play starts (otherwise each run's messages are collapsed separately)")
            .changed()
        {
            ui.prefs_save_now = true;
        }
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            u.set_max_width(260.0);
            widgets::search_field(u, &mut ui.console.filter, "Filter");
        });
    });
    u.separator();

    let lines = console_lines_by_session(
        &ui.console,
        core.log.entries(),
        core.play_session_starts(),
    );
    // Forget expanded groups that no longer exist (log cleared).
    if !ui.console.expanded.is_empty() {
        let keys: BTreeSet<GroupKey> = lines.iter().map(group_key).collect();
        ui.console.expanded.retain(|k| keys.contains(k));
    }
    let selected = ui
        .console
        .selected
        .as_ref()
        .and_then(|k| lines.iter().position(|g| group_key(g) == *k));
    if selected.is_none() {
        ui.console.selected = None;
    }
    let rows = rows(&lines, &ui.console.expanded);
    if lines.is_empty() {
        widgets::empty_state(
            u,
            icons::TERMINAL_WINDOW,
            if core.log.entries().next().is_none() {
                "No messages yet"
            } else {
                "No messages match the filters"
            },
            "Engine messages, script output (print) and errors appear here.",
        );
        return;
    }
    let mut open: Option<SourceLocation> = None;
    let mut toggle: Option<GroupKey> = None;
    let mut select: Option<EntityId> = None;
    let world = core.active_world();
    let row_h = 20.0;
    let (list_h, details_h) = if selected.is_some() {
        split_heights(u.available_height(), row_h)
    } else {
        (u.available_height(), 0.0)
    };
    let scroll = egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .max_height(list_h)
        // egui's default minimum (64 px) would push the details pane out of
        // a short console (a 1366×768 laptop).
        .min_scrolled_height(list_h.min(row_h))
        .stick_to_bottom(ui.console.follow)
        .id_salt("console_scroll");
    let wrap = ui.console.wrap;
    let mut click: Option<GroupKey> = None;
    let mut draw_rows = |u: &mut Ui, range: std::ops::Range<usize>| {
        for row in &rows[range] {
            let i = match *row {
                Row::Line(i) => i,
                Row::Entity(i, id) => {
                    entity_row(u, row_h, &lines[i], world, id, &mut select);
                    continue;
                }
            };
            let g = &lines[i];
            let (level, source, message, count) = (&g.level, &g.source, &g.message, &g.count);
            let color = level_color(*level, u);
            let first_line = message.lines().next().unwrap_or("");
            let multi = message.lines().nth(1).is_some();
            let loc = find_location(message).or_else(|| find_location(source));
            let all_locs = if multi {
                find_locations(message)
            } else {
                Vec::new()
            };
            let is_selected = selected == Some(i);
            u.push_id(group_key(g), |u| {
                u.horizontal(|u| {
                    u.set_min_height(row_h);
                    if is_selected {
                        u.painter().rect_filled(
                            u.max_rect().expand2(egui::vec2(4.0, 1.0)),
                            2.0,
                            PALETTE.accent_bg.gamma_multiply(0.6),
                        );
                    }
                    if g.entities.len() > 1 {
                        let open = ui.console.expanded.contains(&group_key(g));
                        let caret = if open {
                            icons::CARET_DOWN
                        } else {
                            icons::CARET_RIGHT
                        };
                        if u.add(egui::Button::new(caret).frame_when_inactive(false).small())
                            .on_hover_text(if open {
                                "Hide the entities"
                            } else {
                                "Show the entities that reported this"
                            })
                            .clicked()
                        {
                            toggle = Some(group_key(g));
                        }
                    }
                    u.label(RichText::new(level_icon(*level)).color(color));
                    if *count > 1 {
                        widgets::chip(u, &count.to_string(), PALETTE.text_faint);
                    }
                    match g.entities.as_slice() {
                        [] => {}
                        [id] => {
                            let name = entity_label(world, *id);
                            if u.link(RichText::new(name).small())
                                .on_hover_text("Select")
                                .clicked()
                            {
                                select = Some(*id);
                            }
                        }
                        many => {
                            let n = many.len();
                            if u.add(
                                egui::Button::new(
                                    RichText::new(format!("{n} entities"))
                                        .small()
                                        .color(PALETTE.accent),
                                )
                                .frame_when_inactive(false),
                            )
                            .clicked()
                            {
                                toggle = Some(group_key(g));
                            }
                        }
                    }
                    u.label(
                        RichText::new(format!("[{source}]"))
                            .color(PALETTE.text_faint)
                            .monospace(),
                    );
                    if let Some(l) = &loc
                        && u.link(RichText::new(link_text(l)).monospace())
                            .on_hover_text(format!("Open {}:{}:{}", l.path, l.line, l.col))
                            .clicked()
                    {
                        open = Some(l.clone());
                    }
                    let label = if wrap {
                        egui::Label::new(RichText::new(message.as_str()).color(color).monospace())
                            .wrap()
                    } else {
                        egui::Label::new(RichText::new(first_line).color(color).monospace())
                            .truncate()
                    };
                    let mut resp = u.add(label.sense(egui::Sense::click())).on_hover_ui(|u| {
                        u.set_max_width(640.0);
                        u.label(RichText::new(hover_text(g)).monospace());
                    });
                    if loc.is_some() {
                        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        // Selects the line for the details pane and opens the
                        // script at the line it names.
                        click = Some(group_key(g));
                        if let Some(l) = &loc {
                            open = Some(l.clone());
                        }
                    }
                    resp.context_menu(|m| {
                        if m.button(format!("{}  Copy message", icons::COPY)).clicked() {
                            m.ctx().copy_text(message.clone());
                            m.close();
                        }
                        if let Some(l) = &loc
                            && m.button(format!("{}  Open {}:{}", icons::FILE_CODE, l.path, l.line))
                                .clicked()
                        {
                            open = Some(l.clone());
                            m.close();
                        }
                        // The rest of a stack trace.
                        for l in all_locs.iter().filter(|l| Some(*l) != loc.as_ref()) {
                            if m.button(format!("{}  Open {}:{}", icons::FILE_CODE, l.path, l.line))
                                .clicked()
                            {
                                open = Some(l.clone());
                                m.close();
                            }
                        }
                        if m.button(format!("{}  Show details", icons::INFO)).clicked() {
                            click = Some(group_key(g));
                            m.close();
                        }
                    });
                })
            });
        }
    };
    // Wrapped rows have different heights: drawn in full (the log is
    // bounded); otherwise only the visible rows are laid out.
    let out = if wrap {
        scroll.show(u, |u| draw_rows(u, 0..rows.len()))
    } else {
        scroll.show_rows(u, row_h, rows.len(), draw_rows)
    };
    // Following stops when the user scrolls up and resumes at the bottom.
    let max = (out.content_size.y - out.inner_rect.height()).max(0.0);
    ui.console.follow = out.state.clamped_offset().y >= max - 4.0;
    if let Some(k) = toggle
        && !ui.console.expanded.remove(&k)
    {
        ui.console.expanded.insert(k);
    }
    if let Some(k) = click {
        ui.console.selected = Some(k);
    }
    if let Some(g) = selected.and_then(|i| lines.get(i)) {
        match details(u, g, details_h) {
            DetailsAction::None => {}
            DetailsAction::Close => ui.console.selected = None,
            DetailsAction::Open(l) => open = Some(l),
        }
    }
    if let Some(id) = select {
        if core.active_world().contains(id) {
            core.selection.set(Some(id));
            super::hierarchy::reveal(core.active_world(), ui, id);
        } else {
            ui.status(format!("Entity {id} no longer exists"));
        }
    }
    if let Some(l) = open {
        super::external_editor::open_script(core, ui, &l.path, Some((l.line, l.col)));
    }
}

enum DetailsAction {
    None,
    Close,
    Open(SourceLocation),
}

/// Smallest height of the details pane: its header and about two lines of
/// the message.
pub const DETAILS_MIN_HEIGHT: f32 = 76.0;

/// How a console of height `avail` is split between the list and the
/// details pane: the details get half (at least [`DETAILS_MIN_HEIGHT`],
/// at most 260 px), the list keeps one row when it can, and in a console
/// too short for both the details win (the user asked for them).
pub fn split_heights(avail: f32, row_h: f32) -> (f32, f32) {
    let avail = avail.max(0.0);
    let want = (avail * 0.5).clamp(DETAILS_MIN_HEIGHT, 260.0);
    let details = want.min(avail - row_h).max(DETAILS_MIN_HEIGHT.min(avail));
    ((avail - details).max(0.0), details)
}

/// The details pane under the list: the selected line's full message
/// (selectable, scrollable), how often it happened, Copy, and links to
/// every script location in it.
fn details(u: &mut Ui, g: &LogGroup, height: f32) -> DetailsAction {
    let mut action = DetailsAction::None;
    u.separator();
    u.horizontal(|u| {
        u.label(RichText::new(level_icon(g.level)).color(level_color(g.level, u)));
        u.label(
            RichText::new(format!("[{}]", g.source))
                .color(PALETTE.text_faint)
                .monospace(),
        );
        if g.count > 1 {
            let note = if g.varies {
                format!("{} times, values vary (latest shown)", g.count)
            } else {
                format!("{} times", g.count)
            };
            u.label(RichText::new(note).small().color(PALETTE.text_faint));
        }
        for l in find_locations(&g.message) {
            if u.link(RichText::new(link_text(&l)).monospace())
                .on_hover_text(format!("Open {}:{}:{}", l.path, l.line, l.col))
                .clicked()
            {
                action = DetailsAction::Open(l);
            }
        }
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            if widgets::icon_button(u, icons::X, "Close the details").clicked() {
                action = DetailsAction::Close;
            }
            if widgets::icon_button(u, icons::COPY, "Copy the message").clicked() {
                u.ctx().copy_text(g.message.clone());
            }
        });
    });
    // Whatever the header left of the pane's share (the list above took
    // the rest), and never less than two lines.
    let body = u.available_height().min(height).max(36.0);
    egui::ScrollArea::vertical()
        .id_salt("console_details")
        .max_height(body)
        .min_scrolled_height(body)
        .auto_shrink([false, true])
        .show(u, |u| {
            u.add(
                egui::Label::new(
                    RichText::new(g.message.as_str())
                        .monospace()
                        .color(level_color(g.level, u)),
                )
                .wrap()
                .selectable(true),
            );
        });
    action
}

/// "Name #12", or "#12 (deleted)" for entities that are gone.
fn entity_label(world: &ember_runtime::core::World, id: EntityId) -> String {
    if world.contains(id) {
        format!("{} {id}", world.name(id))
    } else {
        format!("{id} (deleted)")
    }
}

/// An entity of an expanded group: indented, click selects it.
fn entity_row(
    u: &mut Ui,
    row_h: f32,
    g: &LogGroup,
    world: &ember_runtime::core::World,
    id: EntityId,
    select: &mut Option<EntityId>,
) {
    u.horizontal(|u| {
        u.set_min_height(row_h);
        u.add_space(28.0);
        let alive = world.contains(id);
        let icon = if alive {
            super::hierarchy::entity_icon(world, id)
        } else {
            icons::X
        };
        let text = RichText::new(format!("{icon}  {}", entity_label(world, id)))
            .color(if alive {
                level_color(g.level, u)
            } else {
                PALETTE.text_faint
            })
            .monospace();
        let resp = u
            .add(egui::Label::new(text).sense(egui::Sense::click()))
            .on_hover_text("Select this entity");
        if resp.clicked() {
            *select = Some(id);
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_details_pane_keeps_room_for_the_message() {
        let row = 20.0;
        // A 1366×768 laptop's console: about 110 px under the toolbar.
        for avail in [60.0, 90.0, 110.0, 160.0, 400.0, 1000.0] {
            let (list, details) = split_heights(avail, row);
            assert!((list + details - avail).abs() < 0.01, "{avail}");
            assert!(
                details >= DETAILS_MIN_HEIGHT.min(avail),
                "{avail}: {details}"
            );
            assert!(details <= 260.0);
            if avail >= DETAILS_MIN_HEIGHT + row {
                assert!(list >= row, "{avail}: the selected row's list keeps a row");
            }
        }
    }

    use super::*;

    fn entry(seq: u64, level: LogLevel, source: &str, message: &str) -> LogEntry {
        LogEntry {
            seq,
            level,
            source: source.into(),
            message: message.into(),
        }
    }

    #[test]
    fn identical_errors_from_entities_collapse_and_expand() {
        let log = [
            entry(1, LogLevel::Error, "scripts/e.spk", "entity #3: boom"),
            entry(2, LogLevel::Info, "game", "hello"),
            entry(3, LogLevel::Error, "scripts/e.spk", "entity #7: boom"),
            entry(4, LogLevel::Error, "scripts/e.spk", "entity #5: boom"),
            entry(5, LogLevel::Info, "game", "hello"),
        ];
        let mut st = ConsoleState::default();
        let lines = console_lines(&st, &log);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].count, 3);
        assert_eq!(lines[0].message, "boom");
        assert_eq!(
            lines[0].entities,
            vec![EntityId(3), EntityId(5), EntityId(7)]
        );
        assert_eq!(lines[1].count, 2);
        // Collapsed: one row per group; expanded: the entities follow.
        assert_eq!(rows(&lines, &st.expanded), vec![Row::Line(0), Row::Line(1)]);
        st.expanded.insert(group_key(&lines[0]));
        assert_eq!(
            rows(&lines, &st.expanded),
            vec![
                Row::Line(0),
                Row::Entity(0, EntityId(3)),
                Row::Entity(0, EntityId(5)),
                Row::Entity(0, EntityId(7)),
                Row::Line(1),
            ]
        );
        // Sound lines need the Sounds toggle; audio warnings do not.
        let sounds = [
            entry(
                90,
                LogLevel::Info,
                crate::core::SOUND_LOG_SOURCE,
                "Playing sounds/coin.wav",
            ),
            entry(
                91,
                LogLevel::Warn,
                crate::core::SOUND_LOG_SOURCE,
                "cannot play x.wav",
            ),
        ];
        let shown = |st: &ConsoleState| sounds.iter().filter(|e| passes(st, e, "")).count();
        assert_eq!(shown(&st), 1, "only the warning by default");
        st.sounds = true;
        assert_eq!(shown(&st), 2);
        st.sounds = false;
        // Filters apply before grouping.
        st.info = false;
        assert_eq!(console_lines(&st, &log).len(), 1);
        st.info = true;
        st.filter = "HELLO".into();
        let lines = console_lines(&st, &log);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].message, "hello");
        // Without collapse every entry is its own line, prefix kept.
        st.filter.clear();
        st.collapse = false;
        let lines = console_lines(&st, &log);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0].message, "entity #3: boom");
        assert!(rows(&lines, &st.expanded).len() == 5);
        // A group that repeats moves to the bottom, where new output is.
        st.collapse = true;
        let mut log = log.to_vec();
        log.push(entry(
            6,
            LogLevel::Error,
            "scripts/e.spk",
            "entity #9: boom",
        ));
        let lines = console_lines(&st, &log);
        let order: Vec<(&str, usize)> = lines
            .iter()
            .map(|g| (g.message.as_str(), g.count))
            .collect();
        assert_eq!(order, vec![("hello", 2), ("boom", 4)]);
    }

    #[test]
    fn collapse_counts_each_play_session_on_its_own() {
        // Play started at 1 and again at 4: the same error in both runs
        // is two lines, each with its own count.
        let log = [
            entry(1, LogLevel::Info, "editor", "play mode started"),
            entry(2, LogLevel::Error, "scripts/e.spk", "entity #3: boom"),
            entry(3, LogLevel::Error, "scripts/e.spk", "entity #3: boom"),
            entry(4, LogLevel::Info, "editor", "play mode started"),
            entry(5, LogLevel::Error, "scripts/e.spk", "entity #3: boom"),
        ];
        let st = ConsoleState::default();
        let lines = console_lines_by_session(&st, &log, &[1, 4]);
        let counts: Vec<(&str, usize)> = lines
            .iter()
            .map(|g| (g.message.as_str(), g.count))
            .collect();
        assert_eq!(
            counts,
            vec![
                ("play mode started", 1),
                ("boom", 2),
                ("play mode started", 1),
                ("boom", 1)
            ]
        );
        assert_ne!(group_key(&lines[1]), group_key(&lines[3]));
        // Without sessions (edit mode only) everything groups as before.
        assert_eq!(console_lines(&st, &log).len(), 2);
        // The console starts empty for each run unless the user opts out.
        assert!(crate::gui::state::Prefs::default().console_clear_on_play);
    }

    #[test]
    fn groups_keep_their_key_and_tooltips_say_everything() {
        let msg = |i: u32| {
            format!(
                "entity #{}: runtime error: index {i} out of bounds at scripts/p.spk:11:9",
                i % 3
            )
        };
        let log: Vec<LogEntry> = (0..30)
            .map(|i| entry(u64::from(i) + 1, LogLevel::Error, "scripts/p.spk", &msg(i)))
            .collect();
        let st = ConsoleState::default();
        let lines = console_lines(&st, &log[..5]);
        let key = group_key(&lines[0]);
        let lines = console_lines(&st, &log);
        assert_eq!(lines.len(), 1, "one problem, one line");
        assert_eq!(group_key(&lines[0]), key, "expansion survives new values");
        let tip = hover_text(&lines[0]);
        assert!(tip.starts_with(&lines[0].message), "{tip}");
        assert!(tip.contains("30 times with different values"), "{tip}");
        assert!(tip.contains("from 3 entities"), "{tip}");
        // A single message's tooltip is the message.
        let one = console_lines(&st, &log[..1]);
        assert_eq!(hover_text(&one[0]), one[0].message);
    }

    #[test]
    fn finds_locations_in_messages() {
        assert_eq!(
            find_location("error at scripts/player.spk:12:5: unknown property"),
            Some(SourceLocation {
                path: "scripts/player.spk".into(),
                line: 12,
                col: 5
            })
        );
        assert_eq!(
            find_location("  --> scripts/a.spk:3").map(|l| (l.path, l.line, l.col)),
            Some(("scripts/a.spk".into(), 3, 1))
        );
        assert_eq!(find_location("no location here"), None);
        assert_eq!(find_location("scripts/a.spk:x"), None);
        assert_eq!(
            find_location("(`scripts/b c.spk:7:2`)").map(|l| l.line),
            Some(7)
        );
    }

    #[test]
    fn finds_every_location_of_a_stack_trace() {
        let msg = "entity 3: runtime error: index 2 out of range at scripts/u.spk:4:9\n    at util.get (scripts/u.spk:4:9)\n    at on_update (scripts/p.spk:12:5)";
        let locs = find_locations(msg);
        assert_eq!(
            locs.iter()
                .map(|l| (l.path.as_str(), l.line))
                .collect::<Vec<_>>(),
            [("scripts/u.spk", 4), ("scripts/p.spk", 12)]
        );
        assert_eq!(link_text(&locs[1]), "p.spk:12");
        // The debugger's pause message links to the paused line.
        let l =
            find_location("paused (breakpoint) at scripts/p.spk:9:5 in entity 1 (Player)").unwrap();
        assert_eq!((l.path.as_str(), l.line, l.col), ("scripts/p.spk", 9, 5));
        assert!(find_locations("nothing").is_empty());
    }
}

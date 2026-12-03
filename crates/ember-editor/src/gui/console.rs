//! The console panel: engine and game log with level filters, search,
//! collapsing of repeated messages and clickable script locations.

use egui::{Color32, RichText, Ui};
use ember_runtime::LogLevel;

use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;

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
    let (mut n_info, mut n_warn, mut n_err) = (0usize, 0usize, 0usize);
    for e in core.log.entries() {
        match e.level {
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
        u.separator();
        u.checkbox(&mut ui.console.collapse, "Collapse")
            .on_hover_text("Show repeated messages once with a count");
        u.checkbox(&mut ui.prefs.clear_console_on_play, "Clear on play");
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            u.set_max_width(260.0);
            widgets::search_field(u, &mut ui.console.filter, "Filter");
        });
    });
    u.separator();

    let filter = ui.console.filter.to_lowercase();
    // Collect visible entries (collapsed into runs of identical messages).
    let mut lines: Vec<(LogLevel, String, String, usize)> = Vec::new();
    for e in core.log.entries() {
        let shown = match e.level {
            LogLevel::Info => ui.console.info,
            LogLevel::Warn => ui.console.warn,
            LogLevel::Error => ui.console.error,
        };
        if !shown {
            continue;
        }
        if !filter.is_empty()
            && !e.message.to_lowercase().contains(&filter)
            && !e.source.to_lowercase().contains(&filter)
        {
            continue;
        }
        if ui.console.collapse
            && let Some(last) = lines.last_mut()
            && last.0 == e.level
            && last.1 == e.source
            && last.2 == e.message
        {
            last.3 += 1;
            continue;
        }
        lines.push((e.level, e.source.clone(), e.message.clone(), 1));
    }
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
    let row_h = 20.0;
    let scroll = egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .stick_to_bottom(ui.console.follow)
        .id_salt("console_scroll");
    let out = scroll.show_rows(u, row_h, lines.len(), |u, range| {
        for i in range {
            let (level, source, message, count) = &lines[i];
            let color = level_color(*level, u);
            let first_line = message.lines().next().unwrap_or("");
            let multi = message.lines().nth(1).is_some();
            let loc = find_location(message).or_else(|| find_location(source));
            let all_locs = if multi {
                find_locations(message)
            } else {
                Vec::new()
            };
            u.horizontal(|u| {
                u.set_min_height(row_h);
                u.label(RichText::new(level_icon(*level)).color(color));
                if *count > 1 {
                    widgets::chip(u, &count.to_string(), PALETTE.text_faint);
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
                let text = RichText::new(first_line).color(color).monospace();
                let resp = u.add(
                    egui::Label::new(text)
                        .truncate()
                        .sense(egui::Sense::click()),
                );
                let mut resp = if multi {
                    resp.on_hover_ui(|u| {
                        u.label(RichText::new(message.as_str()).monospace());
                    })
                } else {
                    resp.on_hover_text(message.as_str())
                };
                if let Some(l) = &loc {
                    resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.clicked() {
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
                });
            });
        }
    });
    // Following stops when the user scrolls up and resumes at the bottom.
    let max = (out.content_size.y - out.inner_rect.height()).max(0.0);
    ui.console.follow = out.state.clamped_offset().y >= max - 4.0;
    if let Some(l) = open {
        super::script_editor::open_at(core, ui, &l.path, Some((l.line, l.col)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

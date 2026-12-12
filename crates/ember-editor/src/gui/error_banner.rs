//! The runtime error banner over the scene view while playing.
//!
//! A script error stops the rest of the hook it happened in, every frame it
//! happens: a HUD drawn after the failing line simply disappears. The
//! console reports a repeating error once (flood control), as one red line
//! among many, so the cause was easy to miss. Like Unity's and Godot's
//! error indicators, the banner keeps the problem in view: the latest
//! error's message, where it happened (click to open the script there),
//! which hook it cut short and how many errors the game has raised. Closing
//! it hides it until the next error.

use egui::{Color32, CornerRadius, Rect, RichText, Stroke};
use ember_runtime::{ScriptErrorInfo, ScriptErrorSummary};

use super::icons;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use crate::core::EditorCore;

/// What the banner says (see [`banner`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Banner {
    /// "3 runtime errors" (every occurrence, flood control included).
    pub count: String,
    /// The latest error's message.
    pub message: String,
    /// `file.spk:29 in on_update`: the link to the faulting line.
    pub location: String,
    /// What the error means for the hook it cut short.
    pub consequence: String,
    /// Script path, 1-based line and column to open.
    pub open: (String, u32, u32),
}

/// The banner for `summary`, or `None` when there is nothing new to show:
/// no error yet, or none since the user closed the banner at `dismissed`
/// errors.
pub fn banner(summary: &ScriptErrorSummary, dismissed: u64) -> Option<Banner> {
    let e: &ScriptErrorInfo = summary.latest.as_ref()?;
    if summary.count <= dismissed {
        return None;
    }
    let file = e.path.rsplit('/').next().unwrap_or(&e.path);
    let location = if e.hook.is_empty() {
        format!("{file}:{}", e.line)
    } else {
        format!("{file}:{} in {}", e.line, e.hook)
    };
    let consequence = if e.hook.is_empty() {
        String::new()
    } else {
        ember_runtime::cut_short_note(&e.hook)
    };
    let count = match summary.count {
        1 => "1 runtime error".to_string(),
        n => format!("{n} runtime errors"),
    };
    Some(Banner {
        count,
        message: e.message.clone(),
        location,
        consequence,
        open: (e.path.clone(), e.line, e.col),
    })
}

/// Shows the banner along the top of the scene view (`rect`) while
/// playing; outside play mode it forgets a closed banner, so the next
/// game starts fresh.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    let Some(summary) = core.play_errors() else {
        ui.error_banner_dismissed = 0;
        return;
    };
    let Some(b) = banner(summary, ui.error_banner_dismissed) else {
        return;
    };
    let count = summary.count;
    let width = (rect.width() - 24.0).clamp(160.0, 720.0);
    let mut open = false;
    let mut console = false;
    let mut close = false;
    egui::Area::new(egui::Id::unique("runtime_error_banner"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::pos2(rect.center().x - width / 2.0, rect.min.y + 40.0))
        .show(ctx, |a| {
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(0x3a, 0x14, 0x16, 238))
                .stroke(Stroke::new(1.0, PALETTE.error))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(a, |a| {
                    a.set_width(width - 20.0);
                    a.horizontal(|a| {
                        a.label(
                            RichText::new(format!("{} {}", icons::WARNING_CIRCLE, b.count))
                                .color(PALETTE.error)
                                .strong(),
                        );
                        a.with_layout(egui::Layout::right_to_left(egui::Align::Center), |a| {
                            if a.small_button(icons::X)
                                .on_hover_text("Hide until the next error")
                                .clicked()
                            {
                                close = true;
                            }
                            if a.small_button("Console")
                                .on_hover_text("Show the console")
                                .clicked()
                            {
                                console = true;
                            }
                            if a.link(RichText::new(&b.location).color(PALETTE.accent))
                                .on_hover_text("Open the script at this line")
                                .clicked()
                            {
                                open = true;
                            }
                        });
                    });
                    a.add(egui::Label::new(RichText::new(&b.message).color(Color32::WHITE)).wrap());
                    if !b.consequence.is_empty() {
                        a.label(
                            RichText::new(&b.consequence)
                                .color(PALETTE.text_faint)
                                .small(),
                        );
                    }
                });
        });
    if open {
        let (path, line, col) = b.open;
        super::external_editor::open_script(
            core,
            ui,
            &path,
            Some((line as usize, col.max(1) as usize)),
        );
    }
    if console {
        ui.focus_tab(Tab::Console);
    }
    if close {
        ui.error_banner_dismissed = count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::EntityId;

    fn summary(count: u64, hook: &str) -> ScriptErrorSummary {
        ScriptErrorSummary {
            count,
            latest: Some(ScriptErrorInfo {
                entity: EntityId(4),
                path: "scripts/inventory.spk".into(),
                line: 29,
                col: 8,
                message: "unknown input action `quiksave`".into(),
                hook: hook.into(),
                frame: 12,
            }),
        }
    }

    #[test]
    fn the_banner_names_the_line_the_hook_and_the_count() {
        let b = banner(&summary(152, "on_update"), 0).unwrap();
        assert_eq!(b.count, "152 runtime errors");
        assert_eq!(b.location, "inventory.spk:29 in on_update");
        assert!(b.consequence.contains("rest of `on_update` was skipped"));
        assert_eq!(b.open, ("scripts/inventory.spk".into(), 29, 8));
        assert_eq!(banner(&summary(1, ""), 0).unwrap().count, "1 runtime error");
    }

    #[test]
    fn a_closed_banner_returns_with_the_next_error() {
        assert!(banner(&ScriptErrorSummary::default(), 0).is_none());
        assert!(banner(&summary(5, "on_update"), 5).is_none());
        assert!(banner(&summary(6, "on_update"), 5).is_some());
    }
}

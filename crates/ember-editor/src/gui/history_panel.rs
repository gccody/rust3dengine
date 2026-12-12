//! The Undo History panel (**Edit → Undo History**): every step of the
//! scene's undo history by name, oldest at the top, the current state
//! highlighted and the steps that can be redone dimmed below it. A click on
//! a step undoes or redoes everything up to it in one go (Photoshop's and
//! Unity's history lists); the top row, "Opened", goes back to before the
//! oldest step the history remembers.
//!
//! The state the scene file was last saved in carries a **saved** tag, so
//! undoing past it (which leaves the scene different from its file) is
//! visible before and after it happens.
//!
//! The steps are named by `history::describe_edit` ("Set Door › Script ›
//! Swing degrees"), so the list reads as what was done. The work is
//! [`EditorCore::jump_history`], shared with the `history.jump` RPC method;
//! this module only presents it.

use egui::{RichText, Ui};

use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use crate::core::{EditorCore, HistorySteps};

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// What it shows.
    pub label: String,
    /// The number of done steps clicking it leaves.
    pub done: usize,
    /// It is the current state.
    pub current: bool,
    /// It can be redone (shown dimmed).
    pub undone: bool,
    /// The scene file holds this state (the save point).
    pub saved: bool,
}

/// The rows for `steps`: "Opened" (no step done), the done steps, then the
/// steps that can be redone.
pub fn rows(steps: &HistorySteps) -> Vec<Row> {
    let done = steps.done.len();
    let mut out = vec![Row {
        label: "Opened".to_string(),
        done: 0,
        current: done == 0,
        undone: false,
        saved: steps.saved == Some(0),
    }];
    for (i, l) in steps.done.iter().enumerate() {
        out.push(Row {
            label: l.clone(),
            done: i + 1,
            current: i + 1 == done,
            undone: false,
            saved: steps.saved == Some(i + 1),
        });
    }
    for (i, l) in steps.undone.iter().enumerate() {
        out.push(Row {
            label: l.clone(),
            done: done + i + 1,
            current: false,
            undone: true,
            saved: steps.saved == Some(done + i + 1),
        });
    }
    out
}

/// Draws the panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let steps = core.history_steps();
    let playing = core.is_playing();
    u.horizontal(|u| {
        // In line with the rows' icons below.
        u.add_space(6.0);
        u.label(
            RichText::new(format!(
                "{} done · {} to redo",
                steps.done.len(),
                steps.undone.len()
            ))
            .small()
            .color(PALETTE.text_dim),
        );
    });
    if playing {
        u.horizontal(|u| {
            u.add_space(6.0);
            u.label(
                RichText::new("Stop the game to go back in the history.")
                    .small()
                    .color(PALETTE.warning),
            );
        });
    }
    u.separator();
    let mut jump = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(u, |u| {
            for row in rows(&steps) {
                let icon = if row.done == 0 {
                    icons::FOLDER_OPEN
                } else if row.undone {
                    icons::ARROW_U_UP_RIGHT
                } else {
                    icons::CHECK
                };
                let saved_tag = if row.saved {
                    format!("   {} saved", icons::FLOPPY_DISK)
                } else {
                    String::new()
                };
                let mut text = RichText::new(format!("{icon}  {}{saved_tag}", row.label));
                if row.undone {
                    text = text.color(PALETTE.text_dim).italics();
                }
                if row.current {
                    text = text.strong();
                }
                let resp = u
                    .add_enabled(
                        !playing,
                        egui::Button::selectable(row.current, text)
                            .truncate()
                            .min_size(egui::vec2(u.available_width(), 0.0)),
                    )
                    .on_hover_text(if row.current && row.saved {
                        format!("{} (the current state, as saved)", row.label)
                    } else if row.current {
                        format!("{} (the current state)", row.label)
                    } else if row.undone {
                        format!("{}: click to redo up to here", row.label)
                    } else {
                        format!("{}: click to go back to right after it", row.label)
                    });
                if resp.clicked() && !row.current {
                    jump = Some(row.done);
                }
            }
        });
    if let Some(done) = jump {
        let r = core.jump_history(done);
        ui.report(r, |steps| match steps.len() {
            0 => String::new(),
            1 => format!("History: {}", steps[0]),
            n => format!("History: {n} steps"),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_list_the_start_the_done_steps_and_what_can_be_redone() {
        let steps = HistorySteps {
            done: vec!["Create Wall".into(), "Move".into()],
            undone: vec!["Delete Wall".into()],
            saved: Some(1),
        };
        let r = rows(&steps);
        let saved: Vec<bool> = r.iter().map(|r| r.saved).collect();
        assert_eq!(
            saved,
            [false, true, false, false],
            "saved after Create Wall"
        );
        let labels: Vec<&str> = r.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Opened", "Create Wall", "Move", "Delete Wall"]);
        let done: Vec<usize> = r.iter().map(|r| r.done).collect();
        assert_eq!(done, [0, 1, 2, 3]);
        assert!(r[2].current && !r[1].current);
        assert!(r[3].undone && !r[2].undone);
        assert!(rows(&HistorySteps::default())[0].current);
    }

    #[test]
    fn clicking_a_step_goes_back_to_it_and_forward_again() {
        use super::super::harness::Harness;
        use super::super::state::Tab;
        let mut h = Harness::with_screen(egui::vec2(1366.0, 768.0));
        h.core.create_entity("Wall", None, None).unwrap();
        h.core.create_entity("Ramp", None, None).unwrap();
        let ctx = h.ctx.clone();
        super::super::commands::run(
            super::super::commands::Command::ShowHistory,
            &ctx,
            &mut h.core,
            &mut h.ui,
        );
        h.idle();
        h.idle();
        assert!(h.ui.has_tab(&Tab::History));
        let panel = h.panel(&Tab::History);
        let wall = h
            .texts()
            .iter()
            .find(|(t, r)| t.contains("Create Wall") && panel.contains(r.center()))
            .map(|(_, r)| *r)
            .expect("the step");
        h.click(wall.center());
        h.idle();
        assert!(h.core.world.find_by_name("Ramp").is_none(), "undone");
        assert!(h.core.world.find_by_name("Wall").is_some());
        let ramp = h
            .texts()
            .iter()
            .find(|(t, r)| t.contains("Create Ramp") && panel.contains(r.center()))
            .map(|(_, r)| *r)
            .expect("still listed, to redo");
        h.click(ramp.center());
        h.idle();
        assert!(h.core.world.find_by_name("Ramp").is_some(), "redone");
    }
}

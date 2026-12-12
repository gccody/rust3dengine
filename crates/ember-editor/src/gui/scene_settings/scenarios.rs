//! Lighting Scenarios: the scene's named lightings ("Day", "Night"), switched with one
//! click (see [`ember_runtime::core::lighting_scenarios`]).
//!
//! The card lists the scenarios with the active one marked; clicking another switches
//! (the lighting so far stays with the scenario left). **New** duplicates the current
//! lighting under the typed name and makes it active, which is the whole workflow: light
//! the day, add "Day", add "Night", light the night. Each row's menu renames or removes a
//! scenario. Every operation is one undo step. While the game runs, switching acts on the
//! game (as a script's `env.set_lighting_scenario` does); the other operations wait for
//! Stop.

use egui::{RichText, Ui};

use super::super::icons;
use super::super::theme::PALETTE;
use super::super::widgets;
use super::section::{PanelAction, Section, SectionCtx};

/// What the card asks the panel to do (after drawing; one undo step each).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScenarioAction {
    /// Duplicate the current lighting as a new scenario and make it active.
    Add(String),
    /// Make a scenario active.
    Switch(String),
    /// Rename a scenario (from, to).
    Rename(String, String),
    /// Remove a scenario.
    Remove(String),
}

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let scenarios = &ctx.settings.lighting_scenarios;
    let active = scenarios.active_name().map(str::to_owned);
    let names: Vec<String> = scenarios.names().map(str::to_owned).collect();
    if names.is_empty() {
        widgets::hint(
            u,
            "Keep several lightings of this scene (day and night, before and after the alarm) over one layout: each scenario has its own sky, exposure, post effects, lights (on/off, colour, the sun's direction) and baked bounce light. Name the current lighting below to make it the first scenario.",
        );
    } else {
        widgets::hint(
            u,
            "The scene shows the active scenario: lighting edits belong to it. Click another to switch; its bakes go to files of its own.",
        );
    }
    for name in &names {
        let is_active = active.as_deref() == Some(name.as_str());
        u.horizontal(|u| {
            let icon = if is_active {
                icons::CHECK_CIRCLE
            } else {
                icons::CIRCLE
            };
            let text = RichText::new(format!("{icon}  {name}"));
            let text = if is_active {
                text.color(PALETTE.accent).strong()
            } else {
                text
            };
            let row = u
                .selectable_label(is_active, text)
                .on_hover_text(if is_active {
                    "The active scenario: the scene shows it, and lighting edits change it"
                } else {
                    "Switch to this scenario (the current lighting stays with the active one)"
                });
            if row.clicked() && !is_active {
                ctx.actions
                    .push(PanelAction::Scenario(ScenarioAction::Switch(name.clone())));
            }
            u.add_enabled_ui(!ctx.playing, |u| {
                u.menu_button(icons::DOTS_THREE, |m| {
                    let key = egui::Id::unique(("scenario_rename", name.as_str()));
                    let mut draft = m
                        .data_mut(|d| d.get_temp::<String>(key))
                        .unwrap_or_else(|| name.clone());
                    m.horizontal(|m| {
                        let field = m.add(
                            egui::TextEdit::singleline(&mut draft)
                                .desired_width(140.0)
                                .hint_text("New name"),
                        );
                        let enter =
                            field.lost_focus() && m.input(|i| i.key_pressed(egui::Key::Enter));
                        if (m.button("Rename").clicked() || enter) && draft.trim() != name.as_str()
                        {
                            ctx.actions
                                .push(PanelAction::Scenario(ScenarioAction::Rename(
                                    name.clone(),
                                    draft.clone(),
                                )));
                            m.close();
                        }
                    });
                    m.data_mut(|d| d.insert_temp(key, draft));
                    m.separator();
                    let removable = !is_active || names.len() == 1;
                    if m.add_enabled(
                        removable,
                        egui::Button::new(format!("{}  Remove", icons::TRASH)),
                    )
                    .on_disabled_hover_text(
                        "Switch to another scenario before removing the active one",
                    )
                    .on_hover_text(if is_active {
                        "Remove the last scenario: the scene keeps this lighting"
                    } else {
                        "Remove this scenario (its baked files stay on disk)"
                    })
                    .clicked()
                    {
                        ctx.actions
                            .push(PanelAction::Scenario(ScenarioAction::Remove(name.clone())));
                        m.close();
                    }
                })
                .response
                .on_hover_text("Rename or remove");
            });
        });
    }
    u.add_enabled_ui(!ctx.playing, |u| {
        // A labelled row, so the palette finds the card by "scenario" (and
        // flashes this row) like every other setting.
        widgets::row_with_tip(u, "New scenario", Some("Name a scenario made from the current lighting"), |u| {
            let key = egui::Id::unique("scenario_new_name");
            let mut draft = u
                .data_mut(|d| d.get_temp::<String>(key))
                .unwrap_or_default();
            let field = u.add(
                egui::TextEdit::singleline(&mut draft)
                    .desired_width((u.available_width() - 70.0).clamp(40.0, 160.0))
                    .hint_text(if names.is_empty() {
                        "Day"
                    } else {
                        "New scenario name"
                    }),
            );
            let enter = field.lost_focus() && u.input(|i| i.key_pressed(egui::Key::Enter));
            let tip = if names.is_empty() {
                "Record the current lighting as the first scenario"
            } else {
                "Duplicate the current lighting under this name and make it active, then change it"
            };
            if (widgets::icon_text_button(u, icons::PLUS, "Add")
                .on_hover_text(tip)
                .clicked()
                || enter)
                && !draft.trim().is_empty()
            {
                ctx.actions
                    .push(PanelAction::Scenario(ScenarioAction::Add(draft.clone())));
                draft.clear();
            }
            u.data_mut(|d| d.insert_temp(key, draft));
        });
    });
    false
}

/// The section.
pub const SECTION: Section = Section {
    id: "lighting_scenarios",
    title: "Lighting Scenarios",
    icon: icons::SUN_HORIZON,
    keywords: "lighting scenario scenarios day night time mood variant variants setup setups switch preset lighting scenario baking set sets",
    // The scenarios are not reset or pasted as raw values: every change goes through the
    // card's operations (which apply the lighting), so the card owns no setting.
    owns: &[],
    enabled: None,
    default_open: false,
    body,
};

//! The Connections panel: every signal connection of the project in one
//! list, like Godot's Signals dock overview or a search over UnityEvents.
//!
//! The inspector's Events section shows the connections of the selected
//! entity only, so a connection broken by a rename or a deleted entity was
//! found by clicking through entities. This panel lists every connection
//! of the open document (the scene, or the prefab being edited, with its
//! unsaved edits) and of every prefab file
//! ([`EditorCore::all_connections`]): emitter, signal, target entity (as a
//! hierarchy path, so two `Door`s are told apart), function and status. A
//! filter narrows it (names, paths, scripts) and "Problems only" leaves
//! the broken ones. Clicking the emitter or the target selects it (in a
//! prefab file: opens the prefab first).
//!
//! The list is recomputed when the document changes (undo history
//! revision, another document opened) or on Refresh, not every frame:
//! prefab files are read from disk.

use egui::{RichText, Ui};

use super::commands::Command;
use super::icons;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;
use crate::core::connections::ConnectionRow;

/// The Connections panel's own state.
#[derive(Debug, Default)]
pub struct ConnectionsUi {
    /// The listed connections.
    pub rows: Vec<ConnectionRow>,
    /// What the list was computed for: (history revision, open document).
    pub computed_for: Option<(u64, String)>,
    /// Text filter (emitter, target, signal, function, script, document).
    pub filter: String,
    /// List only connections that cannot work.
    pub problems_only: bool,
}

/// Runs the panel's commands.
pub fn run(cmd: Command, ui: &mut UiState) {
    if cmd == Command::ShowConnections {
        ui.connections.computed_for = None;
        ui.focus_tab(Tab::Connections);
    }
}

/// Does `row` match the filter (case-insensitive, any column)?
pub fn matches(row: &ConnectionRow, filter: &str) -> bool {
    let q = filter.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    [
        row.emitter_path.as_str(),
        row.signal.as_str(),
        row.target_path.as_str(),
        row.function.as_str(),
        row.script.as_str(),
        row.target_script.as_deref().unwrap_or(""),
        row.document.as_str(),
    ]
    .iter()
    .any(|c| c.to_lowercase().contains(&q))
}

/// Recomputes the list when the document changed since.
pub fn refresh(core: &EditorCore, ui: &mut UiState, force: bool) {
    let doc = core
        .prefab_mode()
        .map_or_else(|| core.scene_path.clone(), str::to_string);
    let key = (core.history.revision(), doc);
    if force || ui.connections.computed_for.as_ref() != Some(&key) {
        ui.connections.rows = core.all_connections();
        ui.connections.computed_for = Some(key);
    }
}

/// Selects `entity` of `document`: in the open document directly, else
/// after opening the prefab (scenes ask about unsaved changes first).
fn select_in(
    core: &mut EditorCore,
    ui: &mut UiState,
    document: &str,
    open: bool,
    entity: ember_runtime::core::EntityId,
) {
    let site = crate::core::connections::DocumentSite {
        document: document.to_string(),
        open,
        entity,
        entity_path: crate::core::connections::entity_path(core.active_world(), entity),
        what: String::new(),
    };
    super::search_panel::open_site(core, ui, &site);
}

/// Draws the panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let mut force = false;
    u.horizontal(|u| {
        widgets::search_field(u, &mut ui.connections.filter, "Filter connections");
        u.checkbox(&mut ui.connections.problems_only, "Problems only")
            .on_hover_text("List only the connections that cannot work");
        if widgets::icon_button(u, icons::ARROW_CLOCKWISE, "Read the prefab files again").clicked()
        {
            force = true;
        }
    });
    refresh(core, ui, force);
    let total = ui.connections.rows.len();
    let broken = ui
        .connections
        .rows
        .iter()
        .filter(|r| r.problem.is_some())
        .count();
    u.label(
        RichText::new(format!(
            "{total} connection{} in the open document and the project's prefabs{}",
            if total == 1 { "" } else { "s" },
            match broken {
                0 => String::new(),
                1 => " · 1 cannot work".to_string(),
                n => format!(" · {n} cannot work"),
            }
        ))
        .small()
        .color(if broken > 0 {
            PALETTE.warning
        } else {
            PALETTE.text_faint
        }),
    );
    u.separator();
    if total == 0 {
        widgets::empty_state(
            u,
            icons::LINK,
            "No signal connections",
            "Connect a script's signal to another entity's `pub fn` in the inspector's Events section (Connect). Every connection of the scene and the prefabs is listed here.",
        );
        return;
    }
    let filter = ui.connections.filter.clone();
    let problems_only = ui.connections.problems_only;
    let rows: Vec<ConnectionRow> = ui
        .connections
        .rows
        .iter()
        .filter(|r| (!problems_only || r.problem.is_some()) && matches(r, &filter))
        .cloned()
        .collect();
    let mut select: Option<(String, bool, ember_runtime::core::EntityId)> = None;
    egui::ScrollArea::both()
        .id_salt("connections_list")
        .auto_shrink([false, false])
        .show(u, |u| {
            let mut doc: Option<&str> = None;
            for (i, r) in rows.iter().enumerate() {
                if doc != Some(r.document.as_str()) {
                    doc = Some(r.document.as_str());
                    u.add_space(4.0);
                    u.label(
                        RichText::new(format!(
                            "{}  {}{}",
                            if r.document.ends_with(".prefab.ron") {
                                icons::PACKAGE
                            } else {
                                icons::FILE
                            },
                            r.document,
                            if r.open { "  (open)" } else { "" }
                        ))
                        .strong(),
                    );
                }
                u.push_id(("connection_row", i), |u| {
                    u.horizontal_wrapped(|u| {
                        u.add_space(8.0);
                        let (icon, color) = match &r.problem {
                            Some(_) => (icons::WARNING, PALETTE.warning),
                            None => (icons::CHECK, PALETTE.success),
                        };
                        u.label(RichText::new(icon).color(color));
                        if u.link(RichText::new(&r.emitter_path).color(PALETTE.text))
                            .on_hover_text(format!(
                                "Select the emitter (#{}, script {})",
                                r.emitter.0, r.script
                            ))
                            .clicked()
                        {
                            select = Some((r.document.clone(), r.open, r.emitter));
                        }
                        u.label(RichText::new(format!(".{}", r.signal)).monospace());
                        u.label(RichText::new(icons::ARROW_RIGHT).color(PALETTE.text_faint));
                        let target = u
                            .link(RichText::new(&r.target_path).color(PALETTE.text))
                            .on_hover_text(format!("Select the target (#{})", r.target.0));
                        if target.clicked() && r.target.is_valid() {
                            select = Some((r.document.clone(), r.open, r.target));
                        }
                        let function = if r.function.is_empty() {
                            "?".to_string()
                        } else {
                            format!(".{}()", r.function)
                        };
                        u.label(RichText::new(function).monospace());
                        if let Some(s) = &r.target_script {
                            u.label(
                                RichText::new(s.rsplit('/').next().unwrap_or(s))
                                    .small()
                                    .color(PALETTE.text_faint),
                            );
                        }
                        if r.args > 0 {
                            u.label(
                                RichText::new(format!(
                                    "+{} arg{}",
                                    r.args,
                                    if r.args == 1 { "" } else { "s" }
                                ))
                                .small()
                                .color(PALETTE.text_faint),
                            );
                        }
                    });
                    if let Some(p) = &r.problem {
                        u.horizontal_wrapped(|u| {
                            u.add_space(30.0);
                            u.label(RichText::new(p).small().color(PALETTE.warning));
                        });
                    }
                });
            }
            if rows.is_empty() {
                u.label(RichText::new("No connection matches.").color(PALETTE.text_faint));
            }
        });
    if let Some((doc, open, id)) = select {
        select_in(core, ui, &doc, open, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::harness::Harness;
    use ember_runtime::core::{Script, SignalConnection};

    #[test]
    fn the_panel_lists_connections_with_target_paths_and_selects_them() {
        let mut h = Harness::new();
        let core = &mut h.core;
        core.write_script("scripts/plate.spk", "signal pressed()\n", false)
            .unwrap();
        core.write_script("scripts/door.spk", "pub fn open() {\n}\n", false)
            .unwrap();
        let gate = core.create_entity("Gate", None, None).unwrap();
        let plate = core.create_entity("Plate", Some(gate), None).unwrap();
        let door = core.create_entity("Door", Some(gate), None).unwrap();
        let other = core.create_entity("Door", None, None).unwrap();
        core.attach_script(plate, "scripts/plate.spk").unwrap();
        core.attach_script(door, "scripts/door.spk").unwrap();
        core.connect_signal(
            plate,
            0,
            SignalConnection {
                signal: "pressed".into(),
                target: door,
                function: "open".into(),
                ..SignalConnection::default()
            },
        )
        .unwrap();
        // A broken one: the other Door has no script.
        core.edit("break", |w, _| {
            let mut s = (*w.get::<Script>(plate).unwrap()).clone();
            s.connections.push(SignalConnection {
                signal: "pressed".into(),
                target: other,
                function: "open".into(),
                ..SignalConnection::default()
            });
            w.insert(plate, s)
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        let ctx = h.ctx.clone();
        crate::gui::commands::run(Command::ShowConnections, &ctx, &mut h.core, &mut h.ui);
        h.idle();
        h.idle();
        assert!(h.ui.has_tab(&Tab::Connections));
        let rows = &h.ui.connections.rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].target_path, "Gate / Door");
        assert_eq!(rows[1].target_path, "Door");
        assert!(
            rows[1]
                .problem
                .as_deref()
                .unwrap()
                .contains("has no script")
        );
        // The list follows edits.
        h.core.disconnect_signal(plate, 0, 1).unwrap();
        h.idle();
        assert_eq!(h.ui.connections.rows.len(), 1);
        assert!(matches(&h.ui.connections.rows[0], "gate / door"));
        assert!(!matches(&h.ui.connections.rows[0], "lamp"));
        // Clicking a target selects it.
        let scene = h.core.scene_path.clone();
        select_in(&mut h.core, &mut h.ui, &scene, true, door);
        assert_eq!(h.core.selection.primary(), Some(door));
    }
}

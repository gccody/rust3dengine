//! Editor plugins in the GUI (see `core::plugins` and
//! `docs/editor-plugins.md`): their menu items under Tools, their commands
//! in the palette, their inspector sections, their viewport gizmos, their
//! dialogs and the Plugins section of Project Settings.
//!
//! The menu and the palette list the same actions from
//! [`actions`] and run them through [`run_action`], so the two never
//! disagree. Inspector widgets are immediate mode: what the user does with
//! them this frame is queued in [`PluginUi`] and delivered to the plugins'
//! `on_inspector` next frame.

use std::collections::HashMap;

use egui::{RichText, Ui};
use ember_runtime::core::EntityId;

use super::commands::fuzzy_score;
use super::icons;
use super::palette::{PaletteAction, PaletteEntry};
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;
use crate::core::plugins::{
    EventValue, PluginEvent, PluginSection, PluginStatus, PluginWidget, plugin_name,
};

/// A field the user is editing (sent to its plugin when the edit ends,
/// so a drag is one change, not one per frame).
#[derive(Clone, Debug, PartialEq)]
enum Draft {
    Float(f64),
    Int(i64),
    Text(String),
}

/// GUI state of plugin inspector widgets.
#[derive(Debug, Default)]
pub struct PluginUi {
    /// Widget events of this frame, delivered next frame.
    events: Vec<PluginEvent>,
    /// Fields being edited, by widget key (plugin + key).
    drafts: HashMap<(String, String), Draft>,
    /// The entity the sections were drawn for (drafts are dropped when it
    /// changes).
    entity: Option<EntityId>,
}

impl PluginUi {
    /// Queues an event for the next `on_inspector` call.
    pub fn push(&mut self, plugin: &str, key: &str, value: EventValue) {
        if self.events.len() < 256 {
            self.events.push(PluginEvent {
                plugin: plugin.to_string(),
                key: key.to_string(),
                value,
            });
        }
    }

    /// Events waiting for the next call.
    pub fn pending(&self) -> &[PluginEvent] {
        &self.events
    }
}

/// One menu item or command of a running plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRow {
    /// Plugin file.
    pub plugin: String,
    /// Function to run.
    pub function: String,
    /// Menu path below Tools (`Level/Spawn Ring`) or command label.
    pub label: String,
    /// Shown in the Tools menu (else only in the palette).
    pub menu: bool,
}

/// Every action of every running plugin: registered menu items and
/// commands, then each tool's `run` (as `Run Tool/<name>`), sorted by
/// plugin.
pub fn actions(core: &EditorCore) -> Vec<ActionRow> {
    let mut out = Vec::new();
    for p in core.plugin_list() {
        if p.status != PluginStatus::Loaded {
            continue;
        }
        for a in &p.actions {
            out.push(ActionRow {
                plugin: p.path.clone(),
                function: a.function.clone(),
                label: a.label.clone(),
                menu: a.menu,
            });
        }
        if p.tool {
            out.push(ActionRow {
                plugin: p.path.clone(),
                function: "run".into(),
                label: format!("Run Tool/{}", p.name),
                menu: true,
            });
        }
    }
    out
}

/// Runs a plugin action (menu item, command, tool) and reports how it went
/// in the status bar (errors also as a toast; the plugin is then stopped
/// and its changes undone).
pub fn run_action(core: &mut EditorCore, ui: &mut UiState, plugin: &str, function: &str) {
    let result = core.run_plugin(plugin, function);
    let notices = core.take_plugin_notices();
    match result {
        Ok(()) => match notices.last() {
            Some(n) => ui.status(n.clone()),
            None => ui.status(format!("{}: ran {function}", plugin_name(plugin))),
        },
        Err(e) => ui.error(e.to_string()),
    }
}

/// The plugin part of the Tools menu: every menu item (submenus from `/`)
/// and the tools, then Reload Editor Plugins.
pub fn tools_menu(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let rows: Vec<ActionRow> = actions(core).into_iter().filter(|a| a.menu).collect();
    m.separator();
    if rows.is_empty() {
        m.label(RichText::new("No editor plugins").small().color(PALETTE.text_dim))
            .on_hover_text("Spark files in the project's `editor/` folder (or `addons/<name>/`) add menu items here; see Help > Editor plugins & tool scripts");
    } else {
        let mut chosen = None;
        menu_level(m, &rows, 0, &mut chosen);
        if let Some(r) = chosen {
            run_action(core, ui, &r.plugin, &r.function);
        }
    }
    super::commands::menu_item(m, super::commands::Command::ReloadPlugins, core, ui);
}

/// Draws the menu items of `rows` at submenu depth `depth`.
fn menu_level(m: &mut Ui, rows: &[ActionRow], depth: usize, chosen: &mut Option<ActionRow>) {
    let mut seen: Vec<&str> = Vec::new();
    for r in rows {
        let parts: Vec<&str> = r.label.split('/').map(str::trim).collect();
        let Some(&head) = parts.get(depth) else {
            continue;
        };
        if parts.len() == depth + 1 {
            let tip = format!("{} ({})", r.function, r.plugin);
            let keys = super::keymap::current(m.ctx());
            let id = super::keymap::plugin_action_id(&r.plugin, &r.function);
            let shortcut = keys
                .plugin_bindings(&id)
                .first()
                .map(|s| m.ctx().format_shortcut(s))
                .unwrap_or_default();
            if m.add(
                egui::Button::new(format!("{}  {head}", icons::PUZZLE_PIECE))
                    .shortcut_text(shortcut),
            )
            .on_hover_text(tip)
            .clicked()
            {
                *chosen = Some(r.clone());
                m.close();
            }
        } else if !seen.contains(&head) {
            seen.push(head);
            let inner: Vec<ActionRow> = rows
                .iter()
                .filter(|x| {
                    let p: Vec<&str> = x.label.split('/').map(str::trim).collect();
                    p.len() > depth + 1 && p[..=depth] == parts[..=depth]
                })
                .cloned()
                .collect();
            m.menu_button(format!("{}  {head}", icons::PUZZLE_PIECE), |m| {
                menu_level(m, &inner, depth + 1, chosen);
            });
        }
    }
}

/// Palette rows for the plugins' actions matching `query` (every action
/// for an empty query).
pub fn palette_rows(core: &EditorCore, query: &str) -> Vec<PaletteEntry> {
    actions(core)
        .into_iter()
        .filter_map(|a| {
            let label = a.label.replace('/', " › ");
            let score = if query.trim().is_empty() {
                Some(0)
            } else {
                fuzzy_score(query, &label)
            }?;
            Some(PaletteEntry {
                score: score + 5,
                label: format!("{}  {label}", icons::PUZZLE_PIECE),
                hint: plugin_name(&a.plugin),
                action: PaletteAction::Plugin {
                    path: a.plugin,
                    function: a.function,
                },
            })
        })
        .collect()
}

/// Runs the plugins' `on_inspector` for `id` with last frame's widget
/// events (which may change the scene: call this before reading the
/// entity) and returns the sections to draw.
pub fn run_inspector(core: &mut EditorCore, ui: &mut UiState, id: EntityId) -> Vec<PluginSection> {
    if ui.plugins.entity != Some(id) {
        ui.plugins.entity = Some(id);
        ui.plugins.drafts.clear();
        ui.plugins.events.clear();
    }
    let events = std::mem::take(&mut ui.plugins.events);
    let sections = core.plugin_inspector(id, &events);
    if !events.is_empty() {
        for n in core.take_plugin_notices() {
            ui.status(n);
        }
    }
    sections
}

/// Draws plugin inspector sections as cards; what the user does is queued
/// in `state` for the next frame.
pub fn draw_sections(u: &mut Ui, state: &mut PluginUi, sections: &[PluginSection]) {
    for (n, s) in sections.iter().enumerate() {
        let mut open = true;
        widgets::component_card(
            u,
            ("plugin-section", &s.plugin, &s.title, n),
            icons::PUZZLE_PIECE,
            &s.title,
            false,
            false,
            &mut open,
            |u| {
                u.label(
                    RichText::new(plugin_name(&s.plugin))
                        .small()
                        .color(PALETTE.text_dim),
                )
                .on_hover_text(format!("Drawn by the editor plugin {}", s.plugin));
            },
            |u| {
                for w in &s.widgets {
                    widget(u, state, &s.plugin, w);
                }
                false
            },
        );
        u.add_space(4.0);
    }
}

fn widget(u: &mut Ui, state: &mut PluginUi, plugin: &str, w: &PluginWidget) {
    let draft_key = |key: &str| (plugin.to_string(), key.to_string());
    match w {
        PluginWidget::Label { text } => {
            u.label(text);
        }
        PluginWidget::Separator => {
            u.separator();
        }
        PluginWidget::Button { key, label } => {
            if u.add_sized([u.available_width(), 22.0], egui::Button::new(label))
                .clicked()
            {
                state.push(plugin, key, EventValue::Click);
            }
        }
        PluginWidget::Checkbox { key, label, value } => {
            let mut v = *value;
            if widgets::row_with_tip(u, label, None, |u| widgets::checkbox(u, &mut v)).changed() {
                state.push(plugin, key, EventValue::Bool(v));
            }
        }
        PluginWidget::Float { key, label, value } => {
            let dk = draft_key(key);
            let mut v = match state.drafts.get(&dk) {
                Some(Draft::Float(f)) => *f,
                _ => *value,
            };
            let r = widgets::row_with_tip(u, label, None, |u| {
                u.add(egui::DragValue::new(&mut v).speed(0.1).max_decimals(4))
            });
            finish_draft(
                state,
                plugin,
                key,
                &r,
                Draft::Float(v),
                EventValue::Float(v),
            );
        }
        PluginWidget::Int { key, label, value } => {
            let dk = draft_key(key);
            let mut v = match state.drafts.get(&dk) {
                Some(Draft::Int(i)) => *i,
                _ => *value,
            };
            let r = widgets::row_with_tip(u, label, None, |u| {
                u.add(egui::DragValue::new(&mut v).speed(0.2))
            });
            finish_draft(state, plugin, key, &r, Draft::Int(v), EventValue::Int(v));
        }
        PluginWidget::Text { key, label, value } => {
            let dk = draft_key(key);
            let mut t = match state.drafts.get(&dk) {
                Some(Draft::Text(t)) => t.clone(),
                _ => value.clone(),
            };
            let r = widgets::row_with_tip(u, label, None, |u| {
                u.add(egui::TextEdit::singleline(&mut t).desired_width(f32::INFINITY))
            });
            if r.changed() {
                state.drafts.insert(dk.clone(), Draft::Text(t.clone()));
            }
            if r.lost_focus() && state.drafts.remove(&dk).is_some() && t != *value {
                state.push(plugin, key, EventValue::Text(t));
            }
        }
    }
}

/// Keeps a number field's value while it is dragged or typed into and
/// sends it when the edit ends (one change, one undo step).
fn finish_draft(
    state: &mut PluginUi,
    plugin: &str,
    key: &str,
    r: &egui::Response,
    draft: Draft,
    event: EventValue,
) {
    let dk = (plugin.to_string(), key.to_string());
    if r.changed() {
        state.drafts.insert(dk.clone(), draft);
    }
    let editing = r.dragged() || r.has_focus();
    if !editing && state.drafts.remove(&dk).is_some() {
        state.push(plugin, key, event);
    }
}

/// Once a frame: plugins draw their gizmos, post their status messages,
/// and their dialogs show.
pub fn frame(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    core.update_plugin_gizmos();
    for n in core.take_plugin_notices() {
        ui.status(n);
    }
    let Some(d) = core.plugin_dialogs().first().cloned() else {
        return;
    };
    let mut answer = None;
    egui::Window::new(format!("{}  {}", icons::PUZZLE_PIECE, d.title))
        .id(egui::Id::unique(("plugin-dialog", d.id)))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |u| {
            u.set_max_width(420.0);
            u.label(&d.text);
            u.add_space(4.0);
            u.label(
                RichText::new(plugin_name(&d.plugin))
                    .small()
                    .color(PALETTE.text_dim),
            );
            u.add_space(6.0);
            u.horizontal(|u| match &d.on_ok {
                Some(_) => {
                    if u.button("OK").clicked() {
                        answer = Some(true);
                    }
                    if u.button("Cancel").clicked() {
                        answer = Some(false);
                    }
                }
                None => {
                    if u.button("Close").clicked() {
                        answer = Some(false);
                    }
                }
            });
        });
    if answer.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        answer = Some(false);
    }
    if let Some(ok) = answer {
        if let Err(e) = core.answer_plugin_dialog(d.id, ok) {
            ui.error(e.to_string());
        }
        for n in core.take_plugin_notices() {
            ui.status(n);
        }
    }
}

/// What a plugin's state reads as in Project Settings.
pub fn status_text(s: &PluginStatus) -> (String, bool) {
    match s {
        PluginStatus::Loaded => ("running".into(), false),
        PluginStatus::Disabled => ("disabled".into(), false),
        PluginStatus::Error(e) => (format!("does not compile: {e}"), true),
        PluginStatus::Stopped(e) => (format!("stopped: {e}"), true),
    }
}

/// The Plugins section of Project Settings: every plugin with an enable
/// checkbox (applied and saved at once), its state and a Restart button.
/// Returns a message for the status bar when something was done.
pub fn settings_section(u: &mut Ui, core: &mut EditorCore) -> Option<Result<String, String>> {
    u.add_space(6.0);
    u.label(RichText::new("Editor plugins").strong());
    let list = core.plugin_list();
    if list.is_empty() {
        widgets::hint(
            u,
            "None yet. Spark files in `editor/` or `addons/<name>/` extend the editor: menu items, tools, inspector sections, gizmos (see Help > Editor plugins & tool scripts).",
        );
        return None;
    }
    let mut out = None;
    for p in list {
        u.horizontal(|u| {
            let mut on = p.status != PluginStatus::Disabled;
            if widgets::checkbox(u, &mut on)
                .on_hover_text("Run this plugin (remembered for this project)")
                .changed()
            {
                out = Some(
                    core.set_plugin_enabled(&p.path, on)
                        .map(|()| format!("{} {}", if on { "Enabled" } else { "Disabled" }, p.name))
                        .map_err(|e| e.to_string()),
                );
            }
            u.label(RichText::new(&p.name).strong())
                .on_hover_text(&p.path);
            let (text, bad) = status_text(&p.status);
            let color = if bad { PALETTE.error } else { PALETTE.text_dim };
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                if u.small_button("Restart")
                    .on_hover_text("Reload it from disk and run on_load again")
                    .clicked()
                {
                    out = Some(
                        core.restart_plugin(&p.path)
                            .map(|()| format!("Restarted {}", p.name))
                            .map_err(|e| e.to_string()),
                    );
                }
                u.add(egui::Label::new(RichText::new(&text).small().color(color)).truncate())
                    .on_hover_text(&text);
            });
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RING: &str = r#"
fn on_load() {
    editor.add_menu_item("Level/Spawn Ring", "ring")
    editor.add_command("Say hi", "hi")
}
fn ring() { scene.create("Ring") }
fn hi() { editor.status("hi") }
fn run() { scene.create("Tool ran") }
"#;

    fn setup() -> (tempfile::TempDir, EditorCore, UiState) {
        let dir = tempfile::tempdir().unwrap();
        drop(EditorCore::open(dir.path(), true).unwrap());
        std::fs::create_dir_all(dir.path().join("editor")).unwrap();
        std::fs::write(dir.path().join("editor/ring.spk"), RING).unwrap();
        let core = EditorCore::open(dir.path(), false).unwrap();
        (dir, core, UiState::default())
    }

    #[test]
    fn menu_and_palette_list_the_same_actions() {
        let (_dir, core, _ui) = setup();
        let rows = actions(&core);
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Level/Spawn Ring", "Say hi", "Run Tool/ring"]);
        assert!(!rows[1].menu, "commands are palette-only");
        let palette = palette_rows(&core, "spawn ring");
        assert_eq!(palette.len(), 1);
        assert_eq!(
            palette[0].action,
            PaletteAction::Plugin {
                path: "editor/ring.spk".into(),
                function: "ring".into()
            }
        );
        assert!(palette[0].label.contains("Level › Spawn Ring"));
        assert_eq!(palette_rows(&core, "").len(), 3);
    }

    #[test]
    fn running_an_action_reports_in_the_status_bar() {
        let (_dir, mut core, mut ui) = setup();
        run_action(&mut core, &mut ui, "editor/ring.spk", "hi");
        assert_eq!(ui.status.as_ref().map(|s| s.0.as_str()), Some("hi"));
        run_action(&mut core, &mut ui, "editor/ring.spk", "missing");
        assert!(
            ui.status.as_ref().is_some_and(|s| s.1),
            "errors show as errors"
        );
    }

    #[test]
    fn number_drafts_are_sent_once_when_the_edit_ends() {
        let mut state = PluginUi::default();
        state
            .drafts
            .insert(("p".into(), "k".into()), Draft::Float(2.0));
        assert!(state.pending().is_empty());
        state.push("p", "k", EventValue::Float(2.0));
        assert_eq!(state.pending().len(), 1);
    }

    #[test]
    fn a_key_given_to_a_plugin_menu_item_runs_it() {
        use crate::gui::harness::Harness;
        use crate::gui::keymap;
        use egui::{Key, KeyboardShortcut, Modifiers};
        let mut h = Harness::new();
        h.core.write_script("editor/ring.spk", RING, false).unwrap();
        h.idle();
        let id = keymap::plugin_action_id("editor/ring.spk", "ring");
        let chord = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::ALT, Key::R);
        h.ui.prefs.keymap.set_plugin(&id, &[chord]);
        // The binding survives a save and load of the preferences.
        let json = serde_json::to_string(&h.ui.prefs.keymap).unwrap();
        let back: keymap::KeymapPrefs = serde_json::from_str(&json).unwrap();
        assert_eq!(keymap::Keymap::new(&back).plugin_bindings(&id), &[chord]);
        // The Keyboard Shortcuts window lists the menu item with its key.
        h.ui.dialog = Some(crate::gui::state::Dialog::Shortcuts);
        h.idle();
        h.idle();
        // The search has the keyboard; it finds plugin rows too.
        h.type_text("spawn");
        h.idle();
        assert!(h.find("Editor plugins").is_some(), "the plugin section");
        assert!(
            h.find_containing("Level › Spawn Ring").is_some(),
            "the plugin's menu item is listed"
        );
        h.ui.dialog = None;
        h.idle();
        h.key(Key::R, Modifiers::COMMAND | Modifiers::ALT);
        h.idle();
        assert!(
            h.core.world.find_by_name("Ring").is_some(),
            "the key ran it"
        );
        // A key whose plugin is gone says so instead of doing nothing.
        let gone = keymap::plugin_action_id("editor/gone.spk", "ring");
        let f9 = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::ALT, Key::G);
        h.ui.prefs.keymap.set_plugin(&gone, &[f9]);
        h.idle();
        h.key(Key::G, Modifiers::COMMAND | Modifiers::ALT);
        h.idle();
        assert!(
            h.ui.status
                .as_ref()
                .is_some_and(|s| s.0.contains("not running")),
            "{:?}",
            h.ui.status
        );
    }

    const DOOR: &str = "export var open = false\n";
    const DOOR_TOOL: &str = r#"
fn on_inspector(e: entity) {
    if not e.has_script("scripts/door.spk") { return }
    gui.section("Door Tools")
    var label = "Open door"
    if e.get_bool("open") { label = "Close door" }
    if gui.button(label) { e.set_bool("open", not e.get_bool("open")) }
}
"#;

    #[test]
    fn the_gui_runs_menu_items_and_inspector_buttons() {
        use crate::gui::harness::Harness;
        let mut h = Harness::new();
        h.core
            .write_script("scripts/door.spk", DOOR, false)
            .unwrap();
        h.core.write_script("editor/ring.spk", RING, false).unwrap();
        h.core
            .write_script("addons/door_tools/door_tools.spk", DOOR_TOOL, false)
            .unwrap();
        h.idle();
        h.click(h.find("Tools").expect("Tools menu").center());
        h.idle();
        h.hover(
            h.find_containing("Level")
                .expect("the plugin's submenu")
                .center(),
        );
        h.idle();
        h.click(
            h.find_containing("Spawn Ring")
                .expect("the plugin's menu item")
                .center(),
        );
        h.idle();
        assert!(
            h.core.world.find_by_name("Ring").is_some(),
            "the menu item ran"
        );
        assert_eq!(h.core.history.undo_label(), Some("ring: Spawn Ring"));

        let door = h.core.create_entity("Door", None, None).unwrap();
        h.core.add_script(door, "scripts/door.spk").unwrap();
        h.core.selection.set(Some(door));
        h.idle();
        h.idle();
        assert!(
            h.find_containing("Door Tools").is_some(),
            "the plugin's inspector section"
        );
        h.click(h.find("Open door").expect("the plugin's button").center());
        h.idle();
        h.idle();
        let open = h
            .core
            .world
            .get::<ember_runtime::core::Script>(door)
            .and_then(|s| s.fields.get("open").cloned());
        assert_eq!(open, Some(ember_runtime::core::FieldValue::Bool(true)));
        assert!(
            h.find("Close door").is_some(),
            "the section shows the new state"
        );
        assert_eq!(h.core.history.undo_label(), Some("door_tools: Open door"));
    }
}

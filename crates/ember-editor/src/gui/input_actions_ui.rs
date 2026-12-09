//! The Input Actions dialog: the project's action map (`input.ron`) as a
//! list of actions with their bindings, kind, context, interaction and
//! threshold, plus the contexts they belong to.
//!
//! Every edit goes through the [`EditorCore`] input-action methods the
//! `input.set_action` family of RPC methods uses, so the dialog validates
//! exactly what the game validates when it loads the file and an invalid
//! edit leaves the file as it was (the reason is shown in the dialog). The
//! edits are expressed as [`Op`]s applied by [`apply`], which tests drive
//! without painting a frame. A running game picks the changes up through
//! hot reload.
//!
//! Bindings are added in their text form (`key:Space`, `button:South`,
//! `stick:Left~invert_y`, the forms of `input.ron` and `input.rebind`) or
//! recorded: "Record key" takes the next key pressed (Escape cancels).

use egui::{RichText, Ui};
use ember_runtime::core::actions::{
    ActionDef, ActionKind, ActionMap, Binding, ContextDef, Interaction,
};
use ember_runtime::core::input_labels::{ControllerFamily, binding_label};

use super::state::UiState;
use super::theme::PALETTE;
use super::{icons, widgets};
use crate::core::EditorCore;

/// Default seconds of the timed interactions when switching to one.
const DEFAULT_TIME: f32 = 0.3;

/// State of the Input Actions dialog.
#[derive(Clone, Debug, Default)]
pub struct InputActionsEdit {
    /// The action shown on the right.
    pub selected: Option<String>,
    /// Name typed for a new action.
    pub new_action: String,
    /// Name typed for a new context.
    pub new_context: String,
    /// Name being typed for the selected action.
    pub rename: String,
    /// Binding text typed for the selected action.
    pub binding: String,
    /// Waiting for a key to bind to the selected action.
    pub capturing: bool,
    /// Threshold being dragged (applied when the drag ends).
    pub threshold: f32,
    /// Interaction seconds being dragged (applied when the drag ends).
    pub time: f32,
    /// Why the last edit was refused.
    pub error: Option<String>,
    /// The map as last read (`None`: read again; `Err`: the file is
    /// malformed).
    map: Option<Result<ActionMap, String>>,
}

impl InputActionsEdit {
    /// Forgets the cached map so the next frame reads the file again.
    pub fn reload(&mut self) {
        self.map = None;
    }

    fn map(&mut self, core: &EditorCore) -> Result<ActionMap, String> {
        self.map
            .get_or_insert_with(|| core.input_action_map().map_err(|e| e.to_string()))
            .clone()
    }

    /// Selects `name`, loading its editable fields.
    fn select(&mut self, name: Option<String>, map: &ActionMap) {
        self.capturing = false;
        self.binding.clear();
        self.rename = name.clone().unwrap_or_default();
        if let Some(def) = name.as_deref().and_then(|n| map.get(n)) {
            self.threshold = def.threshold;
            self.time = interaction_time(def.interaction).unwrap_or(DEFAULT_TIME);
        }
        self.selected = name;
    }
}

/// One edit of the action map.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Adds a button action with no bindings.
    NewAction(String),
    /// Removes an action.
    Delete(String),
    /// Renames an action.
    Rename {
        /// Current name.
        from: String,
        /// New name.
        to: String,
    },
    /// Changes an action's kind, dropping the bindings the new kind cannot
    /// read (2D bindings of a button, 1D bindings of a vector).
    Kind(String, ActionKind),
    /// Changes an action's threshold.
    Threshold(String, f32),
    /// Moves an action to a context (`""`: the default context).
    Context(String, String),
    /// Changes an action's interaction.
    Interaction(String, Interaction),
    /// Adds a binding in its text form.
    AddBinding(String, String),
    /// Removes the binding at an index.
    RemoveBinding(String, usize),
    /// Adds or replaces a context.
    SetContext(String, ContextDef),
    /// Removes a context (refused while actions belong to it).
    RemoveContext(String),
}

/// Applies an edit to the project's action map and refreshes the dialog
/// state (selection, cached map). On error the file is unchanged and the
/// reason is returned (and kept in [`InputActionsEdit::error`]).
pub fn apply(core: &mut EditorCore, edit: &mut InputActionsEdit, op: Op) -> Result<(), String> {
    let result = apply_op(core, &op);
    edit.reload();
    match &result {
        Ok(()) => {
            edit.error = None;
            let map = edit.map(core).unwrap_or_default();
            match op {
                Op::NewAction(name) | Op::Rename { to: name, .. } => {
                    edit.select(Some(name), &map);
                }
                Op::Delete(_) => edit.select(None, &map),
                Op::AddBinding(..) => edit.binding.clear(),
                _ => {}
            }
        }
        Err(e) => edit.error = Some(e.clone()),
    }
    result
}

fn apply_op(core: &mut EditorCore, op: &Op) -> Result<(), String> {
    let err = |e: crate::core::EditorError| e.to_string();
    let map = core.input_action_map().map_err(err)?;
    let def = |name: &str| {
        map.get(name)
            .cloned()
            .ok_or_else(|| format!("unknown input action `{name}`"))
    };
    match op {
        Op::NewAction(name) => {
            let name = name.trim();
            if map.get(name).is_some() {
                return Err(format!("an action named `{name}` already exists"));
            }
            core.set_input_action(name, ActionDef::default())
                .map_err(err)
        }
        Op::Delete(name) => match core.remove_input_action(name).map_err(err)? {
            true => Ok(()),
            false => Err(format!("unknown input action `{name}`")),
        },
        Op::Rename { from, to } => core.rename_input_action(from, to.trim()).map_err(err),
        Op::Kind(name, kind) => {
            let mut d = def(name)?;
            d.kind = *kind;
            d.bindings
                .retain(|b| b.is_2d() == (*kind == ActionKind::Vector));
            core.set_input_action(name, d).map_err(err)
        }
        Op::Threshold(name, t) => {
            let mut d = def(name)?;
            d.threshold = *t;
            core.set_input_action(name, d).map_err(err)
        }
        Op::Context(name, context) => {
            let mut d = def(name)?;
            d.context = context.clone();
            core.set_input_action(name, d).map_err(err)
        }
        Op::Interaction(name, interaction) => {
            let mut d = def(name)?;
            d.interaction = *interaction;
            core.set_input_action(name, d).map_err(err)
        }
        Op::AddBinding(name, text) => {
            let mut d = def(name)?;
            let b = Binding::parse(text.trim()).map_err(|e| e.to_string())?;
            if d.bindings.contains(&b) {
                return Err(format!("`{name}` already has `{b}`"));
            }
            d.bindings.push(b);
            core.set_input_action(name, d).map_err(err)
        }
        Op::RemoveBinding(name, i) => {
            let mut d = def(name)?;
            if *i >= d.bindings.len() {
                return Err(format!("`{name}` has no binding {i}"));
            }
            d.bindings.remove(*i);
            core.set_input_action(name, d).map_err(err)
        }
        Op::SetContext(name, c) => core.set_input_context(name.trim(), *c).map_err(err),
        Op::RemoveContext(name) => match core.remove_input_context(name).map_err(err)? {
            true => Ok(()),
            false => Err(format!("unknown context `{name}`")),
        },
    }
}

/// The seconds of a timed interaction.
fn interaction_time(i: Interaction) -> Option<f32> {
    match i {
        Interaction::Press => None,
        Interaction::Hold { time } => Some(time),
        Interaction::Tap { max_time } => Some(max_time),
        Interaction::DoubleTap { max_gap } => Some(max_gap),
    }
}

/// The interaction at combo index `i` (Press, Hold, Tap, Double tap) with
/// `time` seconds.
fn interaction_at(i: usize, time: f32) -> Interaction {
    match i {
        1 => Interaction::Hold { time },
        2 => Interaction::Tap { max_time: time },
        3 => Interaction::DoubleTap { max_gap: time },
        _ => Interaction::Press,
    }
}

fn interaction_index(i: Interaction) -> usize {
    match i {
        Interaction::Press => 0,
        Interaction::Hold { .. } => 1,
        Interaction::Tap { .. } => 2,
        Interaction::DoubleTap { .. } => 3,
    }
}

/// Was Enter pressed in a text field this frame (it may have just given
/// up the keyboard on that Enter)?
fn entered(u: &Ui, field: &egui::Response) -> bool {
    (field.has_focus() || field.lost_focus()) && u.input(|i| i.key_pressed(egui::Key::Enter))
}

const KINDS: [ActionKind; 3] = [ActionKind::Button, ActionKind::Axis, ActionKind::Vector];

/// Summary of an action's bindings for the list (`"Space, South"`).
pub fn bindings_summary(def: &ActionDef) -> String {
    if def.bindings.is_empty() {
        return "no bindings".into();
    }
    def.bindings
        .iter()
        .map(|b| binding_label(b, ControllerFamily::Generic))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Takes the key pressed while recording: `Some(None)` for Escape
/// (cancel), `Some(Some(binding))` for a bindable key, `None` when no key
/// was pressed this frame.
pub fn captured_key(events: &[egui::Event]) -> Option<Option<Binding>> {
    events.iter().find_map(|e| match e {
        egui::Event::Key {
            key: egui::Key::Escape,
            pressed: true,
            ..
        } => Some(None),
        egui::Event::Key {
            key, pressed: true, ..
        } => super::viewport::map_egui_key(*key).map(|k| Some(Binding::Key(k))),
        _ => None,
    })
}

/// Draws the dialog (while `ui.dialog` is `Dialog::InputActions`).
pub fn dialog(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let edit = &mut ui.input_actions;
    if edit.capturing {
        let got = ctx.input_mut(|i| {
            let got = captured_key(&i.events);
            i.events
                .retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_)));
            got
        });
        match (got, edit.selected.clone()) {
            (Some(Some(b)), Some(name)) => {
                edit.capturing = false;
                let _ = apply(core, edit, Op::AddBinding(name, b.to_string()));
            }
            (Some(None), _) => edit.capturing = false,
            _ => {}
        }
    }
    let path = core.input_actions_path();
    let (done, esc) = super::dialogs::modal(
        ctx,
        "input_actions",
        "Input Actions",
        icons::GAME_CONTROLLER,
        720.0,
        |u| {
            body(u, core, edit, &path);
            u.add_space(8.0);
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                widgets::primary_button(u, "Close").clicked()
            })
            .inner
        },
    );
    // Escape while recording only cancels the recording.
    if done || (esc && !ui.input_actions.capturing) {
        ui.dialog = None;
        ui.input_actions.capturing = false;
        ui.input_actions.error = None;
        ui.input_actions.reload();
    }
}

fn body(u: &mut Ui, core: &mut EditorCore, edit: &mut InputActionsEdit, path: &str) {
    widgets::hint(
        u,
        &format!(
            "The actions every player starts with, saved in `{path}`. A running game \
             reloads them; scripts rebind on top with input.rebind."
        ),
    );
    u.add_space(6.0);
    let map = match edit.map(core) {
        Ok(map) => map,
        Err(e) => {
            u.label(RichText::new(format!("{} {e}", icons::WARNING)).color(PALETTE.error));
            widgets::hint(
                u,
                "Fix the file in the script editor, then reopen this dialog.",
            );
            return;
        }
    };
    if edit.selected.as_ref().is_some_and(|n| map.get(n).is_none()) {
        edit.select(None, &map);
    }
    let mut ops = Vec::new();
    u.horizontal_top(|u| {
        u.vertical(|u| {
            u.set_width(230.0);
            action_list(u, edit, &map, &mut ops);
        });
        // Spacing, not a vertical separator: one spans the height it is
        // offered, which in a self-sizing modal grows every frame.
        u.add_space(16.0);
        u.vertical(|u| match edit.selected.clone() {
            Some(name) => {
                if let Some(def) = map.get(&name) {
                    action_details(u, edit, &map, &name, def, &mut ops);
                }
            }
            None => widgets::hint(u, "Select an action, or add one on the left."),
        });
    });
    u.add_space(6.0);
    u.separator();
    contexts(u, edit, &map, &mut ops);
    if let Some(e) = &edit.error {
        u.add_space(4.0);
        u.add(
            egui::Label::new(
                RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error),
            )
            .wrap(),
        );
    }
    for op in ops {
        let _ = apply(core, edit, op);
    }
}

fn action_list(u: &mut Ui, edit: &mut InputActionsEdit, map: &ActionMap, ops: &mut Vec<Op>) {
    u.horizontal(|u| {
        let field = u.add(
            egui::TextEdit::singleline(&mut edit.new_action)
                .hint_text("new action")
                .desired_width(150.0),
        );
        super::dialogs::autofocus(u, &field, None);
        let enter = entered(u, &field);
        let add = u
            .add_enabled(
                !edit.new_action.trim().is_empty(),
                egui::Button::new(format!("{}  Add", icons::PLUS)),
            )
            .clicked();
        if (add || enter) && !edit.new_action.trim().is_empty() {
            ops.push(Op::NewAction(std::mem::take(&mut edit.new_action)));
        }
    });
    u.add_space(4.0);
    egui::ScrollArea::vertical()
        .id_salt("input_actions_list")
        .max_height(320.0)
        .auto_shrink([false, true])
        .show(u, |u| {
            if map.is_empty() {
                widgets::hint(u, "No actions yet.");
            }
            for name in map.names() {
                let Some(def) = map.get(&name) else { continue };
                let selected = edit.selected.as_deref() == Some(name.as_str());
                let text = format!("{name}  ·  {}", bindings_summary(def));
                if u.selectable_label(selected, text).clicked() && !selected {
                    edit.select(Some(name.clone()), map);
                }
            }
        });
}

fn action_details(
    u: &mut Ui,
    edit: &mut InputActionsEdit,
    map: &ActionMap,
    name: &str,
    def: &ActionDef,
    ops: &mut Vec<Op>,
) {
    let n = || name.to_string();
    widgets::row(u, "Name", |u| {
        let field = u.add(egui::TextEdit::singleline(&mut edit.rename).desired_width(150.0));
        let enter = entered(u, &field);
        let changed = edit.rename.trim() != name && !edit.rename.trim().is_empty();
        if (u
            .add_enabled(changed, egui::Button::new("Rename"))
            .clicked()
            || enter)
            && changed
        {
            ops.push(Op::Rename {
                from: n(),
                to: edit.rename.clone(),
            });
        }
    });
    let mut kind = KINDS.iter().position(|k| *k == def.kind).unwrap_or(0);
    if widgets::combo_row(
        u,
        "Kind",
        "input_action_kind",
        &mut kind,
        &["Button", "Axis", "Vector"],
    ) {
        ops.push(Op::Kind(n(), KINDS[kind]));
    }
    let contexts = map.context_names();
    let mut options = vec!["(default)"];
    options.extend(contexts.iter().map(String::as_str));
    let mut ctx_index = contexts
        .iter()
        .position(|c| *c == def.context)
        .map_or(0, |i| i + 1);
    if widgets::combo_row(
        u,
        "Context",
        "input_action_context",
        &mut ctx_index,
        &options,
    ) {
        let context = ctx_index
            .checked_sub(1)
            .and_then(|i| contexts.get(i))
            .cloned()
            .unwrap_or_default();
        ops.push(Op::Context(n(), context));
    }
    let mut interaction = interaction_index(def.interaction);
    if widgets::combo_row(
        u,
        "Interaction",
        "input_action_interaction",
        &mut interaction,
        &["Press", "Hold", "Tap", "Double tap"],
    ) {
        ops.push(Op::Interaction(n(), interaction_at(interaction, edit.time)));
    }
    if interaction != 0 {
        widgets::row(u, "Seconds", |u| {
            let r = u.add(
                egui::DragValue::new(&mut edit.time)
                    .range(0.01..=10.0)
                    .speed(0.01),
            );
            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                ops.push(Op::Interaction(n(), interaction_at(interaction, edit.time)));
            }
        });
    }
    widgets::row(u, "Threshold", |u| {
        let r = u
            .add(
                egui::DragValue::new(&mut edit.threshold)
                    .range(0.01..=1.0)
                    .speed(0.005),
            )
            .on_hover_text("Magnitude at which the action counts as down");
        if r.drag_stopped() || (r.changed() && !r.dragged()) {
            ops.push(Op::Threshold(n(), edit.threshold));
        }
    });
    u.add_space(6.0);
    u.label(RichText::new("Bindings").strong());
    if def.bindings.is_empty() {
        widgets::hint(u, "No bindings: the action never fires.");
    }
    for (i, b) in def.bindings.iter().enumerate() {
        u.horizontal(|u| {
            if widgets::icon_button(u, icons::X, "Remove this binding").clicked() {
                ops.push(Op::RemoveBinding(n(), i));
            }
            u.label(binding_label(b, ControllerFamily::Generic));
            u.label(
                RichText::new(b.to_string())
                    .monospace()
                    .color(PALETTE.text_dim),
            );
        });
    }
    u.horizontal(|u| {
        let field = u.add(
            egui::TextEdit::singleline(&mut edit.binding)
                .hint_text(match def.kind {
                    ActionKind::Vector => "keys:W,S,A,D",
                    _ => "key:Space",
                })
                .desired_width(150.0),
        );
        let enter = entered(u, &field);
        let typed = !edit.binding.trim().is_empty();
        if (u
            .add_enabled(typed, egui::Button::new(format!("{}  Add", icons::PLUS)))
            .clicked()
            || enter)
            && typed
        {
            ops.push(Op::AddBinding(n(), edit.binding.clone()));
        }
        let record = if edit.capturing {
            RichText::new(format!("{}  Press a key…", icons::RECORD)).color(PALETTE.warning)
        } else {
            RichText::new(format!("{}  Record key", icons::RECORD))
        };
        if u.add_enabled(def.kind != ActionKind::Vector, egui::Button::new(record))
            .on_hover_text("Bind the next key pressed (Escape cancels)")
            .clicked()
        {
            edit.capturing = !edit.capturing;
        }
    });
    widgets::hint(
        u,
        "Text forms: key:Space, mouse:Left, button:South, axis:LeftX+, keyaxis:A,D, \
         keys:W,S,A,D, stick:Left~invert_y, chord:Ctrl+S.",
    );
    u.add_space(6.0);
    if u.button(RichText::new(format!("{}  Delete action", icons::TRASH)).color(PALETTE.error))
        .clicked()
    {
        ops.push(Op::Delete(n()));
    }
}

fn contexts(u: &mut Ui, edit: &mut InputActionsEdit, map: &ActionMap, ops: &mut Vec<Op>) {
    egui::CollapsingHeader::new("Contexts")
        .id_salt("input_action_contexts")
        .default_open(false)
        .show(u, |u| {
            widgets::hint(
                u,
                "Groups of actions scripts switch on and off (menus over gameplay). \
                 Higher priorities win; a consuming context hides its inputs from lower ones.",
            );
            for name in map.context_names() {
                let Some(mut c) = map.context(&name).copied() else {
                    continue;
                };
                u.horizontal(|u| {
                    let mut changed = false;
                    if widgets::icon_button(u, icons::TRASH, "Remove this context").clicked() {
                        ops.push(Op::RemoveContext(name.clone()));
                    }
                    u.label(RichText::new(&name).strong());
                    u.label("priority");
                    let r = u.add(egui::DragValue::new(&mut c.priority).range(-1000..=1000));
                    changed |= r.drag_stopped() || (r.changed() && !r.dragged());
                    changed |= u.checkbox(&mut c.enabled, "enabled at start").changed();
                    changed |= u.checkbox(&mut c.consume, "consume").changed();
                    if changed {
                        ops.push(Op::SetContext(name.clone(), c));
                    }
                });
            }
            u.horizontal(|u| {
                u.add(
                    egui::TextEdit::singleline(&mut edit.new_context)
                        .hint_text("new context")
                        .desired_width(150.0),
                );
                let typed = !edit.new_context.trim().is_empty();
                if u.add_enabled(typed, egui::Button::new(format!("{}  Add", icons::PLUS)))
                    .clicked()
                    && typed
                {
                    let name = std::mem::take(&mut edit.new_context);
                    if map.context(name.trim()).is_some() {
                        edit.error = Some(format!("a context named `{}` exists", name.trim()));
                    } else {
                        ops.push(Op::SetContext(name, ContextDef::default()));
                    }
                }
            });
        });
}

#[cfg(test)]
mod tests {
    use ember_runtime::core::input::Key;

    use super::*;
    use crate::gui::commands::Command;
    use crate::gui::harness::Harness;
    use crate::gui::state::Dialog;

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        (dir, core)
    }

    #[test]
    fn edits_reach_the_project_file_and_bad_ones_change_nothing() {
        let (dir, mut core) = project();
        let mut edit = InputActionsEdit::default();
        apply(&mut core, &mut edit, Op::NewAction("jump".into())).unwrap();
        assert_eq!(edit.selected.as_deref(), Some("jump"));
        assert_eq!(edit.rename, "jump");
        apply(
            &mut core,
            &mut edit,
            Op::AddBinding("jump".into(), "key:Space".into()),
        )
        .unwrap();
        apply(
            &mut core,
            &mut edit,
            Op::AddBinding("jump".into(), " button:South ".into()),
        )
        .unwrap();
        let map = core.input_action_map().unwrap();
        assert_eq!(bindings_summary(map.get("jump").unwrap()), "Space, South");
        let text = std::fs::read_to_string(dir.path().join("input.ron")).unwrap();
        // Refused edits: reason kept, file unchanged.
        for op in [
            Op::NewAction("jump".into()),
            Op::NewAction("bad name".into()),
            Op::AddBinding("jump".into(), "key:Space".into()),
            Op::AddBinding("jump".into(), "key:Nope".into()),
            Op::AddBinding("jump".into(), "keys:W,S,A,D".into()),
            Op::Threshold("jump".into(), 0.0),
            Op::Context("jump".into(), "menu".into()),
            Op::Interaction("jump".into(), Interaction::Hold { time: 99.0 }),
            Op::RemoveBinding("jump".into(), 7),
            Op::Delete("nope".into()),
            Op::RemoveContext("nope".into()),
        ] {
            let e = apply(&mut core, &mut edit, op.clone()).unwrap_err();
            assert_eq!(edit.error.as_deref(), Some(e.as_str()), "{op:?}");
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("input.ron")).unwrap(),
            text
        );
        // Contexts, interactions, thresholds.
        apply(
            &mut core,
            &mut edit,
            Op::SetContext("menu".into(), ContextDef::default()),
        )
        .unwrap();
        assert!(edit.error.is_none(), "a good edit clears the reason");
        apply(
            &mut core,
            &mut edit,
            Op::Context("jump".into(), "menu".into()),
        )
        .unwrap();
        assert!(apply(&mut core, &mut edit, Op::RemoveContext("menu".into())).is_err());
        apply(
            &mut core,
            &mut edit,
            Op::Interaction("jump".into(), interaction_at(1, 0.25)),
        )
        .unwrap();
        apply(&mut core, &mut edit, Op::Threshold("jump".into(), 0.75)).unwrap();
        apply(&mut core, &mut edit, Op::RemoveBinding("jump".into(), 0)).unwrap();
        let map = core.input_action_map().unwrap();
        let jump = map.get("jump").unwrap();
        assert_eq!(jump.context, "menu");
        assert_eq!(jump.interaction, Interaction::Hold { time: 0.25 });
        assert_eq!(jump.threshold, 0.75);
        assert_eq!(jump.bindings, vec![Binding::parse("button:South").unwrap()]);
        // A kind change keeps only the bindings the new kind reads.
        apply(
            &mut core,
            &mut edit,
            Op::Kind("jump".into(), ActionKind::Vector),
        )
        .unwrap();
        apply(
            &mut core,
            &mut edit,
            Op::AddBinding("jump".into(), "stick:Left~invert_y".into()),
        )
        .unwrap();
        let map = core.input_action_map().unwrap();
        assert_eq!(map.get("jump").unwrap().bindings.len(), 1);
        // Rename follows the selection; delete clears it.
        apply(
            &mut core,
            &mut edit,
            Op::Rename {
                from: "jump".into(),
                to: "move".into(),
            },
        )
        .unwrap();
        assert_eq!(edit.selected.as_deref(), Some("move"));
        apply(&mut core, &mut edit, Op::Delete("move".into())).unwrap();
        assert_eq!(edit.selected, None);
        apply(&mut core, &mut edit, Op::Context("x".into(), String::new())).unwrap_err();
        apply(&mut core, &mut edit, Op::RemoveContext("menu".into())).unwrap();
        assert!(core.input_action_map().unwrap().is_empty());
    }

    #[test]
    fn recording_takes_the_next_key_and_escape_cancels() {
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(captured_key(&[]), None);
        assert_eq!(captured_key(&[key(egui::Key::Escape)]), Some(None));
        assert_eq!(
            captured_key(&[egui::Event::Text("j".into()), key(egui::Key::J)]),
            Some(Some(Binding::Key(Key::J)))
        );
        assert_eq!(
            captured_key(&[key(egui::Key::OpenBracket)]),
            Some(Some(Binding::Key(Key::LeftBracket)))
        );
    }

    #[test]
    fn the_dialog_opens_from_the_command_and_records_a_key() {
        let mut h = Harness::new();
        crate::gui::commands::run(
            Command::InputActions,
            &h.ctx.clone(),
            &mut h.core,
            &mut h.ui,
        );
        assert_eq!(h.ui.dialog, Some(Dialog::InputActions));
        h.idle();
        h.idle();
        assert!(h.find("Input Actions").is_some());
        assert!(h.find("No actions yet.").is_some());
        // The name field has the keyboard at once: type a name, Enter adds.
        h.type_text("fire");
        h.key(egui::Key::Enter, egui::Modifiers::NONE);
        h.idle();
        assert_eq!(h.ui.input_actions.selected.as_deref(), Some("fire"));
        assert!(h.find_containing("fire  ·  no bindings").is_some());
        // Record a key: the press binds and does not reach anything else
        // (the modal re-centres on its new height first).
        h.idle();
        let record = h.find_containing("Record key").unwrap();
        h.click(record.center());
        assert!(h.ui.input_actions.capturing);
        h.idle();
        assert!(h.find_containing("Press a key").is_some());
        h.key(egui::Key::F, egui::Modifiers::NONE);
        h.idle();
        assert!(!h.ui.input_actions.capturing);
        let map = h.core.input_action_map().unwrap();
        assert_eq!(
            map.get("fire").unwrap().bindings,
            vec![Binding::Key(Key::F)]
        );
        assert!(h.find_containing("fire  ·  F").is_some());
        // Escape while recording cancels the recording, not the dialog.
        h.idle();
        let record = h.find_containing("Record key").unwrap();
        h.click(record.center());
        h.key(egui::Key::Escape, egui::Modifiers::NONE);
        assert!(!h.ui.input_actions.capturing);
        assert_eq!(h.ui.dialog, Some(Dialog::InputActions));
        // The dialog keeps its size from frame to frame; then Close.
        h.idle();
        let close = h.find("Close").unwrap();
        h.idle();
        assert_eq!(h.find("Close"), Some(close), "the modal does not grow");
        let close = h.find("Close").unwrap();
        h.click(close.center());
        assert_eq!(h.ui.dialog, None);
    }
}

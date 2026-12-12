//! The Script section of the inspector: an entity's ordered script list,
//! each script's exported fields, and its Events (signal connections).
//!
//! An entity runs several scripts the way a Unity object carries several
//! behaviours: each one is its own card-like block with its file, an
//! Enabled switch, move up/down and remove buttons and its own fields
//! (two scripts may both export `speed` without clashing). Scripts run in
//! list order, so the order is shown and editable.
//!
//! The Events block is the inspector half of Godot's signal wiring: for
//! each `signal` the script declares it lists the connections (target
//! entity, one of the target's `pub fn`s that fits the signal, constant
//! arguments) and offers only functions that fit, so a connection made
//! here cannot be ill-typed when it is made. Scripts change afterwards, so
//! every connection is checked again each time it is shown, and one that
//! no longer works says why (the running game warns about it once, too).
//!
//! The section edits the inspector's copy of the component, so every
//! change is part of the inspector's undo step; adding a script goes
//! through [`super::commands::attach_script`] (its own undo step, with the
//! tags and body a template needs).

use egui::{RichText, Ui};
use ember_runtime::bindings::{field_value, value_to_field};
use ember_runtime::core::{EntityId, FieldValue, Script, ScriptEntry, SignalConnection};
use spark::{Type, Value};

use super::icons;
use super::inspector::{InspectorAction, unset_entity_note, value_edit};
use super::mixed;
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets::{self, row, row_with_tip};
use crate::core::EditorCore;
use crate::core::script_list::{
    ConnectableFn, MAX_CONNECTIONS_PER_SCRIPT, MAX_SCRIPTS_PER_ENTITY, default_arg, field_type,
};

/// A script field edited while the game runs: `(script position, field,
/// value)`, written to the running instance after the inspector is drawn.
pub type LiveField = (usize, String, Value);

/// A change to the order of the list, applied after it is drawn.
enum ListOp {
    Remove(usize),
    Move(usize, usize),
}

/// Draws the Script component. Returns whether it changed.
pub(super) fn script_ui(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    script: &mut Script,
    ctx: &mut FieldCtx<'_>,
    live: &mut Vec<LiveField>,
    actions: &mut Vec<InspectorAction>,
) -> bool {
    let mut entries = script.entries();
    let n = entries.len();
    let mut changed = false;
    let mut op = None;
    for (i, entry) in entries.iter_mut().enumerate() {
        u.push_id(("script_entry", i), |u| {
            if n > 1 {
                if i > 0 {
                    u.add_space(4.0);
                    u.separator();
                }
                if let Some(o) = entry_header(u, entry, i, n) {
                    op = Some(o);
                }
            }
            changed |= entry_ui(u, core, id, i, n, entry, ctx, live, actions);
        });
    }
    if let Some(o) = op {
        match o {
            ListOp::Remove(i) => {
                entries.remove(i);
            }
            ListOp::Move(from, to) => {
                let e = entries.remove(from);
                entries.insert(to, e);
            }
        }
        changed = true;
    }
    if n > 0 && !entries.first().is_some_and(|e| e.path.is_empty() && n == 1) {
        u.add_space(4.0);
        if let Some(a) = add_script_button(u, core, ctx, &entries) {
            actions.push(a);
        }
    }
    if changed {
        script.set_entries(entries);
    }
    changed
}

/// The title line of one script of a list: its position and file name,
/// and the move and remove buttons.
fn entry_header(u: &mut Ui, entry: &ScriptEntry, i: usize, n: usize) -> Option<ListOp> {
    let mut op = None;
    u.horizontal(|u| {
        let name = if entry.path.is_empty() {
            "(no file)".to_string()
        } else {
            entry
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&entry.path)
                .to_string()
        };
        u.label(
            RichText::new(format!("{}  {}. {name}", icons::FILE_CODE, i + 1))
                .strong()
                .color(if entry.disabled {
                    PALETTE.text_faint
                } else {
                    PALETTE.text
                }),
        )
        .on_hover_text("Scripts run in list order: this one's hooks run after the ones above.");
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            if widgets::icon_button(u, icons::X, "Remove this script").clicked() {
                op = Some(ListOp::Remove(i));
            }
            u.add_enabled_ui(i + 1 < n, |u| {
                if widgets::icon_button(u, icons::ARROW_DOWN, "Move down (runs later)").clicked() {
                    op = Some(ListOp::Move(i, i + 1));
                }
            });
            u.add_enabled_ui(i > 0, |u| {
                if widgets::icon_button(u, icons::ARROW_UP, "Move up (runs earlier)").clicked() {
                    op = Some(ListOp::Move(i, i - 1));
                }
            });
        });
    });
    op
}

/// One script of the list: file, Enabled, fields and Events.
#[allow(clippy::too_many_arguments)]
fn entry_ui(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    index: usize,
    count: usize,
    entry: &mut ScriptEntry,
    ctx: &mut FieldCtx<'_>,
    live: &mut Vec<LiveField>,
    actions: &mut Vec<InspectorAction>,
) -> bool {
    let mut c = false;
    let mut p = (!entry.path.is_empty()).then(|| entry.path.clone());
    if row(u, "Script", |u| {
        reflect::asset_field_where(u, ("script", id.0, index), &mut p, &[".spk"], ctx, &|f| {
            !core.is_module_script(f)
        })
    }) {
        entry.path = p.unwrap_or_default();
        entry.fields.clear();
        c = true;
    }
    u.horizontal(|u| {
        u.add_space(widgets::label_width(u.available_width()) + 6.0);
        if !entry.path.is_empty() {
            if u.small_button(format!("{}  Edit", icons::PENCIL_SIMPLE))
                .clicked()
            {
                actions.push(InspectorAction::OpenScript(entry.path.clone()));
            }
        } else if count == 1
            && u.small_button(format!("{}  New script…", icons::FILE_PLUS))
                .clicked()
        {
            actions.push(InspectorAction::NewScript);
        }
    });
    c |= row_with_tip(u, "Enabled", Some("Disabled scripts don't run."), |u| {
        let mut en = !entry.disabled;
        let ch = widgets::checkbox(u, &mut en).changed();
        entry.disabled = !en;
        ch
    });
    if entry.path.is_empty() {
        return c;
    }
    let errors = core.script_compile_errors(&entry.path);
    if let Some(first) = errors.first() {
        compile_error_banner(u, &entry.path, first, errors.len(), actions);
        if !core.is_playing() {
            // Its fields are unknown until it compiles: the "declare export
            // var" hint would only mislead.
            return c;
        }
    }
    c |= fields_ui(u, core, id, index, entry, ctx, live);
    c |= events_ui(u, core, id, index, entry, ctx);
    c
}

/// A script that does not compile: it does not run, so the card says so in
/// red with its first error and a button that opens the script there (the
/// console lists every error too).
fn compile_error_banner(
    u: &mut Ui,
    path: &str,
    first: &ember_runtime::ScriptDiagnostic,
    count: usize,
    actions: &mut Vec<InspectorAction>,
) {
    let file = path.rsplit('/').next().unwrap_or(path);
    let head = if count == 1 {
        format!("{}  {file} has an error and does not run", icons::WARNING)
    } else {
        format!(
            "{}  {file} has {count} errors and does not run",
            icons::WARNING
        )
    };
    egui::Frame::new()
        .fill(PALETTE.error.gamma_multiply(0.15))
        .stroke(egui::Stroke::new(1.0, PALETTE.error.gamma_multiply(0.6)))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(u, |u| {
            u.set_width(u.available_width());
            u.label(RichText::new(head).color(PALETTE.error).strong());
            u.label(
                RichText::new(format!("Line {}: {}", first.line, first.message))
                    .color(PALETTE.text),
            );
            if u.button(format!(
                "{}  Open at line {}",
                icons::PENCIL_SIMPLE,
                first.line
            ))
            .on_hover_text("Open the script at its first error (the Console lists them all)")
            .clicked()
            {
                actions.push(InspectorAction::OpenScriptAt(
                    path.to_string(),
                    first.line as usize,
                    first.col as usize,
                ));
            }
        });
    u.add_space(2.0);
}

/// A script's exported fields (the running values in play mode).
fn fields_ui(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    index: usize,
    entry: &mut ScriptEntry,
    ctx: &mut FieldCtx<'_>,
    live: &mut Vec<LiveField>,
) -> bool {
    let mut c = false;
    let exports = core.script_exports(&entry.path);
    if exports.is_empty() {
        if core.is_playing() {
            state_machine_cards(u, core, id, index);
            runtime_variables(u, core, id, index);
            return false;
        }
        if core
            .script_interface(&entry.path)
            .is_none_or(|i| i.signals.is_empty())
        {
            widgets::hint(
                u,
                "Declare `export var name: type = value` in the script to edit values here.",
            );
        }
        return false;
    }
    u.add_space(2.0);
    u.label(
        RichText::new(if core.is_playing() {
            format!("{}  Fields (live)", icons::PLAY)
        } else {
            format!("{}  Fields", icons::SLIDERS_HORIZONTAL)
        })
        .color(PALETTE.text_dim),
    );
    // Entity fields the code uses: unset, they are a bug waiting to
    // happen (`target.send(...)` reaches no one), so they say so.
    let used_entities = core.script_used_entity_exports(&entry.path);
    let unset_note = |u: &mut Ui, name: &str, v: &Value| {
        if matches!(v, Value::Entity(e) if *e == spark::INVALID_ENTITY)
            && used_entities.contains(name)
        {
            unset_entity_note(u, name);
        }
    };
    if let Some(play) = &core.play {
        let running = play.sim.state.script_exports_at(id, index);
        for e in &exports {
            let Some(mut v) = running
                .iter()
                .find(|(n, _)| *n == e.name)
                .map(|(_, v)| v.clone())
            else {
                continue;
            };
            if value_edit(u, id, &e.name, &e.ty, e.asset.as_deref(), &mut v, ctx) {
                live.push((index, e.name.clone(), v.clone()));
            }
            unset_note(u, &e.name, &v);
            handle_note(u, core, &e.ty, &v);
        }
        state_machine_cards(u, core, id, index);
        runtime_variables(u, core, id, index);
        return false;
    }
    for e in &exports {
        let stored = entry
            .fields
            .get(&e.name)
            .map(|f| (f.clone(), field_value(f).coerce_export(&e.ty)));
        let mut v = stored
            .as_ref()
            .and_then(|(_, v)| v.clone())
            .unwrap_or_else(|| e.default.clone());
        let overridden = entry.fields.contains_key(&e.name);
        u.horizontal(|u| {
            let w = u.available_width();
            u.vertical(|u| {
                u.set_width(w - if overridden { 26.0 } else { 0.0 });
                if value_edit(u, id, &e.name, &e.ty, e.asset.as_deref(), &mut v, ctx)
                    && let Some(f) = value_to_field(&v)
                {
                    entry.fields.insert(e.name.clone(), f);
                    c = true;
                }
            });
            // No taller than the row, so setting a value never moves the
            // fields below it.
            let row_h = u.spacing().interact_size.y;
            if overridden
                && u.add_sized(
                    [22.0, row_h],
                    // Not the prefab revert arrow (a counter-clockwise
                    // arrow in the prefab colour): testers mixed them up.
                    egui::Button::new(
                        RichText::new(icons::ARROW_U_UP_LEFT)
                            .size(13.0)
                            .color(PALETTE.text_dim),
                    )
                    .frame(false),
                )
                .on_hover_text(script_default_tip(&e.default))
                .clicked()
            {
                entry.fields.remove(&e.name);
                c = true;
            }
        });
        if let Some((f, None)) = &stored {
            problem_note(u, &stale_field_note(f, &e.ty));
        }
        unset_note(u, &e.name, &v);
        handle_note(u, core, &e.ty, &v);
    }
    let before = entry.fields.len();
    entry
        .fields
        .retain(|k, _| exports.iter().any(|e| &e.name == k));
    c |= entry.fields.len() != before;
    c
}

/// Why a saved field value no longer fits its variable (the script's
/// default shows and runs instead): an enum variant renamed or removed, a
/// type changed in the script.
pub fn stale_field_note(f: &FieldValue, ty: &Type) -> String {
    match (f, ty) {
        (FieldValue::Str(s), Type::Enum(e)) => format!(
            "The scene stores `{s}`, which is no longer a variant of `{}`; the default is used until you pick one.",
            e.name()
        ),
        _ => format!(
            "The scene stores {}, which does not fit a `{ty}`; the default is used until you set the field.",
            field_value(f)
        ),
    }
}

/// The script's state machines (`ember/state_machine.spk`) while the game
/// runs: each one's state, time in it and latest transitions.
fn state_machine_cards(u: &mut Ui, core: &EditorCore, id: EntityId, index: usize) {
    let Some(play) = &core.play else {
        return;
    };
    let now = play.sim.state.time.elapsed;
    for m in core
        .state_machines(Some(id))
        .into_iter()
        .filter(|m| m.index == index)
    {
        super::debugger::machine_card(u, m, now);
    }
}

/// The script's other variables while the game runs (`pub var`, private
/// `var`s and `let`s, everything but the exports above), read-only and
/// live: watching `hp` or `state` change needs no `print` and no
/// breakpoint (Unity's debug inspector, Godot's remote tree).
fn runtime_variables(u: &mut Ui, core: &EditorCore, id: EntityId, index: usize) {
    let Some(play) = &core.play else {
        return;
    };
    let vars: Vec<_> = play
        .sim
        .state
        .script_variables_at(id, index)
        .into_iter()
        .filter(|v| !v.exported)
        .collect();
    if vars.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(
        RichText::new(format!(
            "{}  Variables ({}, read-only)",
            icons::EYE,
            vars.len()
        ))
        .color(PALETTE.text_dim),
    )
    .id_salt(("script_runtime_vars", id.0, index))
    .default_open(true)
    .show(u, |u| {
        let base = egui::Id::unique(("script_runtime_vars_rows", id.0, index));
        for (i, v) in vars.iter().enumerate() {
            let kind = match (v.public, v.mutable) {
                (true, true) => "pub var",
                (true, false) => "pub let",
                (false, true) => "var",
                (false, false) => "let",
            };
            let node: ember_runtime::scripts::DebugVar =
                spark::VarNode::build(&v.name, Some(&format!("{kind} {}", v.ty)), &v.value).into();
            super::debugger::var_tree(u, &node, base.with(i));
        }
    })
    .header_response
    .on_hover_text(
        "Every other variable of the running script, updated each frame. Only `export var`s are edited here; the debugger can change the others while paused.",
    );
}

/// The warning under a script-handle field (`export var door: door`)
/// whose entity does not run that script: `door.open()` would fail.
fn handle_note(u: &mut Ui, core: &EditorCore, ty: &Type, v: &Value) {
    let (Type::Script(st), Value::Entity(e)) = (ty, v) else {
        return;
    };
    if *e == spark::INVALID_ENTITY {
        return;
    }
    let world = core.active_world();
    let target = EntityId(*e);
    if !world.contains(target) {
        return;
    }
    let runs = world
        .get::<Script>(target)
        .is_some_and(|s| s.index_of(st.path()).is_some());
    if !runs {
        let file = st.path().rsplit('/').next().unwrap_or(st.path());
        problem_note(
            u,
            &format!(
                "\"{}\" does not run {file}: pick an entity that does",
                world.name(target)
            ),
        );
    }
}

/// The Events block: the script's signals and their connections.
fn events_ui(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    index: usize,
    entry: &mut ScriptEntry,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let interface = core.script_interface(&entry.path);
    let signals = interface
        .as_ref()
        .map(|i| i.signals.clone())
        .unwrap_or_default();
    if signals.is_empty() && entry.connections.is_empty() {
        return false;
    }
    let mut c = false;
    u.add_space(4.0);
    u.label(RichText::new(format!("{}  Events", icons::LINK)).color(PALETTE.text_dim))
        .on_hover_text(
            "When the script emits a signal, the connected functions run (in this order), \
             after the code that emitted it finishes.",
        );
    let others = differing_connections(core, id, index, entry);
    if !others.is_empty() {
        // Several objects wired differently: show each one's connections
        // instead of pretending they share the primary's (editing them
        // here would copy one object's targets onto the others).
        mixed_events(u, core, id, entry, &others, &signals);
        return false;
    }
    let mut remove: Option<usize> = None;
    for sig in &signals {
        u.push_id(("signal", &sig.name), |u| {
            u.horizontal(|u| {
                // The button first (right-aligned), then the signature in
                // what is left, cut with "…" (the whole on hover): a long
                // signature never widens the inspector past its edge and
                // pushes the button out of sight.
                let signature = format!("{}{}", sig.name, sig.signature());
                u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                    let full = entry.connections.len() >= MAX_CONNECTIONS_PER_SCRIPT;
                    if u.add_enabled(
                        !full,
                        egui::Button::new(format!("{}  Connect", icons::PLUS)).small(),
                    )
                    .on_hover_text(
                        "Run a function of another entity's script when this signal is emitted",
                    )
                    .clicked()
                    {
                        entry.connections.push(SignalConnection {
                            signal: sig.name.clone(),
                            target: EntityId::INVALID,
                            script: String::new(),
                            function: String::new(),
                            args: Vec::new(),
                        });
                        c = true;
                    }
                    u.with_layout(egui::Layout::left_to_right(egui::Align::Center), |u| {
                        u.add(egui::Label::new(RichText::new(&signature).monospace()).truncate())
                            .on_hover_text(&signature);
                    });
                });
            });
            let signal_types = sig.param_types();
            for (k, conn) in entry.connections.iter_mut().enumerate() {
                if conn.signal != sig.name {
                    continue;
                }
                u.push_id(("connection", k), |u| {
                    let (ch, rm) = connection_ui(u, core, id, index, &signal_types, conn, ctx);
                    c |= ch;
                    if rm {
                        remove = Some(k);
                    }
                    if let Some(problem) = core.connection_problem(&entry.path, conn) {
                        problem_note(u, &problem);
                    }
                });
            }
        });
    }
    // Connections of signals the script no longer declares.
    for (k, conn) in entry.connections.iter().enumerate() {
        if signals.iter().any(|s| s.name == conn.signal) {
            continue;
        }
        u.horizontal(|u| {
            u.label(
                RichText::new(format!(
                    "{}  {} → {}",
                    icons::WARNING,
                    conn.signal,
                    if conn.function.is_empty() {
                        "?"
                    } else {
                        &conn.function
                    }
                ))
                .color(PALETTE.warning),
            )
            .on_hover_text(if interface.is_some() {
                format!("The script no longer declares `signal {}`.", conn.signal)
            } else {
                "The script does not compile; fix it to check this connection.".to_string()
            });
            if widgets::icon_button(u, icons::X, "Remove this connection").clicked() {
                remove = Some(k);
            }
        });
    }
    if let Some(k) = remove {
        entry.connections.remove(k);
        c = true;
    }
    c
}

/// The other selected objects whose connections of script `index` differ
/// from `entry`'s (the primary `id`'s), with theirs (`None`: that object
/// does not run this script there). Empty when one object is selected or
/// all of them are wired alike.
pub fn differing_connections(
    core: &EditorCore,
    id: EntityId,
    index: usize,
    entry: &ScriptEntry,
) -> Vec<(EntityId, Option<Vec<SignalConnection>>)> {
    let sel = core.selection.ids();
    if sel.len() < 2 || !sel.contains(&id) {
        return Vec::new();
    }
    let world = core.active_world();
    let theirs: Vec<(EntityId, Option<Vec<SignalConnection>>)> = sel
        .iter()
        .filter(|&&o| o != id && world.contains(o))
        .map(|&o| {
            let e = world
                .get::<Script>(o)
                .and_then(|s| s.entries().into_iter().nth(index))
                .filter(|e| e.path == entry.path)
                .map(|e| e.connections);
            (o, e)
        })
        .collect();
    if theirs
        .iter()
        .all(|(_, c)| c.as_ref() == Some(&entry.connections))
    {
        return Vec::new();
    }
    theirs
}

/// The Events of several objects wired differently: per signal, each
/// object's connections (a button selects the object to edit them).
fn mixed_events(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    entry: &ScriptEntry,
    others: &[(EntityId, Option<Vec<SignalConnection>>)],
    signals: &[spark::SignalInfo],
) {
    let world = core.active_world();
    let path = |e: EntityId| crate::core::connections::entity_path(world, e);
    widgets::hint(
        u,
        &format!(
            "{}  The {} selected objects are connected differently. Select one to change its connections.",
            mixed::DASH,
            others.len() + 1
        ),
    );
    let all: Vec<(EntityId, Option<&Vec<SignalConnection>>)> =
        std::iter::once((id, Some(&entry.connections)))
            .chain(others.iter().map(|(o, c)| (*o, c.as_ref())))
            .collect();
    let mut names: Vec<String> = signals.iter().map(|s| s.name.clone()).collect();
    for (_, c) in &all {
        for conn in c.iter().flat_map(|c| c.iter()) {
            if !names.contains(&conn.signal) {
                names.push(conn.signal.clone());
            }
        }
    }
    for name in names {
        u.push_id(("mixed_signal", &name), |u| {
            u.label(RichText::new(format!("{name}()")).monospace());
            for (who, conns) in &all {
                let text = match conns {
                    None => "doesn't run this script here".to_string(),
                    Some(list) => {
                        let mine: Vec<String> = list
                            .iter()
                            .filter(|c| c.signal == name)
                            .map(|c| {
                                let f = if c.function.is_empty() {
                                    "?"
                                } else {
                                    &c.function
                                };
                                if c.target.is_valid() {
                                    format!("{} .{f}()", path(c.target))
                                } else {
                                    format!("(no target) .{f}()")
                                }
                            })
                            .collect();
                        if mine.is_empty() {
                            "not connected".to_string()
                        } else {
                            mine.join(", ")
                        }
                    }
                };
                u.horizontal_wrapped(|u| {
                    u.add_space(12.0);
                    if u.add(egui::Button::new(RichText::new(path(*who)).small()).frame(false))
                        .on_hover_text("Select this object to edit its connections")
                        .clicked()
                    {
                        request_select(u.ctx(), *who);
                    }
                    u.label(
                        RichText::new(format!("{}  {text}", icons::ARROW_RIGHT))
                            .small()
                            .color(PALETTE.text_dim),
                    );
                });
            }
        });
    }
}

/// One connection: target entity, function, constant arguments. Returns
/// `(changed, remove)`.
fn connection_ui(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    index: usize,
    signal: &[Type],
    conn: &mut SignalConnection,
    ctx: &mut FieldCtx<'_>,
) -> (bool, bool) {
    let mut c = false;
    let mut remove = false;
    u.horizontal(|u| {
        u.add_space(12.0);
        u.label(RichText::new(icons::ARROW_RIGHT).color(PALETTE.text_faint));
        let mut sel = conn.target.is_valid().then_some(conn.target);
        let w = (u.available_width() - 52.0).max(60.0);
        u.allocate_ui(egui::vec2(w, super::theme::ROW_HEIGHT), |u| {
            if reflect::entity_field(u, ("signal_target", id.0, index), &mut sel, ctx) {
                conn.target = sel.unwrap_or(EntityId::INVALID);
                c = true;
            }
        });
        let world = core.active_world();
        let exists = conn.target.is_valid() && world.contains(conn.target);
        let path = crate::core::connections::entity_path(world, conn.target);
        if u.add_enabled(
            exists,
            egui::Button::new(icons::ARROW_SQUARE_OUT).frame(false),
        )
        .on_hover_text(format!("Select the target: {path} (#{})", conn.target.0))
        .clicked()
        {
            request_select(u.ctx(), conn.target);
        }
        if widgets::icon_button(u, icons::X, "Remove this connection").clicked() {
            remove = true;
        }
    });
    if !conn.target.is_valid() {
        return (c, remove);
    }
    let choices = core.signal_function_choices(conn.target, signal);
    u.horizontal(|u| {
        u.add_space(30.0);
        let shown = if conn.function.is_empty() {
            "Pick a function…".to_string()
        } else {
            format!("{}()", conn.function)
        };
        egui::ComboBox::from_id_salt(("signal_fn", id.0, index))
            .selected_text(shown)
            .truncate()
            .width(u.available_width())
            .show_ui(u, |u| {
                if choices.is_empty() {
                    u.label(
                        RichText::new(
                            "No `pub fn` of this entity's scripts fits: declare one that takes the \
                             signal's values (or nothing).",
                        )
                        .color(PALETTE.text_faint),
                    );
                }
                for choice in &choices {
                    let file = choice.script.rsplit('/').next().unwrap_or(&choice.script);
                    let label = format!(
                        "{}{}   ({file})",
                        choice.function.name,
                        choice.function.signature()
                    );
                    let picked = conn.function == choice.function.name
                        && (conn.script.is_empty() || conn.script == choice.script);
                    if u.selectable_label(picked, label).clicked() {
                        pick_function(conn, choice, signal, &choices);
                        c = true;
                    }
                }
            });
    });
    // Constant arguments, named after the function's parameters.
    if !conn.args.is_empty() {
        let params = choices
            .iter()
            .find(|f| {
                f.function.name == conn.function
                    && (conn.script.is_empty() || f.script == conn.script)
            })
            .map(|f| f.function.params.clone())
            .unwrap_or_default();
        let first_bound = params.len().saturating_sub(conn.args.len());
        for (a, arg) in conn.args.iter_mut().enumerate() {
            let name = params
                .get(first_bound + a)
                .map_or_else(|| format!("arg_{}", a + 1), |(n, _)| n.clone());
            let ty = field_type(arg);
            let mut v = field_value(arg);
            u.push_id(("arg", a), |u| {
                u.indent(("arg_indent", a), |u| {
                    if value_edit(u, id, &name, &ty, None, &mut v, ctx)
                        && let Some(f) = value_to_field(&v)
                    {
                        *arg = f;
                        c = true;
                    }
                });
            });
        }
    }
    (c, remove)
}

/// Points a connection at a function from the picker: the function's
/// script is named only when another script of the target has a function
/// of the same name, and constant arguments are made for the parameters
/// the signal does not fill (kept when they already fit).
fn pick_function(
    conn: &mut SignalConnection,
    choice: &ConnectableFn,
    signal: &[Type],
    choices: &[ConnectableFn],
) {
    conn.function = choice.function.name.clone();
    let ambiguous = choices
        .iter()
        .any(|f| f.function.name == choice.function.name && f.script != choice.script);
    conn.script = if ambiguous {
        choice.script.clone()
    } else {
        String::new()
    };
    let params = choice.function.param_types();
    let bound: &[Type] = if choice.takes_signal_values {
        &params[signal.len().min(params.len())..]
    } else {
        &params
    };
    let fits = conn.args.len() == bound.len()
        && conn.args.iter().zip(bound).all(|(a, t)| {
            field_type(a) == *t || matches!((a, t), (FieldValue::Entity(_), Type::Script(_)))
        });
    if !fits {
        conn.args = bound.iter().filter_map(default_arg).collect();
    }
}

/// Id of the "select this entity" request a connection row leaves for the
/// inspector (which owns the selection) to act on after drawing.
fn select_request_id() -> egui::Id {
    egui::Id::unique("inspector_select_request")
}

/// Asks the inspector to select `id` once it has drawn this frame.
fn request_select(ctx: &egui::Context, id: EntityId) {
    ctx.data_mut(|d| d.insert_temp(select_request_id(), id));
}

/// The entity a connection row asked to select this frame, if any.
pub fn take_select_request(ctx: &egui::Context) -> Option<EntityId> {
    ctx.data_mut(|d| d.remove_temp::<EntityId>(select_request_id()))
}

/// The yellow line under a connection that cannot work.
fn problem_note(u: &mut Ui, problem: &str) {
    u.horizontal_wrapped(|u| {
        u.add_space(30.0);
        u.label(
            RichText::new(format!("{}  {problem}", icons::WARNING))
                .small()
                .color(PALETTE.warning),
        );
    });
}

/// The "Add Script" button under the list: a project script, or a new one.
/// Only scripts that can run on an entity are offered (modules, files of
/// shared functions and types, are imported instead); a search field
/// filters them, Up/Down and Enter pick one.
fn add_script_button(
    u: &mut Ui,
    core: &EditorCore,
    ctx: &FieldCtx<'_>,
    entries: &[ScriptEntry],
) -> Option<InspectorAction> {
    let mut picked = None;
    let full = entries.len() >= MAX_SCRIPTS_PER_ENTITY;
    u.vertical_centered(|u| {
        let resp = u
            .add_enabled(
                !full,
                egui::Button::new(format!("{}  Add Script", icons::PLUS))
                    .min_size(egui::vec2(u.available_width().min(220.0), 22.0)),
            )
            .on_hover_text("Run another script on this entity (after the ones above)");
        let popup_id = u.make_persistent_id("add_script_popup");
        if resp.clicked() {
            // Each opening starts with an empty search.
            u.data_mut(|d| d.remove_temp::<String>(popup_id.with("search")));
        }
        egui::Popup::from_toggle_button_response(&resp)
            .id(popup_id)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .width(260.0)
            .show(|u| {
                if u.button(format!("{}  New script…", icons::FILE_PLUS))
                    .clicked()
                {
                    picked = Some(InspectorAction::NewScript);
                    egui::Popup::close_id(u.ctx(), popup_id);
                }
                let search_id = popup_id.with("search");
                let mut q: String =
                    u.data_mut(|d| d.get_temp::<String>(search_id).unwrap_or_default());
                widgets::search_field(u, &mut q, "Search scripts").request_focus();
                u.data_mut(|d| d.insert_temp(search_id, q.clone()));
                u.separator();
                let ql = q.to_lowercase();
                let (scripts, modules): (Vec<&String>, Vec<&String>) = ctx
                    .files
                    .iter()
                    .filter(|f| f.ends_with(".spk"))
                    .partition(|f| !core.is_module_script(f));
                // Scripts already on the entity stay listed (greyed out)
                // but are skipped by the keyboard.
                let shown: Vec<&String> = scripts
                    .into_iter()
                    .filter(|f| ql.is_empty() || f.to_lowercase().contains(&ql))
                    .collect();
                let choosable: Vec<&String> = shown
                    .iter()
                    .copied()
                    .filter(|f| !entries.iter().any(|e| &e.path == *f))
                    .collect();
                let (highlight, enter) =
                    widgets::picker_keys(u, popup_id, &q, choosable.len());
                let lit = highlight.and_then(|i| choosable.get(i)).copied();
                if enter && let Some(f) = lit {
                    picked = Some(InspectorAction::AddScript(f.clone()));
                    egui::Popup::close_id(u.ctx(), popup_id);
                }
                egui::ScrollArea::vertical().max_height(280.0).show(u, |u| {
                    for f in &shown {
                        let present = entries.iter().any(|e| &e.path == *f);
                        let r = u
                            .add_enabled(
                                !present,
                                egui::Button::selectable(
                                    lit == Some(*f),
                                    format!("{}  {f}", icons::FILE_CODE),
                                )
                                .frame_when_inactive(false),
                            )
                            .on_disabled_hover_text("Already on this entity");
                        if lit == Some(*f) {
                            r.scroll_to_me(None);
                        }
                        if r.clicked() {
                            picked = Some(InspectorAction::AddScript((*f).clone()));
                            egui::Popup::close_id(u.ctx(), popup_id);
                        }
                    }
                    if shown.is_empty() {
                        u.label(
                            RichText::new(if q.is_empty() {
                                "No scripts in the project yet"
                            } else {
                                "No matching scripts"
                            })
                            .color(PALETTE.text_faint),
                        );
                    }
                    if !modules.is_empty() {
                        u.label(
                            RichText::new(format!(
                                "{} module{} not listed: {} only shared functions and types (import {} instead)",
                                modules.len(),
                                if modules.len() == 1 { "" } else { "s" },
                                if modules.len() == 1 { "it declares" } else { "they declare" },
                                if modules.len() == 1 { "it" } else { "them" },
                            ))
                            .small()
                            .color(PALETTE.text_faint),
                        )
                        .on_hover_text(
                            modules
                                .iter()
                                .map(|m| m.as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                    }
                });
            });
    });
    picked
}

/// A Script component's JSON with every exported field the entity leaves at the
/// script's default filled in with that default, so that two entities can be
/// compared by the values their scripts actually get (one storing `90` and one
/// using the default `90` are the same).
pub(super) fn effective_json(core: &EditorCore, json: &serde_json::Value) -> serde_json::Value {
    let mut out = json.clone();
    let fill = |entry: &mut serde_json::Value| {
        let Some(path) = entry
            .get("path")
            .and_then(|p| p.as_str())
            .map(str::to_string)
        else {
            return;
        };
        if path.is_empty() {
            return;
        }
        let Some(obj) = entry.as_object_mut() else {
            return;
        };
        let fields = obj
            .entry("fields")
            .or_insert_with(|| serde_json::Value::Object(Default::default()));
        let Some(fields) = fields.as_object_mut() else {
            return;
        };
        for e in core.script_exports(&path) {
            if !fields.contains_key(&e.name)
                && let Some(f) = value_to_field(&e.default)
                && let Ok(j) = serde_json::to_value(f)
            {
                fields.insert(e.name.clone(), j);
            }
        }
    };
    fill(&mut out);
    if let Some(more) = out.get_mut("more").and_then(|m| m.as_array_mut()) {
        for entry in more {
            fill(entry);
        }
    }
    out
}

/// The tooltip of a script field's reset button: what the field goes back
/// to, and that it is the script's value (not a prefab's).
pub fn script_default_tip(default: &Value) -> String {
    let shown = match default {
        Value::Str(s) if s.is_empty() => "empty".to_string(),
        other => other.to_string(),
    };
    format!("Reset to the script's default: {shown} (the value written in the script file)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reset_tip_names_the_scripts_default() {
        let tip = script_default_tip(&Value::Float(6.0));
        assert!(
            tip.contains("script's default: 6") && tip.contains("script file"),
            "{tip}"
        );
        assert!(script_default_tip(&Value::str("")).contains("empty"));
    }
}

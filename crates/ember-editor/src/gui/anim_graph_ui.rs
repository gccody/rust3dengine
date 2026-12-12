//! The animation graph panel: one dock tab per `.animgraph.ron` file, laid out like the
//! state machine editors animators know from Unreal and Unity.
//!
//! * **Parameters** (left column): add, rename, retype and give defaults to the values
//!   scripts set. In play mode the column shows the debugged character's live values,
//!   which can be changed (and triggers fired) from here.
//! * **Canvas** (centre): the layer's state machine. Drag states to move them, the wheel
//!   zooms around the pointer, dragging empty space (or the middle button) pans, F frames
//!   everything. Shift+drag from a node to another draws a transition (or right-click →
//!   Make Transition, then click the target). Delete removes the selection.
//! * **Details** (right column): what is selected. States edit their motion (a clip, or a
//!   1D/2D blend space with a visual editor that previews the blend at a point and can pose
//!   the model), speed, looping and notifies on the clip's timeline; transitions edit their
//!   conditions, crossfade, exit time and priority; with nothing selected the column edits
//!   the layer (weight, additive, bone mask, entry state) and lists the graph's problems.
//!
//! Edits are written when the interaction that made them ends (pointer released, text
//! field left), as one undo step each ([`EditorCore::write_anim_graph`]); in play mode a
//! write reloads the graph into the running game, so transitions can be tuned live. The
//! panel reloads the file when it changes on disk (an undo, a script, another program).
//!
//! In play mode the canvas debugs one character using the graph (picked in the tool bar):
//! its current state is highlighted with its loop progress, a running crossfade shows its
//! progress along the transition's arrow, and blend spaces show where the parameters
//! currently sit. The geometry and edit operations live in [`super::anim_graph_view`].

use std::time::SystemTime;

use egui::{
    Align2, Color32, CornerRadius, FontId, Key, PointerButton, Pos2, Rect, RichText, Sense, Shape,
    Stroke, StrokeKind, Ui, pos2, vec2,
};
use ember_runtime::anim_graph::GraphSnapshot;
use ember_runtime::core::anim_graph::{
    ANY_STATE, AnimCondition, AnimGraph, AnimMotion, AnimParameter, BlendPoint1D, BlendPoint2D,
    ConditionOp, GraphIssue, MAX_CONDITIONS, MAX_EXIT_TIME, MAX_GRAPH_BLEND_POINTS,
    MAX_GRAPH_LAYERS, MAX_NAME_LEN, MAX_PARAMETERS, MAX_STATE_SPEED, MAX_TRANSITION_DURATION,
    ParamKind, graph_path,
};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec2 as GVec2;
use ember_runtime::core::{AnimationEvent, EntityId};
use ember_runtime::ember_animation::{BlendPoint, BlendSpace};

use super::anim_graph_view::{
    self as view, BlendPlot, GraphView, LINE_GRAB, Node, Selection, transition_summary, trim,
};
use super::icons;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::widgets::{self, row, row_with_tip};
use crate::core::EditorCore;

/// Colour of the Entry node.
const ENTRY_COLOR: Color32 = Color32::from_rgb(0x3d, 0x7a, 0x4a);
/// Colour of the Any State node.
const ANY_COLOR: Color32 = Color32::from_rgb(0x2f, 0x6f, 0x80);
/// Colour of the layer's entry state's marker stripe.
const ENTRY_STATE_COLOR: Color32 = Color32::from_rgb(0xe0, 0x8a, 0x3c);

/// An open animation graph and the panel's state for it.
#[derive(Debug, Default)]
pub struct GraphDoc {
    /// Normalized graph path.
    pub path: String,
    /// The graph as edited (`None` when it could not be read).
    pub graph: Option<AnimGraph>,
    /// The graph as last read or written.
    saved: Option<AnimGraph>,
    /// Modification time of the file when last read or written.
    modified: Option<SystemTime>,
    /// Whether the file was read at least once.
    loaded: bool,
    /// Why the file could not be read or written.
    pub error: Option<String>,
    /// The graph's problems after the last read or write.
    pub issues: Vec<GraphIssue>,
    /// Shown layer.
    pub layer: usize,
    /// What the details column shows.
    pub selection: Selection,
    /// Pan and zoom per layer (`None`: frame everything on the next draw).
    views: Vec<Option<GraphView>>,
    /// The canvas drag in progress.
    drag: Option<CanvasDrag>,
    /// Make Transition: the node the next click connects from.
    pub connect_from: Option<Node>,
    /// Undo label of the pending edit.
    label: String,
    /// Clips (name, duration) and node names of the graph's model, and which model.
    model_data: Option<(String, Vec<(String, f32)>, Vec<String>)>,
    /// The character debugged in play mode (and posed by blend previews in edit mode).
    pub debug: Option<EntityId>,
    /// The debugged character's running graph (play mode).
    pub snapshot: Option<GraphSnapshot>,
    /// Blend-space editor: the preview point and cycle phase.
    pub blend_cursor: GVec2,
    /// Cycle phase of blend previews on the model.
    pub blend_phase: f32,
    /// Pose the debugged model while the blend preview point moves (edit mode).
    pub pose_preview: bool,
    /// Where the canvas' context menu was opened: graph point, node, transition.
    menu_at: Option<(GVec2, Option<Node>, Option<usize>)>,
    /// Notify timeline state.
    pub timeline: TimelineState,
    /// The animation preview's camera and options while it is open (see
    /// [`super::anim_preview_ui`]).
    pub preview: Option<super::anim_preview_ui::PreviewView>,
}

/// A drag on the canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CanvasDrag {
    /// Moving the view.
    Pan,
    /// Moving a node; `grab` is the pointer's offset from its corner (graph units).
    Move { node: Node, grab: GVec2 },
    /// Drawing a transition from a node.
    Connect(Node),
}

/// The notify timeline's playhead and selected marker.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TimelineState {
    /// Time (seconds) new notifies are added at.
    pub playhead: f32,
    /// Selected notify (index in the event list).
    pub selected: Option<usize>,
}

impl GraphDoc {
    /// A document for `path` (read on its first draw).
    #[must_use]
    pub fn new(path: &str) -> Self {
        Self {
            path: path.to_string(),
            blend_phase: 0.25,
            ..Self::default()
        }
    }

    /// Whether edits are waiting to be written.
    #[must_use]
    pub fn pending(&self) -> bool {
        self.graph.is_some() && self.graph != self.saved
    }

    /// Reads the file when it was not read yet or changed on disk, unless edits are pending.
    pub fn sync(&mut self, core: &EditorCore) {
        if self.pending() {
            return;
        }
        let modified = core.assets.modified(&self.path);
        if self.loaded && modified == self.modified {
            return;
        }
        match core.read_anim_graph(&self.path) {
            Ok(g) => {
                self.issues = core.graph_issues(&g);
                self.graph = Some(g.clone());
                self.saved = Some(g);
                self.error = None;
            }
            Err(e) => {
                self.graph = None;
                self.saved = None;
                self.issues.clear();
                self.error = Some(e.to_string());
            }
        }
        self.modified = modified;
        self.loaded = true;
        self.fix_selection();
    }

    /// Writes pending edits as one undo step. A write the editor refuses (over a limit)
    /// is undone in the panel and reported.
    pub fn commit(&mut self, core: &mut EditorCore) -> Result<bool, String> {
        if !self.pending() {
            return Ok(false);
        }
        let Some(graph) = self.graph.clone() else {
            return Ok(false);
        };
        let label = match std::mem::take(&mut self.label) {
            l if l.is_empty() => format!("Edit {}", file_name(&self.path)),
            l => l,
        };
        match core.write_anim_graph(&self.path, &graph, &label) {
            Ok(w) => {
                self.issues = w.issues;
                self.saved = Some(graph);
                self.modified = core.assets.modified(&self.path);
                self.error = None;
                Ok(w.changed)
            }
            Err(e) => {
                self.graph = self.saved.clone();
                self.fix_selection();
                Err(e.to_string())
            }
        }
    }

    /// Names the pending edit (the undo label); the first name of an interaction wins.
    fn edited(&mut self, label: &str) {
        if self.label.is_empty() {
            self.label = label.to_string();
        }
    }

    /// Drops a selection that no longer exists (after a reload or a delete).
    fn fix_selection(&mut self) {
        let Some(g) = &self.graph else {
            self.selection = Selection::None;
            return;
        };
        self.layer = self.layer.min(g.layers.len().saturating_sub(1));
        let Some(l) = g.layers.get(self.layer) else {
            self.selection = Selection::None;
            return;
        };
        let ok = match self.selection {
            Selection::Node(Node::State(i)) => i < l.states.len(),
            Selection::Transition(i) => i < l.transitions.len(),
            _ => true,
        };
        if !ok {
            self.selection = Selection::None;
        }
        if self
            .connect_from
            .is_some_and(|n| matches!(n, Node::State(i) if i >= l.states.len()))
        {
            self.connect_from = None;
        }
    }

    /// The model whose clips the panel offers: the graph's own, else the first character
    /// using the graph.
    fn model(&self, core: &EditorCore) -> String {
        if let Some(g) = &self.graph
            && !g.model.is_empty()
        {
            return g.model.clone();
        }
        self.debug
            .or_else(|| core.anim_graph_users(&self.path).first().copied())
            .and_then(|id| {
                core.active_world()
                    .get::<ember_runtime::core::Animator>(id)
                    .map(|a| a.source.clone())
            })
            .unwrap_or_default()
    }

    /// Clips and node names of the model (cached per model).
    fn refresh_model_data(&mut self, core: &EditorCore) {
        let model = self.model(core);
        if self.model_data.as_ref().is_some_and(|(m, ..)| *m == model) {
            return;
        }
        let clips = if model.is_empty() {
            Vec::new()
        } else {
            core.model_clips(&model).unwrap_or_default()
        };
        let nodes = if model.is_empty() {
            Vec::new()
        } else {
            core.model_nodes(&model).unwrap_or_default()
        };
        self.model_data = Some((model, clips, nodes));
    }

    fn clips(&self) -> &[(String, f32)] {
        self.model_data
            .as_ref()
            .map_or(&[], |(_, c, _)| c.as_slice())
    }

    fn nodes(&self) -> &[String] {
        self.model_data
            .as_ref()
            .map_or(&[], |(_, _, n)| n.as_slice())
    }

    fn view_mut(&mut self) -> &mut Option<GraphView> {
        let layers = self.graph.as_ref().map_or(1, |g| g.layers.len()).max(1);
        if self.views.len() < layers {
            self.views.resize(layers, None);
        }
        let i = self.layer.min(self.views.len() - 1);
        &mut self.views[i]
    }

    /// Frames every node of the shown layer on the next draw.
    pub fn frame_all(&mut self) {
        *self.view_mut() = None;
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The tab title: the file name without its extension, marked while edits are pending.
#[must_use]
pub fn title(ui: &UiState, path: &str) -> String {
    let stem = file_name(path)
        .strip_suffix(ember_runtime::core::anim_graph::ANIM_GRAPH_EXTENSION)
        .unwrap_or(file_name(path));
    let pending = ui.anim_graphs.get(path).is_some_and(GraphDoc::pending);
    format!(
        "{}  {stem}{}",
        icons::GRAPH,
        if pending { " •" } else { "" }
    )
}

/// Opens graph `path` in its panel (next to the scene view).
pub fn open(ui: &mut UiState, path: &str) {
    match graph_path(path) {
        Ok(p) => ui.open_tab(Tab::AnimGraph(p)),
        Err(e) => ui.error(e.to_string()),
    }
}

/// Writes the pending edits of every open graph (before play starts, a scene switch, or
/// the editor closing).
pub fn commit_all(core: &mut EditorCore, ui: &mut UiState) {
    let mut errors = Vec::new();
    for doc in ui.anim_graphs.values_mut() {
        if let Err(e) = doc.commit(core) {
            errors.push(format!("{}: {e}", doc.path));
        }
    }
    for e in errors {
        ui.error(e);
    }
}

/// Draws the panel of graph `path`.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, path: &str) {
    let mut doc = ui
        .anim_graphs
        .remove(path)
        .unwrap_or_else(|| GraphDoc::new(path));
    doc.sync(core);
    let tab = Tab::AnimGraph(path.to_string());
    let keyboard = super::focus::has_keyboard(ui, &tab);
    debug_target(u, core, &mut doc);
    doc.refresh_model_data(core);
    toolbar(u, core, &mut doc);
    if doc.graph.is_none() {
        let msg = doc.error.clone().unwrap_or_else(|| "Loading…".into());
        widgets::empty_state(
            u,
            icons::WARNING,
            "This animation graph cannot be opened",
            &format!("{msg}\n\nFix the file (it is RON text) or undo the change that broke it."),
        );
        ui.anim_graphs.insert(path.to_string(), doc);
        return;
    }
    let files = ui.assets.files.clone();
    // The columns leave the canvas at least half of a narrow panel.
    let width = u.available_width();
    if doc.preview.is_some() {
        // Persona's layout: the preview viewport above the parameters that drive it.
        egui::Panel::left(("anim_graph_preview", path))
            .resizable(true)
            .default_size((width * 0.27).clamp(240.0, 420.0))
            .size_range(200.0..=900.0)
            .show(u, |u| {
                egui::ScrollArea::vertical()
                    .id_salt(("anim_graph_preview_scroll", path))
                    .auto_shrink([false, false])
                    .show(u, |u| {
                        super::anim_preview_ui::column(u, core, ui, &mut doc);
                        u.separator();
                        parameters_column(u, core, &mut doc);
                    });
            });
    } else {
        egui::Panel::left(("anim_graph_params", path))
            .resizable(true)
            .default_size((width * 0.2).clamp(175.0, 240.0))
            .size_range(160.0..=360.0)
            .show(u, |u| parameters_column(u, core, &mut doc));
    }
    egui::Panel::right(("anim_graph_details", path))
        .resizable(true)
        .default_size((width * 0.28).clamp(240.0, 340.0))
        .size_range(240.0..=520.0)
        .show(u, |u| {
            egui::ScrollArea::vertical()
                .id_salt(("anim_graph_details_scroll", path))
                .auto_shrink([false, false])
                .show(u, |u| details_column(u, core, &mut doc, &files));
        });

    let rect = u.available_rect_before_wrap();
    canvas(u, rect, &mut doc, keyboard);
    let idle =
        u.ctx().input(|i| !i.pointer.any_down()) && u.ctx().memory(|m| m.focused().is_none());
    if idle {
        match doc.commit(core) {
            Ok(true) => ui.status(format!("Saved {}", doc.path)),
            Ok(false) => {}
            Err(e) => ui.error(format!("{}: {e}", doc.path)),
        }
    }
    ui.anim_graphs.insert(path.to_string(), doc);
}

/// Picks the debugged character (keeping the chosen one while it uses the graph) and, in
/// play mode, reads its running graph.
fn debug_target(u: &Ui, core: &EditorCore, doc: &mut GraphDoc) {
    let users = core.anim_graph_users(&doc.path);
    if doc.debug.is_none_or(|d| !users.contains(&d)) {
        doc.debug = users.first().copied();
    }
    doc.snapshot = if core.is_playing() {
        u.ctx().request_repaint();
        doc.debug.and_then(|id| core.anim_graph_state(id).ok())
    } else if doc.preview.is_some() {
        // The preview's state, read again when its column draws.
        core.anim_preview(&doc.path).and_then(|p| p.graph_state())
    } else {
        None
    };
}

fn toolbar(u: &mut Ui, core: &mut EditorCore, doc: &mut GraphDoc) {
    u.horizontal(|u| {
        u.set_min_height(28.0);
        u.label(RichText::new(icons::GRAPH).color(PALETTE.text_dim));
        u.label(RichText::new(file_name(&doc.path)).strong());
        if let Some(g) = &mut doc.graph {
            u.separator();
            let mut switch = None;
            for (i, l) in g.layers.iter().enumerate() {
                let r = u
                    .selectable_label(doc.layer == i, &l.name)
                    .on_hover_text(if i == 0 {
                        "Base layer: plays on every bone".to_string()
                    } else {
                        format!(
                            "Layer {i}: {}{}",
                            if l.additive { "additive, " } else { "" },
                            if l.mask.is_empty() {
                                "every bone".to_string()
                            } else {
                                format!("bones under {}", l.mask.join(", "))
                            }
                        )
                    });
                if r.clicked() {
                    switch = Some(i);
                }
            }
            if let Some(i) = switch {
                doc.layer = i;
                doc.selection = Selection::None;
                doc.connect_from = None;
            }
            if g.layers.len() < MAX_GRAPH_LAYERS
                && widgets::icon_button(
                    u,
                    icons::PLUS,
                    "Add a layer (upper-body actions, additive aim or breathing)",
                )
                .clicked()
            {
                let name = ember_runtime::core::anim_graph::unique_name("Layer", |n| {
                    g.layers.iter().any(|l| l.name == n)
                });
                g.layers.push(ember_runtime::core::anim_graph::AnimLayer {
                    name,
                    ..Default::default()
                });
                doc.layer = g.layers.len() - 1;
                doc.selection = Selection::None;
                doc.label = "Add layer".into();
            }
        }
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            let open = doc.preview.is_some();
            if u.selectable_label(open, format!("{}  Preview", icons::PLAY_CIRCLE))
                .on_hover_text(
                    "Show the model playing this graph in a viewport of its own: drive the parameters, scrub clips, check root motion and the skeleton, without pressing Play",
                )
                .clicked()
            {
                super::anim_preview_ui::toggle(core, doc);
            }
            if widgets::icon_button(u, icons::FRAME_CORNERS, "Frame all nodes (F)").clicked() {
                doc.frame_all();
            }
            if let Some(Some(v)) = doc.views.get(doc.layer) {
                u.label(
                    RichText::new(format!("{:.0}%", v.zoom * 100.0))
                        .small()
                        .color(PALETTE.text_faint),
                );
            }
            if !doc.issues.is_empty() {
                let n = doc.issues.len();
                widgets::chip(
                    u,
                    &format!(
                        "{}  {n} problem{}",
                        icons::WARNING,
                        if n == 1 { "" } else { "s" }
                    ),
                    PALETTE.warning,
                )
                .on_hover_text(
                    doc.issues
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
            debug_combo(u, core, doc);
        });
    });
    u.separator();
}

/// The character the panel debugs (play) or poses (edit), when several use the graph.
fn debug_combo(u: &mut Ui, core: &EditorCore, doc: &mut GraphDoc) {
    let users = core.anim_graph_users(&doc.path);
    let world = core.active_world();
    let name = |id: EntityId| format!("{} #{}", world.name(id), id.0);
    let label = doc
        .debug
        .map_or("(no character uses this graph)".to_string(), name);
    let tip = if core.is_playing() {
        "The character whose running graph the panel shows"
    } else {
        "Characters whose animator uses this graph (blend previews pose the chosen one). Assign the graph in an Animator's Graph field."
    };
    egui::ComboBox::from_id_salt(("anim_graph_debug", &doc.path))
        .selected_text(label)
        .truncate()
        .width(180.0)
        .show_ui(u, |u| {
            for id in &users {
                if u.selectable_label(doc.debug == Some(*id), name(*id))
                    .clicked()
                {
                    doc.debug = Some(*id);
                }
            }
        })
        .response
        .on_hover_text(tip);
    let icon = if core.is_playing() {
        RichText::new(format!("{}  Live", icons::RECORD)).color(PALETTE.error)
    } else {
        RichText::new(icons::PERSON).color(PALETTE.text_dim)
    };
    u.label(icon);
}

// ------------------------------------------------------------------------------ parameters

fn parameters_column(u: &mut Ui, core: &mut EditorCore, doc: &mut GraphDoc) {
    u.add_space(4.0);
    let Some(graph) = &mut doc.graph else {
        return;
    };
    let mut add = None;
    widgets::panel_header(u, icons::SLIDERS, "Parameters", |u| {
        u.add_enabled_ui(graph.parameters.len() < MAX_PARAMETERS, |u| {
            u.menu_button(RichText::new(icons::PLUS).size(15.0), |m| {
                for kind in ParamKind::ALL {
                    if m.button(kind.label()).clicked() {
                        add = Some(kind);
                        m.close();
                    }
                }
            })
            .response
            .on_hover_text("Add a parameter: floats and ints for speeds and modes, bools for states, triggers for one-shot actions");
        });
    });
    if let Some(kind) = add {
        let base = match kind {
            ParamKind::Float => "speed",
            ParamKind::Int => "mode",
            ParamKind::Bool => "grounded",
            ParamKind::Trigger => "jump",
        };
        let name = graph.unique_parameter_name(base);
        graph.parameters.push(AnimParameter {
            name,
            kind,
            default: 0.0,
        });
        doc.label = "Add parameter".into();
    }
    if graph.parameters.is_empty() {
        widgets::hint(
            u,
            "No parameters yet. Scripts set them (set_anim_float(\"speed\", v), set_anim_trigger(\"jump\")) and transitions test them.",
        );
    }
    let live = doc.snapshot.as_ref().map(|s| &s.parameters);
    // Slider ranges of the live float values (the blend spaces' spans).
    let ranges: Vec<(f32, f32)> = graph
        .parameters
        .iter()
        .map(|p| {
            let v = live
                .and_then(|l| l.iter().find(|s| s.name == p.name))
                .map_or(p.default, |s| s.value);
            super::anim_preview_ui::param_range(graph, &p.name, v)
        })
        .collect();
    let mut remove = None;
    let mut rename = None;
    let mut retype = None;
    let mut set_live = None;
    for (i, p) in graph.parameters.iter_mut().enumerate() {
        u.push_id(("param", i), |u| {
            u.horizontal(|u| {
                let color = kind_color(p.kind);
                u.label(RichText::new(kind_icon(p.kind)).color(color))
                    .on_hover_text(p.kind.label());
                let w = (u.available_width() - 78.0).max(50.0);
                u.allocate_ui(vec2(w, 22.0), |u| {
                    if let Some(n) = rename_field(u, u.make_persistent_id("name"), &p.name) {
                        rename = Some((p.name.clone(), n));
                    }
                });
                match live.and_then(|l| l.iter().find(|s| s.name == p.name)) {
                    Some(s) => {
                        let mut v = s.value;
                        if live_value(u, p.kind, &mut v) {
                            set_live = Some((p.name.clone(), v));
                        }
                    }
                    None => {
                        let before = p.default;
                        if default_value(u, p.kind, &mut p.default) && p.default != before {
                            doc.label = "Change parameter default".into();
                        }
                    }
                }
            })
            .response
            .context_menu(|m| {
                m.menu_button("Type", |m| {
                    for kind in ParamKind::ALL {
                        if m.selectable_label(p.kind == kind, kind.label()).clicked() {
                            retype = Some((i, kind));
                            m.close();
                        }
                    }
                });
                if m.button(RichText::new(format!("{}  Delete", icons::TRASH)).color(PALETTE.error))
                    .clicked()
                {
                    remove = Some(i);
                    m.close();
                }
            });
            if p.kind == ParamKind::Float
                && let Some(s) = live.and_then(|l| l.iter().find(|s| s.name == p.name))
            {
                let (lo, hi) = ranges.get(i).copied().unwrap_or((0.0, 1.0));
                let mut v = s.value;
                u.spacing_mut().slider_width = (u.available_width() - 60.0).max(60.0);
                if u.add(egui::Slider::new(&mut v, lo..=hi).max_decimals(2))
                    .on_hover_text("Drag to drive the graph live (range: the blend spaces using this parameter)")
                    .changed()
                {
                    set_live = Some((p.name.clone(), v));
                }
            }
        });
    }
    if let Some((from, to)) = rename {
        let to = clamp_name(&to);
        let to = if graph.parameter_index(&to).is_some() {
            graph.unique_parameter_name(&to)
        } else {
            to
        };
        graph.rename_parameter(&from, &to);
        doc.label = "Rename parameter".into();
    }
    if let Some((i, kind)) = retype
        && let Some(p) = graph.parameters.get_mut(i)
        && p.kind != kind
    {
        p.kind = kind;
        p.default = kind.sanitize(p.default);
        let name = p.name.clone();
        // Conditions on the parameter switch to a test the new type has.
        for l in &mut graph.layers {
            for t in &mut l.transitions {
                for c in t.conditions.iter_mut().filter(|c| c.parameter == name) {
                    if !kind.ops().contains(&c.op) {
                        c.op = kind.ops()[0];
                    }
                }
            }
        }
        doc.label = "Change parameter type".into();
    }
    if let Some(i) = remove {
        graph.parameters.remove(i);
        doc.label = "Delete parameter".into();
    }
    if let Some((name, v)) = set_live {
        if core.is_playing() {
            if let Some(id) = doc.debug
                && let Ok(s) = core.set_anim_graph_parameter(id, &name, v)
            {
                doc.snapshot = Some(s);
            }
        } else if let Some(s) = super::anim_preview_ui::set_param(core, &doc.path, &name, v) {
            doc.snapshot = Some(s);
        }
    }
    u.add_space(8.0);
    if doc.snapshot.is_some() && !core.is_playing() {
        widgets::hint(
            u,
            "Live values of the preview: drag them to drive the graph and watch the model.",
        );
    } else if doc.snapshot.is_some() {
        widgets::hint(
            u,
            "Live values of the debugged character: change them to test transitions.",
        );
    } else if !graph.parameters.is_empty() {
        widgets::hint(
            u,
            "Right-click a parameter to change its type or delete it. Values are the starting values.",
        );
    }
}

fn kind_icon(kind: ParamKind) -> &'static str {
    match kind {
        ParamKind::Float => icons::WAVEFORM,
        ParamKind::Int => icons::HEXAGON,
        ParamKind::Bool => icons::CHECK_CIRCLE,
        ParamKind::Trigger => icons::LIGHTBULB,
    }
}

fn kind_color(kind: ParamKind) -> Color32 {
    match kind {
        ParamKind::Float => Color32::from_rgb(0x82, 0xc8, 0x6a),
        ParamKind::Int => Color32::from_rgb(0x6a, 0xb4, 0xe0),
        ParamKind::Bool => Color32::from_rgb(0xe0, 0x6a, 0x6a),
        ParamKind::Trigger => Color32::from_rgb(0xe8, 0xc8, 0x5a),
    }
}

/// The starting value of a parameter. Returns whether it changed.
fn default_value(u: &mut Ui, kind: ParamKind, v: &mut f32) -> bool {
    match kind {
        ParamKind::Float => widgets::drag_f32(u, v, 0.01, -1.0e6..=1.0e6).changed(),
        ParamKind::Int => {
            let mut i = v.round() as i64;
            let max = ember_runtime::core::anim_graph::MAX_INT_PARAMETER;
            let r = u.add(egui::DragValue::new(&mut i).range(-max..=max).speed(0.1));
            *v = i as f32;
            r.changed()
        }
        ParamKind::Bool => {
            let mut b = *v != 0.0;
            let r = u.checkbox(&mut b, "");
            *v = if b { 1.0 } else { 0.0 };
            r.changed()
        }
        ParamKind::Trigger => {
            u.label(RichText::new("trigger").small().color(PALETTE.text_faint));
            false
        }
    }
}

/// A live value in play mode (triggers get a Fire button). Returns whether to set it.
fn live_value(u: &mut Ui, kind: ParamKind, v: &mut f32) -> bool {
    match kind {
        ParamKind::Trigger => {
            let lit = *v != 0.0;
            let text = RichText::new(format!("{}  Fire", icons::LIGHTBULB)).color(if lit {
                PALETTE.warning
            } else {
                PALETTE.text
            });
            if u.small_button(text)
                .on_hover_text(
                    "Set the trigger: the next transition testing it fires and uses it up",
                )
                .clicked()
            {
                *v = 1.0;
                return true;
            }
            false
        }
        _ => default_value(u, kind, v),
    }
}

/// A text field that edits `current` and reports the new text when the field is left
/// (Enter or a click elsewhere; Escape keeps the old text).
fn rename_field(u: &mut Ui, id: egui::Id, current: &str) -> Option<String> {
    let mut buf = u
        .data(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| current.to_string());
    let r = u.add(
        egui::TextEdit::singleline(&mut buf)
            .id(id.with("edit"))
            .desired_width(f32::INFINITY),
    );
    if r.has_focus() {
        u.data_mut(|d| d.insert_temp(id, buf));
        return None;
    }
    u.data_mut(|d| d.remove::<String>(id));
    let text = buf.trim();
    (r.lost_focus()
        && !u.input(|i| i.key_pressed(Key::Escape))
        && !text.is_empty()
        && text != current)
        .then(|| text.to_string())
}

fn clamp_name(name: &str) -> String {
    name.chars().take(MAX_NAME_LEN).collect()
}

// ------------------------------------------------------------------------------ canvas

fn canvas(u: &mut Ui, rect: Rect, doc: &mut GraphDoc, keyboard: bool) {
    if !rect.is_positive() {
        return;
    }
    let resp = u.allocate_rect(rect, Sense::click_and_drag());
    let painter = u.painter_at(rect);
    let origin = rect.min;
    let li = doc.layer;
    let all = doc
        .graph
        .as_ref()
        .and_then(|g| g.layers.get(li))
        .map(view::all_rects)
        .unwrap_or_default();
    let mut v = doc.view_mut().unwrap_or_else(|| {
        // Names stay readable: a large graph opens around its entry, partly off screen.
        let mut v = GraphView::framing(&all, rect.size());
        if v.zoom < 0.8
            && let Some(entry) = doc
                .graph
                .as_ref()
                .and_then(|g| g.layers.get(li))
                .and_then(|l| view::node_rect(l, Node::Entry))
        {
            v.zoom = 0.8;
            v.pan = vec2(40.0, rect.height() * 0.3) - entry.min.to_vec2() * v.zoom;
        }
        v
    });

    // Zoom around the pointer (wheel or pinch).
    if let Some(p) = resp.hover_pos() {
        let (scroll, pinch) = u.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
        let factor = (scroll * 0.0025).exp() * pinch;
        if (factor - 1.0).abs() > 1e-4 {
            v.zoom_at(origin, p, factor);
        }
    }
    let modifiers = u.input(|i| i.modifiers);
    let pointer = u.input(|i| i.pointer.interact_pos());
    let (keys_delete, keys_frame, keys_dup, keys_esc) =
        if keyboard && u.ctx().memory(|m| m.focused().is_none()) {
            u.input(|i| {
                (
                    i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                    i.key_pressed(Key::F) && i.modifiers.is_none(),
                    i.key_pressed(Key::D) && i.modifiers.command,
                    i.key_pressed(Key::Escape),
                )
            })
        } else {
            (false, false, false, false)
        };

    let clips: Vec<String> = doc.clips().iter().map(|(n, _)| n.clone()).collect();
    let menu_at = doc.menu_at;
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    let Some(layer) = graph.layers.get(li) else {
        return;
    };
    let hit = |g: GVec2| {
        let node = view::node_at(layer, g);
        let tr = if node.is_none() {
            view::transition_at(layer, g, LINE_GRAB / v.zoom)
        } else {
            None
        };
        (node, tr)
    };

    // Pointer interaction.
    let mut connect: Option<(Node, Node)> = None;
    if resp.drag_started() {
        let press = u.input(|i| i.pointer.press_origin()).unwrap_or(origin);
        let g = v.to_graph(origin, press);
        let middle = u.input(|i| i.pointer.button_down(PointerButton::Middle));
        doc.drag = if middle {
            Some(CanvasDrag::Pan)
        } else {
            match hit(g) {
                (Some(node), _) => {
                    doc.selection = Selection::Node(node);
                    if modifiers.shift {
                        Some(CanvasDrag::Connect(node))
                    } else {
                        let corner = view::node_rect(layer, node)
                            .map_or(g, |r| GVec2::new(r.min.x, r.min.y));
                        Some(CanvasDrag::Move {
                            node,
                            grab: g - corner,
                        })
                    }
                }
                (None, Some(t)) => {
                    doc.selection = Selection::Transition(t);
                    Some(CanvasDrag::Pan)
                }
                (None, None) => Some(CanvasDrag::Pan),
            }
        };
    }
    let mut moved: Option<(Node, GVec2)> = None;
    if resp.dragged() {
        match doc.drag {
            Some(CanvasDrag::Pan) => v.pan += resp.drag_delta(),
            Some(CanvasDrag::Move { node, grab }) => {
                if let Some(p) = pointer {
                    let at = v.to_graph(origin, p) - grab;
                    let at = if modifiers.alt { at } else { view::snap(at) };
                    moved = Some((node, at));
                }
            }
            _ => {}
        }
    }
    if resp.drag_stopped() {
        if let (Some(CanvasDrag::Connect(from)), Some(p)) = (doc.drag, pointer)
            && let (Some(to), _) = hit(v.to_graph(origin, p))
        {
            connect = Some((from, to));
        }
        doc.drag = None;
    }
    if resp.clicked() {
        let g = pointer.map(|p| v.to_graph(origin, p));
        let (node, tr) = g.map_or((None, None), hit);
        match (doc.connect_from.take(), node) {
            (Some(from), Some(to)) => connect = Some((from, to)),
            (Some(_), None) => {}
            (None, _) => {
                doc.selection = match (node, tr) {
                    (Some(n), _) => Selection::Node(n),
                    (None, Some(t)) => Selection::Transition(t),
                    (None, None) => Selection::None,
                };
            }
        }
    }
    if resp.secondary_clicked() {
        doc.connect_from = None;
        if let Some(p) = pointer {
            let g = v.to_graph(origin, p);
            let (node, tr) = hit(g);
            if let Some(n) = node {
                doc.selection = Selection::Node(n);
            } else if let Some(t) = tr {
                doc.selection = Selection::Transition(t);
            }
            doc.menu_at = Some((g, node, tr));
        }
    }

    // Draw.
    painter.rect_filled(rect, 0.0, PALETTE.bg_deep);
    draw_grid(&painter, rect, &v);
    let snapshot_layer = doc.snapshot.as_ref().and_then(|s| s.layers.get(li));
    let active_state = snapshot_layer
        .and_then(|s| s.state.as_deref())
        .and_then(|n| layer.state_index(n));
    let active_transition = snapshot_layer.and_then(|s| s.transition.as_ref());
    for i in 0..layer.transitions.len() {
        let Some((a, b)) = view::transition_segment(layer, i) else {
            continue;
        };
        let a = v.to_screen(origin, GVec2::new(a.x, a.y));
        let b = v.to_screen(origin, GVec2::new(b.x, b.y));
        let selected = doc.selection == Selection::Transition(i);
        let running = active_transition.filter(|t| t.index == i);
        let color = if selected {
            PALETTE.accent
        } else if running.is_some() {
            PALETTE.success
        } else {
            PALETTE.text_dim
        };
        let width = if selected { 2.5 } else { 1.6 };
        draw_arrow(&painter, a, b, color, width, v.zoom);
        if let Some(t) = running {
            let p = a + (b - a) * t.progress.clamp(0.0, 1.0);
            painter.circle_filled(p, 4.5, PALETTE.success);
        }
    }
    let mut special_rects = Vec::new();
    for node in view::nodes(layer) {
        let Some(r) = view::node_rect(layer, node) else {
            continue;
        };
        let sr = Rect::from_min_max(
            v.to_screen(origin, GVec2::new(r.min.x, r.min.y)),
            v.to_screen(origin, GVec2::new(r.max.x, r.max.y)),
        );
        if !sr.intersects(rect) {
            continue;
        }
        let selected = doc.selection == Selection::Node(node);
        let cr = CornerRadius::same((6.0 * v.zoom).clamp(2.0, 8.0) as u8);
        match node {
            Node::Entry | Node::AnyState => {
                let (fill, text) = if node == Node::Entry {
                    (ENTRY_COLOR, "Entry")
                } else {
                    (ANY_COLOR, ANY_STATE)
                };
                painter.rect_filled(sr, cr, fill);
                painter.text(
                    sr.center(),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional((13.0 * v.zoom).max(10.0)),
                    Color32::WHITE,
                );
                special_rects.push((node, sr));
            }
            Node::State(i) => {
                let s = &layer.states[i];
                let active = active_state == Some(i);
                let fill = if active {
                    PALETTE.accent_bg
                } else {
                    PALETTE.bg_raised
                };
                painter.rect_filled(sr, cr, fill);
                if layer.entry == s.name {
                    let stripe =
                        Rect::from_min_size(sr.min, vec2((5.0 * v.zoom).max(2.0), sr.height()));
                    painter.rect_filled(
                        stripe,
                        CornerRadius {
                            nw: cr.nw,
                            sw: cr.sw,
                            ne: 0,
                            se: 0,
                        },
                        ENTRY_STATE_COLOR,
                    );
                }
                let clip = painter.with_clip_rect(sr.shrink(2.0).intersect(rect));
                let warn = state_has_issue(&doc.issues, li, &layer.name, &s.name);
                let name = if warn {
                    format!("{}  {}", icons::WARNING, s.name)
                } else {
                    s.name.clone()
                };
                clip.text(
                    pos2(sr.center().x, sr.top() + sr.height() * 0.34),
                    Align2::CENTER_CENTER,
                    name,
                    // Readable when zoomed out, like the material graph's titles.
                    FontId::proportional((14.0 * v.zoom).max(10.0)),
                    if warn { PALETTE.warning } else { PALETTE.text },
                );
                if v.zoom > 0.45 {
                    clip.text(
                        pos2(sr.center().x, sr.top() + sr.height() * 0.72),
                        Align2::CENTER_CENTER,
                        motion_label(&s.motion),
                        FontId::proportional(11.0 * v.zoom),
                        PALETTE.text_faint,
                    );
                }
                if active && let Some(sl) = snapshot_layer {
                    let t = if s.looping {
                        sl.normalized_time.fract()
                    } else {
                        sl.normalized_time.min(1.0)
                    };
                    let bar = Rect::from_min_size(
                        pos2(sr.left() + 4.0, sr.bottom() - 5.0),
                        vec2((sr.width() - 8.0) * t.clamp(0.0, 1.0), 3.0),
                    );
                    painter.rect_filled(bar, 1.0, PALETTE.success);
                }
            }
        }
        let stroke = if selected {
            Stroke::new(2.0, PALETTE.accent)
        } else if active_state.is_some_and(|a| node == Node::State(a)) {
            Stroke::new(2.0, PALETTE.success)
        } else {
            Stroke::new(1.0, PALETTE.border)
        };
        painter.rect_stroke(sr, cr, stroke, StrokeKind::Inside);
    }
    // The transition being drawn.
    let from = match doc.drag {
        Some(CanvasDrag::Connect(n)) => Some(n),
        _ => doc.connect_from,
    };
    if let (Some(n), Some(p)) = (from, pointer.or(resp.hover_pos()))
        && let Some(r) = view::node_rect(layer, n)
    {
        let a = v.to_screen(origin, GVec2::new(r.center().x, r.center().y));
        painter.extend(Shape::dashed_line(
            &[a, p],
            Stroke::new(2.0, PALETTE.accent),
            8.0,
            5.0,
        ));
    }
    if layer.states.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Right-click to create a state",
            FontId::proportional(15.0),
            PALETTE.text_faint,
        );
    }
    let hint = if from.is_some() {
        "Click the state the transition goes to (Esc cancels)"
    } else {
        "Drag: move · Shift+drag: transition · Wheel: zoom · Drag empty space: pan · F: frame"
    };
    painter.text(
        rect.left_bottom() + vec2(8.0, -8.0),
        Align2::LEFT_BOTTOM,
        hint,
        FontId::proportional(11.0),
        PALETTE.text_faint,
    );

    // Context menu.
    let mut menu_action = None;
    resp.context_menu(|m| {
        m.set_min_width(190.0);
        if let Some(action) = canvas_menu(m, menu_at, layer, &clips) {
            menu_action = Some(action);
            m.close();
        }
    });

    // Apply edits.
    if let Some((node, at)) = moved {
        let layer = &mut graph.layers[li];
        let changed = match node {
            Node::State(i) => layer
                .states
                .get_mut(i)
                .map(|s| std::mem::replace(&mut s.position, at) != at),
            Node::AnyState => Some(std::mem::replace(&mut layer.any_state_position, at) != at),
            Node::Entry => Some(std::mem::replace(&mut layer.entry_position, at) != at),
        };
        if changed == Some(true) {
            doc.label = if doc.label.is_empty() {
                "Move node".into()
            } else {
                doc.label.clone()
            };
        }
    }
    if let Some((from, to)) = connect {
        if let Some(t) = view::connect(graph, li, from, to) {
            doc.selection = Selection::Transition(t);
            doc.label = "Add transition".into();
        } else if from == Node::Entry {
            doc.label = "Set entry state".into();
        }
    }
    if keys_esc {
        doc.connect_from = None;
    }
    if keys_frame {
        *doc.view_mut() = None;
        return;
    }
    if keys_delete && view::delete(&mut graph.layers[li], doc.selection) {
        doc.selection = Selection::None;
        doc.label = "Delete".into();
    }
    if keys_dup
        && let Selection::Node(Node::State(i)) = doc.selection
        && let Some(c) = view::duplicate_state(&mut graph.layers[li], i)
    {
        doc.selection = Selection::Node(Node::State(c));
        doc.label = "Duplicate state".into();
    }
    if let Some(action) = menu_action {
        apply_menu_action(doc, li, action);
    }
    *doc.view_mut() = Some(v);
    doc.fix_selection();
}

/// What the canvas' context menu chose.
#[derive(Clone, Debug, PartialEq)]
enum MenuAction {
    /// Create a state at a graph point.
    Create(GVec2, NewState),
    /// Start drawing a transition from a node.
    MakeTransition(Node),
    /// Make a state the layer's entry state.
    SetEntry(usize),
    /// Duplicate a state.
    Duplicate(usize),
    /// Delete a state or transition.
    Delete(Selection),
    /// Frame everything.
    Frame,
}

/// The kind of state the menu creates.
#[derive(Clone, Debug, PartialEq)]
enum NewState {
    /// Playing a clip (empty: nothing).
    Clip(String),
    /// A blend space.
    Blend { two_d: bool },
}

fn canvas_menu(
    m: &mut Ui,
    at: Option<(GVec2, Option<Node>, Option<usize>)>,
    layer: &ember_runtime::core::anim_graph::AnimLayer,
    clips: &[String],
) -> Option<MenuAction> {
    let (g, node, tr) = at?;
    match (node, tr) {
        (Some(Node::State(i)), _) => {
            if m.button(format!("{}  Make Transition", icons::ARROW_RIGHT))
                .clicked()
            {
                return Some(MenuAction::MakeTransition(Node::State(i)));
            }
            let is_entry = layer.states.get(i).is_some_and(|s| s.name == layer.entry);
            if m.add_enabled(
                !is_entry,
                egui::Button::new(format!("{}  Set as Entry State", icons::FLAG)),
            )
            .clicked()
            {
                return Some(MenuAction::SetEntry(i));
            }
            if m.button(format!("{}  Duplicate", icons::COPY)).clicked() {
                return Some(MenuAction::Duplicate(i));
            }
            m.separator();
            if m.button(RichText::new(format!("{}  Delete", icons::TRASH)).color(PALETTE.error))
                .clicked()
            {
                return Some(MenuAction::Delete(Selection::Node(Node::State(i))));
            }
        }
        (Some(Node::AnyState), _) => {
            if m.button(format!("{}  Make Transition", icons::ARROW_RIGHT))
                .on_hover_text("A transition that can fire from every state of the layer (hit reactions, death)")
                .clicked()
            {
                return Some(MenuAction::MakeTransition(Node::AnyState));
            }
        }
        (Some(Node::Entry), _) => {
            if m.button(format!("{}  Set Entry State", icons::ARROW_RIGHT))
                .on_hover_text("Click the state the layer starts in")
                .clicked()
            {
                return Some(MenuAction::MakeTransition(Node::Entry));
            }
        }
        (None, Some(t)) => {
            if m.button(
                RichText::new(format!("{}  Delete Transition", icons::TRASH)).color(PALETTE.error),
            )
            .clicked()
            {
                return Some(MenuAction::Delete(Selection::Transition(t)));
            }
        }
        (None, None) => {
            let mut out = None;
            m.menu_button(format!("{}  Create State", icons::PLUS), |m| {
                m.set_min_width(170.0);
                if m.button("Empty").clicked() {
                    out = Some(MenuAction::Create(g, NewState::Clip(String::new())));
                }
                if !clips.is_empty() {
                    m.menu_button("From Clip", |m| {
                        m.set_min_width(150.0);
                        egui::ScrollArea::vertical().max_height(320.0).show(m, |m| {
                            for c in clips {
                                if m.button(c).clicked() {
                                    out = Some(MenuAction::Create(g, NewState::Clip(c.clone())));
                                }
                            }
                        });
                    });
                }
                if m.button("Blend Space 1D")
                    .on_hover_text(
                        "Clips on a line blended by one float (idle, walk, run by speed)",
                    )
                    .clicked()
                {
                    out = Some(MenuAction::Create(g, NewState::Blend { two_d: false }));
                }
                if m.button("Blend Space 2D")
                    .on_hover_text(
                        "Clips on a plane blended by two floats (strafing by x/y velocity)",
                    )
                    .clicked()
                {
                    out = Some(MenuAction::Create(g, NewState::Blend { two_d: true }));
                }
            });
            if out.is_some() {
                return out;
            }
            if m.button(format!("{}  Frame All", icons::FRAME_CORNERS))
                .clicked()
            {
                return Some(MenuAction::Frame);
            }
        }
    }
    None
}

fn apply_menu_action(doc: &mut GraphDoc, li: usize, action: MenuAction) {
    let clips: Vec<String> = doc.clips().iter().map(|(n, _)| n.clone()).collect();
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    match action {
        MenuAction::Create(at, kind) => {
            let (base, motion) = match kind {
                NewState::Clip(c) if c.is_empty() => {
                    ("New State".to_string(), AnimMotion::default())
                }
                NewState::Clip(c) => (c.clone(), AnimMotion::Clip { clip: c }),
                NewState::Blend { two_d } => (
                    if two_d { "Blend 2D" } else { "Blend" }.to_string(),
                    view::new_blend(graph, two_d, &clips),
                ),
            };
            let Some(layer) = graph.layers.get_mut(li) else {
                return;
            };
            let i = view::add_state(layer, &clamp_name(&base), motion, at);
            doc.selection = Selection::Node(Node::State(i));
            doc.label = "Create state".into();
        }
        MenuAction::MakeTransition(n) => doc.connect_from = Some(n),
        MenuAction::SetEntry(i) => {
            if let Some(layer) = graph.layers.get_mut(li)
                && let Some(s) = layer.states.get(i)
            {
                layer.entry = s.name.clone();
                doc.label = "Set entry state".into();
            }
        }
        MenuAction::Duplicate(i) => {
            if let Some(c) = graph
                .layers
                .get_mut(li)
                .and_then(|l| view::duplicate_state(l, i))
            {
                doc.selection = Selection::Node(Node::State(c));
                doc.label = "Duplicate state".into();
            }
        }
        MenuAction::Delete(sel) => {
            if let Some(layer) = graph.layers.get_mut(li)
                && view::delete(layer, sel)
            {
                doc.selection = Selection::None;
                doc.label = "Delete".into();
            }
        }
        MenuAction::Frame => doc.frame_all(),
    }
}

/// The node's second line.
fn motion_label(m: &AnimMotion) -> String {
    match m {
        AnimMotion::Clip { clip } if clip.is_empty() => "(empty)".into(),
        AnimMotion::Clip { clip } => format!("{}  {clip}", icons::FILM_STRIP),
        AnimMotion::Blend1D { parameter, points } => {
            format!(
                "{}  1D · {parameter} · {} clips",
                icons::ARROWS_HORIZONTAL,
                points.len()
            )
        }
        AnimMotion::Blend2D { x, y, points } => {
            format!(
                "{}  2D · {x}, {y} · {} clips",
                icons::GRID_FOUR,
                points.len()
            )
        }
    }
}

/// Whether one of `issues` is about state `state` of layer `li`.
fn state_has_issue(issues: &[GraphIssue], li: usize, layer: &str, state: &str) -> bool {
    let prefix = format!("layer {li} \"{layer}\", state \"{state}\"");
    issues.iter().any(|i| i.at.starts_with(&prefix))
}

fn draw_grid(p: &egui::Painter, rect: Rect, v: &GraphView) {
    for (step, color) in [
        (20.0, PALETTE.bg_panel.gamma_multiply(0.5)),
        (100.0, PALETTE.bg_panel),
    ] {
        let s = step * v.zoom;
        if s < 8.0 {
            continue;
        }
        let o = rect.min + v.pan;
        let mut x = rect.left() + (o.x - rect.left()).rem_euclid(s);
        while x < rect.right() {
            p.line_segment(
                [pos2(x, rect.top()), pos2(x, rect.bottom())],
                Stroke::new(1.0, color),
            );
            x += s;
        }
        let mut y = rect.top() + (o.y - rect.top()).rem_euclid(s);
        while y < rect.bottom() {
            p.line_segment(
                [pos2(rect.left(), y), pos2(rect.right(), y)],
                Stroke::new(1.0, color),
            );
            y += s;
        }
    }
}

/// A transition arrow: a line with an arrowhead in its middle (so two-way pairs read).
fn draw_arrow(p: &egui::Painter, a: Pos2, b: Pos2, color: Color32, width: f32, zoom: f32) {
    p.line_segment([a, b], Stroke::new(width, color));
    let d = b - a;
    let len = d.length();
    if len < 1.0 {
        return;
    }
    let dir = d / len;
    let size = (9.0 * zoom).clamp(5.0, 12.0);
    let tip = a + d * 0.5 + dir * size * 0.5;
    let side = dir.rot90() * size * 0.6;
    p.add(Shape::convex_polygon(
        vec![tip, tip - dir * size + side, tip - dir * size - side],
        color,
        Stroke::NONE,
    ));
}

// ------------------------------------------------------------------------------ details

fn details_column(u: &mut Ui, core: &mut EditorCore, doc: &mut GraphDoc, files: &[String]) {
    u.add_space(4.0);
    match doc.selection {
        Selection::Node(Node::State(i)) => state_details(u, core, doc, i),
        Selection::Transition(i) => transition_details(u, doc, i),
        Selection::Node(Node::Entry) => {
            widgets::panel_header(u, icons::FLAG, "Entry", |_| {});
            widgets::hint(
                u,
                "The layer starts in the state Entry points at (the orange-marked one). Right-click a state → Set as Entry State to change it.",
            );
        }
        Selection::Node(Node::AnyState) => {
            widgets::panel_header(u, icons::ARROWS_OUT_CARDINAL, ANY_STATE, |_| {});
            widgets::hint(
                u,
                "Transitions from Any State can fire whatever state the layer is in: hit reactions, death, a jump from any locomotion state. They are checked before the current state's own transitions.",
            );
            if let Some(l) = doc.graph.as_ref().and_then(|g| g.layers.get(doc.layer)) {
                let out = view::outgoing(l, Node::AnyState);
                transition_list(u, doc, &out);
            }
        }
        Selection::None => layer_details(u, core, doc, files),
    }
}

fn section(u: &mut Ui, text: &str) {
    u.add_space(8.0);
    u.label(RichText::new(text).strong().color(PALETTE.text_dim));
    u.add_space(2.0);
}

fn layer_details(u: &mut Ui, core: &EditorCore, doc: &mut GraphDoc, files: &[String]) {
    let li = doc.layer;
    let nodes: Vec<String> = doc.nodes().to_vec();
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    widgets::panel_header(u, icons::GRAPH, "Graph", |_| {});
    let models: Vec<&String> = files
        .iter()
        .filter(|f| {
            let l = f.to_lowercase();
            l.ends_with(".glb") || l.ends_with(".gltf")
        })
        .collect();
    let mut model_changed = false;
    row_with_tip(
        u,
        "Model",
        Some(
            "The model the graph is made for: the panel offers its clips and bones. Any model with clips of the same names can use the graph.",
        ),
        |u| {
            let current = if graph.model.is_empty() {
                "(none)".to_string()
            } else {
                graph.model.clone()
            };
            egui::ComboBox::from_id_salt("anim_graph_model")
                .selected_text(current)
                .truncate()
                .width((u.available_width() - 8.0).max(80.0))
                .show_ui(u, |u| {
                    if u.selectable_label(graph.model.is_empty(), "(none)")
                        .clicked()
                    {
                        graph.model.clear();
                        model_changed = true;
                    }
                    for m in &models {
                        if u.selectable_label(graph.model == **m, m.as_str()).clicked() {
                            graph.model = (*m).clone();
                            model_changed = true;
                        }
                    }
                });
        },
    );
    if model_changed {
        doc.label = "Set graph model".into();
    }
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    let users = core.anim_graph_users(&doc.path).len();
    widgets::hint(
        u,
        &match users {
            0 => "No character in this scene uses the graph yet: select one and pick the graph in its Animator's Graph field.".to_string(),
            1 => "1 character in this scene uses this graph.".to_string(),
            n => format!("{n} characters in this scene use this graph."),
        },
    );
    let Some(layer) = graph.layers.get_mut(li) else {
        return;
    };
    section(u, &format!("Layer · {}", layer.name));
    let mut rename = None;
    row(u, "Name", |u| {
        rename = rename_field(u, u.make_persistent_id(("layer_name", li)), &layer.name);
    });
    let mut label = None;
    if let Some(n) = rename {
        layer.name = clamp_name(&n);
        label = Some("Rename layer");
    }
    if li == 0 {
        widgets::hint(
            u,
            "The base layer always plays at full weight on every bone.",
        );
    } else {
        if row_with_tip(
            u,
            "Weight",
            Some("How much the layer covers the layers below (0 to 1); scripts can fade it."),
            |u| {
                u.spacing_mut().slider_width = (u.available_width() - 64.0).max(40.0);
                u.add(widgets::slider(&mut layer.weight, 0.0..=1.0).max_decimals(2))
                    .changed()
            },
        ) {
            label = Some("Change layer weight");
        }
        if row_with_tip(
            u,
            "Additive",
            Some(
                "Add the layer's motion on top of the pose below (aim offsets, breathing, recoil) instead of replacing it.",
            ),
            |u| u.checkbox(&mut layer.additive, "").changed(),
        ) {
            label = Some("Change layer blending");
        }
        if row_with_tip(
            u,
            "Bone mask",
            Some(
                "The layer only moves these bones and everything under them (an upper-body layer: the spine). Empty: every bone.",
            ),
            |u| bone_mask_editor(u, ("layer", li), &mut layer.mask, &nodes),
        ) {
            label = Some("Change bone mask");
        }
    }
    let mut entry = layer
        .states
        .iter()
        .position(|s| s.name == layer.entry)
        .map_or(0, |i| i + 1);
    let names: Vec<&str> = std::iter::once("(none)")
        .chain(layer.states.iter().map(|s| s.name.as_str()))
        .collect();
    if row_with_tip(
        u,
        "Entry state",
        Some("The state the layer starts in."),
        |u| widgets::combo(u, ("layer_entry", li), &mut entry, &names),
    ) {
        layer.entry = if entry == 0 {
            String::new()
        } else {
            layer.states[entry - 1].name.clone()
        };
        label = Some("Set entry state");
    }
    let mut delete_layer = false;
    if li > 0 {
        u.add_space(4.0);
        if u.button(RichText::new(format!("{}  Delete layer", icons::TRASH)).color(PALETTE.error))
            .clicked()
        {
            delete_layer = true;
        }
    }
    if slots_section(u, graph, &nodes) {
        label = Some("Change montage slots");
    }
    if delete_layer {
        graph.layers.remove(li);
        doc.layer = li - 1;
        doc.views.clear();
        label = Some("Delete layer");
    }
    if let Some(l) = label {
        doc.edited(l);
    }
    if !doc.issues.is_empty() {
        section(u, &format!("{}  Problems", icons::WARNING));
        for issue in &doc.issues {
            u.label(
                RichText::new(format!("{}: {}", issue.at, issue.message))
                    .small()
                    .color(PALETTE.warning),
            );
        }
    }
    section(u, "How it works");
    widgets::hint(
        u,
        "Each layer is a state machine: it plays one state at a time and crossfades to another when a transition's conditions hold (all of them) and its exit time has passed. Right-click the canvas to create states; Shift+drag from a state to draw a transition.",
    );
}

/// A bone mask: the listed bones (warning on names the model lacks) with a remove button
/// each, and a picker of the model's bones (or a name field without a model). Returns
/// whether it changed.
fn bone_mask_editor(
    u: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug + Copy,
    mask: &mut Vec<String>,
    nodes: &[String],
) -> bool {
    let mut changed = false;
    let mut remove_bone = None;
    u.vertical(|u| {
        for (i, b) in mask.iter().enumerate() {
            u.horizontal(|u| {
                let known = nodes.is_empty() || nodes.contains(b);
                u.label(if known {
                    RichText::new(format!("{}  {b}", icons::BONE))
                } else {
                    RichText::new(format!("{}  {b}", icons::WARNING)).color(PALETTE.warning)
                });
                if widgets::icon_button(u, icons::X, "Remove from the mask").clicked() {
                    remove_bone = Some(i);
                }
            });
        }
        let mut add = None;
        if nodes.is_empty() {
            let id = u.make_persistent_id(("mask_add", salt));
            if let Some(n) = rename_field(u, id, "") {
                add = Some(n);
            }
        } else {
            egui::ComboBox::from_id_salt(("mask_bone", salt))
                .selected_text(if mask.is_empty() {
                    "Every bone (add one…)"
                } else {
                    "Add bone…"
                })
                .truncate()
                .width((u.available_width() - 8.0).max(80.0))
                .height(320.0)
                .show_ui(u, |u| {
                    for n in nodes {
                        if !mask.contains(n) && u.selectable_label(false, n).clicked() {
                            add = Some(n.clone());
                        }
                    }
                });
        }
        if let Some(b) = add
            && !b.trim().is_empty()
        {
            mask.push(b);
            changed = true;
        }
    });
    if let Some(i) = remove_bone {
        mask.remove(i);
        changed = true;
    }
    changed
}

/// The graph's montage slots: name, bone mask and delete per slot, and "Add slot".
/// Returns whether they changed.
fn slots_section(u: &mut Ui, graph: &mut AnimGraph, nodes: &[String]) -> bool {
    use ember_runtime::core::anim_graph::{AnimSlot, DEFAULT_SLOT, MAX_SLOTS};
    section(u, &format!("{}  Montage slots", icons::STACK));
    widgets::hint(
        u,
        &format!(
            "Scripts play one-shot clips on a slot over the layers: self.play_montage(\"Slash\", \"UpperBody\"). \"{DEFAULT_SLOT}\" (the whole body) always exists."
        ),
    );
    let mut changed = false;
    let mut delete = None;
    for (i, slot) in graph.slots.iter_mut().enumerate() {
        u.push_id(("montage_slot", i), |u| {
            let mut rename = None;
            row(u, "Slot", |u| {
                // Button first, right to left: the name field takes the rest of the row
                // (a full-width field before it would push the button out and widen the
                // column every frame).
                u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                    if widgets::icon_button(u, icons::TRASH, "Delete the slot").clicked() {
                        delete = Some(i);
                    }
                    rename = rename_field(u, u.make_persistent_id("name"), &slot.name);
                });
            });
            if let Some(n) = rename {
                slot.name = clamp_name(&n);
                changed = true;
            }
            changed |= row_with_tip(
                u,
                "Bone mask",
                Some(
                    "The slot only moves these bones and everything under them. Empty: every bone.",
                ),
                |u| bone_mask_editor(u, ("slot", i), &mut slot.mask, nodes),
            );
        });
    }
    if let Some(i) = delete {
        graph.slots.remove(i);
        changed = true;
    }
    let implicit = usize::from(!graph.slots.iter().any(|s| s.name == DEFAULT_SLOT));
    let full = graph.slots.len() + implicit >= MAX_SLOTS;
    if u.add_enabled(
        !full,
        egui::Button::new(format!("{}  Add slot", icons::PLUS)),
    )
    .on_hover_text(if full {
        "A graph has at most 8 montage slots (Default included)"
    } else {
        "A new montage slot (give it a name and, for part of the body, a bone mask)"
    })
    .clicked()
    {
        let taken = |n: &str| n == DEFAULT_SLOT || graph.slots.iter().any(|s| s.name == n);
        let name = (1..)
            .map(|i| {
                if i == 1 {
                    "UpperBody".to_string()
                } else {
                    format!("Slot {i}")
                }
            })
            .find(|n| !taken(n))
            .unwrap_or_default();
        graph.slots.push(AnimSlot {
            name,
            mask: Vec::new(),
        });
        changed = true;
    }
    changed
}

fn state_details(u: &mut Ui, core: &mut EditorCore, doc: &mut GraphDoc, si: usize) {
    let li = doc.layer;
    let clips: Vec<(String, f32)> = doc.clips().to_vec();
    let live_blend = doc
        .snapshot
        .as_ref()
        .and_then(|s| s.layers.get(li))
        .filter(|l| {
            doc.graph
                .as_ref()
                .and_then(|g| g.layers.get(li))
                .and_then(|layer| layer.states.get(si))
                .is_some_and(|s| l.state.as_deref() == Some(s.name.as_str()))
        })
        .and_then(|l| l.blend.as_ref())
        .map(|b| GVec2::new(b.position[0], b.position[1]));
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    let floats: Vec<String> = graph
        .parameters
        .iter()
        .filter(|p| p.kind == ParamKind::Float || p.kind == ParamKind::Int)
        .map(|p| p.name.clone())
        .collect();
    let Some(layer) = graph.layers.get_mut(li) else {
        return;
    };
    let Some(state) = layer.states.get(si) else {
        return;
    };
    let old_name = state.name.clone();
    let is_entry = layer.entry == old_name;
    widgets::panel_header(u, icons::PERSON_SIMPLE_RUN, "State", |u| {
        if is_entry {
            widgets::chip(u, "entry", ENTRY_STATE_COLOR);
        }
    });
    let mut label: Option<&str> = None;
    let mut rename = None;
    row(u, "Name", |u| {
        rename = rename_field(u, u.make_persistent_id(("state_name", li, si)), &old_name);
    });
    if let Some(n) = rename {
        let n = clamp_name(&n);
        let n = if layer.state_index(&n).is_some() {
            layer.unique_state_name(&n)
        } else {
            n
        };
        layer.rename_state(&old_name, &n);
        label = Some("Rename state");
    }
    let state = &mut layer.states[si];
    let mut kind = match state.motion {
        AnimMotion::Clip { .. } => 0,
        AnimMotion::Blend1D { .. } => 1,
        AnimMotion::Blend2D { .. } => 2,
    };
    let mut convert = None;
    if row_with_tip(
        u,
        "Motion",
        Some("A single clip, or a blend space mixing clips by parameters."),
        |u| {
            widgets::combo(
                u,
                ("state_kind", li, si),
                &mut kind,
                &["Clip", "Blend Space 1D", "Blend Space 2D"],
            )
        },
    ) {
        convert = Some(kind);
    }
    match &mut state.motion {
        AnimMotion::Clip { clip } => {
            if clip_combo(u, ("state_clip", li, si), clip, &clips) {
                label = Some("Change clip");
            }
        }
        AnimMotion::Blend1D { parameter, .. } => {
            if param_combo(u, "Parameter", ("blend_p", li, si), parameter, &floats) {
                label = Some("Change blend parameter");
            }
        }
        AnimMotion::Blend2D { x, y, .. } => {
            if param_combo(u, "Parameter X", ("blend_x", li, si), x, &floats) {
                label = Some("Change blend parameter");
            }
            if param_combo(u, "Parameter Y", ("blend_y", li, si), y, &floats) {
                label = Some("Change blend parameter");
            }
        }
    }
    if row_with_tip(
        u,
        "Speed",
        Some("Playback speed (negative plays backwards)."),
        |u| {
            widgets::drag_f32(
                u,
                &mut state.speed,
                0.01,
                -MAX_STATE_SPEED..=MAX_STATE_SPEED,
            )
            .changed()
        },
    ) {
        label = Some("Change state speed");
    }
    let mut sp = state.speed_parameter.clone();
    if param_combo(u, "Speed × param", ("speed_p", li, si), &mut sp, &floats) {
        state.speed_parameter = sp;
        label = Some("Change state speed");
    }
    if row_with_tip(
        u,
        "Loop",
        Some(
            "Start over at the end; otherwise hold the last frame (exit times still count from the end).",
        ),
        |u| u.checkbox(&mut state.looping, "").changed(),
    ) {
        label = Some("Change looping");
    }
    let state_name = state.name.clone();
    let motion_clips: Vec<String> = state.motion.clips().iter().map(|s| s.to_string()).collect();
    // Blend space editor.
    let mut preview = None;
    if matches!(
        state.motion,
        AnimMotion::Blend1D { .. } | AnimMotion::Blend2D { .. }
    ) {
        section(u, "Blend space");
        let (changed, cursor_moved) = blend_space_editor(
            u,
            ("blend_editor", li, si),
            &mut state.motion,
            &clips,
            &mut doc.blend_cursor,
            live_blend,
        );
        if changed {
            label = Some("Edit blend space");
        }
        if live_blend.is_none() && !core.is_playing() {
            u.horizontal(|u| {
                let tip = "Pose the character chosen in the tool bar at the preview point (an undoable preview, like the Animator's clip preview)";
                let r = u.checkbox(&mut doc.pose_preview, "Pose the model").on_hover_text(tip);
                u.label(RichText::new("Phase").color(PALETTE.text_dim));
                let p = u.add(widgets::slider(&mut doc.blend_phase, 0.0..=1.0).max_decimals(2))
                    .on_hover_text("Where in the cycle to pose (0 to 1)");
                if doc.pose_preview && (cursor_moved || p.changed() || (r.changed() && doc.pose_preview)) {
                    preview = Some(());
                }
            });
            if doc.debug.is_none() {
                widgets::hint(
                    u,
                    "Assign this graph to a character's Animator to preview poses on it.",
                );
            }
        }
    }
    // Outgoing transitions.
    let out = view::outgoing(layer, Node::State(si));
    if let Some(l) = label {
        doc.edited(l);
    }
    if let Some(c) = convert {
        convert_motion(doc, li, si, c, &clips);
    }
    if preview.is_some()
        && let Some(id) = doc.debug
        && !doc.pending()
    {
        let at = doc.blend_cursor;
        if let Err(e) =
            core.preview_anim_graph_blend(id, &doc.path, li, &state_name, at, doc.blend_phase)
        {
            doc.error = Some(e.to_string());
        }
    }
    section(u, "Transitions out");
    if out.is_empty() {
        widgets::hint(u, "None: Shift+drag from this state to another to add one.");
    }
    transition_list(u, doc, &out);
    // Notifies on the clips of the state.
    if !motion_clips.is_empty() {
        section(u, &format!("{}  Notifies", icons::FLAG));
        notifies_section(u, doc, &motion_clips, &clips);
    }
}

/// Converts a state's motion to a clip (0), 1D (1) or 2D (2) blend space, keeping its clips.
fn convert_motion(
    doc: &mut GraphDoc,
    li: usize,
    si: usize,
    kind: usize,
    model_clips: &[(String, f32)],
) {
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    let Some(old) = graph
        .layers
        .get(li)
        .and_then(|l| l.states.get(si))
        .map(|s| s.motion.clone())
    else {
        return;
    };
    let mut clips: Vec<String> = old.clips().iter().map(|c| c.to_string()).collect();
    if clips.is_empty() {
        clips = model_clips.iter().map(|(n, _)| n.clone()).collect();
    }
    let motion = match kind {
        0 => AnimMotion::Clip {
            clip: clips.first().cloned().unwrap_or_default(),
        },
        k => view::new_blend(graph, k == 2, &clips),
    };
    if let Some(s) = graph.layers.get_mut(li).and_then(|l| l.states.get_mut(si)) {
        s.motion = motion;
        doc.label = "Change motion".into();
    }
}

fn clip_combo(
    u: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    clip: &mut String,
    clips: &[(String, f32)],
) -> bool {
    let mut changed = false;
    row_with_tip(u, "Clip", Some("The model's clip the state plays."), |u| {
        let known = clip.is_empty() || clips.iter().any(|(n, _)| n == clip);
        let text = if clip.is_empty() {
            RichText::new("(none)")
        } else if known {
            RichText::new(clip.as_str())
        } else {
            RichText::new(format!("{}  {clip}", icons::WARNING)).color(PALETTE.warning)
        };
        egui::ComboBox::from_id_salt(id)
            .selected_text(text)
            .truncate()
            .width((u.available_width() - 8.0).max(80.0))
            .height(360.0)
            .show_ui(u, |u| {
                if u.selectable_label(clip.is_empty(), "(none)").clicked() {
                    clip.clear();
                    changed = true;
                }
                for (n, d) in clips {
                    if u.selectable_label(clip == n, format!("{n}  ·  {d:.2} s"))
                        .clicked()
                        && clip != n
                    {
                        *clip = n.clone();
                        changed = true;
                    }
                }
                if clips.is_empty() {
                    u.label(
                        RichText::new("Set the graph's model to list its clips")
                            .small()
                            .color(PALETTE.text_faint),
                    );
                }
            });
    });
    changed
}

fn param_combo(
    u: &mut Ui,
    label: &str,
    id: impl std::hash::Hash + std::fmt::Debug,
    value: &mut String,
    options: &[String],
) -> bool {
    let mut changed = false;
    row(u, label, |u| {
        let text = if value.is_empty() {
            RichText::new("(none)")
        } else if options.contains(value) {
            RichText::new(value.as_str())
        } else {
            RichText::new(format!("{}  {value}", icons::WARNING)).color(PALETTE.warning)
        };
        egui::ComboBox::from_id_salt(id)
            .selected_text(text)
            .truncate()
            .width((u.available_width() - 8.0).max(80.0))
            .show_ui(u, |u| {
                if u.selectable_label(value.is_empty(), "(none)").clicked() {
                    value.clear();
                    changed = true;
                }
                for o in options {
                    if u.selectable_label(value == o, o).clicked() && value != o {
                        *value = o.clone();
                        changed = true;
                    }
                }
                if options.is_empty() {
                    u.label(
                        RichText::new("Add a float parameter first")
                            .small()
                            .color(PALETTE.text_faint),
                    );
                }
            });
    });
    changed
}

/// The transitions `list` (indices) with their conditions; clicking one selects it, the
/// arrows change their priority.
fn transition_list(u: &mut Ui, doc: &mut GraphDoc, list: &[usize]) {
    let li = doc.layer;
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    let mut select = None;
    let mut reorder = None;
    for (k, &i) in list.iter().enumerate() {
        let Some(t) = graph.layers.get(li).and_then(|l| l.transitions.get(i)) else {
            continue;
        };
        u.horizontal(|u| {
            if u.add_enabled(k > 0, egui::Button::new(icons::CARET_UP).frame(false))
                .on_hover_text("Check earlier (wins when several could fire)")
                .clicked()
            {
                reorder = Some((i, true));
            }
            if u.add_enabled(
                k + 1 < list.len(),
                egui::Button::new(icons::CARET_DOWN).frame(false),
            )
            .on_hover_text("Check later")
            .clicked()
            {
                reorder = Some((i, false));
            }
            let text = format!("→ {}   {}", t.to, transition_summary(graph, t));
            if u.selectable_label(false, text).clicked() {
                select = Some(i);
            }
        });
    }
    if let Some((i, up)) = reorder
        && let Some(layer) = graph.layers.get_mut(li)
    {
        let j = view::reorder_transition(layer, i, up);
        if j != i {
            doc.label = "Reorder transitions".into();
            if doc.selection == Selection::Transition(i) {
                doc.selection = Selection::Transition(j);
            }
        }
    }
    if let Some(i) = select {
        doc.selection = Selection::Transition(i);
    }
}

fn transition_details(u: &mut Ui, doc: &mut GraphDoc, ti: usize) {
    let li = doc.layer;
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    let params: Vec<(String, ParamKind)> = graph
        .parameters
        .iter()
        .map(|p| (p.name.clone(), p.kind))
        .collect();
    let Some(layer) = graph.layers.get_mut(li) else {
        return;
    };
    let Some(t) = layer.transitions.get_mut(ti) else {
        return;
    };
    let from = if t.is_any_state() {
        ANY_STATE.to_string()
    } else {
        t.from.clone()
    };
    widgets::panel_header(u, icons::ARROW_RIGHT, "Transition", |_| {});
    u.label(RichText::new(format!("{from}  →  {}", t.to)).strong());
    let mut label: Option<&str> = None;
    if row_with_tip(
        u,
        "Crossfade",
        Some("How long the two states blend (seconds)."),
        |u| widgets::drag_f32(u, &mut t.duration, 0.01, 0.0..=MAX_TRANSITION_DURATION).changed(),
    ) {
        label = Some("Change crossfade");
    }
    let mut has_exit = t.exit_time.is_some();
    if row_with_tip(
        u,
        "Has exit time",
        Some(
            "Wait until the state has played this far before the transition can fire (with its conditions, if any).",
        ),
        |u| u.checkbox(&mut has_exit, "").changed(),
    ) {
        t.exit_time = has_exit.then_some(1.0);
        label = Some("Change exit time");
    }
    if let Some(e) = &mut t.exit_time
        && row_with_tip(
            u,
            "Exit time",
            Some(
                "In loops of the state: 1 = the end of the first loop, 0.5 = halfway. On a looping state a value below 1 fires at that point of any loop.",
            ),
            |u| widgets::drag_f32(u, e, 0.01, 0.0..=MAX_EXIT_TIME).changed(),
        )
    {
        label = Some("Change exit time");
    }
    if t.is_any_state()
        && row_with_tip(
            u,
            "Can restart",
            Some("Also fire while the target state is already playing (restarting it)."),
            |u| u.checkbox(&mut t.can_restart, "").changed(),
        )
    {
        label = Some("Change transition");
    }
    section(u, "Conditions (all must hold)");
    let mut remove = None;
    for (ci, c) in t.conditions.iter_mut().enumerate() {
        u.push_id(("cond", ci), |u| {
            u.horizontal(|u| {
                if condition_row(u, c, &params) {
                    label = Some("Change condition");
                }
                if widgets::icon_button(u, icons::X, "Remove the condition").clicked() {
                    remove = Some(ci);
                }
            });
        });
    }
    if let Some(ci) = remove {
        t.conditions.remove(ci);
        label = Some("Remove condition");
    }
    if t.conditions.is_empty() {
        widgets::hint(
            u,
            if t.exit_time.is_some() {
                "No conditions: fires at the exit time."
            } else {
                "Never fires: add a condition or an exit time."
            },
        );
    }
    u.add_enabled_ui(
        !params.is_empty() && t.conditions.len() < MAX_CONDITIONS,
        |u| {
            if u.button(format!("{}  Add condition", icons::PLUS))
                .on_disabled_hover_text("Add a parameter first (left column)")
                .clicked()
                && let Some((name, kind)) = params.first()
            {
                t.conditions.push(AnimCondition {
                    parameter: name.clone(),
                    op: kind.ops()[0],
                    value: 0.0,
                });
                label = Some("Add condition");
            }
        },
    );
    u.add_space(10.0);
    let mut delete = false;
    if u.button(RichText::new(format!("{}  Delete transition", icons::TRASH)).color(PALETTE.error))
        .clicked()
    {
        delete = true;
    }
    if delete {
        layer.transitions.remove(ti);
        doc.selection = Selection::None;
        label = Some("Delete transition");
    }
    if let Some(l) = label {
        doc.edited(l);
    }
}

/// One condition: parameter, comparison and value. Returns whether it changed.
fn condition_row(u: &mut Ui, c: &mut AnimCondition, params: &[(String, ParamKind)]) -> bool {
    let mut changed = false;
    let kind = params
        .iter()
        .find(|(n, _)| *n == c.parameter)
        .map(|(_, k)| *k);
    let text = match kind {
        Some(_) => RichText::new(c.parameter.as_str()),
        None => {
            RichText::new(format!("{}  {}", icons::WARNING, c.parameter)).color(PALETTE.warning)
        }
    };
    egui::ComboBox::from_id_salt("param")
        .selected_text(text)
        .truncate()
        .width(96.0)
        .show_ui(u, |u| {
            for (n, k) in params {
                if u.selectable_label(c.parameter == *n, n).clicked() && c.parameter != *n {
                    c.parameter = n.clone();
                    if !k.ops().contains(&c.op) {
                        c.op = k.ops()[0];
                    }
                    changed = true;
                }
            }
        });
    let kind = params
        .iter()
        .find(|(n, _)| *n == c.parameter)
        .map(|(_, k)| *k);
    let ops: &[ConditionOp] = kind.map_or(&[], |k| k.ops());
    if ops.len() > 1 {
        egui::ComboBox::from_id_salt("op")
            .selected_text(c.op.label())
            .truncate()
            .width(44.0)
            .show_ui(u, |u| {
                for op in ops {
                    if u.selectable_label(c.op == *op, op.label()).clicked() && c.op != *op {
                        c.op = *op;
                        changed = true;
                    }
                }
            });
    } else if kind == Some(ParamKind::Trigger) {
        u.label(RichText::new("is set").color(PALETTE.text_dim));
    }
    if c.op.has_value() {
        match kind {
            Some(ParamKind::Int) => {
                let mut i = c.value.round() as i64;
                let max = ember_runtime::core::anim_graph::MAX_INT_PARAMETER;
                if u.add(egui::DragValue::new(&mut i).range(-max..=max).speed(0.1))
                    .changed()
                {
                    c.value = i as f32;
                    changed = true;
                }
            }
            _ => changed |= widgets::drag_f32(u, &mut c.value, 0.01, -1.0e6..=1.0e6).changed(),
        }
    }
    changed
}

// ------------------------------------------------------------------------------ blend space

/// The blend-space editor: the clips as points on the parameter line or plane (drag them
/// to move them), the preview point (drag it; in play mode it follows the live
/// parameters) with every clip's weight there, and the point list. Returns (the motion
/// changed, the preview point moved).
fn blend_space_editor(
    u: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    motion: &mut AnimMotion,
    clips: &[(String, f32)],
    cursor: &mut GVec2,
    live: Option<GVec2>,
) -> (bool, bool) {
    let id = u.make_persistent_id(id);
    let two_d = matches!(motion, AnimMotion::Blend2D { .. });
    let positions: Vec<(String, GVec2)> = match motion {
        AnimMotion::Blend1D { points, .. } => points
            .iter()
            .map(|p| (p.clip.clone(), GVec2::new(p.value, 0.0)))
            .collect(),
        AnimMotion::Blend2D { points, .. } => points
            .iter()
            .map(|p| (p.clip.clone(), p.position))
            .collect(),
        AnimMotion::Clip { .. } => return (false, false),
    };
    // The plot range stays put while a point is dragged (it would run away otherwise).
    let plot_id = id.with("plot_range");
    let dragging: Option<usize> = u.data(|d| d.get_temp(id.with("drag")));
    let plot = match (
        dragging,
        u.data(|d| d.get_temp::<(f32, f32, f32, f32)>(plot_id)),
    ) {
        (Some(_), Some((a, b, c, d))) => BlendPlot {
            min: GVec2::new(a, b),
            max: GVec2::new(c, d),
        },
        _ => {
            let mut all: Vec<GVec2> = positions.iter().map(|p| p.1).collect();
            all.push(*cursor);
            if let Some(l) = live {
                all.push(l);
            }
            BlendPlot::around(&all, two_d)
        }
    };
    u.data_mut(|d| d.insert_temp(plot_id, (plot.min.x, plot.min.y, plot.max.x, plot.max.y)));
    let w = u.available_width().max(120.0);
    let h = if two_d { w.min(260.0) } else { 70.0 };
    let (rect, resp) = u.allocate_exact_size(vec2(w, h), Sense::click_and_drag());
    let p = u.painter_at(rect);
    p.rect_filled(rect, 4.0, PALETTE.bg_deep);
    p.rect_stroke(
        rect,
        4.0,
        Stroke::new(1.0, PALETTE.border),
        StrokeKind::Inside,
    );
    // Axes through zero.
    let zero = plot.to_screen(rect, GVec2::ZERO);
    if rect.x_range().contains(zero.x) {
        p.line_segment(
            [pos2(zero.x, rect.top()), pos2(zero.x, rect.bottom())],
            Stroke::new(1.0, PALETTE.bg_raised),
        );
    }
    if two_d && rect.y_range().contains(zero.y) {
        p.line_segment(
            [pos2(rect.left(), zero.y), pos2(rect.right(), zero.y)],
            Stroke::new(1.0, PALETTE.bg_raised),
        );
    }
    if !two_d {
        p.line_segment(
            [
                pos2(rect.left(), rect.center().y),
                pos2(rect.right(), rect.center().y),
            ],
            Stroke::new(1.0, PALETTE.border),
        );
    }
    let shown = live.unwrap_or(*cursor);
    let weights = blend_weights(&positions, shown);
    let screen = |v: GVec2| {
        let s = plot.to_screen(rect, v);
        if two_d { s } else { pos2(s.x, rect.center().y) }
    };
    let mut changed = false;
    let mut cursor_moved = false;
    // Pointer: grab a point, or move the preview point.
    if resp.drag_started() || resp.clicked() {
        let press = u
            .input(|i| i.pointer.press_origin())
            .unwrap_or(rect.center());
        let grabbed = positions
            .iter()
            .enumerate()
            .map(|(i, (_, v))| (i, screen(*v).distance(press)))
            .filter(|(_, d)| *d < 9.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i);
        u.data_mut(|d| match grabbed {
            Some(i) if resp.drag_started() => {
                d.insert_temp(id.with("drag"), i);
            }
            _ => d.remove::<usize>(id.with("drag")),
        });
        if grabbed.is_none() && live.is_none() {
            let mut v = plot.to_value(rect, press);
            if !two_d {
                v.y = 0.0;
            }
            *cursor = v;
            cursor_moved = true;
        }
    }
    let dragging: Option<usize> = u.data(|d| d.get_temp(id.with("drag")));
    if resp.dragged()
        && let Some(ptr) = resp.interact_pointer_pos()
    {
        let mut v = plot.to_value(rect, ptr);
        v = (v * 100.0).round() / 100.0;
        match (dragging, &mut *motion) {
            (Some(i), AnimMotion::Blend1D { points, .. }) => {
                if let Some(pt) = points.get_mut(i) {
                    changed |= pt.value != v.x;
                    pt.value = v.x;
                }
            }
            (Some(i), AnimMotion::Blend2D { points, .. }) => {
                if let Some(pt) = points.get_mut(i) {
                    changed |= pt.position != v;
                    pt.position = v;
                }
            }
            (None, _) if live.is_none() => {
                if !two_d {
                    v.y = 0.0;
                }
                cursor_moved |= *cursor != v;
                *cursor = v;
            }
            _ => {}
        }
    }
    if resp.drag_stopped() {
        u.data_mut(|d| d.remove::<usize>(id.with("drag")));
    }
    // Points with their weights.
    for (i, (name, v)) in positions.iter().enumerate() {
        let s = screen(*v);
        let w = weights
            .as_ref()
            .ok()
            .and_then(|w| w.get(i))
            .copied()
            .unwrap_or(0.0);
        let known = clips.is_empty() || clips.iter().any(|(n, _)| n == name);
        let color = if known {
            PALETTE.accent
        } else {
            PALETTE.warning
        };
        if w > 0.001 {
            p.circle_filled(s, 5.0 + 9.0 * w, color.gamma_multiply(0.25));
        }
        p.circle_filled(s, 5.0, color);
        let text = if w > 0.001 {
            format!("{name} {:.0}%", w * 100.0)
        } else {
            name.clone()
        };
        let above = two_d || i % 2 == 0;
        p.text(
            s + vec2(0.0, if above { -9.0 } else { 9.0 }),
            if above {
                Align2::CENTER_BOTTOM
            } else {
                Align2::CENTER_TOP
            },
            text,
            FontId::proportional(11.0),
            PALETTE.text,
        );
    }
    // The preview (or live) point.
    let c = screen(shown);
    let color = if live.is_some() {
        PALETTE.success
    } else {
        Color32::WHITE
    };
    p.line_segment(
        [c - vec2(7.0, 0.0), c + vec2(7.0, 0.0)],
        Stroke::new(1.5, color),
    );
    p.line_segment(
        [c - vec2(0.0, 7.0), c + vec2(0.0, 7.0)],
        Stroke::new(1.5, color),
    );
    p.circle_stroke(c, 4.0, Stroke::new(1.5, color));
    let caption = if two_d {
        format!("({}, {})", trim(shown.x), trim(shown.y))
    } else {
        trim(shown.x)
    };
    p.text(
        rect.right_bottom() + vec2(-6.0, -4.0),
        Align2::RIGHT_BOTTOM,
        caption,
        FontId::monospace(11.0),
        color,
    );
    if let Err(e) = &weights {
        u.label(
            RichText::new(format!("{}  {e}", icons::WARNING))
                .small()
                .color(PALETTE.warning),
        );
    } else {
        widgets::hint(
            u,
            if live.is_some() {
                "Live: the point follows the parameters of the preview (or of the debugged character while playing)."
            } else {
                "Drag a clip's dot to move it; click or drag elsewhere to preview the blend there."
            },
        );
    }
    // Point list.
    let mut remove = None;
    match motion {
        AnimMotion::Blend1D { points, .. } => {
            for (i, pt) in points.iter_mut().enumerate() {
                u.push_id(("pt", i), |u| {
                    u.horizontal(|u| {
                        changed |= small_clip_combo(u, &mut pt.clip, clips);
                        changed |=
                            widgets::drag_f32(u, &mut pt.value, 0.01, -1.0e4..=1.0e4).changed();
                        if widgets::icon_button(u, icons::X, "Remove the clip").clicked() {
                            remove = Some(i);
                        }
                    });
                });
            }
            if let Some(i) = remove {
                points.remove(i);
                changed = true;
            }
            if points.len() < MAX_GRAPH_BLEND_POINTS
                && let Some(c) = add_point_button(u, clips)
            {
                let next = points
                    .iter()
                    .map(|p| p.value)
                    .fold(f32::NEG_INFINITY, f32::max);
                points.push(BlendPoint1D {
                    clip: c,
                    value: if next.is_finite() { next + 1.0 } else { 0.0 },
                });
                changed = true;
            }
        }
        AnimMotion::Blend2D { points, .. } => {
            for (i, pt) in points.iter_mut().enumerate() {
                u.push_id(("pt", i), |u| {
                    u.horizontal(|u| {
                        changed |= small_clip_combo(u, &mut pt.clip, clips);
                        changed |= widgets::drag_f32(u, &mut pt.position.x, 0.01, -1.0e4..=1.0e4)
                            .changed();
                        changed |= widgets::drag_f32(u, &mut pt.position.y, 0.01, -1.0e4..=1.0e4)
                            .changed();
                        if widgets::icon_button(u, icons::X, "Remove the clip").clicked() {
                            remove = Some(i);
                        }
                    });
                });
            }
            if let Some(i) = remove {
                points.remove(i);
                changed = true;
            }
            if points.len() < MAX_GRAPH_BLEND_POINTS
                && let Some(c) = add_point_button(u, clips)
            {
                points.push(BlendPoint2D {
                    clip: c,
                    position: *cursor,
                });
                changed = true;
            }
        }
        AnimMotion::Clip { .. } => {}
    }
    (changed, cursor_moved)
}

/// The weight of every point at `at`, or why the points make no blend space.
fn blend_weights(points: &[(String, GVec2)], at: GVec2) -> Result<Vec<f32>, String> {
    if points.is_empty() {
        return Err("Add clips to blend".into());
    }
    let space = BlendSpace::new(
        points
            .iter()
            .enumerate()
            .map(|(clip, (_, position))| BlendPoint {
                clip,
                position: *position,
            })
            .collect(),
    )
    .map_err(|e| match e {
        ember_runtime::ember_animation::BlendSpaceError::Duplicate(a, b) => format!(
            "\"{}\" and \"{}\" sit at the same position: move one",
            points[a].0, points[b].0
        ),
        e => e.to_string(),
    })?;
    let mut out = Vec::new();
    space.weights(at, &mut out);
    Ok(out)
}

fn small_clip_combo(u: &mut Ui, clip: &mut String, clips: &[(String, f32)]) -> bool {
    let mut changed = false;
    let known = clips.is_empty() || clips.iter().any(|(n, _)| n == clip);
    let text = if known {
        RichText::new(clip.as_str())
    } else {
        RichText::new(format!("{}  {clip}", icons::WARNING)).color(PALETTE.warning)
    };
    egui::ComboBox::from_id_salt("clip")
        .selected_text(text)
        .truncate()
        .width(110.0)
        .height(320.0)
        .show_ui(u, |u| {
            for (n, _) in clips {
                if u.selectable_label(clip == n, n).clicked() && clip != n {
                    *clip = n.clone();
                    changed = true;
                }
            }
        });
    changed
}

fn add_point_button(u: &mut Ui, clips: &[(String, f32)]) -> Option<String> {
    let mut out = None;
    u.menu_button(format!("{}  Add clip", icons::PLUS), |m| {
        egui::ScrollArea::vertical().max_height(320.0).show(m, |m| {
            for (n, _) in clips {
                if m.button(n).clicked() {
                    out = Some(n.clone());
                    m.close();
                }
            }
        });
        if clips.is_empty() {
            m.label(
                RichText::new("Set the graph's model to list its clips")
                    .small()
                    .color(PALETTE.text_faint),
            );
        }
    });
    out
}

// ------------------------------------------------------------------------------ notifies

fn notifies_section(
    u: &mut Ui,
    doc: &mut GraphDoc,
    motion_clips: &[String],
    clips: &[(String, f32)],
) {
    let key = u.make_persistent_id("notify_clip");
    let mut which: usize = u.data(|d| d.get_temp(key)).unwrap_or(0);
    which = which.min(motion_clips.len() - 1);
    if motion_clips.len() > 1 {
        let names: Vec<&str> = motion_clips.iter().map(String::as_str).collect();
        widgets::combo_row(u, "Clip", "notify_clip_combo", &mut which, &names);
        u.data_mut(|d| d.insert_temp(key, which));
    }
    let clip = &motion_clips[which];
    let duration = clips
        .iter()
        .find(|(n, _)| n == clip)
        .map_or(0.0, |(_, d)| *d);
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    if duration <= 0.0 {
        widgets::hint(
            u,
            "Set the graph's model to place notifies on this clip's timeline.",
        );
        return;
    }
    if notify_timeline(
        u,
        ("graph_notifies", clip.as_str()),
        &mut graph.events,
        clip,
        duration,
        &mut doc.timeline,
    ) {
        doc.edited("Edit notifies");
    }
    widgets::hint(
        u,
        "Notifies call the script hook on_animation_event(name) when the clip plays past them (footsteps, sounds, hit frames). Click the timeline to move the playhead; double-click adds a notify there.",
    );
}

/// A clip timeline with its notifies (the events of `clip` in `events`): drag a marker to
/// move it, click to move the playhead, double-click to add a notify there; the selected
/// notify's name and time are edited below. Returns whether `events` changed.
pub fn notify_timeline(
    u: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    events: &mut Vec<AnimationEvent>,
    clip: &str,
    duration: f32,
    state: &mut TimelineState,
) -> bool {
    let id = u.make_persistent_id(id);
    let mut changed = false;
    let w = u.available_width().max(120.0);
    let (rect, resp) = u.allocate_exact_size(vec2(w, 46.0), Sense::click_and_drag());
    let p = u.painter_at(rect);
    let bar = Rect::from_min_max(
        pos2(rect.left() + 6.0, rect.top() + 18.0),
        pos2(rect.right() - 6.0, rect.bottom() - 4.0),
    );
    p.rect_filled(bar, 3.0, PALETTE.bg_deep);
    p.rect_stroke(
        bar,
        3.0,
        Stroke::new(1.0, PALETTE.border),
        StrokeKind::Inside,
    );
    let x_of = |t: f32| bar.left() + bar.width() * (t / duration).clamp(0.0, 1.0);
    let t_of = |x: f32| ((x - bar.left()) / bar.width().max(1.0)).clamp(0.0, 1.0) * duration;
    // Ticks: tenths of a second when they fit, else whole seconds.
    let step = if duration / 0.1 < bar.width() / 8.0 {
        0.1
    } else {
        1.0
    };
    let mut t = 0.0f32;
    let mut k = 0u32;
    while t <= duration + 1e-4 {
        let major = k.is_multiple_of(10) || step >= 1.0;
        let x = x_of(t);
        let top = if major { bar.top() } else { bar.bottom() - 6.0 };
        p.line_segment(
            [pos2(x, top), pos2(x, bar.bottom())],
            Stroke::new(1.0, PALETTE.bg_raised),
        );
        k += 1;
        t = k as f32 * step;
    }
    p.text(
        pos2(bar.right(), rect.top()),
        Align2::RIGHT_TOP,
        format!("{duration:.2} s"),
        FontId::proportional(10.0),
        PALETTE.text_faint,
    );
    let mine: Vec<usize> = (0..events.len())
        .filter(|&i| events[i].clip == clip)
        .collect();
    // Pointer.
    let grab_key = id.with("grab");
    if resp.drag_started() {
        let press = u
            .input(|i| i.pointer.press_origin())
            .unwrap_or(rect.center());
        let grabbed = mine
            .iter()
            .map(|&i| (i, (x_of(events[i].time) - press.x).abs()))
            .filter(|(_, d)| *d < 7.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i);
        if let Some(i) = grabbed {
            state.selected = Some(i);
            u.data_mut(|d| d.insert_temp(grab_key, i));
        }
    }
    let grabbed: Option<usize> = u.data(|d| d.get_temp(grab_key));
    if let Some(ptr) = resp.interact_pointer_pos() {
        match grabbed {
            Some(i) if resp.dragged() => {
                if let Some(e) = events.get_mut(i) {
                    let t = (t_of(ptr.x) * 1000.0).round() / 1000.0;
                    changed |= e.time != t;
                    e.time = t;
                }
            }
            None if resp.dragged() || resp.clicked() => {
                state.playhead = t_of(ptr.x);
                let hit = mine
                    .iter()
                    .copied()
                    .find(|&i| (x_of(events[i].time) - ptr.x).abs() < 7.0);
                if resp.clicked() {
                    state.selected = hit;
                }
            }
            _ => {}
        }
    }
    if resp.drag_stopped() {
        u.data_mut(|d| d.remove::<usize>(grab_key));
    }
    if resp.double_clicked()
        && let Some(ptr) = resp.interact_pointer_pos()
        && events.len() < ember_runtime::core::anim_graph::MAX_GRAPH_EVENTS
    {
        let name = ember_runtime::core::anim_graph::unique_name("notify", |n| {
            events.iter().any(|e| e.name == n && e.clip == clip)
        });
        events.push(AnimationEvent {
            clip: clip.to_string(),
            name,
            time: (t_of(ptr.x) * 1000.0).round() / 1000.0,
        });
        state.selected = Some(events.len() - 1);
        changed = true;
    }
    // Markers.
    for &i in &mine {
        let e = &events[i];
        let x = x_of(e.time);
        let selected = state.selected == Some(i);
        let color = if selected {
            PALETTE.accent
        } else {
            PALETTE.warning
        };
        p.line_segment(
            [pos2(x, bar.top()), pos2(x, bar.bottom())],
            Stroke::new(if selected { 2.0 } else { 1.2 }, color),
        );
        p.add(Shape::convex_polygon(
            vec![
                pos2(x, bar.top() + 6.0),
                pos2(x - 5.0, bar.top()),
                pos2(x + 5.0, bar.top()),
            ],
            color,
            Stroke::NONE,
        ));
        p.text(
            pos2(x, bar.top() - 2.0),
            Align2::CENTER_BOTTOM,
            &e.name,
            FontId::proportional(10.0),
            color,
        );
    }
    let x = x_of(state.playhead);
    p.line_segment(
        [pos2(x, bar.top()), pos2(x, bar.bottom())],
        Stroke::new(1.5, Color32::WHITE),
    );
    // The selected notify.
    if let Some(i) = state
        .selected
        .filter(|&i| events.get(i).is_some_and(|e| e.clip == clip))
    {
        let mut remove = false;
        u.horizontal(|u| {
            let e = &mut events[i];
            let wid = (u.available_width() - 110.0).max(60.0);
            let r = u.add(
                egui::TextEdit::singleline(&mut e.name)
                    .desired_width(wid)
                    .char_limit(MAX_NAME_LEN),
            );
            changed |= r.changed();
            changed |= widgets::drag_f32(u, &mut e.time, 0.001, 0.0..=duration).changed();
            u.label(RichText::new("s").color(PALETTE.text_faint));
            remove = widgets::icon_button(u, icons::TRASH, "Delete the notify").clicked();
        });
        if remove {
            events.remove(i);
            state.selected = None;
            changed = true;
        }
    }
    u.horizontal(|u| {
        if u.add_enabled(
            events.len() < ember_runtime::core::anim_graph::MAX_GRAPH_EVENTS,
            egui::Button::new(format!(
                "{}  Add notify at {:.2} s",
                icons::PLUS,
                state.playhead
            )),
        )
        .clicked()
        {
            let name = ember_runtime::core::anim_graph::unique_name("notify", |n| {
                events.iter().any(|e| e.name == n && e.clip == clip)
            });
            events.push(AnimationEvent {
                clip: clip.to_string(),
                name,
                time: (state.playhead * 1000.0).round() / 1000.0,
            });
            state.selected = Some(events.len() - 1);
            changed = true;
        }
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_weights_explain_duplicate_points() {
        let pts = vec![
            ("Walk".to_string(), GVec2::ZERO),
            ("Run".to_string(), GVec2::new(2.0, 0.0)),
        ];
        let w = blend_weights(&pts, GVec2::new(1.0, 0.0)).unwrap();
        assert!((w[0] - 0.5).abs() < 1e-4 && (w[1] - 0.5).abs() < 1e-4);
        let dup = vec![
            ("Walk".to_string(), GVec2::ZERO),
            ("Run".to_string(), GVec2::ZERO),
        ];
        assert!(
            blend_weights(&dup, GVec2::ZERO)
                .unwrap_err()
                .contains("same position")
        );
        assert!(blend_weights(&[], GVec2::ZERO).is_err());
    }

    #[test]
    fn issues_mark_their_state() {
        let issues = vec![GraphIssue {
            at: "layer 0 \"Base\", state \"Walk\"".into(),
            message: "x".into(),
        }];
        assert!(state_has_issue(&issues, 0, "Base", "Walk"));
        assert!(!state_has_issue(&issues, 0, "Base", "Run"));
        assert!(!state_has_issue(&issues, 1, "Base", "Walk"));
    }
}

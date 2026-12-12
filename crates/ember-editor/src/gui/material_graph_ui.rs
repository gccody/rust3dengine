//! The material graph panel: one dock tab per `.matgraph` file, laid out like Unreal's
//! Material Editor and Unity's Shader Graph.
//!
//! * **Canvas** (centre): nodes with input pins on the left and output pins on the right,
//!   wired with curves coloured by the value's type. The wheel zooms around the pointer,
//!   dragging with the right or middle button pans, F frames everything. Drag from a pin
//!   to another to connect (dragging from a connected input picks its wire up, Alt+click
//!   on an input disconnects it); drop a wire on a node to connect it to the fitting pin
//!   on the row under the pointer (else the node's first free fitting pin), or on empty
//!   space to add a node that takes it. Links that run backwards loop under the two nodes
//!   instead of cutting behind them, and node titles keep a readable size zoomed out.
//!   Right-click (or Space) opens the searchable add-node menu at the pointer. Dragging
//!   empty space draws a selection box; selected nodes move together, Delete removes them,
//!   Ctrl+C / Ctrl+V / Ctrl+D copy, paste and duplicate them, C wraps them in a comment box
//!   (dragging a comment's title moves everything inside it). A node whose code does not
//!   type-check is outlined in red with the reason under it.
//! * **Details** (right): the live preview on a sphere, cube or plane, then what is
//!   selected (a parameter's name, default and range; a constant's value; the constants of
//!   unconnected inputs), or with nothing selected the graph's settings, its parameters,
//!   its problems and the materials using it, with **Create Material**.
//!
//! Edits are written when the interaction that made them ends, as one undo step each
//! ([`EditorCore::write_material_graph`]); the scene renderer's change polling then
//! recompiles the shader, so the viewport (and a running game) updates within a moment.
//! The panel reloads the file when it changes on disk (an undo, the RPC server, another
//! program). The geometry lives in [`super::material_graph_view`].

use std::collections::BTreeSet;

use ember_runtime::core::assets::AssetSource;
use std::time::{Instant, SystemTime};

use egui::{
    Align2, Color32, CornerRadius, FontId, Key, PointerButton, Pos2, Rect, RichText, Sense, Shape,
    Stroke, StrokeKind, Ui, pos2, vec2,
};
use ember_runtime::core::glam::{Vec2 as GVec2, Vec3, Vec4};
use ember_runtime::core::material_graph::{
    self as mg, GraphComment, MaterialGraph, MaterialSlot, MathOp, NodeKind, NoiseKind, PinClass,
    PinDefault, PreviewShape, TextureKind, ValueType, graph_to_ron, node_category, node_inputs,
    node_outputs, node_title, parse_graph,
};

use super::anim_graph_view::GraphView;
use super::icons;
use super::material_graph_view::{
    self as view, CommentHit, PinRef, has_body, input_pos, node_size, output_pos,
};
use super::previews::INSPECTOR_SIZE;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::widgets::{self, row};
use crate::core::{EditorCore, GraphCheck};

/// Prefix of graph fragments on the clipboard.
const CLIPBOARD_TAG: &str = "// ember material graph nodes\n";

/// An open material graph and the panel's state for it.
#[derive(Debug, Default)]
pub struct GraphDoc {
    /// Normalized graph path.
    pub path: String,
    /// The graph as edited (`None` when it could not be read).
    pub graph: Option<MaterialGraph>,
    /// The graph as last read or written.
    saved: Option<MaterialGraph>,
    /// Modification time of the file when last read or written.
    modified: Option<SystemTime>,
    /// Whether the file was read at least once.
    loaded: bool,
    /// Why the file could not be read or written.
    pub error: Option<String>,
    /// The last check (errors on nodes, parameters, generated code).
    pub check: GraphCheck,
    /// Selected nodes.
    pub selection: BTreeSet<u32>,
    /// Selected comment box.
    pub comment: Option<usize>,
    /// Pan and zoom (`None`: frame everything on the next draw).
    pub view: Option<GraphView>,
    /// The canvas drag in progress.
    drag: Option<Drag>,
    /// The add-node menu, when open.
    pub menu: Option<AddMenu>,
    /// The node a context menu was opened on.
    node_menu: Option<u32>,
    /// Undo label of the pending edit.
    label: String,
    /// Show the generated WGSL in the details column.
    pub show_code: bool,
    /// Re-render the preview continuously (for graphs using Time).
    pub animate: bool,
    /// When the animated preview was last refreshed.
    last_frame: Option<Instant>,
    /// Where the pointer last was over the canvas (graph units), for pastes and Space.
    pointer: Option<GVec2>,
    /// The material functions the graph calls and their times when it was read: one
    /// changing re-checks the graph.
    deps: Vec<(String, Option<SystemTime>)>,
    /// The project's material functions (offered by the add-node menu), read with the
    /// graph.
    functions: Vec<(String, mg::FunctionSignature)>,
}

/// The searchable add-node menu.
#[derive(Clone, Debug, PartialEq)]
pub struct AddMenu {
    /// Screen position of its top-left corner.
    pub screen: Pos2,
    /// Graph point the node is placed at.
    pub at: GVec2,
    /// Search text.
    pub query: String,
    /// The pin a wire was dropped from (the new node connects to it).
    pub from: Option<PinRef>,
    /// The search field still needs the keyboard focus.
    focus: bool,
}

impl AddMenu {
    /// A menu at `screen` placing nodes at `at`.
    #[must_use]
    pub fn new(screen: Pos2, at: GVec2, from: Option<PinRef>) -> Self {
        Self {
            screen,
            at,
            query: String::new(),
            from,
            focus: true,
        }
    }
}

/// A canvas drag.
#[derive(Clone, Debug, PartialEq)]
enum Drag {
    /// Moving the view.
    Pan,
    /// Moving nodes (and comment boxes): where the pointer started, and where they were.
    Move {
        start: GVec2,
        nodes: Vec<(u32, GVec2)>,
        comments: Vec<(usize, GVec2)>,
    },
    /// A wire being drawn from a pin.
    Wire(PinRef),
    /// A selection box from a screen point.
    Box(Pos2),
    /// Resizing a comment box.
    Resize {
        index: usize,
        start: GVec2,
        size: GVec2,
    },
}

impl GraphDoc {
    /// A document for `path` (read on its first draw).
    #[must_use]
    pub fn new(path: &str) -> Self {
        Self {
            path: path.to_string(),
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
        let deps_fresh = self.deps.iter().all(|(f, t)| core.assets.modified(f) == *t);
        if self.loaded && modified == self.modified && deps_fresh {
            return;
        }
        match core.read_material_graph(&self.path) {
            Ok(g) => {
                // Function nodes follow their functions' current inputs and outputs (the
                // update is saved as its own step).
                let mut fresh = g.clone();
                if core.refresh_function_calls(&mut fresh) {
                    self.edited("Update function pins");
                }
                self.check = core.check_graph_at(&self.path, &fresh);
                self.graph = Some(fresh);
                self.saved = Some(g);
                self.error = None;
                self.deps =
                    ember_runtime::material_shaders::shader_files(core.assets.as_ref(), &self.path)
                        .into_iter()
                        .skip(1)
                        .collect();
                self.functions = core.material_functions();
            }
            Err(e) => {
                self.graph = None;
                self.saved = None;
                self.check = GraphCheck::default();
                self.error = Some(e.to_string());
            }
        }
        self.modified = modified;
        self.loaded = true;
        self.fix_selection();
    }

    /// Writes pending edits as one undo step. A write the editor refuses (over a limit) is
    /// undone in the panel and reported.
    pub fn commit(&mut self, core: &mut EditorCore) -> Result<bool, String> {
        if !self.pending() {
            return Ok(false);
        }
        let Some(graph) = self.graph.clone() else {
            return Ok(false);
        };
        let label = std::mem::take(&mut self.label);
        match core.write_material_graph(&self.path, &graph, &label) {
            Ok(w) => {
                self.check = w.check;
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
    pub fn edited(&mut self, label: &str) {
        if self.label.is_empty() {
            self.label = label.to_string();
        }
    }

    fn fix_selection(&mut self) {
        let Some(g) = &self.graph else {
            self.selection.clear();
            self.comment = None;
            return;
        };
        self.selection.retain(|id| g.node(*id).is_some());
        if self.comment.is_some_and(|c| c >= g.comments.len()) {
            self.comment = None;
        }
    }

    /// The problems of node `id` from the last check.
    #[must_use]
    pub fn node_errors(&self, id: u32) -> Vec<&mg::GraphDiagnostic> {
        self.check
            .errors
            .iter()
            .filter(|e| e.node == Some(id))
            .collect()
    }

    /// Adds a node of `kind` at `at` (and connects it to the menu's pin), selecting it.
    pub fn add_node(&mut self, kind: NodeKind, at: GVec2, from: Option<&PinRef>) -> Option<u32> {
        let graph = self.graph.as_mut()?;
        let title = node_title(&kind);
        // Never on top of another node: the nearest free spot instead.
        let wanted = view::snap(at);
        let free = super::graph_place::free_spot(
            vec2(wanted.x, wanted.y),
            node_size(&kind),
            &view::all_rects(graph),
        );
        let id = match graph.add_node(kind, view::snap(GVec2::new(free.x, free.y))) {
            Ok(id) => id,
            Err(e) => {
                self.error = Some(e.to_string());
                return None;
            }
        };
        if let Some(pin) = from {
            connect_new(graph, pin, id, &self.check);
        }
        self.selection = BTreeSet::from([id]);
        self.comment = None;
        self.edited(&format!("Add {title}"));
        Some(id)
    }

    /// Deletes the selection (nodes and a selected comment box).
    pub fn delete_selection(&mut self) -> bool {
        let Some(graph) = self.graph.as_mut() else {
            return false;
        };
        let mut changed = graph.remove_nodes(&self.selection) > 0;
        if let Some(c) = self.comment.take()
            && c < graph.comments.len()
        {
            graph.comments.remove(c);
            changed = true;
        }
        self.selection.clear();
        if changed {
            self.edited("Delete nodes");
        }
        changed
    }

    /// The selection as clipboard text.
    #[must_use]
    pub fn copy_text(&self) -> Option<String> {
        let graph = self.graph.as_ref()?;
        let fragment = graph.fragment(&self.selection);
        if fragment.nodes.is_empty() {
            return None;
        }
        graph_to_ron(&fragment)
            .ok()
            .map(|t| format!("{CLIPBOARD_TAG}{t}"))
    }

    /// Pastes clipboard text (from [`Self::copy_text`]) with its top-left node at `at`;
    /// selects the pasted nodes. Text that is not a graph fragment is ignored.
    pub fn paste_text(&mut self, text: &str, at: GVec2) -> bool {
        let Some(body) = text.strip_prefix(CLIPBOARD_TAG) else {
            return false;
        };
        let Ok(fragment) = parse_graph(body) else {
            return false;
        };
        let Some(graph) = self.graph.as_mut() else {
            return false;
        };
        let min = fragment
            .nodes
            .iter()
            .map(|n| n.pos)
            .reduce(GVec2::min)
            .unwrap_or(GVec2::ZERO);
        match graph.paste(&fragment, view::snap(at) - min) {
            Ok(ids) if !ids.is_empty() => {
                self.selection = ids.into_iter().collect();
                self.comment = None;
                self.edited("Paste nodes");
                true
            }
            Ok(_) => false,
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }

    /// Duplicates the selection a little down and right.
    pub fn duplicate(&mut self) -> bool {
        let Some(text) = self.copy_text() else {
            return false;
        };
        let at = self
            .graph
            .as_ref()
            .and_then(|g| {
                self.selection
                    .iter()
                    .filter_map(|id| g.node(*id).map(|n| n.pos))
                    .reduce(GVec2::min)
            })
            .unwrap_or(GVec2::ZERO)
            + GVec2::new(32.0, 32.0);
        let ok = self.paste_text(&text, at);
        if ok {
            self.label = "Duplicate nodes".into();
        }
        ok
    }

    /// Wraps the selection (or a default box at `at`) in a new comment box.
    pub fn add_comment(&mut self, at: GVec2) {
        let Some(graph) = self.graph.as_mut() else {
            return;
        };
        if graph.comments.len() >= mg::MAX_COMMENTS {
            return;
        }
        let (pos, size) = view::comment_around(graph, &self.selection, at);
        graph.comments.push(GraphComment {
            pos,
            size,
            ..GraphComment::default()
        });
        self.comment = Some(graph.comments.len() - 1);
        self.edited("Add comment");
    }

    /// Frames every node on the next draw.
    pub fn frame_all(&mut self) {
        self.view = None;
    }
}

/// Connects the new node `id` to `pin` (the pin a wire was dropped from) through its first
/// compatible pin.
fn connect_new(graph: &mut MaterialGraph, pin: &PinRef, id: u32, check: &GraphCheck) {
    let Some(kind) = graph.node(id).map(|n| n.kind.clone()) else {
        return;
    };
    if pin.input {
        let class = graph
            .node(pin.node)
            .and_then(|n| node_inputs(&n.kind).into_iter().find(|p| p.name == pin.pin))
            .map(|p| p.class);
        if let Some(out) = class.and_then(|c| view::first_output(&kind, c)) {
            let _ = graph.connect(id, out, pin.node, &pin.pin);
        }
    } else {
        let ty = pin_type(graph, pin, check);
        if let Some(input) = view::first_input(&kind, ty) {
            let _ = graph.connect(pin.node, &pin.pin, id, input);
        }
    }
}

/// The type an output pin delivers (fixed, or as last checked).
fn pin_type(graph: &MaterialGraph, pin: &PinRef, check: &GraphCheck) -> Option<ValueType> {
    let n = graph.node(pin.node)?;
    let spec = node_outputs(&n.kind)
        .into_iter()
        .find(|o| o.name == pin.pin)?;
    spec.ty
        .or_else(|| check.types.get(&(pin.node, pin.pin.clone())).copied())
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The tab title: the file name without its extension, marked while edits are pending.
#[must_use]
pub fn title(ui: &UiState, path: &str) -> String {
    let stem = file_name(path)
        .strip_suffix(mg::MATERIAL_GRAPH_EXTENSION)
        .or_else(|| file_name(path).strip_suffix(mg::MATERIAL_FUNCTION_EXTENSION))
        .unwrap_or(file_name(path));
    let doc = ui.material_graphs.get(path);
    let pending = doc.is_some_and(GraphDoc::pending);
    let broken = doc.is_some_and(|d| !d.check.errors.is_empty());
    format!(
        "{}  {stem}{}{}",
        icons::CIRCLE_HALF,
        if broken { " ⚠" } else { "" },
        if pending { " •" } else { "" }
    )
}

/// Opens graph `path` in its panel (next to the scene view).
pub fn open(ui: &mut UiState, path: &str) {
    match crate::core::editable_graph_path(path) {
        Ok(p) => ui.open_tab(Tab::MaterialGraph(p)),
        Err(e) => ui.error(e.to_string()),
    }
}

fn open_request_id() -> egui::Id {
    egui::Id::unique("material_graph_open_request")
}

/// Asks the editor to open graph `path` at the start of the next frame (for widgets drawn
/// without the editor state, such as a material's shader section).
pub fn request_open(ctx: &egui::Context, path: &str) {
    ctx.data_mut(|d| d.insert_temp(open_request_id(), path.to_string()));
}

/// The graph [`request_open`] asked for, once.
pub fn take_open_request(ctx: &egui::Context) -> Option<String> {
    ctx.data_mut(|d| d.remove_temp::<String>(open_request_id()))
}

/// Writes the pending edits of every open graph (before play starts, a scene switch, or the
/// editor closing).
pub fn commit_all(core: &mut EditorCore, ui: &mut UiState) {
    let mut errors = Vec::new();
    for doc in ui.material_graphs.values_mut() {
        if let Err(e) = doc.commit(core) {
            errors.push(format!("{}: {e}", doc.path));
        }
    }
    for e in errors {
        ui.error(e);
    }
}

/// Colour of wires and pins carrying `ty`.
#[must_use]
pub fn type_color(ty: Option<ValueType>) -> Color32 {
    match ty {
        Some(ValueType::Float) => Color32::from_rgb(0x9a, 0xa4, 0xb2),
        Some(ValueType::Vec2) => Color32::from_rgb(0x7c, 0xd6, 0x8c),
        Some(ValueType::Vec3) => Color32::from_rgb(0xe8, 0xc5, 0x4a),
        Some(ValueType::Vec4) => Color32::from_rgb(0xd9, 0x7a, 0xd6),
        Some(ValueType::Texture) => Color32::from_rgb(0xe0, 0x6c, 0x4c),
        Some(ValueType::Attributes) => Color32::from_rgb(0x5c, 0xc8, 0xc0),
        None => Color32::from_rgb(0x6f, 0xb4, 0xe6),
    }
}

fn category_color(category: &str) -> Color32 {
    match category {
        "Output" => Color32::from_rgb(0x8a, 0x3e, 0x3e),
        "Inputs" => Color32::from_rgb(0x3b, 0x5f, 0x86),
        "Constants" => Color32::from_rgb(0x4a, 0x56, 0x63),
        "Parameters" => Color32::from_rgb(0x2f, 0x76, 0x5c),
        "Textures" => Color32::from_rgb(0x8a, 0x55, 0x2c),
        "Math" => Color32::from_rgb(0x4d, 0x4a, 0x7a),
        "Noise" => Color32::from_rgb(0x6c, 0x4a, 0x7a),
        "UV" => Color32::from_rgb(0x3d, 0x72, 0x7a),
        "Functions" => Color32::from_rgb(0x2e, 0x6a, 0x8a),
        "Layers" => Color32::from_rgb(0x2c, 0x7a, 0x70),
        _ => Color32::from_rgb(0x5a, 0x5a, 0x42),
    }
}

/// The type an input pin shows (its class's type; generic pins have none).
fn input_type(class: PinClass) -> Option<ValueType> {
    match class {
        PinClass::Fixed(t) => Some(t),
        PinClass::Coords => Some(ValueType::Vec3),
        PinClass::Generic | PinClass::Any => None,
    }
}

fn trim(v: f32) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" {
        "0".into()
    } else {
        s.to_string()
    }
}

/// The value line a node shows under its pins.
fn body_text(kind: &NodeKind) -> String {
    let v3 = |v: Vec3| format!("{}, {}, {}", trim(v.x), trim(v.y), trim(v.z));
    match kind {
        NodeKind::Scalar(v) => trim(*v),
        NodeKind::Vector2(v) => format!("{}, {}", trim(v.x), trim(v.y)),
        NodeKind::Vector3(v) | NodeKind::Color(v) => v3(*v),
        NodeKind::Vector4(v) => format!("{}, {}", v3(v.truncate()), trim(v.w)),
        NodeKind::ScalarParameter {
            default, min, max, ..
        } => format!("{}  [{} – {}]", trim(*default), trim(*min), trim(*max)),
        NodeKind::VectorParameter { default, .. } => {
            format!("{}, {}", v3(default.truncate()), trim(default.w))
        }
        NodeKind::ColorParameter { default, .. } => v3(*default),
        NodeKind::TextureParameter { default, kind, .. } => {
            let kind = TextureKind::ALL
                .iter()
                .find(|(k, _)| k == kind)
                .map_or("", |(_, l)| l);
            if default.is_empty() {
                format!("{kind} · no default")
            } else {
                format!("{kind} · {}", file_name(default))
            }
        }
        _ => String::new(),
    }
}

/// The colour swatch a colour node shows.
fn swatch(kind: &NodeKind) -> Option<Color32> {
    let c = match kind {
        NodeKind::Color(c) | NodeKind::ColorParameter { default: c, .. } => *c,
        _ => return None,
    };
    let to = |x: f32| (x.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8;
    Some(Color32::from_rgb(to(c.x), to(c.y), to(c.z)))
}

/// The panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, path: &str) {
    let mut doc = ui
        .material_graphs
        .remove(path)
        .unwrap_or_else(|| GraphDoc::new(path));
    doc.sync(core);
    let tab = Tab::MaterialGraph(path.to_string());
    let keyboard = super::focus::has_keyboard(ui, &tab);
    toolbar(u, core, ui, &mut doc);
    if doc.graph.is_none() {
        let msg = doc.error.clone().unwrap_or_else(|| "Loading…".into());
        widgets::empty_state(
            u,
            icons::WARNING,
            "This material graph cannot be opened",
            &format!("{msg}\n\nFix the file (it is RON text) or undo the change that broke it."),
        );
        ui.material_graphs.insert(path.to_string(), doc);
        return;
    }
    let width = u.available_width();
    egui::Panel::right(("material_graph_details", path))
        .resizable(true)
        .default_size((width * 0.3).clamp(250.0, 340.0))
        .size_range(220.0..=560.0)
        .show(u, |u| {
            egui::ScrollArea::vertical()
                .id_salt(("material_graph_details_scroll", path))
                .auto_shrink([false, false])
                .show(u, |u| details(u, core, ui, &mut doc));
        });
    let rect = u.available_rect_before_wrap();
    canvas(u, rect, &mut doc, keyboard);
    add_menu(u, &mut doc);
    let idle =
        u.ctx().input(|i| !i.pointer.any_down()) && u.ctx().memory(|m| m.focused().is_none());
    if idle && doc.menu.is_none() {
        match doc.commit(core) {
            Ok(true) => {
                ui.previews.invalidate(&doc.path);
                ui.status(format!("Saved {}", doc.path));
            }
            Ok(false) => {}
            Err(e) => ui.error(format!("{}: {e}", doc.path)),
        }
    }
    if doc.animate {
        let now = Instant::now();
        if doc
            .last_frame
            .is_none_or(|t| now.duration_since(t).as_secs_f32() > 0.1)
        {
            doc.last_frame = Some(now);
            ui.previews.invalidate(&doc.path);
        }
        u.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    ui.material_graphs.insert(path.to_string(), doc);
}

fn toolbar(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, doc: &mut GraphDoc) {
    u.horizontal(|u| {
        u.add_space(6.0);
        u.label(RichText::new(file_name(&doc.path)).strong());
        let errors = doc.check.errors.len();
        if doc.graph.is_some() {
            if errors == 0 {
                u.label(
                    RichText::new(format!("{}  Compiles", icons::CHECK_CIRCLE))
                        .color(PALETTE.success),
                )
                .on_hover_text("The graph compiles; materials using it show it.");
            } else {
                u.label(
                    RichText::new(format!(
                        "{}  {errors} error{}",
                        icons::WARNING_CIRCLE,
                        if errors == 1 { "" } else { "s" }
                    ))
                    .color(PALETTE.error),
                )
                .on_hover_text(
                    "Materials using the graph render magenta until it compiles; the nodes with problems are outlined in red.",
                );
            }
        }
        u.separator();
        if widgets::icon_text_button(u, icons::PLUS, "Add node")
            .on_hover_text("Search every node (right-click the canvas or press Space)")
            .clicked()
        {
            let at = doc.pointer.unwrap_or(GVec2::ZERO);
            let screen = u.min_rect().left_bottom() + vec2(80.0, 4.0);
            doc.menu = Some(AddMenu::new(screen, at, None));
        }
        if widgets::icon_text_button(u, icons::SQUARE, "Comment")
            .on_hover_text("Wrap the selected nodes in a comment box (C)")
            .clicked()
        {
            doc.add_comment(doc.pointer.unwrap_or(GVec2::ZERO));
        }
        if widgets::icon_button(u, icons::FRAME_CORNERS, "Frame everything (F)").clicked() {
            doc.frame_all();
        }
        u.separator();
        if mg::is_function_path(&doc.path) {
            u.label(RichText::new("Material function").color(PALETTE.text_dim))
                .on_hover_text(
                    "Use it in any material graph: Add node → Functions (or Layers for one with an attributes output). The preview shows its first output.",
                );
        } else if widgets::icon_text_button(u, icons::SPHERE, "Create Material")
            .on_hover_text("A material asset using this graph, with its parameters exposed to material instances")
            .clicked()
        {
            if let Err(e) = doc.commit(core) {
                ui.error(e);
            }
            match core.create_material_from_graph(&doc.path, None) {
                Ok(p) => {
                    ui.status(format!("Created {p}"));
                    super::assets::open_material(core, ui, &p);
                }
                Err(e) => ui.error(e.to_string()),
            }
        }
    });
    u.separator();
}

/// The canvas: background, comments, wires, nodes and every pointer and key interaction.
#[allow(clippy::too_many_lines)]
fn canvas(u: &mut Ui, rect: Rect, doc: &mut GraphDoc, keyboard: bool) {
    let resp = u.allocate_rect(rect, Sense::click_and_drag());
    let painter = u.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::ZERO, PALETTE.bg_deep);
    let Some(graph) = doc.graph.as_ref() else {
        return;
    };
    let mut gv = doc
        .view
        .unwrap_or_else(|| GraphView::framing(&view::all_rects(graph), rect.size()));
    let origin = rect.min;
    // Grid.
    let step = 32.0 * gv.zoom;
    if step >= 12.0 {
        let grid = Color32::from_rgba_unmultiplied(255, 255, 255, 8);
        let start = origin + gv.pan;
        let mut x = rect.left() + (start.x - rect.left()).rem_euclid(step);
        while x < rect.right() {
            painter.line_segment(
                [pos2(x, rect.top()), pos2(x, rect.bottom())],
                Stroke::new(1.0, grid),
            );
            x += step;
        }
        let mut y = rect.top() + (start.y - rect.top()).rem_euclid(step);
        while y < rect.bottom() {
            painter.line_segment(
                [pos2(rect.left(), y), pos2(rect.right(), y)],
                Stroke::new(1.0, grid),
            );
            y += step;
        }
    }
    let pointer = resp
        .hover_pos()
        .or_else(|| u.input(|i| i.pointer.interact_pos()));
    if let Some(p) = resp.hover_pos() {
        doc.pointer = Some(gv.to_graph(origin, p));
    }
    // Zoom.
    if resp.hovered() && doc.menu.is_none() {
        let (scroll, pinch) = u.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
        if let Some(p) = pointer {
            if scroll != 0.0 {
                gv.zoom_at(origin, p, (scroll * 0.0015).exp());
            }
            if pinch != 1.0 {
                gv.zoom_at(origin, p, pinch);
            }
        }
    }

    // Presses.
    let press_origin = u.input(|i| i.pointer.press_origin());
    if resp.drag_started_by(PointerButton::Primary)
        && let Some(start) = press_origin
    {
        let g = gv.to_graph(origin, start);
        let shift = u.input(|i| i.modifiers.shift || i.modifiers.command);
        doc.drag = start_drag(doc, g, start, shift);
    }
    if resp.drag_started_by(PointerButton::Middle) || resp.drag_started_by(PointerButton::Secondary)
    {
        doc.drag = Some(Drag::Pan);
        doc.menu = None;
    }
    if resp.dragged() {
        let delta = resp.drag_delta();
        match doc.drag.clone() {
            Some(Drag::Pan) => gv.pan += delta,
            Some(Drag::Move {
                start,
                nodes,
                comments,
            }) => {
                if let (Some(p), Some(graph)) = (pointer, doc.graph.as_mut()) {
                    let d = gv.to_graph(origin, p) - start;
                    for (id, from) in &nodes {
                        if let Some(n) = graph.node_mut(*id) {
                            n.pos = *from + d;
                        }
                    }
                    for (i, from) in &comments {
                        if let Some(c) = graph.comments.get_mut(*i) {
                            c.pos = *from + d;
                        }
                    }
                    if d.length_squared() > 0.0 {
                        doc.edited("Move nodes");
                    }
                }
            }
            Some(Drag::Resize { index, start, size }) => {
                if let (Some(p), Some(graph)) = (pointer, doc.graph.as_mut())
                    && let Some(c) = graph.comments.get_mut(index)
                {
                    let d = gv.to_graph(origin, p) - start;
                    c.size = (size + d).max(GVec2::new(80.0, 60.0));
                    doc.edited("Resize comment");
                }
            }
            _ => {}
        }
    }
    if resp.drag_stopped() {
        let drag = doc.drag.take();
        let end = pointer.map(|p| gv.to_graph(origin, p));
        match drag {
            Some(Drag::Move {
                nodes, comments, ..
            }) => {
                if let Some(graph) = doc.graph.as_mut() {
                    for (id, _) in &nodes {
                        if let Some(n) = graph.node_mut(*id) {
                            n.pos = view::snap(n.pos);
                        }
                    }
                    for (i, _) in &comments {
                        if let Some(c) = graph.comments.get_mut(*i) {
                            c.pos = view::snap(c.pos);
                        }
                    }
                }
            }
            Some(Drag::Wire(from)) => {
                if let (Some(g), Some(screen)) = (end, pointer) {
                    finish_wire(doc, &from, g, screen);
                }
            }
            Some(Drag::Box(start)) => {
                if let Some(p) = pointer
                    && let Some(graph) = doc.graph.as_ref()
                {
                    let a = gv.to_graph(origin, start);
                    let b = gv.to_graph(origin, p);
                    let r = Rect::from_two_pos(pos2(a.x, a.y), pos2(b.x, b.y));
                    let picked = view::nodes_in_rect(graph, r);
                    if u.input(|i| i.modifiers.shift || i.modifiers.command) {
                        doc.selection.extend(picked);
                    } else {
                        doc.selection = picked;
                    }
                    doc.comment = None;
                }
            }
            _ => {}
        }
    }
    // Clicks.
    if resp.clicked()
        && let Some(p) = pointer
    {
        let g = gv.to_graph(origin, p);
        click(doc, g, u.input(|i| i.modifiers));
    }
    if resp.secondary_clicked()
        && let Some(p) = pointer
    {
        let g = gv.to_graph(origin, p);
        let on = doc.graph.as_ref().and_then(|graph| view::node_at(graph, g));
        match on {
            Some(id) => {
                if !doc.selection.contains(&id) {
                    doc.selection = BTreeSet::from([id]);
                }
                doc.node_menu = Some(id);
            }
            None => {
                doc.node_menu = None;
                doc.menu = Some(AddMenu::new(p, g, None));
            }
        }
    }
    if doc.node_menu.is_some() {
        resp.context_menu(|m| node_menu(m, doc));
    }

    // Keys.
    let typing = u.ctx().memory(|m| m.focused().is_some());
    if keyboard && !typing && doc.menu.is_none() {
        let (del, frame, dup, comment, space, escape) = u.input(|i| {
            (
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                i.key_pressed(Key::F) && i.modifiers.is_none(),
                i.key_pressed(Key::D) && i.modifiers.command,
                i.key_pressed(Key::C) && i.modifiers.is_none(),
                i.key_pressed(Key::Space) && i.modifiers.is_none(),
                i.key_pressed(Key::Escape),
            )
        });
        let events = u.input(|i| i.events.clone());
        for e in events {
            match e {
                egui::Event::Copy => {
                    if let Some(t) = doc.copy_text() {
                        u.ctx().copy_text(t);
                    }
                }
                egui::Event::Cut => {
                    if let Some(t) = doc.copy_text() {
                        u.ctx().copy_text(t);
                        doc.delete_selection();
                    }
                }
                egui::Event::Paste(text) => {
                    let at = doc.pointer.unwrap_or(GVec2::ZERO);
                    doc.paste_text(&text, at);
                }
                _ => {}
            }
        }
        if del {
            doc.delete_selection();
        }
        if frame {
            doc.view = None;
            gv = GraphView::framing(
                &doc.graph.as_ref().map(view::all_rects).unwrap_or_default(),
                rect.size(),
            );
        }
        if dup {
            doc.duplicate();
        }
        if comment {
            doc.add_comment(doc.pointer.unwrap_or(GVec2::ZERO));
        }
        if space && let Some(p) = resp.hover_pos() {
            doc.menu = Some(AddMenu::new(p, gv.to_graph(origin, p), None));
        }
        if escape {
            doc.selection.clear();
            doc.comment = None;
        }
    }
    // Keep the view (the first frame's framing included) so it stays put across frames.
    doc.view = Some(gv);
    draw(&painter, rect, doc, &gv, pointer);
}

/// What a primary drag starting at graph point `g` does.
fn start_drag(doc: &mut GraphDoc, g: GVec2, screen: Pos2, shift: bool) -> Option<Drag> {
    let graph = doc.graph.as_mut()?;
    if let Some(pin) = view::pin_at(graph, g) {
        if pin.input {
            // Picking up a connected input's wire: drag it from its source.
            if let Some(link) = graph.link_into(pin.node, &pin.pin).cloned() {
                graph.disconnect(pin.node, &pin.pin);
                doc.edited("Disconnect");
                return Some(Drag::Wire(PinRef {
                    node: link.from,
                    pin: link.output,
                    input: false,
                }));
            }
        }
        return Some(Drag::Wire(pin));
    }
    if let Some(node) = view::node_at(graph, g) {
        if !doc.selection.contains(&node) {
            if !shift {
                doc.selection.clear();
            }
            doc.selection.insert(node);
            doc.comment = None;
        }
        let nodes = doc
            .selection
            .iter()
            .filter_map(|id| graph.node(*id).map(|n| (*id, n.pos)))
            .collect();
        return Some(Drag::Move {
            start: g,
            nodes,
            comments: Vec::new(),
        });
    }
    match view::comment_at(graph, g) {
        Some(CommentHit::Header(i)) => {
            doc.comment = Some(i);
            let inside = view::nodes_in_comment(graph, i);
            doc.selection = inside.iter().copied().collect();
            let nodes = inside
                .iter()
                .filter_map(|id| graph.node(*id).map(|n| (*id, n.pos)))
                .collect();
            let pos = graph.comments[i].pos;
            Some(Drag::Move {
                start: g,
                nodes,
                comments: vec![(i, pos)],
            })
        }
        Some(CommentHit::Corner(i)) => {
            doc.comment = Some(i);
            Some(Drag::Resize {
                index: i,
                start: g,
                size: graph.comments[i].size,
            })
        }
        None => Some(Drag::Box(screen)),
    }
}

/// A wire dropped at graph point `g`: connects to the pin there; dropped on a node's body,
/// to the fitting pin on the row under the pointer or the node's first fitting pin
/// ([`view::drop_target`]); in empty space, opens the add menu for a node that takes it.
fn finish_wire(doc: &mut GraphDoc, from: &PinRef, g: GVec2, screen: Pos2) {
    let ty = match doc.graph.as_ref() {
        Some(graph) if !from.input => pin_type(graph, from, &doc.check),
        _ => None,
    };
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    let to = match view::pin_at(graph, g) {
        Some(to) => Some(to),
        None => match view::node_at(graph, g) {
            Some(node) => view::drop_target(graph, from, ty, node, g),
            None => {
                doc.menu = Some(AddMenu::new(screen, g, Some(from.clone())));
                return;
            }
        },
    };
    if let Some(to) = to.filter(|to| to.input != from.input && to.node != from.node) {
        let (out, inp) = if from.input { (&to, from) } else { (from, &to) };
        match graph.connect(out.node, &out.pin, inp.node, &inp.pin) {
            Ok(()) => doc.edited("Connect"),
            Err(e) => doc.error = Some(e.to_string()),
        }
    }
}

/// A primary click at graph point `g`: selects (Shift/Ctrl toggles), Alt on an input
/// disconnects it.
pub fn click(doc: &mut GraphDoc, g: GVec2, mods: egui::Modifiers) {
    doc.menu = None;
    let Some(graph) = doc.graph.as_mut() else {
        return;
    };
    if mods.alt
        && let Some(pin) = view::pin_at(graph, g)
    {
        let removed = if pin.input {
            graph.disconnect(pin.node, &pin.pin)
        } else {
            let before = graph.links.len();
            graph
                .links
                .retain(|l| !(l.from == pin.node && l.output == pin.pin));
            graph.links.len() != before
        };
        if removed {
            doc.edited("Disconnect");
        }
        return;
    }
    let toggle = mods.shift || mods.command;
    match view::node_at(graph, g) {
        Some(id) => {
            doc.comment = None;
            if toggle {
                if !doc.selection.remove(&id) {
                    doc.selection.insert(id);
                }
            } else {
                doc.selection = BTreeSet::from([id]);
            }
        }
        None => match view::comment_at(graph, g) {
            Some(CommentHit::Header(i) | CommentHit::Corner(i)) => {
                doc.comment = Some(i);
                doc.selection.clear();
            }
            None => {
                if !toggle {
                    doc.selection.clear();
                    doc.comment = None;
                }
            }
        },
    }
}

fn node_menu(m: &mut Ui, doc: &mut GraphDoc) {
    let n = doc.selection.len();
    let what = if n == 1 {
        "node".to_string()
    } else {
        format!("{n} nodes")
    };
    if m.button(format!("{}  Duplicate {what}", icons::COPY))
        .clicked()
    {
        doc.duplicate();
        m.close();
    }
    if m.button(format!("{}  Copy", icons::COPY)).clicked() {
        if let Some(t) = doc.copy_text() {
            m.ctx().copy_text(t);
        }
        m.close();
    }
    if m.button(format!("{}  Wrap in comment", icons::SQUARE))
        .clicked()
    {
        doc.add_comment(GVec2::ZERO);
        m.close();
    }
    if m.button(format!("{}  Disconnect all", icons::LINK_BREAK))
        .clicked()
    {
        if let Some(graph) = doc.graph.as_mut() {
            let sel = doc.selection.clone();
            graph
                .links
                .retain(|l| !sel.contains(&l.from) && !sel.contains(&l.to));
            doc.edited("Disconnect");
        }
        m.close();
    }
    m.separator();
    if m.button(format!("{}  Delete {what}", icons::TRASH))
        .clicked()
    {
        doc.delete_selection();
        m.close();
    }
}

/// The project's material functions as add-node entries (a function never calls
/// itself).
fn function_entries(
    path: &str,
    functions: &[(String, mg::FunctionSignature)],
) -> Vec<mg::CatalogEntry> {
    functions
        .iter()
        .filter(|(p, _)| p != path)
        .map(|(p, sig)| {
            let call = mg::FunctionCall::new(p, sig);
            let layer = sig.outputs.iter().any(|o| o.ty == ValueType::Attributes);
            mg::CatalogEntry {
                category: if layer { "Layers" } else { "Functions" },
                title: format!(
                    "{} {}",
                    if layer { "Layer ·" } else { "Function ·" },
                    call.name()
                ),
                kind: NodeKind::Function(call),
                keywords: "material function call project",
            }
        })
        .collect()
}

/// The searchable add-node menu (a floating popup at the pointer).
fn add_menu(u: &mut Ui, doc: &mut GraphDoc) {
    let Some(mut menu) = doc.menu.take() else {
        return;
    };
    let id = egui::Id::unique(("matgraph_add_menu", &doc.path));
    let (from_ty, from_class) = match (&menu.from, &doc.graph) {
        (Some(pin), Some(graph)) if !pin.input => (pin_type(graph, pin, &doc.check), None),
        (Some(pin), Some(graph)) => (
            None,
            graph
                .node(pin.node)
                .and_then(|n| node_inputs(&n.kind).into_iter().find(|p| p.name == pin.pin))
                .map(|p| p.class),
        ),
        _ => (None, None),
    };
    let mut picked: Option<NodeKind> = None;
    let mut close = false;
    let area = egui::Area::new(id)
        .order(egui::Order::Foreground)
        .fixed_pos(menu.screen)
        .constrain(true)
        .show(u.ctx(), |u| {
            egui::Frame::popup(u.style()).show(u, |u| {
                u.set_width(240.0);
                u.label(
                    RichText::new(match &menu.from {
                        Some(_) => "Add a node for this wire",
                        None => "Add node",
                    })
                    .color(PALETTE.text_dim),
                );
                let r = widgets::search_field(u, &mut menu.query, "Search nodes…");
                // Enter on a query that matches nothing must not leave the menu without a
                // focused field (typing would then go nowhere).
                if menu.focus || r.lost_focus() {
                    r.request_focus();
                    menu.focus = false;
                }
                let entries = view::search_with(
                    &menu.query,
                    menu.from.as_ref().map(|p| (p, from_ty, from_class)),
                    &function_entries(&doc.path, &doc.functions),
                );
                let (sel, enter) = widgets::picker_keys(u, id, &menu.query, entries.len());
                if enter && let Some(i) = sel {
                    picked = entries.get(i).map(|e| e.kind.clone());
                }
                egui::ScrollArea::vertical().max_height(320.0).show(u, |u| {
                    let mut category = "";
                    for (i, e) in entries.iter().enumerate() {
                        if menu.query.is_empty() && e.category != category {
                            category = e.category;
                            u.label(RichText::new(category).small().color(PALETTE.text_faint));
                        }
                        let r = u.selectable_label(Some(i) == sel, &e.title);
                        if Some(i) == sel {
                            r.scroll_to_me(None);
                        }
                        if r.clicked() {
                            picked = Some(e.kind.clone());
                        }
                    }
                    if entries.is_empty() {
                        u.label(RichText::new("No node matches").color(PALETTE.text_faint));
                    }
                });
            });
        });
    let outside = u.input(|i| i.pointer.any_pressed())
        && u.input(|i| i.pointer.interact_pos())
            .is_some_and(|p| !area.response.rect.contains(p));
    if u.input(|i| i.key_pressed(Key::Escape)) || outside {
        close = true;
    }
    if let Some(kind) = picked {
        let from = menu.from.clone();
        doc.add_node(kind, menu.at, from.as_ref());
        close = true;
    }
    if !close {
        doc.menu = Some(menu);
    }
}

/// Draws comments, wires, nodes, the pending wire and the selection box.
#[allow(clippy::too_many_lines)]
fn draw(
    painter: &egui::Painter,
    rect: Rect,
    doc: &GraphDoc,
    gv: &GraphView,
    pointer: Option<Pos2>,
) {
    let Some(graph) = doc.graph.as_ref() else {
        return;
    };
    let origin = rect.min;
    let z = gv.zoom;
    let scr = |p: Pos2| gv.to_screen(origin, GVec2::new(p.x, p.y));
    let font = |size: f32| FontId::proportional((size * z).max(6.0));
    let labels = z >= 0.45;
    // Comments.
    for (i, c) in graph.comments.iter().enumerate() {
        let Some(r) = view::comment_rect(graph, i) else {
            continue;
        };
        let sr = Rect::from_min_max(scr(r.min), scr(r.max));
        let [cr, cg, cb] = c.color;
        painter.rect_filled(
            sr,
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(cr, cg, cb, 38),
        );
        let header = Rect::from_min_size(sr.min, vec2(sr.width(), view::COMMENT_HEADER * z));
        painter.rect_filled(
            header,
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(cr, cg, cb, 170),
        );
        let stroke = if doc.comment == Some(i) {
            Stroke::new(1.5, PALETTE.accent)
        } else {
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(cr, cg, cb, 200))
        };
        painter.rect_stroke(sr, CornerRadius::same(4), stroke, StrokeKind::Inside);
        if labels {
            painter.text(
                header.left_center() + vec2(8.0 * z, 0.0),
                Align2::LEFT_CENTER,
                &c.text,
                font(14.0),
                PALETTE.text,
            );
        }
    }
    // Wires.
    for l in &graph.links {
        let from = PinRef {
            node: l.from,
            pin: l.output.clone(),
            input: false,
        };
        let to = PinRef {
            node: l.to,
            pin: l.input.clone(),
            input: true,
        };
        let (Some(a), Some(b)) = (view::pin_pos(graph, &from), view::pin_pos(graph, &to)) else {
            continue;
        };
        let ty = graph
            .node(l.from)
            .and_then(|n| {
                node_outputs(&n.kind)
                    .into_iter()
                    .find(|o| o.name == l.output)
            })
            .and_then(|o| view::output_type(&o, l.from, check_types(doc)));
        let bad = doc.check.errors.iter().any(|e| {
            e.node == Some(l.to) && e.pin.as_deref() == pin_label(graph, l.to, &l.input).as_deref()
        });
        let color = if bad { PALETTE.error } else { type_color(ty) };
        let screen_rect = |id: u32| {
            view::node_rect(graph, id)
                .map(|r| Rect::from_min_max(scr(r.min), scr(r.max)))
                .unwrap_or(Rect::NOTHING)
        };
        let pts = view::link_points(
            scr(a),
            screen_rect(l.from),
            scr(b),
            screen_rect(l.to),
            z,
            24,
        );
        painter.add(Shape::line(pts, Stroke::new((2.0 * z).max(1.0), color)));
    }
    // Nodes.
    for n in &graph.nodes {
        let size = node_size(&n.kind);
        let r = Rect::from_min_size(scr(pos2(n.pos.x, n.pos.y)), size * z);
        if !r.intersects(rect.expand(40.0)) {
            continue;
        }
        let errors = doc.node_errors(n.id);
        let selected = doc.selection.contains(&n.id);
        painter.rect_filled(r, CornerRadius::same(5), PALETTE.bg_raised);
        let header = Rect::from_min_size(r.min, vec2(r.width(), view::HEADER * z));
        painter.rect_filled(
            header,
            CornerRadius {
                nw: 5,
                ne: 5,
                sw: 0,
                se: 0,
            },
            category_color(node_category(&n.kind)),
        );
        let outline = if !errors.is_empty() {
            Stroke::new(2.0, PALETTE.error)
        } else if selected {
            Stroke::new(2.0, PALETTE.accent)
        } else {
            Stroke::new(1.0, PALETTE.border)
        };
        painter.rect_stroke(r, CornerRadius::same(5), outline, StrokeKind::Outside);
        // The title stays readable when zoomed out (a minimum size, unlike the pin
        // labels, which hide), so a zoomed-out graph still says what each node is. Long
        // titles end in an ellipsis at the header's edge.
        if header.width() >= 24.0 {
            let mut job = egui::text::LayoutJob::single_section(
                node_title(&n.kind),
                egui::TextFormat::simple(FontId::proportional(view::title_size(z)), Color32::WHITE),
            );
            job.wrap = egui::text::TextWrapping {
                max_width: (header.width() - 14.0 * z).max(8.0),
                max_rows: 1,
                break_anywhere: true,
                overflow_character: Some('…'),
            };
            let galley = painter.layout_job(job);
            let at = header.left_center() + vec2(8.0 * z, -galley.size().y * 0.5);
            painter.galley(at, galley, Color32::WHITE);
        }
        let inputs = node_inputs(&n.kind);
        let outputs = node_outputs(&n.kind);
        for (i, spec) in inputs.iter().enumerate() {
            let p = scr(input_pos(n.pos, i));
            let linked = graph.link_into(n.id, spec.name).is_some();
            let label = pin_display(&n.kind, spec.name, spec.label);
            let label = label.as_str();
            let err = errors.iter().any(|e| e.pin.as_deref() == Some(label));
            let color = if err {
                PALETTE.error
            } else {
                type_color(input_type(spec.class))
            };
            pin_circle(painter, p, z, color, linked);
            if labels {
                let mut text = label.to_string();
                if !linked {
                    match spec.default {
                        PinDefault::Value(_) => {
                            if let Some(v) = n.input_value(spec) {
                                let comps = input_type(spec.class)
                                    .map_or(1, ValueType::components)
                                    .clamp(1, 4);
                                let parts: Vec<String> =
                                    v.to_array()[..comps].iter().map(|x| trim(*x)).collect();
                                text = format!("{label}  {}", parts.join(", "));
                            }
                        }
                        PinDefault::Uv => text = format!("{label}  (UV)"),
                        PinDefault::WorldPosition => text = format!("{label}  (world)"),
                        PinDefault::WorldNormal => text = format!("{label}  (normal)"),
                        PinDefault::Time => text = format!("{label}  (time)"),
                        PinDefault::Required => {}
                    }
                }
                painter.text(
                    p + vec2(10.0 * z, 0.0),
                    Align2::LEFT_CENTER,
                    text,
                    font(12.0),
                    if linked {
                        PALETTE.text
                    } else {
                        PALETTE.text_dim
                    },
                );
            }
        }
        let types = check_types(doc);
        for (i, spec) in outputs.iter().enumerate() {
            let p = scr(output_pos(n.pos, i));
            let linked = graph
                .links
                .iter()
                .any(|l| l.from == n.id && l.output == spec.name);
            pin_circle(
                painter,
                p,
                z,
                type_color(view::output_type(spec, n.id, types)),
                linked,
            );
            if labels {
                painter.text(
                    p - vec2(10.0 * z, 0.0),
                    Align2::RIGHT_CENTER,
                    pin_display(&n.kind, spec.name, spec.label),
                    font(12.0),
                    PALETTE.text,
                );
            }
        }
        if has_body(&n.kind) && labels {
            let rows = inputs.len().max(outputs.len()).max(1) as f32;
            let y = n.pos.y + view::HEADER + rows * view::ROW + view::BODY_LINE * 0.5;
            let mut at = scr(pos2(n.pos.x + 10.0, y));
            if let Some(c) = swatch(&n.kind) {
                let sw = Rect::from_center_size(at + vec2(6.0 * z, 0.0), vec2(12.0, 12.0) * z);
                painter.rect_filled(sw, CornerRadius::same(2), c);
                at += vec2(18.0 * z, 0.0);
            }
            painter.text(
                at,
                Align2::LEFT_CENTER,
                body_text(&n.kind),
                font(12.0),
                PALETTE.text_dim,
            );
        }
        if !errors.is_empty() && labels {
            let text = errors
                .iter()
                .map(|e| match &e.pin {
                    Some(p) => format!("{p}: {}", e.message),
                    None => e.message.clone(),
                })
                .collect::<Vec<_>>()
                .join("\n");
            let galley = painter.layout(
                text,
                font(11.5),
                PALETTE.error,
                (r.width() + 60.0 * z).max(80.0),
            );
            let pos = r.left_bottom() + vec2(0.0, 4.0 * z);
            let bg = Rect::from_min_size(pos, galley.size()).expand(3.0);
            painter.rect_filled(
                bg,
                CornerRadius::same(3),
                Color32::from_rgba_unmultiplied(40, 10, 10, 220),
            );
            painter.galley(pos, galley, PALETTE.error);
        }
    }
    // The wire being drawn.
    if let (Some(Drag::Wire(from)), Some(p)) = (&doc.drag, pointer)
        && let Some(a) = view::pin_pos(graph, from)
    {
        let a = scr(a);
        let pts = if from.input {
            view::wire_points(p, a, 24)
        } else {
            view::wire_points(a, p, 24)
        };
        painter.add(Shape::line(
            pts,
            Stroke::new((2.0 * z).max(1.0), PALETTE.accent),
        ));
    }
    if let (Some(Drag::Box(start)), Some(p)) = (&doc.drag, pointer) {
        let r = Rect::from_two_pos(*start, p);
        painter.rect_filled(r, CornerRadius::ZERO, PALETTE.accent.gamma_multiply(0.12));
        painter.rect_stroke(
            r,
            CornerRadius::ZERO,
            Stroke::new(1.0, PALETTE.accent),
            StrokeKind::Inside,
        );
    }
    if graph.nodes.len() <= 1 && labels {
        painter.text(
            rect.center_bottom() - vec2(0.0, 24.0),
            Align2::CENTER_CENTER,
            "Right-click or press Space to add nodes · drag from a pin to wire",
            FontId::proportional(13.0),
            PALETTE.text_faint,
        );
    }
}

fn check_types(doc: &GraphDoc) -> &std::collections::BTreeMap<(u32, String), ValueType> {
    &doc.check.types
}

fn pin_label(graph: &MaterialGraph, node: u32, pin: &str) -> Option<String> {
    let n = graph.node(node)?;
    node_inputs(&n.kind)
        .into_iter()
        .find(|p| p.name == pin)
        .map(|p| pin_display(&n.kind, p.name, p.label))
}

/// The label a pin shows: a Function node's pins carry the function's own input and
/// output names, every other pin its fixed label.
#[must_use]
pub fn pin_display(kind: &NodeKind, pin: &str, label: &str) -> String {
    match kind {
        NodeKind::Function(call) => call.pin_label(pin).unwrap_or(label).to_string(),
        _ => label.to_string(),
    }
}

fn pin_circle(painter: &egui::Painter, p: Pos2, z: f32, color: Color32, filled: bool) {
    let r = (5.0 * z).max(2.5);
    if filled {
        painter.circle_filled(p, r, color);
    } else {
        painter.circle_filled(p, r, PALETTE.bg_deep);
        painter.circle_stroke(p, r, Stroke::new(1.5, color));
    }
}

/// The details column: preview, then the selection's settings or the graph's.
fn details(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, doc: &mut GraphDoc) {
    // Preview.
    let side = (u.available_width() - 8.0).clamp(96.0, INSPECTOR_SIZE as f32);
    u.vertical_centered(
        |u| match ui.previews.request(core, &doc.path, INSPECTOR_SIZE) {
            Some(tex) => {
                u.image((tex, vec2(side, side)));
            }
            None => {
                let (r, _) = u.allocate_exact_size(vec2(side, side), Sense::hover());
                u.painter().rect_filled(r, 6.0, PALETTE.bg_raised);
                let text = ui
                    .previews
                    .error(&doc.path, INSPECTOR_SIZE)
                    .map_or("Rendering preview…".to_string(), |e| {
                        format!("No preview: {e}")
                    });
                u.painter().text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(12.0),
                    PALETTE.text_faint,
                );
            }
        },
    );
    u.horizontal_wrapped(|u| {
        let current = doc
            .graph
            .as_ref()
            .map_or(PreviewShape::Sphere, |g| g.preview);
        for (shape, label) in PreviewShape::ALL {
            let icon = match shape {
                PreviewShape::Sphere => icons::SPHERE,
                PreviewShape::Cube => icons::CUBE,
                PreviewShape::Plane => icons::SQUARE,
            };
            if u.selectable_label(current == shape, format!("{icon} {label}"))
                .clicked()
                && current != shape
                && let Some(g) = doc.graph.as_mut()
            {
                g.preview = shape;
                doc.edited("Preview mesh");
            }
        }
        u.checkbox(&mut doc.animate, "Animate")
            .on_hover_text("Keep re-rendering the preview (for graphs that use Time)");
        super::assets::preview_lighting_button(u, core, ui);
    });
    if let Some(e) = doc.error.clone() {
        u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error));
        if u.small_button("Dismiss").clicked() {
            doc.error = None;
        }
    }
    u.separator();
    if let Some(ci) = doc.comment
        && doc.selection.is_empty()
    {
        comment_details(u, doc, ci);
        return;
    }
    match doc.selection.len() {
        0 => graph_details(u, core, ui, doc),
        1 => {
            let id = *doc.selection.iter().next().unwrap_or(&0);
            node_details(u, ui, doc, id);
        }
        n => {
            u.label(RichText::new(format!("{n} nodes selected")).strong());
            widgets::hint(
                u,
                "Drag to move them together; Delete removes them; Ctrl+D duplicates; C wraps them in a comment.",
            );
        }
    }
}

fn comment_details(u: &mut Ui, doc: &mut GraphDoc, ci: usize) {
    let Some(c) = doc.graph.as_mut().and_then(|g| g.comments.get_mut(ci)) else {
        return;
    };
    u.label(RichText::new("Comment").strong());
    let mut changed = false;
    changed |= row(u, "Text", |u| u.text_edit_singleline(&mut c.text).changed());
    let mut rgb = [c.color[0], c.color[1], c.color[2]];
    if row(u, "Colour", |u| {
        u.color_edit_button_srgb(&mut rgb).changed()
    }) {
        c.color = rgb;
        changed = true;
    }
    if changed {
        doc.edited("Edit comment");
    }
    if u.button(format!("{}  Delete comment", icons::TRASH))
        .clicked()
    {
        doc.delete_selection();
    }
}

#[allow(clippy::too_many_lines)]
fn node_details(u: &mut Ui, ui: &mut UiState, doc: &mut GraphDoc, id: u32) {
    let errors: Vec<String> = doc.node_errors(id).iter().map(|e| e.to_string()).collect();
    let files = ui.assets.files.clone();
    let Some(node) = doc.graph.as_mut().and_then(|g| g.node_mut(id)) else {
        return;
    };
    u.label(RichText::new(node_title(&node.kind)).strong());
    u.label(
        RichText::new(node_category(&node.kind))
            .small()
            .color(PALETTE.text_faint),
    );
    for e in &errors {
        u.label(RichText::new(format!("{}  {e}", icons::WARNING_CIRCLE)).color(PALETTE.error));
    }
    let mut changed = false;
    let mut label = "Edit node";
    match &mut node.kind {
        NodeKind::Output => {
            widgets::hint(
                u,
                "Base Color, Metallic, Roughness, Normal (tangent space, like a normal map), Emissive, Ambient Occlusion, Opacity (blended materials) or Opacity Mask (cut-outs), and World Position Offset (moves vertices; set Bounds in the graph settings). Unconnected pins keep the material's own values. Material Attributes takes a whole layer (Make Attributes, Layer Blend, a layer function); pins connected separately win over it.",
            );
        }
        NodeKind::FunctionInput { name, ty, default } => {
            changed |= row(u, "Name", |u| u.text_edit_singleline(name).changed());
            changed |= type_row(u, ty);
            if !matches!(ty, ValueType::Texture | ValueType::Attributes) {
                let mut choice = default.choice();
                let labels: Vec<&str> = mg::FunctionDefault::CHOICES
                    .iter()
                    .map(|(_, l)| *l)
                    .collect();
                if row(u, "Unconnected", |u| {
                    widgets::combo(u, ("mg_fn_default", id), &mut choice, &labels)
                }) {
                    *default = match mg::FunctionDefault::CHOICES[choice].0 {
                        mg::FunctionDefault::Value(_) => mg::FunctionDefault::Value(Vec4::ZERO),
                        d => d,
                    };
                    changed = true;
                }
                if let mg::FunctionDefault::Value(v) = default {
                    changed |= vec4_row(u, "Default", v);
                }
            }
            widgets::hint(
                u,
                "An input of the function: calls connect to it (or use the default). Its Preview pin feeds the function's own preview.",
            );
            label = "Edit function input";
        }
        NodeKind::FunctionOutput { name, ty } => {
            changed |= row(u, "Name", |u| u.text_edit_singleline(name).changed());
            changed |= type_row(u, ty);
            widgets::hint(
                u,
                "An output of the function. A function whose output is Attributes is a material layer: blend layers with Layer Blend into the Material Attributes pin.",
            );
            label = "Edit function output";
        }
        NodeKind::Function(call) => {
            u.label(RichText::new(&call.path).small().color(PALETTE.text_dim));
            if u.button(format!("{}  Open function", icons::ARROW_SQUARE_OUT))
                .on_hover_text("Edit the function; every graph using it follows")
                .clicked()
            {
                open(ui, &call.path.clone());
            }
        }
        NodeKind::MakeAttributes | NodeKind::BreakAttributes | NodeKind::BlendAttributes => {
            widgets::hint(
                u,
                "Material attributes travel as one wire (a layer): Make Attributes builds one, Break Attributes takes one apart, Layer Blend mixes two by Alpha (0: Base, 1: Layer), and the Material Output's Material Attributes pin uses the result.",
            );
        }
        NodeKind::Scalar(v) => {
            changed |= widgets::f32_row(u, "Value", v, 0.01, -mg::VALUE_LIMIT..=mg::VALUE_LIMIT)
        }
        NodeKind::Vector2(v) => {
            changed |= row(u, "Value", |u| {
                let mut c = false;
                c |= widgets::drag_f32(u, &mut v.x, 0.01, -mg::VALUE_LIMIT..=mg::VALUE_LIMIT)
                    .changed();
                c |= widgets::drag_f32(u, &mut v.y, 0.01, -mg::VALUE_LIMIT..=mg::VALUE_LIMIT)
                    .changed();
                c
            });
        }
        NodeKind::Vector3(v) => changed |= widgets::vec3_row(u, "Value", v, 0.01),
        NodeKind::Vector4(v) => changed |= vec4_row(u, "Value", v),
        NodeKind::Color(c) => changed |= widgets::color3_row(u, "Color", c),
        NodeKind::ScalarParameter {
            name,
            default,
            min,
            max,
            group,
        } => {
            changed |= name_row(u, name);
            changed |= widgets::f32_row(
                u,
                "Default",
                default,
                0.01,
                -mg::VALUE_LIMIT..=mg::VALUE_LIMIT,
            );
            changed |= widgets::f32_row(
                u,
                "Slider min",
                min,
                0.01,
                -mg::VALUE_LIMIT..=mg::VALUE_LIMIT,
            );
            changed |= widgets::f32_row(
                u,
                "Slider max",
                max,
                0.01,
                -mg::VALUE_LIMIT..=mg::VALUE_LIMIT,
            );
            changed |= widgets::text_row(u, "Group", group);
            param_hint(u);
        }
        NodeKind::VectorParameter {
            name,
            default,
            group,
        } => {
            changed |= name_row(u, name);
            changed |= vec4_row(u, "Default", default);
            changed |= widgets::text_row(u, "Group", group);
            param_hint(u);
        }
        NodeKind::ColorParameter {
            name,
            default,
            group,
        } => {
            changed |= name_row(u, name);
            changed |= widgets::color3_row(u, "Default", default);
            changed |= widgets::text_row(u, "Group", group);
            param_hint(u);
        }
        NodeKind::TextureParameter {
            name,
            kind,
            default,
            group,
        } => {
            changed |= name_row(u, name);
            let mut i = TextureKind::ALL
                .iter()
                .position(|(k, _)| k == kind)
                .unwrap_or(0);
            let labels: Vec<&str> = TextureKind::ALL.iter().map(|(_, l)| *l).collect();
            if widgets::combo_row(u, "Kind", ("mg_tex_kind", id), &mut i, &labels) {
                *kind = TextureKind::ALL[i].0;
                changed = true;
            }
            let mut value = (!default.is_empty()).then(|| default.clone());
            let mut drag = ui.dragging_asset.take();
            let mut no_entities = None;
            let mut ctx = super::reflect::FieldCtx {
                files: &files,
                dragging_asset: &mut drag,
                dragging_entities: &mut no_entities,
                entities: &[],
            };
            if row(u, "Default", |u| {
                super::reflect::asset_field(
                    u,
                    ("mg_tex_default", id),
                    &mut value,
                    &[".png", ".jpg", ".jpeg", ".webp", ".ktx2"],
                    &mut ctx,
                )
            }) {
                *default = value.unwrap_or_default();
                changed = true;
            }
            ui.dragging_asset = drag;
            changed |= widgets::text_row(u, "Group", group);
            param_hint(u);
        }
        NodeKind::MaterialTexture(slot) => {
            let mut i = MaterialSlot::ALL
                .iter()
                .position(|(s, _)| s == slot)
                .unwrap_or(0);
            let labels: Vec<&str> = MaterialSlot::ALL.iter().map(|(_, l)| *l).collect();
            if widgets::combo_row(u, "Slot", ("mg_slot", id), &mut i, &labels) {
                *slot = MaterialSlot::ALL[i].0;
                changed = true;
            }
            widgets::hint(
                u,
                "The material's own texture in this slot (set on the material), sampled by a Texture Sample.",
            );
        }
        NodeKind::Math(op) => {
            let mut i = MathOp::ALL.iter().position(|o| o == op).unwrap_or(0);
            let labels: Vec<&str> = MathOp::ALL.iter().map(|o| o.title()).collect();
            if widgets::combo_row(u, "Operation", ("mg_op", id), &mut i, &labels) {
                *op = MathOp::ALL[i];
                changed = true;
                label = "Change operation";
            }
        }
        NodeKind::Noise(kind) => {
            let all = [
                (NoiseKind::Value, "Value"),
                (NoiseKind::Gradient, "Gradient (Perlin)"),
                (NoiseKind::Voronoi, "Voronoi (cells)"),
            ];
            let mut i = all.iter().position(|(k, _)| k == kind).unwrap_or(0);
            let labels: Vec<&str> = all.iter().map(|(_, l)| *l).collect();
            if widgets::combo_row(u, "Noise", ("mg_noise", id), &mut i, &labels) {
                *kind = all[i].0;
                changed = true;
            }
        }
        _ => {}
    }
    // Constants of unconnected inputs.
    let specs = node_inputs(&node.kind);
    let shown: Vec<_> = specs
        .iter()
        .filter(|s| matches!(s.default, PinDefault::Value(_)))
        .collect();
    let mut value_edits = Vec::new();
    if !shown.is_empty() {
        u.add_space(4.0);
        u.label(RichText::new("Inputs").color(PALETTE.text_dim));
        let links: Vec<String> = doc
            .graph
            .as_ref()
            .map(|g| {
                g.links
                    .iter()
                    .filter(|l| l.to == id)
                    .map(|l| l.input.clone())
                    .collect()
            })
            .unwrap_or_default();
        let node = doc.graph.as_ref().and_then(|g| g.node(id)).cloned();
        if let Some(node) = node {
            for spec in shown {
                if links.iter().any(|l| l == spec.name) {
                    row(u, spec.label, |u| {
                        u.label(RichText::new("connected").color(PALETTE.text_faint))
                    });
                    continue;
                }
                let mut v = node.input_value(spec).unwrap_or(Vec4::ZERO);
                let comps = input_type(spec.class)
                    .map_or(1, ValueType::components)
                    .clamp(1, 4);
                let edited = row(u, spec.label, |u| {
                    let mut c = false;
                    let mut a = v.to_array();
                    for x in a.iter_mut().take(comps) {
                        c |= widgets::drag_f32(u, x, 0.01, -mg::VALUE_LIMIT..=mg::VALUE_LIMIT)
                            .changed();
                    }
                    v = Vec4::from_array(a);
                    c
                });
                if edited {
                    value_edits.push((spec.name.to_string(), v));
                }
            }
        }
    }
    if !value_edits.is_empty()
        && let Some(n) = doc.graph.as_mut().and_then(|g| g.node_mut(id))
    {
        for (pin, v) in value_edits {
            n.values.insert(pin, v);
        }
        changed = true;
    }
    if changed {
        doc.edited(label);
    }
}

/// The type picker of a function input or output.
fn type_row(u: &mut Ui, ty: &mut ValueType) -> bool {
    const TYPES: [ValueType; 6] = [
        ValueType::Float,
        ValueType::Vec2,
        ValueType::Vec3,
        ValueType::Vec4,
        ValueType::Texture,
        ValueType::Attributes,
    ];
    let mut i = TYPES.iter().position(|t| t == ty).unwrap_or(0);
    let labels: Vec<&str> = TYPES.iter().map(|t| t.name()).collect();
    if row(u, "Type", |u| {
        widgets::combo(u, "mg_fn_type", &mut i, &labels)
    }) {
        *ty = TYPES[i];
        return true;
    }
    false
}

fn param_hint(u: &mut Ui) {
    widgets::hint(
        u,
        "A parameter: materials using the graph set it (Shader section of the material), material instances override it, and scripts change it with set_shader_param.",
    );
}

fn name_row(u: &mut Ui, name: &mut String) -> bool {
    row(u, "Name", |u| u.text_edit_singleline(name).changed())
}

fn vec4_row(u: &mut Ui, label: &str, v: &mut Vec4) -> bool {
    row(u, label, |u| {
        let mut a = v.to_array();
        let mut c = false;
        for x in &mut a {
            c |= widgets::drag_f32(u, x, 0.01, -mg::VALUE_LIMIT..=mg::VALUE_LIMIT).changed();
        }
        *v = Vec4::from_array(a);
        c
    })
}

fn graph_details(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, doc: &mut GraphDoc) {
    let function = mg::is_function_path(&doc.path);
    u.label(
        RichText::new(if function {
            "Material function"
        } else {
            "Material graph"
        })
        .strong(),
    );
    if function {
        widgets::hint(
            u,
            "Its Function Input and Function Output nodes are what calls see. Add it to a graph with Add node → Functions; a function with an Attributes output is a layer (Add node → Layers).",
        );
    }
    let mut changed = false;
    if let Some(g) = doc.graph.as_mut() {
        changed |= row(u, "Description", |u| {
            u.text_edit_singleline(&mut g.description).changed()
        });
        changed |= widgets::f32_row(u, "Bounds (m)", &mut g.bounds, 0.01, 0.0..=mg::MAX_BOUNDS);
    }
    if changed {
        doc.edited("Edit graph settings");
    }
    widgets::hint(
        u,
        "Bounds: how far World Position Offset may move a vertex, so moving geometry is not culled at the screen edge.",
    );
    u.add_space(6.0);
    if !doc.check.errors.is_empty() {
        u.label(RichText::new("Problems").color(PALETTE.error));
        let errors = doc.check.errors.clone();
        for e in errors {
            let r = u.add(
                egui::Label::new(
                    RichText::new(format!("{}  {e}", icons::WARNING_CIRCLE)).color(PALETTE.error),
                )
                .sense(Sense::click())
                .wrap(),
            );
            if r.on_hover_text("Click to select the node").clicked()
                && let Some(id) = e.node
            {
                doc.selection = BTreeSet::from([id]);
            }
        }
        u.add_space(6.0);
    }
    for note in &doc.check.notes {
        widgets::hint(u, note);
    }
    let (used, max) = mg::param_capacity(&doc.check.params);
    u.label(RichText::new(format!("Parameters · {used}/{max} numbers")).color(PALETTE.text_dim));
    if doc.check.params.is_empty() && doc.check.textures.is_empty() {
        widgets::hint(
            u,
            "Add Scalar, Vector, Color or Texture Parameter nodes to expose values to materials and material instances.",
        );
    }
    for p in &doc.check.params {
        u.label(format!("{}  {} ({})", icons::DIAMOND, p.name, p.kind));
    }
    for t in &doc.check.textures {
        u.label(format!("{}  {} (texture)", icons::DIAMOND, t.name));
    }
    u.add_space(6.0);
    if function {
        u.label(RichText::new("Graphs using it").color(PALETTE.text_dim));
        let users = core.function_users(&doc.path);
        if users.is_empty() {
            widgets::hint(u, "None yet: Add node → Functions in a material graph.");
        }
        for g in users {
            if u.link(file_name(&g)).on_hover_text(&g).clicked() {
                open(ui, &g);
            }
        }
    }
    let users = if function {
        Vec::new()
    } else {
        u.label(RichText::new("Materials using it").color(PALETTE.text_dim));
        core.material_graph_users(&doc.path)
    };
    if users.is_empty() && !function {
        widgets::hint(
            u,
            "None yet: Create Material makes one (then Create material instance in its inspector for variations).",
        );
    }
    for m in users {
        if u.link(file_name(&m)).on_hover_text(&m).clicked() {
            super::assets::open_material(core, ui, &m);
        }
    }
    u.add_space(6.0);
    egui::CollapsingHeader::new("Generated shader (WGSL)")
        .id_salt(("mg_code", &doc.path))
        .default_open(doc.show_code)
        .show(u, |u| {
            if doc.check.wgsl.is_empty() {
                widgets::hint(u, "Fix the graph's problems to see its code.");
            } else {
                let mut text = doc.check.wgsl.clone();
                u.add(
                    egui::TextEdit::multiline(&mut text)
                        .code_editor()
                        .interactive(false)
                        .desired_width(f32::INFINITY),
                );
                if u.small_button(format!("{}  Copy", icons::COPY)).clicked() {
                    u.ctx().copy_text(doc.check.wgsl.clone());
                }
            }
        });
}

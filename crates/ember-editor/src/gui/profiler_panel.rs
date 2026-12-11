//! The Profiler window: where did each frame's time go?
//!
//! Unity's and Godot's profilers taught people to look at a timeline of
//! frames, click a slow one and read its call tree; this window works the
//! same way on [`crate::core::profiling`]'s model:
//!
//! * **Record / Stop** starts a rolling capture (the latest 600 frames);
//!   **Time every function** adds per-function script timing (deep
//!   profiling: scripts run slower while it is on).
//! * The **timeline** stacks each frame's time by category (scripts,
//!   physics, animation, rendering, other simulation, the rest) against
//!   16.7 ms and 33.3 ms guides; click a frame to inspect it. While
//!   following, the newest frame is selected.
//! * The selected frame's **flame strip** draws its scopes by time and
//!   depth, its **counters** (draw calls, entities, bodies, memory) sit
//!   above, and below either its **call tree** (total and self time,
//!   calls) or the **hot spots** of all kept frames, ranked by self time.
//! * **Export** writes a Chrome trace for <https://ui.perfetto.dev>.
//!
//! Every action is a [`Command`] ([`run`]), so the palette and the View
//! menu reach the same code as the buttons.

use std::collections::HashSet;

use egui::{Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use super::commands::Command;
use super::icons;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;
use crate::core::profiling::{self, Category, TreeNode};

/// Which list the lower half shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProfilerView {
    /// The selected frame's call tree.
    #[default]
    Tree,
    /// Scopes of all kept frames ranked by self time.
    HotSpots,
}

/// The Profiler window's own state.
#[derive(Debug)]
pub struct ProfilerUi {
    /// The inspected frame (`None`: the newest).
    pub selected: Option<u64>,
    /// Select each new frame as it arrives.
    pub follow: bool,
    /// Ask for per-function script timing when recording.
    pub deep: bool,
    /// Tree or hot spots.
    pub view: ProfilerView,
    /// Tree rows whose expansion the user flipped (by name path).
    pub toggled: HashSet<String>,
}

impl Default for ProfilerUi {
    fn default() -> Self {
        Self {
            selected: None,
            follow: true,
            deep: false,
            view: ProfilerView::Tree,
            toggled: HashSet::new(),
        }
    }
}

/// Height of the frame timeline.
const TIMELINE_H: f32 = 96.0;
/// Height of one flame strip row.
const FLAME_ROW_H: f32 = 16.0;
/// Flame strip rows at most.
const FLAME_ROWS: usize = 8;
/// Tree levels open until the user collapses them.
const OPEN_DEPTH: usize = 3;
/// Hot spots listed.
const HOT_SPOTS: usize = 60;

/// The colour of a category in the timeline and flame strip.
pub fn category_color(c: Option<Category>) -> Color32 {
    match c {
        Some(Category::Scripts) => Color32::from_rgb(0xB0, 0x7C, 0xE8),
        Some(Category::Physics) => Color32::from_rgb(0xE8, 0x9A, 0x4A),
        Some(Category::Animation) => Color32::from_rgb(0x4C, 0xC4, 0xB8),
        Some(Category::Render) => Color32::from_rgb(0x6C, 0xC0, 0x5A),
        Some(Category::Simulation) => Color32::from_rgb(0x5C, 0x9C, 0xE6),
        None => Color32::from_gray(0x5A),
    }
}

/// Runs a Profiler command.
pub fn run(cmd: Command, core: &mut EditorCore, ui: &mut UiState) {
    match cmd {
        Command::ShowProfiler => ui.focus_tab(Tab::Profiler),
        Command::ProfilerRecord => {
            if core.profiler.is_recording() {
                core.profiler.stop();
                ui.status(format!(
                    "Profiler stopped: {} frames kept",
                    core.profiler.frames().len()
                ));
            } else {
                core.profiler.start(ui.profiler.deep);
                ui.profiler.follow = true;
                ui.profiler.selected = None;
                ui.focus_tab(Tab::Profiler);
                ui.status(if ui.profiler.deep {
                    "Profiler recording, timing every script function (scripts run slower meanwhile)"
                } else {
                    "Profiler recording"
                });
            }
        }
        Command::ProfilerExport => export(core, ui),
        _ => {}
    }
}

/// Writes the kept frames into `.ember/profiles/` and reports where.
fn export(core: &mut EditorCore, ui: &mut UiState) {
    core.profiler.update();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = core
        .project_dir
        .join(".ember")
        .join("profiles")
        .join(format!("profile-{stamp}.json"));
    match core.profiler.export(&path) {
        Ok(out) => ui.status(format!(
            "Saved {} frames to {} (open it in ui.perfetto.dev)",
            core.profiler.frames().len(),
            out.trace.display()
        )),
        Err(e) => ui.error(format!("Profiler export: {e}")),
    }
}

/// The frame the window inspects: the selected one if still kept,
/// otherwise the newest.
pub fn current_frame(core: &EditorCore, ui: &UiState) -> Option<u64> {
    let frames = core.profiler.frames();
    let newest = frames.back()?.index;
    match ui.profiler.selected {
        Some(i) if !ui.profiler.follow && core.profiler.frame(i).is_some() => Some(i),
        _ => Some(newest),
    }
}

/// Draws the Profiler tab.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    toolbar(u, core, ui);
    u.separator();
    if core.profiler.frames().is_empty() {
        widgets::empty_state(
            u,
            icons::CHART_BAR,
            "No frames recorded",
            "Press Record, then play the game to see where each frame's time goes: scripts, physics, animation and rendering. Tick \"Time every function\" to time each Spark function a hook calls (scripts run slower while it is on).",
        );
        return;
    }
    let Some(frame) = current_frame(core, ui).and_then(|i| core.profiler.frame(i).cloned()) else {
        return;
    };
    let avail = u.available_size();
    // A wide, short panel (docked below the scene view) shows the
    // overview and the tree side by side.
    if side_by_side(avail) {
        let left = (avail.x * 0.42).clamp(320.0, 640.0);
        u.horizontal_top(|u| {
            u.allocate_ui_with_layout(
                Vec2::new(left, avail.y),
                egui::Layout::top_down(egui::Align::Min),
                |u| {
                    u.set_width(left);
                    overview(u, core, ui, &frame);
                },
            );
            u.separator();
            u.vertical(|u| details(u, core, ui, &frame));
        });
    } else {
        overview(u, core, ui, &frame);
        details(u, core, ui, &frame);
    }
}

/// Lay the overview and the details out side by side in a panel this
/// size?
pub fn side_by_side(avail: Vec2) -> bool {
    avail.x >= 760.0 && avail.x > avail.y * 2.0
}

/// Timeline, legend, the frame's numbers and its flame strip.
fn overview(
    u: &mut Ui,
    core: &EditorCore,
    ui: &mut UiState,
    frame: &ember_runtime::core::profiler::Frame,
) {
    let height = (u.available_height() * 0.45).clamp(48.0, TIMELINE_H);
    timeline(u, core, ui, height);
    legend(u);
    frame_header(u, frame);
    flame_strip(u, frame);
}

/// The call tree or the hot spots.
fn details(
    u: &mut Ui,
    core: &EditorCore,
    ui: &mut UiState,
    frame: &ember_runtime::core::profiler::Frame,
) {
    u.horizontal(|u| {
        u.selectable_value(&mut ui.profiler.view, ProfilerView::Tree, "Call tree");
        u.selectable_value(&mut ui.profiler.view, ProfilerView::HotSpots, "Hot spots");
    });
    match ui.profiler.view {
        ProfilerView::Tree => {
            tree_table(u, &profiling::frame_tree(frame), frame.dur_us / 1000.0, ui)
        }
        ProfilerView::HotSpots => hot_spot_table(u, core),
    }
}

fn toolbar(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    u.horizontal_wrapped(|u| {
        let recording = core.profiler.is_recording();
        let (icon, text) = if recording {
            (icons::STOP, "Stop")
        } else {
            (icons::RECORD, "Record")
        };
        let button = egui::Button::new(
            RichText::new(format!("{icon}  {text}")).color(if recording {
                PALETTE.error
            } else {
                PALETTE.text
            }),
        );
        if u.add(button)
            .on_hover_text("Start or stop recording frames (the latest 600 are kept)")
            .clicked()
        {
            super::commands::run(Command::ProfilerRecord, u.ctx(), core, ui);
        }
        let mut deep = ui.profiler.deep;
        if u.checkbox(&mut deep, "Time every function")
            .on_hover_text("Deep profiling: time each Spark function a hook calls, shown under the hook. Scripts run slower while it is on (no native code), so compare functions with each other.")
            .changed()
        {
            ui.profiler.deep = deep;
            if recording {
                core.profiler.set_deep(deep);
            }
        }
        let mut follow = ui.profiler.follow;
        if u.checkbox(&mut follow, "Follow")
            .on_hover_text("Select the newest frame as it arrives")
            .changed()
        {
            // Unfollowing keeps the frame on screen.
            ui.profiler.selected = if follow { None } else { current_frame(core, ui) };
            ui.profiler.follow = follow;
        }
        if u.add_enabled(!core.profiler.frames().is_empty(), egui::Button::new("Clear"))
            .clicked()
        {
            core.profiler.clear();
            ui.profiler.selected = None;
        }
        let export = Command::ProfilerExport;
        if u.add_enabled(
            export.enabled(core),
            egui::Button::new(format!("{}  Export", icons::EXPORT)),
        )
        .on_hover_text("Save the kept frames as a trace for ui.perfetto.dev (in .ember/profiles)")
        .clicked()
        {
            super::commands::run(export, u.ctx(), core, ui);
        }
        let n = core.profiler.frames().len();
        let state = if recording {
            if core.profiler.is_deep() {
                "recording, every function timed"
            } else {
                "recording"
            }
        } else {
            "stopped"
        };
        u.label(
            RichText::new(format!("{n} frames · {state}"))
                .small()
                .color(PALETTE.text_dim),
        );
    });
}

/// The milliseconds the timeline's full height shows: the slowest kept
/// frame rounded up to the next guide (16.7, 33.3, 66.7, ...).
pub fn timeline_scale(max_ms: f64) -> f64 {
    let mut top = 1000.0 / 60.0;
    while top < max_ms && top < 10_000.0 {
        top *= 2.0;
    }
    top
}

fn timeline(u: &mut Ui, core: &EditorCore, ui: &mut UiState, height: f32) {
    let width = u.available_width().max(40.0);
    let (rect, resp) = u.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let painter = u.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(2), PALETTE.bg_deep);
    let frames = core.profiler.frames();
    let bar_w = 3.0_f32;
    let fit = ((rect.width() / bar_w).floor() as usize).max(1);
    let shown: Vec<_> = frames
        .iter()
        .skip(frames.len().saturating_sub(fit))
        .collect();
    let max_ms = shown
        .iter()
        .map(|f| f.dur_us / 1000.0)
        .fold(0.0_f64, f64::max);
    let scale = timeline_scale(max_ms);
    let y_of = |ms: f64| rect.bottom() - (ms / scale) as f32 * rect.height();
    let selected = current_frame(core, ui);
    let mut hovered: Option<(u64, profiling::Breakdown)> = None;
    let pointer = resp.hover_pos();
    for (i, f) in shown.iter().enumerate() {
        let x = rect.right() - (shown.len() - i) as f32 * bar_w;
        let b = profiling::breakdown(f);
        let mut bottom = 0.0;
        let mut stack: Vec<(Option<Category>, f64)> =
            b.categories.iter().map(|(c, ms)| (Some(*c), *ms)).collect();
        stack.push((None, b.other_ms));
        for (c, ms) in stack {
            if ms <= 0.0 {
                continue;
            }
            let r = Rect::from_min_max(
                Pos2::new(x, y_of(bottom + ms)),
                Pos2::new(x + bar_w - 0.5, y_of(bottom)),
            );
            painter.rect_filled(r, CornerRadius::ZERO, category_color(c));
            bottom += ms;
        }
        if Some(f.index) == selected {
            painter.rect_stroke(
                Rect::from_min_max(
                    Pos2::new(x - 1.0, rect.top()),
                    Pos2::new(x + bar_w, rect.bottom()),
                ),
                CornerRadius::ZERO,
                Stroke::new(1.0, PALETTE.text),
                egui::StrokeKind::Inside,
            );
        }
        if let Some(p) = pointer
            && p.x >= x
            && p.x < x + bar_w
        {
            hovered = Some((f.index, b));
        }
    }
    for guide in [1000.0 / 60.0, 1000.0 / 30.0] {
        if guide < scale {
            let y = y_of(guide);
            painter.line_segment(
                [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
                Stroke::new(1.0, PALETTE.text_faint.gamma_multiply(0.6)),
            );
            painter.text(
                Pos2::new(rect.left() + 3.0, y - 1.0),
                egui::Align2::LEFT_BOTTOM,
                format!("{guide:.1} ms"),
                egui::FontId::proportional(10.0),
                PALETTE.text_dim,
            );
        }
    }
    if let Some((index, b)) = hovered {
        if resp.clicked() {
            ui.profiler.selected = Some(index);
            ui.profiler.follow = false;
        }
        resp.on_hover_ui_at_pointer(|t| {
            t.label(RichText::new(format!("Frame {index}: {:.2} ms", b.frame_ms)).strong());
            for (c, ms) in &b.categories {
                if *ms > 0.0 {
                    t.label(format!("{}: {ms:.2} ms", c.label()));
                }
            }
            t.label(format!("Other: {:.2} ms", b.other_ms));
            if b.gpu_ms > 0.0 {
                t.label(format!("GPU: {:.2} ms", b.gpu_ms));
            }
        });
    }
}

fn legend(u: &mut Ui) {
    u.horizontal_wrapped(|u| {
        let mut chip = |c: Option<Category>, text: &str| {
            let (r, _) = u.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
            u.painter()
                .rect_filled(r, CornerRadius::same(2), category_color(c));
            u.label(RichText::new(text).small().color(PALETTE.text_dim));
            u.add_space(6.0);
        };
        for c in Category::ALL {
            chip(Some(c), c.label());
        }
        chip(None, "Other (editor, idle)");
    });
}

fn frame_header(u: &mut Ui, frame: &ember_runtime::core::profiler::Frame) {
    let b = profiling::breakdown(frame);
    let mut parts = vec![format!("Frame {}  ·  {:.2} ms", frame.index, b.frame_ms)];
    if b.gpu_ms > 0.0 {
        parts.push(format!("GPU {:.2} ms", b.gpu_ms));
    }
    for (name, v) in &frame.counters {
        if name.contains("MB") {
            parts.push(format!("{name}: {v:.0}"));
        } else {
            parts.push(format!("{name}: {v}"));
        }
    }
    u.label(RichText::new(parts.join("  ·  ")).color(PALETTE.text));
}

/// The selected frame's main-thread scopes by time (x) and depth (y).
fn flame_strip(u: &mut Ui, frame: &ember_runtime::core::profiler::Frame) {
    let spans: Vec<_> = frame
        .spans
        .iter()
        .filter(|s| s.thread == 0 && (s.depth as usize) < FLAME_ROWS)
        .collect();
    let rows = spans
        .iter()
        .map(|s| s.depth as usize + 1)
        .max()
        .unwrap_or(1);
    let width = u.available_width().max(40.0);
    let (rect, resp) =
        u.allocate_exact_size(Vec2::new(width, rows as f32 * FLAME_ROW_H), Sense::hover());
    let painter = u.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(2), PALETTE.bg_deep);
    let dur = frame.dur_us.max(1.0);
    let pointer = resp.hover_pos();
    let mut hovered = None;
    for s in &spans {
        let x0 = rect.left() + ((s.start_us - frame.start_us) / dur) as f32 * rect.width();
        let w = ((s.dur_us / dur) as f32 * rect.width()).max(1.0);
        let y = rect.top() + f32::from(s.depth) * FLAME_ROW_H;
        let r =
            Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, FLAME_ROW_H - 1.0)).intersect(rect);
        if !r.is_positive() {
            continue;
        }
        painter.rect_filled(
            r,
            CornerRadius::ZERO,
            category_color(Category::of(s.name)).gamma_multiply(0.85),
        );
        if r.width() > 40.0 {
            let galley = painter.layout_no_wrap(
                s.name.to_string(),
                egui::FontId::proportional(10.0),
                Color32::BLACK,
            );
            if galley.size().x < r.width() - 4.0 {
                painter.galley(
                    Pos2::new(r.left() + 2.0, r.top() + 1.0),
                    galley,
                    Color32::BLACK,
                );
            }
        }
        if pointer.is_some_and(|p| r.contains(p)) {
            hovered = Some(*s);
        }
    }
    if let Some(s) = hovered {
        resp.on_hover_ui_at_pointer(|t| {
            t.label(RichText::new(s.name).strong());
            t.label(format!("{:.3} ms", s.dur_us / 1000.0));
        });
    }
}

/// Is the tree row at `path` (depth `depth`) open?
fn is_open(ui: &UiState, path: &str, depth: usize) -> bool {
    (depth < OPEN_DEPTH) != ui.profiler.toggled.contains(path)
}

/// One visible tree row: depth, name path, node.
pub type TreeRow<'a> = (usize, String, &'a TreeNode);

/// The rows the call tree shows: nodes under open parents, depth first.
pub fn visible_rows<'a>(
    nodes: &'a [TreeNode],
    open: &dyn Fn(&str, usize) -> bool,
) -> Vec<TreeRow<'a>> {
    fn walk<'a>(
        nodes: &'a [TreeNode],
        depth: usize,
        parent: &str,
        open: &dyn Fn(&str, usize) -> bool,
        out: &mut Vec<TreeRow<'a>>,
    ) {
        for n in nodes {
            let path = if parent.is_empty() {
                n.name.clone()
            } else {
                format!("{parent}\u{1f}{}", n.name)
            };
            out.push((depth, path.clone(), n));
            if !n.children.is_empty() && open(&path, depth) {
                walk(&n.children, depth + 1, &path, open, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, 0, "", open, &mut out);
    out
}

/// The call tree; shares are of `frame_ms`.
fn tree_table(u: &mut Ui, tree: &[TreeNode], frame_ms: f64, ui: &mut UiState) {
    let rows = {
        let state = &*ui;
        visible_rows(tree, &|p, d| is_open(state, p, d))
            .into_iter()
            .map(|(d, p, n)| (d, p, n.clone()))
            .collect::<Vec<_>>()
    };
    let total = frame_ms.max(1e-9);
    let mut flip: Option<String> = None;
    egui::ScrollArea::vertical()
        .id_salt("profiler_tree")
        .auto_shrink([false, false])
        .show(u, |u| {
            egui::Grid::new("profiler_tree_grid")
                .num_columns(4)
                .striped(true)
                .spacing([12.0, 2.0])
                .show(u, |u| {
                    for h in ["Scope", "Total ms", "Self ms", "Calls"] {
                        u.label(RichText::new(h).small().color(PALETTE.text_dim));
                    }
                    u.end_row();
                    for (depth, path, n) in &rows {
                        u.horizontal(|u| {
                            u.add_space(*depth as f32 * 14.0);
                            if n.children.is_empty() {
                                u.add_space(16.0);
                            } else {
                                let open = is_open(ui, path, *depth);
                                let arrow = if open {
                                    icons::CARET_DOWN
                                } else {
                                    icons::CARET_RIGHT
                                };
                                if u.small_button(arrow).clicked() {
                                    flip = Some(path.clone());
                                }
                            }
                            let color = category_color(Category::of(&n.name));
                            let (r, _) = u.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            u.painter().rect_filled(r, CornerRadius::same(2), color);
                            u.label(&n.name);
                        });
                        let share = (n.total_ms / total).min(1.0);
                        u.label(format!("{:.3}  ({:.0}%)", n.total_ms, share * 100.0));
                        let self_color = if n.self_ms >= 1.0 {
                            PALETTE.warning
                        } else {
                            PALETTE.text
                        };
                        u.label(RichText::new(format!("{:.3}", n.self_ms)).color(self_color));
                        u.label(n.calls.to_string());
                        u.end_row();
                    }
                });
        });
    if let Some(p) = flip
        && !ui.profiler.toggled.remove(&p)
    {
        ui.profiler.toggled.insert(p);
    }
}

fn hot_spot_table(u: &mut Ui, core: &EditorCore) {
    let spots = profiling::hot_spots(core.profiler.frames(), HOT_SPOTS);
    u.label(
        RichText::new(format!(
            "Over the {} kept frames, per frame on average",
            core.profiler.frames().len()
        ))
        .small()
        .color(PALETTE.text_dim),
    );
    egui::ScrollArea::vertical()
        .id_salt("profiler_hot_spots")
        .auto_shrink([false, false])
        .show(u, |u| {
            egui::Grid::new("profiler_hot_grid")
                .num_columns(5)
                .striped(true)
                .spacing([12.0, 2.0])
                .show(u, |u| {
                    for h in ["Scope", "Self ms", "Total ms", "Calls", "Frames"] {
                        u.label(RichText::new(h).small().color(PALETTE.text_dim));
                    }
                    u.end_row();
                    for s in &spots {
                        u.horizontal(|u| {
                            let (r, _) = u.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            u.painter().rect_filled(
                                r,
                                CornerRadius::same(2),
                                category_color(Category::of(&s.name)),
                            );
                            u.label(&s.name);
                        });
                        u.label(format!("{:.3}", s.self_ms));
                        u.label(format!("{:.3}", s.total_ms));
                        u.label(format!("{:.1}", s.calls));
                        u.label(s.frames.to_string());
                        u.end_row();
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, children: Vec<TreeNode>) -> TreeNode {
        TreeNode {
            name: name.into(),
            calls: 1,
            total_ms: 1.0,
            self_ms: 0.5,
            children,
        }
    }

    #[test]
    fn rows_follow_open_parents() {
        let tree = vec![node("a", vec![node("b", vec![node("c", vec![])])])];
        let names = |open: &dyn Fn(&str, usize) -> bool| {
            visible_rows(&tree, open)
                .into_iter()
                .map(|(d, _, n)| (d, n.name.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&|_, _| true),
            [(0, "a".to_string()), (1, "b".into()), (2, "c".into())]
        );
        assert_eq!(
            names(&|p, _| p == "a"),
            [(0, "a".to_string()), (1, "b".into())]
        );
        assert_eq!(names(&|_, _| false), [(0, "a".to_string())]);
        let rows = visible_rows(&tree, &|_, _| true);
        assert_eq!(rows[2].1, "a\u{1f}b\u{1f}c");
    }

    #[test]
    fn the_timeline_scale_snaps_to_frame_rate_guides() {
        assert!((timeline_scale(3.0) - 1000.0 / 60.0).abs() < 1e-9);
        assert!((timeline_scale(20.0) - 2000.0 / 60.0).abs() < 1e-9);
        assert!((timeline_scale(50.0) - 4000.0 / 60.0).abs() < 1e-9);
        assert!(timeline_scale(f64::INFINITY) >= 10_000.0);
    }

    const SCRIPT: &str = "export var total: int = 0
fn helper(n: int) -> int {
    var s = 0
    for i in 0..n {
        s += i
    }
    return s
}
fn on_update(dt: float) {
    total += helper(10)
}
";

    #[test]
    fn recording_play_mode_shows_the_tree_hot_spots_and_exports() {
        use crate::gui::harness::Harness;
        // Tall enough for the whole call tree in the bottom panel.
        let mut h = Harness::with_screen(egui::vec2(1600.0, 4000.0));
        h.core.set_audio_enabled(false);
        h.core.write_script("scripts/p.spk", SCRIPT, false).unwrap();
        let id = h.core.create_entity("Profiled", None, None).unwrap();
        h.core
            .edit("script", |w, _| {
                w.insert(id, ember_runtime::core::Script::new("scripts/p.spk"))
                    .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
            })
            .unwrap();
        let ctx = h.ctx.clone();
        crate::gui::commands::run(Command::ShowProfiler, &ctx, &mut h.core, &mut h.ui);
        h.idle();
        h.idle();
        assert!(h.ui.has_tab(&Tab::Profiler));
        assert!(h.find("No frames recorded").is_some());
        assert!(!Command::ProfilerExport.enabled(&h.core));

        // Deep profiling on, then Record.
        let deep = h.find("Time every function").unwrap();
        h.click(deep.center());
        h.idle();
        assert!(h.ui.profiler.deep);
        let record = h.find(&format!("{}  Record", icons::RECORD)).unwrap();
        h.click(record.center());
        h.idle();
        assert!(h.core.profiler.is_recording());
        assert!(h.core.profiler.is_deep());
        h.core.start_play().unwrap();
        for _ in 0..6 {
            h.core.tick(1.0 / 60.0);
            h.idle();
        }
        // Other tests in this process end frames too: inspect one of ours.
        let hook = "scripts/p.spk::on_update";
        let ours = h
            .core
            .profiler
            .frames()
            .iter()
            .rev()
            .find(|f| f.spans.iter().any(|s| s.name == hook))
            .map(|f| f.index)
            .expect("a frame with the hook");
        h.ui.profiler.follow = false;
        h.ui.profiler.selected = Some(ours);
        // Spans other tests' threads recorded in the same frame put the
        // tree under per-thread roots, one level deeper: open the hook and
        // everything above it.
        let tree = profiling::frame_tree(h.core.profiler.frame(ours).unwrap());
        let hook_path = visible_rows(&tree, &|_, _| true)
            .into_iter()
            .find(|(_, _, n)| n.name == hook)
            .map(|(_, p, _)| p)
            .unwrap();
        let parts: Vec<&str> = hook_path.split('\u{1f}').collect();
        for depth in 0..parts.len() {
            let prefix = parts[..=depth].join("\u{1f}");
            if !is_open(&h.ui, &prefix, depth) {
                h.ui.profiler.toggled.insert(prefix);
            }
        }
        h.idle();
        h.idle();
        assert!(h.find(hook).is_some(), "{:?}", h.texts_containing(".spk"));
        assert!(
            h.find("scripts/p.spk::helper").is_some(),
            "the helper under its hook"
        );
        assert!(h.find_containing(&format!("Frame {ours}")).is_some());
        assert!(h.find("Scripts").is_some(), "legend");

        // Collapse the hook: the helper row goes.
        if !h.ui.profiler.toggled.remove(&hook_path) {
            h.ui.profiler.toggled.insert(hook_path.clone());
        }
        h.idle();
        assert!(h.find("scripts/p.spk::helper").is_none());

        // Hot spots of all kept frames.
        let tab = h.find("Hot spots").unwrap();
        h.click(tab.center());
        h.idle();
        assert_eq!(h.ui.profiler.view, ProfilerView::HotSpots);
        let spots = profiling::hot_spots(h.core.profiler.frames(), HOT_SPOTS);
        assert!(spots.iter().any(|s| s.name == "scripts/p.spk::helper"));
        assert!(
            h.find(&spots[0].name).is_some(),
            "the costliest scope is listed"
        );

        // Stop keeps the frames; export writes a trace in the project.
        let stop = h.find(&format!("{}  Stop", icons::STOP)).unwrap();
        h.click(stop.center());
        h.idle();
        assert!(!h.core.profiler.is_recording());
        assert!(!h.core.profiler.frames().is_empty());
        assert!(Command::ProfilerExport.enabled(&h.core));
        crate::gui::commands::run(Command::ProfilerExport, &ctx, &mut h.core, &mut h.ui);
        let (msg, is_err, _) = h.ui.status.clone().unwrap();
        assert!(!is_err, "{msg}");
        let dir = h.core.project_dir.join(".ember").join("profiles");
        let written: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert!(
            written
                .iter()
                .any(|e| e.file_name().to_string_lossy().ends_with(".json")),
            "{msg}"
        );
        h.core.stop_play();
    }
}

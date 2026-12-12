//! The animation graph panel's Preview: the graph's model playing in a viewport of its own
//! (Unreal's Persona, Unity's Animator preview), without play mode.
//!
//! The preview itself (a private world running the runtime's animation system) lives in
//! [`crate::core::anim_preview`]; this module draws its column in the graph panel:
//!
//! * the **viewport**: the model on a floor under the studio light, an orbit camera (drag
//!   to orbit, right or middle drag to pan, wheel to zoom, double-click or F to frame) that
//!   follows the model when root motion carries it, and an optional skeleton overlay;
//! * the **transport**: play/pause, restart, playback speed, and what plays (the graph,
//!   or one clip with a scrub bar);
//! * **root motion** and **skeleton** toggles and the model choice.
//!
//! While the preview is open the graph's parameters column shows the preview's live values
//! with sliders (ranged by the blend spaces that use them) and the canvas highlights the
//! preview's current state, crossfade and blend position exactly as it does for a character
//! in play mode. Panels cannot reach the GPU, so the panel only asks for a picture
//! ([`PreviewFrame::request`]); the app draws it after the UI with a renderer of its own
//! and shows it on the next frame.

use egui::{Align2, FontId, PointerButton, RichText, Sense, Ui, vec2};
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::renderer::CameraDesc;

use super::anim_graph_ui::GraphDoc;
use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;
use crate::core::anim_preview::{AnimPreview, PreviewMotion, SPEED_RANGE};

/// Vertical field of view of the preview camera (radians).
const FOV: f32 = 0.6;
/// Colour of the skeleton overlay (linear RGBA).
pub const SKELETON_COLOR: Vec4 = Vec4::new(1.0, 0.75, 0.2, 1.0);

/// The orbit camera and display options of one graph's preview.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewView {
    /// Turn around the model (radians).
    pub yaw: f32,
    /// Height angle (radians, positive looks down).
    pub pitch: f32,
    /// Distance as a multiple of the model's size.
    pub zoom: f32,
    /// Pan offset from the model's centre (metres).
    pub pan: Vec3,
    /// The model's centre above its root and its radius, measured at the start.
    pub frame: Option<(Vec3, f32)>,
    /// Draw the bones.
    pub skeleton: bool,
    /// Why the preview could not open.
    pub error: Option<String>,
}

impl Default for PreviewView {
    fn default() -> Self {
        Self {
            yaw: 0.6,
            pitch: 0.25,
            zoom: 1.0,
            pan: Vec3::ZERO,
            frame: None,
            skeleton: false,
            error: None,
        }
    }
}

impl PreviewView {
    /// Back to the framing view (model centred, default angle kept).
    pub fn reframe(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec3::ZERO;
    }

    /// The camera looking at a model whose root is at `root`, for an image `aspect` wide.
    pub fn camera(&self, root: Vec3, aspect: f32) -> CameraDesc {
        let (center, radius) = self.frame.unwrap_or((Vec3::new(0.0, 0.5, 0.0), 0.75));
        let radius = radius.max(0.05);
        // Fit the radius vertically and horizontally.
        let half = (FOV * 0.5).tan() * aspect.clamp(0.2, 5.0).min(1.0);
        let distance = radius / half.max(0.05) * 1.1 * self.zoom;
        let target = root + center + self.pan;
        let dir = Vec3::new(
            self.yaw.sin() * self.pitch.cos(),
            self.pitch.sin(),
            self.yaw.cos() * self.pitch.cos(),
        );
        let eye = target + dir * distance;
        CameraDesc::look_at(
            eye,
            target,
            FOV,
            (distance * 0.01).max(0.01),
            distance + radius * 50.0 + 100.0,
        )
    }

    /// Orbits by a pointer drag of `delta` points.
    pub fn orbit(&mut self, delta: egui::Vec2) {
        self.yaw -= delta.x * 0.01;
        self.pitch = (self.pitch + delta.y * 0.01).clamp(-1.4, 1.4);
    }

    /// Pans by a pointer drag of `delta` points in a view `height` points tall.
    pub fn pan_by(&mut self, delta: egui::Vec2, height: f32) {
        let radius = self.frame.map_or(0.75, |f| f.1);
        let scale = 2.2 * radius * self.zoom / height.max(1.0);
        let right = Vec3::new(self.yaw.cos(), 0.0, -self.yaw.sin());
        self.pan += (-right * delta.x + Vec3::Y * delta.y) * scale;
    }

    /// Zooms by a wheel `scroll` (positive: closer).
    pub fn zoom_by(&mut self, scroll: f32) {
        self.zoom = (self.zoom * (-scroll * 0.002).exp()).clamp(0.1, 20.0);
    }
}

/// The centre of a preview's model above its root and its radius: the bounds of the
/// model's nodes (its bones for a skinned model), at least a few centimetres.
pub fn model_frame(preview: &AnimPreview) -> (Vec3, f32) {
    let world = preview.world();
    let root = preview.root();
    let origin = world.global_transform(root).translation();
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for id in std::iter::once(root).chain(world.descendants(root)) {
        let p = world.global_transform(id).translation();
        if p.is_finite() {
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return (Vec3::new(0.0, 0.5, 0.0), 0.75);
    }
    // Feet on the floor: the bounds reach down to it.
    lo.y = lo.y.min(origin.y);
    let center = (lo + hi) * 0.5 - origin;
    let radius = ((hi - lo).length() * 0.5).max(0.1);
    (center, radius)
}

/// A picture the panel wants drawn after the UI.
#[derive(Clone, Debug)]
pub struct RenderRequest {
    /// The graph whose preview to draw.
    pub graph: String,
    /// Picture size in pixels.
    pub size: (u32, u32),
    /// The camera.
    pub camera: CameraDesc,
    /// Draw the bones.
    pub skeleton: bool,
}

/// The exchange between the panel and the app's renderer.
#[derive(Debug, Default)]
pub struct PreviewFrame {
    /// What to draw after this frame's UI (one preview per frame).
    pub request: Option<RenderRequest>,
    /// The last picture drawn, by graph.
    pub texture: Option<(String, egui::TextureId)>,
}

/// The default range of a float parameter's slider: the span of the blend spaces that use
/// it (with a margin), else 0–1, widened to hold `value`.
pub fn param_range(
    graph: &ember_runtime::core::anim_graph::AnimGraph,
    name: &str,
    value: f32,
) -> (f32, f32) {
    use ember_runtime::core::anim_graph::AnimMotion;
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for layer in &graph.layers {
        for state in &layer.states {
            match &state.motion {
                AnimMotion::Blend1D { parameter, points } if parameter == name => {
                    for p in points {
                        lo = lo.min(p.value);
                        hi = hi.max(p.value);
                    }
                }
                AnimMotion::Blend2D { x, y, points } => {
                    for p in points {
                        if x == name {
                            lo = lo.min(p.position.x);
                            hi = hi.max(p.position.x);
                        }
                        if y == name {
                            lo = lo.min(p.position.y);
                            hi = hi.max(p.position.y);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if !lo.is_finite() || hi - lo < 1e-3 {
        lo = 0.0;
        hi = 1.0;
    } else {
        let margin = (hi - lo) * 0.1;
        lo -= margin;
        hi += margin;
        // A blend space starting at 0 (standing still) needs no negative speeds.
        if lo < 0.0 && lo + margin >= 0.0 {
            lo = 0.0;
        }
    }
    if value.is_finite() {
        lo = lo.min(value);
        hi = hi.max(value);
    }
    (lo, hi)
}

/// Opens or closes the preview of the document's graph.
pub fn toggle(core: &mut EditorCore, doc: &mut GraphDoc) {
    if doc.preview.is_some() {
        core.close_anim_preview(&doc.path);
        doc.preview = None;
        doc.snapshot = None;
        return;
    }
    let mut view = PreviewView::default();
    match core.open_anim_preview(&doc.path, None) {
        Ok(p) => view.frame = Some(model_frame(p)),
        Err(e) => view.error = Some(e.to_string()),
    }
    doc.preview = Some(view);
}

/// The models of the project the preview can show (files with clips are not checked
/// here: picking one without animations reports it).
pub(crate) fn model_files(files: &[String]) -> Vec<&String> {
    files
        .iter()
        .filter(|f| {
            let l = f.to_ascii_lowercase();
            l.ends_with(".glb") || l.ends_with(".gltf")
        })
        .collect()
}

/// The preview column (see the module docs).
pub fn column(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, doc: &mut GraphDoc) {
    let Some(mut view) = doc.preview.take() else {
        return;
    };
    let path = doc.path.clone();
    let mut close = false;
    // Header: model choice and close.
    u.horizontal(|u| {
        u.label(RichText::new(format!("{}  Preview", icons::PLAY_CIRCLE)).strong());
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            if widgets::icon_button(u, icons::X, "Close the preview").clicked() {
                close = true;
            }
            let current = core
                .anim_preview(&path)
                .map(|p| p.model.clone())
                .unwrap_or_default();
            let files = ui.assets.files.clone();
            let mut pick = None;
            egui::ComboBox::from_id_salt(("anim_preview_model", &path))
                .selected_text(
                    RichText::new(current.rsplit('/').next().unwrap_or("(no model)")).small(),
                )
                .truncate()
                .width((u.available_width() - 8.0).clamp(80.0, 200.0))
                .show_ui(u, |u| {
                    for f in model_files(&files) {
                        if u.selectable_label(*f == current, f.as_str()).clicked() {
                            pick = Some(f.clone());
                        }
                    }
                })
                .response
                .on_hover_text("The model playing the graph in the preview");
            if let Some(m) = pick {
                match core.open_anim_preview(&path, Some(&m)) {
                    Ok(p) => {
                        view.frame = Some(model_frame(p));
                        view.error = None;
                    }
                    Err(e) => view.error = Some(e.to_string()),
                }
            }
        });
    });
    if close {
        core.close_anim_preview(&path);
        doc.snapshot = None;
        return;
    }
    // While the game runs, the panels show the debugged character (read by the graph
    // editor before this column draws) and the preview plays what it plays.
    let core_playing = core.is_playing();
    let live = if core_playing {
        doc.snapshot.clone()
    } else {
        None
    };
    let live_name = doc
        .debug
        .filter(|_| live.is_some())
        .map(|id| super::inspector::entity_label(core.active_world(), id));
    // Advance time (the editor repaints while it plays).
    let dt = u.ctx().input(|i| i.stable_dt);
    let Some(preview) = core.anim_preview_mut(&path) else {
        let text = view.error.clone().unwrap_or_else(|| {
            "No model to preview with: pick one above, or set the graph's model.".into()
        });
        u.add_space(8.0);
        widgets::hint(u, &text);
        doc.preview = Some(view);
        return;
    };
    preview.used = preview.used.max(1);
    match &live {
        Some(l) => preview.mirror(l),
        None if preview.mirroring() => {
            if let Err(e) = preview.stop_mirroring() {
                view.error = Some(e.to_string());
            }
        }
        None => {}
    }
    preview.step(dt);
    if preview.playing {
        u.ctx().request_repaint();
    }
    // The preview's own state; it drives the panels only while the game is stopped
    // (playing, they show the live character, never the preview).
    let own = preview.graph_state();
    if live.is_none() && !core_playing {
        doc.snapshot = own.clone();
    }
    // Viewport.
    let width = u.available_width().max(64.0);
    let height = (width * 0.75).clamp(120.0, 520.0);
    let (rect, resp) = u.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    let painter = u.painter_at(rect);
    match ui.anim_preview.texture.as_ref().filter(|(g, _)| *g == path) {
        Some((_, tex)) => {
            painter.image(
                *tex,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        None => {
            painter.rect_filled(rect, 4.0, PALETTE.bg_raised);
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Rendering…",
                FontId::proportional(12.0),
                PALETTE.text_faint,
            );
        }
    }
    if resp.dragged_by(PointerButton::Primary) {
        view.orbit(resp.drag_delta());
    }
    if resp.dragged_by(PointerButton::Secondary) || resp.dragged_by(PointerButton::Middle) {
        view.pan_by(resp.drag_delta(), rect.height());
    }
    if resp.hovered() {
        let scroll = u.ctx().input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            view.zoom_by(scroll);
        }
        if u.ctx().input(|i| i.key_pressed(egui::Key::F)) {
            view.reframe();
        }
    }
    if resp.double_clicked() {
        view.reframe();
    }
    let resp = resp.on_hover_text(
        "Drag: orbit · Right/middle drag: pan · Wheel: zoom · Double-click or F: frame",
    );
    let _ = resp;
    // Overlay: what plays.
    let caption = match (&preview.motion, &own) {
        (PreviewMotion::Clip(c), _) => format!("Clip: {c}"),
        (PreviewMotion::Graph, Some(s)) => s
            .layers
            .first()
            .and_then(|l| l.state.clone())
            .map_or("Graph".to_string(), |st| format!("State: {st}")),
        (PreviewMotion::Graph, None) => "Graph".into(),
    };
    painter.text(
        rect.left_top() + vec2(8.0, 6.0),
        Align2::LEFT_TOP,
        caption,
        FontId::proportional(12.0),
        egui::Color32::from_white_alpha(220),
    );
    let pixels_per_point = u.ctx().pixels_per_point();
    let size = (
        ((rect.width() * pixels_per_point) as u32).clamp(16, 2048),
        ((rect.height() * pixels_per_point) as u32).clamp(16, 2048),
    );
    ui.anim_preview.request = Some(RenderRequest {
        graph: path.clone(),
        size,
        camera: view.camera(preview.position(), rect.width() / rect.height().max(1.0)),
        skeleton: view.skeleton,
    });
    // Transport.
    let mut restart = false;
    let mut motion = None;
    let mut root_motion = preview.root_motion;
    u.horizontal(|u| {
        let (icon, tip) = if preview.playing {
            (icons::PAUSE, "Pause")
        } else {
            (icons::PLAY, "Play")
        };
        if widgets::icon_button(u, icon, tip).clicked() {
            preview.playing = !preview.playing;
        }
        if widgets::icon_button(
            u,
            icons::ARROW_COUNTER_CLOCKWISE,
            "Restart (the graph from its entry states, a clip from its start)",
        )
        .clicked()
        {
            restart = true;
        }
        u.label(RichText::new("Speed").small().color(PALETTE.text_dim));
        u.add(
            egui::DragValue::new(&mut preview.speed)
                .range(SPEED_RANGE.0..=SPEED_RANGE.1)
                .speed(0.01)
                .suffix("×")
                .max_decimals(2),
        )
        .on_hover_text("Playback speed of the preview");
    });
    u.horizontal(|u| {
        u.label(RichText::new("Plays").small().color(PALETTE.text_dim));
        let label = match &preview.motion {
            PreviewMotion::Graph => "The graph".to_string(),
            PreviewMotion::Clip(c) => format!("Clip: {c}"),
        };
        egui::ComboBox::from_id_salt(("anim_preview_motion", &path))
            .selected_text(label)
            .truncate()
            .width((u.available_width() - 8.0).max(80.0))
            .show_ui(u, |u| {
                if u.selectable_label(preview.motion == PreviewMotion::Graph, "The graph")
                    .on_hover_text("Run the state machine, driven by the parameters")
                    .clicked()
                {
                    motion = Some(PreviewMotion::Graph);
                }
                u.separator();
                for (c, d) in &preview.clips {
                    let m = PreviewMotion::Clip(c.clone());
                    if u.selectable_label(preview.motion == m, format!("{c}  ({d:.2} s)"))
                        .clicked()
                    {
                        motion = Some(m);
                    }
                }
            });
    });
    // Scrub bar (clip) or the state's progress (graph).
    let current = preview
        .playback()
        .and_then(|s| s.layers.into_iter().next())
        .and_then(|l| l.clips.into_iter().last());
    match (&preview.motion, current) {
        (PreviewMotion::Clip(_), Some(c)) => {
            let mut t = c.time;
            let r = u.add(
                // Shown to the hundredth but not rounded: a rounding slider reports a
                // change every frame the time is off the hundredth, pausing playback.
                egui::Slider::new(&mut t, 0.0..=c.duration.max(0.001))
                    .custom_formatter(|v, _| format!("{v:.2} s")),
            );
            if r.changed() {
                let _ = preview.seek(t);
            }
            r.on_hover_text("Drag to scrub the clip (the preview pauses)");
        }
        (PreviewMotion::Graph, _) => {
            if let Some(l) = own.as_ref().and_then(|s| s.layers.first()) {
                let progress = l.normalized_time.fract();
                u.add(
                    egui::ProgressBar::new(progress)
                        .desired_height(6.0)
                        .fill(PALETTE.accent),
                )
                .on_hover_text(format!(
                    "{}: {:.2} loops played",
                    l.state.as_deref().unwrap_or("(no state)"),
                    l.normalized_time
                ));
            }
        }
        _ => {}
    }
    u.horizontal_wrapped(|u| {
        u.checkbox(&mut root_motion, "Root motion").on_hover_text(
            "Move the model by the animation's root motion (brought back to the middle after a few metres); off, it plays in place",
        );
        u.checkbox(&mut view.skeleton, format!("{}  Skeleton", icons::BONE))
            .on_hover_text("Draw the bones over the model");
    });
    if preview.motion == PreviewMotion::Graph {
        match &live_name {
            Some(name) => widgets::hint(
                u,
                &format!(
                    "While the game runs the preview plays what {name} plays, and the parameters, canvas and blend spaces show {name}'s live values. Stop the game to drive the preview by hand again."
                ),
            ),
            None => widgets::hint(
                u,
                "Drag the parameters below to drive the graph; the canvas highlights the playing state.",
            ),
        }
    }
    let mut error = None;
    if let Some(m) = motion
        && let Err(e) = preview.set_motion(m)
    {
        error = Some(e.to_string());
    }
    if root_motion != preview.root_motion
        && let Err(e) = preview.set_root_motion(root_motion)
    {
        error = Some(e.to_string());
    }
    if restart && let Err(e) = preview.restart() {
        error = Some(e.to_string());
    }
    if let Some(e) = error {
        ui.error(e);
    }
    doc.preview = Some(view);
}

/// Sets a parameter of the open preview from the parameters column. Returns the graph's
/// state afterwards.
pub fn set_param(
    core: &mut EditorCore,
    graph: &str,
    name: &str,
    value: f32,
) -> Option<ember_runtime::anim_graph::GraphSnapshot> {
    let p = core.anim_preview_mut(graph)?;
    p.set_param(name, value).ok()?;
    p.graph_state()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::anim_graph::{AnimGraph, AnimMotion, AnimState, BlendPoint1D};

    #[test]
    fn slider_ranges_follow_the_blend_spaces() {
        let mut g = AnimGraph::default();
        g.layers[0].states.push(AnimState {
            name: "Move".into(),
            motion: AnimMotion::Blend1D {
                parameter: "speed".into(),
                points: vec![
                    BlendPoint1D {
                        clip: "idle".into(),
                        value: 0.0,
                    },
                    BlendPoint1D {
                        clip: "run".into(),
                        value: 5.0,
                    },
                ],
            },
            ..Default::default()
        });
        let (lo, hi) = param_range(&g, "speed", 1.0);
        assert_eq!(lo, 0.0, "no negative speeds for a blend space from 0");
        assert!((hi - 5.5).abs() < 1e-4);
        assert_eq!(param_range(&g, "other", 0.5), (0.0, 1.0));
        assert_eq!(param_range(&g, "other", 3.0), (0.0, 3.0), "holds the value");
    }

    #[test]
    fn the_orbit_camera_frames_and_moves() {
        let mut v = PreviewView {
            frame: Some((Vec3::new(0.0, 1.0, 0.0), 1.0)),
            ..Default::default()
        };
        let cam = v.camera(Vec3::new(2.0, 0.0, 0.0), 1.0);
        let target = Vec3::new(2.0, 1.0, 0.0);
        let d = cam.position.distance(target);
        assert!(d > 1.5 && d < 6.0, "{d}");
        v.zoom_by(500.0);
        assert!(
            v.camera(Vec3::ZERO, 1.0).position.distance(Vec3::Y) < d,
            "zoomed in"
        );
        v.pan_by(vec2(10.0, 0.0), 100.0);
        assert!(v.pan.length() > 0.0);
        v.orbit(vec2(0.0, 1000.0));
        assert!(v.pitch <= 1.4);
        v.reframe();
        assert_eq!(v.pan, Vec3::ZERO);
        assert_eq!(v.zoom, 1.0);
    }
}

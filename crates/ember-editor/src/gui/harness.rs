//! Test harness that drives the whole editor GUI ([`super::layout::draw`])
//! with real egui input events, frame by frame.
//!
//! Unit tests of single functions cannot see routing bugs: which panel owns
//! the keyboard after a click on empty space, whether a click in a popup
//! also lands on the viewport under it, whether a remapped key reaches the
//! command and the menus show it. Those only show up when the full layout
//! runs, so this harness renders frames without a GPU and finds widgets by
//! the text they paint.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Shape, Vec2};

use super::assets::Thumbnails;
use super::state::{Tab, UiState};
use crate::core::EditorCore;

/// Screen size the harness renders at (logical points).
pub const SCREEN: Vec2 = Vec2::new(1600.0, 1000.0);

/// One editor window driven by synthetic input.
pub struct Harness {
    /// The egui context (kept across frames like the real window's).
    pub ctx: egui::Context,
    /// Editor state.
    pub core: EditorCore,
    /// GUI state.
    pub ui: UiState,
    thumbs: Thumbnails,
    /// Text painted in the last frame with its screen rect.
    texts: Vec<(String, Rect)>,
    /// The clip rect of each entry of `texts`.
    text_clips: Vec<Rect>,
    /// Filled circles painted in the last frame (centre, radius): graph keys and
    /// similar markers.
    circles: Vec<(Pos2, f32)>,
    /// First corner of each filled triangle painted in the last frame (gradient key
    /// markers point up with it).
    triangles: Vec<Pos2>,
    /// Collapsed, enabled section headers of the last frame (label, rect), read from
    /// the AccessKit tree once [`Harness::track_sections`] turned it on.
    collapsed: Vec<(String, Rect)>,
    pointer: Pos2,
    /// The system clipboard as the editor last set it (egui-winit pastes
    /// its text on Ctrl+V).
    pub clipboard: String,
    /// Window size in logical points.
    pub screen: Vec2,
    _dir: tempfile::TempDir,
}

impl std::fmt::Debug for Harness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Harness")
            .field("texts", &self.texts.len())
            .finish()
    }
}

impl Harness {
    /// A fresh project with the default dock layout, rendered twice so
    /// every panel has a rect.
    pub fn new() -> Self {
        Self::with_screen(SCREEN)
    }

    /// [`Harness::new`] in a window of `screen` points (a laptop's
    /// 1366×768, say).
    pub fn with_screen(screen: Vec2) -> Self {
        let dir = tempfile::tempdir().unwrap();
        ember_runtime::core::project::create_project(dir.path(), "Harness").unwrap();
        let mut core = EditorCore::open(dir.path(), false).unwrap();
        core.set_audio_enabled(false);
        let ctx = egui::Context::default();
        // The real fonts and text styles (panels look them up by name).
        super::theme::install(&ctx);
        let mut h = Harness {
            ctx,
            core,
            ui: UiState::default(),
            thumbs: Thumbnails::default(),
            texts: Vec::new(),
            text_clips: Vec::new(),
            circles: Vec::new(),
            triangles: Vec::new(),
            collapsed: Vec::new(),
            pointer: Pos2::new(1.0, 1.0),
            clipboard: String::new(),
            screen,
            _dir: dir,
        };
        h.idle();
        h.idle();
        h
    }

    /// Runs one frame with `events`.
    pub fn frame(&mut self, events: Vec<Event>) {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.screen)),
            events,
            focused: true,
            ..Default::default()
        };
        let (core, ui, thumbs) = (&mut self.core, &mut self.ui, &mut self.thumbs);
        let mut out = self
            .ctx
            .run_ui(raw, |root| super::layout::draw(root, core, ui, thumbs));
        out.textures_delta.clear();
        for cmd in &out.platform_output.commands {
            if let egui::OutputCommand::CopyText(t) = cmd {
                self.clipboard = t.clone();
            }
        }
        self.texts.clear();
        self.circles.clear();
        self.triangles.clear();
        self.collapsed.clear();
        if let Some(update) = &out.platform_output.accesskit_update {
            for (_, node) in &update.nodes {
                if node.role() == egui::accesskit::Role::DisclosureTriangle
                    && node.is_expanded() == Some(false)
                    && !node.is_disabled()
                    && let Some(b) = node.bounds()
                {
                    let rect = Rect::from_min_max(
                        Pos2::new(b.x0 as f32, b.y0 as f32),
                        Pos2::new(b.x1 as f32, b.y1 as f32),
                    );
                    let label = node.label().unwrap_or_default().to_string();
                    self.collapsed.push((label, rect));
                }
            }
        }
        self.text_clips.clear();
        for clipped in &out.shapes {
            collect_texts(&clipped.shape, &mut self.texts);
            self.text_clips.resize(self.texts.len(), clipped.clip_rect);
            collect_markers(
                &clipped.shape,
                clipped.clip_rect,
                &mut self.circles,
                &mut self.triangles,
            );
        }
    }

    /// Turns on the AccessKit tree, from which every following frame lists the
    /// collapsed section headers ([`Harness::collapsed_sections`]).
    pub fn track_sections(&mut self) {
        self.ctx.enable_accesskit();
        self.idle();
    }

    /// The collapsed, enabled collapsing headers of the last frame (label and rect;
    /// needs [`Harness::track_sections`]).
    pub fn collapsed_sections(&self) -> &[(String, Rect)] {
        &self.collapsed
    }

    /// A frame without input (lets popups open and layouts settle).
    pub fn idle(&mut self) {
        self.frame(Vec::new());
    }

    /// Moves the pointer to `pos`.
    pub fn hover(&mut self, pos: Pos2) {
        self.pointer = pos;
        self.frame(vec![Event::PointerMoved(pos)]);
    }

    /// A full primary click at `pos`: move, press, release (three frames,
    /// like a real hand).
    pub fn click(&mut self, pos: Pos2) {
        self.click_with(pos, PointerButton::Primary);
    }

    /// A full click with `button` at `pos`.
    pub fn click_with(&mut self, pos: Pos2, button: PointerButton) {
        self.hover(pos);
        self.press_at(pos, button);
        self.release_at(pos, button);
    }

    /// A primary click whose press and release arrive in the same frame
    /// (a fast click on a busy frame).
    pub fn quick_click(&mut self, pos: Pos2) {
        self.hover(pos);
        let ev = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![ev(true), ev(false)]);
    }

    /// Presses `button` at `pos` (one frame).
    pub fn press_at(&mut self, pos: Pos2, button: PointerButton) {
        self.pointer = pos;
        self.frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
    }

    /// Releases `button` at `pos` (one frame).
    pub fn release_at(&mut self, pos: Pos2, button: PointerButton) {
        self.frame(vec![Event::PointerButton {
            pos,
            button,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
    }

    /// A primary-button drag like a hand makes it: hover `from`, press,
    /// move towards `to` over `steps` frames (one pointer move each),
    /// release at `to`.
    pub fn drag(&mut self, from: Pos2, to: Pos2, steps: usize) {
        self.hover(from);
        self.press_at(from, PointerButton::Primary);
        let steps = steps.max(1);
        for i in 1..=steps {
            let p = from + (to - from) * (i as f32 / steps as f32);
            self.pointer = p;
            self.frame(vec![Event::PointerMoved(p)]);
        }
        self.release_at(to, PointerButton::Primary);
    }

    /// Presses and releases `key` with `modifiers` (one frame each), as
    /// egui-winit reports it: the clipboard chords (Ctrl+C / X / V, and
    /// Windows' Ctrl+Insert / Shift+Delete / Shift+Insert) arrive as
    /// `Copy` / `Cut` / `Paste` events with no key press at all, and
    /// Ctrl+V with an empty clipboard sends nothing.
    pub fn key(&mut self, key: Key, modifiers: Modifiers) {
        let clip = |op| match op {
            super::keymap::ClipboardOp::Copy => Some(Event::Copy),
            super::keymap::ClipboardOp::Cut => Some(Event::Cut),
            super::keymap::ClipboardOp::Paste => {
                (!self.clipboard.is_empty()).then(|| Event::Paste(self.clipboard.clone()))
            }
        };
        let chord = super::keymap::shortcut_of(modifiers, key);
        if let Some(op) = super::keymap::clipboard_chord(&chord) {
            let mut events = vec![Event::ModifiersChanged(modifiers)];
            events.extend(clip(op));
            self.frame(events);
            self.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
            return;
        }
        let ev = |pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        self.frame(vec![Event::ModifiersChanged(modifiers), ev(true)]);
        self.frame(vec![ev(false), Event::ModifiersChanged(Modifiers::NONE)]);
    }

    /// Several events in one frame (a fast typist on a busy frame).
    pub fn burst(&mut self, events: Vec<Event>) {
        self.frame(events);
    }

    /// A key press event (for [`Harness::burst`]).
    pub fn key_event(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// Types `text` into whatever has keyboard focus.
    pub fn type_text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.to_owned())]);
    }

    /// Every text drawn in the last frame, with its rectangle (in drawing
    /// order).
    pub fn texts(&self) -> &[(String, Rect)] {
        &self.texts
    }

    /// The texts painted in the last frame with their rect and the rect they were
    /// clipped to (a text box clips its text to itself; a panel to the panel).
    pub fn texts_with_clip(&self) -> impl Iterator<Item = (&str, Rect, Rect)> {
        self.texts
            .iter()
            .zip(&self.text_clips)
            .map(|((t, r), c)| (t.as_str(), *r, *c))
    }

    /// Screen rect of the first painted text equal to `text`.
    pub fn find(&self, text: &str) -> Option<Rect> {
        self.texts.iter().find(|(t, _)| t == text).map(|(_, r)| *r)
    }

    /// Screen rect of the first painted text equal to `text` inside `area`.
    pub fn find_in(&self, text: &str, area: Rect) -> Option<Rect> {
        self.texts
            .iter()
            .find(|(t, r)| t == text && area.contains(r.center()))
            .map(|(_, r)| *r)
    }

    /// Screen rect of the first painted text containing `needle`.
    pub fn find_containing(&self, needle: &str) -> Option<Rect> {
        self.texts
            .iter()
            .find(|(t, _)| t.contains(needle))
            .map(|(_, r)| *r)
    }

    /// Every painted text containing `needle` (for assertions on labels).
    pub fn texts_containing(&self, needle: &str) -> Vec<String> {
        self.texts
            .iter()
            .filter(|(t, _)| t.contains(needle))
            .map(|(t, _)| t.clone())
            .collect()
    }

    /// Centres of the filled circles painted inside `area` in the last frame.
    pub fn circles_in(&self, area: Rect) -> Vec<Pos2> {
        self.circles
            .iter()
            .filter(|(c, _)| area.contains(*c))
            .map(|(c, _)| *c)
            .collect()
    }

    /// Tips of the filled triangles painted inside `area` in the last frame.
    pub fn triangles_in(&self, area: Rect) -> Vec<Pos2> {
        self.triangles
            .iter()
            .filter(|p| area.contains(**p))
            .copied()
            .collect()
    }

    /// Moves `tab` out of the dock into its own floating window at `rect`
    /// (like dragging its tab out), and lays the frame out again.
    pub fn undock(&mut self, tab: &Tab, rect: Rect) {
        let path = self
            .ui
            .dock
            .find_tab(tab)
            .unwrap_or_else(|| panic!("no tab {tab:?}"));
        let t = self.ui.dock.remove_tab(path).expect("tab removed");
        let surface = self.ui.dock.add_window(vec![t]);
        if let Some(w) = self.ui.dock.get_window_state_mut(surface) {
            w.set_position(rect.min);
            w.set_size(rect.size());
        }
        self.idle();
        self.idle();
    }

    /// Rect of the dock panel showing `tab` (the whole leaf body).
    pub fn panel(&self, tab: &Tab) -> Rect {
        self.ui
            .dock
            .iter_leaves()
            .find(|(_, leaf)| leaf.tabs.contains(tab))
            .map(|(_, leaf)| leaf.rect)
            .unwrap_or_else(|| panic!("no panel shows {tab:?}"))
    }

    /// Runs the pick requests the scene view queued, as the app loop does
    /// with the GPU picker, but with a CPU ray cast against the meshes: a
    /// click selects what it hits (toggles with `add`) and clears the
    /// selection on a miss; a menu pick only notes the hit for the menu.
    /// Returns how many requests ran.
    pub fn run_picks(&mut self) -> usize {
        use super::state::Action;
        let rect = self.ui.viewport_rect;
        let size = glam::Vec2::new(rect.width(), rect.height());
        let cam = self.core.editor_camera.desc();
        let mut ran = 0;
        for action in std::mem::take(&mut self.ui.actions) {
            let (pos, add, menu) = match action {
                Action::Pick { pos, add, .. } => (pos, add, false),
                Action::PickForMenu { pos } => (pos, false, true),
                other => {
                    self.ui.actions.push(other);
                    continue;
                }
            };
            ran += 1;
            let (o, d) = crate::camera::screen_ray(&cam, pos, size);
            let hit = self
                .core
                .raycast_surface(o, d, &[], false)
                .and_then(|h| h.entity);
            if menu {
                self.ui.view_tools.menu_hit = hit;
                continue;
            }
            match (hit, add, menu) {
                (Some(id), true, false) => self.core.selection.toggle(id),
                (Some(id), _, _) => self.core.selection.set(Some(id)),
                (None, false, _) => self.core.selection.clear(),
                (None, true, _) => {}
            }
        }
        ran
    }
}

fn collect_markers(
    shape: &Shape,
    clip: Rect,
    circles: &mut Vec<(Pos2, f32)>,
    triangles: &mut Vec<Pos2>,
) {
    match shape {
        Shape::Circle(c) if c.fill.a() > 0 && clip.contains(c.center) => {
            circles.push((c.center, c.radius));
        }
        Shape::Path(p)
            if p.closed && p.points.len() == 3 && p.fill.a() > 0 && clip.contains(p.points[0]) =>
        {
            triangles.push(p.points[0]);
        }
        Shape::Vec(v) => {
            for s in v {
                collect_markers(s, clip, circles, triangles);
            }
        }
        _ => {}
    }
}

fn collect_texts(shape: &Shape, out: &mut Vec<(String, Rect)>) {
    match shape {
        Shape::Text(t) => {
            let text = t.galley.text();
            if !text.trim().is_empty() {
                out.push((text.to_owned(), t.visual_bounding_rect()));
            }
        }
        Shape::Vec(v) => {
            for s in v {
                collect_texts(s, out);
            }
        }
        _ => {}
    }
}

//! The timeline panel: one dock tab per `.sequence` file, laid out like Unreal's Sequencer
//! and Unity's Timeline.
//!
//! * **Toolbar**: transport (start, previous frame, play/pause, next frame, end), loop,
//!   the playhead as seconds and frame, **Key** (keys the selected entities' transforms at
//!   the playhead), **+ Track** (transform, a component property or scene setting, camera
//!   cut, animation, audio, events), the camera lock (look through the sequence's camera
//!   cuts in the viewport), the preview switch, curves and zoom.
//! * **Track list** (left) and **lanes** (right) under a time ruler: keys are diamonds
//!   (a track with several curves shows their keys merged; expand it for each channel),
//!   camera cuts, animation and audio sections are bars, events are flags. Click or drag
//!   the ruler to scrub; click an item to select it (Shift adds), drag to move (snapped
//!   to frames, Alt for free time), Delete removes, double-click an empty lane to add a key
//!   there; Ctrl+wheel zooms around the pointer, Shift+wheel or a middle drag pans, F fits.
//!   The loop range is the shaded part of the ruler (drag its ends).
//! * **Curves** (bottom, when on): the selected channel's curve with its keys; drag a key
//!   to change its time and value, a Bézier key's handles to shape it.
//! * **Details** (right): the selected key's time, value, interpolation and handles; a
//!   cut's camera and blend; a section's clip, length, offset and speed; an event's name and
//!   function; or the selected track's target, then the sequence's length, frame rate and
//!   loop range.
//!
//! Edits are written when the interaction that made them ends, one undo step each
//! ([`EditorCore::write_sequence`]). While the panel is visible the viewport shows the
//! sequence at the playhead ([`EditorCore::preview_sequence`]) without changing the scene.

use std::collections::BTreeSet;
use std::time::SystemTime;

use egui::{
    Align2, Color32, FontId, Key, PointerButton, Pos2, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, Ui, pos2, vec2,
};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec2 as GVec2;
use ember_runtime::core::sequence::{
    AnimSection, AnimationTrack, AudioSection, AudioTrack, EventKey, EventTrack, Interp,
    SCENE_SETTINGS, Sequence, Track, TrackKind, field_values, numeric_fields, resolve_path,
    sequence_path,
};
use ember_runtime::core::{Animator, ComponentKind, EntityId, Transform};

use super::icons;
use super::sequence_view::{self as view, Item, ROW_HEIGHT, RULER_HEIGHT, Row, ZOOM_RANGE};
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::widgets::{self, row};
use crate::camera::EditorCamera;
use crate::core::EditorCore;

/// Width of the track list (points).
const LIST_WIDTH: f32 = 230.0;
/// Height of the curve editor (points).
const CURVE_HEIGHT: f32 = 190.0;

/// An open sequence and the panel's state for it.
#[derive(Debug)]
pub struct SequenceDoc {
    /// Normalized sequence path.
    pub path: String,
    /// The sequence as edited (`None` when it could not be read).
    pub seq: Option<Sequence>,
    saved: Option<Sequence>,
    modified: Option<SystemTime>,
    loaded: bool,
    /// Why the file could not be read or written.
    pub error: Option<String>,
    label: String,
    /// The playhead (seconds).
    pub time: f32,
    /// Playing in the editor.
    pub playing: bool,
    /// Playback repeats the loop range.
    pub looping: bool,
    /// Points per second.
    pub zoom: f32,
    /// Seconds at the lanes' left edge.
    pub scroll: f32,
    /// Selected items.
    pub selection: Vec<Item>,
    /// The selected track (its settings show when no item is selected).
    pub track: Option<usize>,
    /// Expanded tracks.
    pub expanded: BTreeSet<usize>,
    /// The channel the curve editor shows: `(track, channel)`.
    pub curve: Option<(usize, usize)>,
    /// Show the curve editor.
    pub show_curves: bool,
    /// Show the sequence in the viewport.
    pub preview: bool,
    /// Look through the sequence's camera cuts.
    pub lock_camera: bool,
    /// The editor camera before the lock, restored after it.
    camera_before: Option<EditorCamera>,
    /// Fit the zoom on the next draw.
    fit: bool,
    drag: Option<Drag>,
    /// Where the lanes' context menu was opened: (row, time).
    menu_at: Option<(Option<Row>, f32)>,
    /// The input clock (seconds) when playback last advanced; `None` while stopped.
    clock: Option<f64>,
}

/// A drag in the panel.
#[derive(Clone, Debug)]
enum Drag {
    /// Moving the playhead.
    Scrub,
    /// Moving items: the sequence when it started, the items with their times, the
    /// pointer's time at the start.
    Items {
        base: Sequence,
        items: Vec<(Item, f32)>,
        start: f32,
    },
    /// Panning: the scroll and pointer x at the start.
    Pan { scroll: f32, x: f32 },
    /// Moving an end of the loop range.
    Loop { end: bool },
    /// Moving a key in the curve editor (time and value).
    CurveKey { base: Sequence, item: Item },
    /// Moving a Bézier handle in the curve editor.
    Handle { item: Item, out: bool },
}

impl SequenceDoc {
    /// A document for `path` (read on its first draw).
    #[must_use]
    pub fn new(path: &str) -> Self {
        Self {
            path: path.to_string(),
            seq: None,
            saved: None,
            modified: None,
            loaded: false,
            error: None,
            label: String::new(),
            time: 0.0,
            playing: false,
            looping: false,
            zoom: 100.0,
            scroll: 0.0,
            selection: Vec::new(),
            track: None,
            expanded: BTreeSet::new(),
            curve: None,
            show_curves: false,
            preview: true,
            lock_camera: false,
            camera_before: None,
            fit: true,
            drag: None,
            menu_at: None,
            clock: None,
        }
    }

    /// Whether edits are waiting to be written.
    #[must_use]
    pub fn pending(&self) -> bool {
        self.seq.is_some() && self.seq != self.saved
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
        match core.read_sequence(&self.path) {
            Ok(s) => {
                self.seq = Some(s.clone());
                self.saved = Some(s);
                self.error = None;
            }
            Err(e) => {
                self.seq = None;
                self.saved = None;
                self.error = Some(e.to_string());
            }
        }
        self.modified = modified;
        self.loaded = true;
        self.fix_selection();
    }

    /// Writes pending edits as one undo step. A write the editor refuses is undone in the
    /// panel and reported.
    pub fn commit(&mut self, core: &mut EditorCore) -> Result<bool, String> {
        if !self.pending() {
            return Ok(false);
        }
        let Some(mut seq) = self.seq.clone() else {
            return Ok(false);
        };
        // The file is written sorted; the panel follows so indices match what it reads.
        seq.sort();
        let label = std::mem::take(&mut self.label);
        match core.write_sequence(&self.path, &seq, &label) {
            Ok(w) => {
                if self.seq.as_ref() != Some(&seq) {
                    self.selection.clear();
                }
                self.seq = Some(seq.clone());
                self.saved = Some(seq);
                self.modified = core.assets.modified(&self.path);
                self.error = None;
                Ok(w.changed)
            }
            Err(e) => {
                self.seq = self.saved.clone();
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
        let Some(seq) = &self.seq else {
            self.selection.clear();
            self.track = None;
            return;
        };
        self.selection
            .retain(|i| view::item_time(seq, *i).is_some());
        if self.track.is_some_and(|t| t >= seq.tracks.len()) {
            self.track = None;
        }
        if self
            .curve
            .is_some_and(|(t, c)| view::curve(seq, t, c).is_none())
        {
            self.curve = None;
        }
        self.expanded.retain(|&t| t < seq.tracks.len());
        let d = seq.duration;
        self.time = self.time.clamp(0.0, d);
    }

    /// Moves the playhead (stops playback).
    pub fn seek(&mut self, time: f32) {
        let d = self.seq.as_ref().map_or(0.0, |s| s.duration);
        self.time = if time.is_finite() {
            time.clamp(0.0, d)
        } else {
            0.0
        };
        self.playing = false;
    }

    /// Moves the playhead by `frames` frames.
    pub fn step(&mut self, frames: i32) {
        let Some(seq) = &self.seq else { return };
        let fps = seq.frame_rate.max(1.0);
        let frame = (self.time * fps).round() + frames as f32;
        self.seek(frame / fps);
    }

    /// Deletes the selected items.
    pub fn delete_selection(&mut self) -> bool {
        let Some(seq) = self.seq.as_mut() else {
            return false;
        };
        let n = view::delete(seq, &self.selection);
        self.selection.clear();
        if n > 0 {
            self.edited(if n == 1 { "Delete key" } else { "Delete keys" });
        }
        n > 0
    }

    /// Keys the transforms of `ids` at the playhead (creating their tracks).
    pub fn key_transforms(&mut self, core: &EditorCore, ids: &[EntityId]) -> Result<usize, String> {
        let time = self.time;
        let seq = self.seq.as_mut().ok_or("the sequence is not open")?;
        let mut n = 0;
        for &id in ids {
            let t = crate::core::key_transform(seq, core.active_world(), id, time)?;
            self.expanded.remove(&t);
            self.track = Some(t);
            n += 1;
        }
        if n > 0 {
            self.edited("Key transform");
        }
        Ok(n)
    }

    /// Keys field `field` of `component` on `id` at the playhead.
    pub fn key_property(
        &mut self,
        core: &EditorCore,
        id: EntityId,
        component: &str,
        field: &str,
    ) -> Result<(), String> {
        let time = self.time;
        let seq = self.seq.as_mut().ok_or("the sequence is not open")?;
        let t = crate::core::key_property(seq, core.active_world(), id, component, field, time)?;
        self.track = Some(t);
        self.edited(&format!("Key {field}"));
        Ok(())
    }

    /// Keys scene setting `field` at the playhead.
    pub fn key_setting(&mut self, core: &EditorCore, field: &str) -> Result<(), String> {
        let time = self.time;
        let seq = self.seq.as_mut().ok_or("the sequence is not open")?;
        let t = crate::core::key_setting(seq, &core.settings, field, time)?;
        self.track = Some(t);
        self.edited(&format!("Key {field}"));
        Ok(())
    }

    /// Adds a camera cut to `camera` at the playhead.
    pub fn add_cut(&mut self, core: &EditorCore, camera: EntityId) -> Result<(), String> {
        let time = self.time;
        let seq = self.seq.as_mut().ok_or("the sequence is not open")?;
        let t = crate::core::add_camera_cut(seq, core.active_world(), camera, time, 0.0)?;
        self.track = Some(t);
        self.edited("Add camera cut");
        Ok(())
    }

    /// Adds a track of `kind` for `target` (a path, empty for the player) and selects it.
    pub fn add_track(&mut self, name: &str, target: &str, kind: TrackKind) -> Result<(), String> {
        let seq = self.seq.as_mut().ok_or("the sequence is not open")?;
        if seq.tracks.len() >= ember_runtime::core::sequence::MAX_TRACKS {
            return Err("the sequence has as many tracks as it can hold".into());
        }
        seq.tracks.push(Track {
            name: name.to_string(),
            target: target.to_string(),
            muted: false,
            kind,
        });
        self.track = Some(seq.tracks.len() - 1);
        self.edited(&format!("Add {name} track"));
        Ok(())
    }
}

/// Shows `r` on the status line (or as an error).
fn report<T>(ui: &mut UiState, r: Result<T, String>, ok: impl FnOnce(T) -> String) {
    match r {
        Ok(v) => ui.status(ok(v)),
        Err(e) => ui.error(e),
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The tab title: the file name without its extension, marked while edits are pending.
#[must_use]
pub fn title(ui: &UiState, path: &str) -> String {
    let stem = file_name(path)
        .strip_suffix(ember_runtime::core::sequence::SEQUENCE_EXTENSION)
        .unwrap_or(file_name(path));
    let pending = ui.sequences.get(path).is_some_and(SequenceDoc::pending);
    format!(
        "{}  {stem}{}",
        icons::FILM_STRIP,
        if pending { " •" } else { "" }
    )
}

/// Opens sequence `path` in its timeline panel (docked with the bottom panels).
pub fn open(ui: &mut UiState, path: &str) {
    match sequence_path(path) {
        Ok(p) => {
            ui.active_sequence = Some(p.clone());
            ui.open_tab(Tab::Sequence(p));
        }
        Err(e) => ui.error(e.to_string()),
    }
}

fn open_request_id() -> egui::Id {
    egui::Id::unique("sequence_open_request")
}

/// Asks the editor to open sequence `path` at the start of the next frame (for widgets drawn
/// without the editor state, such as the Sequence Player inspector).
pub fn request_open(ctx: &egui::Context, path: &str) {
    ctx.data_mut(|d| d.insert_temp(open_request_id(), path.to_string()));
}

/// The sequence [`request_open`] asked for, once.
pub fn take_open_request(ctx: &egui::Context) -> Option<String> {
    ctx.data_mut(|d| d.remove_temp::<String>(open_request_id()))
}

/// Writes the pending edits of every open sequence (before play starts, a scene switch, or
/// the editor closing).
pub fn commit_all(core: &mut EditorCore, ui: &mut UiState) {
    let mut errors = Vec::new();
    for doc in ui.sequences.values_mut() {
        if let Err(e) = doc.commit(core) {
            errors.push(format!("{}: {e}", doc.path));
        }
    }
    for e in errors {
        ui.error(e);
    }
}

/// The sequence the inspector's key buttons key into: the timeline shown last.
#[must_use]
pub fn active_doc(ui: &mut UiState) -> Option<&mut SequenceDoc> {
    key_target(ui)?;
    let path = ui.active_sequence.clone()?;
    ui.sequences.get_mut(&path)
}

/// Called at the start of each frame: no timeline has been drawn yet.
pub fn begin_frame(ui: &mut UiState) {
    ui.sequence_shown = false;
    ui.sequence_camera = None;
    // A timeline taken out of the dock no longer takes keys (checked here: while the dock
    // draws its tabs it is out of `ui`).
    if let Some(p) = &ui.active_sequence
        && !ui.has_tab(&Tab::Sequence(p.clone()))
        && !ui.tab_requests.contains(&Tab::Sequence(p.clone()))
    {
        ui.active_sequence = None;
    }
}

/// Called after the panels were drawn: without a visible timeline the viewport shows the
/// scene again.
pub fn end_frame(core: &mut EditorCore, ui: &mut UiState) {
    if !ui.sequence_shown && core.sequence_preview().is_some() {
        core.end_sequence_preview();
    }
    // A lock whose timeline went away gives the view back.
    if !ui.sequence_shown {
        for doc in ui.sequences.values_mut() {
            if let Some(cam) = doc.camera_before.take() {
                core.editor_camera = cam;
            }
        }
    }
}

/// Draws the timeline of `path`.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, path: &str) {
    let mut doc = ui
        .sequences
        .remove(path)
        .unwrap_or_else(|| SequenceDoc::new(path));
    doc.sync(core);
    ui.active_sequence = Some(path.to_string());
    let tab = Tab::Sequence(path.to_string());
    let keyboard = super::focus::has_keyboard(ui, &tab);
    if doc.seq.is_none() {
        let msg = doc.error.clone().unwrap_or_else(|| "Loading…".into());
        widgets::empty_state(
            u,
            icons::WARNING,
            "This sequence cannot be opened",
            &format!("{msg}\n\nFix the file (it is RON text) or undo the change that broke it."),
        );
        ui.sequences.insert(path.to_string(), doc);
        return;
    }
    toolbar(u, core, ui, &mut doc);
    u.separator();
    let width = u.available_width();
    egui::Panel::right(("sequence_details", path))
        .resizable(true)
        .default_size((width * 0.26).clamp(230.0, 320.0))
        .size_range(200.0..=480.0)
        .show(u, |u| {
            egui::ScrollArea::vertical()
                .id_salt(("sequence_details_scroll", path))
                .auto_shrink([false, false])
                .show(u, |u| details(u, core, ui, &mut doc));
        });
    if doc.show_curves {
        // Half of a short panel, so the tracks stay in view.
        let room = u.available_height();
        egui::Panel::bottom(("sequence_curves", path))
            .resizable(true)
            .default_size((room * 0.5).clamp(60.0, CURVE_HEIGHT))
            .size_range(50.0..=(room - 40.0).max(60.0))
            .show(u, |u| curve_editor(u, &mut doc));
    }
    let rect = u.available_rect_before_wrap();
    timeline(u, rect, &mut doc, core);
    if keyboard {
        keys(u, core, &mut doc);
    }
    // Playback.
    if doc.playing {
        // Wall-clock time between frames, so playback keeps real time when frames are slow
        // (a software renderer draws a few a second); a stall longer than a quarter second
        // (a dragged window) does not jump ahead.
        let now = u.input(|i| i.time);
        let dt = doc
            .clock
            .map_or(0.0, |before| (now - before).clamp(0.0, 0.25) as f32);
        doc.clock = Some(now);
        if let Some(seq) = &doc.seq {
            let (t, playing) = view::advance(seq, doc.time, dt, doc.looping);
            doc.time = t;
            doc.playing = playing;
        }
        u.ctx().request_repaint();
    } else {
        doc.clock = None;
    }
    // Commit when the interaction ends.
    let idle =
        u.ctx().input(|i| !i.pointer.any_down()) && u.ctx().memory(|m| m.focused().is_none());
    if idle && doc.drag.is_none() {
        match doc.commit(core) {
            Ok(true) => ui.status(format!("Saved {}", doc.path)),
            Ok(false) => {}
            Err(e) => ui.error(format!("{}: {e}", doc.path)),
        }
    }
    // The viewport shows the sequence at the playhead.
    ui.sequence_shown = true;
    if doc.preview && !core.is_playing() {
        if let Some(seq) = doc.seq.clone() {
            match core.preview_sequence(&doc.path, &seq, doc.time) {
                // Its sounds play along, and in short grains while scrubbing.
                Ok(()) => core.sequence_audio(&doc.path, &seq, doc.time, doc.playing),
                Err(e) => doc.error = Some(e.to_string()),
            }
        }
    } else {
        core.end_sequence_preview();
    }
    let shot = core.sequence_preview().and_then(|p| p.shot);
    match (doc.lock_camera && doc.preview, shot) {
        (true, Some((t, cam))) => {
            if doc.camera_before.is_none() {
                doc.camera_before = Some(core.editor_camera);
            }
            core.editor_camera.look_from(t.translation, t.rotation);
            core.editor_camera.fov_y_degrees = cam.fov_y_degrees.clamp(1.0, 179.0);
            ui.sequence_camera = core.sequence_preview().and_then(|p| p.camera);
        }
        (false, _) => {
            if let Some(cam) = doc.camera_before.take() {
                core.editor_camera = cam;
            }
        }
        (true, None) => {}
    }
    ui.sequences.insert(path.to_string(), doc);
}

fn toolbar(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, doc: &mut SequenceDoc) {
    let Some(seq) = doc.seq.clone() else { return };
    egui::ScrollArea::horizontal()
        .id_salt(("sequence_toolbar", &doc.path))
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(u, |u| {
            u.horizontal(|u| {
                u.add_space(6.0);
                if widgets::icon_button(u, icons::SKIP_BACK, "Go to the start (Home)").clicked() {
                    doc.seek(if doc.looping { seq.loop_start_time() } else { 0.0 });
                }
                if widgets::icon_button(u, icons::CARET_LEFT, "Previous frame (←)").clicked()
                {
                    doc.step(-1);
                }
                let (icon, tip) = if doc.playing {
                    (icons::PAUSE, "Pause (Space)")
                } else {
                    (icons::PLAY, "Play in the viewport (Space)")
                };
                if widgets::icon_toggle(u, doc.playing, icon, tip).clicked() {
                    toggle_play(doc);
                }
                if widgets::icon_button(u, icons::CARET_RIGHT, "Next frame (→)").clicked() {
                    doc.step(1);
                }
                if widgets::icon_button(u, icons::SKIP_FORWARD, "Go to the end (End)").clicked() {
                    doc.seek(if doc.looping { seq.loop_end_time() } else { seq.duration });
                }
                if widgets::icon_toggle(
                    u,
                    doc.looping,
                    icons::REPEAT,
                    "Loop: playback repeats the loop range (the shaded part of the ruler)",
                )
                .clicked()
                {
                    doc.looping = !doc.looping;
                }
                // The playhead, typed in seconds.
                let mut t = doc.time;
                let r = widgets::number(
                    u,
                    egui::DragValue::new(&mut t)
                        .range(0.0..=seq.duration)
                        .speed(1.0 / seq.frame_rate.max(1.0))
                        .max_decimals(3)
                        .suffix(" s"),
                )
                .on_hover_text("The playhead (seconds); drag or type to move it");
                if r.changed() {
                    doc.seek(t);
                }
                u.label(
                    RichText::new(format!(
                        "f{} / {:.2} s",
                        (doc.time * seq.frame_rate).round() as i64,
                        seq.duration
                    ))
                    .color(PALETTE.text_dim),
                );
                u.separator();
                let selected = core.selection.roots(core.active_world());
                let key = u
                    .add_enabled(
                        !selected.is_empty(),
                        egui::Button::new(format!("{}  Key", icons::DIAMOND)),
                    )
                    .on_hover_text(
                        "Key the selected entities' position, rotation and scale at the playhead (K)",
                    )
                    .on_disabled_hover_text("Select entities in the scene to key their transforms");
                if key.clicked() {
                    let r = doc.key_transforms(core, &selected);
                    report(ui, r, |n| format!("Keyed {n} transform(s) at {:.2} s", doc.time));
                }
                add_track_menu(u, core, ui, doc);
                u.separator();
                let lock_tip = if seq.has_camera_cuts() {
                    "Look through the sequence's camera cuts in the viewport (as the game will)"
                } else {
                    "Look through the sequence's camera cuts in the viewport (add a camera cut first)"
                };
                if widgets::icon_toggle(u, doc.lock_camera, icons::VIDEO_CAMERA, lock_tip).clicked()
                {
                    doc.lock_camera = !doc.lock_camera;
                }
                if widgets::icon_toggle(
                    u,
                    doc.preview,
                    icons::EYE,
                    "Preview: the viewport shows the scene as the sequence poses it at the playhead (the scene itself is not changed)",
                )
                .clicked()
                {
                    doc.preview = !doc.preview;
                }
                if widgets::icon_toggle(
                    u,
                    doc.show_curves,
                    icons::WAVEFORM,
                    "Curve editor: the selected channel's curve, with Bézier handles",
                )
                .clicked()
                {
                    doc.show_curves = !doc.show_curves;
                }
                if widgets::icon_button(u, icons::CORNERS_OUT, "Fit the whole sequence (F)").clicked()
                {
                    doc.fit = true;
                }
                if !core.is_playing() {
                    u.separator();
                    if u.button(format!("{}  Render…", icons::RECORD))
                        .on_hover_text("Render the sequence to an image sequence or a video")
                        .clicked()
                    {
                        if let Err(e) = doc.commit(core) {
                            ui.error(e);
                        }
                        super::commands::run(
                            super::commands::Command::RenderSequence,
                            u.ctx(),
                            core,
                            ui,
                        );
                    }
                }
            });
        });
}

fn toggle_play(doc: &mut SequenceDoc) {
    let Some(seq) = &doc.seq else { return };
    doc.playing = !doc.playing;
    if doc.playing && !doc.looping && doc.time >= seq.duration - 1.0e-4 {
        doc.time = 0.0;
    }
}

/// The "+ Track" menu: tracks for the selected entity, the scene, cameras, events.
fn add_track_menu(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, doc: &mut SequenceDoc) {
    let primary = core
        .selection
        .primary()
        .filter(|&id| core.active_world().contains(id));
    u.menu_button(format!("{}  Track", icons::PLUS), |m| {
        m.set_min_width(240.0);
        let world = core.active_world();
        match primary {
            Some(id) => {
                let name = world.name(id);
                m.label(RichText::new(format!("For \"{name}\"")).color(PALETTE.text_dim));
                if m.button(format!("{}  Transform", icons::ARROWS_OUT_CARDINAL))
                    .on_hover_text("Keys its position, rotation and scale at the playhead")
                    .clicked()
                {
                    let r = doc.key_transforms(core, &[id]);
                    report(ui, r.map(|_| ()), |_| format!("Keyed \"{name}\""));
                    m.close();
                }
                m.menu_button(format!("{}  Property", icons::SLIDERS_HORIZONTAL), |m| {
                    property_menu(m, core, ui, doc, id);
                });
                if world.get::<ember_runtime::core::Camera>(id).is_some()
                    && m.button(format!("{}  Camera cut to it", icons::VIDEO_CAMERA))
                        .on_hover_text("From the playhead on, the game looks through this camera")
                        .clicked()
                {
                    let r = doc.add_cut(core, id);
                    report(ui, r, |_| format!("Cut to \"{name}\""));
                    m.close();
                }
                if let Some(anim) = world.get::<Animator>(id).map(|a| (*a).clone())
                    && m.button(format!("{}  Animation", icons::PERSON_SIMPLE_RUN))
                        .on_hover_text("Plays a clip of its model from the playhead")
                        .clicked()
                {
                    let r = add_animation(core, doc, id, &anim);
                    report(ui, r, |_| "Added an animation track".to_string());
                    m.close();
                }
                if m.button(format!("{}  Audio from it", icons::MUSIC_NOTES))
                    .on_hover_text("Sounds positioned at this entity")
                    .clicked()
                {
                    let r = crate::core::target_path(world, id).and_then(|path| {
                        doc.add_track(
                            "Audio",
                            &path,
                            TrackKind::Audio(AudioTrack {
                                sections: vec![AudioSection {
                                    start: doc.time,
                                    ..AudioSection::default()
                                }],
                            }),
                        )
                    });
                    report(ui, r, |_| {
                        "Added an audio track: choose its clip".to_string()
                    });
                    m.close();
                }
                if m.button(format!("{}  Events on it", icons::FLAG))
                    .on_hover_text("Calls a function of its scripts at given times")
                    .clicked()
                {
                    let r = crate::core::target_path(world, id)
                        .and_then(|path| doc.add_track("Events", &path, event_track(doc.time)));
                    report(ui, r, |_| "Added an event track".to_string());
                    m.close();
                }
                m.separator();
            }
            None => {
                m.label(
                    RichText::new("Select an entity for transform, property, animation tracks")
                        .color(PALETTE.text_dim),
                );
                m.separator();
            }
        }
        m.menu_button(format!("{}  Scene setting", icons::GLOBE), |m| {
            setting_menu(m, core, ui, doc);
        });
        m.menu_button(format!("{}  Camera cut", icons::VIDEO_CAMERA), |m| {
            let cams: Vec<(EntityId, String)> = core
                .active_world()
                .ecs()
                .query::<(
                    &ember_runtime::core::world::Uid,
                    &ember_runtime::core::Camera,
                )>()
                .iter()
                .map(|(uid, _)| (uid.0, core.active_world().name(uid.0)))
                .collect();
            if cams.is_empty() {
                m.label("The scene has no cameras");
            }
            for (id, name) in cams {
                if m.button(name.as_str()).clicked() {
                    let r = doc.add_cut(core, id);
                    report(ui, r, |_| format!("Cut to \"{name}\""));
                    m.close();
                }
            }
        });
        if m.button(format!("{}  Events", icons::FLAG))
            .on_hover_text("on_sequence_event(name) on the Sequence Player's scripts")
            .clicked()
        {
            let r = doc.add_track("Events", "", event_track(doc.time));
            report(ui, r, |_| "Added an event track".to_string());
            m.close();
        }
        if m.button(format!("{}  Audio", icons::MUSIC_NOTES))
            .on_hover_text("Music and sounds that are not positioned")
            .clicked()
        {
            let r = doc.add_track(
                "Audio",
                "",
                TrackKind::Audio(AudioTrack {
                    sections: vec![AudioSection {
                        start: doc.time,
                        ..AudioSection::default()
                    }],
                }),
            );
            report(ui, r, |_| {
                "Added an audio track: choose its clip".to_string()
            });
            m.close();
        }
    });
}

fn event_track(time: f32) -> TrackKind {
    TrackKind::Event(EventTrack {
        keys: vec![EventKey {
            time,
            name: "event".into(),
            ..EventKey::default()
        }],
    })
}

fn add_animation(
    core: &EditorCore,
    doc: &mut SequenceDoc,
    id: EntityId,
    anim: &Animator,
) -> Result<(), String> {
    let path = crate::core::target_path(core.active_world(), id)?;
    let library = core
        .preview_library(&anim.source)
        .map_err(|e| e.to_string())?;
    let (clip, length) = library
        .clips()
        .first()
        .map(|c| (c.name().to_string(), c.duration()))
        .ok_or("the model has no animation clips")?;
    let start = doc.time;
    let end = doc.seq.as_ref().map_or(start + length, |s| {
        (start + length.max(0.1)).min(s.duration)
    });
    doc.add_track(
        &format!("{} Animation", core.active_world().name(id)),
        &path,
        TrackKind::Animation(AnimationTrack {
            sections: vec![AnimSection {
                start,
                end: end.max(start + 0.01),
                clip,
                ..AnimSection::default()
            }],
        }),
    )
}

/// The numeric fields of `id`'s components, keyed at the playhead when clicked.
fn property_menu(
    m: &mut Ui,
    core: &EditorCore,
    ui: &mut UiState,
    doc: &mut SequenceDoc,
    id: EntityId,
) {
    let world = core.active_world();
    let kinds = world.component_kinds(id).unwrap_or_default();
    let mut any = false;
    egui::ScrollArea::vertical().max_height(420.0).show(m, |m| {
        for kind in kinds {
            if kind.name() == "transform" {
                continue;
            }
            let Ok(json) = world.get_component_json(id, kind) else {
                continue;
            };
            let fields = numeric_fields(&json);
            if fields.is_empty() {
                continue;
            }
            any = true;
            let title = super::inspector::component_info(kind).title;
            m.menu_button(title, |m| {
                egui::ScrollArea::vertical().max_height(420.0).show(m, |m| {
                    for (field, channels) in fields {
                        let label = if channels > 1 {
                            format!("{field}  ({channels})")
                        } else {
                            field.clone()
                        };
                        if m.button(label).clicked() {
                            let r = doc.key_property(core, id, kind.name(), &field);
                            report(ui, r, |_| format!("Keyed {field}"));
                            m.close();
                        }
                    }
                });
            });
        }
    });
    if !any {
        m.label("No numeric fields besides the transform");
    }
}

/// Scene settings that can be keyed (exposure, sky, fog...).
fn setting_menu(m: &mut Ui, core: &EditorCore, ui: &mut UiState, doc: &mut SequenceDoc) {
    let Ok(json) = serde_json::to_value(&core.settings) else {
        return;
    };
    let fields = numeric_fields(&json);
    let mut groups: Vec<(String, Vec<(String, usize)>)> = Vec::new();
    for (field, channels) in fields {
        let group = field.split('.').next().unwrap_or("").to_string();
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, list)) => list.push((field, channels)),
            None => groups.push((group, vec![(field, channels)])),
        }
    }
    for (group, list) in groups {
        m.menu_button(super::reflect::pretty(&group), |m| {
            egui::ScrollArea::vertical().max_height(420.0).show(m, |m| {
                for (field, _) in list {
                    let short = field.split_once('.').map_or(field.as_str(), |(_, r)| r);
                    if m.button(short).clicked() {
                        let r = doc.key_setting(core, &field);
                        report(ui, r, |_| format!("Keyed scene {field}"));
                        m.close();
                    }
                }
            });
        });
    }
}

/// Icon of a track's kind.
fn track_icon(track: &Track) -> &'static str {
    match &track.kind {
        TrackKind::Transform(_) => icons::ARROWS_OUT_CARDINAL,
        TrackKind::Property(p) if p.component == SCENE_SETTINGS => icons::GLOBE,
        TrackKind::Property(_) => icons::SLIDERS_HORIZONTAL,
        TrackKind::CameraCuts(_) => icons::VIDEO_CAMERA,
        TrackKind::Animation(_) => icons::PERSON_SIMPLE_RUN,
        TrackKind::Audio(_) => icons::MUSIC_NOTES,
        TrackKind::Event(_) => icons::FLAG,
    }
}

/// Colour of a track's items.
fn track_color(track: &Track) -> Color32 {
    match &track.kind {
        TrackKind::Transform(_) => Color32::from_rgb(232, 186, 82),
        TrackKind::Property(_) => Color32::from_rgb(120, 190, 240),
        TrackKind::CameraCuts(_) => Color32::from_rgb(150, 120, 230),
        TrackKind::Animation(_) => Color32::from_rgb(110, 200, 140),
        TrackKind::Audio(_) => Color32::from_rgb(90, 170, 200),
        TrackKind::Event(_) => Color32::from_rgb(235, 120, 110),
    }
}

/// Colour of curve `channel` (X red, Y green, Z blue for transforms and vectors).
fn channel_color(track: &Track, channel: usize) -> Color32 {
    let axis = match &track.kind {
        TrackKind::Transform(_) => channel % 3,
        _ => channel,
    };
    match axis {
        0 => PALETTE.axis_x,
        1 => PALETTE.axis_y,
        2 => PALETTE.axis_z,
        _ => PALETTE.text_dim,
    }
}

fn diamond(p: &egui::Painter, c: Pos2, r: f32, fill: Color32, stroke: Stroke) {
    p.add(Shape::convex_polygon(
        vec![
            pos2(c.x, c.y - r),
            pos2(c.x + r, c.y),
            pos2(c.x, c.y + r),
            pos2(c.x - r, c.y),
        ],
        fill,
        stroke,
    ));
}

/// The track list, ruler and lanes.
fn timeline(u: &mut Ui, rect: Rect, doc: &mut SequenceDoc, core: &mut EditorCore) {
    let Some(seq) = doc.seq.clone() else { return };
    let lanes_left = rect.left() + LIST_WIDTH;
    let lane_width = (rect.right() - lanes_left).max(40.0);
    if doc.fit {
        let (z, s) = view::fit(&seq, lane_width);
        doc.zoom = z;
        doc.scroll = s;
        doc.fit = false;
    }
    let (zoom, scroll) = (doc.zoom, doc.scroll);
    let x_of = |t: f32| view::x_of(t, lanes_left, scroll, zoom);
    let t_of = |x: f32| view::time_at(x, lanes_left, scroll, zoom);
    let p = u.painter_at(rect);
    p.rect_filled(rect, 0.0, PALETTE.bg_deep);

    // ---- Ruler: ticks, loop range, playhead handle.
    let ruler = Rect::from_min_max(
        pos2(lanes_left, rect.top()),
        pos2(rect.right(), rect.top() + RULER_HEIGHT),
    );
    p.rect_filled(ruler, 0.0, PALETTE.bg_panel);
    let step = view::ruler_step(zoom);
    let first = (t_of(ruler.left()) / step).floor().max(0.0) as i64;
    let last = (t_of(ruler.right()) / step).ceil() as i64;
    for k in first..=last.min(first + 400) {
        let t = k as f32 * step;
        if t > seq.duration + 1.0e-4 {
            break;
        }
        let x = x_of(t);
        p.line_segment(
            [pos2(x, ruler.bottom() - 8.0), pos2(x, ruler.bottom())],
            Stroke::new(1.0, PALETTE.text_faint),
        );
        let label = if step >= 1.0 {
            format!("{t:.0}")
        } else if step >= 0.1 {
            format!("{t:.1}")
        } else {
            format!("{t:.2}")
        };
        p.text(
            pos2(x + 3.0, ruler.top() + 3.0),
            Align2::LEFT_TOP,
            label,
            FontId::proportional(10.5),
            PALETTE.text_dim,
        );
        // Frame ticks between labels when they are far enough apart.
        let frames = (step * seq.frame_rate).round() as i64;
        if frames > 1 && zoom / seq.frame_rate >= 6.0 {
            for f in 1..frames.min(240) {
                let fx = x_of(t + f as f32 / seq.frame_rate);
                p.line_segment(
                    [pos2(fx, ruler.bottom() - 3.0), pos2(fx, ruler.bottom())],
                    Stroke::new(1.0, PALETTE.border),
                );
            }
        }
    }
    let (ls, le) = (seq.loop_start_time(), seq.loop_end_time());
    let loop_rect = Rect::from_min_max(
        pos2(x_of(ls).max(ruler.left()), ruler.bottom() - 5.0),
        pos2(x_of(le).min(ruler.right()), ruler.bottom()),
    );
    p.rect_filled(
        loop_rect,
        0.0,
        if doc.looping {
            PALETTE.accent.gamma_multiply(0.7)
        } else {
            PALETTE.accent.gamma_multiply(0.3)
        },
    );
    let ruler_resp = u.interact(
        ruler,
        u.make_persistent_id(("seq_ruler", &doc.path)),
        Sense::click_and_drag(),
    );
    ruler_resp.clone().on_hover_text(
        "Click or drag to move the playhead; drag the ends of the coloured bar to set the loop range",
    );

    // ---- Rows: track list and lanes.
    let rows = view::rows(&seq, &doc.expanded);
    let body = Rect::from_min_max(pos2(rect.left(), ruler.bottom()), rect.max);
    let lanes = Rect::from_min_max(pos2(lanes_left, body.top()), body.max);
    // Rows scroll vertically with the wheel; the ruler stays.
    let max_scroll = (rows.len() as f32 * ROW_HEIGHT - body.height() + 8.0).max(0.0);
    let vkey = u.make_persistent_id(("seq_vscroll", &doc.path));
    let mut vscroll: f32 = u.data(|d| d.get_temp(vkey)).unwrap_or(0.0);
    let body_resp = u.interact(
        body,
        u.make_persistent_id(("seq_body", &doc.path)),
        Sense::click_and_drag(),
    );
    let hovered = u.rect_contains_pointer(rect);
    let pointer = u.input(|i| i.pointer.hover_pos());
    if hovered {
        let (delta, mods) = u.input(|i| (i.smooth_scroll_delta, i.modifiers));
        if mods.command && delta.y != 0.0 {
            // Zoom around the pointer.
            if let Some(ptr) = pointer {
                let at = t_of(ptr.x.max(lanes_left));
                let z = (doc.zoom * (delta.y * 0.004).exp())
                    .clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
                doc.zoom = z;
                doc.scroll = at - (ptr.x.max(lanes_left) - lanes_left) / z;
            }
        } else if mods.shift || delta.x != 0.0 {
            let dx = if mods.shift {
                delta.y + delta.x
            } else {
                delta.x
            };
            doc.scroll -= dx / doc.zoom;
        } else if delta.y != 0.0 {
            vscroll = (vscroll - delta.y).clamp(0.0, max_scroll);
        }
    }
    vscroll = vscroll.clamp(0.0, max_scroll);
    u.data_mut(|d| d.insert_temp(vkey, vscroll));
    let row_rect = |i: usize| {
        let top = body.top() + i as f32 * ROW_HEIGHT - vscroll;
        Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), top + ROW_HEIGHT))
    };
    let body_p = u.painter_at(body);
    // Loop range shading over the lanes.
    body_p.rect_filled(
        Rect::from_min_max(pos2(x_of(ls), body.top()), pos2(x_of(le), body.bottom())),
        0.0,
        Color32::from_white_alpha(4),
    );
    // Outside the sequence is darker.
    let end_x = x_of(seq.duration);
    if end_x < lanes.right() {
        body_p.rect_filled(
            Rect::from_min_max(pos2(end_x, body.top()), lanes.max),
            0.0,
            Color32::from_black_alpha(70),
        );
    }
    let start_x = x_of(0.0);
    if start_x > lanes.left() {
        body_p.rect_filled(
            Rect::from_min_max(lanes.min, pos2(start_x, body.bottom())),
            0.0,
            Color32::from_black_alpha(70),
        );
    }
    let tol = 6.0 / zoom;
    let mut toggles: Vec<usize> = Vec::new();
    let mut mute_toggles: Vec<usize> = Vec::new();
    let mut clicked_track: Option<usize> = None;
    let mut clicked_channel: Option<(usize, usize)> = None;
    for (ri, r) in rows.iter().enumerate() {
        let rr = row_rect(ri);
        if rr.bottom() < body.top() || rr.top() > body.bottom() {
            continue;
        }
        let (track_i, channel) = match *r {
            Row::Track(t) => (t, None),
            Row::Channel(t, c) => (t, Some(c)),
        };
        let track = &seq.tracks[track_i];
        let selected_row = match *r {
            Row::Track(t) => doc.track == Some(t) && doc.curve.is_none_or(|(ct, _)| ct != t),
            Row::Channel(t, c) => doc.curve == Some((t, c)),
        };
        let list = Rect::from_min_max(rr.min, pos2(lanes_left, rr.max.y));
        body_p.rect_filled(
            list,
            0.0,
            if selected_row {
                PALETTE.accent_bg
            } else if ri % 2 == 0 {
                PALETTE.bg_panel
            } else {
                PALETTE.bg_raised
            },
        );
        body_p.line_segment(
            [
                pos2(rect.left(), rr.bottom()),
                pos2(rect.right(), rr.bottom()),
            ],
            Stroke::new(1.0, PALETTE.bg_deep),
        );
        let dim = track.muted;
        let text_color = if dim {
            PALETTE.text_faint
        } else {
            PALETTE.text
        };
        match channel {
            None => {
                // The row first: the caret and the mute button on it take their own clicks.
                let lresp = u.interact(
                    list,
                    u.make_persistent_id(("seq_list", track_i, &doc.path)),
                    Sense::click(),
                );
                if lresp.clicked() {
                    clicked_track = Some(track_i);
                }
                let mut x = list.left() + 6.0;
                if view::expandable(track) {
                    let caret = if doc.expanded.contains(&track_i) {
                        icons::CARET_DOWN
                    } else {
                        icons::CARET_RIGHT
                    };
                    let cr = Rect::from_center_size(pos2(x + 6.0, rr.center().y), vec2(16.0, 18.0));
                    let resp = u.interact(
                        cr,
                        u.make_persistent_id(("seq_caret", track_i, &doc.path)),
                        Sense::click(),
                    );
                    body_p.text(
                        cr.center(),
                        Align2::CENTER_CENTER,
                        caret,
                        FontId::proportional(12.0),
                        PALETTE.text_dim,
                    );
                    if resp.clicked() {
                        toggles.push(track_i);
                    }
                }
                x += 16.0;
                body_p.text(
                    pos2(x, rr.center().y),
                    Align2::LEFT_CENTER,
                    track_icon(track),
                    FontId::proportional(13.0),
                    track_color(track),
                );
                x += 20.0;
                let name = crate::core::track_title(track);
                let galley = widgets::clipped_galley(
                    &body_p,
                    &name,
                    FontId::proportional(12.5),
                    text_color,
                    (lanes_left - x - 30.0).max(20.0),
                    1,
                );
                body_p.galley(
                    pos2(x, rr.center().y - galley.size().y / 2.0),
                    galley,
                    text_color,
                );
                // Mute.
                let mr = Rect::from_center_size(
                    pos2(lanes_left - 14.0, rr.center().y),
                    vec2(20.0, 18.0),
                );
                let mresp = u
                    .interact(
                        mr,
                        u.make_persistent_id(("seq_mute", track_i, &doc.path)),
                        Sense::click(),
                    )
                    .on_hover_text(if track.muted {
                        "Muted: click to unmute"
                    } else {
                        "Mute this track"
                    });
                body_p.text(
                    mr.center(),
                    Align2::CENTER_CENTER,
                    if track.muted {
                        icons::EYE_SLASH
                    } else {
                        icons::EYE
                    },
                    FontId::proportional(12.0),
                    if track.muted || mresp.hovered() {
                        PALETTE.text
                    } else {
                        PALETTE.text_faint
                    },
                );
                if mresp.clicked() {
                    mute_toggles.push(track_i);
                }
            }
            Some(c) => {
                let labels = view::channel_labels(track);
                let name = labels.get(c).cloned().unwrap_or_default();
                body_p.circle_filled(
                    pos2(list.left() + 40.0, rr.center().y),
                    3.5,
                    channel_color(track, c),
                );
                body_p.text(
                    pos2(list.left() + 50.0, rr.center().y),
                    Align2::LEFT_CENTER,
                    name,
                    FontId::proportional(11.5),
                    PALETTE.text_dim,
                );
                let lresp = u.interact(
                    list,
                    u.make_persistent_id(("seq_chan", track_i, c, &doc.path)),
                    Sense::click(),
                );
                if lresp.clicked() {
                    clicked_channel = Some((track_i, c));
                }
            }
        }
        // Lane contents.
        let lane = Rect::from_min_max(pos2(lanes_left, rr.top()), rr.max);
        let color = if dim {
            PALETTE.text_faint
        } else {
            track_color(track)
        };
        match (&track.kind, channel) {
            (TrackKind::CameraCuts(c), None) => {
                for (i, cut) in c.cuts.iter().enumerate() {
                    let end = c.cuts.get(i + 1).map_or(seq.duration, |n| n.start);
                    let sel = doc.selection.contains(&Item::Cut {
                        track: track_i,
                        index: i,
                    });
                    bar(
                        &body_p,
                        lane,
                        x_of(cut.start),
                        x_of(end),
                        &cut.camera,
                        color,
                        sel,
                    );
                    if cut.blend > 0.0 {
                        let bx = x_of(cut.start - cut.blend).max(lane.left());
                        body_p.line_segment(
                            [
                                pos2(bx, lane.bottom() - 3.0),
                                pos2(x_of(cut.start), lane.top() + 3.0),
                            ],
                            Stroke::new(1.5, color),
                        );
                    }
                }
            }
            (TrackKind::Animation(a), None) => {
                for (i, s) in a.sections.iter().enumerate() {
                    let sel = doc.selection.contains(&Item::Section {
                        track: track_i,
                        index: i,
                    });
                    bar(
                        &body_p,
                        lane,
                        x_of(s.start),
                        x_of(s.end),
                        &s.clip,
                        color,
                        sel,
                    );
                }
            }
            (TrackKind::Audio(a), None) => {
                for (i, s) in a.sections.iter().enumerate() {
                    let sel = doc.selection.contains(&Item::Section {
                        track: track_i,
                        index: i,
                    });
                    let name = if s.clip.is_empty() {
                        "(choose a clip)"
                    } else {
                        file_name(&s.clip)
                    };
                    bar(
                        &body_p,
                        lane,
                        x_of(s.start),
                        x_of(s.start) + 110.0,
                        name,
                        color,
                        sel,
                    );
                }
            }
            (TrackKind::Event(e), None) => {
                for (i, k) in e.keys.iter().enumerate() {
                    let sel = doc.selection.contains(&Item::Event {
                        track: track_i,
                        index: i,
                    });
                    let x = x_of(k.time);
                    let stroke = if sel { PALETTE.text } else { color };
                    body_p.line_segment(
                        [pos2(x, lane.top() + 3.0), pos2(x, lane.bottom() - 2.0)],
                        Stroke::new(1.5, stroke),
                    );
                    body_p.add(Shape::convex_polygon(
                        vec![
                            pos2(x, lane.top() + 3.0),
                            pos2(x + 9.0, lane.top() + 7.0),
                            pos2(x, lane.top() + 11.0),
                        ],
                        if sel { PALETTE.text } else { color },
                        Stroke::NONE,
                    ));
                    body_p.text(
                        pos2(x + 11.0, lane.center().y + 2.0),
                        Align2::LEFT_CENTER,
                        &k.name,
                        FontId::proportional(10.5),
                        PALETTE.text_dim,
                    );
                }
            }
            _ => {
                // Keys: merged on a track row, one curve on a channel row.
                let row_kind = *r;
                let times = view::row_times(&seq, row_kind);
                let items = view::row_items(&seq, row_kind);
                let key_color = match channel {
                    Some(c) => channel_color(track, c),
                    None => color,
                };
                for t in times {
                    let sel = items
                        .iter()
                        .any(|(i, it)| (it - t).abs() < 1.0e-4 && doc.selection.contains(i));
                    let fill = if sel { PALETTE.text } else { key_color };
                    diamond(
                        &body_p,
                        pos2(x_of(t), lane.center().y),
                        5.0,
                        fill,
                        Stroke::new(1.0, PALETTE.bg_deep),
                    );
                }
            }
        }
    }
    for t in toggles {
        if !doc.expanded.remove(&t) {
            doc.expanded.insert(t);
        }
    }
    if let Some(seq_mut) = doc.seq.as_mut() {
        for t in mute_toggles {
            if let Some(track) = seq_mut.tracks.get_mut(t) {
                track.muted = !track.muted;
                doc.label = if track.muted {
                    "Mute track".into()
                } else {
                    "Unmute track".into()
                };
            }
        }
    }
    if let Some(t) = clicked_track {
        doc.track = Some(t);
        doc.selection.clear();
        if seq
            .tracks
            .get(t)
            .is_some_and(|tr| !view::curves(tr).is_empty())
        {
            doc.curve = (view::curves(&seq.tracks[t]).len() == 1).then_some((t, 0));
        } else {
            doc.curve = None;
        }
    }
    if let Some(tc) = clicked_channel {
        doc.track = Some(tc.0);
        doc.curve = Some(tc);
        doc.selection.clear();
    }
    if seq.tracks.is_empty() {
        body_p.text(
            lanes.center(),
            Align2::CENTER_CENTER,
            "Select an entity and press Key (or + Track) to animate it",
            FontId::proportional(13.0),
            PALETTE.text_faint,
        );
    }

    // ---- Pointer on the lanes.
    let row_at = |y: f32| -> Option<Row> {
        let i = ((y - body.top() + vscroll) / ROW_HEIGHT).floor();
        (i >= 0.0).then(|| rows.get(i as usize).copied()).flatten()
    };
    let snap = !u.input(|i| i.modifiers.alt);
    let shift = u.input(|i| i.modifiers.shift);
    if (body_resp.drag_started_by(PointerButton::Middle)
        || ruler_resp.drag_started_by(PointerButton::Middle))
        && let Some(ptr) = pointer
    {
        doc.drag = Some(Drag::Pan {
            scroll: doc.scroll,
            x: ptr.x,
        });
    }
    // Ruler: scrub or move a loop end.
    if ruler_resp.drag_started_by(PointerButton::Primary) || ruler_resp.clicked() {
        let press = u.input(|i| i.pointer.press_origin()).or(pointer);
        if let Some(ptr) = press {
            let near = |t: f32| (x_of(t) - ptr.x).abs() < 6.0 && ptr.y > ruler.bottom() - 9.0;
            // The loop bar's ends sit in the ruler's bottom strip.
            if near(ls) || near(le) {
                doc.drag = Some(Drag::Loop { end: near(le) });
            } else {
                doc.drag = Some(Drag::Scrub);
                let t = t_of(ptr.x);
                doc.seek(if snap { seq.snap(t) } else { t });
            }
        }
    }
    // Lanes: select, move, add.
    if body_resp.drag_started_by(PointerButton::Primary) || body_resp.clicked() {
        let press = u.input(|i| i.pointer.press_origin()).or(pointer);
        if let Some(ptr) = press.filter(|p| p.x >= lanes_left) {
            let t = t_of(ptr.x);
            let hit = row_at(ptr.y).map(|r| (r, view::items_at(&seq, r, t, tol)));
            match hit {
                Some((r, items)) if !items.is_empty() => {
                    let already = items.iter().all(|i| doc.selection.contains(i));
                    if shift {
                        for i in items {
                            if !doc.selection.contains(&i) {
                                doc.selection.push(i);
                            }
                        }
                    } else if !already {
                        doc.selection = items;
                    }
                    doc.track = Some(match r {
                        Row::Track(t) | Row::Channel(t, _) => t,
                    });
                    if let Row::Channel(t, c) = r {
                        doc.curve = Some((t, c));
                    }
                    if body_resp.drag_started_by(PointerButton::Primary) {
                        let items: Vec<(Item, f32)> = doc
                            .selection
                            .iter()
                            .filter_map(|&i| view::item_time(&seq, i).map(|t| (i, t)))
                            .collect();
                        doc.drag = Some(Drag::Items {
                            base: seq.clone(),
                            items,
                            start: t,
                        });
                    }
                }
                _ => {
                    if !shift {
                        doc.selection.clear();
                    }
                }
            }
        }
    }
    if body_resp.double_clicked()
        && let Some(ptr) = pointer.filter(|p| p.x >= lanes_left)
        && let Some(r) = row_at(ptr.y)
    {
        let t = if snap {
            seq.snap(t_of(ptr.x))
        } else {
            t_of(ptr.x).clamp(0.0, seq.duration)
        };
        add_at(doc, core, r, t);
    }
    // Drags in progress.
    if let (Some(drag), Some(ptr)) = (
        doc.drag.clone(),
        pointer.or(u.input(|i| i.pointer.interact_pos())),
    ) {
        match drag {
            Drag::Scrub => {
                let t = t_of(ptr.x);
                doc.seek(if snap { seq.snap(t) } else { t });
            }
            Drag::Pan { scroll, x } => {
                doc.scroll = scroll - (ptr.x - x) / doc.zoom;
            }
            Drag::Loop { end } => {
                let t = seq.snap(t_of(ptr.x));
                if let Some(s) = doc.seq.as_mut() {
                    if end {
                        s.loop_end = t
                            .max(s.loop_start + 1.0 / s.frame_rate.max(1.0))
                            .min(s.duration);
                    } else {
                        s.loop_start = t
                            .min(s.loop_end_time() - 1.0 / s.frame_rate.max(1.0))
                            .max(0.0);
                    }
                    doc.edited("Set loop range");
                }
            }
            Drag::Items { base, items, start } => {
                let delta = t_of(ptr.x) - start;
                let (next, now) = view::moved(&base, &items, delta, snap);
                if Some(&next) != doc.seq.as_ref() {
                    doc.seq = Some(next);
                    doc.selection = now;
                    doc.edited(if items.len() == 1 {
                        "Move key"
                    } else {
                        "Move keys"
                    });
                }
            }
            Drag::CurveKey { .. } | Drag::Handle { .. } => {}
        }
    }
    if !u.input(|i| i.pointer.any_down())
        && !matches!(doc.drag, Some(Drag::CurveKey { .. } | Drag::Handle { .. }))
    {
        doc.drag = None;
    }
    // Context menu on the lanes.
    if body_resp.secondary_clicked()
        && let Some(ptr) = pointer
    {
        doc.menu_at = Some((row_at(ptr.y), t_of(ptr.x)));
        if let Some(r) = row_at(ptr.y) {
            let items = view::items_at(&seq, r, t_of(ptr.x), tol);
            if !items.is_empty() && !items.iter().all(|i| doc.selection.contains(i)) {
                doc.selection = items;
            }
        }
    }
    body_resp.context_menu(|m| lane_menu(m, doc, core));

    // ---- Playhead over everything.
    let px = x_of(doc.time);
    if px >= lanes_left - 1.0 && px <= rect.right() + 1.0 {
        p.line_segment(
            [pos2(px, ruler.top()), pos2(px, rect.bottom())],
            Stroke::new(1.5, PALETTE.error),
        );
        p.add(Shape::convex_polygon(
            vec![
                pos2(px - 6.0, ruler.top() + 1.0),
                pos2(px + 6.0, ruler.top() + 1.0),
                pos2(px + 6.0, ruler.top() + 9.0),
                pos2(px, ruler.top() + 15.0),
                pos2(px - 6.0, ruler.top() + 9.0),
            ],
            PALETTE.error,
            Stroke::NONE,
        ));
    }
    // The list column's edge.
    p.line_segment(
        [
            pos2(lanes_left, rect.top()),
            pos2(lanes_left, rect.bottom()),
        ],
        Stroke::new(1.0, PALETTE.border),
    );
    p.text(
        pos2(rect.left() + 8.0, rect.top() + RULER_HEIGHT / 2.0),
        Align2::LEFT_CENTER,
        format!("{} tracks", seq.tracks.len()),
        FontId::proportional(11.0),
        PALETTE.text_faint,
    );
    u.allocate_rect(rect, Sense::hover());
}

/// A section bar from `x0` to `x1` with a label.
#[allow(clippy::too_many_arguments)]
fn bar(
    p: &egui::Painter,
    lane: Rect,
    x0: f32,
    x1: f32,
    label: &str,
    color: Color32,
    selected: bool,
) {
    let r = Rect::from_min_max(
        pos2(x0, lane.top() + 3.0),
        pos2(x1.max(x0 + 4.0), lane.bottom() - 3.0),
    );
    p.rect_filled(
        r,
        3.0,
        color.gamma_multiply(if selected { 0.75 } else { 0.4 }),
    );
    p.rect_stroke(
        r,
        3.0,
        Stroke::new(
            if selected { 1.5 } else { 1.0 },
            if selected { PALETTE.text } else { color },
        ),
        StrokeKind::Inside,
    );
    let clip = r.intersect(lane);
    if clip.width() > 16.0 {
        let galley = widgets::clipped_galley(
            p,
            label,
            FontId::proportional(11.0),
            PALETTE.text,
            clip.width() - 8.0,
            1,
        );
        p.galley(
            pos2(clip.left() + 4.0, r.center().y - galley.size().y / 2.0),
            galley,
            PALETTE.text,
        );
    }
}

/// Adds what a row holds at `t`: keys, a cut to the same camera, a section, an event.
/// The scene's current values of every channel of `track` (a transform's position, rotation
/// in degrees and scale; a property's numbers), as keying them would record; empty when
/// its target or field is not there (a transform then falls back to the identity).
fn scene_values(core: &EditorCore, path: &str, track: &Track) -> Vec<f32> {
    let world = core.active_world();
    let target = if track.target.is_empty() {
        crate::core::player_of(world, path)
    } else {
        resolve_path(world, &track.target)
    };
    match &track.kind {
        TrackKind::Transform(_) => {
            let t = target
                .and_then(|id| world.get::<Transform>(id).map(|t| *t))
                .unwrap_or_default();
            let e = t.euler_degrees();
            [t.translation.to_array(), e.to_array(), t.scale.to_array()].concat()
        }
        TrackKind::Property(p) => target
            .and_then(|id| {
                let kind = ComponentKind::from_name(&p.component)?;
                let json = world.get_component_json(id, kind).ok()?;
                field_values(&json, &p.field)
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn add_at(doc: &mut SequenceDoc, core: &EditorCore, r: Row, t: f32) {
    let Some(seq) = doc.seq.as_mut() else { return };
    let track = match r {
        Row::Track(t) | Row::Channel(t, _) => t,
    };
    let Some(kind) = seq.tracks.get_mut(track).map(|tr| &mut tr.kind) else {
        return;
    };
    let label = match kind {
        TrackKind::Transform(_) | TrackKind::Property(_) => {
            // Empty channels start from what the scene holds now.
            let now = scene_values(core, &doc.path, &seq.tracks[track]);
            let fallback = |c: usize| now.get(c).copied().unwrap_or(0.0);
            doc.selection = view::add_keys(seq, r, t, &fallback);
            "Add key"
        }
        TrackKind::CameraCuts(c) => {
            let camera = c
                .cuts
                .iter()
                .rev()
                .find(|k| k.start <= t)
                .or(c.cuts.first())
                .map(|k| k.camera.clone())
                .unwrap_or_default();
            c.cuts.push(ember_runtime::core::sequence::CameraCut {
                start: t,
                camera,
                blend: 0.0,
            });
            doc.selection = vec![Item::Cut {
                track,
                index: c.cuts.len() - 1,
            }];
            "Add camera cut"
        }
        TrackKind::Animation(a) => {
            let clip = a
                .sections
                .last()
                .map(|s| s.clip.clone())
                .unwrap_or_default();
            a.sections.push(AnimSection {
                start: t,
                end: (t + 1.0).min(seq.duration).max(t + 0.01),
                clip,
                ..AnimSection::default()
            });
            doc.selection = vec![Item::Section {
                track,
                index: a.sections.len() - 1,
            }];
            "Add animation section"
        }
        TrackKind::Audio(a) => {
            let clip = a
                .sections
                .last()
                .map(|s| s.clip.clone())
                .unwrap_or_default();
            a.sections.push(AudioSection {
                start: t,
                clip,
                ..AudioSection::default()
            });
            doc.selection = vec![Item::Section {
                track,
                index: a.sections.len() - 1,
            }];
            "Add sound"
        }
        TrackKind::Event(e) => {
            e.keys.push(EventKey {
                time: t,
                name: "event".into(),
                ..EventKey::default()
            });
            doc.selection = vec![Item::Event {
                track,
                index: e.keys.len() - 1,
            }];
            "Add event"
        }
    };
    let _ = core;
    doc.track = Some(track);
    doc.edited(label);
}

/// The lanes' context menu.
fn lane_menu(m: &mut Ui, doc: &mut SequenceDoc, core: &mut EditorCore) {
    let Some((r, t)) = doc.menu_at else {
        m.close();
        return;
    };
    let Some(seq) = doc.seq.clone() else { return };
    let t = seq.snap(t);
    if let Some(r) = r {
        let what = match seq
            .tracks
            .get(match r {
                Row::Track(i) | Row::Channel(i, _) => i,
            })
            .map(|tr| &tr.kind)
        {
            Some(TrackKind::Transform(_) | TrackKind::Property(_)) => "Add key here",
            Some(TrackKind::CameraCuts(_)) => "Add camera cut here",
            Some(TrackKind::Animation(_)) => "Add animation section here",
            Some(TrackKind::Audio(_)) => "Add sound here",
            Some(TrackKind::Event(_)) => "Add event here",
            None => "",
        };
        if !what.is_empty() && m.button(format!("{}  {what}", icons::PLUS)).clicked() {
            add_at(doc, core, r, t);
            m.close();
        }
    }
    let keys: Vec<Item> = doc
        .selection
        .iter()
        .copied()
        .filter(|i| matches!(i, Item::Key { .. }))
        .collect();
    if !keys.is_empty() {
        m.separator();
        m.label(RichText::new("Interpolation").color(PALETTE.text_dim));
        for (mode, label) in Interp::ALL {
            if m.button(label).clicked() {
                set_interp(doc, &keys, mode);
                m.close();
            }
        }
    }
    if !doc.selection.is_empty() {
        m.separator();
        if m.button(format!("{}  Delete", icons::TRASH)).clicked() {
            doc.delete_selection();
            m.close();
        }
    }
    m.separator();
    if m.button("Set loop start here").clicked() {
        if let Some(s) = doc.seq.as_mut() {
            s.loop_start = t.min(s.loop_end_time());
        }
        doc.edited("Set loop range");
        m.close();
    }
    if m.button("Set loop end here").clicked() {
        if let Some(s) = doc.seq.as_mut() {
            s.loop_end = t.max(s.loop_start);
        }
        doc.edited("Set loop range");
        m.close();
    }
}

fn set_interp(doc: &mut SequenceDoc, keys: &[Item], mode: Interp) {
    let Some(seq) = doc.seq.as_mut() else { return };
    for &k in keys {
        if let Item::Key {
            track,
            channel,
            index,
        } = k
            && let Some(c) = view::curve_mut(seq, track, channel)
        {
            if let Some(key) = c.keys.get_mut(index) {
                key.interp = mode;
            }
            if mode == Interp::Bezier {
                c.auto_tangents(index);
            }
        }
    }
    doc.edited(&format!("{} interpolation", mode.label()));
}

/// Keyboard shortcuts while the timeline has the keyboard.
fn keys(u: &mut Ui, core: &mut EditorCore, doc: &mut SequenceDoc) {
    if u.ctx().memory(|m| m.focused().is_some()) {
        return;
    }
    let (space, del, left, right, home, end, k, f) = u.input(|i| {
        (
            i.key_pressed(Key::Space),
            i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
            i.key_pressed(Key::ArrowLeft),
            i.key_pressed(Key::ArrowRight),
            i.key_pressed(Key::Home),
            i.key_pressed(Key::End),
            i.key_pressed(Key::K) && !i.modifiers.command,
            i.key_pressed(Key::F) && !i.modifiers.command,
        )
    });
    if space {
        toggle_play(doc);
    }
    if del {
        doc.delete_selection();
    }
    if left {
        doc.step(-1);
    }
    if right {
        doc.step(1);
    }
    if home {
        doc.seek(0.0);
    }
    if end {
        let d = doc.seq.as_ref().map_or(0.0, |s| s.duration);
        doc.seek(d);
    }
    if k {
        let ids = core.selection.roots(core.active_world());
        let _ = doc.key_transforms(core, &ids);
    }
    if f {
        doc.fit = true;
    }
}

/// The curve editor: the selected channel's curve, keys and Bézier handles.
fn curve_editor(u: &mut Ui, doc: &mut SequenceDoc) {
    let rect = u.available_rect_before_wrap();
    let p = u.painter_at(rect);
    p.rect_filled(rect, 0.0, PALETTE.bg_deep);
    let Some(seq) = doc.seq.clone() else { return };
    let Some((ti, ci)) = doc.curve else {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Select a channel (or a track with one curve) to edit its curve",
            FontId::proportional(12.5),
            PALETTE.text_faint,
        );
        u.allocate_rect(rect, Sense::hover());
        return;
    };
    let Some(c) = view::curve(&seq, ti, ci) else {
        return;
    };
    let track = &seq.tracks[ti];
    let lanes_left = rect.left() + LIST_WIDTH;
    let (zoom, scroll) = (doc.zoom, doc.scroll);
    let x_of = |t: f32| view::x_of(t, lanes_left, scroll, zoom);
    let t_of = |x: f32| view::time_at(x, lanes_left, scroll, zoom);
    // Value range: the keys and handles, with a margin.
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for k in &c.keys {
        for v in [k.value, k.value + k.in_tangent.y, k.value + k.out_tangent.y] {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if !lo.is_finite() {
        lo = 0.0;
        hi = 1.0;
    }
    if hi - lo < 1.0e-3 {
        lo -= 0.5;
        hi += 0.5;
    }
    let pad = (hi - lo) * 0.12;
    let (lo, hi) = (lo - pad, hi + pad);
    let area = Rect::from_min_max(
        pos2(lanes_left, rect.top() + 6.0),
        pos2(rect.right(), rect.bottom() - 6.0),
    );
    let y_of = |v: f32| area.bottom() - (v - lo) / (hi - lo) * area.height();
    let v_of = |y: f32| lo + (area.bottom() - y) / area.height().max(1.0) * (hi - lo);
    // Labels.
    let labels = view::channel_labels(track);
    p.text(
        pos2(rect.left() + 8.0, rect.top() + 8.0),
        Align2::LEFT_TOP,
        format!(
            "{}\n{}",
            crate::core::track_title(track),
            labels.get(ci).cloned().unwrap_or_default()
        ),
        FontId::proportional(12.0),
        PALETTE.text,
    );
    for v in [lo + pad, hi - pad] {
        p.text(
            pos2(lanes_left - 6.0, y_of(v)),
            Align2::RIGHT_CENTER,
            format!("{v:.3}"),
            FontId::proportional(10.5),
            PALETTE.text_dim,
        );
        p.line_segment(
            [pos2(lanes_left, y_of(v)), pos2(rect.right(), y_of(v))],
            Stroke::new(1.0, PALETTE.bg_raised),
        );
    }
    // The curve, sampled per two points.
    let color = channel_color(track, ci);
    let mut pts = Vec::new();
    let mut x = area.left();
    while x <= area.right() {
        if let Some(v) = c.sample(t_of(x).clamp(0.0, seq.duration)) {
            pts.push(pos2(x, y_of(v)));
        }
        x += 2.0;
    }
    if pts.len() > 1 {
        p.add(Shape::line(pts, Stroke::new(1.8, color)));
    }
    let px = x_of(doc.time);
    p.line_segment(
        [pos2(px, rect.top()), pos2(px, rect.bottom())],
        Stroke::new(1.0, PALETTE.error.gamma_multiply(0.6)),
    );
    // Keys and handles.
    let resp = u.interact(
        rect,
        u.make_persistent_id(("seq_curve", &doc.path)),
        Sense::click_and_drag(),
    );
    let pointer = u.input(|i| i.pointer.hover_pos());
    let mut handles = Vec::new();
    for (i, k) in c.keys.iter().enumerate() {
        let item = Item::Key {
            track: ti,
            channel: ci,
            index: i,
        };
        let kp = pos2(x_of(k.time), y_of(k.value));
        let sel = doc.selection.contains(&item);
        if sel {
            let prev_bezier = i > 0 && c.keys[i - 1].interp == Interp::Bezier;
            for (out, show, tan) in [
                (false, prev_bezier, k.in_tangent),
                (true, k.interp == Interp::Bezier, k.out_tangent),
            ] {
                if !show {
                    continue;
                }
                let hp = pos2(x_of(k.time + tan.x), y_of(k.value + tan.y));
                p.line_segment([kp, hp], Stroke::new(1.0, PALETTE.text_dim));
                p.circle_filled(hp, 3.5, PALETTE.text);
                handles.push((item, out, hp));
            }
        }
        diamond(
            &p,
            kp,
            5.5,
            if sel { PALETTE.text } else { color },
            Stroke::new(1.0, PALETTE.bg_deep),
        );
    }
    if resp.drag_started_by(PointerButton::Primary) || resp.clicked() {
        let press = u.input(|i| i.pointer.press_origin()).or(pointer);
        if let Some(ptr) = press {
            let handle = handles.iter().find(|(_, _, hp)| hp.distance(ptr) < 7.0);
            let key = c
                .keys
                .iter()
                .enumerate()
                .map(|(i, k)| (i, pos2(x_of(k.time), y_of(k.value)).distance(ptr)))
                .filter(|(_, d)| *d < 8.0)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((item, out, _)) = handle {
                doc.drag = Some(Drag::Handle {
                    item: *item,
                    out: *out,
                });
            } else if let Some((i, _)) = key {
                let item = Item::Key {
                    track: ti,
                    channel: ci,
                    index: i,
                };
                if !doc.selection.contains(&item) {
                    doc.selection = vec![item];
                }
                if resp.drag_started_by(PointerButton::Primary) {
                    doc.drag = Some(Drag::CurveKey {
                        base: seq.clone(),
                        item,
                    });
                }
            } else {
                doc.selection.clear();
            }
        }
    }
    let snap = !u.input(|i| i.modifiers.alt);
    if let (Some(drag), Some(ptr)) = (
        doc.drag.clone(),
        pointer.or(u.input(|i| i.pointer.interact_pos())),
    ) {
        match drag {
            Drag::CurveKey { base, item } => {
                let Item::Key {
                    track,
                    channel,
                    index,
                } = item
                else {
                    return;
                };
                let t = t_of(ptr.x).clamp(0.0, base.duration);
                let t = if snap { base.snap(t) } else { t };
                let mut next = base.clone();
                if let Some(c) = view::curve_mut(&mut next, track, channel)
                    && let Some(k) = c.keys.get_mut(index)
                {
                    k.value = v_of(ptr.y);
                    if let Some(ni) = c.move_key(index, t) {
                        doc.selection = vec![Item::Key {
                            track,
                            channel,
                            index: ni,
                        }];
                    }
                }
                if Some(&next) != doc.seq.as_ref() {
                    doc.seq = Some(next);
                    doc.edited("Move key");
                }
            }
            Drag::Handle { item, out } => {
                let Item::Key {
                    track,
                    channel,
                    index,
                } = item
                else {
                    return;
                };
                let (t, v) = (t_of(ptr.x), v_of(ptr.y));
                if let Some(s) = doc.seq.as_mut()
                    && let Some(c) = view::curve_mut(s, track, channel)
                    && let Some(k) = c.keys.get_mut(index)
                {
                    let mut d = GVec2::new(t - k.time, v - k.value);
                    if out {
                        d.x = d.x.max(1.0e-3);
                        k.out_tangent = d;
                    } else {
                        d.x = d.x.min(-1.0e-3);
                        k.in_tangent = d;
                    }
                    doc.label = "Edit handle".into();
                }
            }
            _ => {}
        }
    }
    if !u.input(|i| i.pointer.any_down())
        && matches!(doc.drag, Some(Drag::CurveKey { .. } | Drag::Handle { .. }))
    {
        doc.drag = None;
    }
    u.allocate_rect(rect, Sense::hover());
}

/// The details column.
fn details(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, doc: &mut SequenceDoc) {
    u.add_space(4.0);
    // Preview problems first: they explain an empty viewport.
    if let Some(p) = core.sequence_preview().filter(|_| doc.preview) {
        for w in p.warnings.iter().take(6) {
            u.label(RichText::new(format!("{}  {w}", icons::WARNING)).color(PALETTE.warning));
        }
    }
    if let Some(e) = &doc.error {
        u.label(RichText::new(e).color(PALETTE.error));
    }
    let Some(seq) = doc.seq.clone() else { return };
    let mut changed = false;
    let mut label = String::new();
    if !doc.selection.is_empty() {
        let keys: Vec<Item> = doc
            .selection
            .iter()
            .copied()
            .filter(|i| matches!(i, Item::Key { .. }))
            .collect();
        if doc.selection.len() == 1 {
            let mut s = seq.clone();
            if item_details(u, core, ui, &mut s, doc.selection[0], &mut label) {
                doc.seq = Some(s);
                changed = true;
            }
        } else {
            u.label(RichText::new(format!("{} selected", doc.selection.len())).strong());
            if !keys.is_empty() {
                let mut i = 4usize;
                let first = keys.iter().find_map(|k| match *k {
                    Item::Key {
                        track,
                        channel,
                        index,
                    } => view::curve(&seq, track, channel)?
                        .keys
                        .get(index)
                        .map(|k| k.interp),
                    _ => None,
                });
                if let Some(f) = first {
                    i = Interp::ALL.iter().position(|(m, _)| *m == f).unwrap_or(2);
                }
                let labels: Vec<&str> = Interp::ALL.iter().map(|(_, l)| *l).collect();
                if widgets::combo_row(
                    u,
                    "Interpolation",
                    ("seq_multi_interp", &doc.path),
                    &mut i,
                    &labels,
                ) {
                    set_interp(doc, &keys, Interp::ALL[i].0);
                }
            }
        }
        if u.button(format!("{}  Delete", icons::TRASH))
            .on_hover_text("Delete (Del)")
            .clicked()
        {
            doc.delete_selection();
        }
        u.separator();
    } else if let Some(t) = doc.track.filter(|&t| t < seq.tracks.len()) {
        let mut s = seq.clone();
        match track_details(u, core, &mut s, t, &mut label) {
            TrackAction::None => {}
            TrackAction::Changed => {
                doc.seq = Some(s);
                changed = true;
            }
            TrackAction::Delete => {
                view::remove_track(&mut s, t, &mut doc.expanded);
                doc.seq = Some(s);
                doc.track = None;
                doc.curve = None;
                doc.selection.clear();
                changed = true;
                label = "Delete track".into();
            }
            TrackAction::Move(up) => {
                let ni = view::move_track(&mut s, t, up);
                let was = doc.expanded.remove(&t);
                let other_was = doc.expanded.remove(&ni);
                if was {
                    doc.expanded.insert(ni);
                }
                if other_was {
                    doc.expanded.insert(t);
                }
                doc.seq = Some(s);
                doc.track = Some(ni);
                doc.curve = None;
                changed = true;
                label = "Move track".into();
            }
        }
        u.separator();
    }
    // The sequence.
    let mut s = doc.seq.clone().unwrap_or(seq);
    u.label(RichText::new(format!("{}  Sequence", icons::FILM_STRIP)).strong());
    let mut d = s.duration;
    if row(u, "Length", |u| {
        widgets::number(
            u,
            egui::DragValue::new(&mut d)
                .range(0.1..=ember_runtime::core::sequence::MAX_DURATION)
                .speed(0.05)
                .suffix(" s"),
        )
    })
    .changed()
    {
        s.duration = d;
        label = "Change length".into();
        changed = true;
    }
    let mut fps = s.frame_rate;
    if row(u, "Frame rate", |u| {
        widgets::number(
            u,
            egui::DragValue::new(&mut fps)
                .range(1.0..=240.0)
                .speed(0.5)
                .suffix(" fps"),
        )
    })
    .on_hover_text("Keys snap to frames; renders use this rate")
    .changed()
    {
        s.frame_rate = fps.round().max(1.0);
        label = "Change frame rate".into();
        changed = true;
    }
    let mut a = s.loop_start;
    let mut b = if s.loop_end > 0.0 {
        s.loop_end
    } else {
        s.duration
    };
    let loop_changed = row(u, "Loop", |u| {
        u.horizontal(|u| {
            let r1 = widgets::number(
                u,
                egui::DragValue::new(&mut a)
                    .range(0.0..=s.duration)
                    .speed(0.02)
                    .max_decimals(2),
            );
            let r2 = widgets::number(
                u,
                egui::DragValue::new(&mut b)
                    .range(0.0..=s.duration)
                    .speed(0.02)
                    .max_decimals(2),
            );
            r1.changed() || r2.changed()
        })
        .inner
    });
    if loop_changed {
        s.loop_start = a.min(b);
        s.loop_end = b.max(a);
        label = "Set loop range".into();
        changed = true;
    }
    if widgets::text_row(u, "Description", &mut s.description) {
        label = "Edit description".into();
        changed = true;
    }
    if changed {
        doc.seq = Some(s);
        doc.edited(if label.is_empty() {
            "Edit sequence"
        } else {
            &label
        });
        doc.fix_selection();
    }
    u.add_space(8.0);
    widgets::hint(
        u,
        "The viewport shows the sequence at the playhead; the inspector and gizmos edit the scene's own values. Move an object, then Key (K) to record it at the playhead.",
    );
    let players = crate::core::player_of(core.active_world(), &doc.path);
    if players.is_none() {
        widgets::hint(
            u,
            "No entity plays this sequence yet: add a Sequence Player component (it plays on start) or call play_sequence from a script.",
        );
    }
}

enum TrackAction {
    None,
    Changed,
    Delete,
    Move(bool),
}

fn track_details(
    u: &mut Ui,
    core: &EditorCore,
    s: &mut Sequence,
    t: usize,
    label: &mut String,
) -> TrackAction {
    let mut action = TrackAction::None;
    let selected = core.selection.primary();
    let world = core.active_world();
    let track = &mut s.tracks[t];
    u.label(
        RichText::new(format!(
            "{}  {} track",
            track_icon(track),
            track.kind.label()
        ))
        .strong(),
    );
    if widgets::text_row(u, "Name", &mut track.name) {
        *label = "Rename track".into();
        action = TrackAction::Changed;
    }
    let targets = !matches!(track.kind, TrackKind::CameraCuts(_))
        && !matches!(&track.kind, TrackKind::Property(p) if p.component == SCENE_SETTINGS);
    if targets {
        if widgets::text_row(u, "Target", &mut track.target) {
            *label = "Change track target".into();
            action = TrackAction::Changed;
        }
        let found = if track.target.is_empty() {
            None
        } else {
            resolve_path(world, &track.target)
        };
        if track.target.is_empty() {
            widgets::hint(u, "Empty target: the entity with the Sequence Player.");
        } else if found.is_none() {
            u.label(
                RichText::new(format!(
                    "{}  No entity at this path in the scene",
                    icons::WARNING
                ))
                .color(PALETTE.warning),
            );
        }
        if let Some(id) = selected
            && found != Some(id)
            && u.button(format!("Use \"{}\"", world.name(id)))
                .on_hover_text("Drive the selected entity")
                .clicked()
        {
            match crate::core::target_path(world, id) {
                Ok(p) => {
                    track.target = p;
                    *label = "Change track target".into();
                    action = TrackAction::Changed;
                }
                Err(e) => {
                    u.label(RichText::new(e).color(PALETTE.error));
                }
            }
        }
    }
    if let TrackKind::Property(p) = &track.kind {
        u.label(RichText::new(format!("{}.{}", p.component, p.field)).color(PALETTE.text_dim));
    }
    if widgets::bool_row(u, "Muted", &mut track.muted) {
        *label = "Mute track".into();
        action = TrackAction::Changed;
    }
    u.horizontal(|u| {
        if u.button(icons::ARROW_UP).on_hover_text("Move up").clicked() {
            action = TrackAction::Move(true);
        }
        if u.button(icons::ARROW_DOWN)
            .on_hover_text("Move down")
            .clicked()
        {
            action = TrackAction::Move(false);
        }
        if u.button(format!("{}  Delete track", icons::TRASH))
            .clicked()
        {
            action = TrackAction::Delete;
        }
    });
    action
}

/// Edits the one selected item. Returns whether it changed.
fn item_details(
    u: &mut Ui,
    core: &EditorCore,
    ui: &mut UiState,
    s: &mut Sequence,
    item: Item,
    label: &mut String,
) -> bool {
    let mut changed = false;
    let duration = s.duration;
    let fps = s.frame_rate.max(1.0);
    let time_row = |u: &mut Ui, name: &str, t: &mut f32| {
        row(u, name, |u| {
            widgets::number(
                u,
                egui::DragValue::new(t)
                    .range(0.0..=duration)
                    .speed(1.0 / fps)
                    .max_decimals(3)
                    .suffix(" s"),
            )
        })
        .changed()
    };
    match item {
        Item::Key {
            track,
            channel,
            index,
        } => {
            let labels = view::channel_labels(&s.tracks[track]);
            u.label(
                RichText::new(format!(
                    "{}  Key · {}",
                    icons::DIAMOND,
                    labels.get(channel).cloned().unwrap_or_default()
                ))
                .strong(),
            );
            let Some(c) = view::curve_mut(s, track, channel) else {
                return false;
            };
            let Some(k) = c.keys.get(index).copied() else {
                return false;
            };
            let mut t = k.time;
            if time_row(u, "Time", &mut t) {
                c.move_key(index, t);
                *label = "Move key".into();
                return true;
            }
            let Some(key) = c.keys.get_mut(index) else {
                return false;
            };
            let mut v = key.value;
            if row(u, "Value", |u| {
                widgets::number(u, egui::DragValue::new(&mut v).speed(0.01).max_decimals(4))
            })
            .changed()
                && v.is_finite()
            {
                key.value = v;
                *label = "Edit key".into();
                changed = true;
            }
            let mut i = Interp::ALL
                .iter()
                .position(|(m, _)| *m == key.interp)
                .unwrap_or(2);
            let names: Vec<&str> = Interp::ALL.iter().map(|(_, l)| *l).collect();
            if widgets::combo_row(
                u,
                "Interpolation",
                ("seq_key_interp", track, channel),
                &mut i,
                &names,
            ) {
                key.interp = Interp::ALL[i].0;
                *label = "Change interpolation".into();
                changed = true;
                if key.interp == Interp::Bezier {
                    c.auto_tangents(index);
                }
            }
            let Some(key) = c.keys.get_mut(index) else {
                return changed;
            };
            if key.interp == Interp::Bezier
                || (index > 0
                    && c.keys
                        .get(index - 1)
                        .is_some_and(|p| p.interp == Interp::Bezier))
            {
                let Some(key) = c.keys.get_mut(index) else {
                    return changed;
                };
                for (name, tan, sign) in [
                    ("In handle", &mut key.in_tangent, -1.0f32),
                    ("Out handle", &mut key.out_tangent, 1.0),
                ] {
                    let (mut tx, mut ty) = (tan.x.abs(), tan.y);
                    let r = row(u, name, |u| {
                        u.horizontal(|u| {
                            let a = widgets::number(
                                u,
                                egui::DragValue::new(&mut tx)
                                    .range(0.001..=60.0)
                                    .speed(0.01)
                                    .max_decimals(3)
                                    .suffix(" s"),
                            );
                            let b = widgets::number(
                                u,
                                egui::DragValue::new(&mut ty).speed(0.01).max_decimals(3),
                            );
                            a.changed() || b.changed()
                        })
                        .inner
                    });
                    if r && ty.is_finite() {
                        *tan = GVec2::new(sign * tx.max(0.001), ty);
                        *label = "Edit handle".into();
                        changed = true;
                    }
                }
                if u.button("Smooth handles")
                    .on_hover_text("Automatic handles through the neighbouring keys")
                    .clicked()
                {
                    c.auto_tangents(index);
                    *label = "Smooth handles".into();
                    changed = true;
                }
            }
        }
        Item::Cut { track, index } => {
            let cameras: Vec<String> = core
                .active_world()
                .ecs()
                .query::<(
                    &ember_runtime::core::world::Uid,
                    &ember_runtime::core::Camera,
                )>()
                .iter()
                .filter_map(|(uid, _)| {
                    ember_runtime::core::sequence::entity_path(core.active_world(), uid.0)
                })
                .collect();
            let TrackKind::CameraCuts(cc) = &mut s.tracks[track].kind else {
                return false;
            };
            let Some(cut) = cc.cuts.get_mut(index) else {
                return false;
            };
            u.label(RichText::new(format!("{}  Camera cut", icons::VIDEO_CAMERA)).strong());
            if time_row(u, "Start", &mut cut.start) {
                *label = "Move camera cut".into();
                changed = true;
            }
            let mut i = cameras
                .iter()
                .position(|c| *c == cut.camera)
                .unwrap_or(usize::MAX);
            let mut names: Vec<&str> = cameras.iter().map(String::as_str).collect();
            if i == usize::MAX {
                names.push(cut.camera.as_str());
                i = names.len() - 1;
            }
            if widgets::combo_row(u, "Camera", ("seq_cut_cam", track, index), &mut i, &names)
                && let Some(c) = cameras.get(i)
            {
                cut.camera = c.clone();
                *label = "Change camera".into();
                changed = true;
            }
            if row(u, "Blend", |u| {
                widgets::number(
                    u,
                    egui::DragValue::new(&mut cut.blend)
                        .range(0.0..=60.0)
                        .speed(0.02)
                        .suffix(" s"),
                )
            })
            .on_hover_text("Seconds to move from the previous cut's camera (0: a hard cut)")
            .changed()
            {
                *label = "Change blend".into();
                changed = true;
            }
        }
        Item::Section { track, index } => {
            let target = s.tracks[track].target.clone();
            match &mut s.tracks[track].kind {
                TrackKind::Animation(a) => {
                    let Some(sec) = a.sections.get_mut(index) else {
                        return false;
                    };
                    u.label(
                        RichText::new(format!("{}  Animation section", icons::PERSON_SIMPLE_RUN))
                            .strong(),
                    );
                    let mut st = sec.start;
                    if time_row(u, "Start", &mut st) {
                        let len = sec.end - sec.start;
                        sec.start = st;
                        sec.end = st + len;
                        changed = true;
                    }
                    if time_row(u, "End", &mut sec.end) {
                        sec.end = sec.end.max(sec.start + 0.01);
                        changed = true;
                    }
                    // Clips of the target's model.
                    let world = core.active_world();
                    let clips: Vec<String> = resolve_path(world, &target)
                        .and_then(|id| world.get::<Animator>(id).map(|a| a.source.clone()))
                        .and_then(|src| core.preview_library(&src).ok())
                        .map(|l| l.clip_names())
                        .unwrap_or_default();
                    if clips.is_empty() {
                        if widgets::text_row(u, "Clip", &mut sec.clip) {
                            changed = true;
                        }
                    } else {
                        let mut i = clips.iter().position(|c| *c == sec.clip).unwrap_or(0);
                        let names: Vec<&str> = clips.iter().map(String::as_str).collect();
                        if widgets::combo_row(
                            u,
                            "Clip",
                            ("seq_anim_clip", track, index),
                            &mut i,
                            &names,
                        ) {
                            sec.clip = clips[i].clone();
                            changed = true;
                        }
                    }
                    changed |= row(u, "Clip offset", |u| {
                        widgets::number(
                            u,
                            egui::DragValue::new(&mut sec.offset)
                                .range(0.0..=3600.0)
                                .speed(0.01)
                                .suffix(" s"),
                        )
                    })
                    .changed();
                    changed |= row(u, "Speed", |u| {
                        widgets::number(
                            u,
                            egui::DragValue::new(&mut sec.speed)
                                .range(-10.0..=10.0)
                                .speed(0.01)
                                .suffix("×"),
                        )
                    })
                    .changed();
                    changed |= widgets::bool_row(u, "Loop clip", &mut sec.looping);
                    if changed {
                        *label = "Edit animation section".into();
                    }
                }
                TrackKind::Audio(a) => {
                    let Some(sec) = a.sections.get_mut(index) else {
                        return false;
                    };
                    u.label(RichText::new(format!("{}  Sound", icons::MUSIC_NOTES)).strong());
                    changed |= time_row(u, "Start", &mut sec.start);
                    let files = ui.assets.files.clone();
                    let mut value = (!sec.clip.is_empty()).then(|| sec.clip.clone());
                    let mut drag = ui.dragging_asset.take();
                    let mut no_entities = None;
                    let mut ctx = super::reflect::FieldCtx {
                        files: &files,
                        dragging_asset: &mut drag,
                        dragging_entities: &mut no_entities,
                        entities: &[],
                    };
                    if row(u, "Clip", |u| {
                        super::reflect::asset_field(
                            u,
                            ("seq_audio_clip", track, index),
                            &mut value,
                            &[".ogg", ".wav", ".mp3", ".flac"],
                            &mut ctx,
                        )
                    }) {
                        sec.clip = value.unwrap_or_default();
                        changed = true;
                    }
                    ui.dragging_asset = drag;
                    changed |= row(u, "Volume", |u| {
                        widgets::number(
                            u,
                            egui::DragValue::new(&mut sec.volume)
                                .range(0.0..=4.0)
                                .speed(0.01),
                        )
                    })
                    .changed();
                    if changed {
                        *label = "Edit sound".into();
                    }
                    widgets::hint(
                        u,
                        "Sounds play when the game runs the sequence, while the timeline plays, and in short grains while you scrub (movies are silent).",
                    );
                }
                _ => {}
            }
        }
        Item::Event { track, index } => {
            let TrackKind::Event(e) = &mut s.tracks[track].kind else {
                return false;
            };
            let Some(k) = e.keys.get_mut(index) else {
                return false;
            };
            u.label(RichText::new(format!("{}  Event", icons::FLAG)).strong());
            changed |= time_row(u, "Time", &mut k.time);
            changed |= widgets::text_row(u, "Name", &mut k.name);
            changed |= widgets::text_row(u, "Function", &mut k.function);
            changed |= widgets::text_row(u, "Argument", &mut k.argument);
            widgets::hint(
                u,
                "The Sequence Player's scripts get on_sequence_event(name); with a function, that `pub fn` of the track target's scripts runs too (taking nothing, or the argument as a str).",
            );
            if changed {
                *label = "Edit event".into();
            }
        }
    }
    changed
}

/// The inspector's key button for an entity's transform: keys it into the active timeline.
/// Returns a message for the status line.
pub fn key_from_inspector(
    core: &EditorCore,
    ui: &mut UiState,
    id: EntityId,
) -> Option<Result<String, String>> {
    let doc = active_doc(ui)?;
    let time = doc.time;
    Some(
        doc.key_transforms(core, &[id])
            .map(|_| format!("Keyed \"{}\" at {time:.2} s", core.active_world().name(id))),
    )
}

/// The inspector's key button for a component field: keys it into the active timeline.
pub fn key_property_from_inspector(
    core: &EditorCore,
    ui: &mut UiState,
    id: EntityId,
    component: &str,
    field: &str,
) -> Option<Result<String, String>> {
    let doc = active_doc(ui)?;
    let time = doc.time;
    Some(
        doc.key_property(core, id, component, field)
            .map(|_| format!("Keyed {field} at {time:.2} s")),
    )
}

/// Whether a timeline is open to key into (the inspector shows its key buttons then).
#[must_use]
pub fn can_key(ui: &UiState) -> bool {
    key_target(ui).is_some()
}

/// The playhead of the timeline the inspector keys into, when one is open.
#[must_use]
pub fn key_target(ui: &UiState) -> Option<f32> {
    let path = ui.active_sequence.as_ref()?;
    ui.sequences
        .get(path)
        .filter(|d| d.seq.is_some())
        .map(|d| d.time)
}

/// The key button in a component card's header (◆): keys the transform, or offers the
/// component's numeric fields, at the open timeline's playhead `time`. Clicks are pushed to
/// `out` as `(component, field)` (`None` for the whole transform).
pub fn card_key_button(
    u: &mut Ui,
    kind: ComponentKind,
    json: Option<&serde_json::Value>,
    time: f32,
    out: &mut Vec<(ComponentKind, Option<String>)>,
) {
    let key_icon = RichText::new(icons::DIAMOND)
        .size(13.0)
        .color(Color32::from_rgb(232, 186, 82));
    if kind.name() == "transform" {
        if u.add(egui::Button::new(key_icon).frame(false))
            .on_hover_text(format!(
                "Key position, rotation and scale into the open timeline at {time:.2} s"
            ))
            .clicked()
        {
            out.push((kind, None));
        }
        return;
    }
    let Some(json) = json else { return };
    let fields = numeric_fields(json);
    if fields.is_empty() {
        return;
    }
    egui::containers::menu::MenuButton::new(key_icon)
        .config(egui::containers::menu::MenuConfig::default())
        .ui(u, |m| {
            m.label(
                RichText::new(format!("Key into the timeline at {time:.2} s"))
                    .color(PALETTE.text_dim),
            );
            egui::ScrollArea::vertical().max_height(360.0).show(m, |m| {
                for (field, channels) in fields {
                    let label = if channels > 1 {
                        format!("{field}  ({channels})")
                    } else {
                        field.clone()
                    };
                    if m.button(label).clicked() {
                        out.push((kind, Some(field)));
                        m.close();
                    }
                }
            });
        })
        .0
        .on_hover_text("Key one of this component's values into the open timeline");
}

/// The Sequence Player card: the generic fields, then Open in Timeline (or a hint to make
/// a sequence). Returns whether a field changed.
pub fn player_ui(
    u: &mut Ui,
    _id: EntityId,
    json: &mut serde_json::Value,
    ctx: &mut super::reflect::FieldCtx<'_>,
) -> bool {
    let changed = super::reflect::edit_object(u, "sequence_player", json, ctx);
    let path = json
        .get("sequence")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    if path.is_empty() {
        widgets::hint(
            u,
            "Choose a .sequence (File → New Sequence… makes one), then animate it in the timeline.",
        );
    } else if u
        .button(format!("{}  Open in Timeline", icons::FILM_STRIP))
        .on_hover_text("Edit the sequence: keys, camera cuts, animations, sounds, events")
        .clicked()
    {
        request_open(u.ctx(), &path);
    }
    changed
}

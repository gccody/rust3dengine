//! Editor panels: menu bar, toolbar, hierarchy, viewport interaction,
//! console, asset browser, script editor and dialogs.

use std::time::Instant;

use egui::{Color32, Pos2, Rect, RichText, Sense, Ui, Vec2 as EVec2};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Affine3A, Vec2, Vec3};
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::{
    Camera, DirectionalLight, EntityId, Material, MeshRenderer, PointLight, Primitive, Transform,
    World,
};
use ember_runtime::{LogLevel, ScriptDiagnostic};

use super::inspector::{self, InspectorState, entity_label};
use crate::camera::screen_ray;
use crate::core::{EditorCore, EditorError};
use crate::gizmo::{Axis, Gizmo, GizmoDrag, GizmoMode};

/// Bottom dock tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BottomTab {
    /// Log output.
    #[default]
    Console,
    /// Project files.
    Assets,
    /// Spark script editor.
    Script,
}

/// Modal dialogs.
#[derive(Clone, Debug, PartialEq)]
pub enum Dialog {
    /// Enter a path for a new scene.
    NewScene(String),
    /// Enter a path to save the scene as.
    SaveAs(String),
    /// Enter a path for a new script.
    NewScript(String),
    /// Enter an output directory for export.
    Export(String),
    /// Enter a prefab path for an entity.
    CreatePrefab(EntityId, String),
}

/// Deferred actions requiring GPU resources or whole-app state.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Pick the entity under a viewport pixel.
    Pick(Vec2),
    /// Frame the selected entity.
    FrameSelection,
    /// Import a glTF model as an entity hierarchy.
    ImportModel(String),
    /// Quit the editor.
    Quit,
}

/// Script editor state.
#[derive(Debug, Default)]
pub struct ScriptEditor {
    /// Open script path.
    pub path: Option<String>,
    /// Current text.
    pub text: String,
    /// Text as last saved.
    pub saved: String,
    /// Diagnostics of the last check.
    pub diagnostics: Vec<ScriptDiagnostic>,
    last_checked: String,
}

/// All persistent UI state.
#[derive(Debug)]
pub struct UiState {
    /// Active gizmo mode.
    pub gizmo_mode: GizmoMode,
    /// Snap gizmo edits.
    pub snap: bool,
    /// Draw the ground grid.
    pub show_grid: bool,
    /// Draw collider wireframes of the selection.
    pub show_colliders: bool,
    /// Active bottom tab.
    pub bottom_tab: BottomTab,
    /// Script editor.
    pub script: ScriptEditor,
    /// Status message and when it was set.
    pub status: Option<(String, bool, Instant)>,
    /// Open dialog.
    pub dialog: Option<Dialog>,
    /// Viewport rectangle in points.
    pub viewport_rect: Rect,
    /// Viewport size in physical pixels.
    pub viewport_pixels: (u32, u32),
    /// Show the game camera while playing.
    pub game_camera: bool,
    /// Keyboard/mouse go to the running game.
    pub game_input: bool,
    /// Active gizmo drag.
    pub drag: Option<GizmoDrag>,
    /// Entity the active drag edits.
    pub drag_entity: Option<EntityId>,
    /// Gizmo axis under the cursor.
    pub hovered_axis: Option<Axis>,
    /// Inspector state.
    pub inspector: InspectorState,
    /// Deferred actions.
    pub actions: Vec<Action>,
    /// Minimum log level shown.
    pub log_level: LogLevel,
    /// Asset browser filter.
    pub asset_filter: String,
    /// Viewport texture to display.
    pub viewport_texture: Option<egui::TextureId>,
    press_pos: Option<Pos2>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            gizmo_mode: GizmoMode::Translate,
            snap: false,
            show_grid: true,
            show_colliders: true,
            bottom_tab: BottomTab::Console,
            script: ScriptEditor::default(),
            status: None,
            dialog: None,
            viewport_rect: Rect::from_min_size(Pos2::ZERO, EVec2::new(640.0, 480.0)),
            viewport_pixels: (640, 480),
            game_camera: true,
            game_input: false,
            drag: None,
            drag_entity: None,
            hovered_axis: None,
            inspector: InspectorState::default(),
            actions: Vec::new(),
            log_level: LogLevel::Info,
            asset_filter: String::new(),
            viewport_texture: None,
            press_pos: None,
        }
    }
}

impl UiState {
    /// Shows a status bar message.
    pub fn status(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), false, Instant::now()));
    }

    /// Shows an error message.
    pub fn error(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), true, Instant::now()));
    }

    fn report<T>(&mut self, r: Result<T, EditorError>, ok: impl FnOnce(&T) -> String) -> Option<T> {
        match r {
            Ok(v) => {
                let msg = ok(&v);
                if !msg.is_empty() {
                    self.status(msg);
                }
                Some(v)
            }
            Err(e) => {
                self.error(e.to_string());
                None
            }
        }
    }
}

/// Creates a preset entity in front of the editor camera.
pub fn create_preset(core: &mut EditorCore, ui: &mut UiState, preset: &str) {
    let pos = core.editor_camera.focus;
    let parent = None;
    let result = core.edit(&format!("Create {preset}"), |w, _| {
        let id = w.spawn_named(preset);
        w.insert(id, Transform::from_translation(pos))
            .map_err(|e| EditorError::Invalid(e.to_string()))?;
        let p = match preset {
            "Cube" => Some(Primitive::Cube),
            "Sphere" => Some(Primitive::Sphere),
            "Plane" => Some(Primitive::Plane),
            "Cylinder" => Some(Primitive::Cylinder),
            "Capsule" => Some(Primitive::Capsule),
            "Cone" => Some(Primitive::Cone),
            _ => None,
        };
        if let Some(p) = p {
            w.insert(id, MeshRenderer::primitive(p, Material::default()))
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
        }
        match preset {
            "Point Light" => {
                let _ = w.insert(id, PointLight::default());
            }
            "Directional Light" => {
                let _ = w.insert(id, DirectionalLight::default());
                let _ = w.insert(
                    id,
                    Transform::from_translation(pos + Vec3::new(3.0, 6.0, 3.0))
                        .looking_at(pos, Vec3::Y),
                );
            }
            "Camera" => {
                let _ = w.insert(
                    id,
                    Camera {
                        primary: false,
                        ..Camera::default()
                    },
                );
            }
            _ => {}
        }
        if let Some(p) = parent {
            let _ = w.set_parent(id, Some(p));
        }
        Ok(id)
    });
    if let Some(id) = ui.report(result, |_| String::new()) {
        core.selection = Some(id);
    }
}

fn menu_bar(root: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    egui::MenuBar::new().ui(root, |m| {
        m.menu_button("File", |m| {
            if m.button("New Scene…").clicked() {
                ui.dialog = Some(Dialog::NewScene("scenes/new.scene.ron".into()));
                m.close();
            }
            m.menu_button("Open Scene", |m| {
                let scenes: Vec<String> = core
                    .assets
                    .list()
                    .into_iter()
                    .filter(|p| p.ends_with(".scene.ron"))
                    .collect();
                for s in scenes {
                    if m.button(&s).clicked() {
                        let r = core.open_scene(&s);
                        ui.report(r, |_| format!("Opened {s}"));
                        m.close();
                    }
                }
            });
            if m.button("Save Scene    Ctrl+S").clicked() {
                let r = core.save_scene(None);
                ui.report(r, |p| format!("Saved {p}"));
                m.close();
            }
            if m.button("Save Scene As…").clicked() {
                ui.dialog = Some(Dialog::SaveAs(core.scene_path.clone()));
                m.close();
            }
            m.separator();
            if m.button("New Script…").clicked() {
                ui.dialog = Some(Dialog::NewScript("scripts/new_script.spk".into()));
                m.close();
            }
            if m.button("Export Game…").clicked() {
                ui.dialog = Some(Dialog::Export(
                    core.project_dir.join("dist").display().to_string(),
                ));
                m.close();
            }
            m.separator();
            if m.button("Quit").clicked() {
                ui.actions.push(Action::Quit);
                m.close();
            }
        });
        m.menu_button("Edit", |m| {
            let undo = core
                .history
                .undo_label()
                .map(|l| format!("Undo {l}    Ctrl+Z"))
                .unwrap_or_else(|| "Undo".into());
            if m.add_enabled(core.history.undo_len() > 0, egui::Button::new(undo))
                .clicked()
            {
                let r = core.undo();
                ui.report(r, |_| String::new());
                m.close();
            }
            let redo = core
                .history
                .redo_label()
                .map(|l| format!("Redo {l}    Ctrl+Y"))
                .unwrap_or_else(|| "Redo".into());
            if m.add_enabled(core.history.redo_len() > 0, egui::Button::new(redo))
                .clicked()
            {
                let r = core.redo();
                ui.report(r, |_| String::new());
                m.close();
            }
            m.separator();
            let sel = core.selection;
            if m.add_enabled(sel.is_some(), egui::Button::new("Duplicate    Ctrl+D"))
                .clicked()
                && let Some(id) = sel
            {
                let r = core.duplicate_entity(id);
                if let Some(c) = ui.report(r, |_| String::new()) {
                    core.selection = Some(c);
                }
                m.close();
            }
            if m.add_enabled(sel.is_some(), egui::Button::new("Delete    Del"))
                .clicked()
                && let Some(id) = sel
            {
                let r = core.delete_entity(id);
                ui.report(r, |_| String::new());
                m.close();
            }
        });
        m.menu_button("Entity", |m| {
            for preset in [
                "Empty", "Cube", "Sphere", "Plane", "Cylinder", "Capsule", "Cone",
            ] {
                if m.button(preset).clicked() {
                    create_preset(core, ui, preset);
                    m.close();
                }
            }
            m.separator();
            for preset in ["Point Light", "Directional Light", "Camera"] {
                if m.button(preset).clicked() {
                    create_preset(core, ui, preset);
                    m.close();
                }
            }
        });
        m.menu_button("View", |m| {
            m.checkbox(&mut ui.show_grid, "Grid");
            m.checkbox(&mut ui.show_colliders, "Selected collider");
            m.checkbox(&mut ui.game_camera, "Game camera while playing");
            if m.button("Frame selection    F").clicked() {
                ui.actions.push(Action::FrameSelection);
                m.close();
            }
        });
    });
}

fn toolbar(root: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    root.horizontal(|t| {
        for (mode, label, key) in [
            (GizmoMode::Translate, "Move", "W"),
            (GizmoMode::Rotate, "Rotate", "E"),
            (GizmoMode::Scale, "Scale", "R"),
        ] {
            if t.selectable_label(ui.gizmo_mode == mode, label)
                .on_hover_text(key)
                .clicked()
            {
                ui.gizmo_mode = mode;
            }
        }
        t.checkbox(&mut ui.snap, "Snap")
            .on_hover_text("Hold Ctrl while dragging to snap");
        t.separator();
        let playing = core.is_playing();
        if !playing {
            if t.button(RichText::new("Play").color(Color32::from_rgb(110, 210, 110)))
                .clicked()
            {
                let r = core.start_play();
                ui.report(r, |_| "Playing".into());
            }
        } else {
            let paused = core.play.as_ref().is_some_and(|p| p.paused);
            if t.button(if paused { "Resume" } else { "Pause" }).clicked() {
                let _ = core.set_paused(!paused);
            }
            if t.button("Step").clicked() {
                let _ = core.set_paused(true);
                let r = core.step(1, 1.0 / 60.0);
                ui.report(r, |_| String::new());
            }
            if t.button(RichText::new("Stop").color(Color32::from_rgb(230, 110, 110)))
                .clicked()
            {
                core.stop_play();
                ui.game_input = false;
                ui.status("Stopped");
            }
            if let Some(p) = &core.play {
                t.label(format!(
                    "frame {}  t={:.2}s",
                    p.sim.state.time.frame, p.sim.state.time.elapsed
                ));
            }
            if ui.game_input {
                t.label(
                    RichText::new("Game input active (Shift+Esc to release)")
                        .color(Color32::YELLOW),
                );
            }
        }
        t.with_layout(egui::Layout::right_to_left(egui::Align::Center), |t| {
            let dirty = if core.dirty { " •" } else { "" };
            t.label(format!(
                "{}{}  —  {}",
                core.scene_path, dirty, core.manifest.name
            ));
        });
    });
}

fn hierarchy_node(
    u: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    world_children: &dyn Fn(EntityId) -> Vec<EntityId>,
    labels: &dyn Fn(EntityId) -> String,
    id: EntityId,
) {
    let children = world_children(id);
    let selected = core.selection == Some(id);
    let label = labels(id);
    let mut draw_row = |u: &mut Ui| {
        let r = u
            .selectable_label(selected, label.clone())
            .interact(Sense::click_and_drag());
        if r.clicked() {
            core.selection = Some(id);
        }
        if r.double_clicked() {
            core.selection = Some(id);
            ui.actions.push(Action::FrameSelection);
        }
        r.dnd_set_drag_payload(id);
        if let Some(dragged) = r.dnd_release_payload::<EntityId>()
            && *dragged != id
        {
            let res = core.set_parent(*dragged, Some(id));
            ui.report(res, |_| String::new());
        }
        r.context_menu(|m| {
            if m.button("Duplicate").clicked() {
                let res = core.duplicate_entity(id);
                if let Some(c) = ui.report(res, |_| String::new()) {
                    core.selection = Some(c);
                }
                m.close();
            }
            if m.button("Delete").clicked() {
                let res = core.delete_entity(id);
                ui.report(res, |_| String::new());
                m.close();
            }
            if m.button("Unparent").clicked() {
                let res = core.set_parent(id, None);
                ui.report(res, |_| String::new());
                m.close();
            }
            if m.button("Create child").clicked() {
                let res = core.create_entity("Child", Some(id), None);
                if let Some(c) = ui.report(res, |_| String::new()) {
                    core.selection = Some(c);
                }
                m.close();
            }
            if m.button("Save as prefab…").clicked() {
                ui.dialog = Some(Dialog::CreatePrefab(
                    id,
                    format!("prefabs/{}.prefab.ron", sanitize(&label)),
                ));
                m.close();
            }
        });
    };
    if children.is_empty() {
        u.horizontal(|u| {
            u.add_space(18.0);
            draw_row(u);
        });
    } else {
        let cid = u.make_persistent_id(("hier", id.0));
        egui::collapsing_header::CollapsingState::load_with_default_open(u.ctx(), cid, true)
            .show_header(u, |u| draw_row(u))
            .body(|u| {
                for c in children {
                    hierarchy_node(u, core, ui, world_children, labels, c);
                }
            });
    }
}

fn sanitize(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() { "entity".into() } else { s }
}

fn hierarchy(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    u.horizontal(|u| {
        u.heading("Hierarchy");
        u.menu_button("+", |m| {
            for preset in ["Empty", "Cube", "Sphere", "Plane", "Point Light", "Camera"] {
                if m.button(preset).clicked() {
                    create_preset(core, ui, preset);
                    m.close();
                }
            }
        });
    });
    u.separator();
    // Snapshot the tree so callbacks can mutate the core.
    let world: &World = core.active_world();
    let roots = world.roots();
    let mut child_map = std::collections::HashMap::new();
    let mut labels_map = std::collections::HashMap::new();
    for id in world.entities() {
        child_map.insert(id, world.children(id));
        labels_map.insert(id, entity_label(world, id));
    }
    let children = |id: EntityId| child_map.get(&id).cloned().unwrap_or_default();
    let labels = |id: EntityId| labels_map.get(&id).cloned().unwrap_or_default();
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(u, |u| {
            for r in roots {
                hierarchy_node(u, core, ui, &children, &labels, r);
            }
            // Drop on empty space to unparent.
            let rest = u.allocate_response(
                EVec2::new(u.available_width(), 40.0f32.max(u.available_height())),
                Sense::hover(),
            );
            if let Some(dragged) = rest.dnd_release_payload::<EntityId>() {
                let res = core.set_parent(*dragged, None);
                ui.report(res, |_| String::new());
            }
        });
}

fn map_egui_key(k: egui::Key) -> Option<Key> {
    use egui::Key as E;
    match k {
        E::OpenBracket => Some(Key::LeftBracket),
        E::CloseBracket => Some(Key::RightBracket),
        E::Backtick => Some(Key::Grave),
        E::Equals | E::Plus => Some(Key::Equals),
        other => Key::from_name(other.name()),
    }
}

fn forward_game_input(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    viewport: Rect,
) {
    let Some(play) = &mut core.play else { return };
    let locked = play.sim.state.cursor_locked;
    let input = &mut play.sim.state.input;
    ctx.input(|i| {
        for e in &i.events {
            match e {
                egui::Event::Key {
                    key,
                    pressed,
                    repeat,
                    ..
                } if !repeat => {
                    if *key == egui::Key::Escape && i.modifiers.shift {
                        ui.game_input = false;
                        input.reset();
                        continue;
                    }
                    if let Some(k) = map_egui_key(*key) {
                        if *pressed {
                            input.press_key(k);
                        } else {
                            input.release_key(k);
                        }
                    }
                }
                egui::Event::PointerButton {
                    button, pressed, ..
                } => {
                    let b = match button {
                        egui::PointerButton::Primary => MouseButton::Left,
                        egui::PointerButton::Secondary => MouseButton::Right,
                        egui::PointerButton::Middle => MouseButton::Middle,
                        egui::PointerButton::Extra1 => MouseButton::Back,
                        egui::PointerButton::Extra2 => MouseButton::Forward,
                    };
                    if *pressed {
                        input.press_mouse(b);
                    } else {
                        input.release_mouse(b);
                    }
                }
                egui::Event::MouseWheel { delta, .. } => {
                    input.add_scroll(Vec2::new(delta.x, delta.y))
                }
                _ => {}
            }
        }
        for (flag, k) in [
            (i.modifiers.shift, Key::Shift),
            (i.modifiers.ctrl, Key::Control),
            (i.modifiers.alt, Key::Alt),
        ] {
            if flag {
                input.press_key(k);
            } else {
                input.release_key(k);
            }
        }
        if let Some(p) = i.pointer.latest_pos() {
            let ppp = i.pixels_per_point;
            let pos = Vec2::new((p.x - viewport.min.x) * ppp, (p.y - viewport.min.y) * ppp);
            // While the game holds the cursor, motion arrives as raw deltas.
            if locked {
                input.set_mouse_position_only(pos);
            } else {
                input.set_mouse_position(pos);
            }
        }
    });
}

fn viewport(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let avail = u.available_size().max(EVec2::splat(16.0));
    let ppp = u.ctx().pixels_per_point();
    ui.viewport_pixels = (
        (avail.x * ppp).round().max(1.0) as u32,
        (avail.y * ppp).round().max(1.0) as u32,
    );
    let response = match ui.viewport_texture {
        Some(tex) => u.add(egui::Image::new((tex, avail)).sense(Sense::click_and_drag())),
        None => u.allocate_response(avail, Sense::click_and_drag()),
    };
    let rect = response.rect;
    ui.viewport_rect = rect;
    let ctx = u.ctx().clone();
    let size = Vec2::new(rect.width(), rect.height());
    let to_local = |p: Pos2| Vec2::new(p.x - rect.min.x, p.y - rect.min.y);
    let playing = core.is_playing();

    if playing && ui.game_input {
        forward_game_input(&ctx, core, ui, rect);
        if response.clicked_elsewhere() {
            ui.game_input = false;
        }
        return;
    }
    if playing && response.clicked() {
        ui.game_input = true;
        return;
    }

    // Camera controls.
    let (dt, scroll, modifiers, secondary, middle, delta) = ctx.input(|i| {
        (
            i.stable_dt.min(0.1),
            i.smooth_scroll_delta.y,
            i.modifiers,
            i.pointer.secondary_down(),
            i.pointer.middle_down(),
            i.pointer.delta(),
        )
    });
    let cam_delta = Vec2::new(delta.x, delta.y);
    if response.hovered() && scroll != 0.0 {
        core.editor_camera.zoom(scroll / 50.0);
    }
    if response.dragged_by(egui::PointerButton::Secondary) || (secondary && response.hovered()) {
        core.editor_camera.orbit(cam_delta);
        let speed =
            core.editor_camera.distance.max(1.0) * dt * if modifiers.shift { 3.0 } else { 1.0 };
        let mut fly = Vec3::ZERO;
        ctx.input(|i| {
            if i.key_down(egui::Key::W) {
                fly.z -= 1.0;
            }
            if i.key_down(egui::Key::S) {
                fly.z += 1.0;
            }
            if i.key_down(egui::Key::A) {
                fly.x -= 1.0;
            }
            if i.key_down(egui::Key::D) {
                fly.x += 1.0;
            }
            if i.key_down(egui::Key::E) {
                fly.y += 1.0;
            }
            if i.key_down(egui::Key::Q) {
                fly.y -= 1.0;
            }
        });
        if fly != Vec3::ZERO {
            core.editor_camera.fly(fly.normalize(), speed);
        }
    } else if response.dragged_by(egui::PointerButton::Middle) || (middle && response.hovered()) {
        core.editor_camera.pan(cam_delta, rect.height());
    }

    // Gizmo (edit mode only).
    let cam = core.editor_camera.desc();
    let gizmo = if playing {
        None
    } else {
        core.selection
            .filter(|id| core.world.contains(*id))
            .map(|id| {
                let g = core.world.global_transform(id).to_transform();
                (
                    id,
                    Gizmo::new(ui.gizmo_mode, g.translation, g.rotation, &cam, size),
                )
            })
    };
    let pointer = response
        .hover_pos()
        .or_else(|| response.interact_pointer_pos());
    ui.hovered_axis = None;
    if let (Some((_, g)), Some(p)) = (&gizmo, pointer)
        && ui.drag.is_none()
    {
        ui.hovered_axis = g.hit(&cam, size, to_local(p));
    }
    let snap = ui.snap || modifiers.ctrl;
    if response.drag_started_by(egui::PointerButton::Primary)
        && let (Some((id, g)), Some(axis), Some(p)) = (gizmo, ui.hovered_axis, pointer)
    {
        let local = core
            .world
            .get::<Transform>(id)
            .map(|t| *t)
            .unwrap_or_default();
        let parent = core
            .world
            .parent(id)
            .map(|p| core.world.global_transform(p).0)
            .unwrap_or(Affine3A::IDENTITY);
        let world_m = core.world.global_transform(id).0;
        let lp = to_local(p);
        if let Some(d) = GizmoDrag::begin(
            g,
            axis,
            local,
            world_m,
            parent,
            screen_ray(&cam, lp, size),
            lp,
        ) {
            core.begin_edit("Transform");
            ui.drag = Some(d);
            ui.drag_entity = Some(id);
        }
    }
    // Abort a drag whose target changed underneath it (selection changed,
    // play started, or the pending edit was closed by undo/RPC).
    if ui.drag.is_some() && (playing || !core.is_editing() || core.selection != ui.drag_entity) {
        ui.drag = None;
        ui.drag_entity = None;
        core.end_edit();
    }
    if let (Some(d), Some(p), Some(id)) = (&ui.drag, pointer, ui.drag_entity)
        && core.world.contains(id)
    {
        let lp = to_local(p);
        let t = d.update(screen_ray(&cam, lp, size), lp, snap);
        let _ = core.world.insert(id, t);
        core.world.update_global_transforms();
    }
    if ui.drag.is_some() && !ctx.input(|i| i.pointer.primary_down()) {
        ui.drag = None;
        ui.drag_entity = None;
        core.end_edit();
    }
    if response.clicked_by(egui::PointerButton::Primary)
        && ui.hovered_axis.is_none()
        && let Some(p) = pointer
    {
        ui.actions.push(Action::Pick(to_local(p)));
    }
    if ctx.input(|i| i.pointer.primary_pressed()) && response.hovered() {
        ui.press_pos = pointer;
    }

    // Gizmo drawing.
    if let Some((_, g)) = &gizmo {
        let painter = u.painter_at(rect);
        for h in g.handles(&cam, size) {
            let [r, gg, b] = h.axis.color();
            let hot = ui.hovered_axis == Some(h.axis) || ui.drag.is_some_and(|d| d.axis == h.axis);
            let color = if hot {
                Color32::from_rgb(255, 230, 80)
            } else {
                Color32::from_rgb((r * 255.0) as u8, (gg * 255.0) as u8, (b * 255.0) as u8)
            };
            let pts: Vec<Pos2> = h
                .points
                .iter()
                .map(|p| Pos2::new(p.x + rect.min.x, p.y + rect.min.y))
                .collect();
            if pts.len() == 1 {
                painter.rect_filled(
                    Rect::from_center_size(pts[0], EVec2::splat(10.0)),
                    1.0,
                    color,
                );
                continue;
            }
            painter.add(egui::Shape::line(
                pts.clone(),
                (if hot { 3.5 } else { 2.5 }, color),
            ));
            if g.mode != GizmoMode::Rotate && pts.len() == 2 {
                let tip = pts[1];
                match g.mode {
                    GizmoMode::Translate => {
                        let dir = (pts[1] - pts[0]).normalized();
                        let side = EVec2::new(-dir.y, dir.x) * 5.0;
                        painter.add(egui::Shape::convex_polygon(
                            vec![tip + dir * 10.0, tip + side, tip - side],
                            color,
                            egui::Stroke::NONE,
                        ));
                    }
                    _ => {
                        painter.rect_filled(
                            Rect::from_center_size(tip, EVec2::splat(8.0)),
                            1.0,
                            color,
                        );
                    }
                }
            }
        }
    }

    // Keyboard shortcuts while the viewport is hovered.
    if response.hovered() && !secondary && ctx.memory(|m| m.focused().is_none()) {
        ctx.input(|i| {
            if i.key_pressed(egui::Key::W) {
                ui.gizmo_mode = GizmoMode::Translate;
            }
            if i.key_pressed(egui::Key::E) {
                ui.gizmo_mode = GizmoMode::Rotate;
            }
            if i.key_pressed(egui::Key::R) {
                ui.gizmo_mode = GizmoMode::Scale;
            }
            if i.key_pressed(egui::Key::F) {
                ui.actions.push(Action::FrameSelection);
            }
        });
    }
}

fn console(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    u.horizontal(|u| {
        egui::ComboBox::from_id_salt("log_level")
            .selected_text(format!("{:?}", ui.log_level))
            .show_ui(u, |u| {
                for l in [LogLevel::Info, LogLevel::Warn, LogLevel::Error] {
                    u.selectable_value(&mut ui.log_level, l, format!("{l:?}"));
                }
            });
        if u.button("Clear").clicked() {
            core.log.clear();
        }
        u.label(format!("{} errors", core.log.error_count()));
    });
    egui::ScrollArea::vertical()
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(u, |u| {
            for e in core.log.entries().filter(|e| e.level >= ui.log_level) {
                let color = match e.level {
                    LogLevel::Info => u.visuals().text_color(),
                    LogLevel::Warn => Color32::from_rgb(230, 190, 80),
                    LogLevel::Error => Color32::from_rgb(235, 100, 100),
                };
                u.label(
                    RichText::new(format!("[{}] {}", e.source, e.message))
                        .color(color)
                        .monospace(),
                );
            }
        });
}

fn open_script(core: &EditorCore, ui: &mut UiState, path: &str) {
    match core.assets.read_string(path) {
        Ok(text) => {
            ui.script.path = Some(path.to_string());
            ui.script.saved = text.clone();
            ui.script.text = text;
            ui.script.diagnostics.clear();
            ui.script.last_checked.clear();
            ui.bottom_tab = BottomTab::Script;
        }
        Err(e) => ui.error(e.to_string()),
    }
}

fn assets(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    u.horizontal(|u| {
        u.label("Filter");
        u.text_edit_singleline(&mut ui.asset_filter);
    });
    let files: Vec<String> = core
        .assets
        .list()
        .into_iter()
        .filter(|f| !f.starts_with(".ember/") && f.contains(ui.asset_filter.as_str()))
        .collect();
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(u, |u| {
            for f in files {
                u.horizontal(|u| {
                    u.label(&f);
                    if f.ends_with(".spk") && u.small_button("Edit").clicked() {
                        open_script(core, ui, &f);
                    }
                    if f.ends_with(".scene.ron") && u.small_button("Open").clicked() {
                        let r = core.open_scene(&f);
                        ui.report(r, |_| format!("Opened {f}"));
                    }
                    if f.ends_with(".prefab.ron") && u.small_button("Instantiate").clicked() {
                        let pos = core.editor_camera.focus;
                        let r = core.instantiate_prefab(
                            &f,
                            None,
                            Some(Transform::from_translation(pos)),
                        );
                        if let Some(id) = ui.report(r, |_| String::new()) {
                            core.selection = Some(id);
                        }
                    }
                    if (f.ends_with(".glb") || f.ends_with(".gltf"))
                        && u.small_button("Import").clicked()
                    {
                        ui.actions.push(Action::ImportModel(f.clone()));
                    }
                    if (f.ends_with(".hdr")) && u.small_button("Use as sky").clicked() {
                        let path = f.clone();
                        let r = core.edit("Set environment", move |_, s| {
                            s.environment.hdri = Some(path);
                            Ok(())
                        });
                        ui.report(r, |_| "Environment set".into());
                    }
                });
            }
        });
}

fn script_editor(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(path) = ui.script.path.clone() else {
        u.weak("Open a script from the Assets tab or File > New Script.");
        return;
    };
    let dirty = ui.script.text != ui.script.saved;
    let mut save = false;
    u.horizontal(|u| {
        u.strong(format!("{path}{}", if dirty { " •" } else { "" }));
        if u.button("Save (Ctrl+S)").clicked() {
            save = true;
        }
        if ui.script.diagnostics.is_empty() {
            u.label(RichText::new("compiles").color(Color32::from_rgb(110, 200, 110)));
        } else {
            u.label(
                RichText::new(format!("{} error(s)", ui.script.diagnostics.len()))
                    .color(Color32::from_rgb(235, 100, 100)),
            );
        }
    });
    if u.ctx()
        .input(|i| i.modifiers.command && i.key_pressed(egui::Key::S))
    {
        save = true;
    }
    // Live check as you type.
    if ui.script.text != ui.script.last_checked {
        ui.script.diagnostics = core.check_script_source(&path, &ui.script.text);
        ui.script.last_checked = ui.script.text.clone();
    }
    egui::ScrollArea::vertical()
        .id_salt("diag")
        .max_height(60.0)
        .show(u, |u| {
            for d in &ui.script.diagnostics {
                u.label(
                    RichText::new(format!("{}:{}: {}", d.line, d.col, d.message))
                        .color(Color32::from_rgb(235, 120, 120))
                        .monospace(),
                );
            }
        });
    egui::ScrollArea::vertical()
        .id_salt("code")
        .auto_shrink([false, false])
        .show(u, |u| {
            u.add(
                egui::TextEdit::multiline(&mut ui.script.text)
                    .code_editor()
                    .desired_width(f32::INFINITY)
                    .desired_rows(20),
            );
        });
    if save {
        let r = core.write_script(&path, &ui.script.text.clone(), true);
        if let Some(diags) = ui.report(r, |d| {
            if d.is_empty() {
                format!(
                    "Saved {path}{}",
                    if core.is_playing() {
                        " (hot reloaded)"
                    } else {
                        ""
                    }
                )
            } else {
                format!("Saved {path} with {} error(s)", d.len())
            }
        }) {
            ui.script.saved = ui.script.text.clone();
            ui.script.diagnostics = diags;
        }
    }
}

fn dialogs(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(dialog) = ui.dialog.clone() else {
        return;
    };
    let (title, mut text) = match &dialog {
        Dialog::NewScene(p) => ("New Scene", p.clone()),
        Dialog::SaveAs(p) => ("Save Scene As", p.clone()),
        Dialog::NewScript(p) => ("New Script", p.clone()),
        Dialog::Export(p) => ("Export Game", p.clone()),
        Dialog::CreatePrefab(_, p) => ("Save as Prefab", p.clone()),
    };
    let mut ok = false;
    let mut cancel = false;
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .show(ctx, |w| {
            w.label(match &dialog {
                Dialog::Export(_) => "Output directory",
                _ => "Project path",
            });
            let r = w.text_edit_singleline(&mut text);
            if r.lost_focus() && w.input(|i| i.key_pressed(egui::Key::Enter)) {
                ok = true;
            }
            w.horizontal(|w| {
                if w.button("OK").clicked() {
                    ok = true;
                }
                if w.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
    ui.dialog = Some(match dialog.clone() {
        Dialog::NewScene(_) => Dialog::NewScene(text.clone()),
        Dialog::SaveAs(_) => Dialog::SaveAs(text.clone()),
        Dialog::NewScript(_) => Dialog::NewScript(text.clone()),
        Dialog::Export(_) => Dialog::Export(text.clone()),
        Dialog::CreatePrefab(id, _) => Dialog::CreatePrefab(id, text.clone()),
    });
    if cancel {
        ui.dialog = None;
    }
    if !ok {
        return;
    }
    ui.dialog = None;
    match dialog {
        Dialog::NewScene(_) => {
            let r = core.new_scene(&text, "New Scene");
            ui.report(r, |_| format!("New scene {text}"));
        }
        Dialog::SaveAs(_) => {
            let r = core.save_scene(Some(&text));
            ui.report(r, |p| format!("Saved {p}"));
        }
        Dialog::NewScript(_) => {
            let template = "// New Spark script.\nexport var speed: float = 1.0\n\nfn on_start() {\n}\n\nfn on_update(dt: float) {\n}\n";
            let r = core.write_script(&text, template, false);
            if ui.report(r, |_| format!("Created {text}")).is_some() {
                open_script(core, ui, &text);
            }
        }
        Dialog::Export(_) => match ember_runtime::export::default_player_binary() {
            Some(player) => {
                let r = core.export(std::path::Path::new(&text), &player);
                ui.report(r, |rep| format!("Exported {}", rep.executable.display()));
            }
            None => ui.error("ember-player not found next to the editor; build it with `cargo build -p ember-runtime`"),
        },
        Dialog::CreatePrefab(id, _) => {
            let r = core.create_prefab(id, &text);
            ui.report(r, |p| format!("Saved prefab {p}"));
        }
    }
}

fn global_shortcuts(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    if ui.game_input {
        return;
    }
    let text_focus = ctx.memory(|m| m.focused().is_some());
    let (undo, redo, save, dup, del) = ctx.input(|i| {
        let c = i.modifiers.command;
        (
            c && !i.modifiers.shift && i.key_pressed(egui::Key::Z),
            c && (i.key_pressed(egui::Key::Y)
                || (i.modifiers.shift && i.key_pressed(egui::Key::Z))),
            c && i.key_pressed(egui::Key::S),
            c && i.key_pressed(egui::Key::D),
            !c && i.key_pressed(egui::Key::Delete),
        )
    });
    if text_focus && ui.bottom_tab == BottomTab::Script {
        return;
    }
    if undo && !text_focus {
        let r = core.undo();
        ui.report(r, |l| {
            l.as_ref().map(|l| format!("Undid {l}")).unwrap_or_default()
        });
    }
    if redo && !text_focus {
        let r = core.redo();
        ui.report(r, |l| {
            l.as_ref().map(|l| format!("Redid {l}")).unwrap_or_default()
        });
    }
    if save && !core.is_playing() {
        let r = core.save_scene(None);
        ui.report(r, |p| format!("Saved {p}"));
    }
    if let Some(id) = core.selection {
        if dup && !text_focus {
            let r = core.duplicate_entity(id);
            if let Some(c) = ui.report(r, |_| String::new()) {
                core.selection = Some(c);
            }
        }
        if del && !text_focus {
            let r = core.delete_entity(id);
            ui.report(r, |_| String::new());
        }
    }
}

/// Draws the whole editor UI for one frame.
pub fn draw(root: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let ctx = root.ctx().clone();
    egui::Panel::top("menu").show(root, |u| {
        menu_bar(u, core, ui);
        toolbar(u, core, ui);
    });
    egui::Panel::bottom("status").show(root, |u| {
        u.horizontal(|u| {
            match &ui.status {
                Some((msg, err, at)) if at.elapsed().as_secs() < 8 => {
                    let color = if *err { Color32::from_rgb(235, 100, 100) } else { u.visuals().text_color() };
                    u.label(RichText::new(msg).color(color));
                }
                _ => {
                    u.weak("RMB: orbit/fly (WASDQE) · MMB: pan · Wheel: zoom · F: frame · W/E/R: gizmo · Ctrl: snap");
                }
            }
        });
    });
    egui::Panel::left("hierarchy")
        .resizable(true)
        .default_size(230.0)
        .show(root, |u| hierarchy(u, core, ui));
    egui::Panel::right("inspector")
        .resizable(true)
        .default_size(320.0)
        .show(root, |u| {
            u.heading("Inspector");
            u.separator();
            inspector::show(u, core, &mut ui.inspector);
        });
    egui::Panel::bottom("dock")
        .resizable(true)
        .default_size(220.0)
        .show(root, |u| {
            u.horizontal(|u| {
                u.selectable_value(&mut ui.bottom_tab, BottomTab::Console, "Console");
                u.selectable_value(&mut ui.bottom_tab, BottomTab::Assets, "Assets");
                u.selectable_value(&mut ui.bottom_tab, BottomTab::Script, "Script");
            });
            u.separator();
            match ui.bottom_tab {
                BottomTab::Console => console(u, core, ui),
                BottomTab::Assets => assets(u, core, ui),
                BottomTab::Script => script_editor(u, core, ui),
            }
        });
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(root, |u| viewport(u, core, ui));
    dialogs(&ctx, core, ui);
    global_shortcuts(&ctx, core, ui);
}

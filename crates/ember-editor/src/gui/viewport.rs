//! The scene viewport: camera navigation, selection (click and box),
//! transform gizmos, scene-object icons, overlays and asset drops.
//!
//! Navigation follows the conventions people bring from other editors:
//! hold the right mouse button to look around and fly with WASD/QE (scroll
//! while flying changes speed), middle-drag to pan, Shift+middle-drag or
//! Alt+left-drag to orbit around the selection (Alt+middle and Shift+middle
//! work when the window manager takes Alt+left drag; a hint says so while
//! Alt is held; the middle button can also orbit Blender
//! style), scroll to zoom, F to frame; orthographic axis
//! views, saved views, the ruler, the placement palette and blockout
//! handles come from [`super::view_tools`], [`super::place_palette`] and
//! [`super::blockout_handles`].

use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2 as EVec2,
};
use ember_runtime::core::glam::{Affine3A, Mat4, Quat, Vec2, Vec3, Vec4};
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::lighting::AreaLight;
use ember_runtime::core::{
    AudioSource, Camera, Collider, ColliderShape, DirectionalLight, EntityId, MeshCollider,
    PointLight, SpotLight, Transform, World,
};
use ember_runtime::renderer::{CameraDesc, DebugLine};

use super::commands::{self, Command};
use super::level_tools;
use super::state::{Action, Marquee, UiState};
use super::theme::{self, PALETTE};
use super::ui_preview;
use super::ui_tools;
use super::view_tools::{self, NavMode, ViewCmd};
use super::widgets;
use super::{blockout_handles, icons, modal_transform, place_palette, play_follow};
use crate::camera::{AxisView, screen_ray, world_to_screen};
use crate::core::EditorCore;
use crate::gizmo::{Axis, Gizmo, GizmoBounds, GizmoDrag, GizmoMode, GizmoSpace, Snap};

/// The engine key of an egui key (`None` for keys the engine lacks).
pub(super) fn map_egui_key(k: egui::Key) -> Option<Key> {
    use egui::Key as E;
    match k {
        E::OpenBracket => Some(Key::LeftBracket),
        E::CloseBracket => Some(Key::RightBracket),
        E::Backtick => Some(Key::Grave),
        E::Equals | E::Plus => Some(Key::Equals),
        other => Key::from_name(other.name()),
    }
}

/// The scene view's hint while an asset is dragged over it: a material
/// goes onto the part under the cursor (Shift: the whole mesh); a model or
/// prefab says when Align to surface normal (`align`) will tilt it.
pub fn drop_badge(path: &str, whole: bool, align: bool) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let material = path
        .to_lowercase()
        .ends_with(ember_runtime::core::lookdev::MATERIAL_EXTENSION);
    match (material, whole) {
        (true, false) => format!(
            "{}  Drop {name} on the part under the cursor (Shift: whole mesh)",
            icons::DOWNLOAD_SIMPLE
        ),
        (true, true) => format!("{}  Drop {name} on the whole mesh", icons::DOWNLOAD_SIMPLE),
        _ => {
            let lower = path.to_lowercase();
            let placed = [".prefab.ron", ".glb", ".gltf"]
                .iter()
                .any(|e| lower.ends_with(e));
            if placed && align {
                format!(
                    "{}  Drop to place {name}, tilted with the surface (Align to surface normal)",
                    icons::DOWNLOAD_SIMPLE
                )
            } else {
                format!("{}  Drop to place {name}", icons::DOWNLOAD_SIMPLE)
            }
        }
    }
}

/// Hands keyboard and mouse to the running game. The cursor position is
/// forgotten first: the pointer has moved while the editor had input, and
/// counting that jump as motion would kick mouse-look cameras.
pub fn capture_game_input(core: &mut EditorCore, ui: &mut UiState) {
    ui.game_input = true;
    if let Some(play) = &mut core.play {
        play.sim.state.input.forget_mouse_position();
    }
}

/// Takes keyboard and mouse back from the game: held keys and buttons are
/// released (so the game does not see them stuck) and the cursor position
/// is forgotten, like [`capture_game_input`].
pub fn release_game_input(core: &mut EditorCore, ui: &mut UiState) {
    ui.game_input = false;
    ui.capture_click = false;
    if let Some(play) = &mut core.play {
        play.sim.state.input.reset();
    }
}

fn forward_game_input(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    viewport: Rect,
) {
    let Some(play) = &mut core.play else { return };
    let mut capture_click = ui.capture_click;
    let screen = play.sim.state.screen_size;
    let locked = play.sim.state.cursor_locked;
    let input = &mut play.sim.state.input;
    let mut release = false;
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
                        release = true;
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
                    // The release of the click that captured the input.
                    if capture_click && *button == egui::PointerButton::Primary {
                        capture_click = false;
                        if !*pressed {
                            continue;
                        }
                    }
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
                egui::Event::Text(text) => input.push_text(text),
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
            let pos = game_pointer(p, viewport, screen);
            if locked {
                input.set_mouse_position_only(pos);
            } else {
                input.set_mouse_position(pos);
            }
        } else {
            // The pointer left the window: re-entering elsewhere is not motion.
            input.forget_mouse_position();
        }
    });
    ui.capture_click = capture_click;
    if release {
        release_game_input(core, ui);
    }
}

/// Is the pointer over one of the running game's interactive UI widgets
/// (with a free cursor: a locked one never clicks the UI)?
fn game_widget_under_pointer(ctx: &egui::Context, core: &EditorCore, viewport: Rect) -> bool {
    let Some(play) = &core.play else {
        return false;
    };
    if play.sim.state.cursor_locked {
        return false;
    }
    let Some(p) = ctx.input(|i| i.pointer.latest_pos()) else {
        return false;
    };
    let pos = game_pointer(p, viewport, play.sim.state.screen_size);
    play.sim
        .state
        .ui_system
        .takes_click_at(&play.sim.state.world, pos)
}

/// The game's mouse position (logical game pixels, like `ui.screen_size()`
/// and the HUD) of the pointer at `p` over the view `viewport`.
/// The game view's image spans `viewport` and shows a `screen`-sized game
/// (a fixed resolution shown smaller, or the view's own logical size).
fn game_pointer(p: Pos2, viewport: Rect, screen: Vec2) -> Vec2 {
    let w = viewport.width().max(1.0);
    let h = viewport.height().max(1.0);
    Vec2::new(
        (p.x - viewport.min.x) * screen.x / w,
        (p.y - viewport.min.y) * screen.y / h,
    )
}

/// Whether a primary press this frame lands on the game view itself. Hover
/// already excludes popups and windows drawn on top, so a click on the View
/// menu above the viewport never captures input.
fn captures_on_press(ctx: &egui::Context, response: &egui::Response) -> bool {
    response.hovered() && ctx.input(|i| i.pointer.primary_pressed())
}

/// Whether the current primary press must be ignored by the scene view: it
/// began over something drawn above the view (a popup menu, a window), or
/// it was the click that dismissed an open popup. Without this a click on
/// the View menu's items, or the click closing it, also picked or
/// box-selected whatever was under the cursor. The verdict is taken when
/// the button goes down and holds until the next press (the click itself
/// is reported on release, when the popup has already closed).
fn press_swallowed(ctx: &egui::Context, response: &egui::Response) -> bool {
    let id = response.id.with("press_swallowed");
    let (pressed, origin) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.press_origin()));
    if pressed {
        let covered = origin.is_some_and(|p| ctx.layer_id_at(p) != Some(response.layer_id));
        let swallowed = covered || egui::Popup::is_any_open(ctx);
        ctx.data_mut(|d| d.insert_temp(id, swallowed));
        return swallowed;
    }
    ctx.data(|d| d.get_temp(id)).unwrap_or(false)
}

/// Menu label of a render mode.
pub fn debug_view_label(v: ember_runtime::renderer::DebugView) -> &'static str {
    use ember_runtime::renderer::DebugView as D;
    match v {
        D::Lit => "Lit",
        D::Unlit => "Unlit (base color)",
        D::LightingOnly => "Lighting only",
        D::IndirectLighting => "Indirect lighting (GI)",
        D::Reflections => "Reflections",
        D::Normals => "Normals",
        D::Roughness => "Roughness",
        D::Metallic => "Metallic",
        D::AmbientOcclusion => "Ambient occlusion",
        D::Wireframe => "Wireframe",
        D::Overdraw => "Overdraw",
        D::LightComplexity => "Light complexity",
        D::LightmapDensity => "Lightmap density",
        D::FalseColor => "False colour (exposure)",
    }
}

/// Scene objects that have no mesh but need a clickable icon.
fn icon_entities(world: &World) -> Vec<(EntityId, &'static str, Color32)> {
    let mut out = Vec::new();
    for id in world.entities() {
        let icon = if world.has::<Camera>(id) {
            (icons::VIDEO_CAMERA, Color32::from_rgb(0x8f, 0xb8, 0xf0))
        } else if world.has::<DirectionalLight>(id) {
            (icons::SUN, Color32::from_rgb(0xf0, 0xcf, 0x6a))
        } else if world.has::<PointLight>(id) {
            (icons::LIGHTBULB, Color32::from_rgb(0xf0, 0xcf, 0x6a))
        } else if world.has::<SpotLight>(id) {
            (icons::FLASHLIGHT, Color32::from_rgb(0xf0, 0xcf, 0x6a))
        } else if world.has::<AreaLight>(id) {
            (icons::SQUARE, Color32::from_rgb(0xf0, 0xcf, 0x6a))
        } else if world.has::<AudioSource>(id) {
            (icons::SPEAKER_HIGH, Color32::from_rgb(0xc9, 0x9c, 0xe8))
        } else {
            continue;
        };
        out.push((id, icon.0, icon.1));
    }
    out
}

/// Draws the viewport tab. `texture` is the rendered scene.
/// The scene as the viewport draws it: the sequence preview's copy while a
/// sequence previews at the playhead, the running game's world in play mode,
/// the edited scene otherwise. The gizmo, the selection's outline and its
/// dimensions sit on (and drags start from) the poses in it.
pub fn shown_world(core: &EditorCore) -> &World {
    core.sequence_preview()
        .map_or_else(|| core.active_world(), |p| p.world())
}

pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    // The toolbars get a strip of their own so they never cover the image or the game UI
    // previewed in it (see `ui_preview`).
    let area = u.available_rect_before_wrap();
    let area = Rect::from_min_size(area.min, area.size().max(EVec2::splat(16.0)));
    // Through the game camera the strip is the game view's own (its size
    // menu, see `game_toolbar`); otherwise the scene tools.
    let (bar, image) = ui_preview::split_toolbar(area, true);
    // The placement strip has a band of its own below the image.
    let band_h = place_palette::strip_height(
        ui.view_tools.palette_open,
        core.is_playing(),
        ui.view_tools.strip_fit,
    )
    .min((image.height() - 16.0).max(0.0));
    let band = Rect::from_min_max(egui::pos2(image.min.x, image.max.y - band_h), image.max);
    let image = Rect::from_min_max(image.min, egui::pos2(image.max.x, image.max.y - band_h));
    ui.view_tools.place_band = (band_h > 0.0).then_some(band);
    u.painter()
        .rect_filled(bar, CornerRadius::ZERO, PALETTE.bg_panel);
    if band_h > 0.0 {
        u.painter()
            .rect_filled(band, CornerRadius::ZERO, PALETTE.bg_panel);
    }
    let image = Rect::from_min_size(image.min, image.size().max(EVec2::splat(16.0)));
    // The game view's size (see `core::game_resolution`): the game gets it
    // from its first frame on, and through the game camera the image is
    // letterboxed to it.
    let fit = core.game_resolution.fit(
        Vec2::new(image.width(), image.height()),
        u.ctx().pixels_per_point(),
        ui.game_scale,
    );
    core.game_screen = Some((fit.screen, fit.scale_factor));
    let image = if play_follow::through_game_camera(core, ui) {
        let shown = Rect::from_min_size(
            image.min + EVec2::new(fit.offset.x, fit.offset.y),
            EVec2::new(fit.size.x, fit.size.y),
        );
        if shown != image {
            u.painter()
                .rect_filled(image, CornerRadius::ZERO, Color32::BLACK);
        }
        shown
    } else {
        image
    };
    // The quad layout: the active pane is the scene view below, the others
    // show their own cameras (the game camera fills the view alone).
    let response = if core.view_panes().quad && !play_follow::through_game_camera(core, ui) {
        super::quad_view::show(u, core, ui, image)
    } else {
        ui.quad.shown = false;
        match ui.viewport_texture.filter(|_| !ui.renderer_starting) {
            Some(tex) => u.put(
                image,
                egui::Image::new((tex, image.size())).sense(Sense::click_and_drag()),
            ),
            None => u.allocate_rect(image, Sense::click_and_drag()),
        }
    };
    let rect = response.rect;
    let ppp = u.ctx().pixels_per_point();
    ui.viewport_pixels = (
        (rect.width() * ppp).round().max(1.0) as u32,
        (rect.height() * ppp).round().max(1.0) as u32,
    );
    ui.viewport_rect = rect;
    let ctx = u.ctx().clone();
    let size = Vec2::new(rect.width(), rect.height());
    let to_local = |p: Pos2| Vec2::new(p.x - rect.min.x, p.y - rect.min.y);
    let playing = core.is_playing();
    super::mesh_edit_ui::settle(core, ui);
    let painter = u.painter_at(rect);
    if ember_runtime::renderer::DebugView::ALL.get(usize::from(ui.view.debug_view))
        == Some(&ember_runtime::renderer::DebugView::FalseColor)
    {
        false_colour_legend(&painter, rect);
    }
    loading_overlay(u, &painter, rect, ui.renderer_starting, &ui.model_loads);
    ui.viewport_hover = response.hover_pos();
    // A press that began on a popup or closed one is not the scene's.
    let press_ok = !press_swallowed(&ctx, &response);

    // ---- Navmesh overlay: the renderer draws its lines and fill (depth-tested) from the
    // cache refreshed here once per frame, also while the game has the input (a mesh
    // baked or carved at run time shows as it changes).
    if super::nav_tools::overlay_visible(core, ui) {
        super::nav_tools::refresh(core, &mut ui.nav_tools, std::time::Instant::now());
    }

    // Play-mode frame and input capture.
    if playing {
        let color = if ui.game_input {
            PALETTE.success
        } else {
            PALETTE.accent
        };
        painter.rect_stroke(
            rect.shrink(1.0),
            CornerRadius::ZERO,
            Stroke::new(2.0, color),
            egui::StrokeKind::Inside,
        );
    }
    if playing && ui.game_input {
        // The click that gave the game the input (in the view, or on the
        // Play button) is not a click elsewhere.
        let handing_over = ui.capture_click;
        forward_game_input(&ctx, core, ui, rect);
        if response.clicked_elsewhere() && !handing_over {
            release_game_input(core, ui);
        }
        badge(
            &painter,
            rect,
            ui.view.stats,
            &format!(
                "{}  Game has input — Shift+Esc to release",
                icons::GAME_CONTROLLER
            ),
            PALETTE.success,
        );
        overlays(u, core, ui, rect, bar);
        return;
    }
    if play_follow::game_owns_view(core, ui) && press_ok && captures_on_press(&ctx, &response) {
        // The press that hands input over only does that, like clicking
        // into a game window in Unity or Godot: neither the press nor its
        // release reaches the game (no shot fired) and nothing is picked in
        // the scene. A press on one of the game's buttons (a title screen's
        // Play) is the exception: it is meant for the button, so it hands
        // the input over and presses it in one click.
        let on_widget = game_widget_under_pointer(&ctx, core, rect);
        capture_game_input(core, ui);
        if on_widget {
            // Pressed on a game button, but never quits the game from here.
            ui.handover_click.pressed(ctx.input(|i| i.time));
            forward_game_input(&ctx, core, ui, rect);
        } else {
            ui.capture_click = true;
        }
        overlays(u, core, ui, rect, bar);
        return;
    }

    // ---- Camera navigation.
    let (dt, scroll, modifiers, delta, secondary, middle, primary) = ctx.input(|i| {
        (
            i.stable_dt.min(0.1),
            i.smooth_scroll_delta.y,
            i.modifiers,
            i.pointer.delta(),
            i.pointer.secondary_down(),
            i.pointer.middle_down(),
            i.pointer.primary_down(),
        )
    });
    let d = Vec2::new(delta.x, delta.y);
    // A modal grab owns the mouse (its right click cancels, not flies).
    let navigating_here = (response.dragged() || response.hovered())
        && ui.view_tools.modal.is_none()
        && !ui.view_tools.modal_release;
    // Alt+drag on a gizmo handle duplicates the selection and drags the
    // copies (Unreal) instead of orbiting: decided at the press, from the
    // handle under the cursor. That is the one lit last frame, with or
    // without the modifiers then: they often arrive in the same frame as
    // the press (Kenji's Ctrl+Alt+drag orbited although the arrow was lit).
    if ctx.input(|i| i.pointer.primary_pressed()) && response.hovered() {
        ui.view_tools.alt_duplicate = view_tools::alt_duplicate_press(
            true,
            modifiers,
            ui.prefs.orbit_modifier.effective(),
            ui.gizmo_mode,
            ui.view_tools.alt_handle.or(ui.hovered_axis),
        );
    }
    let nav = if navigating_here {
        view_tools::nav_mode(
            ui.prefs.middle_drag,
            view_tools::NavInput {
                primary,
                secondary,
                middle,
                alt: modifiers.alt,
                shift: modifiers.shift,
                ctrl: modifiers.command,
                orbit: ui.prefs.orbit_modifier.held(modifiers)
                    && ui.view_tools.alt_duplicate.is_none(),
            },
            core.editor_camera.ortho,
        )
    } else {
        NavMode::None
    };
    let flying = nav == NavMode::Fly;
    if nav != NavMode::Orbit {
        ui.view_tools.orbit_pivot = None;
    }
    // Alt held without a drag: the window manager may be about to take
    // Alt+left drag; name the bindings that always work.
    if modifiers.alt
        && nav == NavMode::None
        && response.hovered()
        && !(primary || secondary || middle)
    {
        if ui.view_tools.alt_handle.is_some() {
            let gesture = ui.prefs.orbit_modifier.effective();
            let text = if gesture.held_exactly(modifiers) {
                format!(
                    "{}+drag duplicates the selection and moves the copies",
                    gesture.label()
                )
            } else {
                // Alt alone where the window manager takes Alt+drag.
                format!(
                    "{}+drag a handle to duplicate (the window manager takes Alt+drag here)",
                    gesture.label()
                )
            };
            badge(u.painter(), rect, ui.view.stats, &text, PALETTE.accent);
        } else if ui.prefs.orbit_modifier.held(modifiers) {
            badge(
                u.painter(),
                rect,
                ui.view.stats,
                &ui.prefs.orbit_modifier.hint(),
                PALETTE.accent,
            );
        }
    }
    match nav {
        NavMode::Fly => {
            core.editor_camera
                .look(d, ui.prefs.look_sensitivity, ui.prefs.invert_y);
            if scroll != 0.0 {
                let f = if scroll > 0.0 { 1.15 } else { 1.0 / 1.15 };
                ui.prefs.camera_speed = (ui.prefs.camera_speed * f).clamp(0.05, 50.0);
                ui.prefs_dirty = true;
            }
            let mut fly = Vec3::ZERO;
            ctx.input(|i| {
                for (k, v) in [
                    (egui::Key::W, Vec3::NEG_Z),
                    (egui::Key::S, Vec3::Z),
                    (egui::Key::A, Vec3::NEG_X),
                    (egui::Key::D, Vec3::X),
                    (egui::Key::E, Vec3::Y),
                    (egui::Key::Q, Vec3::NEG_Y),
                ] {
                    if i.key_down(k) {
                        fly += v;
                    }
                }
            });
            if fly != Vec3::ZERO {
                let speed = view_tools::fly_speed(
                    ui.prefs.camera_speed,
                    core.editor_camera.distance,
                    modifiers.shift,
                ) * dt;
                core.editor_camera.fly(fly.normalize(), speed);
            }
            u.ctx().request_repaint();
        }
        NavMode::Orbit => {
            // The pivot is chosen when the orbit starts and kept for the drag.
            let pivot = *ui.view_tools.orbit_pivot.get_or_insert_with(|| {
                view_tools::orbit_pivot(
                    &core.editor_camera,
                    ui.view_tools.selection_bounds,
                    ui.prefs.orbit_selection,
                    size,
                )
            });
            core.editor_camera.orbit_around(pivot, d);
        }
        NavMode::Zoom => core.editor_camera.zoom(-d.y / 40.0),
        NavMode::Pan => core.editor_camera.pan(d, rect.height()),
        NavMode::None => {
            if response.hovered() && scroll != 0.0 {
                core.editor_camera.zoom(scroll / 50.0);
            }
        }
    }
    if flying {
        badge(
            &painter,
            rect,
            ui.view.stats,
            &format!(
                "{}  Fly: WASD · Q/E down/up · Shift fast · scroll speed ×{:.2}",
                icons::MOUSE,
                ui.prefs.camera_speed
            ),
            PALETTE.text_dim,
        );
    }

    let cam = core.editor_camera.desc();

    // ---- Game UI laid out for this view (edit mode): handles and click picking. The
    // preview's layout is reused while it fits (see `ui_tools::ViewLayout`).
    let ui_map = ui_tools::ViewMap::new(rect, ui.viewport_pixels, ui.game_scale);
    ui.ui_tools.map = Some(ui_map);
    if playing && ui.ui_tools.drag.is_some() {
        ui.ui_tools.finish_drag(core);
    }
    let mut ui_view = (!playing && ui_tools::layout_needed(core))
        .then(|| ui.ui_tools.take_view(core, ui_map, &cam));

    // ---- Gizmo (edit mode only). UI elements get rect handles instead.
    // Folders only organise the hierarchy (as in Unreal's outliner): no
    // gizmo, nothing to move.
    let roots = if playing {
        Vec::new()
    } else {
        let world = &core.world;
        core.selection
            .roots(world)
            .into_iter()
            .filter(|r| !world.is_folder(*r))
            .collect()
    };
    let primary_id = core
        .selection
        .primary()
        .filter(|id| !core.world.is_folder(*id))
        .filter(|id| roots.contains(id) || core.selection.len() == 1)
        // A folder clicked last: the gizmo sits on the other objects.
        .or_else(|| {
            core.selection
                .primary()
                .filter(|p| core.world.is_folder(*p))
                .and(roots.last().copied())
        });
    // Mesh edit mode has a gizmo of its own over the selected elements.
    let gizmo = if playing || ui.mesh.session.is_some() {
        None
    } else {
        primary_id
            .filter(|id| core.world.contains(*id) && !ui_tools::is_ui_element(&core.world, *id))
            .map(|id| {
                // Where the viewport shows it: the sequence preview's pose.
                let g = shown_world(core).global_transform(id).to_transform();
                (
                    id,
                    Gizmo::with_space(
                        ui.gizmo_mode,
                        // Lights turn in local space so the pitch ring
                        // changes elevation alone.
                        super::inspector_lights::effective_gizmo_space(
                            core.active_world(),
                            id,
                            ui.gizmo_mode,
                            ui.gizmo_space,
                        ),
                        g.translation,
                        g.rotation,
                        &cam,
                        size,
                    )
                    .with_handle_scale(ui.prefs.handle_scale)
                    .with_bounds(ui.primary_bounds.map(|(min, max)| GizmoBounds {
                        min,
                        max,
                        scale: g.scale,
                    })),
                )
            })
    };
    let pointer = response
        .hover_pos()
        .or_else(|| response.interact_pointer_pos());
    // ---- Level-design tools that take the left button over: blockout
    // handles, the ruler, placement from the palette.
    // Snapping is a preference (on by default); Ctrl inverts it while held.
    // Ctrl inverts snapping, except while it is part of a Ctrl+Alt
    // duplicate drag (where the window manager takes Alt+drag).
    let ctrl_in_gesture = ui.view_tools.alt_duplicate.is_some()
        && ui.prefs.orbit_modifier.effective() == view_tools::OrbitModifier::CtrlAlt;
    let snapping = ui.prefs.snap != (modifiers.command && !ctrl_in_gesture);
    let tool_snap = snapping.then_some(ui.prefs.snap_translate);
    // Held keys (V vertex snap, S surface drop) follow the keyboard scope
    // like the scene shortcuts: not while typing or another panel has it.
    let scene_keys =
        ctx.memory(|m| m.focused().is_none()) && super::focus::scene_keys_active(&ctx, ui);
    super::scatter_tool::settle(core, ui);
    super::paint_tool::settle(core, ui);
    let tool_busy = if modal_transform::input(&ctx, core, ui, &painter, &cam, size, rect, pointer)
        || modal_transform::owns_pointer(&ctx, ui)
        || (!playing && view_tools::cancel_tools(&ctx, ui))
    {
        true
    } else if ui.view_tools.handle_drag.is_some() {
        blockout_handles::input(
            core, ui, &response, &cam, size, to_local, pointer, tool_snap,
        )
    } else if ui.spline.drag.is_some() {
        super::spline_edit::input(core, ui, &response, &cam, size, to_local, pointer)
    } else if ui.mesh.session.is_some() {
        // Editing a mesh: clicks, boxes and handles pick and move its
        // elements; navigation keeps working.
        playing
            || modifiers.alt
            || nav != NavMode::None
            || super::mesh_edit_ui::input(
                core, ui, &response, &cam, size, rect, pointer, modifiers, press_ok,
            )
    } else if ui.draw.shape.is_some() {
        // Drawing a shape: the left button draws, navigation still works.
        playing
            || modifiers.alt
            || nav != NavMode::None
            || super::draw_tool::input(core, ui, &response, &cam, size, rect, pointer, tool_snap)
    } else if playing || modifiers.alt || nav != NavMode::None || ui.drag.is_some() {
        false
    } else if ui.view_tools.ruler_on {
        let vertex = scene_keys && ctx.input(|i| i.key_down(egui::Key::V));
        let press = ctx.input(|i| i.pointer.press_origin());
        view_tools::ruler_input(
            core, ui, &response, &cam, size, to_local, press, vertex, tool_snap,
        )
    } else if ui.view_tools.paint.on
        && super::paint_tool::input(
            core, ui, &response, &cam, size, to_local, pointer, modifiers,
        )
    {
        true
    } else if ui.view_tools.scatter.on {
        super::scatter_tool::input(
            core,
            ui,
            &response,
            &cam,
            size,
            to_local,
            pointer,
            modifiers.shift,
        )
    } else if ui.view_tools.placing.is_some() {
        place_palette::input(core, ui, &response, &cam, size, to_local)
    } else if level_tools::vertex_snap_owns_pointer(
        scene_keys && !modifiers.command && ctx.input(|i| i.key_down(egui::Key::V)),
        ui.gizmo_mode,
    ) {
        // Held V: a press anywhere on the selection (a blockout piece's
        // handles included) grabs the vertex under the cursor instead.
        false
    } else {
        // Path points and patrol waypoints of the selection, then the
        // blockout handles.
        super::spline_edit::input(core, ui, &response, &cam, size, to_local, pointer)
            || blockout_handles::input(
                core, ui, &response, &cam, size, to_local, pointer, tool_snap,
            )
    };
    ui.hovered_axis = None;
    // With Alt the handles still highlight where an Alt+drag duplicates.
    let alt_dup_mode = !playing && view_tools::alt_duplicates(ui.gizmo_mode);
    let dup_gesture = ui.prefs.orbit_modifier.effective();
    if let (Some((_, g)), Some(p)) = (&gizmo, pointer)
        && ui.drag.is_none()
        && ui.marquee.is_none()
        && (!modifiers.alt
            || (alt_dup_mode
                && (!modifiers.command || dup_gesture.held_exactly(modifiers))
                && nav == NavMode::None))
        && !tool_busy
    {
        ui.hovered_axis = g.hit(&cam, size, to_local(p));
    }
    ui.view_tools.alt_handle = ui.hovered_axis.filter(|_| modifiers.alt);
    // Remember the handle under the cursor at the moment the button went
    // down: by the time egui reports a drag the cursor has moved a few
    // pixels and may already be off a thin axis line.
    let (press_origin, pressed_now) =
        ctx.input(|i| (i.pointer.press_origin(), i.pointer.primary_pressed()));
    let ui_busy = match &ui_view {
        Some(v) if ui.drag.is_none() && ui.marquee.is_none() => {
            let input = ui_tools::ViewInput {
                response: &response,
                pointer,
                press_origin,
                modifiers,
                primary_down: primary,
                snap: snapping,
                press_ok,
            };
            ui_tools::viewport_tools(&painter, core, ui, &v.layout, &ui_map, &input)
        }
        _ => false,
    };
    if ui_busy {
        ui.hovered_axis = None;
    }
    if pressed_now && press_ok && response.hovered() {
        ui.press_axis = ui.hovered_axis;
        ui.view_tools.press_pos = press_origin.or(pointer);
        // Clicking the scene takes keyboard focus away from text fields and
        // the code editor, so shortcuts and fly keys reach the viewport.
        if let Some(f) = ctx.memory(|m| m.focused()) {
            ctx.memory_mut(|m| m.surrender_focus(f));
        }
    }
    let snap = snapping;
    let snap_cfg = Snap {
        translate: ui.prefs.snap_translate,
        rotate_degrees: ui.prefs.snap_rotate,
        scale: ui.prefs.snap_scale,
    };
    // Hold V: vertex snapping (see `level_tools`). A press anywhere then
    // drags the selection by the vertex the hover marker shows.
    let vertex_key = !modifiers.command
        && scene_keys
        && !ui.view_tools.ruler_on
        && ctx.input(|i| i.key_down(egui::Key::V));
    // Hold S during a move: drop onto the surface under the cursor even
    // with surface snapping off.
    ui.level.surface_hold =
        !modifiers.command && scene_keys && ctx.input(|i| i.key_down(egui::Key::S));
    let vertex_grab = level_tools::starts_vertex_drag(vertex_key, ui.gizmo_mode, gizmo.is_some());
    let alt_duplicate = ui.view_tools.alt_duplicate;
    let grab_axis = if vertex_grab {
        Some(Axis::Center)
    } else if alt_duplicate.is_some() {
        alt_duplicate
    } else {
        ui.press_axis.or(ui.hovered_axis)
    };
    // egui reports no drag at all for a press on a handle followed by a
    // move and the release in one frame (a quick flick on a touchpad).
    let flick = ui.press_axis.is_some() && ui.drag.is_none() && flicked(&ctx, ui, pointer);
    if press_ok
        && (response.drag_started_by(egui::PointerButton::Primary) || flick)
        && (!modifiers.alt || alt_duplicate.is_some())
        && !tool_busy
        && let (Some((pid, g)), Some(axis), Some(p)) = (
            gizmo,
            grab_axis,
            // A flick can press, move and release between two frames: the
            // drag then starts after the release, from where it was pressed.
            press_origin.or(ui.view_tools.press_pos).or(pointer),
        )
    {
        let lp = to_local(p);
        let ray = screen_ray(&cam, lp, size);
        let mut drags = Vec::new();
        // The primary first: its drag drives everyone else.
        let mut ids = vec![pid];
        ids.extend(roots.iter().copied().filter(|&r| r != pid));
        let mut g = g;
        // Shift+drag a face with the resize tool extrudes a new box out of
        // it (Hammer / ProBuilder style); the drag sizes the new box.
        if modifiers.shift
            && ui.gizmo_mode == GizmoMode::Resize
            && let Axis::Face(f) = axis
            && let Some((copy, bounds)) = super::brush_tools::begin_extrude(core, ui, pid, f)
        {
            ids = vec![copy];
            g = g.with_bounds(Some(bounds));
        }
        // Shift+drag (move tool) and Alt+drag (move, rotate, scale) on a
        // handle duplicate the selection and drag the copies, like Alt-drag
        // in Unreal or Ctrl-drag in Blender.
        if (modifiers.shift && ui.gizmo_mode == GizmoMode::Translate) || alt_duplicate.is_some() {
            match core.duplicate_entities(&ids) {
                Ok(copies) => {
                    core.selection.set_many(copies.iter().rev().copied());
                    ids = copies;
                    ui.status(format!(
                        "Duplicated {} — drag to place",
                        if ids.len() == 1 {
                            "1 object".to_string()
                        } else {
                            format!("{} objects", ids.len())
                        }
                    ));
                }
                Err(e) => ui.error(e.to_string()),
            }
        }
        for id in ids {
            // A drag starts from the pose on screen (the previewed one while a
            // sequence previews), so the object moves on from under the mouse.
            let shown = shown_world(core);
            let local = shown.get::<Transform>(id).map(|t| *t).unwrap_or_default();
            let parent = shown
                .parent(id)
                .map(|p| shown.global_transform(p).0)
                .unwrap_or(Affine3A::IDENTITY);
            let world_m = shown.global_transform(id).0;
            if let Some(dr) = GizmoDrag::begin(g, axis, local, world_m, parent, ray, lp) {
                drags.push((dr.with_snap(snap_cfg).with_screen_axis(&cam, size), id));
            }
        }
        if !drags.is_empty() {
            let label = match ui.gizmo_mode {
                GizmoMode::Translate => "Move",
                GizmoMode::Rotate => "Rotate",
                GizmoMode::Scale => "Scale",
                GizmoMode::Resize => "Resize",
            };
            core.begin_edit(label);
            ui.view_tools.drag_snap = snap;
            let dragged: Vec<EntityId> = drags.iter().map(|(_, id)| *id).collect();
            if vertex_grab {
                level_tools::begin_vertex_drag(core, ui, &dragged, &cam, size, lp);
            } else {
                level_tools::begin_drag(core, ui, &dragged);
            }
            ui.drag = Some(drags);
        }
    }
    if ui.drag.is_some() && (playing || !core.is_editing()) {
        ui.drag = None;
        level_tools::end_drag(ui);
        core.end_edit();
    }
    level_tools::hover_marker(core, ui, &cam, size, pointer.map(to_local), vertex_key);
    // On the release frame modifiers (Ctrl for snapping) may already be up:
    // the snapping of the last frame the button was down applies. The
    // release position still counts, so a quick flick moves the object.
    let snap = if primary {
        ui.view_tools.drag_snap = snap;
        snap
    } else {
        ui.view_tools.drag_snap
    };
    if let (Some(drags), Some(p)) = (ui.drag.clone(), pointer) {
        let lp = to_local(p);
        let ray = screen_ray(&cam, lp, size);
        if let Some((first, pid)) = drags.first()
            && core.world.contains(*pid)
        {
            // Vertex and surface snapping override the gizmo's own motion.
            let new_primary =
                level_tools::drag_override(core, ui, &drags, ray, lp, &cam, size, vertex_key, snap)
                    .unwrap_or_else(|| first.update(ray, lp, snap));
            let start_world = Transform::from_affine(&first.start_world);
            // World-space change of the primary, applied to the others.
            let new_world = Transform::from_affine(&(first.parent_world * new_primary.to_affine()));
            let dpos = new_world.translation - start_world.translation;
            let drot = (new_world.rotation * start_world.rotation.inverse()).normalize();
            let dscale = new_primary.scale / first.start_local.scale.max(Vec3::splat(1e-6));
            let _ = core.world.insert(*pid, new_primary);
            for (dr, id) in drags.iter().skip(1) {
                if !core.world.contains(*id) {
                    continue;
                }
                let mut t = dr.start_local;
                match ui.gizmo_mode {
                    GizmoMode::Translate => {
                        // The group moves rigidly (a surface-aligned move
                        // also turns it around the primary).
                        let w = Transform::from_affine(&dr.start_world);
                        let (target, _) = crate::snapping::rigid_follow(
                            w.translation,
                            w.rotation,
                            start_world.translation,
                            new_world.translation,
                            drot,
                        );
                        t.translation = dr.parent_world.inverse().transform_point3(target);
                        let parent_rot =
                            crate::core::orientation(&core.world, core.world.parent(*id));
                        t.rotation = crate::snapping::turned_local_rotation(
                            dr.start_local.rotation,
                            parent_rot,
                            drot,
                        );
                    }
                    GizmoMode::Rotate => {
                        let w = Transform::from_affine(&dr.start_world);
                        let parent_rot = Transform::from_affine(&dr.parent_world).rotation;
                        t.rotation = (parent_rot.inverse() * drot * w.rotation).normalize();
                    }
                    GizmoMode::Scale => {
                        t.scale = dr.start_local.scale * dscale;
                    }
                    // Resize edits only the primary (its own bounds).
                    GizmoMode::Resize => continue,
                }
                if t.translation.is_finite() && t.rotation.is_finite() && t.scale.is_finite() {
                    let _ = core.world.insert(*id, t);
                }
            }
            core.world.update_global_transforms();
            // Readout next to the cursor.
            let text = match ui.gizmo_mode {
                GizmoMode::Translate => format!("Δ {:.2}, {:.2}, {:.2}", dpos.x, dpos.y, dpos.z),
                GizmoMode::Rotate => {
                    let (_, a) = drot.to_axis_angle();
                    format!("{:.1}°", a.to_degrees())
                }
                GizmoMode::Scale => format!(
                    "× {:.2}, {:.2}, {:.2}",
                    new_primary.scale.x, new_primary.scale.y, new_primary.scale.z
                ),
                GizmoMode::Resize => match (ui.primary_bounds, first.axis) {
                    (Some((min, max)), Axis::Face(f)) => {
                        let ax = (f / 2) as usize;
                        format!("size {:.2}", (max - min)[ax] * new_primary.scale[ax].abs())
                    }
                    _ => String::new(),
                },
            };
            painter.text(
                p + egui::vec2(16.0, 16.0),
                Align2::LEFT_TOP,
                text,
                FontId::monospace(12.0),
                Color32::WHITE,
            );
        }
    }
    if ui.drag.is_some() && !primary {
        let resized = ui
            .drag
            .as_ref()
            .and_then(|d| d.first())
            .and_then(|(d, id)| match d.axis {
                Axis::Face(f) if ui.gizmo_mode == GizmoMode::Resize => Some((*id, f)),
                _ => None,
            });
        ui.drag = None;
        level_tools::end_drag(ui);
        super::brush_tools::finish_extrude(core, ui);
        core.end_edit();
        if let Some((id, f)) = resized
            && core.world.contains(id)
        {
            super::brush_tools::remember(core, ui, id, super::brush_tools::ResizeSide::Face(f));
        }
    }
    if !primary && ui.drag.is_none() {
        ui.press_axis = None;
        ui.view_tools.alt_duplicate = None;
    }
    // The S / V tip shows on the move tool's centre handle until the user
    // has dropped something with S or V (never after, never as a toast
    // over other panels).
    if ui.drag.is_some() && (ui.level.surface_hold || vertex_key) {
        ui.view_tools.surface_hint_shown = true;
    }
    if !flying
        && ui.drag.is_none()
        && ui.hovered_axis == Some(Axis::Center)
        && ui.gizmo_mode == GizmoMode::Translate
        && !ui.prefs.surface_snap
        && !ui.view_tools.surface_hint_shown
    {
        badge(
            &painter,
            rect,
            ui.view.stats,
            &format!(
                "{}  Drag the centre · hold S to drop it onto the surface · hold V to snap vertex to vertex",
                icons::LIGHTBULB
            ),
            PALETTE.accent,
        );
    }
    // While moving, say how to snap exactly (testers never found V): until
    // the user has snapped with V or S once.
    if ui.drag.is_some()
        && ui.gizmo_mode == GizmoMode::Translate
        && !ui.view_tools.surface_hint_shown
    {
        badge(
            &painter,
            rect,
            ui.view.stats,
            &move_drag_hint(),
            PALETTE.accent,
        );
    }
    if !flying
        && ui.drag.is_none()
        && matches!(ui.hovered_axis, Some(Axis::Face(_)))
        && ui.gizmo_mode == GizmoMode::Resize
    {
        badge(
            &painter,
            rect,
            ui.view.stats,
            &format!(
                "{}  Drag the face to resize (the other side stays) · Shift+drag extrudes a new box",
                icons::LIGHTBULB
            ),
            PALETTE.accent,
        );
    }

    // ---- Selection: icons, click, box.
    let icon_hits = if ui.view.icons && !playing {
        draw_icons(&painter, core, &cam, rect, size)
    } else {
        Vec::new()
    };
    let hovered_icon = pointer.and_then(|p| {
        icon_hits
            .iter()
            .find(|(_, r)| r.contains(p))
            .map(|(id, _)| *id)
    });
    if press_ok
        && response.clicked_by(egui::PointerButton::Primary)
        && ui.hovered_axis.is_none()
        && !modifiers.alt
        && !tool_busy
        && let Some(p) = pointer
    {
        let shown = ui_preview::preview_shown(
            core.active_world(),
            core.selection.primary(),
            ui.view.game_ui_always,
            ui.view.fade_game_ui,
        );
        let ui_hit = if shown.is_some() && !playing {
            let v = match ui_view.take() {
                Some(v) => v,
                None => ui.ui_tools.take_view(core, ui_map, &cam),
            };
            let hit = ui_tools::pick(
                core.active_world(),
                &v.layout,
                ui_map.to_px(p),
                core.selection.ids(),
            );
            ui_view = Some(v);
            hit
        } else {
            None
        };
        let faded = shown.unwrap_or(1.0) < 1.0;
        match ui_preview::click_target(hovered_icon, ui_hit, faded) {
            ui_preview::ClickTarget::Select(id) => {
                ui.entity_clicked();
                if modifiers.command || modifiers.shift {
                    core.selection.toggle(id);
                } else {
                    core.selection.set(Some(id));
                }
                super::hierarchy::reveal(core.active_world(), ui, id);
            }
            ui_preview::ClickTarget::Pick3d { fallback } => {
                ui.actions.push(Action::Pick {
                    pos: to_local(p),
                    add: modifiers.command || modifiers.shift,
                    fallback,
                });
            }
        }
    }
    if press_ok
        && response.drag_started_by(egui::PointerButton::Primary)
        && ui.drag.is_none()
        && ui.press_axis.is_none()
        && !ui_busy
        && ui.ui_tools.drag.is_none()
        && !modifiers.alt
        && !tool_busy
        && let Some(p) = press_origin.or(pointer)
    {
        ui.marquee = Some(Marquee {
            start: p,
            end: p,
            additive: modifiers.shift || modifiers.command,
        });
    }
    if let Some(m) = &mut ui.marquee {
        if let Some(p) = pointer {
            m.end = p;
        }
        let r = Rect::from_two_pos(m.start, m.end);
        painter.rect(
            r,
            CornerRadius::same(2),
            PALETTE.accent.gamma_multiply(0.12),
            Stroke::new(1.0, PALETTE.accent),
            egui::StrokeKind::Inside,
        );
        if !primary {
            let m = *m;
            ui.marquee = None;
            box_select(core, ui, &cam, rect, size, m);
        }
    }

    // ---- Gizmo drawing.
    if let Some((_, g)) = &gizmo {
        draw_gizmo(&painter, ui, g, &cam, size, rect);
    }
    if !playing {
        super::draw_tool::draw(&painter, ui, &cam, rect);
        super::mesh_edit_ui::draw(&painter, core, ui, &cam, rect);
        if let Some(g) = super::mesh_edit_ui::gizmo(core, ui, &cam, size) {
            ui.hovered_axis = ui
                .mesh
                .session
                .as_ref()
                .and_then(|s| s.drag_axis().or(s.hover_axis));
            draw_gizmo(&painter, ui, &g, &cam, size, rect);
        }
    }
    level_tools::draw_marker(&painter, ui, &cam, size, rect);
    level_tools::draw_object_snap(&painter, ui, &cam, size, rect);
    super::scatter_tool::draw(&painter, ui, &cam, rect, modifiers.shift);
    super::scatter_tool::panel(&ctx, core, ui, rect);
    super::paint_tool::draw(&painter, ui, &cam, rect, modifiers.shift);
    super::paint_tool::panel(&ctx, core, ui, rect);
    super::brush_tools::show_panel(&ctx, core, ui, rect);
    // The mesh toolbar and the draw panel would cover most of a quad pane:
    // they float over the pane beside the active one instead.
    let tools_rect = super::quad_view::tool_rect(ui, core.view_panes().active(), rect);
    super::mesh_edit_ui::toolbar(&ctx, core, ui, tools_rect);
    super::draw_tool::panel(&ctx, core, ui, tools_rect);
    if !playing {
        blockout_handles::draw(&painter, core, ui, &cam, rect, pointer);
        super::spline_edit::draw(&painter, core, ui, &cam, rect, pointer);
        view_tools::draw_dimensions(&painter, core, ui, &cam, rect);
        view_tools::draw_ruler(&painter, ui, &cam, rect);
        place_palette::draw_ghost(&painter, core, ui, &cam, rect, pointer);
        if ui.view_tools.ruler_on {
            badge(
                &painter,
                rect,
                ui.view.stats,
                &format!(
                    "{}  Ruler: drag to measure · hold V for vertices, Ctrl for the grid · M or Esc ends",
                    icons::RULER
                ),
                PALETTE.accent,
            );
        }
    }
    view_tools::draw_pivot(&painter, ui, &cam, rect);
    view_tools::draw_view_name(
        &painter,
        core,
        rect,
        ui.prefs.snap.then_some(ui.prefs.snap_translate),
    );

    // ---- Asset drop target.
    if let Some(path) = ui.dragging_asset.clone()
        && let Some(p) = pointer.or(ui.viewport_hover)
        && rect.contains(p)
    {
        painter.rect_stroke(
            rect.shrink(2.0),
            CornerRadius::same(2),
            Stroke::new(2.0, PALETTE.accent),
            egui::StrokeKind::Inside,
        );
        let whole = ctx.input(|i| i.modifiers.shift);
        badge(
            &painter,
            rect,
            ui.view.stats,
            &drop_badge(&path, whole, ui.prefs.surface_align),
            PALETTE.accent,
        );
        if ctx.input(|i| i.pointer.any_released()) {
            ui.dragging_asset = None;
            ui.actions.push(Action::DropAsset {
                path,
                pos: to_local(p),
                whole,
            });
        }
    }

    // ---- Context menu (on what was right-clicked).
    if response.secondary_clicked()
        && let Some(p) = response.interact_pointer_pos()
    {
        // "Create here" puts new objects on the right-clicked spot.
        ui.view_tools.menu_point = (!tool_busy)
            .then(|| place_palette::placement_under(core, ui, &cam, size, to_local(p)))
            .flatten();
        // The selection stays as it is (Unity, Godot): the menu acts on
        // it and offers to select what was right-clicked instead.
        ui.view_tools.menu_hit = None;
        match hovered_icon {
            _ if tool_busy && ui.mesh.session.is_none() => {}
            // Editing a mesh: the menu lists its operations.
            _ if ui.mesh.session.is_some() => {}
            Some(id) => ui.view_tools.menu_hit = Some(id),
            None => ui.actions.push(Action::PickForMenu { pos: to_local(p) }),
        }
    }
    // A right click ends placement or the ruler instead of opening the menu.
    let menu_allowed = !tool_busy || ui.mesh.session.is_some();
    response.context_menu(|m| {
        if !menu_allowed {
            m.close();
            return;
        }
        // Labels with their shortcuts ("Paste as Child  Ctrl+Shift+V")
        // stay on one line on a small screen.
        m.set_min_width(CONTEXT_MENU_MIN_WIDTH);
        m.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        if ui.mesh.session.is_some() {
            super::mesh_edit_ui::context_menu(m, core, ui);
            return;
        }
        // Creating comes first and never parents the new object to what
        // was right-clicked (a child of a scaled floor would take its size
        // and position, and dragging it looked like moving the floor).
        let at = ui.view_tools.menu_point;
        m.menu_button(format!("{}  Create here", icons::PLUS), |m| {
            commands::create_menu_at(m, core, ui, None, at)
        });
        // Always listed (disabled off the ground or while playing), so the
        // entries below keep their places.
        if m.add_enabled(
            at.is_some() && Command::PlayFromHere.enabled(core),
            egui::Button::new(format!("{}  Play from here", icons::PERSON_SIMPLE_RUN)),
        )
        .on_hover_text("Start the game with the player standing on this spot")
        .on_disabled_hover_text("Right-click a surface (not while playing)")
        .clicked()
            && let Some(at) = at
        {
            commands::play_from_spot(core, ui, at.ground);
            m.close();
        }
        // Also always listed: what was right-clicked, to select it (the
        // entries below act on the selection).
        let hit = ui
            .view_tools
            .menu_hit
            .filter(|id| core.active_world().contains(*id));
        let (label, can_select) = match hit {
            Some(id) if core.selection.contains(id) => (
                format!("{} is selected", core.active_world().name(id)),
                false,
            ),
            Some(id) => (format!("Select {}", core.active_world().name(id)), true),
            None => ("Select (nothing under the cursor)".to_string(), false),
        };
        if m.add_enabled(
            can_select,
            egui::Button::new(format!("{}  {label}", icons::CURSOR_CLICK)),
        )
        .on_hover_text(
            "Select the object you right-clicked; the entries below act on the selection",
        )
        .clicked()
            && let Some(id) = hit
        {
            core.selection.set(Some(id));
        }
        m.separator();
        if let Some(id) = core.selection.primary() {
            super::hierarchy::context_menu(m, core, ui, id);
        } else {
            m.add_enabled(
                false,
                egui::Button::new("Nothing selected: select an object for its actions"),
            );
        }
    });

    let hint_applies = playing && !ui.game_input && play_follow::game_owns_view(core, ui);
    let now = ctx.input(|i| i.time);
    let alpha = control_hint_alpha(&mut ui.control_hint_since, hint_applies, now);
    if alpha > 0.0 {
        badge_faded(
            &painter,
            rect,
            ui.view.stats,
            &format!("{}  Click to control the game", icons::CURSOR_CLICK),
            PALETTE.accent,
            alpha,
        );
        ctx.request_repaint();
    }
    if let Some(v) = ui_view {
        ui.ui_tools.view = Some(v);
    }
    if !playing {
        ui_tools::overlay(&ctx, core, ui, rect);
    }
    overlays(u, core, ui, rect, bar);
    let _ = flying;
}

/// Was the left button released this frame, after a press on the scene
/// view (see `ViewToolsState::press_pos`) more than a click's distance
/// from where it is now? egui reports neither a click nor a drag for such
/// a flick, so the tools treat it as a whole drag.
pub fn flicked(ctx: &egui::Context, ui: &UiState, pointer: Option<Pos2>) -> bool {
    let released = ctx.input(|i| i.pointer.primary_released());
    match (released, ui.view_tools.press_pos, pointer) {
        (true, Some(from), Some(to)) => from.distance(to) > 3.0,
        _ => false,
    }
}

/// Width and height kept free for the statistics box in the bottom-left
/// corner of the scene view (see `stats_overlay`).
const STATS_BOX: egui::Vec2 = egui::vec2(268.0, 176.0);

/// Least width of the scene view's context menu (points).
const CONTEXT_MENU_MIN_WIDTH: f32 = 240.0;

/// Where a hint badge of `size` goes: centred along the bottom of the
/// view, nudged right past the statistics box when that is shown, or
/// lifted above it when the view is too narrow to fit beside it.
/// The hint a move drag shows until V or S has been used: the exact
/// snapping keys.
pub fn move_drag_hint() -> String {
    format!(
        "{}  Hold V: snap a vertex onto another · hold S: drop onto the surface · Ctrl: grid snapping on/off",
        icons::LIGHTBULB
    )
}

fn badge_rect(rect: Rect, size: egui::Vec2, stats: bool) -> Rect {
    let mut r = Rect::from_center_size(egui::pos2(rect.center().x, rect.max.y - 24.0), size);
    let stats_right = rect.min.x + STATS_BOX.x;
    if stats && r.min.x < stats_right {
        if stats_right + size.x <= rect.max.x - 8.0 {
            r = r.translate(egui::vec2(stats_right - r.min.x, 0.0));
        } else {
            r = r.translate(egui::vec2(0.0, -STATS_BOX.y));
        }
    }
    r
}

/// What the scene view is waiting for, over the view: while the renderer starts (its
/// shaders compile on a worker thread at launch) a spinner and a line saying so in the
/// middle of an otherwise empty view, and while models load in the background a small
/// note at the top (they appear as they arrive). Never a black view without a word.
fn loading_overlay(
    u: &Ui,
    painter: &egui::Painter,
    rect: Rect,
    starting: bool,
    loads: &[ember_runtime::render::ModelLoad],
) {
    if starting {
        painter.rect_filled(rect, CornerRadius::ZERO, PALETTE.bg_panel);
        let center = rect.center();
        let t = u.input(|i| i.time) as f32;
        let start = t * 4.0;
        let points: Vec<Pos2> = (0..=24)
            .map(|i| {
                let a = start + i as f32 / 24.0 * std::f32::consts::PI * 1.5;
                center + EVec2::new(a.cos(), a.sin()) * 12.0 - EVec2::new(0.0, 18.0)
            })
            .collect();
        painter.add(egui::Shape::line(points, Stroke::new(2.5, PALETTE.accent)));
        painter.text(
            center + EVec2::new(0.0, 12.0),
            Align2::CENTER_TOP,
            STARTING_TEXT,
            FontId::proportional(14.0),
            PALETTE.text,
        );
        painter.text(
            center + EVec2::new(0.0, 32.0),
            Align2::CENTER_TOP,
            "The panels work already; the scene appears in a moment.",
            FontId::proportional(12.0),
            PALETTE.text_dim,
        );
        u.ctx().request_repaint();
        return;
    }
    let Some(text) = super::layout::model_loads_text(loads) else {
        return;
    };
    let galley = painter.layout_no_wrap(text, FontId::proportional(12.0), PALETTE.text);
    let size = galley.size() + EVec2::new(20.0, 8.0);
    let pill = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.top() + 44.0 + size.y * 0.5),
        size,
    );
    painter.rect_filled(
        pill,
        CornerRadius::same(10),
        PALETTE.bg_panel.gamma_multiply(0.92),
    );
    painter.galley(pill.center() - galley.size() * 0.5, galley, PALETTE.text);
}

/// The line the scene view shows while its renderer starts.
pub const STARTING_TEXT: &str = "Starting the renderer: compiling shaders…";

/// The bands of the False colour view (`tonemap.wgsl`'s `false_color`): the
/// stops from middle grey each starts at, the sRGB colour and the label.
pub const FALSE_COLOUR_BANDS: [(f32, [u8; 3], &str); 11] = [
    (f32::NEG_INFINITY, [13, 0, 26], "< −6"),
    (-6.0, [89, 13, 140], "−6"),
    (-4.0, [13, 38, 191], "−4"),
    (-2.5, [0, 128, 153], "−2.5"),
    (-1.0, [89, 89, 89], "−1"),
    (-0.5, [26, 166, 38], "0"),
    (0.5, [153, 153, 153], "+0.5"),
    (1.5, [242, 140, 179], "+1.5"),
    (2.5, [242, 230, 26], "+2.5"),
    (3.5, [255, 128, 0], "+3.5"),
    (4.5, [255, 0, 0], "clip"),
];

/// The False colour view's key: a strip of its bands with the stops from
/// middle grey each starts at, in the view's top-left corner.
fn false_colour_legend(painter: &egui::Painter, rect: Rect) {
    let cell = egui::vec2(34.0, 14.0);
    let origin = rect.min + egui::vec2(8.0, 40.0);
    let total = Rect::from_min_size(
        origin - egui::vec2(4.0, 18.0),
        egui::vec2(
            cell.x * FALSE_COLOUR_BANDS.len() as f32 + 8.0,
            cell.y + 34.0,
        ),
    );
    painter.rect_filled(total, 4.0, Color32::from_black_alpha(170));
    painter.text(
        origin - egui::vec2(0.0, 4.0),
        Align2::LEFT_BOTTOM,
        "Stops from middle grey (green)",
        FontId::proportional(11.0),
        Color32::WHITE,
    );
    for (i, (_, rgb, label)) in FALSE_COLOUR_BANDS.iter().enumerate() {
        let r = Rect::from_min_size(origin + egui::vec2(cell.x * i as f32, 0.0), cell);
        painter.rect_filled(r, 0.0, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
        painter.text(
            egui::pos2(r.center().x, r.max.y + 2.0),
            Align2::CENTER_TOP,
            *label,
            FontId::proportional(10.0),
            Color32::WHITE,
        );
    }
}

fn badge(painter: &egui::Painter, rect: Rect, stats: bool, text: &str, color: Color32) {
    badge_faded(painter, rect, stats, text, color, 1.0);
}

/// [`badge`] drawn at opacity `alpha` (0..=1).
fn badge_faded(
    painter: &egui::Painter,
    rect: Rect,
    stats: bool,
    text: &str,
    color: Color32,
    alpha: f32,
) {
    let galley =
        painter.layout_no_wrap(text.to_string(), FontId::proportional(12.5), Color32::WHITE);
    let size = galley.size() + egui::vec2(16.0, 8.0);
    let r = badge_rect(rect, size, stats);
    painter.rect(
        r,
        CornerRadius::same(12),
        Color32::from_black_alpha(170).gamma_multiply(alpha),
        Stroke::new(1.0, color.gamma_multiply(alpha)),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        r.min + egui::vec2(8.0, 4.0),
        galley,
        Color32::WHITE.gamma_multiply(alpha),
    );
}

/// How long (seconds) the "Click to control the game" hint shows before it fades.
pub const CONTROL_HINT_SECONDS: f64 = 4.0;
/// How long (seconds) it takes to fade out.
const CONTROL_HINT_FADE: f64 = 0.6;

/// The opacity of the "Click to control the game" hint at `now`: full when it starts to
/// apply (play starts, or the game lets go of the input), fading out after
/// [`CONTROL_HINT_SECONDS`], like Unreal's "Click for Mouse Control". `since` remembers
/// when it started; it resets while the hint does not apply.
pub fn control_hint_alpha(since: &mut Option<f64>, applies: bool, now: f64) -> f32 {
    if !applies {
        *since = None;
        return 0.0;
    }
    let start = *since.get_or_insert(now);
    let age = now - start;
    if age <= CONTROL_HINT_SECONDS {
        1.0
    } else {
        (1.0 - (age - CONTROL_HINT_SECONDS) / CONTROL_HINT_FADE).clamp(0.0, 1.0) as f32
    }
}

fn draw_gizmo(
    painter: &egui::Painter,
    ui: &UiState,
    g: &Gizmo,
    cam: &CameraDesc,
    size: Vec2,
    rect: Rect,
) {
    for h in g.handles(cam, size) {
        let [r, gg, b] = h.axis.color();
        let hot = ui.hovered_axis == Some(h.axis)
            || ui
                .drag
                .as_ref()
                .is_some_and(|d| d.first().is_some_and(|(dr, _)| dr.axis == h.axis));
        let base = Color32::from_rgb((r * 255.0) as u8, (gg * 255.0) as u8, (b * 255.0) as u8);
        let color = if hot {
            Color32::from_rgb(255, 225, 90)
        } else {
            base
        };
        let pts: Vec<Pos2> = h
            .points
            .iter()
            .map(|p| Pos2::new(p.x + rect.min.x, p.y + rect.min.y))
            .collect();
        let hs = g.handle_scale;
        if matches!(h.axis, Axis::Face(_)) {
            painter.rect(
                Rect::from_center_size(pts[0], EVec2::splat(if hot { 13.0 } else { 10.0 } * hs)),
                2.0,
                color,
                Stroke::new(1.0, Color32::BLACK),
                egui::StrokeKind::Outside,
            );
            continue;
        }
        if h.axis == Axis::Center {
            if g.mode == GizmoMode::Translate {
                painter.circle(
                    pts[0],
                    7.0 * hs,
                    color.gamma_multiply(if hot { 0.9 } else { 0.35 }),
                    Stroke::new(1.5, color),
                );
            } else {
                painter.rect_filled(
                    Rect::from_center_size(pts[0], EVec2::splat(11.0 * hs)),
                    2.0,
                    color,
                );
            }
            continue;
        }
        if h.axis.is_plane() {
            painter.add(egui::Shape::convex_polygon(
                pts.clone(),
                color.gamma_multiply(if hot { 0.75 } else { 0.35 }),
                Stroke::new(1.0, color),
            ));
            continue;
        }
        painter.add(egui::Shape::line(
            pts.clone(),
            (if hot { 3.5 } else { 2.5 }, color),
        ));
        if g.mode != GizmoMode::Rotate && pts.len() == 2 {
            let tip = pts[1];
            let dir = (pts[1] - pts[0]).normalized();
            match g.mode {
                GizmoMode::Translate => {
                    let side = EVec2::new(-dir.y, dir.x) * 5.5;
                    painter.add(egui::Shape::convex_polygon(
                        vec![tip + dir * 12.0, tip + side, tip - side],
                        color,
                        Stroke::NONE,
                    ));
                }
                _ => {
                    painter.rect_filled(Rect::from_center_size(tip, EVec2::splat(9.0)), 1.5, color);
                }
            }
        }
    }
    // Space indicator next to the gizmo.
    if let Some(c) = world_to_screen(cam, g.origin, size) {
        let label = match g.space {
            GizmoSpace::World => "",
            GizmoSpace::Local => "local",
        };
        if !label.is_empty() {
            painter.text(
                Pos2::new(c.x + rect.min.x + 10.0, c.y + rect.min.y + 10.0),
                Align2::LEFT_TOP,
                label,
                FontId::proportional(10.5),
                PALETTE.text_dim,
            );
        }
    }
}

fn draw_icons(
    painter: &egui::Painter,
    core: &EditorCore,
    cam: &CameraDesc,
    rect: Rect,
    size: Vec2,
) -> Vec<(EntityId, Rect)> {
    let world = core.active_world();
    let mut hits = Vec::new();
    // A local view leaves the other objects' icons out with them.
    let only = core.local_view_entities();
    for (id, icon, color) in icon_entities(world) {
        if only.as_ref().is_some_and(|o| !o.contains(&id)) {
            continue;
        }
        let p = world.global_transform(id).translation();
        let Some(s) = world_to_screen(cam, p, size) else {
            continue;
        };
        let center = Pos2::new(s.x + rect.min.x, s.y + rect.min.y);
        if !rect.contains(center) {
            continue;
        }
        let selected = core.selection.contains(id);
        let r = Rect::from_center_size(center, EVec2::splat(26.0));
        painter.circle(
            center,
            12.0,
            Color32::from_black_alpha(if selected { 200 } else { 120 }),
            Stroke::new(
                if selected { 2.0 } else { 1.0 },
                if selected {
                    PALETTE.accent
                } else {
                    color.gamma_multiply(0.6)
                },
            ),
        );
        painter.text(
            center,
            Align2::CENTER_CENTER,
            icon,
            FontId::proportional(14.0),
            color,
        );
        hits.push((id, r));
    }
    hits
}

/// Box selection: selects what a click would select for every object
/// whose origin is inside the box (group roots rather than their parts,
/// see [`crate::core::viewport::box_select_targets`]) and reveals the
/// primary in the hierarchy.
fn box_select(
    core: &mut EditorCore,
    ui: &mut UiState,
    cam: &CameraDesc,
    rect: Rect,
    size: Vec2,
    m: Marquee,
) {
    let a = Vec2::new(m.start.x - rect.min.x, m.start.y - rect.min.y);
    let b = Vec2::new(m.end.x - rect.min.x, m.end.y - rect.min.y);
    if (a - b).abs().max_element() < 4.0 {
        return;
    }
    let only = core.local_view_entities();
    let hits = crate::core::viewport::box_select_targets(
        core.active_world(),
        cam,
        size,
        a,
        b,
        core.selection.ids(),
        only.as_ref(),
    );
    if !m.additive {
        core.selection.clear();
    }
    for h in &hits {
        core.selection.add(*h);
    }
    if let Some(&last) = hits.last() {
        super::hierarchy::reveal(core.active_world(), ui, last);
    }
}

/// Viewport toolbars in the strip `bar` above the image `rect`: tools (left), view
/// options (right); the orientation widget and statistics float over the image.
/// The game view's toolbar while playing through the game camera: the
/// size menu (Unity's Game view resolution dropdown).
fn game_toolbar(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, bar: Rect) {
    egui::Area::new(egui::Id::unique("game_view_toolbar"))
        .order(egui::Order::Middle)
        .fixed_pos(bar.min + egui::vec2(6.0, 3.0))
        .show(ctx, |a| {
            overlay_frame().show(a, |a| {
                a.horizontal(|a| {
                    a.label(
                        RichText::new(format!("{}  Game", icons::GAME_CONTROLLER))
                            .color(PALETTE.text_dim),
                    );
                    game_size_menu(a, core, ui);
                    if let Some(p) = &core.play {
                        let s = p.sim.state.screen_size;
                        a.label(
                            RichText::new(format!("{:.0} × {:.0}", s.x, s.y))
                                .small()
                                .color(PALETTE.text_faint),
                        )
                        .on_hover_text("The size the game sees: ui.screen_size()");
                    }
                });
            });
        });
}

/// The game view size menu: presets and a custom resolution. Shared by
/// the game view's toolbar and Play › Game View Size.
pub fn game_size_menu(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let current = core.game_resolution;
    u.menu_button(
        format!("{}  {}  {}", icons::FRAME_CORNERS, current.label(), icons::CARET_DOWN),
        |m| {
            game_size_items(m, core, ui);
        },
    )
    .response
    .on_hover_text(
        "The game view's size: letterbox to an aspect ratio or show a fixed resolution; the game sees that size (ui.screen_size(), the HUD, mouse positions, the camera's aspect)",
    );
}

/// The size choices themselves (radio items and a custom W × H).
pub fn game_size_items(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    use crate::core::game_resolution::{GameResolution, PRESETS};
    let current = core.game_resolution;
    for (i, (label, r)) in PRESETS.iter().enumerate() {
        if i == 1 || i == 6 {
            m.separator();
        }
        if m.radio(current == *r, *label).clicked() {
            set_game_size(core, ui, *r);
            m.close();
        }
    }
    m.separator();
    let (mut w, mut h) = ui.custom_game_size;
    m.horizontal(|m| {
        m.label("Custom");
        m.add(egui::DragValue::new(&mut w).range(16..=crate::core::game_resolution::MAX_SIDE));
        m.label("×");
        m.add(egui::DragValue::new(&mut h).range(16..=crate::core::game_resolution::MAX_SIDE));
        if m.button("Use").clicked() {
            set_game_size(core, ui, GameResolution::Fixed { w, h });
            m.close();
        }
    });
    ui.custom_game_size = (w, h);
}

/// Chooses the game view's size and says what the game now sees.
pub fn set_game_size(
    core: &mut EditorCore,
    ui: &mut UiState,
    r: crate::core::game_resolution::GameResolution,
) {
    let res = core.set_game_resolution(r);
    ui.report(res, |_| {
        format!(
            "Game view: {} (the game sees this size while playing)",
            r.label()
        )
    });
}

fn overlays(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, rect: Rect, bar: Rect) {
    let ctx = u.ctx().clone();
    // Runtime errors stay in view, also through the game camera.
    super::error_banner::show(&ctx, core, ui, rect);
    // Looking through the game camera: the game's own HUD owns the view;
    // the strip above it holds the game view's size menu.
    if play_follow::through_game_camera(core, ui) {
        game_toolbar(&ctx, core, ui, bar);
        stats_overlay(&ctx, core, ui, rect);
        return;
    }
    // Tools.
    let overlay = egui::Area::new(egui::Id::unique("viewport_tools"))
        .order(egui::Order::Middle)
        .fixed_pos(bar.min + egui::vec2(6.0, 3.0))
        .show(&ctx, |a| {
            overlay_frame().show(a, |a| {
                a.horizontal(|a| {
                    for (mode, icon, cmd) in [
                        (
                            GizmoMode::Translate,
                            icons::ARROWS_OUT_CARDINAL,
                            Command::ToolMove,
                        ),
                        (
                            GizmoMode::Rotate,
                            icons::ARROWS_CLOCKWISE,
                            Command::ToolRotate,
                        ),
                        (GizmoMode::Scale, icons::CORNERS_OUT, Command::ToolScale),
                        (GizmoMode::Resize, icons::BOUNDING_BOX, Command::ToolResize),
                    ] {
                        let tip = format!("{} ({})", cmd.label(), cmd.shortcut_text(&ctx));
                        if widgets::icon_toggle(a, ui.gizmo_mode == mode, icon, &tip).clicked() {
                            ui.gizmo_mode = mode;
                        }
                    }
                    a.separator();
                    let (icon, space) = match ui.gizmo_space {
                        GizmoSpace::World => (icons::GLOBE, "World space"),
                        GizmoSpace::Local => (icons::CUBE, "Local space"),
                    };
                    let keys = Command::ToggleSpace.shortcut_text(&ctx);
                    let mut tip = if keys.is_empty() {
                        space.to_owned()
                    } else {
                        format!("{space} ({keys} to toggle)")
                    };
                    if ui.gizmo_mode == GizmoMode::Rotate
                        && ui.gizmo_space == GizmoSpace::World
                        && core.selection.primary().is_some_and(|id| {
                            super::inspector_lights::is_aimed_light(&core.world, id)
                        })
                    {
                        tip.push_str(
                            "\nLights always rotate in local space, so the red ring changes only their elevation.",
                        );
                    }
                    if widgets::icon_toggle(a, ui.gizmo_space == GizmoSpace::Local, icon, &tip)
                        .clicked()
                    {
                        commands::run(Command::ToggleSpace, &ctx, core, ui);
                    }
                    let snap_resp = widgets::icon_toggle(
                        a,
                        ui.prefs.snap,
                        icons::MAGNET,
                        &Command::ToggleSnap.tip(
                            &ctx,
                            "Snapping: moves, turns and scales go in the increments next to this (hold Ctrl while dragging to do the opposite). Right-click for presets.",
                        ),
                    );
                    if snap_resp.clicked() {
                        commands::run(Command::ToggleSnap, &ctx, core, ui);
                    }
                    // Clicks inside (presets, typed steps) keep it open.
                    egui::Popup::context_menu(&snap_resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|m| snap_increments_menu(m, ui));
                    snap_step_fields(a, ui, bar.width() >= SNAP_FIELDS_WIDTH);
                    // Every tool's increments and presets, whatever the
                    // view's width (a laptop shows only the active tool's
                    // field above).
                    a.scope(|a| {
                        a.spacing_mut().button_padding.x = 1.0;
                        egui::containers::menu::MenuButton::from_button(
                            egui::Button::new(
                                RichText::new(icons::CARET_DOWN).size(11.0).color(PALETTE.text_dim),
                            )
                                .frame_when_inactive(false),
                        )
                        .config(
                            egui::containers::menu::MenuConfig::new()
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
                        )
                        .ui(a, |m| snap_increments_menu(m, ui))
                        .0
                        .on_hover_text("Snap increments of move, rotate and scale, with presets");
                    });
                    a.separator();
                    let surface = widgets::icon_toggle(
                        a,
                        ui.prefs.surface_snap,
                        icons::STACK_SIMPLE,
                        "Surface snapping: dragging the move tool's centre handle places the selection on the surface under the cursor. Right-click for options. Hold V and drag from the highlighted vertex to snap it onto the vertex under the cursor.",
                    );
                    if surface.clicked() {
                        commands::run(Command::ToggleSurfaceSnap, &ctx, core, ui);
                    }
                    surface.context_menu(|m| {
                        m.label(RichText::new("Surface snapping").strong());
                        if m.checkbox(&mut ui.prefs.surface_snap, "Enabled").changed()
                            | m.checkbox(&mut ui.prefs.surface_align, "Align to surface normal")
                                .changed()
                        {
                            ui.prefs_dirty = true;
                        }
                        m.label(
                            RichText::new("Hold S while moving to snap once")
                                .small()
                                .color(PALETTE.text_dim),
                        );
                    });
                    let objects = widgets::icon_toggle(
                        a,
                        ui.prefs.snap_to_objects,
                        icons::BOUNDING_BOX,
                        &Command::ToggleObjectSnap.tip(
                            &ctx,
                            "Snap to objects: a moved piece's faces, edges and corners meet the pieces next to it (a ramp's top against a platform's edge). The contact is outlined, and the gap to the next piece shows while you drag.",
                        ),
                    );
                    if objects.clicked() {
                        commands::run(Command::ToggleObjectSnap, &ctx, core, ui);
                    }
                    a.separator();
                    for (cmd, on, icon, tip) in [
                        (
                            ViewCmd::Ruler,
                            ui.view_tools.ruler_on,
                            icons::RULER,
                            "Ruler: drag in the view to measure",
                        ),
                        (
                            ViewCmd::Palette,
                            ui.view_tools.palette_open,
                            icons::PACKAGE,
                            "Placement palette: pick a piece or prefab, click in the view to place it",
                        ),
                    ] {
                        let tip = Command::View(cmd).tip(&ctx, tip);
                        if widgets::icon_toggle(a, on, icon, &tip).clicked() {
                            commands::run(Command::View(cmd), &ctx, core, ui);
                        }
                    }
                    super::mesh_edit_ui::toolbar_buttons(a, core, ui);
                });
            });
        });
    super::focus::record_scene_overlay(ui, overlay.response.layer_id);
    // View options.
    let overlay = egui::Area::new(egui::Id::unique("viewport_view"))
        .order(egui::Order::Middle)
        .pivot(Align2::RIGHT_TOP)
        .fixed_pos(egui::pos2(bar.max.x - 6.0, bar.min.y + 3.0))
        .show(&ctx, |a| {
            overlay_frame().show(a, |a| {
                a.horizontal(|a| {
                    let quad = Command::View(ViewCmd::QuadView);
                    let tip = quad.tip(
                        &ctx,
                        "Quad view: perspective, Top, Front and Side panes, each with its own \
                         camera (click a pane to work in it)",
                    );
                    if widgets::icon_toggle(a, core.view_panes().quad, icons::FRAME_CORNERS, &tip)
                        .clicked()
                    {
                        commands::run(quad, &ctx, core, ui);
                    }
                    view_tools::view_picker(a, core, ui);
                    // A narrow view (a laptop) shows the eye alone: both
                    // toolbars fit side by side.
                    let label = if bar.width() >= SNAP_FIELDS_WIDTH {
                        format!("{}  View", icons::EYE)
                    } else {
                        icons::EYE.to_string()
                    };
                    a.menu_button(RichText::new(label), |m| {
                        super::view_menu::contents(m, core, ui);
                    })
                    .response
                    .on_hover_text("View options: shading, overlays, gizmos, camera");
                    let editing_ui =
                        ui_preview::editing_ui(core.active_world(), core.selection.primary());
                    let (state, game_ui_tip) = game_ui_button(ui.view.game_ui_always, editing_ui);
                    // Labelled (with its state) where there is room; the icon alone on a
                    // laptop.
                    let game_ui = if bar.width() >= SNAP_FIELDS_WIDTH {
                        widgets::icon_text_toggle(
                            a,
                            ui.view.game_ui_always,
                            icons::SQUARES_FOUR,
                            &format!("UI {state}"),
                            game_ui_tip,
                        )
                    } else {
                        widgets::icon_toggle(
                            a,
                            ui.view.game_ui_always,
                            icons::SQUARES_FOUR,
                            game_ui_tip,
                        )
                    };
                    if game_ui.clicked() {
                        commands::run(Command::ToggleGameUi, &ctx, core, ui);
                    }
                    if widgets::icon_toggle(a, ui.view.grid, icons::GRID_FOUR, "Grid").clicked() {
                        ui.view.grid = !ui.view.grid;
                    }
                    if widgets::icon_toggle(a, ui.view.stats, icons::GAUGE, "Statistics").clicked()
                    {
                        ui.view.stats = !ui.view.stats;
                    }
                });
            });
        });
    super::focus::record_scene_overlay(ui, overlay.response.layer_id);
    // Orientation widget (click an axis to look along it): smaller in a
    // small view, and hidden by View › Orientation widget.
    if ui.view.orientation {
        let radius = orientation_radius(rect);
        let hidden = ui_preview::preview_shown(
            core.active_world(),
            core.selection.primary(),
            ui.view.game_ui_always,
            ui.view.fade_game_ui,
        )
        .is_none();
        let hud = if core.is_playing() || hidden {
            Vec::new()
        } else {
            game_ui_rects(core, ui)
        };
        let center = orientation_center(rect, radius, &hud);
        orientation_widget(u, core, ui, center, radius, rect);
    }
    super::mini_inspector::show(&ctx, core, ui, rect);
    if let Some(band) = ui.view_tools.place_band {
        place_palette::strip(&ctx, core, ui, band);
    }
    view_mode_chip(&ctx, core, ui, rect);
    stats_overlay(&ctx, core, ui, rect);
}

/// The scene view toolbar's game-UI button: the word after "UI" (its state) and its
/// tooltip. `always` is the button; `editing_ui` whether a UI canvas or element is
/// selected (the preview shows then anyway).
pub fn game_ui_button(always: bool, editing_ui: bool) -> (&'static str, &'static str) {
    match (always, editing_ui) {
        (true, _) => (
            "on",
            "Game UI: always shown in the view (faded while you work on 3D objects). \
             Click to show it only while a UI canvas or element is selected.",
        ),
        (false, true) => (
            "editing",
            "Game UI: shown because a UI canvas or element is selected; hidden again when \
             you select a 3D object. Click to always show it.",
        ),
        (false, false) => (
            "hidden",
            "Game UI: hidden while you build the level; it shows when you select a UI \
             canvas or element in the Hierarchy. Click to always show it (and pick UI \
             elements in the view).",
        ),
    }
}

/// The snapping popover (the caret beside the snap steps, or a right-click
/// on the magnet): every tool's increment with presets, so rotate and scale
/// steps are one click away in a narrow view too.
fn snap_increments_menu(m: &mut Ui, ui: &mut UiState) {
    m.label(RichText::new("Snap increments").strong());
    let mut changed = false;
    type Row<'a> = (&'a str, &'a [f32], &'a str);
    let rows: [Row<'_>; 3] = [
        ("Move", &[0.1, 0.25, 0.5, 1.0, 2.0], "m"),
        ("Rotate", &[5.0, 15.0, 22.5, 45.0, 90.0], "°"),
        ("Scale", &[0.05, 0.1, 0.25, 0.5, 1.0], "×"),
    ];
    for (i, (name, presets, unit)) in rows.into_iter().enumerate() {
        let value = match i {
            0 => &mut ui.prefs.snap_translate,
            1 => &mut ui.prefs.snap_rotate,
            _ => &mut ui.prefs.snap_scale,
        };
        m.horizontal(|m| {
            m.add_sized(
                [52.0, 18.0],
                egui::Label::new(RichText::new(name).small().color(PALETTE.text_dim)),
            );
            for &v in presets {
                let on = (*value - v).abs() < 1e-4;
                if m.add(egui::Button::new(format!("{v}{unit}")).selected(on))
                    .clicked()
                {
                    *value = v;
                    ui.prefs.snap = true;
                    changed = true;
                }
            }
        });
    }
    m.separator();
    changed |= widgets::f32_row(
        m,
        "Move (m)",
        &mut ui.prefs.snap_translate,
        0.01,
        0.001..=1000.0,
    );
    changed |= widgets::f32_row(m, "Rotate (°)", &mut ui.prefs.snap_rotate, 0.5, 0.1..=180.0);
    changed |= widgets::f32_row(
        m,
        "Scale (×)",
        &mut ui.prefs.snap_scale,
        0.01,
        0.001..=100.0,
    );
    changed |= m
        .checkbox(
            &mut ui.prefs.snap,
            "Snapping on (hold Ctrl while dragging for the opposite)",
        )
        .changed();
    if changed {
        ui.prefs_dirty = true;
    }
}

/// The scene view width from which the toolbar shows the move, rotate and
/// scale increments side by side (narrower: the active tool's only).
pub const SNAP_FIELDS_WIDTH: f32 = 980.0;

/// The snap increments beside the magnet: move, rotate and scale (Unreal's
/// three grid buttons), the active tool's highlighted. In a narrow view only
/// the active tool's shows. Each is typed or dragged; `[` / `]` halve and
/// double the active one.
fn snap_step_fields(a: &mut Ui, ui: &mut UiState, all: bool) {
    let active = match ui.gizmo_mode {
        GizmoMode::Translate | GizmoMode::Resize => 0,
        GizmoMode::Rotate => 1,
        GizmoMode::Scale => 2,
    };
    let mut changed = false;
    a.spacing_mut().item_spacing.x = 2.0;
    for (i, name) in ["move", "rotate", "scale"].into_iter().enumerate() {
        if !all && i != active {
            continue;
        }
        let (value, max, unit, speed) = match i {
            0 => (
                &mut ui.prefs.snap_translate,
                crate::snapping::MAX_SNAP_STEP,
                "m",
                0.01,
            ),
            1 => (
                &mut ui.prefs.snap_rotate,
                crate::snapping::MAX_ROTATE_STEP,
                "°",
                0.5,
            ),
            _ => (
                &mut ui.prefs.snap_scale,
                crate::snapping::MAX_SNAP_STEP,
                "×",
                0.01,
            ),
        };
        let tip = format!(
            "Snap step of the {name} tool ({unit}). Click to type; drag to change.{}",
            if i == active {
                " [ halves, ] doubles."
            } else {
                ""
            }
        );
        let dim = !ui.prefs.snap || i != active;
        let resp = a.scope(|a| {
            if dim {
                a.visuals_mut().override_text_color = Some(PALETTE.text_dim);
            }
            a.add(
                egui::DragValue::new(value)
                    .range(crate::snapping::MIN_SNAP_STEP..=max)
                    .speed(speed)
                    .max_decimals(3)
                    .suffix(unit),
            )
            .on_hover_text(tip)
        });
        changed |= resp.inner.changed();
    }
    if changed {
        ui.prefs_dirty = true;
    }
}

/// "12.3k" style counts for the statistics overlay.
pub fn compact_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.2}M", n as f64 / 1e6),
    }
}

/// The GPU timing the viewport renderer runs with: on while the statistics
/// overlay is shown, off otherwise (timestamps, readbacks and polls every
/// frame are only worth it when someone reads them).
pub fn stats_timing(overlay: bool) -> ember_runtime::renderer::GpuTiming {
    if overlay {
        ember_runtime::renderer::GpuTiming::On
    } else {
        ember_runtime::renderer::GpuTiming::Off
    }
}

/// The text of the statistics overlay: frame time and its parts, what the
/// renderer drew (draw calls, triangles) and GPU time per pass group.
pub fn stats_text(
    frame_ms: f32,
    parts: [f32; 3],
    entities: usize,
    selected: usize,
    render: Option<&ember_runtime::renderer::FrameStats>,
) -> String {
    let [ui_ms, scene_ms, present_ms] = parts;
    let fps = if frame_ms > 0.0 {
        1000.0 / frame_ms
    } else {
        0.0
    };
    let mut text = format!(
        "{frame_ms:.1} ms  ({fps:.0} fps)\nUI {ui_ms:.1} · scene {scene_ms:.1} · present {present_ms:.1}\n{entities} entities · {selected} selected"
    );
    if let Some(r) = render {
        text.push_str(&format!(
            "\n{} draw calls · {} triangles",
            r.draw_calls,
            compact_count(r.triangles)
        ));
        match (&r.gpu_passes, r.gpu_total_ms()) {
            (Some(passes), Some(total)) => {
                text.push_str(&format!("\nGPU {total:.2} ms"));
                let details = r.gpu_details.as_deref().unwrap_or_default();
                for (group, p) in passes.iter().enumerate() {
                    text.push_str(&format!("\n  {:<28}{:>6.2}", p.name, p.ms));
                    // The passes timed inside the group (cascades, draw groups).
                    for d in details.iter().filter(|d| {
                        ember_runtime::renderer::GPU_DETAILS
                            .iter()
                            .any(|(n, g)| *n == d.name && *g == group)
                    }) {
                        text.push_str(&format!("\n    {:<26}{:>6.2}", d.name, d.ms));
                    }
                }
            }
            _ => text.push_str("\nGPU pass timing: not supported by this GPU"),
        }
        if let Some(draws) = &r.gpu_draws {
            text.push_str("\nCostliest draws");
            if draws.is_empty() {
                text.push_str("\n  (none timed yet)");
            }
            for d in draws.iter().take(OVERLAY_DRAWS) {
                let name = shorten(&d.label, 22);
                let blend = if d.transparent { " (blend)" } else { "" };
                text.push_str(&format!(
                    "\n  {:<28}{:>6.2}\n    ×{} · {} tris{blend}",
                    name,
                    d.ms,
                    d.instances,
                    compact_count(d.triangles),
                ));
            }
        }
    }
    text
}

/// The costliest draws the statistics overlay lists.
const OVERLAY_DRAWS: usize = 5;

/// `text` cut to `max` characters, with an ellipsis in front (paths end in the
/// interesting part).
fn shorten(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        text.to_owned()
    } else {
        let tail: String = text.chars().skip(n + 1 - max).collect();
        format!("…{tail}")
    }
}

fn stats_overlay(ctx: &egui::Context, core: &EditorCore, ui: &UiState, rect: Rect) {
    if ui.view.stats {
        let world = core.active_world();
        let text = stats_text(
            ui.frame_ms,
            ui.frame_parts,
            world.len(),
            core.selection.len(),
            ui.render_stats.as_ref(),
        );
        egui::Area::new(egui::Id::unique("viewport_stats"))
            .order(egui::Order::Middle)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(egui::pos2(
                rect.min.x + 8.0,
                rect.max.y
                    - place_palette::bottom_clearance(
                        ui.view_tools.palette_open && !core.is_playing(),
                    ),
            ))
            .interactable(false)
            .show(ctx, |a| {
                overlay_frame().show(a, |a| {
                    a.add(
                        egui::Label::new(
                            RichText::new(text)
                                .monospace()
                                .size(11.5)
                                .color(PALETTE.text),
                        )
                        .extend(),
                    );
                });
            });
    }
}

/// What the edit view shows differently from the game: the render mode when it is not
/// the lit image, and the show flags that differ from the game's view ("Lighting only ·
/// Fog off"). Empty for the game's view.
pub fn view_mode_text(debug_view: u8, flags: &crate::core::show_flags::ShowFlags) -> String {
    let mut parts: Vec<String> = Vec::new();
    let view = ember_runtime::renderer::DebugView::ALL
        .get(usize::from(debug_view))
        .copied()
        .unwrap_or_default();
    if view != ember_runtime::renderer::DebugView::Lit {
        parts.push(debug_view_label(view).to_owned());
    }
    parts.extend(flags.differences());
    parts.join(" · ")
}

/// The local view chip's words: how many objects show and the key that leaves (`keys`,
/// empty when the command has no key).
pub fn local_view_text(shown: usize, keys: &str) -> String {
    let objects = if shown == 1 { "object" } else { "objects" };
    if keys.is_empty() {
        format!("Local view: {shown} {objects}")
    } else {
        format!("Local view: {shown} {objects} · {keys} to leave")
    }
}

/// Chips in the view's top-left corner: the render mode and switched-off features while
/// the view is not the game's look, with a button back to it, so a view left in
/// "Lighting only" or without fog is never mistaken for the final image; and the local
/// view (only a few objects drawn), with a button that leaves it, so isolated objects are
/// never mistaken for a scene that lost the rest.
fn view_mode_chip(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    let text = view_mode_text(ui.view.debug_view, &core.show_flags());
    let local = core
        .local_view_entities()
        .map(|shown| local_view_text(shown.len(), &Command::LocalView.shortcut_text(ctx)));
    if text.is_empty() && local.is_none() {
        return;
    }
    egui::Area::new(egui::Id::unique("viewport_view_mode"))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min + egui::vec2(8.0, 8.0))
        .show(ctx, |a| {
            a.spacing_mut().item_spacing.y = 4.0;
            if !text.is_empty() {
                overlay_frame().show(a, |a| {
                    a.set_max_width((rect.width() * 0.6).max(160.0));
                    a.horizontal(|a| {
                        a.label(RichText::new(icons::EYE).color(PALETTE.accent));
                        a.add(
                            egui::Label::new(RichText::new(&text).size(12.0).color(PALETTE.text))
                                .truncate(),
                        )
                        .on_hover_text(format!(
                            "The view is not showing the final image: {text}. Change it in View › Render mode and View › Show."
                        ));
                        if a.small_button("Reset")
                            .on_hover_text("Back to the lit image with everything the game shows")
                            .clicked()
                        {
                            ui.view.debug_view = 0;
                            core.set_show_flags(crate::core::show_flags::ShowFlags::default());
                        }
                    });
                });
            }
            if let Some(local) = local {
                overlay_frame().show(a, |a| {
                    a.set_max_width((rect.width() * 0.6).max(160.0));
                    a.horizontal(|a| {
                        a.label(RichText::new(icons::CROSSHAIR).color(PALETTE.accent));
                        a.add(
                            egui::Label::new(RichText::new(&local).size(12.0).color(PALETTE.text))
                                .truncate(),
                        )
                        .on_hover_text(
                            "Only the isolated objects are drawn and can be picked; the scene \
                             itself is unchanged (nothing is hidden or saved). Leaving puts the \
                             camera back.",
                        );
                        if a.small_button("Exit")
                            .on_hover_text("Show the whole scene again")
                            .clicked()
                        {
                            commands::run(Command::LocalView, ctx, core, ui);
                        }
                    });
                });
            }
        });
}

/// The frame of the floating scene-view toolbars.
pub(super) fn overlay_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(0x1f, 0x20, 0x24, 225))
        .stroke(Stroke::new(1.0, PALETTE.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(4, 2))
}

/// The axis gizmo in the view's corner: click an axis to look from that
/// side in an orthographic view (the camera ends up on the clicked axis'
/// side), click the centre to switch between perspective and
/// orthographic.
/// Radius of the orientation widget in a view of `rect`: 30 points, 20 in
/// a laptop-sized view.
pub fn orientation_radius(rect: Rect) -> f32 {
    if rect.width() < 1100.0 || rect.height() < 600.0 {
        20.0
    } else {
        30.0
    }
}

/// Where the pan and zoom handles under the orientation widget centred at
/// `center` sit.
pub fn nav_handle_centers(center: Pos2, radius: f32) -> [Pos2; 2] {
    let below = center.y + radius + 8.0 + NAV_HANDLE_RADIUS + 6.0;
    [
        egui::pos2(center.x - NAV_HANDLE_RADIUS - 3.0, below),
        egui::pos2(center.x + NAV_HANDLE_RADIUS + 3.0, below),
    ]
}

/// Radius of the pan and zoom handles under the orientation widget.
const NAV_HANDLE_RADIUS: f32 = 11.0;

/// The screen area the orientation widget centred at `center` covers,
/// with its pan and zoom handles.
pub fn orientation_footprint(center: Pos2, radius: f32) -> Rect {
    let handles = nav_handle_centers(center, radius);
    Rect::from_min_max(
        egui::pos2(center.x - radius - 4.0, center.y - radius - 4.0),
        egui::pos2(
            center.x + radius + 4.0,
            handles[0].y + NAV_HANDLE_RADIUS + 4.0,
        ),
    )
}

/// Where the orientation widget goes in a view of `view`: the top-right
/// corner, moved down below the game-UI elements the edit-mode preview
/// draws there (`hud`, in points: a HUD timer pinned to the corner), so
/// neither covers the other, as Unity keeps its scene gizmo clear of the
/// overlays. When there is no room below them it stays in the corner.
pub fn orientation_center(view: Rect, radius: f32, hud: &[Rect]) -> Pos2 {
    let corner = egui::pos2(view.max.x - radius - 22.0, view.min.y + radius + 22.0);
    let mut center = corner;
    for _ in 0..8 {
        let area = orientation_footprint(center, radius);
        if area.max.y > view.max.y {
            break;
        }
        let Some(bottom) = hud
            .iter()
            .filter(|r| r.intersects(area))
            .map(|r| r.max.y)
            .reduce(f32::max)
        else {
            return center;
        };
        center.y = bottom + radius + 10.0;
    }
    corner
}

/// Screen rects (points) of the game-UI elements that draw something in
/// the edit-mode preview: non-empty texts, images and controls (not empty
/// boxes such as a message text waiting for the game's end). From the
/// preview's last layout.
fn game_ui_rects(core: &EditorCore, ui: &UiState) -> Vec<Rect> {
    use ember_runtime::core::ui::{
        UiButton, UiDropdown, UiImage, UiSlider, UiText, UiTextField, UiToggle,
    };
    let Some(v) = &ui.ui_tools.view else {
        return Vec::new();
    };
    let world = core.active_world();
    let draws = |id: EntityId| match world.get::<UiText>(id) {
        Some(t) => !t.text.trim().is_empty(),
        None => {
            world.has::<UiImage>(id)
                || world.has::<UiButton>(id)
                || world.has::<UiToggle>(id)
                || world.has::<UiSlider>(id)
                || world.has::<UiTextField>(id)
                || world.has::<UiDropdown>(id)
        }
    };
    let l = &v.layout;
    (0..l.nodes.len())
        .filter(|&i| world.contains(l.nodes[i].entity) && draws(l.nodes[i].entity))
        .filter_map(|i| {
            let f = ui_tools::edit_frame(l, i)?;
            let q = f.space.quad(f.rect)?;
            let pts: Vec<Pos2> = q.iter().map(|p| v.map.to_points(*p)).collect();
            let r = Rect::from_points(&pts);
            r.is_finite().then_some(r)
        })
        .collect()
}

/// The orientation widget: click an axis to look along it, the hub toggles
/// orthographic. Dragging it orbits, and the hand and magnifier under it pan
/// and zoom by dragging (Blender's navigation gizmo): the whole camera with
/// the left button alone, for laptops without a middle button and desktops
/// whose window manager takes Alt+drag.
fn orientation_widget(
    u: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    center: Pos2,
    radius: f32,
    view: Rect,
) {
    let rot = core.editor_camera.rotation().inverse();
    // Painted in the view's own layer (like its hit areas), so floating
    // windows such as the documentation viewer cover it.
    let painter = u.painter().clone();
    // Registered before the axes, so a click on an axis still picks it and
    // a drag anywhere on the disc orbits.
    let disc = u
        .interact(
            Rect::from_center_size(center, EVec2::splat((radius + 8.0) * 2.0)),
            u.scope_id().with("orient_disc"),
            Sense::drag(),
        )
        .on_hover_cursor(egui::CursorIcon::Grab);
    let disc_fill = if disc.dragged() {
        Color32::from_white_alpha(40)
    } else if disc.hovered() {
        Color32::from_black_alpha(110)
    } else {
        Color32::from_black_alpha(70)
    };
    painter.circle_filled(center, radius + 8.0, disc_fill);
    let size = Vec2::new(view.width(), view.height());
    if disc.drag_started() {
        ui.view_tools.widget_pivot = Some(view_tools::orbit_pivot(
            &core.editor_camera,
            ui.view_tools.selection_bounds,
            ui.prefs.orbit_selection,
            size,
        ));
    }
    if disc.dragged()
        && let Some(pivot) = ui.view_tools.widget_pivot
    {
        let d = disc.drag_delta();
        core.editor_camera.orbit_around(pivot, Vec2::new(d.x, d.y));
    }
    if disc.drag_stopped() {
        ui.view_tools.widget_pivot = None;
    }
    let [pan_at, zoom_at] = nav_handle_centers(center, radius);
    for (at, icon, tip, pan) in [
        (pan_at, icons::HAND_GRABBING, "Drag to pan the view", true),
        (
            zoom_at,
            icons::MAGNIFYING_GLASS,
            "Drag up or down to zoom",
            false,
        ),
    ] {
        let r = u
            .interact(
                Rect::from_center_size(at, EVec2::splat(NAV_HANDLE_RADIUS * 2.0)),
                u.scope_id().with(("nav_handle", pan)),
                Sense::drag(),
            )
            .on_hover_cursor(if pan {
                egui::CursorIcon::Move
            } else {
                egui::CursorIcon::ResizeVertical
            })
            .on_hover_text(tip);
        let fill = if r.dragged() {
            Color32::from_white_alpha(60)
        } else if r.hovered() {
            Color32::from_black_alpha(130)
        } else {
            Color32::from_black_alpha(80)
        };
        painter.circle_filled(at, NAV_HANDLE_RADIUS, fill);
        painter.text(
            at,
            Align2::CENTER_CENTER,
            icon,
            FontId::proportional(13.0),
            Color32::from_gray(225),
        );
        if r.dragged() {
            let d = r.drag_delta();
            if pan {
                core.editor_camera.pan(Vec2::new(d.x, d.y), view.height());
            } else {
                core.editor_camera.zoom(-d.y / 40.0);
            }
        }
    }
    let mut axes: Vec<(Vec3, &str, Color32)> = vec![
        (Vec3::X, "X", PALETTE.axis_x),
        (Vec3::Y, "Y", PALETTE.axis_y),
        (Vec3::Z, "Z", PALETTE.axis_z),
        (Vec3::NEG_X, "", PALETTE.axis_x),
        (Vec3::NEG_Y, "", PALETTE.axis_y),
        (Vec3::NEG_Z, "", PALETTE.axis_z),
    ];
    // Draw back-to-front.
    axes.sort_by(|a, b| (rot * a.0).z.total_cmp(&(rot * b.0).z));
    let mut clicked: Option<AxisView> = None;
    for (dir, label, color) in axes {
        let v = rot * dir;
        let p = center + egui::vec2(v.x, -v.y) * radius;
        let positive = !label.is_empty();
        if positive {
            painter.line_segment([center, p], Stroke::new(2.0, color));
        }
        let r = if positive { 8.0 } else { 6.0 } * (radius / 30.0).max(0.8);
        let hit = Rect::from_center_size(p, EVec2::splat(r * 2.0));
        let resp = u.interact(
            hit,
            u.scope_id()
                .with(("orient", label, dir.x as i32, dir.y as i32, dir.z as i32)),
            Sense::click(),
        );
        let fill = if resp.hovered() {
            Color32::WHITE
        } else if positive {
            color
        } else {
            color.gamma_multiply(0.45)
        };
        painter.circle(p, r, fill, Stroke::new(1.0, color));
        if positive {
            painter.text(
                p,
                Align2::CENTER_CENTER,
                label,
                FontId::new(10.0, theme::bold_family()),
                Color32::BLACK,
            );
        }
        let Some(view) = AxisView::ALL.into_iter().find(|v| v.side() == dir) else {
            continue;
        };
        let tip = Command::View(ViewCmd::Axis(view));
        if resp.on_hover_text(tip.tip(u.ctx(), tip.label())).clicked() {
            clicked = Some(view);
        }
    }
    // Centre: projection toggle.
    let hub = u.interact(
        Rect::from_center_size(center, EVec2::splat(12.0)),
        u.scope_id().with("orient_hub"),
        Sense::click(),
    );
    let ortho = core.editor_camera.ortho;
    painter.circle(
        center,
        5.0,
        if hub.hovered() {
            Color32::WHITE
        } else {
            Color32::from_gray(if ortho { 210 } else { 90 })
        },
        Stroke::new(1.0, Color32::BLACK),
    );
    if hub
        .on_hover_text(if ortho {
            Command::View(ViewCmd::Perspective).tip(u.ctx(), "Orthographic: click for perspective")
        } else {
            "Perspective: click for orthographic".to_owned()
        })
        .clicked()
    {
        ViewCmd::ToggleOrtho.run(core, ui);
    }
    if let Some(view) = clicked {
        ViewCmd::Axis(view).run(core, ui);
    }
}

/// Builds the 3D overlay lines: grid, selection bounds, colliders, light
/// and camera helpers.
pub fn overlay_lines(
    core: &EditorCore,
    ui: &UiState,
    bounds: &dyn Fn(EntityId) -> Option<(Vec3, Vec3)>,
) -> Vec<DebugLine> {
    overlay_lines_from(core, ui, &core.editor_camera, bounds)
}

/// [`overlay_lines`] for a view through `cam` (a pane of the quad layout:
/// the grid follows each pane's camera).
pub fn overlay_lines_from(
    core: &EditorCore,
    ui: &UiState,
    cam: &crate::camera::EditorCamera,
    bounds: &dyn Fn(EntityId) -> Option<(Vec3, Vec3)>,
) -> Vec<DebugLine> {
    let mut lines = Vec::new();
    let game_view = play_follow::through_game_camera(core, ui);
    if ui.view.grid && !game_view {
        view_tools::grid_lines(
            &mut lines,
            cam,
            core.grid_height(),
            ui.prefs.snap.then_some(ui.prefs.snap_translate),
        );
    }
    if ui.view.character_collision {
        character_lines(&mut lines, core);
    }
    if ui.view.play_collision {
        play_collision_lines(&mut lines, core);
    }
    if game_view {
        return lines;
    }
    // Editor plugins' gizmos (`on_draw_gizmos`, edit mode).
    lines.extend(core.plugin_gizmo_lines().map(|g| DebugLine {
        a: g.a,
        b: g.b,
        color: g.color,
        depth_test: false,
    }));
    // The helpers sit on the poses the viewport shows (a previewed sequence's).
    let world = shown_world(core);
    for &id in core.selection.ids() {
        if !world.contains(id) {
            continue;
        }
        let m = world.global_transform(id).matrix();
        let primary = core.selection.primary() == Some(id);
        let color = if primary {
            Vec4::new(1.0, 0.6, 0.15, 1.0)
        } else {
            Vec4::new(1.0, 0.6, 0.15, 0.55)
        };
        if let Some((min, max)) = bounds(id) {
            box_lines(&mut lines, m, min, max, color);
        }
        // Events: an arrow to every entity a signal of its scripts runs a
        // function on.
        let from = m.w_axis.truncate();
        for (target, _, _) in core.connection_targets(id) {
            if target != id {
                let to = world.global_transform(target).translation();
                connection_arrow(&mut lines, from, to, Vec4::new(0.75, 0.45, 1.0, 0.9));
            }
        }
        if ui.view.colliders {
            for c_id in std::iter::once(id).chain(world.descendants(id)) {
                let mesh = world.get::<MeshCollider>(c_id).map(|m| m.shape.clone());
                let c = world.get::<Collider>(c_id).map(|c| *c);
                if c.is_none() && mesh.is_none() {
                    continue;
                }
                let c = c.unwrap_or_default();
                let cm = world.global_transform(c_id).matrix();
                let col = if c.is_sensor {
                    Vec4::new(0.3, 0.8, 1.0, 0.9)
                } else {
                    Vec4::new(0.25, 1.0, 0.45, 0.9)
                };
                match mesh {
                    // A mesh shape replaces the collider's primitive.
                    Some(shape) => super::inspector_mesh_collider::wire_lines(
                        &mut lines,
                        cm * Mat4::from_rotation_translation(c.rotation.normalize(), c.offset),
                        &shape,
                        col,
                    ),
                    None => collider_lines(&mut lines, cm, &c, col),
                }
            }
        }
        // How far the player jumps, where a jump pad throws it.
        super::jump_gizmos::jump_lines(&mut lines, core, world, id);
        // Light and camera helpers.
        let g = world.global_transform(id);
        let pos = g.translation();
        let fwd = g.to_transform().rotation * Vec3::NEG_Z;
        if world.has::<DirectionalLight>(id) {
            let c = Vec4::new(1.0, 0.85, 0.3, 1.0);
            let (u, v) = fwd.any_orthonormal_pair();
            for k in 0..4 {
                let a = k as f32 * std::f32::consts::FRAC_PI_2;
                let o = pos + (u * a.cos() + v * a.sin()) * 0.4;
                lines.push(line(o, o + fwd * 2.5, c));
            }
            lines.push(line(pos, pos + fwd * 3.0, c));
        }
        if let Some(pl) = world.get::<PointLight>(id).map(|p| *p) {
            let c = Vec4::new(1.0, 0.85, 0.3, 0.8);
            circle_lines(
                &mut lines,
                Mat4::IDENTITY,
                pos,
                Vec3::X,
                Vec3::Y,
                pl.range,
                c,
            );
            circle_lines(
                &mut lines,
                Mat4::IDENTITY,
                pos,
                Vec3::X,
                Vec3::Z,
                pl.range,
                c,
            );
            circle_lines(
                &mut lines,
                Mat4::IDENTITY,
                pos,
                Vec3::Y,
                Vec3::Z,
                pl.range,
                c,
            );
        }
        if let Some(sl) = world.get::<SpotLight>(id).map(|s| *s) {
            spot_lines(&mut lines, pos, fwd, &sl);
        }
        for (a, b, c) in super::inspector_ik::gizmo_lines(world, id) {
            lines.push(line(a, b, c));
        }
        if let Some(al) = world.get::<AreaLight>(id).map(|a| *a) {
            let c = super::lighting_ui::AREA_LIGHT_HELPER_COLOR;
            for (a, b) in super::lighting_ui::area_light_segments(m, &al) {
                lines.push(line(a, b, c));
            }
        }
        if let Some(cam) = world.get::<Camera>(id).map(|c| *c) {
            let rot = g.to_transform().rotation;
            frustum_lines(
                &mut lines,
                pos,
                rot,
                cam.fov_y_degrees.to_radians(),
                16.0 / 9.0,
                0.3,
                3.0,
                Vec4::new(0.6, 0.8, 1.0, 1.0),
            );
        }
        if let Some(a) = world.get::<AudioSource>(id).map(|a| (*a).clone())
            && a.spatial
        {
            circle_lines(
                &mut lines,
                Mat4::IDENTITY,
                pos,
                Vec3::X,
                Vec3::Z,
                a.max_distance,
                Vec4::new(0.8, 0.6, 1.0, 0.7),
            );
        }
        let scale = g.to_transform().scale;
        for b in super::render_tools::volume_boxes(world, id, scale)
            .into_iter()
            .chain(super::lighting_ui::helper_boxes(world, id, scale))
        {
            for (p, q) in super::render_tools::box_segments(m, b.min, b.max, b.dashed) {
                lines.push(line(p, q, b.color));
            }
        }
    }
    lines
}

/// A line from `from` to `to` with an arrowhead at `to`: a signal
/// connection of the selected entity.
pub fn connection_arrow(out: &mut Vec<DebugLine>, from: Vec3, to: Vec3, color: Vec4) {
    let d = to - from;
    let len = d.length();
    if !len.is_finite() || len < 1e-3 {
        return;
    }
    let dir = d / len;
    out.push(line(from, to, color));
    let head = (len * 0.15).min(0.35);
    let (u, v) = dir.any_orthonormal_pair();
    for side in [u, -u, v, -v] {
        out.push(line(to, to - dir * head + side * head * 0.5, color));
    }
}

fn line(a: Vec3, b: Vec3, color: Vec4) -> DebugLine {
    ember_runtime::render::line(a, b, color)
}

/// The cone of a selected spot light: its rim at the range (at most
/// 10 m, so long throws stay readable) and four edges from the light.
fn spot_lines(out: &mut Vec<DebugLine>, pos: Vec3, fwd: Vec3, sl: &SpotLight) {
    let c = Vec4::new(1.0, 0.85, 0.3, 0.9);
    let len = if sl.range.is_finite() {
        sl.range.clamp(0.1, 10.0)
    } else {
        1.0
    };
    let angle = if sl.outer_angle.is_finite() {
        sl.outer_angle.clamp(0.5, 89.0).to_radians()
    } else {
        30f32.to_radians()
    };
    let radius = len * angle.tan();
    let (u, v) = fwd.normalize_or(Vec3::NEG_Z).any_orthonormal_pair();
    let rim = pos + fwd * len;
    circle_lines(out, Mat4::IDENTITY, rim, u, v, radius, c);
    for k in 0..4 {
        let a = k as f32 * std::f32::consts::FRAC_PI_2;
        out.push(line(pos, rim + (u * a.cos() + v * a.sin()) * radius, c));
    }
}

fn box_lines(out: &mut Vec<DebugLine>, m: Mat4, min: Vec3, max: Vec3, color: Vec4) {
    let c = |x: bool, y: bool, z: bool| {
        m.transform_point3(Vec3::new(
            if x { max.x } else { min.x },
            if y { max.y } else { min.y },
            if z { max.z } else { min.z },
        ))
    };
    let edges = [
        ((false, false, false), (true, false, false)),
        ((false, true, false), (true, true, false)),
        ((false, false, true), (true, false, true)),
        ((false, true, true), (true, true, true)),
        ((false, false, false), (false, true, false)),
        ((true, false, false), (true, true, false)),
        ((false, false, true), (false, true, true)),
        ((true, false, true), (true, true, true)),
        ((false, false, false), (false, false, true)),
        ((true, false, false), (true, false, true)),
        ((false, true, false), (false, true, true)),
        ((true, true, false), (true, true, true)),
    ];
    for (a, b) in edges {
        out.push(line(c(a.0, a.1, a.2), c(b.0, b.1, b.2), color));
    }
}

fn circle_lines(
    out: &mut Vec<DebugLine>,
    m: Mat4,
    center: Vec3,
    u: Vec3,
    v: Vec3,
    r: f32,
    color: Vec4,
) {
    let n = 40;
    for i in 0..n {
        let a0 = i as f32 / n as f32 * std::f32::consts::TAU;
        let a1 = (i + 1) as f32 / n as f32 * std::f32::consts::TAU;
        let p0 = center + (u * a0.cos() + v * a0.sin()) * r;
        let p1 = center + (u * a1.cos() + v * a1.sin()) * r;
        out.push(line(m.transform_point3(p0), m.transform_point3(p1), color));
    }
}

#[allow(clippy::too_many_arguments)]
fn frustum_lines(
    out: &mut Vec<DebugLine>,
    pos: Vec3,
    rot: Quat,
    fov_y: f32,
    aspect: f32,
    near: f32,
    far: f32,
    color: Vec4,
) {
    let corners = |d: f32| {
        let h = (fov_y * 0.5).tan() * d;
        let w = h * aspect;
        [
            Vec3::new(-w, -h, -d),
            Vec3::new(w, -h, -d),
            Vec3::new(w, h, -d),
            Vec3::new(-w, h, -d),
        ]
        .map(|c| pos + rot * c)
    };
    let n = corners(near);
    let f = corners(far);
    for i in 0..4 {
        out.push(line(n[i], n[(i + 1) % 4], color));
        out.push(line(f[i], f[(i + 1) % 4], color));
        out.push(line(n[i], f[i], color));
    }
    // "Up" marker.
    let up = rot * Vec3::Y;
    let top = (f[2] + f[3]) * 0.5;
    out.push(line(f[2], top + up * 0.4, color));
    out.push(line(f[3], top + up * 0.4, color));
}

/// The running game's characters as View › Character collision shows
/// them: the collision shape green on walkable ground, orange while
/// sliding, red in the air (grey before the first move), a cross on the
/// ground contact with its normal, and the normal of a wall it touches.
pub fn character_lines(out: &mut Vec<DebugLine>, core: &EditorCore) {
    let Some(play) = &core.play else {
        return;
    };
    let world = &play.sim.state.world;
    for c in core.character_probes() {
        let color = if !c.moved {
            Vec4::new(0.7, 0.7, 0.7, 0.9)
        } else if c.sliding {
            Vec4::new(1.0, 0.6, 0.1, 1.0)
        } else if c.grounded {
            Vec4::new(0.2, 1.0, 0.35, 1.0)
        } else {
            Vec4::new(1.0, 0.25, 0.2, 1.0)
        };
        let m = world.global_transform(c.id).matrix();
        collider_lines(out, m, &c.collider, color);
        if let (Some(p), Some(n)) = (c.ground_point, c.ground_normal) {
            let yellow = Vec4::new(1.0, 0.9, 0.2, 1.0);
            let s = 0.12;
            out.push(line(p - Vec3::X * s, p + Vec3::X * s, yellow));
            out.push(line(p - Vec3::Z * s, p + Vec3::Z * s, yellow));
            out.push(line(p, p + n * 0.5, yellow));
        }
        if let Some(n) = c.wall_normal {
            let centre = m.transform_point3(c.collider.offset);
            connection_arrow(out, centre, centre + n * 0.8, Vec4::new(1.0, 0.3, 0.9, 1.0));
        }
    }
}

/// Colour of a collision shape drawn while playing (see
/// `core::collision_view`): solid green, trigger blue, deadly red.
pub fn collision_role_color(role: crate::core::collision_view::ShapeRole) -> Vec4 {
    use crate::core::collision_view::ShapeRole;
    match role {
        ShapeRole::Solid => Vec4::new(0.25, 1.0, 0.45, 0.9),
        ShapeRole::Trigger => Vec4::new(0.3, 0.75, 1.0, 0.9),
        ShapeRole::Deadly => Vec4::new(1.0, 0.2, 0.15, 1.0),
    }
}

/// Every collider of the running game (View › Collision shapes while
/// playing), coloured by what touching it does.
pub fn play_collision_lines(out: &mut Vec<DebugLine>, core: &EditorCore) {
    let Some(play) = &core.play else {
        return;
    };
    let world = &play.sim.state.world;
    for s in core.collision_shapes() {
        let color = collision_role_color(s.role);
        let mesh = s
            .mesh
            .then(|| world.get::<MeshCollider>(s.id).map(|m| m.shape.clone()))
            .flatten();
        match mesh {
            Some(shape) => super::inspector_mesh_collider::wire_lines(
                out,
                s.matrix
                    * Mat4::from_rotation_translation(
                        s.collider.rotation.normalize(),
                        s.collider.offset,
                    ),
                &shape,
                color,
            ),
            None => collider_lines(out, s.matrix, &s.collider, color),
        }
    }
}

fn collider_lines(out: &mut Vec<DebugLine>, m: Mat4, c: &Collider, color: Vec4) {
    let o = c.offset;
    match c.shape {
        ColliderShape::Box { half_extents } => {
            box_lines(out, m, o - half_extents, o + half_extents, color)
        }
        ColliderShape::Sphere { radius } => {
            circle_lines(out, m, o, Vec3::X, Vec3::Y, radius, color);
            circle_lines(out, m, o, Vec3::X, Vec3::Z, radius, color);
            circle_lines(out, m, o, Vec3::Y, Vec3::Z, radius, color);
        }
        ColliderShape::Capsule {
            half_height,
            radius,
        }
        | ColliderShape::Cylinder {
            half_height,
            radius,
        } => {
            for y in [-half_height, half_height] {
                circle_lines(out, m, o + Vec3::Y * y, Vec3::X, Vec3::Z, radius, color);
            }
            for d in [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z] {
                out.push(line(
                    m.transform_point3(o + d * radius - Vec3::Y * half_height),
                    m.transform_point3(o + d * radius + Vec3::Y * half_height),
                    color,
                ));
            }
            if matches!(c.shape, ColliderShape::Capsule { .. }) {
                circle_lines(
                    out,
                    m,
                    o + Vec3::Y * half_height,
                    Vec3::X,
                    Vec3::Y,
                    radius,
                    color,
                );
                circle_lines(
                    out,
                    m,
                    o - Vec3::Y * half_height,
                    Vec3::X,
                    Vec3::Y,
                    radius,
                    color,
                );
                circle_lines(
                    out,
                    m,
                    o + Vec3::Y * half_height,
                    Vec3::Z,
                    Vec3::Y,
                    radius,
                    color,
                );
                circle_lines(
                    out,
                    m,
                    o - Vec3::Y * half_height,
                    Vec3::Z,
                    Vec3::Y,
                    radius,
                    color,
                );
            }
        }
        #[allow(unreachable_patterns)]
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_control_hint_shows_when_play_starts_then_fades_out_of_the_way() {
        use super::{CONTROL_HINT_SECONDS, control_hint_alpha};
        let mut since = None;
        // Not playing (or the game has the input): no hint.
        assert_eq!(control_hint_alpha(&mut since, false, 10.0), 0.0);
        // Play starts: full, for a few seconds.
        assert_eq!(control_hint_alpha(&mut since, true, 20.0), 1.0);
        assert_eq!(control_hint_alpha(&mut since, true, 22.0), 1.0);
        // Then it fades and is gone, so captures of the game do not carry it.
        let fading = control_hint_alpha(&mut since, true, 20.0 + CONTROL_HINT_SECONDS + 0.3);
        assert!(fading > 0.0 && fading < 1.0, "{fading}");
        assert_eq!(control_hint_alpha(&mut since, true, 40.0), 0.0);
        // The game lets go of the input (Esc): it shows again.
        assert_eq!(control_hint_alpha(&mut since, false, 50.0), 0.0);
        assert_eq!(control_hint_alpha(&mut since, true, 51.0), 1.0);
    }

    #[test]
    fn the_stats_overlay_lists_details_under_their_group() {
        use ember_runtime::renderer::{FrameStats, GPU_PASS_GROUPS, PassTiming};
        let passes = GPU_PASS_GROUPS
            .iter()
            .map(|name| PassTiming { name, ms: 1.0 })
            .collect();
        let stats = FrameStats {
            gpu_passes: Some(passes),
            gpu_details: Some(vec![
                PassTiming {
                    name: "Shadow cascade 1",
                    ms: 0.25,
                },
                PassTiming {
                    name: "Transparent draws",
                    ms: 0.5,
                },
            ]),
            ..FrameStats::default()
        };
        let text = stats_text(16.0, [1.0, 2.0, 3.0], 3, 0, Some(&stats));
        let lines: Vec<&str> = text.lines().collect();
        let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
        assert_eq!(at("Shadow cascade 1"), at("Shadows") + 1, "{text}");
        assert_eq!(
            at("Transparent draws"),
            at("Opaque & transparent") + 1,
            "{text}"
        );
        assert!(
            lines[at("Shadow cascade 1")].starts_with("    "),
            "indented: {text}"
        );
    }

    #[test]
    fn the_stats_overlay_lists_the_costliest_draws() {
        use ember_runtime::renderer::{DrawTiming, FrameStats, GPU_PASS_GROUPS, PassTiming};
        let passes = GPU_PASS_GROUPS
            .iter()
            .map(|name| PassTiming { name, ms: 1.0 })
            .collect();
        let draw = |label: &str, ms: f32, transparent: bool| DrawTiming {
            mesh: ember_runtime::renderer::MeshHandle::NONE,
            label: label.to_owned(),
            instances: 64,
            triangles: 2_500_000,
            transparent,
            ms,
        };
        let mut draws = vec![
            draw("models/some/very/long/path/crate.glb: Lid", 0.8, false),
            draw("Cube", 0.1, true),
        ];
        draws.extend((0..10).map(|i| draw(&format!("Rock{i}"), 0.01, false)));
        let stats = FrameStats {
            gpu_passes: Some(passes),
            gpu_draws: Some(draws),
            ..FrameStats::default()
        };
        let text = stats_text(16.0, [1.0, 2.0, 3.0], 3, 0, Some(&stats));
        let lines: Vec<&str> = text.lines().collect();
        let head = lines
            .iter()
            .position(|l| *l == "Costliest draws")
            .expect(&text);
        assert!(lines[head + 1].starts_with("  …") && lines[head + 1].contains("crate.glb: Lid"));
        assert!(lines[head + 1].trim_end().ends_with("0.80"), "{text}");
        assert!(lines[head + 2].contains("×64 · 2.50M tris"), "{text}");
        assert!(lines[head + 4].contains("(blend)"), "{text}");
        assert_eq!(
            lines.len() - head - 1,
            2 * OVERLAY_DRAWS,
            "only the costliest: {text}"
        );
        // Asked for, nothing measured yet.
        let stats = FrameStats {
            gpu_draws: Some(Vec::new()),
            ..FrameStats::default()
        };
        let text = stats_text(16.0, [1.0, 2.0, 3.0], 3, 0, Some(&stats));
        assert!(text.contains("(none timed yet)"), "{text}");
        assert_eq!(shorten("Cube", 22), "Cube");
        assert_eq!(shorten("abcdefgh", 5).chars().count(), 5);
    }

    #[test]
    fn gpu_timing_runs_only_while_the_overlay_shows() {
        use ember_runtime::renderer::GpuTiming;
        assert_eq!(stats_timing(true), GpuTiming::On);
        assert_eq!(stats_timing(false), GpuTiming::Off);
    }

    #[test]
    fn hint_badges_keep_clear_of_the_statistics_box() {
        let view = Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(1000.0, 500.0));
        let size = egui::vec2(480.0, 24.0);
        let plain = badge_rect(view, size, false);
        assert_eq!(plain.center().x, view.center().x);
        // Wide view: slides right beside the box.
        let beside = badge_rect(view, size, true);
        assert!(beside.min.x >= view.min.x + STATS_BOX.x);
        assert_eq!(beside.center().y, plain.center().y);
        // Narrow view: lifts above it.
        let narrow = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let above = badge_rect(narrow, size, true);
        assert!(above.max.y <= narrow.max.y - STATS_BOX.y + 12.0 + 1e-3);
        // A short badge that already clears the box stays centred.
        let short = badge_rect(view, egui::vec2(100.0, 24.0), true);
        assert_eq!(short.center().x, view.center().x);
    }

    use super::*;

    #[test]
    fn the_orientation_widget_moves_below_a_hud_in_its_corner() {
        let view = Rect::from_min_size(egui::pos2(200.0, 100.0), egui::vec2(800.0, 500.0));
        let r = orientation_radius(view);
        let corner = orientation_center(view, r, &[]);
        assert_eq!(corner, egui::pos2(1000.0 - r - 22.0, 100.0 + r + 22.0));
        // A score at the left does not move it.
        let score = Rect::from_min_size(egui::pos2(220.0, 110.0), egui::vec2(300.0, 40.0));
        assert_eq!(orientation_center(view, r, &[score]), corner);
        // A timer in the corner: the widget goes below it, clear of it.
        let timer = Rect::from_min_max(egui::pos2(880.0, 110.0), egui::pos2(990.0, 150.0));
        let c = orientation_center(view, r, &[score, timer]);
        assert!(c.y > corner.y);
        assert!(!orientation_footprint(c, r).intersects(timer));
        assert!(orientation_footprint(c, r).max.y <= view.max.y);
        // No room below (a full-height panel at the right): stays put.
        let side = Rect::from_min_max(egui::pos2(900.0, 100.0), egui::pos2(1000.0, 600.0));
        assert_eq!(orientation_center(view, r, &[side]), corner);
    }

    #[test]
    fn the_ui_button_names_its_state() {
        assert_eq!(game_ui_button(false, false).0, "hidden");
        assert_eq!(game_ui_button(false, true).0, "editing");
        assert_eq!(game_ui_button(true, false).0, "on");
        assert_eq!(game_ui_button(true, true).0, "on");
        assert!(
            game_ui_button(false, false)
                .1
                .contains("Click to always show")
        );
    }

    #[test]
    fn regaining_game_input_does_not_jump_the_camera() {
        let dir = tempfile::tempdir().unwrap();
        ember_runtime::core::project::create_project(dir.path(), "Look").unwrap();
        let mut core = EditorCore::open(dir.path(), false).unwrap();
        core.set_audio_enabled(false);
        core.start_play().unwrap();
        let mut ui = UiState::default();
        capture_game_input(&mut core, &mut ui);
        assert!(ui.game_input);
        fn input(core: &mut EditorCore) -> &mut ember_runtime::core::input::InputState {
            &mut core.play.as_mut().unwrap().sim.state.input
        }
        input(&mut core).set_mouse_position(Vec2::new(10.0, 10.0));
        input(&mut core).press_key(Key::W);
        input(&mut core).end_frame();
        release_game_input(&mut core, &mut ui);
        assert!(!ui.game_input);
        assert!(input(&mut core).keys_down().is_empty(), "keys released");
        input(&mut core).end_frame();
        capture_game_input(&mut core, &mut ui);
        input(&mut core).set_mouse_position(Vec2::new(900.0, 400.0));
        assert_eq!(input(&mut core).mouse_delta(), Vec2::ZERO);
        // Capturing again without a release forgets the position too.
        input(&mut core).end_frame();
        capture_game_input(&mut core, &mut ui);
        input(&mut core).set_mouse_position(Vec2::new(5.0, 5.0));
        assert_eq!(input(&mut core).mouse_delta(), Vec2::ZERO);
    }

    #[test]
    fn the_view_names_what_differs_from_the_game() {
        use crate::core::show_flags::ShowFlags;
        let game = ShowFlags::default();
        assert_eq!(view_mode_text(0, &game), "");
        let lighting = ember_runtime::renderer::DebugView::ALL
            .iter()
            .position(|v| *v == ember_runtime::renderer::DebugView::LightingOnly)
            .unwrap() as u8;
        let no_fog = ShowFlags { fog: false, ..game };
        assert_eq!(
            view_mode_text(lighting, &no_fog),
            format!(
                "{} · Fog off",
                debug_view_label(ember_runtime::renderer::DebugView::LightingOnly)
            )
        );
        assert_eq!(
            view_mode_text(200, &game),
            "",
            "unknown modes are the lit image"
        );
    }

    #[test]
    fn the_local_view_chip_says_how_much_shows_and_how_to_leave() {
        assert_eq!(
            local_view_text(1, "Shift+H"),
            "Local view: 1 object · Shift+H to leave"
        );
        assert_eq!(local_view_text(3, ""), "Local view: 3 objects");
    }

    #[test]
    fn every_render_mode_has_a_distinct_label() {
        let labels: Vec<&str> = ember_runtime::renderer::DebugView::ALL
            .iter()
            .map(|v| debug_view_label(*v))
            .collect();
        for (i, a) in labels.iter().enumerate() {
            assert!(!labels[i + 1..].contains(a), "{a}");
        }
        assert!(ember_runtime::renderer::DebugView::ALL.len() <= u8::MAX as usize);
    }

    #[test]
    fn icons_for_scene_objects() {
        let mut w = World::new();
        let c = w.spawn_named("cam");
        w.insert(c, Camera::default()).unwrap();
        let l = w.spawn_named("sun");
        w.insert(l, DirectionalLight::default()).unwrap();
        let a = w.spawn_named("panel");
        w.insert(a, AreaLight::default()).unwrap();
        let e = w.spawn_named("empty");
        let ids: Vec<EntityId> = icon_entities(&w).into_iter().map(|(i, _, _)| i).collect();
        assert_eq!(ids, vec![c, l, a]);
        assert!(!ids.contains(&e));
    }

    #[test]
    fn overlay_lines_cover_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let sun = core.world.find_by_name("Sun").unwrap();
        core.selection.set(Some(sun));
        let n_sel = overlay_lines(&core, &ui, &|_| None).len();
        ui.view.grid = false;
        let n_no_grid = overlay_lines(&core, &ui, &|_| None).len();
        assert!(n_no_grid > 0, "sun helper drawn");
        assert!(n_sel > n_no_grid, "grid adds lines");
        let cam = core.world.find_by_name("Main Camera").unwrap();
        core.selection.set(Some(cam));
        assert!(
            overlay_lines(&core, &ui, &|_| None).len() >= 12,
            "frustum drawn"
        );
    }
}

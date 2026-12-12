//! The scatter brush of the scene view: paint prefab instances onto the
//! surfaces under the cursor, Shift to erase, with a panel for the brush
//! settings (prefabs, radius, density, random turn and size, align to the
//! surface). Started from the Place strip or Tools › Scatter Props.
//!
//! The scattering itself is [`EditorCore::scatter_dab`] /
//! [`EditorCore::scatter_erase_dab`]; this module turns a drag into a
//! stroke (a dab every half radius the cursor travels) wrapped in one long
//! edit, so a stroke is one undo step, and draws the brush on the surface.

use egui::{Color32, Pos2, Rect, RichText, Stroke};
use ember_runtime::core::EntityId;
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::renderer::CameraDesc;

use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets;
use crate::camera::{screen_ray, world_to_screen};
use crate::core::EditorCore;
use crate::core::scatter::{ScatterSettings, ScatterStroke, ScatterSurfaces, is_scatter_folder};

/// The brush's state.
#[derive(Clone, Debug)]
pub struct ScatterToolState {
    /// The brush is active (clicks paint instead of selecting).
    pub on: bool,
    /// Brush settings.
    pub settings: ScatterSettings,
    /// The stroke being painted (an undo step is open meanwhile).
    stroke: Option<ScatterStroke>,
    /// The stroke erases.
    erasing: bool,
    /// Where the last dab of the stroke went.
    last_dab: Option<Vec3>,
    /// The surface point and normal under the cursor.
    pub hover: Option<(Vec3, Vec3)>,
    /// Seed of the next stroke.
    seed: u64,
}

impl Default for ScatterToolState {
    fn default() -> Self {
        Self {
            on: false,
            // The brush starts with the filters a level designer expects:
            // it paints what the stroke starts on, never up walls or into
            // other objects (RPC strokes keep the permissive defaults).
            settings: ScatterSettings {
                surfaces: ScatterSurfaces::StrokeStart,
                max_slope: 45.0,
                avoid_overlaps: true,
                ..ScatterSettings::default()
            },
            stroke: None,
            erasing: false,
            last_dab: None,
            hover: None,
            seed: 0,
        }
    }
}

/// Turns the brush on (with the armed prefab, else the first one of the
/// project, when none is picked yet) or off.
pub fn toggle(core: &mut EditorCore, ui: &mut UiState) {
    if ui.view_tools.scatter.on {
        stop(core, ui);
        ui.status("Scatter brush off");
        return;
    }
    if ui.view_tools.scatter.settings.prefabs.is_empty() {
        super::assets::refresh(core, ui, false);
        let armed = match &ui.view_tools.placing {
            Some(super::place_palette::PaletteItem::Prefab(p)) => Some(p.clone()),
            _ => None,
        };
        let first = super::place_palette::prefabs(&ui.assets.files)
            .into_iter()
            .next();
        if let Some(p) = armed.or(first) {
            ui.view_tools.scatter.settings.prefabs = vec![p];
        }
    }
    let t = &mut ui.view_tools;
    t.scatter.on = true;
    t.placing = None;
    t.ruler_on = false;
    t.ruler = None;
    t.palette_open = true;
    if ui.view_tools.scatter.settings.prefabs.is_empty() {
        ui.status(
            "Scatter brush: no prefabs yet — right-click an object → Create Prefab, then pick it in the brush panel",
        );
    } else {
        ui.status("Scatter brush: drag to paint props, Shift+drag to erase, Esc to stop");
    }
}

/// Turns the brush off, closing a stroke in progress.
pub fn stop(core: &mut EditorCore, ui: &mut UiState) {
    end_stroke(core, ui);
    ui.view_tools.scatter.on = false;
    ui.view_tools.scatter.hover = None;
}

/// Closes a stroke left open when the brush was turned off elsewhere
/// (Esc, arming a piece); called every frame by the scene view.
pub fn settle(core: &mut EditorCore, ui: &mut UiState) {
    if !ui.view_tools.scatter.on {
        end_stroke(core, ui);
        ui.view_tools.scatter.hover = None;
    }
}

/// Closes the stroke in progress (its undo step) and reports it.
fn end_stroke(core: &mut EditorCore, ui: &mut UiState) {
    let Some(stroke) = ui.view_tools.scatter.stroke.take() else {
        return;
    };
    ui.view_tools.scatter.last_dab = None;
    core.end_edit();
    if ui.view_tools.scatter.erasing {
        ui.status(format!("Erased {} scattered props", stroke.erased));
    } else {
        ui.status(format!(
            "Scattered {} props into \"{}\"",
            stroke.placed.len(),
            crate::core::scatter::folder_name(&stroke.settings)
        ));
    }
}

/// The scatter folders (the brush looks through what it painted).
fn folders(core: &EditorCore) -> Vec<EntityId> {
    let w = core.active_world();
    w.entities()
        .into_iter()
        .filter(|&e| is_scatter_folder(w, e))
        .collect()
}

/// One dab at `at` (surface point, normal) of the current stroke.
fn dab(core: &mut EditorCore, ui: &mut UiState, at: (Vec3, Vec3)) {
    let Some(mut stroke) = ui.view_tools.scatter.stroke.take() else {
        return;
    };
    let r = if ui.view_tools.scatter.erasing {
        core.scatter_erase_dab(&mut stroke, at.0, at.1)
    } else {
        core.scatter_dab(&mut stroke, at.0, at.1)
    };
    ui.view_tools.scatter.stroke = Some(stroke);
    ui.view_tools.scatter.last_dab = Some(at.0);
    if let Err(e) = r {
        ui.error(e.to_string());
        end_stroke(core, ui);
    }
}

/// Does the cursor travelling from `last` to `now` call for a new dab of a
/// brush of `radius`? Every half radius, so the discs overlap.
pub fn next_dab_due(last: Option<Vec3>, now: Vec3, radius: f32) -> bool {
    last.is_none_or(|l| l.distance(now) >= radius * 0.5)
}

/// Scene-view input while the brush is on: a press starts a stroke (Shift:
/// erasing), dragging adds dabs, the release ends it. Returns `true` while
/// the brush is on (clicks then paint instead of selecting).
#[allow(clippy::too_many_arguments)]
pub fn input(
    core: &mut EditorCore,
    ui: &mut UiState,
    response: &egui::Response,
    cam: &CameraDesc,
    viewport: Vec2,
    to_local: impl Fn(Pos2) -> Vec2,
    pointer: Option<Pos2>,
    shift: bool,
) -> bool {
    if !ui.view_tools.scatter.on || core.is_playing() {
        end_stroke(core, ui);
        return false;
    }
    let skip = folders(core);
    ui.view_tools.scatter.hover = pointer.and_then(|p| {
        let (o, d) = screen_ray(cam, to_local(p), viewport);
        core.raycast_surface(o, d, &skip, true)
            .map(|h| (h.point, h.normal))
    });
    let down = response.ctx.input(|i| i.pointer.primary_down());
    let pressed = response.hovered() && response.ctx.input(|i| i.pointer.primary_pressed());
    if pressed
        && ui.view_tools.scatter.stroke.is_none()
        && let Some(at) = ui.view_tools.scatter.hover
    {
        let seed = ui.view_tools.scatter.seed;
        ui.view_tools.scatter.seed = seed.wrapping_add(1);
        match ScatterStroke::new(&ui.view_tools.scatter.settings, seed) {
            Ok(stroke) => {
                let erasing = shift;
                core.begin_edit(&crate::core::scatter::stroke_label(
                    &stroke.settings,
                    erasing,
                ));
                let s = &mut ui.view_tools.scatter;
                s.erasing = erasing;
                s.stroke = Some(stroke);
                s.last_dab = None;
                dab(core, ui, at);
            }
            Err(e) => ui.error(e.to_string()),
        }
    } else if down && ui.view_tools.scatter.stroke.is_some() {
        if let Some(at) = ui.view_tools.scatter.hover
            && next_dab_due(
                ui.view_tools.scatter.last_dab,
                at.0,
                ui.view_tools.scatter.settings.radius,
            )
        {
            dab(core, ui, at);
        }
    } else if !down {
        end_stroke(core, ui);
    }
    true
}

/// Draws the brush: a ring on the surface under the cursor (green paints,
/// red erases) with a dot in the middle.
pub fn draw(painter: &egui::Painter, ui: &UiState, cam: &CameraDesc, rect: Rect, shift: bool) {
    let s = &ui.view_tools.scatter;
    let (true, Some((p, n))) = (s.on, s.hover) else {
        return;
    };
    let size = Vec2::new(rect.width(), rect.height());
    let to_screen = |q: Vec3| {
        world_to_screen(cam, q, size).map(|v| Pos2::new(v.x + rect.min.x, v.y + rect.min.y))
    };
    let erasing = s.stroke.as_ref().map_or(shift, |_| s.erasing);
    let color = if erasing {
        Color32::from_rgb(255, 90, 90)
    } else {
        Color32::from_rgb(110, 230, 140)
    };
    let a = if n.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let u = n.cross(a).normalize_or_zero();
    let v = n.cross(u);
    let r = s.settings.radius;
    let ring: Vec<Pos2> = (0..=64)
        .filter_map(|i| {
            let t = i as f32 / 64.0 * std::f32::consts::TAU;
            to_screen(p + n * 0.03 + (u * t.cos() + v * t.sin()) * r)
        })
        .collect();
    if ring.len() > 2 {
        painter.add(egui::Shape::line(ring, Stroke::new(2.0, color)));
    }
    if let Some(c) = to_screen(p) {
        painter.circle_filled(c, 3.0, color);
    }
}

/// The brush settings panel over the top-left of the view `rect` while the
/// brush is on.
pub fn panel(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    if !ui.view_tools.scatter.on || core.is_playing() {
        return;
    }
    let prefabs = super::place_palette::prefabs(&ui.assets.files);
    let mut close = false;
    let area = egui::Area::new(egui::Id::unique("scatter_panel"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.left_top() + egui::vec2(8.0, 44.0))
        .show(ctx, |a| {
            super::viewport::overlay_frame().show(a, |a| {
                a.set_max_width(250.0);
                a.horizontal(|a| {
                    a.label(RichText::new(format!("{}  Scatter", icons::PAINT_BRUSH)).strong());
                    a.with_layout(egui::Layout::right_to_left(egui::Align::Center), |a| {
                        if widgets::icon_toggle(a, false, icons::X, "Stop scattering (Esc)")
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                // Short views scroll the settings instead of running them
                // under the Place strip.
                let body_max = (rect.height() - 120.0).max(120.0);
                egui::ScrollArea::vertical()
                    .id_salt("scatter_body")
                    .max_height(body_max)
                    .show(a, |a| {
                        // Unchecked boxes must show against the scene behind the
                        // panel.
                        a.visuals_mut().widgets.inactive.bg_stroke =
                            Stroke::new(1.0, PALETTE.text_dim);
                        let s = &mut ui.view_tools.scatter.settings;
                        prefab_list(a, s, &prefabs);
                        egui::Grid::new("scatter_settings")
                            .num_columns(2)
                            .spacing([8.0, 3.0])
                            .show(a, |a| {
                                a.label("Radius");
                                a.add(
                                    egui::Slider::new(&mut s.radius, 0.25..=30.0)
                                        .suffix(" m")
                                        .logarithmic(true),
                                );
                                a.end_row();
                                a.label("Density");
                                a.add(
                                    egui::Slider::new(&mut s.density, 0.02..=5.0)
                                        .suffix(" /m²")
                                        .logarithmic(true),
                                )
                                .on_hover_text(format!(
                                    "Props per square metre; they also keep about {:.1} m apart. \
                                     About {} per dab at this radius.",
                                    s.spacing(),
                                    s.per_dab()
                                ));
                                a.end_row();
                                a.label("Size");
                                a.horizontal(|a| {
                                    a.add(
                                        egui::DragValue::new(&mut s.scale_min)
                                            .speed(0.01)
                                            .range(0.01..=100.0),
                                    );
                                    a.label("to");
                                    a.add(
                                        egui::DragValue::new(&mut s.scale_max)
                                            .speed(0.01)
                                            .range(0.01..=100.0),
                                    );
                                });
                                if s.scale_max < s.scale_min {
                                    s.scale_max = s.scale_min;
                                }
                                a.end_row();
                            });
                        egui::Grid::new("scatter_filters")
                            .num_columns(2)
                            .spacing([8.0, 3.0])
                            .show(a, |a| {
                                a.label("Paint on")
                                    .on_hover_text("Which surfaces get props");
                                egui::ComboBox::from_id_salt("scatter_surfaces")
                                    .selected_text(s.surfaces.label())
                                    .width(150.0)
                                    .show_ui(a, |m| {
                                        for c in ScatterSurfaces::ALL {
                                            m.selectable_value(&mut s.surfaces, c, c.label());
                                        }
                                    });
                                a.end_row();
                                a.label("Max slope");
                                a.add(egui::Slider::new(&mut s.max_slope, 0.0..=90.0).suffix("°"))
                                    .on_hover_text("Steeper surfaces get no props (90°: any)");
                                a.end_row();
                            });
                        a.checkbox(&mut s.avoid_overlaps, "Avoid overlapping objects")
                            .on_hover_text(
                                "Skip spots where a prop would poke into a wall or another prop",
                            );
                        a.horizontal(|a| {
                            a.checkbox(&mut s.random_rotation, "Random turn")
                                .on_hover_text("Turn each prop a random amount about its up axis");
                            a.checkbox(&mut s.align_to_normal, "Align to surface");
                        });
                        a.label(
                            RichText::new("Drag to paint · Shift+drag to erase · Esc to stop")
                                .small()
                                .color(PALETTE.text_dim),
                        );
                    });
            });
        });
    super::focus::record_scene_overlay(ui, area.response.layer_id);
    if close {
        stop(core, ui);
    }
}

/// Rows of the brush's prefab list: every prefab of the project, the
/// ticked ones highlighted with a check, so what the brush paints is
/// plain to see (a click ticks or unticks).
fn prefab_list(a: &mut egui::Ui, s: &mut ScatterSettings, prefabs: &[String]) {
    let ticked = prefabs.iter().filter(|p| s.prefabs.contains(p)).count();
    a.label(
        RichText::new(format!(
            "{}  Prefabs · {ticked} of {} painted",
            icons::PACKAGE,
            prefabs.len()
        ))
        .color(PALETTE.text_dim),
    );
    if prefabs.is_empty() {
        a.label(
            RichText::new("No prefabs yet: right-click an object → Create Prefab")
                .small()
                .color(PALETTE.text_dim),
        );
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt("scatter_prefabs")
        .max_height(3.5 * 20.0)
        .show(a, |a| {
            for path in prefabs {
                let on = s.prefabs.contains(path);
                let (rect, r) = a.allocate_exact_size(
                    egui::vec2(a.available_width(), 20.0),
                    egui::Sense::click(),
                );
                let fill = if on {
                    PALETTE.accent_bg
                } else if r.hovered() {
                    PALETTE.bg_hover
                } else {
                    Color32::TRANSPARENT
                };
                a.painter().rect_filled(rect, 3.0, fill);
                let (icon, icon_color) = if on {
                    (icons::CHECK, PALETTE.accent)
                } else {
                    (icons::SQUARE, PALETTE.text_dim)
                };
                let font = egui::TextStyle::Body.resolve(a.style());
                a.painter().text(
                    rect.left_center() + egui::vec2(6.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    icon,
                    font.clone(),
                    icon_color,
                );
                a.painter().text(
                    rect.left_center() + egui::vec2(26.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    super::commands::file_title(path),
                    font,
                    if on { PALETTE.text } else { PALETTE.text_dim },
                );
                let r = r.on_hover_text(if on {
                    format!("{path}\nPainted — click to leave it out")
                } else {
                    format!("{path}\nClick to paint it too")
                });
                if r.clicked() {
                    if on {
                        s.prefabs.retain(|p| p != path);
                    } else {
                        s.prefabs.push(path.clone());
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{MeshRenderer, Primitive};

    #[test]
    fn dabs_come_every_half_radius() {
        assert!(next_dab_due(None, Vec3::ZERO, 2.0));
        assert!(!next_dab_due(Some(Vec3::ZERO), Vec3::X * 0.9, 2.0));
        assert!(next_dab_due(Some(Vec3::ZERO), Vec3::X, 2.0));
    }

    #[test]
    fn toggling_picks_a_prefab_and_a_stroke_is_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let rock = core.create_entity("Rock", None, None).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                rock,
                MeshRenderer::primitive(Primitive::Cube, Default::default()),
            )
            .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        let path = core.create_prefab(rock, "prefabs/rock.prefab.ron").unwrap();
        let mut ui = UiState::default();
        toggle(&mut core, &mut ui);
        assert!(ui.view_tools.scatter.on);
        assert_eq!(ui.view_tools.scatter.settings.prefabs, vec![path]);
        assert!(ui.view_tools.palette_open);
        // A stroke of three dabs, closed by stopping the brush.
        let undo = core.history.undo_len();
        let stroke = ScatterStroke::new(&ui.view_tools.scatter.settings, 1).unwrap();
        core.begin_edit("Scatter");
        ui.view_tools.scatter.stroke = Some(stroke);
        for x in [10.0, 12.0, 14.0] {
            dab(&mut core, &mut ui, (Vec3::new(x, 0.0, 0.0), Vec3::Y));
        }
        stop(&mut core, &mut ui);
        assert!(!ui.view_tools.scatter.on);
        assert_eq!(core.history.undo_len(), undo + 1);
        assert!(!crate::core::scatter::scattered(&core.world).is_empty());
        toggle(&mut core, &mut ui);
        toggle(&mut core, &mut ui);
        assert!(!ui.view_tools.scatter.on);
    }
}

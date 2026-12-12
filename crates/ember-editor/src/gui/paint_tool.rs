//! The mesh paint tool of the scene view: paint vertex colours or a texture onto the
//! selected objects with a brush, like Unreal's mesh paint mode. Started from Tools ›
//! Paint Mesh (or the command palette); a panel holds the brush (colour, erase colour,
//! channels, radius, strength, falloff, front faces only), the target (vertex colours or
//! one of the objects' textures, with New texture), Fill and Clear.
//!
//! The painting itself is [`crate::core::paint`]; this module turns a drag over a
//! selected object into a stroke (a dab every quarter radius the cursor travels), so a
//! stroke is one undo step, Shift+drag erases, Ctrl+click picks the colour under the
//! cursor, and it draws the brush on the surface. Clicks off the selected objects select
//! as usual, so picking what to paint needs no other mode.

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
use crate::core::paint::{
    Falloff, PaintBrush, PaintMode, PaintStroke, PaintableTexture, TEXTURE_SIZES, TextureSlot,
};

/// The paint tool's state.
#[derive(Clone, Debug)]
pub struct PaintToolState {
    /// The tool is active (drags on the selection paint instead of selecting).
    pub on: bool,
    /// Vertex colours or a texture.
    pub mode: PaintMode,
    /// The texture painted in texture mode.
    pub texture: Option<String>,
    /// The brush.
    pub brush: PaintBrush,
    /// The stroke being painted.
    stroke: Option<PaintStroke>,
    /// Where the last dab went.
    last_dab: Option<Vec3>,
    /// The surface under the cursor on a painted object: point, normal, view direction.
    pub hover: Option<(Vec3, Vec3, Vec3, EntityId)>,
    /// The slot New texture fills.
    pub new_slot: String,
    /// The size New texture makes.
    pub new_size: u32,
}

impl Default for PaintToolState {
    fn default() -> Self {
        Self {
            on: false,
            mode: PaintMode::Vertex,
            texture: None,
            brush: PaintBrush::default(),
            stroke: None,
            last_dab: None,
            hover: None,
            new_slot: "base_color".into(),
            new_size: TEXTURE_SIZES[2],
        }
    }
}

/// Turns the tool on or off.
pub fn toggle(core: &mut EditorCore, ui: &mut UiState) {
    if ui.view_tools.paint.on {
        stop(core, ui);
        ui.status("Paint tool off");
        return;
    }
    if core.is_playing() {
        ui.status("Stop the game to paint");
        return;
    }
    super::scatter_tool::stop(core, ui);
    let t = &mut ui.view_tools;
    t.paint.on = true;
    t.placing = None;
    t.ruler_on = false;
    t.ruler = None;
    if core.paint_targets().is_empty() {
        ui.status("Paint: click the objects to paint, then drag over them (Esc to stop)");
    } else {
        ui.status(
            "Paint: drag to paint, Shift+drag to erase, Ctrl+click picks a colour, Esc to stop",
        );
    }
}

/// Turns the tool off, closing a stroke in progress.
pub fn stop(core: &mut EditorCore, ui: &mut UiState) {
    end_stroke(core, ui);
    ui.view_tools.paint.on = false;
    ui.view_tools.paint.hover = None;
}

/// Closes a stroke left open when the tool was turned off elsewhere (Esc, play);
/// called every frame by the scene view.
pub fn settle(core: &mut EditorCore, ui: &mut UiState) {
    if !ui.view_tools.paint.on || core.is_playing() {
        end_stroke(core, ui);
        ui.view_tools.paint.hover = None;
    }
}

/// Closes the stroke in progress (its undo step; a texture is saved).
fn end_stroke(core: &mut EditorCore, ui: &mut UiState) {
    let Some(stroke) = ui.view_tools.paint.stroke.take() else {
        return;
    };
    ui.view_tools.paint.last_dab = None;
    let mode = stroke.mode;
    let changed = stroke.changed;
    let r = core.end_paint_stroke(stroke);
    ui.report(r, |_| match mode {
        PaintMode::Vertex => format!("Painted {changed} vertex colours"),
        PaintMode::Texture => format!("Painted {changed} texels"),
    });
}

/// Most dabs one frame adds between the last dab and the cursor.
const MAX_DABS_PER_FRAME: usize = 64;

/// The dabs the cursor travelling from `last` to `now` calls for with a brush of
/// `radius`: one every quarter radius along the way (so a fast drag paints a continuous
/// line, not spaced blots), at most [`MAX_DABS_PER_FRAME`]; the first dab of a stroke is
/// `now` itself.
pub fn dab_points(last: Option<Vec3>, now: Vec3, radius: f32) -> Vec<Vec3> {
    let Some(last) = last else {
        return vec![now];
    };
    let d = last.distance(now);
    let spacing = (radius * 0.25).max(d / MAX_DABS_PER_FRAME as f32);
    if spacing.is_nan() || spacing <= 0.0 || d < spacing {
        return Vec::new();
    }
    let n = (d / spacing).floor() as usize;
    (1..=n.min(MAX_DABS_PER_FRAME))
        .map(|i| last.lerp(now, (i as f32 * spacing) / d))
        .collect()
}

/// One dab at the hovered point.
fn dab(core: &mut EditorCore, ui: &mut UiState, at: Vec3, view: Vec3) {
    let Some(mut stroke) = ui.view_tools.paint.stroke.take() else {
        return;
    };
    let r = core.paint_dab(&mut stroke, at, Some(view));
    ui.view_tools.paint.stroke = Some(stroke);
    ui.view_tools.paint.last_dab = Some(at);
    if let Err(e) = r {
        ui.error(e.to_string());
        end_stroke(core, ui);
    }
}

/// Starts a stroke at the hovered point (Shift: erasing).
pub fn start_stroke(core: &mut EditorCore, ui: &mut UiState, erasing: bool) {
    let Some((at, _, view, _)) = ui.view_tools.paint.hover else {
        return;
    };
    let s = &ui.view_tools.paint;
    let targets = core.paint_targets();
    match core.begin_paint_stroke(s.mode, s.texture.as_deref(), s.brush, erasing, &targets) {
        Ok(stroke) => {
            ui.view_tools.paint.stroke = Some(stroke);
            ui.view_tools.paint.last_dab = None;
            dab(core, ui, at, view);
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// Picks the colour under the cursor into the brush (Ctrl+click).
pub fn pick_color(core: &mut EditorCore, ui: &mut UiState) {
    let Some((at, _, _, id)) = ui.view_tools.paint.hover else {
        return;
    };
    let s = &ui.view_tools.paint;
    match core.paint_sample(id, s.mode, s.texture.as_deref(), at) {
        Ok(c) => {
            ui.view_tools.paint.brush.color = c;
            ui.status(format!(
                "Picked colour {:02X}{:02X}{:02X} (alpha {})",
                c[0], c[1], c[2], c[3]
            ));
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// Scene-view input while the tool is on: a press on a selected object starts a stroke
/// (Shift: erasing; Ctrl: picks the colour instead), dragging adds dabs, the release ends
/// it. Returns `true` while the pointer is on something it paints (clicks elsewhere select
/// as usual).
#[allow(clippy::too_many_arguments)]
pub fn input(
    core: &mut EditorCore,
    ui: &mut UiState,
    response: &egui::Response,
    cam: &CameraDesc,
    viewport: Vec2,
    to_local: impl Fn(Pos2) -> Vec2,
    pointer: Option<Pos2>,
    modifiers: egui::Modifiers,
) -> bool {
    if !ui.view_tools.paint.on || core.is_playing() {
        end_stroke(core, ui);
        return false;
    }
    let targets = core.paint_targets();
    ui.view_tools.paint.hover = pointer.and_then(|p| {
        let (o, d) = screen_ray(cam, to_local(p), viewport);
        let hit = core.raycast_surface(o, d, &[], false)?;
        let id = hit.entity.filter(|e| targets.contains(e))?;
        Some((hit.point, hit.normal, d, id))
    });
    let down = response.ctx.input(|i| i.pointer.primary_down());
    let pressed = response.hovered() && response.ctx.input(|i| i.pointer.primary_pressed());
    if ui.view_tools.paint.stroke.is_some() {
        if !down {
            end_stroke(core, ui);
        } else if let Some((at, _, view, _)) = ui.view_tools.paint.hover {
            let s = &ui.view_tools.paint;
            for p in dab_points(s.last_dab, at, s.brush.radius) {
                if ui.view_tools.paint.stroke.is_none() {
                    break;
                }
                dab(core, ui, p, view);
            }
        }
        return true;
    }
    if ui.view_tools.paint.hover.is_none() {
        return false;
    }
    if pressed {
        if modifiers.command {
            pick_color(core, ui);
        } else {
            start_stroke(core, ui, modifiers.shift);
        }
    }
    true
}

/// Draws the brush: a ring of the brush's size on the surface under the cursor in the
/// colour it paints (the erase colour with Shift), the inner ring where full strength
/// ends.
pub fn draw(painter: &egui::Painter, ui: &UiState, cam: &CameraDesc, rect: Rect, shift: bool) {
    let s = &ui.view_tools.paint;
    let (true, Some((p, n, _, _))) = (s.on, s.hover) else {
        return;
    };
    let size = Vec2::new(rect.width(), rect.height());
    let to_screen = |q: Vec3| {
        world_to_screen(cam, q, size).map(|v| Pos2::new(v.x + rect.min.x, v.y + rect.min.y))
    };
    let erasing = s.stroke.as_ref().map_or(shift, |st| st.erasing);
    let c = if erasing {
        s.brush.erase_color
    } else {
        s.brush.color
    };
    let color = Color32::from_rgb(c[0], c[1], c[2]);
    let a = if n.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let u = n.cross(a).normalize_or_zero();
    let v = n.cross(u);
    let ring = |r: f32| -> Vec<Pos2> {
        (0..=64)
            .filter_map(|i| {
                let t = i as f32 / 64.0 * std::f32::consts::TAU;
                to_screen(p + n * 0.002 + (u * t.cos() + v * t.sin()) * r)
            })
            .collect()
    };
    let outer = ring(s.brush.radius);
    if outer.len() > 2 {
        painter.add(egui::Shape::line(
            outer.clone(),
            Stroke::new(3.5, Color32::from_black_alpha(160)),
        ));
        painter.add(egui::Shape::line(outer, Stroke::new(2.0, color)));
    }
    let inner_r = match s.brush.falloff {
        Falloff::Constant => None,
        Falloff::Linear | Falloff::Smooth => Some(s.brush.radius * 0.5),
    };
    if let Some(r) = inner_r {
        let inner = ring(r);
        if inner.len() > 2 {
            painter.add(egui::Shape::dashed_line(
                &inner,
                Stroke::new(1.0, color),
                4.0,
                4.0,
            ));
        }
    }
    if let Some(c) = to_screen(p) {
        painter.circle_filled(c, 2.5, color);
    }
}

/// The slots New texture offers for `textures` already used: the standard ones, then
/// the shader texture parameters of the object's material.
fn slot_choices(core: &EditorCore, id: Option<EntityId>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![
        ("base_color".into(), "Base colour".into()),
        ("occlusion".into(), "Occlusion".into()),
        ("metallic_roughness".into(), "Metallic/roughness".into()),
    ];
    if let Some(m) = id
        .and_then(|id| core.effective_materials(id).ok())
        .and_then(|m| m.into_iter().next())
    {
        for name in m.material.shader_textures.keys() {
            out.push((format!("shader:{name}"), format!("{name} (shader)")));
        }
    }
    out
}

/// The brush panel over the top-left of the view `rect` while the tool is on.
pub fn panel(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    if !ui.view_tools.paint.on || core.is_playing() {
        return;
    }
    let targets = core.paint_targets();
    let primary = targets.first().copied();
    let textures: Vec<PaintableTexture> = primary
        .and_then(|id| core.paintable_textures(id).ok())
        .unwrap_or_default();
    // The texture follows the selection: keep the choice while it is used.
    {
        let s = &mut ui.view_tools.paint;
        if s.texture
            .as_ref()
            .is_none_or(|t| !textures.iter().any(|x| &x.path == t))
        {
            s.texture = textures.first().map(|t| t.path.clone());
        }
    }
    let slots = slot_choices(core, primary);
    let mut close = false;
    let mut action: Option<PanelAction> = None;
    let area = egui::Area::new(egui::Id::unique("paint_panel"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.left_top() + egui::vec2(8.0, 44.0))
        .show(ctx, |a| {
            super::viewport::overlay_frame().show(a, |a| {
                a.set_max_width(250.0);
                a.horizontal(|a| {
                    a.label(RichText::new(format!("{}  Paint", icons::PAINT_BRUSH)).strong());
                    a.with_layout(egui::Layout::right_to_left(egui::Align::Center), |a| {
                        if widgets::icon_toggle(a, false, icons::X, "Stop painting (Esc)").clicked() {
                            close = true;
                        }
                    });
                });
                let names: Vec<String> = targets
                    .iter()
                    .take(3)
                    .map(|&id| object_name(core, id))
                    .collect();
                a.label(
                    RichText::new(if targets.is_empty() {
                        "Click an object to paint it".to_string()
                    } else if targets.len() > 3 {
                        format!("Painting {} and {} more", names.join(", "), targets.len() - 3)
                    } else {
                        format!("Painting {}", names.join(", "))
                    })
                    .small()
                    .color(if targets.is_empty() { PALETTE.warning } else { PALETTE.text_dim }),
                );
                let body_max = (rect.height() - 120.0).max(120.0);
                egui::ScrollArea::vertical()
                    .id_salt("paint_body")
                    .max_height(body_max)
                    .show(a, |a| {
                        a.visuals_mut().widgets.inactive.bg_stroke =
                            Stroke::new(1.0, PALETTE.text_dim);
                        let s = &mut ui.view_tools.paint;
                        a.horizontal(|a| {
                            for m in [PaintMode::Vertex, PaintMode::Texture] {
                                if a.selectable_label(s.mode == m, m.label()).clicked() {
                                    s.mode = m;
                                }
                            }
                        });
                        if s.mode == PaintMode::Texture {
                            texture_rows(a, s, &textures, &slots, &mut action);
                        }
                        brush_rows(a, s);
                        a.horizontal(|a| {
                            if a
                                .button("Fill")
                                .on_hover_text("Fill the whole target with the paint colour")
                                .clicked()
                            {
                                action = Some(PanelAction::Fill);
                            }
                            if s.mode == PaintMode::Vertex
                                && a
                                    .button("Clear")
                                    .on_hover_text(
                                        "Remove the painted vertex colours (the mesh's own come back)",
                                    )
                                    .clicked()
                            {
                                action = Some(PanelAction::Clear);
                            }
                        });
                        a.label(
                            RichText::new(
                                "Drag to paint · Shift+drag erases · Ctrl+click picks a colour · Esc to stop",
                            )
                            .small()
                            .color(PALETTE.text_dim),
                        );
                    });
            });
        });
    super::focus::record_scene_overlay(ui, area.response.layer_id);
    match action {
        Some(PanelAction::Fill) => {
            let s = &ui.view_tools.paint;
            let r = core.paint_fill(
                &targets,
                s.mode,
                s.texture.as_deref(),
                s.brush.color,
                s.brush.channels,
            );
            ui.report(r, |n| format!("Filled ({n} changed)"));
        }
        Some(PanelAction::Clear) => {
            let r = core.clear_vertex_paint(&targets);
            ui.report(r, |n| format!("Cleared the vertex colours of {n} objects"));
        }
        Some(PanelAction::NewTexture) => {
            if primary.is_none() {
                ui.error("Click the object to paint first: the texture is made for its material");
            }
            if let Some(id) = primary {
                let s = &ui.view_tools.paint;
                match TextureSlot::parse(&s.new_slot) {
                    Some(slot) => {
                        let r = core.create_paint_texture(id, &slot, s.new_size);
                        if let Some(path) = ui.report(r, |p| format!("Created {p}")) {
                            ui.view_tools.paint.texture = Some(path);
                        }
                    }
                    None => ui.error("Pick a slot for the new texture"),
                }
            }
        }
        None => {}
    }
    if close {
        stop(core, ui);
    }
}

/// A button of the panel that changes the project.
enum PanelAction {
    Fill,
    Clear,
    NewTexture,
}

/// The texture choice and New texture.
fn texture_rows(
    a: &mut egui::Ui,
    s: &mut PaintToolState,
    textures: &[PaintableTexture],
    slots: &[(String, String)],
    action: &mut Option<PanelAction>,
) {
    if textures.is_empty() {
        a.label(
            RichText::new(
                "No paintable (PNG) texture on this material yet: make one with New below",
            )
            .small()
            .color(PALETTE.warning),
        );
    } else {
        let shown = s
            .texture
            .as_ref()
            .and_then(|t| textures.iter().find(|x| &x.path == t))
            .map_or_else(String::new, |t| {
                format!("{} · {}", t.slot, file_name(&t.path))
            });
        egui::ComboBox::from_id_salt("paint_texture")
            .selected_text(shown)
            .width(230.0)
            .show_ui(a, |m| {
                for t in textures {
                    m.selectable_value(
                        &mut s.texture,
                        Some(t.path.clone()),
                        format!("{} · {}", t.slot, file_name(&t.path)),
                    )
                    .on_hover_text(&t.path);
                }
            });
    }
    a.horizontal(|a| {
        let label = slots
            .iter()
            .find(|(k, _)| *k == s.new_slot)
            .map_or("Slot", |(_, l)| l.as_str());
        egui::ComboBox::from_id_salt("paint_new_slot")
            .selected_text(label)
            .width(100.0)
            .show_ui(a, |m| {
                for (k, l) in slots {
                    m.selectable_value(&mut s.new_slot, k.clone(), l);
                }
            });
        egui::ComboBox::from_id_salt("paint_new_size")
            .selected_text(s.new_size.to_string())
            .width(56.0)
            .show_ui(a, |m| {
                for size in TEXTURE_SIZES {
                    m.selectable_value(&mut s.new_size, size, size.to_string());
                }
            });
        if a.button("New")
            .on_hover_text(
                "Make a texture of this size for this slot and assign it to the material",
            )
            .clicked()
        {
            *action = Some(PanelAction::NewTexture);
        }
    });
}

/// Colours, channels and the brush's shape.
fn brush_rows(a: &mut egui::Ui, s: &mut PaintToolState) {
    let b = &mut s.brush;
    egui::Grid::new("paint_brush")
        .num_columns(2)
        .spacing([8.0, 3.0])
        .show(a, |a| {
            a.label("Colour");
            a.horizontal(|a| {
                color_button(a, &mut b.color)
                    .on_hover_text("What dragging paints (Ctrl+click an object picks it)");
                a.label(RichText::new("Erase").small().color(PALETTE.text_dim));
                color_button(a, &mut b.erase_color).on_hover_text("What Shift+drag paints");
                if a.small_button(icons::ARROWS_LEFT_RIGHT)
                    .on_hover_text("Swap the colours")
                    .clicked()
                {
                    std::mem::swap(&mut b.color, &mut b.erase_color);
                }
            });
            a.end_row();
            a.label("Channels");
            a.horizontal(|a| {
                for (i, name) in ["R", "G", "B", "A"].iter().enumerate() {
                    a.toggle_value(&mut b.channels[i], *name)
                        .on_hover_text(format!("Paint the {name} channel"));
                }
            });
            a.end_row();
            a.label("Radius");
            a.add(
                egui::Slider::new(&mut b.radius, 0.01..=50.0)
                    .suffix(" m")
                    .logarithmic(true),
            );
            a.end_row();
            a.label("Strength");
            a.add(egui::Slider::new(&mut b.strength, 0.0..=1.0));
            a.end_row();
            a.label("Falloff");
            egui::ComboBox::from_id_salt("paint_falloff")
                .selected_text(b.falloff.label())
                .width(100.0)
                .show_ui(a, |m| {
                    for f in Falloff::ALL {
                        m.selectable_value(&mut b.falloff, f, f.label());
                    }
                });
            a.end_row();
        });
    a.checkbox(&mut b.front_only, "Front faces only")
        .on_hover_text("Leave surfaces facing away from the view (the far side of a wall) alone");
    if !b.channels.iter().any(|c| *c) {
        a.label(
            RichText::new("Pick at least one channel")
                .small()
                .color(PALETTE.warning),
        );
    }
}

/// A colour swatch with the picker (8-bit values as stored).
fn color_button(a: &mut egui::Ui, c: &mut [u8; 4]) -> egui::Response {
    let mut color = Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]);
    let r = egui::color_picker::color_edit_button_srgba(
        a,
        &mut color,
        egui::color_picker::Alpha::OnlyBlend,
    );
    if r.changed() {
        *c = color.to_srgba_unmultiplied();
    }
    r
}

/// The Vertex colours row of the mesh renderer inspector: what is painted, Clear, and
/// Paint… (sets `open_tool`). Returns whether the paint changed.
pub fn mesh_rows(
    u: &mut egui::Ui,
    paint: &mut ember_runtime::core::vertex_paint::VertexPaint,
    open_tool: &mut bool,
) -> bool {
    let mut changed = false;
    widgets::row_with_tip(
        u,
        "Vertex colours",
        Some(
            "Colours painted onto this object (Tools › Paint Mesh): masks for layered materials (the Vertex blend shader, a material graph's Vertex Color node), tints and dirt. They replace the mesh's own and are saved with the scene.",
        ),
        |u| {
            u.horizontal(|u| {
                let painted = !paint.is_empty();
                let vertices: usize = paint.parts.iter().map(|p| p.len()).sum();
                if painted {
                    u.label(RichText::new("Painted").color(PALETTE.text_dim))
                        .on_hover_text(format!("{vertices} vertices painted"));
                }
                if u.small_button("Paint…")
                    .on_hover_text("Paint vertex colours or textures onto the selection")
                    .clicked()
                {
                    *open_tool = true;
                }
                if painted
                    && u.small_button("Clear")
                        .on_hover_text("Remove the painted colours")
                        .clicked()
                {
                    *paint = Default::default();
                    changed = true;
                }
            });
        },
    );
    changed
}

/// An object's name for the panel.
fn object_name(core: &EditorCore, id: EntityId) -> String {
    core.world
        .get::<ember_runtime::core::Name>(id)
        .map(|n| n.0.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("#{}", id.0))
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_over_the_selected_floor_paints_it_in_one_undo_step() {
        use super::super::commands::Command;
        use super::super::harness::Harness;
        let mut h = Harness::with_screen(egui::vec2(1600.0, 1000.0));
        h.idle();
        let floor = h
            .core
            .world
            .find_by_name("Floor")
            .expect("the starter floor");
        h.core.selection.set(Some(floor));
        let ctx = h.ctx.clone();
        super::super::commands::run(Command::PaintTool, &ctx, &mut h.core, &mut h.ui);
        h.idle();
        h.idle();
        assert!(h.ui.view_tools.paint.on);
        assert!(h.find("Painting Floor").is_some(), "{:?}", h.texts());
        assert!(h.find("Front faces only").is_some());
        {
            let b = &mut h.ui.view_tools.paint.brush;
            b.radius = 50.0;
            b.strength = 1.0;
            b.falloff = Falloff::Constant;
            b.color = [255, 0, 0, 255];
        }
        // The floor fills the lower part of the view.
        let view = h.ui.viewport_rect;
        let from = egui::pos2(view.center().x - 40.0, view.max.y - 60.0);
        let to = egui::pos2(view.center().x + 40.0, view.max.y - 60.0);
        h.hover(from);
        h.idle();
        assert!(
            h.ui.view_tools
                .paint
                .hover
                .is_some_and(|(_, _, _, id)| id == floor),
            "the brush is on the floor"
        );
        let undo = h.core.history.undo_len();
        h.drag(from, to, 6);
        h.idle();
        let paint = h
            .core
            .world
            .get::<ember_runtime::core::MeshRenderer>(floor)
            .unwrap()
            .vertex_paint
            .clone();
        assert!(!paint.is_empty());
        assert!(paint.parts[0].0.contains(&[255, 0, 0, 255]));
        assert_eq!(h.core.history.undo_len(), undo + 1, "one stroke, one step");
        assert_eq!(
            h.core.selection.primary(),
            Some(floor),
            "painting keeps the selection"
        );
        // Esc stops the tool.
        h.hover(view.center());
        h.key(egui::Key::Escape, egui::Modifiers::NONE);
        h.idle();
        assert!(!h.ui.view_tools.paint.on);
    }

    #[test]
    fn dabs_fill_the_way_every_quarter_radius() {
        assert_eq!(dab_points(None, Vec3::X, 1.0), vec![Vec3::X]);
        assert!(dab_points(Some(Vec3::ZERO), Vec3::X * 0.2, 1.0).is_empty());
        // A fast move fills the way with dabs a quarter radius apart.
        let p = dab_points(Some(Vec3::ZERO), Vec3::X * 1.1, 1.0);
        assert_eq!(p.len(), 4);
        assert!((p[3].x - 1.0).abs() < 1e-5);
        // A huge jump is capped.
        assert_eq!(
            dab_points(Some(Vec3::ZERO), Vec3::X * 1000.0, 0.1).len(),
            64
        );
    }
}

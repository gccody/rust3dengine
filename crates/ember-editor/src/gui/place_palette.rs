//! The placement palette: a strip of blockout pieces, primitives, lights
//! and the project's prefabs along the bottom of the scene view. Arm a
//! piece, then a click places one on the surface under the cursor,
//! rounded to the move snap grid, with a footprint preview before the
//! click, and selects it (Unreal's model: one click, one piece, ready for
//! its gizmo, the inspector and F2); Shift+click keeps the piece armed to
//! stamp several; B places the armed (or last placed) piece under the
//! cursor without touching the strip.
//!
//! Greyboxing is mostly "put a wall there, a ramp here": going through a
//! menu and then dragging every new piece from the middle of the view into
//! place is what made level designers ask for a hotbar. Placement uses
//! the same presets as the Create menus ([`super::commands`]) and the same
//! prefab placement as RPC ([`EditorCore::place_prefab_in`]).
//!
//! Pieces face away from the camera (snapped to a quarter turn), so stairs
//! and ramps climb away from the viewer as one expects; the Rotate
//! Placement key (`.`) turns the next pieces a quarter turn, and turning
//! **Face camera** off on the strip makes them arrive world-aligned. New
//! pieces go to the end of the scene root (or into a selected hierarchy
//! folder, where a run of stamps stays: [`stamp_nest`]) with numbered
//! names (see [`crate::core::placement`]).
//!
//! The strip has a band of its own along the bottom of the scene tab
//! ([`strip_height`]): it never covers the bottom of the image.

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Stroke};
use ember_runtime::core::EntityId;
use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::renderer::CameraDesc;

use super::commands::{self, facing_yaw};
use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets;
use crate::camera::{screen_ray, world_to_screen};
use crate::core::EditorCore;
use crate::core::SurfaceHit;
use crate::core::placement::Nest;

/// Where a preset is created: the point it stands on and its yaw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The ground point (the piece's base centre).
    pub ground: Vec3,
    /// Rotation about +Y in radians (blockout pieces rise along local +Z).
    pub yaw: f32,
    /// The surface normal at `ground` (+Y on the grid). Objects stand off
    /// the surface along it (a cube placed on a wall sits against the
    /// wall); blockout pieces always stand upright.
    pub normal: Vec3,
}

impl Placement {
    /// A placement on level ground.
    pub fn upright(ground: Vec3, yaw: f32) -> Self {
        Self {
            ground,
            yaw,
            normal: Vec3::Y,
        }
    }

    /// The normal as a unit vector (+Y when degenerate).
    pub fn up(&self) -> Vec3 {
        let n = self.normal.normalize_or_zero();
        if n == Vec3::ZERO || !n.is_finite() {
            Vec3::Y
        } else {
            n
        }
    }
}

/// One entry of the palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteItem {
    /// A Create-menu preset by name (see [`commands::PRESETS`]).
    Preset(&'static str),
    /// A prefab asset path.
    Prefab(String),
}

/// Height of the band the strip takes below the image (one row of icon
/// buttons and its frame).
pub const STRIP_HEIGHT: f32 = 34.0;

/// Height of the strip when its pieces show their names under the icons.
pub const LABELLED_STRIP_HEIGHT: f32 = 46.0;

/// How the strip laid itself out (measured on the frame before).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StripFit {
    /// The pieces show their names under their icons.
    pub labels: bool,
    /// Rows the strip wrapped into (0 before it was first drawn).
    pub rows: u8,
    /// Width the labelled strip needed when it last showed (it shows labels
    /// again once the view is that wide).
    pub labelled_width: f32,
}

/// Height the scene tab gives the strip below the image: one row (taller
/// with labels) per row it wraps into while it is shown (open, not playing),
/// else nothing.
pub fn strip_height(palette_open: bool, playing: bool, fit: StripFit) -> f32 {
    if !palette_open || playing {
        return 0.0;
    }
    let row = if fit.labels {
        LABELLED_STRIP_HEIGHT
    } else {
        STRIP_HEIGHT
    };
    row * f32::from(fit.rows.clamp(1, 3))
}

/// Font size of the names under the strip's icons.
const LABEL_SIZE: f32 = 10.0;

/// The short name a piece shows under its icon on the strip.
pub fn short_label(name: &str) -> &str {
    match name {
        "Wall with Door" => "Door",
        "Wall with Window" => "Window",
        "Point Light" => "Light",
        "Spot Light" => "Spot",
        other => other,
    }
}

/// Whether the strip shows labels in a band `width` points wide: when the
/// preference allows and the labelled strip fitted last time it was
/// measured (or has not been measured yet).
pub fn wants_labels(pref: bool, fit: StripFit, width: f32) -> bool {
    pref && (fit.labelled_width <= 0.0 || fit.labelled_width <= width)
}

/// A piece button: the icon with its short name under it (`labels`), or the
/// icon alone.
fn piece_button(
    a: &mut egui::Ui,
    on: bool,
    icon: &str,
    name: &str,
    labels: bool,
) -> egui::Response {
    if !labels {
        return widgets::icon_toggle(a, on, icon, "");
    }
    let label = short_label(name);
    let font = FontId::proportional(LABEL_SIZE);
    let text_w = a
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE)
        .size()
        .x;
    // Tight: the twelve named pieces and the strip's tools fit one row of a
    // 1366-wide laptop's scene view.
    let size = egui::vec2((text_w + 6.0).max(28.0), LABELLED_STRIP_HEIGHT - 6.0);
    let (rect, r) = a.allocate_exact_size(size, egui::Sense::click());
    let fill = if on {
        PALETTE.accent_bg
    } else if r.hovered() {
        PALETTE.bg_hover
    } else {
        Color32::TRANSPARENT
    };
    a.painter().rect_filled(rect, 4.0, fill);
    let color = if on { PALETTE.accent } else { PALETTE.text };
    a.painter().text(
        egui::pos2(rect.center().x, rect.min.y + 13.0),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(16.0),
        color,
    );
    a.painter().text(
        egui::pos2(rect.center().x, rect.max.y - 9.0),
        Align2::CENTER_CENTER,
        label,
        font,
        if on { PALETTE.accent } else { PALETTE.text_dim },
    );
    r
}

/// How far above the bottom of the image other bottom-anchored overlays
/// (the statistics box) sit. The strip has its own band below the image,
/// so it never needs more than a margin.
pub fn bottom_clearance(_palette_open: bool) -> f32 {
    8.0
}

/// The yaw new pieces get: the Rotate Placement turns
/// ([`super::view_tools::ViewToolsState::place_yaw`]), added to the
/// camera-facing yaw unless the "world-aligned" preference is on. Radians, canonical in (-π, π].
pub fn placement_yaw(core: &EditorCore, ui: &UiState) -> f32 {
    let base = if !ui.prefs.place_world_aligned {
        facing_yaw(&core.editor_camera)
    } else {
        0.0
    };
    canonical_yaw(base + ui.view_tools.place_yaw)
}

/// `yaw` wrapped into (-π, π], with quarter turns made exact.
pub fn canonical_yaw(yaw: f32) -> f32 {
    use std::f32::consts::{FRAC_PI_2, PI, TAU};
    if !yaw.is_finite() {
        return 0.0;
    }
    let mut y = yaw.rem_euclid(TAU);
    if y > PI {
        y -= TAU;
    }
    let quarter = y / FRAC_PI_2;
    if (quarter - quarter.round()).abs() < 1e-4 {
        y = quarter.round() * FRAC_PI_2;
    }
    if y <= -PI + 1e-4 {
        PI
    } else if y == 0.0 {
        0.0
    } else {
        y
    }
}

/// Turns the pieces placed next by a quarter turn about +Y.
pub fn rotate_placement(ui: &mut UiState) {
    ui.view_tools.place_yaw = canonical_yaw(ui.view_tools.place_yaw + std::f32::consts::FRAC_PI_2);
    ui.status(format!(
        "Placed pieces turn {:.0}°",
        ui.view_tools.place_yaw.to_degrees().rem_euclid(360.0)
    ));
}

/// The presets on the strip: (name, icon, footprint X × Z in metres).
pub const PIECES: &[(&str, &str, [f32; 2])] = &[
    ("Wall", icons::SQUARE, [4.0, 0.2]),
    ("Wall with Door", icons::HOUSE, [4.0, 0.2]),
    ("Wall with Window", icons::FRAME_CORNERS, [4.0, 0.2]),
    ("Platform", icons::SQUARES_FOUR, [4.0, 4.0]),
    ("Ramp", icons::TRIANGLE, [2.0, 4.0]),
    ("Stairs", icons::STACK, [2.0, 2.4]),
    ("Pillar", icons::CYLINDER, [0.5, 0.5]),
    ("Cube", icons::CUBE, [1.0, 1.0]),
    ("Sphere", icons::SPHERE, [1.0, 1.0]),
    ("Cylinder", icons::CYLINDER, [1.0, 1.0]),
    ("Point Light", icons::LIGHTBULB, [0.5, 0.5]),
    ("Spot Light", icons::FLASHLIGHT, [0.5, 0.5]),
];

impl PaletteItem {
    /// Display name (a prefab's file title).
    pub fn label(&self) -> String {
        match self {
            PaletteItem::Preset(p) => (*p).to_string(),
            PaletteItem::Prefab(path) => commands::file_title(path),
        }
    }

    /// The footprint drawn under the cursor before placing (X × Z).
    pub fn footprint(&self) -> Vec2 {
        match self {
            PaletteItem::Preset(name) => PIECES
                .iter()
                .find(|(n, _, _)| n == name)
                .map(|(_, _, f)| Vec2::from_array(*f))
                .unwrap_or(Vec2::ONE),
            PaletteItem::Prefab(_) => Vec2::ONE,
        }
    }

    /// How far along its local +Z the footprint's centre is from the
    /// placed point: stairs and ramps start climbing at the point (their
    /// pivot is the low front edge), everything else is centred on it.
    pub fn footprint_offset(&self) -> f32 {
        match self {
            PaletteItem::Preset(name) if matches!(*name, "Ramp" | "Stairs") => {
                self.footprint().y * 0.5
            }
            _ => 0.0,
        }
    }
}

/// The prefab assets among the project's files, sorted.
pub fn prefabs(files: &[String]) -> Vec<String> {
    let mut out: Vec<String> = files
        .iter()
        .filter(|f| f.ends_with(".prefab.ron"))
        .cloned()
        .collect();
    out.sort();
    out
}

/// The snap step palette placement rounds to (`None` with free placement).
pub fn placement_snap(ui: &UiState) -> Option<f32> {
    (!ui.view_tools.palette_free).then_some(ui.prefs.snap_translate)
}

/// The surface point a click at `cursor` (view pixels) places on: a mesh
/// under the cursor, else the grid plane at the grid height.
pub fn placement_at(
    core: &mut EditorCore,
    cam: &CameraDesc,
    viewport: Vec2,
    cursor: Vec2,
    snap: Option<f32>,
) -> Option<SurfaceHit> {
    let (o, d) = screen_ray(cam, cursor, viewport);
    core.placement_point(o, d, snap, &[]).ok()
}

/// Where "Create here" (the scene view's right-click menu) puts a new
/// object for a click at `cursor`: the surface under it, on the grid when
/// the palette places on the grid ([`placement_snap`]), facing away from
/// the camera.
pub fn placement_under(
    core: &mut EditorCore,
    ui: &UiState,
    cam: &CameraDesc,
    viewport: Vec2,
    cursor: Vec2,
) -> Option<Placement> {
    let hit = placement_at(core, cam, viewport, cursor, placement_snap(ui))?;
    Some(Placement {
        ground: hit.point,
        yaw: placement_yaw(core, ui),
        normal: hit.normal,
    })
}

/// Places `item` on `hit`: presets stand on the point turned by
/// [`placement_yaw`], prefabs rest on the surface turned by the placement
/// turns. The new object goes to the end of the scene root (or into a
/// selected hierarchy folder; [`stamp_nest`]) under a numbered name.
/// Selects, reveals and returns it (one undo step); errors go to the
/// status bar.
pub fn place(
    core: &mut EditorCore,
    ui: &mut UiState,
    item: &PaletteItem,
    hit: &SurfaceHit,
) -> Option<EntityId> {
    if core.is_playing() {
        ui.status("Stop the game to place objects");
        return None;
    }
    let nest = stamp_nest(core, ui);
    let yaw = placement_yaw(core, ui);
    let id = match item {
        PaletteItem::Preset(name) => {
            let at = Placement {
                ground: hit.point,
                yaw,
                normal: hit.normal,
            };
            commands::create_preset_nested(core, ui, name, None, Some(at), Some(nest))?
        }
        PaletteItem::Prefab(path) => {
            let r = core.place_prefab_in(
                path,
                hit.point,
                hit.normal,
                ui.view_tools.place_yaw,
                nest,
                ui.prefs.surface_align,
            );
            let id = ui.report(r, |_| format!("Placed {}", commands::file_title(path)))?;
            core.selection.set(Some(id));
            super::hierarchy::reveal(core.active_world(), ui, id);
            id
        }
    };
    ui.view_tools.last_placed = Some(item.clone());
    ui.view_tools.last_stamp = Some(id);
    rename_hint(ui);
    Some(id)
}

/// Where the next placement goes: the Create rule (into the selected
/// hierarchy folder, else the scene root), carried through a run of
/// stamps: each placement selects the new piece, so while the selection
/// is still the piece placed last, the next one joins it in its folder
/// (Unreal's current folder) instead of falling back to the root.
pub fn stamp_nest(core: &EditorCore, ui: &UiState) -> Nest {
    let nest = core.placement_nest();
    if nest != Nest::ROOT {
        return nest;
    }
    let world = core.active_world();
    let folder = ui
        .view_tools
        .last_stamp
        .filter(|&id| core.selection.primary() == Some(id) && core.selection.len() == 1)
        .filter(|&id| world.contains(id))
        .and_then(|id| world.parent(id))
        .filter(|&p| world.is_folder(p) && world.is_active(p));
    match folder {
        Some(f) => Nest {
            parent: Some(f),
            index: None,
        },
        None => nest,
    }
}

/// Adds the rename key to the status line of a placement ("Placed Crate ·
/// F2 renames"): naming pieces as they go in is one key away, without a
/// field that would take the keys meant for the scene.
fn rename_hint(ui: &mut UiState) {
    let key = super::keymap::Keymap::new(&ui.prefs.keymap)
        .primary(commands::Command::Rename)
        .map(|k| super::keymap::format_binding(&k));
    if let (Some(key), Some((msg, false, _))) = (key, &mut ui.status)
        && !msg.contains("renames")
    {
        msg.push_str(&format!(" · {key} renames"));
    }
}

/// Places the armed (or last placed) piece under the mouse cursor (the B
/// key). Tells the user what to do when nothing is armed or the cursor is
/// not over the scene view.
pub fn place_under_cursor(core: &mut EditorCore, ui: &mut UiState) {
    let Some(item) = ui
        .view_tools
        .placing
        .clone()
        .or_else(|| ui.view_tools.last_placed.clone())
    else {
        ui.view_tools.palette_open = true;
        ui.status("Pick a piece in the placement palette first (bottom of the scene view)");
        return;
    };
    let rect = ui.viewport_rect;
    let Some(p) = ui.viewport_hover.filter(|p| rect.contains(*p)) else {
        ui.status("Point at the scene view to place there (B)");
        return;
    };
    let size = Vec2::new(rect.width(), rect.height());
    let cam = core.editor_camera.desc();
    let snap = placement_snap(ui);
    match placement_at(
        core,
        &cam,
        size,
        Vec2::new(p.x - rect.min.x, p.y - rect.min.y),
        snap,
    ) {
        Some(hit) => {
            place(core, ui, &item, &hit);
        }
        None => ui.status("Nothing to place on under the cursor"),
    }
}

/// Scene-view input while a piece is armed: a left click places it, a
/// right click or Esc disarms. Returns `true` while armed and over the
/// view (clicks must not select then).
pub fn input(
    core: &mut EditorCore,
    ui: &mut UiState,
    response: &egui::Response,
    cam: &CameraDesc,
    viewport: Vec2,
    to_local: impl Fn(Pos2) -> Vec2,
) -> bool {
    let Some(item) = ui.view_tools.placing.clone() else {
        return false;
    };
    if core.is_playing() {
        ui.view_tools.placing = None;
        return false;
    }
    // A right click ends placement (the Deselect key does in
    // `view_tools::cancel_tools`).
    if response.secondary_clicked() {
        ui.view_tools.placing = None;
        ui.status("Placement ended");
        return true;
    }
    if response.clicked_by(egui::PointerButton::Primary)
        && let Some(p) = response.interact_pointer_pos()
    {
        let snap = placement_snap(ui);
        if let Some(hit) = placement_at(core, cam, viewport, to_local(p), snap) {
            let keep = response.ctx.input(|i| i.modifiers.shift);
            if place(core, ui, &item, &hit).is_some() {
                finish_click(ui, keep);
            }
        }
    }
    response.hovered() || response.clicked()
}

/// After a click placed a piece: one click places one piece (Unreal), so the
/// new piece is selected for its gizmo, F2 and the inspector; with Shift held
/// the piece stays armed for stamping more. The status line says both.
pub fn finish_click(ui: &mut UiState, shift: bool) {
    if shift {
        return;
    }
    ui.view_tools.placing = None;
    let again = super::keymap::Keymap::new(&ui.prefs.keymap)
        .primary(commands::Command::View(
            super::view_tools::ViewCmd::PlaceActive,
        ))
        .map(|k| super::keymap::format_binding(&k));
    if let Some((msg, false, _)) = &mut ui.status {
        msg.push_str(" · Shift+click places several");
        if let Some(k) = again {
            msg.push_str(&format!(" · {k} places another"));
        }
    }
}

/// Draws the armed piece's footprint on the surface under the cursor.
pub fn draw_ghost(
    painter: &egui::Painter,
    core: &mut EditorCore,
    ui: &UiState,
    cam: &CameraDesc,
    rect: Rect,
    pointer: Option<Pos2>,
) {
    let (Some(item), Some(p)) = (ui.view_tools.placing.as_ref(), pointer) else {
        return;
    };
    if !rect.contains(p) {
        return;
    }
    let size = Vec2::new(rect.width(), rect.height());
    let local = Vec2::new(p.x - rect.min.x, p.y - rect.min.y);
    let Some(hit) = placement_at(core, cam, size, local, placement_snap(ui)) else {
        return;
    };
    let (center, size, yaw, normal) = match item {
        PaletteItem::Preset(name) => {
            // Blockout pieces stand upright; other presets follow the surface.
            let n = if commands::is_blockout_preset(name) {
                Vec3::Y
            } else {
                Placement {
                    ground: hit.point,
                    yaw: 0.0,
                    normal: hit.normal,
                }
                .up()
            };
            let yaw = placement_yaw(core, ui);
            let ahead = Quat::from_rotation_y(yaw) * Vec3::Z * item.footprint_offset();
            (hit.point + ahead, item.footprint(), yaw, n)
        }
        PaletteItem::Prefab(path) => {
            // Prefabs keep their own orientation (turned by the placement
            // turns): their real extent, flat.
            let (lo, hi) = prefab_extent_cached(core, ui, path);
            let c = (lo + hi) * 0.5;
            let size = Vec2::new(hi.x - lo.x, hi.z - lo.z).max(Vec2::splat(0.2));
            let yaw = ui.view_tools.place_yaw;
            let offset = Quat::from_rotation_y(yaw) * Vec3::new(c.x, 0.0, c.z);
            (hit.point + offset, size, yaw, Vec3::Y)
        }
    };
    let corners = footprint_corners(center + normal * 0.01, size, yaw, normal);
    let to_screen = |q: Vec3| {
        world_to_screen(cam, q, size).map(|s| Pos2::new(s.x + rect.min.x, s.y + rect.min.y))
    };
    let pts: Vec<Pos2> = corners.iter().filter_map(|c| to_screen(*c)).collect();
    let color = PALETTE.accent;
    if pts.len() == 4 {
        painter.add(egui::Shape::convex_polygon(
            pts.clone(),
            color.gamma_multiply(0.18),
            Stroke::new(1.5, color),
        ));
        // The edge pieces rise towards (+Z) gets an arrow tick.
        let mid = pts[2] + (pts[3] - pts[2]) * 0.5;
        painter.circle_filled(mid, 3.0, color);
    }
    if let Some(c) = to_screen(hit.point) {
        painter.circle_stroke(c, 4.0, Stroke::new(1.5, Color32::WHITE));
        painter.text(
            c + egui::vec2(12.0, 12.0),
            Align2::LEFT_TOP,
            format!(
                "{}  ({:.2}, {:.2}, {:.2})",
                item.label(),
                hit.point.x,
                hit.point.y,
                hit.point.z
            ),
            FontId::proportional(12.0),
            Color32::WHITE,
        );
    }
}

/// The four corners of a `size` (X × Z) footprint centred on `center`,
/// turned by `yaw` and tilted so its up follows `normal` (it lies flat on
/// the surface); the last two are the +Z edge.
pub fn footprint_corners(center: Vec3, size: Vec2, yaw: f32, normal: Vec3) -> [Vec3; 4] {
    let n = normal.normalize_or_zero();
    let tilt = if n == Vec3::ZERO || !n.is_finite() {
        Quat::IDENTITY
    } else {
        Quat::from_rotation_arc(Vec3::Y, n)
    };
    let r = tilt * Quat::from_rotation_y(yaw);
    let h = size * 0.5;
    [
        center + r * Vec3::new(-h.x, 0.0, -h.y),
        center + r * Vec3::new(h.x, 0.0, -h.y),
        center + r * Vec3::new(h.x, 0.0, h.y),
        center + r * Vec3::new(-h.x, 0.0, h.y),
    ]
}

/// A prefab's extent for the ghost, measured once per armed prefab.
fn prefab_extent_cached(core: &mut EditorCore, ui: &UiState, path: &str) -> (Vec3, Vec3) {
    let mut cache = ui.view_tools.prefab_extent.borrow_mut();
    if let Some((p, e)) = cache.as_ref()
        && p == path
    {
        return *e;
    }
    let e = core
        .prefab_extent(path)
        .unwrap_or((Vec3::splat(-0.5), Vec3::splat(0.5)));
    *cache = Some((path.to_string(), e));
    e
}

/// The strip in its band `band` below the scene image (see
/// [`strip_height`]); it scrolls sideways when the view is narrower than
/// the strip.
pub fn strip(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, band: Rect) {
    if !ui.view_tools.palette_open || core.is_playing() || band.height() < 1.0 {
        return;
    }
    super::assets::refresh(core, ui, false);
    let prefabs = prefabs(&ui.assets.files);
    let id = egui::Id::unique("placement_palette");
    // An area's first frame only measures it (drawn invisibly): draw again
    // at once so the strip appears without waiting for the next input.
    let layer = egui::LayerId::new(egui::Order::Middle, id);
    if !ctx.memory(|m| m.areas().visible_last_frame(&layer)) {
        ctx.request_repaint();
    }
    let fit = ui.view_tools.strip_fit;
    let labels = wants_labels(ui.prefs.place_labels, fit, band.width());
    let row_h = if labels {
        LABELLED_STRIP_HEIGHT
    } else {
        STRIP_HEIGHT
    };
    let mut toggle_labels = false;
    let area = egui::Area::new(id)
        .order(egui::Order::Middle)
        .fixed_pos(band.min)
        .constrain_to(band)
        .show(ctx, |a| {
            a.set_clip_rect(band);
            a.set_max_width(band.width());
            a.set_min_width(band.width());
            // Never clipped: what does not fit wraps onto another row (the
            // band grows to hold it), and with labels that do not fit the
            // pieces show icons only.
            a.spacing_mut().item_spacing.y = 0.0;
            a.horizontal_wrapped(|a| {
                a.set_row_height(row_h);
                a.add_space(6.0);
                a.add(
                    egui::Label::new(RichText::new("Place").small().color(PALETTE.text_dim))
                        .sense(egui::Sense::click()),
                )
                .on_hover_text("Right-click to show or hide the names under the icons")
                .context_menu(|m| {
                    let mut on = ui.prefs.place_labels;
                    if m.checkbox(&mut on, "Show names under the icons").changed() {
                        toggle_labels = true;
                        m.close();
                    }
                });
                let spacing = a.spacing().item_spacing.x;
                if labels {
                    a.spacing_mut().item_spacing.x = 1.0;
                }
                for (name, icon, _) in PIECES {
                    let item = PaletteItem::Preset(name);
                    let on = ui.view_tools.placing.as_ref() == Some(&item);
                    let tip = place_tip(a.ctx(), name);
                    if piece_button(a, on, icon, name, labels)
                        .on_hover_text(tip)
                        .clicked()
                    {
                        arm(ui, if on { None } else { Some(item) });
                    }
                }
                a.spacing_mut().item_spacing.x = spacing;
                a.separator();
                let armed_prefab = match &ui.view_tools.placing {
                    Some(PaletteItem::Prefab(p)) => Some(commands::file_title(p)),
                    _ => None,
                };
                let title = match &armed_prefab {
                    Some(t) => format!("{}  {t}", icons::PACKAGE),
                    None => format!("{}  Prefabs", icons::PACKAGE),
                };
                a.menu_button(title, |m| {
                    if prefabs.is_empty() {
                        m.label(
                            RichText::new("No prefabs yet: right-click an object → Create Prefab")
                                .color(PALETTE.text_dim),
                        );
                    }
                    for path in &prefabs {
                        let item = PaletteItem::Prefab(path.clone());
                        let on = ui.view_tools.placing.as_ref() == Some(&item);
                        if m.add(egui::Button::new(commands::file_title(path)).selected(on))
                            .on_hover_text(path)
                            .clicked()
                        {
                            arm(ui, Some(item));
                            m.close();
                        }
                    }
                });
                let brush = widgets::icon_toggle(
                    a,
                    ui.view_tools.scatter.on,
                    icons::PAINT_BRUSH,
                    &commands::Command::ScatterTool.tip(
                        a.ctx(),
                        "Scatter brush: paint prefabs onto surfaces (Shift erases)",
                    ),
                );
                if brush.clicked() {
                    super::scatter_tool::toggle(core, ui);
                }
                a.separator();
                let snapped = !ui.view_tools.palette_free;
                if widgets::icon_toggle(
                    a,
                    snapped,
                    icons::GRID_FOUR,
                    &format!(
                        "Snap placements to the grid ({} m steps)",
                        ui.prefs.snap_translate
                    ),
                )
                .clicked()
                {
                    ui.view_tools.palette_free = snapped;
                }
                let turn = ui.view_tools.place_yaw.to_degrees().rem_euclid(360.0);
                let rotate_tip = commands::Command::View(super::view_tools::ViewCmd::PlaceRotate)
                    .tip(a.ctx(), "Turn the pieces placed next a quarter turn");
                if a.add(egui::Button::new(format!(
                    "{} {turn:.0}°",
                    icons::ARROWS_CLOCKWISE
                )))
                .on_hover_text(rotate_tip)
                .clicked()
                {
                    rotate_placement(ui);
                }
                let facing = !ui.prefs.place_world_aligned;
                if widgets::icon_toggle(
                    a,
                    facing,
                    icons::VIDEO_CAMERA,
                    "Face camera: on, pieces rise away from the camera (stairs climb away from you); \
                     off, they arrive world-aligned (rising along +Z).",
                )
                .clicked()
                {
                    ui.prefs.place_world_aligned = facing;
                    ui.prefs_dirty = true;
                }
                if widgets::icon_toggle(a, false, icons::X, "Close the palette").clicked() {
                    ui.view_tools.palette_open = false;
                    ui.view_tools.placing = None;
                }
            });
        });
    if toggle_labels {
        ui.prefs.place_labels = !ui.prefs.place_labels;
        ui.prefs_dirty = true;
        ui.view_tools.strip_fit.labelled_width = 0.0;
    }
    // Measure for the next frame: the rows the content wrapped into, and
    // whether the labelled strip fitted in one row (if not, icons only).
    let used = area.response.rect;
    // A row is `row_h` tall give or take spacing: count whole extra rows.
    let rows = ((used.height() - 8.0) / row_h).ceil().clamp(1.0, 3.0) as u8;
    let mut next = StripFit {
        labels,
        rows,
        labelled_width: fit.labelled_width,
    };
    if labels && rows > 1 {
        // Did not fit: remember how wide it must be to show labels.
        next.labelled_width = band.width() + 1.0 + (rows as f32 - 1.0) * band.width() * 0.5;
        next.labels = false;
        next.rows = 1;
    }
    if next != fit {
        ui.view_tools.strip_fit = next;
        ctx.request_repaint();
    }
    super::focus::record_scene_overlay(ui, area.response.layer_id);
}

/// Arms (or with `None` disarms) a piece; the ruler ends while placing.
pub fn arm(ui: &mut UiState, item: Option<PaletteItem>) {
    if let Some(it) = &item {
        ui.view_tools.scatter.on = false;
        ui.view_tools.ruler_on = false;
        ui.view_tools.ruler = None;
        ui.status(format!(
            "Placing {}: click in the scene view to place one, Shift+click to place several (Esc or right-click stops)",
            it.label()
        ));
    }
    ui.view_tools.placing = item;
}

/// Tooltip of a palette piece, naming the keys of the effective keymap.
fn place_tip(ctx: &egui::Context, name: &str) -> String {
    let map = super::keymap::current(ctx);
    let mut tip = format!("{name}: click in the view to place on the surface");
    if let Some(k) = map.primary_text(
        ctx,
        commands::Command::View(super::view_tools::ViewCmd::PlaceActive),
    ) {
        tip += &format!("; {k} places again");
    }
    match map.primary_text(ctx, commands::Command::Deselect) {
        Some(k) => tip += &format!("; {k} or right-click ends"),
        None => tip += "; right-click ends",
    }
    tip
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        (dir, core)
    }

    fn ground_hit(p: Vec3) -> SurfaceHit {
        SurfaceHit {
            entity: None,
            point: p,
            normal: Vec3::Y,
            distance: 1.0,
            primitive: None,
        }
    }

    #[test]
    fn the_strip_has_its_own_band() {
        // Bottom overlays need no room for the strip: it sits below the image.
        assert_eq!(bottom_clearance(false), 8.0);
        assert_eq!(bottom_clearance(true), 8.0);
        let one = StripFit {
            labels: false,
            rows: 1,
            labelled_width: 0.0,
        };
        assert_eq!(strip_height(true, false, one), STRIP_HEIGHT);
        assert_eq!(strip_height(false, false, one), 0.0);
        assert_eq!(strip_height(true, true, one), 0.0, "hidden while playing");
        let two = StripFit { rows: 2, ..one };
        assert_eq!(strip_height(true, false, two), 2.0 * STRIP_HEIGHT);
        let labelled = StripFit {
            labels: true,
            ..one
        };
        assert_eq!(strip_height(true, false, labelled), LABELLED_STRIP_HEIGHT);
    }

    #[test]
    fn placement_yaw_is_world_aligned_and_turns_in_quarters() {
        use std::f32::consts::{FRAC_PI_2, PI};
        let (_d, core) = project();
        let mut ui = UiState::default();
        assert!(!ui.prefs.place_world_aligned, "facing away by default");
        ui.prefs.place_world_aligned = true;
        assert_eq!(placement_yaw(&core, &ui), 0.0, "world-aligned when off");
        rotate_placement(&mut ui);
        assert_eq!(placement_yaw(&core, &ui), FRAC_PI_2);
        rotate_placement(&mut ui);
        assert_eq!(placement_yaw(&core, &ui), PI);
        rotate_placement(&mut ui);
        assert_eq!(placement_yaw(&core, &ui), -FRAC_PI_2);
        rotate_placement(&mut ui);
        assert_eq!(placement_yaw(&core, &ui), 0.0, "four turns come back");
        ui.prefs.place_world_aligned = false;
        assert_eq!(
            placement_yaw(&core, &ui),
            facing_yaw(&core.editor_camera),
            "the preference turns pieces away from the camera"
        );
        assert_eq!(canonical_yaw(f32::NAN), 0.0);
        assert_eq!(canonical_yaw(-PI), PI);
        assert_eq!(canonical_yaw(5.0 * FRAC_PI_2), FRAC_PI_2);
    }

    #[test]
    fn presets_are_known_create_presets() {
        let all: Vec<&str> = commands::PRESETS
            .iter()
            .flat_map(|(_, _, items)| items.iter().map(|(n, _)| *n))
            .collect();
        for (name, _, size) in PIECES {
            assert!(all.contains(name), "{name} is not a Create preset");
            assert!(size[0] > 0.0 && size[1] > 0.0);
        }
        assert_eq!(PaletteItem::Preset("Wall").footprint(), Vec2::new(4.0, 0.2));
        // Stairs and ramps start at the point; the rest is centred on it.
        assert_eq!(PaletteItem::Preset("Ramp").footprint_offset(), 2.0);
        assert_eq!(PaletteItem::Preset("Stairs").footprint_offset(), 1.2);
        assert_eq!(PaletteItem::Preset("Wall").footprint_offset(), 0.0);
        assert_eq!(
            PaletteItem::Prefab("a.prefab.ron".into()).footprint(),
            Vec2::ONE
        );
        let files = vec![
            "prefabs/b.prefab.ron".to_string(),
            "scenes/x.scene.ron".to_string(),
            "a.prefab.ron".to_string(),
        ];
        assert_eq!(
            prefabs(&files),
            vec!["a.prefab.ron", "prefabs/b.prefab.ron"]
        );
    }

    #[test]
    fn placing_presets_stands_them_on_the_point_in_one_step() {
        let (_d, mut core) = project();
        let mut ui = UiState::default();
        // By default a ramp rises away from the viewer: its low end, where
        // it was placed, faces the camera.
        let default_ramp = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Ramp"),
            &ground_hit(Vec3::new(-5.0, 0.0, 5.0)),
        )
        .unwrap();
        let t = core.world.global_transform(default_ramp).to_transform();
        assert_eq!(t.translation, Vec3::new(-5.0, 0.0, 5.0), "the low edge");
        let fwd = core.editor_camera.forward();
        assert!((t.rotation * Vec3::Z).dot(Vec3::new(fwd.x, 0.0, fwd.z)) > 0.0);
        ui.prefs.place_world_aligned = true;
        let before = core.history.undo_len();
        let id = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Cube"),
            &ground_hit(Vec3::new(2.0, 1.0, -3.0)),
        )
        .unwrap();
        assert_eq!(core.history.undo_len(), before + 1);
        assert_eq!(core.selection.primary(), Some(id));
        let p = core.world.global_transform(id).translation();
        assert_eq!(
            p,
            Vec3::new(2.0, 1.5, -3.0),
            "unit cube resting on the point"
        );
        assert_eq!(ui.view_tools.last_placed, Some(PaletteItem::Preset("Cube")));
        // A ramp stands on the point world-aligned, whatever the view.
        core.editor_camera.set_view(2.1, 0.5);
        let ramp = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Ramp"),
            &ground_hit(Vec3::new(5.0, 0.0, 5.0)),
        )
        .unwrap();
        let t = core.world.global_transform(ramp).to_transform();
        assert_eq!(t.translation, Vec3::new(5.0, 0.0, 5.0));
        assert!(
            t.rotation.abs_diff_eq(Quat::IDENTITY, 1e-5),
            "world-aligned"
        );
        // `.` turns the next piece a quarter; "Face camera" turns it to
        // rise away from the viewer.
        rotate_placement(&mut ui);
        let turned = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Ramp"),
            &ground_hit(Vec3::new(8.0, 0.0, 5.0)),
        )
        .unwrap();
        let r = core.world.global_transform(turned).to_transform().rotation;
        assert!((r * Vec3::Z).abs_diff_eq(Vec3::X, 1e-4), "a quarter turn");
        ui.view_tools.place_yaw = 0.0;
        ui.prefs.place_world_aligned = false;
        let facing = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Ramp"),
            &ground_hit(Vec3::new(11.0, 0.0, 5.0)),
        )
        .unwrap();
        let up_slope = core.world.global_transform(facing).to_transform().rotation * Vec3::Z;
        let fwd = core.editor_camera.forward();
        assert!(
            up_slope.dot(Vec3::new(fwd.x, 0.0, fwd.z)) > 0.0,
            "rises away from the viewer"
        );
    }

    #[test]
    fn placement_points_round_to_the_grid_unless_free() {
        let (_d, mut core) = project();
        let mut ui = UiState::default();
        ui.prefs.snap_translate = 0.5;
        let cam = core.editor_camera.desc();
        let vp = Vec2::new(800.0, 600.0);
        let cursor = Vec2::new(437.0, 351.0);
        let snapped = placement_at(&mut core, &cam, vp, cursor, placement_snap(&ui)).unwrap();
        assert!(snapped.point.y.abs() < 1e-4, "on the grid plane");
        for v in [snapped.point.x, snapped.point.z] {
            assert!(((v / 0.5).round() * 0.5 - v).abs() < 1e-4, "{v}");
        }
        ui.view_tools.palette_free = true;
        let free = placement_at(&mut core, &cam, vp, cursor, placement_snap(&ui)).unwrap();
        assert!(free.point.distance(snapped.point) < 0.5);
    }

    #[test]
    fn b_without_an_armed_piece_opens_the_palette() {
        let (_d, mut core) = project();
        let mut ui = UiState::default();
        place_under_cursor(&mut core, &mut ui);
        assert!(ui.view_tools.palette_open);
        assert!(core.selection.is_empty());
        // Armed, with the cursor in the view: places there.
        arm(&mut ui, Some(PaletteItem::Preset("Pillar")));
        ui.viewport_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        ui.viewport_hover = Some(Pos2::new(400.0, 300.0));
        place_under_cursor(&mut core, &mut ui);
        assert!(core.selection.primary().is_some());
        // Arming ends the ruler.
        ui.view_tools.ruler_on = true;
        arm(&mut ui, Some(PaletteItem::Preset("Wall")));
        assert!(!ui.view_tools.ruler_on);
    }

    #[test]
    fn presets_placed_on_a_wall_stand_off_it_along_its_normal() {
        let (_d, mut core) = project();
        let mut ui = UiState::default();
        let wall = SurfaceHit {
            entity: None,
            point: Vec3::new(5.0, 1.5, 0.0),
            normal: Vec3::X,
            distance: 1.0,
            primitive: None,
        };
        let cube = place(&mut core, &mut ui, &PaletteItem::Preset("Cube"), &wall).unwrap();
        let p = core.world.global_transform(cube).translation();
        assert!(
            p.abs_diff_eq(Vec3::new(5.5, 1.5, 0.0), 1e-4),
            "against the wall, not inside it: {p}"
        );
        let spot = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Spot Light"),
            &wall,
        )
        .unwrap();
        let t = *core
            .world
            .get::<ember_runtime::core::Transform>(spot)
            .unwrap();
        assert!(t.translation.abs_diff_eq(Vec3::new(8.0, 1.5, 0.0), 1e-4));
        assert!(
            (t.rotation * Vec3::NEG_Z).abs_diff_eq(Vec3::NEG_X, 1e-4),
            "shines back at the spot"
        );
        // On the floor a cube still rests on top.
        let floor = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Cube"),
            &ground_hit(Vec3::new(0.0, 0.0, 4.0)),
        )
        .unwrap();
        let p = core.world.global_transform(floor).translation();
        assert!(p.abs_diff_eq(Vec3::new(0.0, 0.5, 4.0), 1e-4), "{p}");
    }

    #[test]
    fn stamps_go_into_the_selected_folder_and_stay_there() {
        let (_d, mut core) = project();
        let mut ui = UiState::default();
        let crate_id = core.create_entity("Crate", None, None).unwrap();
        let path = core
            .create_prefab(crate_id, "prefabs/crate.prefab.ron")
            .unwrap();
        let folder = core.create_scene_folder("Props", None, &[]).unwrap();
        // Nothing selected: the scene root.
        core.selection.set(None);
        let free = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Wall"),
            &ground_hit(Vec3::new(9.0, 0.0, 0.0)),
        )
        .unwrap();
        assert_eq!(core.world.parent(free), None);
        // A selected folder receives the placement (the Create rule), and
        // a run of stamps stays in it though each selects its new piece.
        core.selection.set(Some(folder));
        let mut placed = Vec::new();
        for (i, item) in [
            PaletteItem::Preset("Wall"),
            PaletteItem::Prefab(path.clone()),
            PaletteItem::Prefab(path.clone()),
            PaletteItem::Preset("Ramp"),
        ]
        .iter()
        .enumerate()
        {
            let id = place(
                &mut core,
                &mut ui,
                item,
                &ground_hit(Vec3::new(i as f32 * 3.0, 0.0, 5.0)),
            )
            .unwrap();
            assert_eq!(core.selection.primary(), Some(id));
            assert_eq!(core.world.parent(id), Some(folder), "{item:?}");
            placed.push(id);
        }
        // The prefab stamps are linked instances inside the folder, where
        // they were placed (the folder sits at the origin).
        let inst = placed[1];
        assert!(core.prefab_info(inst).is_some_and(|m| m.is_root));
        let p = core.world.global_transform(placed[2]).translation();
        assert!((p.x - 6.0).abs() < 1e-3 && (p.z - 5.0).abs() < 1e-3, "{p}");
        // Selecting something else ends the run: back to the root.
        core.selection.set(Some(free));
        let next = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Wall"),
            &ground_hit(Vec3::new(0.0, 0.0, -6.0)),
        )
        .unwrap();
        assert_eq!(core.world.parent(next), None);
        // A hidden folder takes nothing (its pieces would be invisible).
        core.edit("hide", |w, _| {
            w.insert(folder, ember_runtime::core::Inactive {})
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        core.selection.set(Some(placed[3]));
        ui.view_tools.last_stamp = Some(placed[3]);
        let hidden = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Wall"),
            &ground_hit(Vec3::new(0.0, 0.0, -9.0)),
        )
        .unwrap();
        assert_eq!(core.world.parent(hidden), None);
    }

    #[test]
    fn the_prefab_ghost_uses_the_prefab_size() {
        let (_d, mut core) = project();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        let id = core
            .create_entity(
                "Bench",
                None,
                Some(ember_runtime::core::Transform {
                    scale: Vec3::new(3.0, 0.5, 1.0),
                    ..Default::default()
                }),
            )
            .unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                id,
                ember_runtime::core::MeshRenderer::primitive(
                    ember_runtime::core::Primitive::Cube,
                    ember_runtime::core::Material::default(),
                ),
            )
            .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        let path = core.create_prefab(id, "prefabs/bench.prefab.ron").unwrap();
        let ui = UiState::default();
        let (lo, hi) = prefab_extent_cached(&mut core, &ui, &path);
        assert!(
            (hi - lo).abs_diff_eq(Vec3::new(3.0, 0.5, 1.0), 1e-3),
            "{lo} {hi}"
        );
        // Cached per path.
        assert_eq!(
            ui.view_tools
                .prefab_extent
                .borrow()
                .as_ref()
                .map(|(p, _)| p.clone()),
            Some(path)
        );
    }

    #[test]
    fn create_here_follows_the_palette_grid_setting() {
        let (_d, mut core) = project();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        core.editor_camera
            .set_axis_view(crate::camera::AxisView::Top, true);
        let cam = core.editor_camera.desc();
        let size = Vec2::new(800.0, 600.0);
        let off = world_to_screen(&cam, Vec3::new(1.3, 0.0, 0.0), size).unwrap();
        let mut ui = UiState::default();
        ui.prefs.snap_translate = 1.0;
        let snapped = placement_under(&mut core, &ui, &cam, size, off).unwrap();
        assert!((snapped.ground.x - 1.0).abs() < 1e-4, "{}", snapped.ground);
        ui.view_tools.palette_free = true;
        let free = placement_under(&mut core, &ui, &cam, size, off).unwrap();
        assert!((free.ground.x - 1.3).abs() < 1e-3, "{}", free.ground);
    }

    #[test]
    fn footprints_turn_with_the_yaw() {
        let c = footprint_corners(Vec3::ZERO, Vec2::new(4.0, 2.0), 0.0, Vec3::Y);
        assert_eq!(c[2], Vec3::new(2.0, 0.0, 1.0));
        // On a wall facing +X the footprint stands in the wall's plane.
        let wall = footprint_corners(Vec3::new(3.0, 1.0, 0.0), Vec2::ONE, 0.0, Vec3::X);
        assert!(wall.iter().all(|p| (p.x - 3.0).abs() < 1e-5), "{wall:?}");
        let turned = footprint_corners(
            Vec3::ZERO,
            Vec2::new(4.0, 2.0),
            std::f32::consts::FRAC_PI_2,
            Vec3::Y,
        );
        assert!(
            turned[2].abs_diff_eq(Vec3::new(1.0, 0.0, -2.0), 1e-5),
            "{}",
            turned[2]
        );
    }

    #[test]
    fn pieces_face_away_from_the_camera_even_looking_straight_down() {
        use crate::camera::{AxisView, EditorCamera};
        let away = |cam: &EditorCamera| Quat::from_rotation_y(facing_yaw(cam)) * Vec3::Z;
        let mut cam = EditorCamera::default();
        let f = cam.forward();
        assert!(away(&cam).dot(Vec3::new(f.x, 0.0, f.z)) > 0.7);
        // Top view: away is the top of the screen.
        cam.set_axis_view(AxisView::Top, true);
        let up = cam.up();
        assert!(away(&cam).dot(Vec3::new(up.x, 0.0, up.z).normalize()) > 0.99);
        // Snapped to whole quarter turns.
        cam.set_view(0.3, 0.4);
        let y = facing_yaw(&cam) / std::f32::consts::FRAC_PI_2;
        assert!((y - y.round()).abs() < 1e-5);
    }
}

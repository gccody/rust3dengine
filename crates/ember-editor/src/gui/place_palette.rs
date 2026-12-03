//! The placement palette: a strip of blockout pieces, primitives, lights
//! and the project's prefabs along the bottom of the scene view. Arm a
//! piece, then every click places one on the surface under the cursor,
//! rounded to the move snap grid, with a footprint preview before the
//! click; B places the armed (or last placed) piece under the cursor
//! without touching the strip.
//!
//! Greyboxing is mostly "put a wall there, a ramp here": going through a
//! menu and then dragging every new piece from the middle of the view into
//! place is what made level designers ask for a hotbar. Placement uses
//! the same presets as the Create menus ([`super::commands`]) and the same
//! prefab placement as RPC ([`EditorCore::place_prefab`]).

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Stroke};
use ember_runtime::core::EntityId;
use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::renderer::CameraDesc;

use super::commands::{self, facing_yaw};
use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use super::viewport::overlay_frame;
use super::widgets;
use crate::camera::{screen_ray, world_to_screen};
use crate::core::EditorCore;
use crate::core::SurfaceHit;

/// Where a preset is created: the point it stands on and its yaw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The ground point (the piece's base centre).
    pub ground: Vec3,
    /// Rotation about +Y in radians (blockout pieces rise along local +Z).
    pub yaw: f32,
}

/// One entry of the palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteItem {
    /// A Create-menu preset by name (see [`commands::PRESETS`]).
    Preset(&'static str),
    /// A prefab asset path.
    Prefab(String),
}

/// Gap between the strip's bottom edge and the bottom of the scene view.
const STRIP_GAP: f32 = 44.0;
/// Height reserved for the strip itself (one row of icon buttons).
const STRIP_HEIGHT: f32 = 36.0;

/// How far above the bottom of the scene view other bottom-anchored
/// overlays (the statistics box) must sit so they do not hide the strip.
pub fn bottom_clearance(palette_open: bool) -> f32 {
    if palette_open {
        STRIP_GAP + STRIP_HEIGHT + 6.0
    } else {
        8.0
    }
}

/// The presets on the strip: (name, icon, footprint X × Z in metres).
pub const PIECES: &[(&str, &str, [f32; 2])] = &[
    ("Wall", icons::SQUARE, [4.0, 0.25]),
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

/// Places `item` on `hit`: presets stand on the point facing away from the
/// camera, prefabs rest on the surface. Selects and returns the new object
/// (one undo step); errors go to the status bar.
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
    let id = match item {
        PaletteItem::Preset(name) => {
            let at = Placement {
                ground: hit.point,
                yaw: facing_yaw(&core.editor_camera),
            };
            commands::create_preset_at(core, ui, name, None, Some(at))?
        }
        PaletteItem::Prefab(path) => {
            let r = core.place_prefab(path, hit.point, hit.normal);
            let id = ui.report(r, |_| format!("Placed {}", commands::file_title(path)))?;
            core.selection.set(Some(id));
            super::hierarchy::reveal(core.active_world(), ui, id);
            id
        }
    };
    ui.view_tools.last_placed = Some(item.clone());
    Some(id)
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
    let ctx = response.ctx.clone();
    let typing = ctx.memory(|m| m.focused().is_some());
    // Escape is consumed so it ends placement without also clearing the
    // selection (the global Deselect shortcut runs after the viewport).
    let escape =
        !typing && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if response.secondary_clicked() || escape {
        ui.view_tools.placing = None;
        ui.status("Placement ended");
        return true;
    }
    if response.clicked_by(egui::PointerButton::Primary)
        && let Some(p) = response.interact_pointer_pos()
    {
        let snap = placement_snap(ui);
        if let Some(hit) = placement_at(core, cam, viewport, to_local(p), snap) {
            place(core, ui, &item, &hit);
        }
    }
    response.hovered() || response.clicked()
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
    let yaw = facing_yaw(&core.editor_camera);
    let corners = footprint_corners(hit.point + Vec3::Y * 0.01, item.footprint(), yaw);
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
/// turned by `yaw`; the last two are the +Z edge.
pub fn footprint_corners(center: Vec3, size: Vec2, yaw: f32) -> [Vec3; 4] {
    let r = Quat::from_rotation_y(yaw);
    let h = size * 0.5;
    [
        center + r * Vec3::new(-h.x, 0.0, -h.y),
        center + r * Vec3::new(h.x, 0.0, -h.y),
        center + r * Vec3::new(h.x, 0.0, h.y),
        center + r * Vec3::new(-h.x, 0.0, h.y),
    ]
}

/// The strip along the bottom of the scene view.
pub fn strip(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    if !ui.view_tools.palette_open || core.is_playing() {
        return;
    }
    super::assets::refresh(core, ui, false);
    let prefabs = prefabs(&ui.assets.files);
    egui::Area::new(egui::Id::unique("placement_palette"))
        .order(egui::Order::Middle)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(egui::pos2(rect.center().x, rect.max.y - STRIP_GAP))
        .constrain_to(rect)
        .show(ctx, |a| {
            overlay_frame().show(a, |a| {
                a.horizontal(|a| {
                    a.label(RichText::new("Place").small().color(PALETTE.text_dim));
                    for (name, icon, _) in PIECES {
                        let item = PaletteItem::Preset(name);
                        let on = ui.view_tools.placing.as_ref() == Some(&item);
                        let tip = format!(
                            "{name}: click in the view to place on the surface (B places again; Esc or right-click ends)"
                        );
                        if widgets::icon_toggle(a, on, icon, &tip).clicked() {
                            arm(ui, if on { None } else { Some(item) });
                        }
                    }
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
                            if m
                                .add(egui::Button::new(commands::file_title(path)).selected(on))
                                .on_hover_text(path)
                                .clicked()
                            {
                                arm(ui, Some(item));
                                m.close();
                            }
                        }
                    });
                    a.separator();
                    let mut snapped = !ui.view_tools.palette_free;
                    if a
                        .checkbox(&mut snapped, "Grid")
                        .on_hover_text(format!(
                            "Round placements to the move snap step ({} m)",
                            ui.prefs.snap_translate
                        ))
                        .changed()
                    {
                        ui.view_tools.palette_free = !snapped;
                    }
                    if widgets::icon_toggle(a, false, icons::X, "Close the palette").clicked() {
                        ui.view_tools.palette_open = false;
                        ui.view_tools.placing = None;
                    }
                });
            });
        });
}

/// Arms (or with `None` disarms) a piece; the ruler ends while placing.
pub fn arm(ui: &mut UiState, item: Option<PaletteItem>) {
    if let Some(it) = &item {
        ui.view_tools.ruler_on = false;
        ui.view_tools.ruler = None;
        ui.status(format!(
            "Placing {}: click in the scene view (Esc or right-click to stop)",
            it.label()
        ));
    }
    ui.view_tools.placing = item;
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
        }
    }

    #[test]
    fn overlays_clear_the_open_strip() {
        assert_eq!(bottom_clearance(false), 8.0);
        assert!(bottom_clearance(true) >= STRIP_GAP + STRIP_HEIGHT);
    }

    #[test]
    fn presets_are_known_create_presets() {
        let all: Vec<&str> = commands::PRESETS
            .iter()
            .flat_map(|(_, items)| items.iter().map(|(n, _)| *n))
            .collect();
        for (name, _, size) in PIECES {
            assert!(all.contains(name), "{name} is not a Create preset");
            assert!(size[0] > 0.0 && size[1] > 0.0);
        }
        assert_eq!(
            PaletteItem::Preset("Wall").footprint(),
            Vec2::new(4.0, 0.25)
        );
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
        // A ramp stands on the point and rises away from the camera.
        let ramp = place(
            &mut core,
            &mut ui,
            &PaletteItem::Preset("Ramp"),
            &ground_hit(Vec3::new(5.0, 0.0, 5.0)),
        )
        .unwrap();
        let t = core.world.global_transform(ramp).to_transform();
        assert_eq!(t.translation, Vec3::new(5.0, 0.0, 5.0));
        let up_slope = t.rotation * Vec3::Z;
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
    fn footprints_turn_with_the_yaw() {
        let c = footprint_corners(Vec3::ZERO, Vec2::new(4.0, 2.0), 0.0);
        assert_eq!(c[2], Vec3::new(2.0, 0.0, 1.0));
        let turned =
            footprint_corners(Vec3::ZERO, Vec2::new(4.0, 2.0), std::f32::consts::FRAC_PI_2);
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

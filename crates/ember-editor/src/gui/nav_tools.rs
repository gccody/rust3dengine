//! Navigation tools of the editor GUI: baking and clearing the scene's navmesh, the navmesh
//! overlay in the scene view, and the inspector titles and actions of the navigation
//! components.
//!
//! The work itself lives in [`EditorCore`] (`nav_bake`, `nav_clear`, `nav_debug_geometry`),
//! shared with the `nav.*` RPC methods; this module only presents it. The overlay geometry is
//! rebuilt only when what it shows changes: the navmesh revision (a rebake, an asset reload,
//! carving in play mode) and the obstacles and links drawn on top of it, so drawing a large
//! navmesh costs nothing per frame beyond handing the cached lines to the renderer.

use egui::{Color32, Pos2, Rect};
use ember_runtime::core::glam::{Vec2, Vec3, Vec4};
use ember_runtime::core::{
    EntityId, NavAgent, NavArea, NavLink, NavMeshSurface, NavObstacle, World,
};
use ember_runtime::renderer::{CameraDesc, DebugLine};

use super::commands::Command;
use super::icons;
use super::state::UiState;
use crate::camera::world_to_screen;
use crate::core::EditorCore;

/// Cached overlay geometry and the key it was built for.
#[derive(Debug, Default)]
pub struct NavToolsState {
    key: Option<OverlayKey>,
    lines: Vec<DebugLine>,
    triangles: Vec<([Vec3; 3], Vec4)>,
}

/// What the overlay depends on: the navmesh revision and a fingerprint of the obstacles and
/// links drawn over it (`None` revision: no navmesh).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverlayKey {
    revision: Option<(u64, u64)>,
    scene: u64,
}

/// Display metadata `(title, icon, category, description)` of the navigation components.
pub fn component_info(
    name: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    Some(match name {
        "nav_mesh_surface" => (
            "NavMesh Surface",
            icons::MOUNTAINS,
            "Navigation",
            "Bake settings of the scene's navigation mesh and where the baked asset is stored.",
        ),
        "nav_agent" => (
            "Nav Agent",
            icons::PERSON,
            "Navigation",
            "Walks on the navmesh to a destination, avoiding other agents.",
        ),
        "nav_obstacle" => (
            "Nav Obstacle",
            icons::HEXAGON,
            "Navigation",
            "A movable obstacle: agents steer around it, or it carves a hole into the navmesh.",
        ),
        "nav_link" => (
            "Nav Link",
            icons::PATH,
            "Navigation",
            "An off-mesh connection (jump, drop, ladder, teleporter) between two points.",
        ),
        "nav_area" => (
            "Nav Area",
            icons::DIAMOND,
            "Navigation",
            "Marks the navmesh area (cost or no-go) of this geometry or of a box volume.",
        ),
        _ => return None,
    })
}

/// Hierarchy icon of an entity with a navigation component.
pub fn entity_icon(world: &World, id: EntityId) -> Option<&'static str> {
    if world.has::<NavMeshSurface>(id) {
        Some(icons::MOUNTAINS)
    } else if world.has::<NavAgent>(id) {
        Some(icons::PERSON)
    } else if world.has::<NavObstacle>(id) {
        Some(icons::HEXAGON)
    } else if world.has::<NavLink>(id) {
        Some(icons::PATH)
    } else if world.has::<NavArea>(id) {
        Some(icons::DIAMOND)
    } else {
        None
    }
}

/// Does the entity carry a navigation component?
pub fn has_nav_component(world: &World, id: EntityId) -> bool {
    entity_icon(world, id).is_some()
}

/// Is the navmesh overlay shown? Always with View › Navigation mesh, and otherwise while a
/// navigation component is selected (the way other editors show the navmesh while you work
/// on navigation), never through the game camera.
pub fn overlay_visible(core: &EditorCore, ui: &UiState) -> bool {
    if core.is_playing() && ui.view.game_camera {
        return false;
    }
    if ui.view.navmesh {
        return true;
    }
    let world = core.active_world();
    core.selection
        .ids()
        .iter()
        .any(|&id| world.contains(id) && has_nav_component(world, id))
}

/// Fingerprint of the scene data the overlay draws besides the mesh: obstacle and link
/// components and where their entities are.
fn scene_fingerprint(world: &World) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut ids: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter(|&e| world.has::<NavObstacle>(e) || world.has::<NavLink>(e))
        .collect();
    ids.sort_unstable();
    for e in ids {
        e.hash(&mut h);
        world.is_active(e).hash(&mut h);
        for f in world.global_transform(e).matrix().to_cols_array() {
            f.to_bits().hash(&mut h);
        }
        if let Some(o) = world.get::<NavObstacle>(e) {
            format!("{:?}", *o).hash(&mut h);
        }
        if let Some(l) = world.get::<NavLink>(e) {
            format!("{:?}", *l).hash(&mut h);
        }
    }
    h.finish()
}

/// Converts debug geometry segments into depth-tested renderer lines (hidden behind walls,
/// so the overlay reads as lying on the floor).
pub fn to_lines(segments: &[(Vec3, Vec3, Vec4)]) -> Vec<DebugLine> {
    segments
        .iter()
        .map(|&(a, b, color)| DebugLine {
            a,
            b,
            color,
            depth_test: true,
        })
        .collect()
}

/// Brings the cache up to date with the navmesh the editor shows. Returns true when it was
/// rebuilt.
pub fn refresh(core: &EditorCore, state: &mut NavToolsState) -> bool {
    let key = OverlayKey {
        revision: core.nav_revision(),
        scene: scene_fingerprint(core.active_world()),
    };
    if state.key == Some(key) {
        return false;
    }
    let geo = core.nav_debug_geometry().unwrap_or_default();
    state.lines = to_lines(&geo.lines);
    state.triangles = geo.triangles;
    state.key = Some(key);
    true
}

/// The overlay lines to add to the scene view this frame (empty when hidden).
pub fn overlay_lines(core: &EditorCore, ui: &mut UiState) -> Vec<DebugLine> {
    if !overlay_visible(core, ui) {
        return Vec::new();
    }
    refresh(core, &mut ui.nav_tools);
    ui.nav_tools.lines.clone()
}

/// Paints the navmesh's walkable surface, tinted by area, as a translucent fill over the
/// scene view (the lines come from [`overlay_lines`]). Triangles crossing the near plane are
/// skipped rather than clipped; they are tiny at editing distances.
pub fn paint_fill(
    painter: &egui::Painter,
    core: &EditorCore,
    ui: &UiState,
    cam: &CameraDesc,
    rect: Rect,
) {
    if !overlay_visible(core, ui) || ui.nav_tools.triangles.is_empty() {
        return;
    }
    let size = Vec2::new(rect.width(), rect.height());
    let mut mesh = egui::Mesh::default();
    for (tri, color) in &ui.nav_tools.triangles {
        let mut pts = [Pos2::ZERO; 3];
        let mut ok = true;
        for (k, p) in tri.iter().enumerate() {
            match world_to_screen(cam, *p, size) {
                Some(s) => pts[k] = Pos2::new(rect.min.x + s.x, rect.min.y + s.y),
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let tri_rect = Rect::from_points(&pts);
        if !tri_rect.intersects(rect) {
            continue;
        }
        let c = fill_color(*color);
        let base = mesh.vertices.len() as u32;
        for p in pts {
            mesh.colored_vertex(p, c);
        }
        mesh.add_triangle(base, base + 1, base + 2);
    }
    if !mesh.is_empty() {
        painter.add(egui::Shape::mesh(mesh));
    }
}

/// Screen color of an area fill: the debug color at a lighter opacity, so the scene stays
/// readable underneath.
pub fn fill_color(c: Vec4) -> Color32 {
    let to8 = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(to8(c.x), to8(c.y), to8(c.z), to8(c.w * 0.3))
}

/// Bakes the navmesh (menu, palette and inspector button).
pub fn bake(core: &mut EditorCore, ui: &mut UiState) {
    let r = core.nav_bake(None);
    ui.report(r, |rep| {
        let mut msg = format!(
            "Baked {}: {} polygons in {} tiles from {} objects ({:.0} ms)",
            rep.path, rep.polys, rep.tiles, rep.entities, rep.total_ms
        );
        if rep.polys == 0 {
            msg.push_str(" — nothing walkable: check the surface's geometry source and layers");
        }
        msg
    });
    ui.nav_tools.key = None;
}

/// Deletes the baked navmesh asset.
pub fn clear(core: &mut EditorCore, ui: &mut UiState) {
    let r = core.nav_clear();
    ui.report(r, |v| {
        let path = v["path"].as_str().unwrap_or_default();
        if v["deleted"].as_bool().unwrap_or(false) {
            format!("Deleted {path}")
        } else {
            format!("No baked navmesh at {path}")
        }
    });
    ui.nav_tools.key = None;
}

/// Can the scene be baked (it has a surface, and is not a prefab being edited)?
pub fn can_bake(core: &EditorCore) -> bool {
    core.prefab_mode().is_none() && ember_runtime::navigation::surface_entity(&core.world).is_some()
}

/// Extra inspector rows of a navmesh surface: what is baked, and the bake buttons. The
/// buttons are returned as commands so they run through [`super::commands`] like the menu.
pub fn surface_rows(u: &mut egui::Ui, core: &EditorCore, commands: &mut Vec<Command>) {
    let summary = core.with_nav_mesh(|m| (m.poly_count(), m.tile_count()));
    let text = match summary {
        Some((polys, tiles)) => format!(
            "{}  Baked: {polys} polygons in {tiles} tiles",
            icons::CHECK_CIRCLE
        ),
        None => format!("{}  Not baked yet", icons::INFO),
    };
    u.add_space(2.0);
    u.label(
        egui::RichText::new(text)
            .small()
            .color(super::theme::PALETTE.text_dim),
    );
    u.horizontal(|u| {
        if u.add_enabled(
            Command::NavBake.enabled(core),
            egui::Button::new(format!("{}  Bake", Command::NavBake.icon())),
        )
        .on_hover_text("Bake the navmesh from the scene's geometry and save it as an asset")
        .clicked()
        {
            commands.push(Command::NavBake);
        }
        if u.add_enabled(
            summary.is_some(),
            egui::Button::new(format!("{}  Clear", Command::NavClear.icon())),
        )
        .on_hover_text("Delete the baked navmesh asset (the settings are kept)")
        .clicked()
        {
            commands.push(Command::NavClear);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use Vec3;

    #[test]
    fn every_nav_component_has_a_title_and_icon() {
        for name in [
            "nav_mesh_surface",
            "nav_agent",
            "nav_obstacle",
            "nav_link",
            "nav_area",
        ] {
            let (title, icon, category, desc) = component_info(name).unwrap();
            assert!(
                !title.is_empty() && !icon.is_empty() && !desc.is_empty(),
                "{name}"
            );
            assert_eq!(category, "Navigation");
            assert!(
                ember_runtime::core::ComponentKind::from_name(name).is_some(),
                "{name} is a component"
            );
        }
        assert!(component_info("transform").is_none());
    }

    #[test]
    fn lines_are_depth_tested_and_fill_is_lighter() {
        let l = to_lines(&[(Vec3::ZERO, Vec3::X, Vec4::new(1.0, 0.0, 0.0, 1.0))]);
        assert_eq!(l.len(), 1);
        assert!(l[0].depth_test);
        let c = fill_color(Vec4::new(0.0, 0.55, 1.0, 0.35));
        assert!(c.a() < 89 && c.a() > 0);
        let [r, g, _, _] = fill_color(Vec4::new(2.0, -1.0, 0.5, 1.0)).to_srgba_unmultiplied();
        assert_eq!((r, g), (255, 0), "channels are clamped");
    }

    #[test]
    fn fingerprint_follows_obstacles_only() {
        let mut w = World::new();
        let a = w.spawn_named("a");
        let base = scene_fingerprint(&w);
        w.insert(a, ember_runtime::core::Transform::default())
            .unwrap();
        assert_eq!(
            scene_fingerprint(&w),
            base,
            "unrelated entities do not matter"
        );
        w.insert(a, NavObstacle::default()).unwrap();
        let with = scene_fingerprint(&w);
        assert_ne!(with, base);
        w.insert(a, ember_runtime::core::Transform::from_translation(Vec3::X))
            .unwrap();
        w.update_global_transforms();
        assert_ne!(scene_fingerprint(&w), with, "moving an obstacle changes it");
    }
}

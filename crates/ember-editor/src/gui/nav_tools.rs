//! Navigation tools of the editor GUI: baking and clearing the scene's navmeshes, the
//! navmesh overlay in the scene view, and the inspector titles and actions of the
//! navigation components.
//!
//! A scene has one navmesh per agent type. The overlay shows the mesh of the agent type
//! being worked on: the selected surface's or agent's type, else the default (lowest)
//! type, so selecting a large agent shows the mesh it walks on.
//!
//! The work itself lives in [`EditorCore`] (`nav_bake`, `nav_clear`, `nav_debug_geometry`),
//! shared with the `nav.*` RPC methods; this module only presents it. The overlay geometry is
//! rebuilt only when what it shows changes: the navmesh revision (a rebake, an asset reload,
//! carving in play mode) and the obstacles and links drawn on top of it. Per frame the scene
//! view compares the obstacles and links with the last ones seen (no allocation once warm),
//! asks for the revision at most every [`REVISION_POLL`] in edit mode (it checks the asset
//! file on disk); the renderer gets the cached lines and fill triangles as slices. Both are
//! drawn by the renderer against the scene's depth buffer, so walls in front of the navmesh
//! hide its outline and its fill alike.

use std::time::{Duration, Instant};

use ember_runtime::core::glam::{Mat4, Vec3, Vec4};
use ember_runtime::core::world::Uid;
use ember_runtime::core::{
    EntityId, NavAgent, NavArea, NavLink, NavMeshSurface, NavObstacle, World,
};
use ember_runtime::renderer::{DebugLine, DebugTriangle};

use super::commands::Command;
use super::icons;
use super::state::UiState;
use crate::core::EditorCore;

/// How often the edit-mode overlay asks whether the baked asset changed on disk (bakes and
/// clears made in the editor refresh it at once).
pub const REVISION_POLL: Duration = Duration::from_millis(500);

/// Cached overlay geometry and what it was built from.
#[derive(Debug, Default)]
pub struct NavToolsState {
    /// The navmesh revision the geometry shows (`Some(None)`: no navmesh); `None` forces a
    /// rebuild.
    revision: Option<Option<(u64, u64)>>,
    /// The agent type whose navmesh is shown.
    agent_type: Option<u32>,
    /// When the revision was last asked for.
    checked: Option<Instant>,
    /// The obstacles and links drawn, as last seen.
    scene: Vec<Placed>,
    /// Scratch buffer for the current frame's obstacles and links.
    scratch: Vec<Placed>,
    lines: Vec<DebugLine>,
    triangles: Vec<DebugTriangle>,
}

/// An obstacle or link and where its entity is.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Placed {
    id: EntityId,
    active: bool,
    xform: Mat4,
    obstacle: Option<NavObstacle>,
    link: Option<NavLink>,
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
            "Marks the navmesh area (cost or no-go) of this geometry or of a box, cylinder or polygon volume.",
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

/// Is the navmesh overlay shown? Always with View › Navigation mesh (also through the
/// game camera while playing, like Godot's "Visible Navigation" debug option: the mesh a
/// game bakes or carves at run time is what one wants to see there), and otherwise while a
/// navigation component is selected (the way other editors show the navmesh while you work
/// on navigation), then not through the game camera.
pub fn overlay_visible(core: &EditorCore, ui: &UiState) -> bool {
    if ui.view.navmesh {
        return true;
    }
    if super::play_follow::through_game_camera(core, ui) {
        return false;
    }
    let world = core.active_world();
    core.selection
        .ids()
        .iter()
        .any(|&id| world.contains(id) && has_nav_component(world, id))
}

/// The agent type whose navmesh the overlay shows: that of the first selected entity with
/// a navmesh surface or an agent, else the default type (`None`).
pub fn overlay_agent_type(core: &EditorCore) -> Option<u32> {
    let world = core.active_world();
    core.selection.ids().iter().find_map(|&id| {
        if !world.contains(id) {
            return None;
        }
        world
            .get::<NavMeshSurface>(id)
            .map(|s| s.agent_type)
            .or_else(|| world.get::<NavAgent>(id).map(|a| a.agent_type))
    })
}

/// Collects the scene data the overlay draws besides the mesh into `out` (cleared first):
/// obstacle and link components and where their entities are.
fn collect_scene(world: &World, out: &mut Vec<Placed>) {
    out.clear();
    let place = |id: EntityId, obstacle: Option<NavObstacle>, link: Option<NavLink>| Placed {
        id,
        active: world.is_active(id),
        xform: world.global_transform(id).matrix(),
        obstacle,
        link,
    };
    for (u, o) in world.ecs().query::<(&Uid, &NavObstacle)>().iter() {
        out.push(place(u.0, Some(*o), None));
    }
    for (u, l) in world.ecs().query::<(&Uid, &NavLink)>().iter() {
        out.push(place(u.0, None, Some(*l)));
    }
    // Query order follows storage; sort so equal scenes compare equal.
    out.sort_by_key(|p| (p.id, p.link.is_some()));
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

/// Brings the cache up to date with the navmesh the editor shows (call once per frame while
/// the overlay is visible; `now` paces the asset check). Returns true when it was rebuilt.
pub fn refresh(core: &EditorCore, state: &mut NavToolsState, now: Instant) -> bool {
    collect_scene(core.active_world(), &mut state.scratch);
    let mut scene_changed = state.scratch != state.scene;
    if scene_changed {
        std::mem::swap(&mut state.scene, &mut state.scratch);
    }
    let agent_type = overlay_agent_type(core);
    if agent_type != state.agent_type {
        state.agent_type = agent_type;
        scene_changed = true;
    }
    let poll_due = state
        .checked
        .is_none_or(|t| now.saturating_duration_since(t) >= REVISION_POLL);
    // In play mode the revision is the running game's (no disk access, and carving changes
    // it often), so it is asked for every frame.
    if !(scene_changed || state.revision.is_none() || core.is_playing() || poll_due) {
        return false;
    }
    state.checked = Some(now);
    let revision = core.nav_revision_for(agent_type);
    if !scene_changed && state.revision == Some(revision) {
        return false;
    }
    let geo = core.nav_debug_geometry_for(agent_type).unwrap_or_default();
    state.lines = to_lines(&geo.lines);
    state.triangles = to_triangles(&geo.triangles);
    state.revision = Some(revision);
    true
}

/// Forces the next [`refresh`] to rebuild (after a bake or clear).
pub fn invalidate(state: &mut NavToolsState) {
    state.revision = None;
}

/// The overlay lines to add to the scene view this frame (empty when hidden), as refreshed
/// by the scene view earlier in the frame.
pub fn overlay_lines<'a>(core: &EditorCore, ui: &'a UiState) -> &'a [DebugLine] {
    if !overlay_visible(core, ui) {
        return &[];
    }
    &ui.nav_tools.lines
}

/// The overlay's fill triangles for the renderer this frame (empty when hidden): the
/// navmesh's walkable surface tinted by area, as refreshed by the scene view earlier in the
/// frame.
pub fn overlay_triangles<'a>(core: &EditorCore, ui: &'a UiState) -> &'a [DebugTriangle] {
    if !overlay_visible(core, ui) {
        return &[];
    }
    &ui.nav_tools.triangles
}

/// Height the fill is lifted above the navmesh surface (half the outline's 2 cm): above the
/// floor it lies on, below its own outline.
pub const FILL_LIFT: f32 = 0.01;

/// Converts debug geometry triangles (display-space area colors) into the renderer's
/// depth-tested fill: linear colors at a lighter opacity, so the scene stays readable
/// underneath.
pub fn to_triangles(triangles: &[([Vec3; 3], Vec4)]) -> Vec<DebugTriangle> {
    let lift = Vec3::Y * FILL_LIFT;
    triangles
        .iter()
        .map(|&(points, c)| DebugTriangle {
            points: points.map(|p| p + lift),
            color: fill_color(c),
        })
        .collect()
}

/// Linear fill color of an area debug color (sRGB-encoded, as the old screen overlay drew
/// it): channels clamped, opacity lowered to 30 %.
pub fn fill_color(c: Vec4) -> Vec4 {
    let lin = |x: f32| {
        let x = if x.is_finite() {
            x.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    let a = if c.w.is_finite() {
        c.w.clamp(0.0, 1.0)
    } else {
        0.0
    };
    Vec4::new(lin(c.x), lin(c.y), lin(c.z), a * 0.3)
}

/// The status line of a finished bake of every agent type.
pub fn bake_message(reports: &[crate::core::NavBakeReport]) -> String {
    let mut parts: Vec<String> = reports
        .iter()
        .map(|rep| {
            let mut msg = format!(
                "Baked {}: {} polygons in {} tiles from {} objects ({:.0} ms)",
                rep.path, rep.polys, rep.tiles, rep.entities, rep.total_ms
            );
            if rep.polys == 0 {
                msg.push_str(" — nothing walkable: check the surface's geometry source and layers");
            }
            msg
        })
        .collect();
    if parts.len() > 1 {
        parts.insert(0, format!("{} agent types.", reports.len()));
    }
    parts.join(" ")
}

/// Bakes the navmesh of every agent type (menu, palette and inspector button).
pub fn bake(core: &mut EditorCore, ui: &mut UiState) {
    let r = core.nav_bake(None, None);
    ui.report(r, |reports| bake_message(reports));
    invalidate(&mut ui.nav_tools);
}

/// Deletes the baked navmesh assets of every agent type.
pub fn clear(core: &mut EditorCore, ui: &mut UiState) {
    let r = core.nav_clear(None);
    ui.report(r, |v| {
        let cleared = v["cleared"].as_array().cloned().unwrap_or_default();
        let deleted: Vec<&str> = cleared
            .iter()
            .filter(|c| c["deleted"].as_bool().unwrap_or(false))
            .filter_map(|c| c["path"].as_str())
            .collect();
        if deleted.is_empty() {
            let path = v["path"].as_str().unwrap_or_default();
            format!("No baked navmesh at {path}")
        } else {
            format!("Deleted {}", deleted.join(", "))
        }
    });
    invalidate(&mut ui.nav_tools);
}

/// Fits every surface's bake box to the scene's static geometry (inspector button, menu
/// and palette). Bake afterwards to use the new box.
pub fn fit_bounds(core: &mut EditorCore, ui: &mut UiState) {
    let r = core.nav_fit_bounds(None);
    ui.report(r, |fitted| {
        let boxes: Vec<String> = fitted
            .iter()
            .map(|(_, b)| format!("{:.1} × {:.1} × {:.1} m", b.x * 2.0, b.y * 2.0, b.z * 2.0))
            .collect();
        format!(
            "Navigation bounds fit the scene ({}); bake to use them",
            boxes.join(", ")
        )
    });
    invalidate(&mut ui.nav_tools);
}

/// Can the scene be baked (it has a surface, and is not a prefab being edited)?
pub fn can_bake(core: &EditorCore) -> bool {
    core.prefab_mode().is_none() && ember_runtime::navigation::surface_entity(&core.world).is_some()
}

/// The inspector summary of the navmesh of the surface on `id`.
pub fn surface_summary(core: &EditorCore, id: EntityId) -> String {
    let world = core.active_world();
    let Some(agent_type) = world.get::<NavMeshSurface>(id).map(|s| s.agent_type) else {
        return String::new();
    };
    let defining =
        ember_runtime::navigation::surface_for(world, agent_type).is_some_and(|(sid, _)| sid == id);
    if !defining {
        return format!(
            "{}  Ignored: another surface defines agent type {agent_type}",
            icons::WARNING
        );
    }
    let summary = core.with_nav_mesh_for(Some(agent_type), |m| {
        (m.agent_type() == agent_type).then(|| (m.poly_count(), m.tile_count()))
    });
    match summary.flatten() {
        Some((polys, tiles)) => format!(
            "{}  Baked (agent type {agent_type}): {polys} polygons in {tiles} tiles",
            icons::CHECK_CIRCLE
        ),
        None => format!("{}  Not baked yet", icons::INFO),
    }
}

/// Extra inspector rows of a navmesh surface: what is baked, and the bake buttons. The
/// buttons are returned as commands so they run through [`super::commands`] like the menu
/// (they bake and clear every agent type's navmesh).
pub fn surface_rows(
    u: &mut egui::Ui,
    core: &EditorCore,
    id: EntityId,
    commands: &mut Vec<Command>,
) {
    let text = surface_summary(core, id);
    let baked = core.with_nav_mesh(|_| ()).is_some();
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
        .on_hover_text(
            "Bake every agent type's navmesh from the scene's geometry and save them as assets",
        )
        .clicked()
        {
            commands.push(Command::NavBake);
        }
        if u.add_enabled(
            baked,
            egui::Button::new(format!("{}  Clear", Command::NavClear.icon())),
        )
        .on_hover_text("Delete the baked navmesh assets (the settings are kept)")
        .clicked()
        {
            commands.push(Command::NavClear);
        }
        if u.add_enabled(
            Command::NavFitBounds.enabled(core),
            egui::Button::new(format!("{}  Fit to Scene", Command::NavFitBounds.icon())),
        )
        .on_hover_text(
            "Set Bounds to cover all of the scene's static geometry (centred on this entity), then bake",
        )
        .clicked()
        {
            commands.push(Command::NavFitBounds);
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
        assert!(c.w < 0.35 && c.w > 0.0);
        let c = fill_color(Vec4::new(2.0, -1.0, 0.5, 1.0));
        assert_eq!((c.x, c.y), (1.0, 0.0), "channels are clamped");
        assert!((c.z - 0.214).abs() < 0.01, "sRGB 0.5 is linear 0.214");
    }

    fn scene(w: &World) -> Vec<Placed> {
        let mut v = Vec::new();
        collect_scene(w, &mut v);
        v
    }

    #[test]
    fn scene_snapshot_follows_obstacles_and_links_only() {
        let mut w = World::new();
        let a = w.spawn_named("a");
        let base = scene(&w);
        w.insert(a, ember_runtime::core::Transform::default())
            .unwrap();
        assert_eq!(scene(&w), base, "unrelated entities do not matter");
        w.insert(a, NavObstacle::default()).unwrap();
        let with = scene(&w);
        assert_ne!(with, base);
        assert_eq!(scene(&w), with, "stable while nothing changes");
        w.insert(a, ember_runtime::core::Transform::from_translation(Vec3::X))
            .unwrap();
        w.update_global_transforms();
        assert_ne!(scene(&w), with, "moving an obstacle changes it");
        let moved = scene(&w);
        w.insert(a, NavLink::default()).unwrap();
        assert_ne!(scene(&w), moved, "links count too");
    }

    #[test]
    fn the_overlay_follows_the_selected_agent_type() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let (surface, agent, plain) = {
            let w = &mut core.world;
            let surface = w.spawn_named("Wide NavMesh");
            w.insert(
                surface,
                NavMeshSurface {
                    agent_type: 1,
                    ..NavMeshSurface::default()
                },
            )
            .unwrap();
            let agent = w.spawn_named("Rat");
            w.insert(
                agent,
                NavAgent {
                    agent_type: 2,
                    ..NavAgent::default()
                },
            )
            .unwrap();
            (surface, agent, w.spawn_named("Plain"))
        };
        assert_eq!(overlay_agent_type(&core), None);
        core.selection.set(Some(surface));
        assert_eq!(overlay_agent_type(&core), Some(1));
        core.selection.set(Some(agent));
        assert_eq!(overlay_agent_type(&core), Some(2));
        core.selection.set(Some(plain));
        assert_eq!(overlay_agent_type(&core), None);
        // A change of shown agent type rebuilds the overlay.
        let mut state = NavToolsState::default();
        let t0 = Instant::now();
        assert!(refresh(&core, &mut state, t0));
        assert!(!refresh(&core, &mut state, t0));
        core.selection.set(Some(surface));
        assert!(
            refresh(&core, &mut state, t0),
            "another agent type is shown"
        );
        assert!(!refresh(&core, &mut state, t0));
        // The surface's inspector line says it is not baked; a second surface of the same
        // type is ignored.
        assert!(surface_summary(&core, surface).contains("Not baked"));
        let dup = core.world.spawn_named("Dup");
        core.world
            .insert(
                dup,
                NavMeshSurface {
                    agent_type: 1,
                    ..NavMeshSurface::default()
                },
            )
            .unwrap();
        assert!(surface_summary(&core, dup).contains("Ignored"));
        assert_eq!(surface_summary(&core, plain), "");
    }

    #[test]
    fn a_navmesh_baked_at_run_time_shows_through_the_game_camera_with_the_input_captured() {
        let mut h = crate::gui::harness::Harness::new();
        h.core.set_audio_enabled(false);
        {
            let w = &mut h.core.world;
            let floor = w.spawn_named("Floor");
            w.insert(
                floor,
                ember_runtime::core::Transform {
                    translation: Vec3::new(0.0, -0.5, 0.0),
                    scale: Vec3::new(12.0, 1.0, 12.0),
                    ..Default::default()
                },
            )
            .unwrap();
            w.insert(floor, ember_runtime::core::Collider::default())
                .unwrap();
            let surface = w.spawn_named("NavMesh");
            w.insert(
                surface,
                NavMeshSurface {
                    bake_at_runtime: true,
                    ..NavMeshSurface::default()
                },
            )
            .unwrap();
        }
        // Nothing is baked in edit mode.
        h.ui.view.navmesh = true;
        h.idle();
        assert!(overlay_lines(&h.core, &h.ui).is_empty());
        // Play bakes at start; the scene view shows the game camera and the game has the
        // keyboard and mouse, and the overlay still follows the running game's mesh.
        h.core.start_play().unwrap();
        h.ui.game_input = true;
        assert!(super::super::play_follow::through_game_camera(
            &h.core, &h.ui
        ));
        h.idle();
        h.idle();
        assert!(
            !overlay_lines(&h.core, &h.ui).is_empty(),
            "the run-time navmesh is drawn"
        );
        assert!(!overlay_triangles(&h.core, &h.ui).is_empty());
        // Selection-driven display stays out of the game camera's way.
        h.ui.view.navmesh = false;
        assert!(overlay_lines(&h.core, &h.ui).is_empty());
        h.core.stop_play();
    }

    #[test]
    fn refresh_rebuilds_only_on_change_and_paces_the_asset_check() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        let mut state = NavToolsState::default();
        let t0 = Instant::now();
        assert!(refresh(&core, &mut state, t0), "first call builds");
        assert!(!refresh(&core, &mut state, t0), "nothing changed");
        assert!(
            !refresh(&core, &mut state, t0 + REVISION_POLL * 2),
            "polling an unchanged asset rebuilds nothing"
        );
        invalidate(&mut state);
        assert!(
            refresh(&core, &mut state, t0),
            "bakes and clears force a rebuild"
        );
    }

    #[test]
    fn fill_goes_to_the_renderer_lifted_and_only_while_shown() {
        let tri = [
            Vec3::new(-1.0, 0.0, -5.0),
            Vec3::new(1.0, 0.0, -5.0),
            Vec3::new(0.0, 0.0, -6.0),
        ];
        let t = to_triangles(&[(tri, Vec4::new(0.0, 0.5, 1.0, 0.35))]);
        assert_eq!(t.len(), 1);
        assert!(t[0].points.iter().all(|p| (p.y - FILL_LIFT).abs() < 1e-6));
        const { assert!(FILL_LIFT < 0.02, "under the outline") };
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        ui.nav_tools.triangles = t;
        assert!(overlay_triangles(&core, &ui).is_empty(), "overlay hidden");
        ui.view.navmesh = true;
        assert_eq!(overlay_triangles(&core, &ui).len(), 1);
    }
}

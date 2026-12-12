//! Inspector sections of the path components: Spline (its points, with the
//! one selected in the scene view highlighted), Path Follower (which path,
//! how it moves, a "New path" button when it has none) and Patrol (its
//! waypoints or route, with what it still needs to walk: a nav agent, a
//! navmesh).
//!
//! Each section says what is missing in plain words instead of leaving a
//! follower that silently never moves (the commonest mistake: a follower
//! with no path picked). Buttons that edit other entities or need the scene
//! (adding points, dropping them on the ground, creating a path) run
//! editor commands, so the menu, the palette and the scene view do the same.

use egui::{RichText, Ui};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{
    EntityId, NavAgent, NavMeshSurface, NavPatrol, PathFollower, PathMode, Spline, TangentMode,
    World,
};
use serde_json::Value as Json;

use super::commands::Command;
use super::icons;
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};

/// Most point rows the Spline section lists (the rest are edited in the
/// scene view).
pub const MAX_ROWS: usize = 64;

/// Inspector metadata of the path components: `(title, icon, category,
/// description)`.
#[must_use]
pub fn component_info(
    kind: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    match kind {
        "spline" => Some((
            "Spline",
            icons::PATH,
            "Level",
            "A smooth curve through points you place in the scene view: a route for path followers, patrols, cameras and scripts.",
        )),
        "path_follower" => Some((
            "Path Follower",
            icons::PATH,
            "Gameplay",
            "Moves this object along a spline while the game runs: platforms, carts, cameras, walking characters. No script needed.",
        )),
        "nav_patrol" => Some((
            "Patrol",
            icons::MAP_PIN,
            "Navigation",
            "Walks a nav agent from waypoint to waypoint, waiting at each: a guard's patrol, or one point for a Move To.",
        )),
        _ => None,
    }
}

/// Writes `value` back into `json` when `changed`.
fn store<T: serde::Serialize>(json: &mut Json, value: &T, changed: bool) -> bool {
    if changed && let Ok(v) = serde_json::to_value(value) {
        *json = v;
    }
    changed
}

fn warning(u: &mut Ui, text: &str) {
    u.label(
        RichText::new(format!("{}  {text}", icons::WARNING))
            .small()
            .color(PALETTE.warning),
    );
}

fn mode_row(u: &mut Ui, key: (&str, u64), mode: &mut PathMode, tip: &str) -> bool {
    let mut i = PathMode::ALL.iter().position(|m| m == mode).unwrap_or(0);
    let labels = PathMode::ALL.map(PathMode::label);
    if row_with_tip(u, "At the end", Some(tip), |u| {
        widgets::combo(u, key, &mut i, &labels)
    }) {
        *mode = PathMode::ALL[i];
        return true;
    }
    false
}

fn command_button(u: &mut Ui, cmd: Command, label: &str, tip: &str, out: &mut Vec<Command>) {
    if u.button(format!("{}  {label}", cmd.icon()))
        .on_hover_text(tip)
        .clicked()
    {
        out.push(cmd);
    }
}

/// A one-line summary of a spline: points, length, loop.
pub fn spline_summary(world: &World, id: EntityId) -> String {
    let Some(s) = world.get::<Spline>(id) else {
        return String::new();
    };
    let len = crate::core::splines::world_path(world, id).map_or(0.0, |p| p.length());
    format!(
        "{} points · {:.1} m{}",
        s.points.len(),
        len,
        if s.closed { " · closed loop" } else { "" }
    )
}

/// The Spline section. Returns whether the component changed.
pub fn spline_ui(
    u: &mut Ui,
    world: &World,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
    commands: &mut Vec<Command>,
) -> bool {
    let Ok(mut s) = serde_json::from_value::<Spline>(json.clone()) else {
        return reflect::edit_object(u, "spline", json, ctx);
    };
    let mut c = row_with_tip(
        u,
        "Closed loop",
        Some("Join the last point back to the first: a circuit, a lap, a loop around a room."),
        |u| u.checkbox(&mut s.closed, "").changed(),
    );
    u.label(
        RichText::new(spline_summary(world, id))
            .small()
            .color(PALETTE.text_dim),
    );
    let egui_ctx = u.ctx().clone();
    let mut selected = super::spline_edit::selected_point(&egui_ctx, id);
    if selected.is_some_and(|i| i >= s.points.len()) {
        selected = None;
    }
    let mut remove = None;
    for (i, p) in s.points.iter_mut().enumerate().take(MAX_ROWS) {
        let sel = selected == Some(i);
        u.horizontal(|u| {
            let label = RichText::new(format!("{:>2}", i + 1)).monospace();
            let label = if sel {
                label.color(PALETTE.accent).strong()
            } else {
                label
            };
            if u.selectable_label(sel, label)
                .on_hover_text("Select this point (its handles show in the scene view)")
                .clicked()
            {
                super::spline_edit::select_point(&egui_ctx, id, Some(i));
            }
            u.push_id(("spline_point", id.0, i), |u| {
                c |= widgets::vec3_fields(u, &mut p.position, 0.05);
            });
            if u.small_button(icons::X)
                .on_hover_text("Remove this point")
                .clicked()
            {
                remove = Some(i);
            }
        });
    }
    if s.points.len() > MAX_ROWS {
        widgets::hint(
            u,
            &format!(
                "{} more points: select them in the scene view",
                s.points.len() - MAX_ROWS
            ),
        );
    }
    if let Some(i) = remove {
        s.points.remove(i);
        super::spline_edit::select_point(&egui_ctx, id, None);
        c = true;
    }
    if let Some(i) = selected
        && let Some(p) = s.points.get_mut(i)
    {
        let mut m = TangentMode::ALL
            .iter()
            .position(|x| *x == p.mode)
            .unwrap_or(0);
        let labels = TangentMode::ALL.map(TangentMode::label);
        if row_with_tip(
            u,
            &format!("Point {} shape", i + 1),
            Some(
                "Smooth: handles follow the neighbours. Corner: straight lines meet here. Mirrored / Free: drag the handles in the scene view.",
            ),
            |u| widgets::combo(u, ("spline_mode", id.0), &mut m, &labels),
        ) {
            let resolved = s_handles(world, id, i);
            p.mode = TangentMode::ALL[m];
            // Hand-edited handles start from the curve's current shape.
            if p.mode.has_handles()
                && p.tangent_in == Vec3::ZERO
                && p.tangent_out == Vec3::ZERO
                && let Some((h_in, h_out)) = resolved
            {
                p.tangent_in = h_in;
                p.tangent_out = h_out;
            }
            c = true;
        }
    }
    u.horizontal_wrapped(|u| {
        command_button(
            u,
            Command::SplineAddPoint,
            "Add point",
            "Add a point after the selected one (or at the end)",
            commands,
        );
        command_button(
            u,
            Command::SplineDropToGround,
            "Drop to ground",
            "Put every point on the surface under it",
            commands,
        );
    });
    widgets::hint(
        u,
        "Drag points in the scene view (Shift: up/down, hold S: onto surfaces); Ctrl+click adds one where you click.",
    );
    let followers = crate::core::splines::followers_of(world, id);
    if !followers.is_empty() {
        let names: Vec<String> = followers.iter().map(|f| world.name(*f)).collect();
        widgets::hint(u, &format!("Followed by: {}", names.join(", ")));
    }
    store(json, &s, c)
}

/// The resolved handles of point `i` as stored now (before this frame's
/// inspector edits).
fn s_handles(world: &World, id: EntityId, i: usize) -> Option<(Vec3, Vec3)> {
    world.get::<Spline>(id).and_then(|s| s.handles(i))
}

/// The Path Follower section. Returns whether the component changed.
pub fn path_follower_ui(
    u: &mut Ui,
    world: &World,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
    commands: &mut Vec<Command>,
) -> bool {
    let Ok(mut f) = serde_json::from_value::<PathFollower>(json.clone()) else {
        return reflect::edit_object(u, "path_follower", json, ctx);
    };
    let mut path = f.path.is_valid().then_some(f.path);
    let mut c = false;
    if row_with_tip(
        u,
        "Path",
        Some("The object with the Spline to follow (drag it here from the hierarchy)."),
        |u| reflect::entity_field(u, ("path_follower", "path", id.0), &mut path, ctx),
    ) {
        f.path = path.unwrap_or(EntityId::INVALID);
        c = true;
    }
    let has_path = f.path.is_valid() && world.contains(f.path) && world.has::<Spline>(f.path);
    if !has_path {
        warning(
            u,
            if f.path.is_valid() {
                "That object has no Spline: pick a path (Create > Navigation > Path)."
            } else {
                "No path yet: pick one, or make one starting here."
            },
        );
        command_button(
            u,
            Command::NewPathForSelection,
            "New path",
            "Create a path starting at this object and follow it",
            commands,
        );
    } else if f.path == id {
        warning(u, "It cannot follow its own spline: use another object's.");
    } else {
        u.label(
            RichText::new(spline_summary(world, f.path))
                .small()
                .color(PALETTE.text_dim),
        );
    }
    c |= row_with_tip(u, "Speed", Some("Metres per second along the path."), |u| {
        widgets::drag_f32(u, &mut f.speed, 0.05, 0.0..=1000.0).changed()
    });
    c |= mode_row(
        u,
        ("path_follower_mode", id.0),
        &mut f.mode,
        "Once: stop (scripts get on_path_end). Loop: start again. Back and forth: turn round.",
    );
    c |= row_with_tip(
        u,
        "Wait at ends",
        Some("Seconds to wait at each end before going on."),
        |u| widgets::drag_f32(u, &mut f.wait_at_ends, 0.05, 0.0..=3600.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Ease near ends",
        Some(
            "Slow down this many metres before the ends of an open path (0: full speed to the end).",
        ),
        |u| widgets::drag_f32(u, &mut f.ease_distance, 0.05, 0.0..=1000.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Start at",
        Some("Where along the path it starts, in metres."),
        |u| widgets::drag_f32(u, &mut f.start_distance, 0.05, -1.0e6..=1.0e6).changed(),
    );
    c |= row_with_tip(
        u,
        "Face direction",
        Some("Turn to look where it is going (-Z is forward)."),
        |u| u.checkbox(&mut f.face_direction, "").changed(),
    );
    if f.face_direction {
        c |= row_with_tip(
            u,
            "Stay upright",
            Some(
                "Only turn left and right; off also tilts up and down slopes, like a roller-coaster car.",
            ),
            |u| u.checkbox(&mut f.upright, "").changed(),
        );
        c |= row_with_tip(
            u,
            "Turn speed",
            Some("Degrees per second when turning to face the path (0: at once)."),
            |u| widgets::drag_f32(u, &mut f.turn_speed, 1.0, 0.0..=3600.0).changed(),
        );
    }
    c |= row_with_tip(
        u,
        "Play on start",
        Some(
            "Start moving when the game starts; off waits for a script's follow_path() or resume_path().",
        ),
        |u| u.checkbox(&mut f.play_on_start, "").changed(),
    );
    let walks = world.has::<ember_runtime::core::CharacterController>(id);
    widgets::hint(
        u,
        if walks {
            "Walks the path through its Character Controller: it collides, and an Animator's speed parameter sees it walk."
        } else {
            "Placed on the path each step; with a kinematic Rigid Body it carries whoever stands on it."
        },
    );
    store(json, &f, c)
}

/// What a patrol on `id` still needs to walk, in words (`None`: ready).
pub fn patrol_problem(world: &World, id: EntityId, p: &NavPatrol) -> Option<&'static str> {
    if !world.has::<NavAgent>(id) {
        return Some("Needs a Nav Agent to walk: add one (Add Component > Nav Agent).");
    }
    let has_surface = world
        .entities()
        .into_iter()
        .any(|e| world.has::<NavMeshSurface>(e));
    if !has_surface {
        return Some(
            "The scene has no NavMesh Surface: add one (Create > Navigation) so agents can walk.",
        );
    }
    if p.route.is_valid() {
        if !world.contains(p.route) {
            return Some("The route object is gone: pick another or use waypoints.");
        }
        let route_points = world
            .get::<Spline>(p.route)
            .map_or_else(|| world.children_ordered(p.route).len(), |s| s.points.len());
        if route_points == 0 {
            return Some("The route has no points: give it a Spline or child markers.");
        }
    } else if p.waypoints.is_empty() {
        return Some("No waypoints yet: Ctrl+click in the scene view or press Add waypoint.");
    }
    None
}

/// The Patrol section. Returns whether the component changed.
pub fn nav_patrol_ui(
    u: &mut Ui,
    world: &World,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
    commands: &mut Vec<Command>,
) -> bool {
    let Ok(mut p) = serde_json::from_value::<NavPatrol>(json.clone()) else {
        return reflect::edit_object(u, "nav_patrol", json, ctx);
    };
    let mut c = false;
    if let Some(problem) = patrol_problem(world, id, &p) {
        warning(u, problem);
    }
    let mut route = p.route.is_valid().then_some(p.route);
    if row_with_tip(
        u,
        "Route",
        Some(
            "Optional: an object whose Spline points, or child markers in hierarchy order, are the waypoints (used instead of the list below).",
        ),
        |u| reflect::entity_field(u, ("nav_patrol", "route", id.0), &mut route, ctx),
    ) {
        p.route = route.unwrap_or(EntityId::INVALID);
        c = true;
    }
    if !p.route.is_valid() {
        let egui_ctx = u.ctx().clone();
        let selected = super::spline_edit::selected_point(&egui_ctx, id);
        let mut remove = None;
        for (i, w) in p.waypoints.iter_mut().enumerate().take(MAX_ROWS) {
            u.horizontal(|u| {
                let sel = selected == Some(i);
                if u.selectable_label(sel, RichText::new(format!("{:>2}", i + 1)).monospace())
                    .clicked()
                {
                    super::spline_edit::select_point(&egui_ctx, id, Some(i));
                }
                u.push_id(("patrol_point", id.0, i), |u| {
                    c |= widgets::vec3_fields(u, w, 0.05);
                });
                if u.small_button(icons::X)
                    .on_hover_text("Remove this waypoint")
                    .clicked()
                {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            p.waypoints.remove(i);
            super::spline_edit::select_point(&egui_ctx, id, None);
            c = true;
        }
        command_button(
            u,
            Command::PatrolAddWaypoint,
            "Add waypoint",
            "Add a waypoint after the selected one (Ctrl+click in the scene view puts it where you click)",
            commands,
        );
    }
    c |= mode_row(
        u,
        ("nav_patrol_mode", id.0),
        &mut p.mode,
        "Once: stop at the last waypoint (one waypoint: a Move To). Loop: back to the first. Back and forth: walk the route in reverse.",
    );
    c |= row_with_tip(u, "Wait", Some("Seconds to wait at each waypoint."), |u| {
        widgets::drag_f32(u, &mut p.wait, 0.05, 0.0..=3600.0).changed()
    });
    c |= row_with_tip(
        u,
        "Play on start",
        Some("Start walking when the game starts; off waits for a script's start_patrol()."),
        |u| u.checkbox(&mut p.play_on_start, "").changed(),
    );
    widgets::hint(
        u,
        "Walks with the Nav Agent's speed; on_destination_reached() runs at each waypoint.",
    );
    store(json, &p, c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::Transform;

    #[test]
    fn every_path_component_has_a_title() {
        for k in ["spline", "path_follower", "nav_patrol"] {
            let (title, _, cat, desc) = component_info(k).unwrap();
            assert!(!title.is_empty() && !cat.is_empty() && !desc.is_empty());
        }
        assert!(component_info("nav_agent").is_none());
    }

    #[test]
    fn a_patrol_says_what_it_still_needs() {
        let mut w = World::new();
        let guard = w.spawn_named("Guard");
        w.insert(guard, Transform::default()).unwrap();
        let mut p = NavPatrol::default();
        assert!(patrol_problem(&w, guard, &p).unwrap().contains("Nav Agent"));
        w.insert(guard, NavAgent::default()).unwrap();
        assert!(
            patrol_problem(&w, guard, &p)
                .unwrap()
                .contains("NavMesh Surface")
        );
        let s = w.spawn_named("Nav");
        w.insert(s, NavMeshSurface::default()).unwrap();
        assert!(
            patrol_problem(&w, guard, &p)
                .unwrap()
                .contains("No waypoints")
        );
        p.waypoints.push(Vec3::X);
        assert_eq!(patrol_problem(&w, guard, &p), None);
        let route = w.spawn_named("Route");
        p.route = route;
        assert!(patrol_problem(&w, guard, &p).unwrap().contains("no points"));
        w.insert(route, Spline::default()).unwrap();
        assert_eq!(patrol_problem(&w, guard, &p), None);
    }

    #[test]
    fn the_summary_names_points_length_and_loop() {
        let mut w = World::new();
        let e = w.spawn_named("P");
        w.insert(e, Transform::default()).unwrap();
        let mut s = Spline::through([Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0)], false);
        s.points[0].mode = TangentMode::Linear;
        w.insert(e, s).unwrap();
        assert_eq!(spline_summary(&w, e), "2 points · 10.0 m");
    }
}

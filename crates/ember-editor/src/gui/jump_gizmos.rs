//! Jump reach and jump pad trajectories in the Scene view.
//!
//! Level design for a platformer is a loop of "can the player make this
//! jump?". Testers placed platforms, pressed Play, failed the jump, stopped,
//! nudged and tried again. Like the jump arcs of Mario Maker or the
//! trajectory previews of Unreal's launch pads, the selected **Player** (a
//! Character Controller) and **Spawn Point** show a green arc of the
//! farthest straight jump at walking speed (with a ring at the height of the
//! jump and one where it lands), and a selected **Jump Pad** shows where it
//! throws the player. Everything is computed from the same numbers the game
//! uses: the scene's gravity, the controller's jump height and gravity
//! scale, the Player controller's `speed`, and the pad's `launch_speed`,
//! `target_height` and `push_forward` (overrides, else the script's
//! defaults).

use ember_runtime::core::glam::{Mat4, Vec3, Vec4};
use ember_runtime::core::{CharacterController, Collider, ColliderShape, EntityId, World};
use ember_runtime::renderer::DebugLine;

use crate::core::EditorCore;

/// The reach arc's colour (the docs call it "the green arc").
pub const REACH_COLOR: Vec4 = Vec4::new(0.35, 1.0, 0.45, 0.95);
/// The jump pad trajectory's colour.
pub const PAD_COLOR: Vec4 = Vec4::new(1.0, 0.8, 0.2, 0.95);
/// Walking speed assumed when the player has no Player controller (m/s,
/// the template's default).
pub const DEFAULT_SPEED: f32 = 6.0;
/// Segments of an arc.
const SEGMENTS: usize = 32;
/// The longest flight drawn (s): a pad that throws the player into space
/// still draws a finite line.
const MAX_FLIGHT: f32 = 8.0;

/// A float of the first script on `id` whose path ends with `script`: the
/// entity's override, else the script's default.
fn script_float(
    core: &EditorCore,
    world: &World,
    id: EntityId,
    script: &str,
    field: &str,
) -> Option<f32> {
    use ember_runtime::core::{FieldValue, Script};
    let s = world.get::<Script>(id)?;
    let (path, fields) = std::iter::once((&s.path, &s.fields))
        .chain(s.more.iter().map(|m| (&m.path, &m.fields)))
        .find(|(p, _)| p.ends_with(script))?;
    let value = match fields.get(field) {
        Some(FieldValue::Float(v)) => Some(*v),
        Some(FieldValue::Int(v)) => Some(*v as f64),
        _ => core
            .script_exports(path)
            .into_iter()
            .find(|e| e.name == field)
            .and_then(|e| match e.default {
                spark::Value::Float(v) => Some(v),
                spark::Value::Int(v) => Some(v as f64),
                _ => None,
            }),
    };
    value.map(|v| v as f32).filter(|v| v.is_finite())
}

/// Does `id` run a script whose path ends with `script`?
fn has_script(world: &World, id: EntityId, script: &str) -> bool {
    use ember_runtime::core::Script;
    world.get::<Script>(id).is_some_and(|s| {
        s.path.ends_with(script) || s.more.iter().any(|m| m.path.ends_with(script))
    })
}

/// How a character jumps: take-off speed (m/s), the gravity pulling it
/// (m/s², positive) and its walking speed (m/s).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JumpParams {
    /// Upward speed at take-off.
    pub takeoff: f32,
    /// Gravity's pull (positive).
    pub gravity: f32,
    /// Horizontal speed while jumping.
    pub speed: f32,
}

impl JumpParams {
    /// Time in the air of a jump that lands at the take-off height.
    pub fn flight(&self) -> f32 {
        2.0 * self.takeoff / self.gravity
    }

    /// Height of the jump.
    pub fn height(&self) -> f32 {
        self.takeoff * self.takeoff / (2.0 * self.gravity)
    }

    /// Horizontal distance of a jump that lands at the take-off height.
    pub fn reach(&self) -> f32 {
        self.speed * self.flight()
    }
}

/// The scene's gravity pull (m/s², positive; `None` without downward
/// gravity).
fn scene_gravity(core: &EditorCore) -> Option<f32> {
    let g = -core.settings.gravity.y;
    (g.is_finite() && g > 1e-3).then_some(g)
}

/// The jump of the character `id` (a Character Controller).
pub fn jump_params(core: &EditorCore, world: &World, id: EntityId) -> Option<JumpParams> {
    let c = world.get::<CharacterController>(id)?;
    let gravity = scene_gravity(core)? * c.gravity_scale;
    if !(gravity > 1e-3 && c.jump_height.is_finite() && c.jump_height > 0.0) {
        return None;
    }
    let speed = script_float(core, world, id, "player_controller.spk", "speed")
        .filter(|s| *s >= 0.0)
        .unwrap_or(DEFAULT_SPEED);
    Some(JumpParams {
        takeoff: (2.0 * gravity * c.jump_height).sqrt(),
        gravity,
        speed,
    })
}

/// The height of the feet of `id` below its origin (its capsule's bottom;
/// 0 without one).
fn feet_drop(world: &World, id: EntityId) -> f32 {
    match world.get::<Collider>(id).map(|c| *c) {
        Some(Collider {
            shape:
                ColliderShape::Capsule {
                    half_height,
                    radius,
                },
            offset,
            ..
        }) => half_height + radius - offset.y,
        _ => 0.0,
    }
}

/// A horizontal direction from a global transform's forward (-Z), or +X
/// when it points straight up or down.
fn flat_forward(m: Mat4) -> Vec3 {
    let f = m.transform_vector3(Vec3::NEG_Z);
    let flat = Vec3::new(f.x, 0.0, f.z);
    flat.try_normalize().unwrap_or(Vec3::NEG_Z)
}

fn push_line(out: &mut Vec<DebugLine>, a: Vec3, b: Vec3, color: Vec4) {
    out.push(DebugLine {
        a,
        b,
        color,
        depth_test: false,
    });
}

/// A horizontal circle.
fn ring(out: &mut Vec<DebugLine>, center: Vec3, radius: f32, color: Vec4) {
    let n = 48;
    let at = |k: usize| {
        let a = k as f32 / n as f32 * std::f32::consts::TAU;
        center + Vec3::new(a.cos(), 0.0, a.sin()) * radius
    };
    for k in 0..n {
        push_line(out, at(k), at(k + 1), color);
    }
}

/// The points of a throw from `start` with velocity `v` under `gravity`
/// (positive, pulling down), until it comes back to the start's height
/// (or [`MAX_FLIGHT`]).
pub fn throw_points(start: Vec3, v: Vec3, gravity: f32) -> Vec<Vec3> {
    let rise = if v.y > 0.0 { 2.0 * v.y / gravity } else { 0.0 };
    // Falling from the start height takes one more second of drawing.
    let total = (rise.max(0.5)).min(MAX_FLIGHT);
    (0..=SEGMENTS)
        .map(|k| {
            let t = total * k as f32 / SEGMENTS as f32;
            start + v * t + Vec3::new(0.0, -0.5 * gravity * t * t, 0.0)
        })
        .collect()
}

fn polyline(out: &mut Vec<DebugLine>, points: &[Vec3], color: Vec4) {
    for w in points.windows(2) {
        push_line(out, w[0], w[1], color);
    }
}

/// The reach of a jump from the feet at `feet`, facing `forward`: the arc
/// of the farthest straight jump, a ring at its height (what can be jumped
/// onto) and one at its length (how far a gap can be).
pub fn reach_lines(out: &mut Vec<DebugLine>, feet: Vec3, forward: Vec3, jump: JumpParams) {
    let v = forward * jump.speed + Vec3::Y * jump.takeoff;
    polyline(out, &throw_points(feet, v, jump.gravity), REACH_COLOR);
    let faint = REACH_COLOR * Vec4::new(1.0, 1.0, 1.0, 0.45);
    ring(
        out,
        feet + Vec3::Y * jump.height(),
        jump.reach() * 0.5,
        faint,
    );
    ring(out, feet, jump.reach(), faint);
}

/// Adds the jump helpers of the selected `id`: reach for a character or a
/// spawn point, the trajectory for a jump pad.
pub fn jump_lines(out: &mut Vec<DebugLine>, core: &EditorCore, world: &World, id: EntityId) {
    let m = world.global_transform(id).matrix();
    let pos = m.w_axis.truncate();
    if world.has::<CharacterController>(id) {
        if let Some(jump) = jump_params(core, world, id) {
            let feet = pos - Vec3::Y * feet_drop(world, id);
            reach_lines(out, feet, flat_forward(m), jump);
        }
        return;
    }
    let player =
        crate::core::playtest::find_player(world).filter(|p| world.has::<CharacterController>(*p));
    if has_script(world, id, "spawn_point.spk") {
        if let Some(jump) = player.and_then(|p| jump_params(core, world, p)) {
            reach_lines(out, pos, flat_forward(m), jump);
        }
    }
    if has_script(world, id, "jump_pad.spk") {
        let gravity = player
            .and_then(|p| jump_params(core, world, p))
            .map(|j| j.gravity)
            .or_else(|| scene_gravity(core));
        let Some(gravity) = gravity else { return };
        let up = m
            .transform_vector3(Vec3::Y)
            .try_normalize()
            .unwrap_or(Vec3::Y);
        let fwd = m
            .transform_vector3(Vec3::NEG_Z)
            .try_normalize()
            .unwrap_or(Vec3::NEG_Z);
        let launch = pad_launch_speed(
            script_float(core, world, id, "jump_pad.spk", "launch_speed").unwrap_or(14.0),
            script_float(core, world, id, "jump_pad.spk", "target_height").unwrap_or(0.0),
            gravity,
        );
        let push = script_float(core, world, id, "jump_pad.spk", "push_forward").unwrap_or(0.0);
        let points = throw_points(pos, up * launch + fwd * push, gravity);
        polyline(out, &points, PAD_COLOR);
        // A cross at the top of the throw.
        if let Some(top) = points.iter().copied().max_by(|a, b| a.y.total_cmp(&b.y)) {
            for d in [Vec3::X, Vec3::Z] {
                push_line(out, top - d * 0.3, top + d * 0.3, PAD_COLOR);
            }
        }
    }
}

/// The speed a jump pad launches at: enough for `target_height` metres
/// when that is set (> 0), else `launch_speed`. The Jump Pad script does
/// the same sum.
pub fn pad_launch_speed(launch_speed: f32, target_height: f32, gravity: f32) -> f32 {
    if target_height > 0.0 && gravity > 0.0 {
        (2.0 * gravity * target_height).sqrt()
    } else {
        launch_speed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_jump_reaches_its_height_and_length() {
        // The Character Controller's default 1.2 m jump at 6 m/s.
        let g = 9.81;
        let jump = JumpParams {
            takeoff: (2.0 * g * 1.2f32).sqrt(),
            gravity: g,
            speed: 6.0,
        };
        assert!((jump.height() - 1.2).abs() < 1e-4);
        assert!((jump.reach() - 5.93).abs() < 0.05, "{}", jump.reach());
        let mut lines = Vec::new();
        reach_lines(&mut lines, Vec3::ZERO, Vec3::NEG_Z, jump);
        let top = lines
            .iter()
            .filter(|l| l.color == REACH_COLOR)
            .map(|l| l.a.y.max(l.b.y))
            .fold(0.0f32, f32::max);
        assert!(
            (top - 1.2).abs() < 0.05,
            "the arc peaks at the jump height: {top}"
        );
        let far = lines
            .iter()
            .filter(|l| l.color == REACH_COLOR)
            .map(|l| -l.b.z)
            .fold(0.0f32, f32::max);
        assert!(
            (far - jump.reach()).abs() < 0.05,
            "and lands at its reach: {far}"
        );
    }

    #[test]
    fn a_pad_with_a_target_height_throws_that_high() {
        let g = 9.81;
        let v = pad_launch_speed(14.0, 5.0, g);
        let points = throw_points(Vec3::ZERO, Vec3::Y * v, g);
        let top = points.iter().map(|p| p.y).fold(0.0f32, f32::max);
        assert!((top - 5.0).abs() < 0.05, "{top}");
        assert_eq!(pad_launch_speed(14.0, 0.0, g), 14.0);
    }

    #[test]
    fn selected_players_spawns_and_pads_draw_their_jumps() {
        use crate::gui::commands::create_preset;
        use crate::gui::state::UiState;
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        create_preset(&mut core, &mut ui, "Player Character", None);
        let player = core.selection.primary().unwrap();
        let mut lines = Vec::new();
        jump_lines(&mut lines, &core, &core.world, player);
        assert!(
            lines.iter().any(|l| l.color == REACH_COLOR),
            "the player shows its reach"
        );
        use crate::core::gameplay_presets::GameplayPreset;
        for preset in [GameplayPreset::SpawnPoint, GameplayPreset::JumpPad] {
            let id = core
                .create_gameplay(preset, Vec3::new(4.0, 0.0, 0.0), None)
                .unwrap();
            let mut lines = Vec::new();
            jump_lines(&mut lines, &core, &core.world, id);
            assert!(!lines.is_empty(), "{preset:?} draws its jump");
        }
    }
}

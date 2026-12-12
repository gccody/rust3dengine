//! Spark bindings for the character motor (`walk`, `jump`,
//! `character_velocity`, `just_landed` and the motor tuning setters).
//!
//! The low-level controller bindings (`move_and_slide`, `is_grounded`,
//! step/slope/snap setters) live in `bindings_physics.rs`; these are the
//! high-level layer the Player controller template and the sample projects
//! use, so a playable character is a handful of script lines that cannot get
//! gravity, jump timing or ground snapping wrong. Arguments are validated
//! like every binding (alive entities, finite numbers, sane ranges).

use ember_core::CharacterController;
use ember_core::EntityId;
use ember_core::glam::Vec3;
use ember_physics::MAX_JUMP_HEIGHT;
use spark::{HostRegistry, Type, Value};

use crate::bindings::{R, alive, entity, finite_f32, finite3, float, unit, vec3};
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// The controller of `id`, or an actionable error.
fn controller(s: &GameState, id: EntityId) -> Result<CharacterController, String> {
    s.world
        .get::<CharacterController>(id)
        .map(|c| *c)
        .ok_or_else(|| {
            format!(
                "entity {id} has no character controller (call add_character_controller() first)"
            )
        })
}

/// Changes one motor setting of `id`'s controller.
fn edit(s: &mut GameState, id: EntityId, f: impl FnOnce(&mut CharacterController)) -> R {
    alive(s, id)?;
    let mut c = controller(s, id)?;
    f(&mut c);
    s.world.insert(id, c).map_err(|e| e.to_string())?;
    unit()
}

/// Fastest character velocity scripts may set (m/s).
const MAX_CHARACTER_SPEED: f32 = 1.0e4;

/// Replaces the velocity of the walking character `id` (its controller's up axis is
/// `up`): `character_velocity = v`, and `velocity = v` on a character controller.
pub(crate) fn set_character_velocity(
    s: &mut GameState,
    id: EntityId,
    up: Vec3,
    v: Vec3,
) -> Result<(), String> {
    if v.length() > MAX_CHARACTER_SPEED {
        return Err(format!(
            "a character's velocity must be at most {MAX_CHARACTER_SPEED} m/s, got {}",
            v.length()
        ));
    }
    s.physics.set_character_velocity(id, up, v);
    Ok(())
}

/// Registers every binding of this module.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "walk",
        &[Type::Vec3, Type::Float],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let wish = finite3(vec3(a, 1)?, "velocity")?;
            let dt = finite_f32(float(a, 2)?, "dt")?;
            controller(s, id)?;
            let moved = s
                .physics
                .walk_character(&mut s.world, id, wish, dt)
                .map_err(|e| e.to_string())?;
            Ok(Value::Vec3(moved.translation))
        }
    ));
    reg!(r.method(
        e.clone(),
        "jump",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            controller(s, id)?;
            s.physics.jump_character(id);
            unit()
        }
    ));
    reg!(r.property(
        e.clone(),
        "character_velocity",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let up = controller(s, id)?.up;
            Ok(Value::Vec3(s.physics.character_velocity(id, up)))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let v = finite3(vec3(a, 1)?, "character_velocity")?;
            let up = controller(s, id)?.up;
            set_character_velocity(s, id, up, v)?;
            unit()
        }
    ));
    reg!(r.readonly_property(
        e.clone(),
        "just_landed",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(s.physics.character_landed(id)))
        }
    ));
    reg!(r.readonly_property(
        e.clone(),
        "just_jumped",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(s.physics.character_jumped(id)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_jump_height",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let h = finite_f32(float(a, 1)?, "jump height")?;
            if !(0.0..=MAX_JUMP_HEIGHT).contains(&h) {
                return Err(format!(
                    "jump height must be between 0 and {MAX_JUMP_HEIGHT} m, got {h}"
                ));
            }
            edit(s, entity(a, 0)?, |c| c.jump_height = h)
        }
    ));
    reg!(r.method(
        e,
        "set_gravity_scale",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let g = finite_f32(float(a, 1)?, "gravity scale")?;
            if g.abs() > 100.0 {
                return Err(format!(
                    "gravity scale must be between -100 and 100, got {g}"
                ));
            }
            edit(s, entity(a, 0)?, |c| c.gravity_scale = g)
        }
    ));
    Ok(())
}

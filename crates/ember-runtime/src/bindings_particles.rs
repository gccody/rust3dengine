//! Spark bindings for particle emitters: entity methods that start, stop, clear and burst
//! an emitter, query it, and change its emission rate.
//!
//! Every method requires a live entity with a `particle_emitter` component; the emitter's
//! runtime state ([`crate::particles`]) is created on first use, so scripts can drive an
//! emitter in `on_start` before the particle system has run. Counts and rates are bounded
//! and must be finite, so a script cannot make the simulation unbounded.

use ember_core::particles::{MAX_BURST_COUNT, MAX_RATE};
use ember_core::{EntityId, ParticleEmitter};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, entity, finite_f32, float, int, unit};
use crate::particles;
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// The live emitter entity of argument 0.
fn emitter(s: &GameState, a: &[Value]) -> Result<EntityId, String> {
    let id = entity(a, 0)?;
    alive(s, id)?;
    if !s.world.has::<ParticleEmitter>(id) {
        return Err(format!(
            "entity {id} has no particle_emitter component (add one in the editor or with \
             set_component)"
        ));
    }
    Ok(id)
}

/// Registers the particle bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "play_particles",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = emitter(s, a)?;
            particles::play(&mut s.world, id)?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "stop_particles",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = emitter(s, a)?;
            particles::stop(&mut s.world, id)?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "clear_particles",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = emitter(s, a)?;
            particles::clear(&mut s.world, id)?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "burst_particles",
        &[Type::Int],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = emitter(s, a)?;
            let n = int(a, 1)?;
            let count = u32::try_from(n)
                .ok()
                .filter(|c| *c <= MAX_BURST_COUNT)
                .ok_or_else(|| format!("burst count must be in 0..={MAX_BURST_COUNT}, got {n}"))?;
            Ok(Value::Int(i64::from(particles::burst(
                &mut s.world,
                id,
                count,
            )?)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "particles_playing",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = emitter(s, a)?;
            particles::ensure_state(&mut s.world, id)?;
            Ok(Value::Bool(particles::status(&s.world, id).0))
        }
    ));
    reg!(r.method(
        e.clone(),
        "particle_count",
        &[],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = emitter(s, a)?;
            particles::ensure_state(&mut s.world, id)?;
            Ok(Value::Int(particles::status(&s.world, id).1 as i64))
        }
    ));
    reg!(r.property(
        e,
        "particle_rate",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = emitter(s, a)?;
            let rate = s.world.get::<ParticleEmitter>(id).map_or(0.0, |c| c.rate);
            Ok(Value::Float(f64::from(rate)))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = emitter(s, a)?;
            let v = finite_f32(float(a, 1)?, "particle_rate")?;
            if !(0.0..=MAX_RATE).contains(&v) {
                return Err(format!("particle_rate must be in 0..={MAX_RATE}, got {v}"));
            }
            if let Some(mut c) = s.world.get_mut::<ParticleEmitter>(id) {
                c.rate = v;
            }
            unit()
        }
    ));
    Ok(())
}

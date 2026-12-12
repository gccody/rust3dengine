//! Spark bindings of the sequencer: playing, pausing, stopping and seeking the sequence of
//! an entity's Sequence Player, reading its playhead, and the `on_sequence_event` /
//! `on_sequence_finished` hooks (see [`crate::sequencer`] and `docs/sequencer.md`).

use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, entity, float, string};
use crate::sequencer::{self, SEQUENCE_EVENT_HOOK, SEQUENCE_FINISHED_HOOK};
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// Registers the sequencer bindings and hooks.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.hook(SEQUENCE_EVENT_HOOK, &[Type::Str]));
    reg!(r.hook(SEQUENCE_FINISHED_HOOK, &[Type::Str]));
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "play_sequence",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            sequencer::play(s, id)?;
            Ok(Value::Unit)
        }
    ));
    reg!(r.method(
        e.clone(),
        "pause_sequence",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            sequencer::pause(s, id)?;
            Ok(Value::Unit)
        }
    ));
    reg!(r.method(
        e.clone(),
        "stop_sequence",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            sequencer::stop(s, id)?;
            Ok(Value::Unit)
        }
    ));
    reg!(r.method(
        e.clone(),
        "seek_sequence",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            sequencer::seek(s, id, float(a, 1)? as f32)?;
            Ok(Value::Unit)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_sequence",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let path =
                ember_core::sequence::sequence_path(string(a, 1)?).map_err(|e| e.to_string())?;
            let mut player = s
                .world
                .get::<ember_core::SequencePlayer>(id)
                .map(|p| (*p).clone())
                .unwrap_or_default();
            player.sequence = path;
            player.play_on_start = false;
            s.world.insert(id, player).map_err(|e| e.to_string())?;
            sequencer::stop(s, id)?;
            Ok(Value::Unit)
        }
    ));
    reg!(r.method(
        e.clone(),
        "sequence_time",
        &[],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Float(f64::from(sequencer::status(s, id)?.0)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "sequence_duration",
        &[],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Float(f64::from(sequencer::status(s, id)?.1)))
        }
    ));
    reg!(r.method(
        e,
        "is_sequence_playing",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(sequencer::status(s, id)?.2))
        }
    ));
    Ok(())
}

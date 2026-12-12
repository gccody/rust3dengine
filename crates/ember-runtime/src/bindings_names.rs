//! Which `str` arguments of the engine API name something the project
//! defines: an input action, an audio bus, a scene or prefab file, an
//! animation parameter.
//!
//! Such a name is only looked up when the call runs: a typo in
//! `input.action_pressed("quiksave")` compiles cleanly, then fails every
//! frame (and cuts the rest of the hook short). The compiler lists every
//! string literal passed to these arguments
//! ([`spark::Module::named_literals`]), so the editor, the language server
//! and `ember-editor check` compare them with the project before the game
//! runs and offer the closest existing name as a quick fix. Arguments of
//! functions that *ask* whether a name exists (`input.has_action`,
//! `audio.has_bus`) are deliberately not listed.

use spark::HostRegistry;

use crate::GameState;

/// An action of the project's input map (`input.ron`).
pub const INPUT_ACTION: &str = "input_action";
/// A context of the project's input map.
pub const INPUT_CONTEXT: &str = "input_context";
/// An audio bus: a built-in one or one of the project's audio settings.
pub const AUDIO_BUS: &str = "audio_bus";
/// A parameter of one of the project's animation graphs.
pub const ANIM_PARAM: &str = "anim_param";
/// A state of one of the project's animation graphs.
pub const ANIM_STATE: &str = "anim_state";
/// A collision layer of the project's physics settings.
pub const PHYSICS_LAYER: &str = "physics_layer";
/// A `.sequence` file.
pub const SEQUENCE: &str = "sequence";

/// `(function, argument, kind)`: the argument (0-based, receiver not
/// counted) names something of that kind. Asset kinds are the names of
/// [`crate::bindings::ASSET_TYPES`] (`prefab`, `scene`, `sound`, ...).
pub const NAMED_ARGS: &[(&str, usize, &str)] = &[
    // Input actions and contexts.
    ("input.action_down", 0, INPUT_ACTION),
    ("input.action_pressed", 0, INPUT_ACTION),
    ("input.action_released", 0, INPUT_ACTION),
    ("input.action_value", 0, INPUT_ACTION),
    ("input.action_vector", 0, INPUT_ACTION),
    ("input.vector", 0, INPUT_ACTION),
    ("input.vector", 1, INPUT_ACTION),
    ("input.vector", 2, INPUT_ACTION),
    ("input.vector", 3, INPUT_ACTION),
    ("input.vector_deadzone", 0, INPUT_ACTION),
    ("input.vector_deadzone", 1, INPUT_ACTION),
    ("input.vector_deadzone", 2, INPUT_ACTION),
    ("input.vector_deadzone", 3, INPUT_ACTION),
    ("input.action_bindings", 0, INPUT_ACTION),
    ("input.add_binding", 0, INPUT_ACTION),
    ("input.remove_binding", 0, INPUT_ACTION),
    ("input.clear_bindings", 0, INPUT_ACTION),
    ("input.action_context", 0, INPUT_ACTION),
    ("input.action_triggered", 0, INPUT_ACTION),
    ("input.action_hold_time", 0, INPUT_ACTION),
    ("input.buffered", 0, INPUT_ACTION),
    ("input.consume", 0, INPUT_ACTION),
    ("input.player_action_down", 1, INPUT_ACTION),
    ("input.player_action_pressed", 1, INPUT_ACTION),
    ("input.player_action_released", 1, INPUT_ACTION),
    ("input.player_action_triggered", 1, INPUT_ACTION),
    ("input.player_action_value", 1, INPUT_ACTION),
    ("input.player_action_vector", 1, INPUT_ACTION),
    ("input.player_buffered", 1, INPUT_ACTION),
    ("input.player_consume", 1, INPUT_ACTION),
    ("input.set_context_enabled", 0, INPUT_CONTEXT),
    ("input.context_enabled", 0, INPUT_CONTEXT),
    ("input.set_context_priority", 0, INPUT_CONTEXT),
    ("input.context_priority", 0, INPUT_CONTEXT),
    ("input.set_player_context", 1, INPUT_CONTEXT),
    ("input.player_context_enabled", 1, INPUT_CONTEXT),
    // Files.
    ("world.instantiate", 0, "prefab"),
    ("world.spawn_model", 0, "model"),
    ("scene.load", 0, "scene"),
    ("scene.load_async", 0, "scene"),
    ("scene.load_additive", 0, "scene"),
    ("audio.play", 0, "sound"),
    ("audio.play_at", 0, "sound"),
    ("audio.play_looped", 0, "sound"),
    ("audio.play_looped_at", 0, "sound"),
    ("audio.play_on", 0, "sound"),
    ("audio.play_at_on", 0, "sound"),
    ("audio.play_looped_on", 0, "sound"),
    ("audio.play_fade", 0, "sound"),
    ("audio.play_music", 0, "sound"),
    ("audio.crossfade_music", 0, "sound"),
    ("audio.preload", 0, "sound"),
    ("entity.play_clip", 0, "sound"),
    ("entity.play_clip_looped", 0, "sound"),
    ("ui.image", 0, "texture"),
    ("entity.set_sequence", 0, SEQUENCE),
    // Audio buses.
    ("audio.play_on", 1, AUDIO_BUS),
    ("audio.play_at_on", 2, AUDIO_BUS),
    ("audio.play_looped_on", 1, AUDIO_BUS),
    ("audio.set_bus_volume", 0, AUDIO_BUS),
    ("audio.bus_volume", 0, AUDIO_BUS),
    ("audio.set_bus_volume_db", 0, AUDIO_BUS),
    ("audio.bus_volume_db", 0, AUDIO_BUS),
    ("audio.fade_bus", 0, AUDIO_BUS),
    ("audio.set_bus_muted", 0, AUDIO_BUS),
    ("audio.bus_muted", 0, AUDIO_BUS),
    ("audio.set_bus_pausable", 0, AUDIO_BUS),
    ("audio.bus_pausable", 0, AUDIO_BUS),
    ("audio.bus_paused", 0, AUDIO_BUS),
    ("audio.add_effect", 0, AUDIO_BUS),
    ("audio.remove_effect", 0, AUDIO_BUS),
    ("audio.has_effect", 0, AUDIO_BUS),
    ("audio.set_effect_param", 0, AUDIO_BUS),
    ("audio.effect_param", 0, AUDIO_BUS),
    // Animation graphs.
    ("entity.set_anim_float", 0, ANIM_PARAM),
    ("entity.set_anim_int", 0, ANIM_PARAM),
    ("entity.set_anim_bool", 0, ANIM_PARAM),
    ("entity.set_anim_trigger", 0, ANIM_PARAM),
    ("entity.reset_anim_trigger", 0, ANIM_PARAM),
    ("entity.anim_float", 0, ANIM_PARAM),
    ("entity.anim_int", 0, ANIM_PARAM),
    ("entity.anim_bool", 0, ANIM_PARAM),
    ("entity.play_anim_state", 1, ANIM_STATE),
    // Physics.
    ("physics.layer", 0, PHYSICS_LAYER),
];

/// Declares [`NAMED_ARGS`] (call after every function is registered).
///
/// # Errors
/// Fails if an entry names a function or argument that is not registered
/// (a binding was renamed without updating the table).
pub fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    for (function, arg, kind) in NAMED_ARGS {
        r.name_arg(function, *arg, kind)
            .map_err(|e| format!("bindings_names: {e}"))?;
    }
    Ok(())
}

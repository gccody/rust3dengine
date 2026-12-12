//! Ember's Spark library: modules written in Spark that ship with the
//! engine and that any script imports by an `ember/` path
//! (`import "ember/state_machine.spk" as fsm`).
//!
//! Gameplay code keeps rewriting the same small helpers (state machines,
//! behaviour trees); shipping them as plain Spark modules gives every
//! project a tested version that reads like the project's own code, runs
//! in every execution tier and is exported with the game like any import.
//! A project file at the same path takes precedence, so a project can
//! copy a module and change it.

/// The import path prefix of library modules.
pub const PREFIX: &str = "ember/";

/// The library modules: import path and source.
pub const MODULES: &[(&str, &str)] = &[
    (
        "ember/state_machine.spk",
        include_str!("library/state_machine.spk"),
    ),
    (
        "ember/behavior_tree.spk",
        include_str!("library/behavior_tree.spk"),
    ),
];

/// The import path of the state machine module.
pub const STATE_MACHINE: &str = "ember/state_machine.spk";

/// What a running `ember/state_machine.spk` machine holds (see
/// [`machine_fields`]): the editor shows it live during Play.
#[derive(Clone, Debug, PartialEq)]
pub struct MachineFields {
    /// The current state, as the script would print it (`Chase`).
    pub state: String,
    /// The state before the last change.
    pub previous: String,
    /// Seconds in the current state.
    pub elapsed: f64,
    /// `update` calls in the current state.
    pub frames: i64,
    /// State changes so far.
    pub changes: i64,
}

/// A state of a machine as text: an enum's variant name (with its payload,
/// if any), a string as itself, anything else as the script prints it.
fn state_text(v: &spark::Value) -> String {
    match v {
        spark::Value::Str(s) => s.to_string(),
        spark::Value::Enum(e) if e.payload().is_empty() => e.variant().to_string(),
        other => other.to_string(),
    }
}

/// The fields of `value` if it is a machine of `ember/state_machine.spk`
/// (a `Machine<S>` made by `fsm.start`); `None` for anything else, a
/// project's own struct of the same name included.
#[must_use]
pub fn machine_fields(value: &spark::Value) -> Option<MachineFields> {
    let spark::Value::Struct(s) = value else {
        return None;
    };
    let ty = s.ty();
    let name = ty.name();
    if ty.module() != STATE_MACHINE || !(name == "Machine" || name.starts_with("Machine<")) {
        return None;
    }
    Some(MachineFields {
        state: state_text(s.field("state")?),
        previous: state_text(s.field("previous")?),
        elapsed: s.field("elapsed")?.as_float()?,
        frames: s.field("frames")?.as_int()?,
        changes: s.field("changes")?.as_int()?,
    })
}

/// The source of library module `path` (a normalized import path).
#[must_use]
pub fn source(path: &str) -> Option<&'static str> {
    if !path.starts_with(PREFIX) {
        return None;
    }
    MODULES.iter().find(|(p, _)| *p == path).map(|(_, s)| *s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modules_are_found_by_their_import_path_only() {
        assert!(source("ember/state_machine.spk").is_some());
        assert!(source("ember/behavior_tree.spk").is_some());
        assert!(source("ember/missing.spk").is_none());
        assert!(source("scripts/state_machine.spk").is_none());
        for (path, src) in MODULES {
            let (_, diags) = spark::parser::parse(src);
            assert!(diags.is_empty(), "{path}: {diags:?}");
        }
    }
}

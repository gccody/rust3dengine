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

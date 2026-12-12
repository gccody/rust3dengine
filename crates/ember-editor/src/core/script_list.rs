//! An entity's script list and its signal connections, as editor
//! operations.
//!
//! The inspector and the RPC API both go through these, so a script added,
//! removed or reordered, or a signal connected, is one undo step whichever
//! way it was done, and the same checks apply: the inspector's "Events"
//! section only offers `pub fn`s that fit the signal, and
//! [`EditorCore::connection_problems`] explains (as a warning next to the
//! connection) why a saved connection cannot work: the scripts changed, the
//! target was deleted, the argument no longer fits.

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::{EntityId, FieldValue, Script, SignalConnection, World};
use ember_runtime::spark::{self, PublicFn, ScriptInterface, Type};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Most scripts one entity may run.
pub const MAX_SCRIPTS_PER_ENTITY: usize = 32;

/// Most signal connections one script of an entity may have.
pub const MAX_CONNECTIONS_PER_SCRIPT: usize = 64;

/// A `pub fn` of a target entity's script that a signal can be connected to.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectableFn {
    /// The script declaring it.
    pub script: String,
    /// The function.
    pub function: PublicFn,
    /// It takes the signal's values (before the bound arguments); otherwise
    /// it only takes the bound arguments.
    pub takes_signal_values: bool,
}

/// The type of a constant connection argument.
pub fn field_type(v: &FieldValue) -> Type {
    match v {
        FieldValue::Bool(_) => Type::Bool,
        FieldValue::Int(_) => Type::Int,
        FieldValue::Float(_) => Type::Float,
        FieldValue::Str(_) => Type::Str,
        FieldValue::Vec2(_) => Type::Vec2,
        FieldValue::Vec3(_) => Type::Vec3,
        FieldValue::Quat(_) => Type::Quat,
        FieldValue::Entity(_) => Type::Entity,
    }
}

/// A default constant argument for a parameter of type `ty`, if the
/// inspector can edit one.
pub fn default_arg(ty: &Type) -> Option<FieldValue> {
    Some(match ty {
        Type::Bool => FieldValue::Bool(false),
        Type::Int => FieldValue::Int(0),
        Type::Float => FieldValue::Float(0.0),
        Type::Str => FieldValue::Str(String::new()),
        Type::Vec2 => FieldValue::Vec2(Default::default()),
        Type::Vec3 => FieldValue::Vec3(Default::default()),
        Type::Quat => FieldValue::Quat(Default::default()),
        Type::Entity | Type::Script(_) => FieldValue::Entity(EntityId::INVALID),
        _ => return None,
    })
}

fn script_of(w: &World, id: EntityId) -> EditorResult<Script> {
    if !w.contains(id) {
        return Err(invalid(format!("entity {id} does not exist")));
    }
    w.get::<Script>(id)
        .map(|s| (*s).clone())
        .ok_or_else(|| invalid(format!("entity {id} has no script")))
}

fn check_index(script: &Script, index: usize) -> EditorResult<()> {
    if index >= script.len() {
        return Err(invalid(format!(
            "the entity has {} script(s); there is no script {index}",
            script.len()
        )));
    }
    Ok(())
}

impl EditorCore {
    /// Is the `.spk` file at `path` a module, a file of shared functions,
    /// constants and types that is imported rather than run on an entity?
    /// It is when it declares no state, signal or `pub fn` (spec §5.8) and
    /// no hook or handler (`on_…`): such a file does nothing attached.
    /// Files that do not parse or cannot be read count as scripts (the
    /// user should see them). Cached by source hash.
    pub fn is_module_script(&self, path: &str) -> bool {
        let Ok(source) = self.assets.read_string(path) else {
            return false;
        };
        let hash = spark::source_hash(&source);
        if let Some(&(h, module)) = self.module_cache.borrow().get(path)
            && h == hash
        {
            return module;
        }
        let (program, diags) = spark::parser::parse(&source);
        let module = diags.iter().all(|d| d.severity != spark::Severity::Error)
            && !program.is_script()
            && !program
                .items
                .iter()
                .any(|i| matches!(i, spark::ast::Item::Fn(f) if f.name.name.starts_with("on_")));
        self.module_cache
            .borrow_mut()
            .insert(path.to_string(), (hash, module));
        module
    }

    /// The project's scripts that can run on an entity (every `.spk` file
    /// but modules, see [`EditorCore::is_module_script`], and editor
    /// plugins and their libraries under `editor/` and `addons/`, see
    /// [`super::plugins::is_editor_script`]), sorted.
    pub fn attachable_scripts(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .assets
            .list()
            .into_iter()
            .filter(|p| {
                p.ends_with(".spk")
                    && !super::plugins::is_editor_script(p)
                    && !self.is_module_script(p)
            })
            .collect();
        out.sort();
        out
    }

    /// The interface (public variables, `pub fn`s, signals) of a script,
    /// or `None` when it does not compile. Cached with
    /// [`EditorCore::script_exports`].
    pub fn script_interface(&self, path: &str) -> Option<ScriptInterface> {
        let _ = self.script_exports(path);
        self.export_cache
            .borrow()
            .get(path)
            .and_then(|c| c.interface.clone())
    }

    /// Adds a script to the end of an entity's list (creating the Script
    /// component if it has none), with the tags and body its template needs
    /// (see [`EditorCore::attach_script`]). One undo step. Returns its
    /// position and what else changed.
    ///
    /// # Errors
    /// Unknown entity, a path that is not a project `.spk` file, or too
    /// many scripts.
    pub fn add_script(
        &mut self,
        id: EntityId,
        path: &str,
    ) -> EditorResult<(usize, super::AttachOutcome)> {
        let path = ember_runtime::core::assets::normalize_path(path)
            .map_err(|e| invalid(e.to_string()))?;
        if !path.ends_with(".spk") {
            return Err(invalid(format!("`{path}` is not a script (.spk)")));
        }
        if !self.assets.exists(&path) {
            return Err(invalid(format!("script `{path}` does not exist")));
        }
        self.attach(id, &path, super::script_attach::AttachMode::Add)
    }

    /// Removes the script at `index` of an entity's list (the Script
    /// component goes away with its last script).
    ///
    /// # Errors
    /// Unknown entity, no script there.
    pub fn remove_script(&mut self, id: EntityId, index: usize) -> EditorResult<()> {
        self.edit("Remove Script", |w, _| {
            let script = script_of(w, id)?;
            check_index(&script, index)?;
            let mut entries = script.entries();
            entries.remove(index);
            match Script::from_entries(entries) {
                Some(s) => {
                    w.insert(id, s)
                        .map_err(|e| EditorError::Invalid(e.to_string()))?;
                }
                None => {
                    w.remove::<Script>(id);
                }
            }
            Ok(())
        })
    }

    /// Moves the script at `from` of an entity's list to position `to`
    /// (scripts run in list order).
    ///
    /// # Errors
    /// Unknown entity or positions.
    pub fn move_script(&mut self, id: EntityId, from: usize, to: usize) -> EditorResult<()> {
        self.edit("Reorder Scripts", |w, _| {
            let mut script = script_of(w, id)?;
            check_index(&script, from)?;
            check_index(&script, to)?;
            let mut entries = script.entries();
            let e = entries.remove(from);
            entries.insert(to, e);
            script.set_entries(entries);
            w.insert(id, script)
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            Ok(())
        })
    }

    /// Enables or disables the script at `index` of an entity's list.
    ///
    /// # Errors
    /// Unknown entity or position.
    pub fn set_script_enabled(
        &mut self,
        id: EntityId,
        index: usize,
        enabled: bool,
    ) -> EditorResult<()> {
        let label = if enabled {
            "Enable Script"
        } else {
            "Disable Script"
        };
        self.edit(label, |w, _| {
            let mut script = script_of(w, id)?;
            check_index(&script, index)?;
            if let Some(slot) = script.slot_mut(index) {
                *slot.disabled = !enabled;
            }
            w.insert(id, script)
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            Ok(())
        })
    }

    /// The `pub fn`s of `target`'s scripts that a signal with parameters
    /// `signal` can be connected to with constant arguments `bound`, in
    /// script and declaration order.
    pub fn connectable_functions(
        &self,
        target: EntityId,
        signal: &[Type],
        bound: &[Type],
    ) -> Vec<ConnectableFn> {
        let Some(script) = self
            .active_world()
            .get::<Script>(target)
            .map(|s| (*s).clone())
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for slot in script.slots() {
            if slot.path.is_empty() {
                continue;
            }
            let Some(interface) = self.script_interface(slot.path) else {
                continue;
            };
            for f in &interface.functions {
                let params = f.param_types();
                if !spark::connectable(signal, bound, &params) {
                    continue;
                }
                out.push(ConnectableFn {
                    script: slot.path.to_string(),
                    function: f.clone(),
                    takes_signal_values: params.len() == signal.len() + bound.len(),
                });
            }
        }
        out
    }

    /// The `pub fn`s of `target`'s scripts that can take a signal's values
    /// (no constant arguments), or that only take constants of types the
    /// inspector can edit: what the Events section's function picker
    /// offers. A picked function of the second kind gets default constant
    /// arguments.
    pub fn signal_function_choices(&self, target: EntityId, signal: &[Type]) -> Vec<ConnectableFn> {
        let Some(script) = self
            .active_world()
            .get::<Script>(target)
            .map(|s| (*s).clone())
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for slot in script.slots() {
            let Some(interface) = (!slot.path.is_empty())
                .then(|| self.script_interface(slot.path))
                .flatten()
            else {
                continue;
            };
            for f in &interface.functions {
                let params = f.param_types();
                let takes = params.len() >= signal.len()
                    && spark::connectable(signal, &params[signal.len()..], &params)
                    && params[signal.len()..]
                        .iter()
                        .all(|t| default_arg(t).is_some());
                let bound_only = params.iter().all(|t| default_arg(t).is_some());
                if takes || bound_only {
                    out.push(ConnectableFn {
                        script: slot.path.to_string(),
                        function: f.clone(),
                        takes_signal_values: takes,
                    });
                }
            }
        }
        out
    }

    /// Connects a signal of the script at `index` of entity `id` (adds the
    /// connection at the end of its list). The connection is checked: the
    /// script must declare the signal and the target a fitting `pub fn`.
    /// Returns the connection's position.
    ///
    /// # Errors
    /// Unknown entity, script, signal, target or function, or arguments
    /// that do not fit.
    pub fn connect_signal(
        &mut self,
        id: EntityId,
        index: usize,
        connection: SignalConnection,
    ) -> EditorResult<usize> {
        let script = script_of(self.active_world(), id)?;
        check_index(&script, index)?;
        let slot = script
            .slot(index)
            .ok_or_else(|| invalid("no such script"))?;
        if slot.connections.len() >= MAX_CONNECTIONS_PER_SCRIPT {
            return Err(invalid(format!(
                "a script has at most {MAX_CONNECTIONS_PER_SCRIPT} connections"
            )));
        }
        if let Some(problem) = self.connection_problem(slot.path, &connection) {
            return Err(invalid(problem));
        }
        let label = format!("Connect {}", connection.signal);
        self.edit(&label, |w, _| {
            let mut script = script_of(w, id)?;
            let slot = script
                .slot_mut(index)
                .ok_or_else(|| invalid("no such script"))?;
            slot.connections.push(connection);
            let at = slot.connections.len() - 1;
            w.insert(id, script)
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            Ok(at)
        })
    }

    /// Replaces connection `connection` of the script at `index` of entity
    /// `id` (the inspector's edits: another target, function or argument).
    /// Unlike [`EditorCore::connect_signal`] this accepts a connection that
    /// does not work yet (the user is still choosing); the inspector shows
    /// why.
    ///
    /// # Errors
    /// Unknown entity, script or connection.
    pub fn set_connection(
        &mut self,
        id: EntityId,
        index: usize,
        connection: usize,
        value: SignalConnection,
    ) -> EditorResult<()> {
        self.edit("Edit Connection", |w, _| {
            let mut script = script_of(w, id)?;
            let slot = script
                .slot_mut(index)
                .ok_or_else(|| invalid("no such script"))?;
            let c = slot
                .connections
                .get_mut(connection)
                .ok_or_else(|| invalid(format!("no connection {connection}")))?;
            *c = value;
            w.insert(id, script)
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            Ok(())
        })
    }

    /// Removes connection `connection` of the script at `index` of entity
    /// `id`.
    ///
    /// # Errors
    /// Unknown entity, script or connection.
    pub fn disconnect_signal(
        &mut self,
        id: EntityId,
        index: usize,
        connection: usize,
    ) -> EditorResult<()> {
        self.edit("Disconnect", |w, _| {
            let mut script = script_of(w, id)?;
            let slot = script
                .slot_mut(index)
                .ok_or_else(|| invalid("no such script"))?;
            if connection >= slot.connections.len() {
                return Err(invalid(format!("no connection {connection}")));
            }
            slot.connections.remove(connection);
            w.insert(id, script)
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            Ok(())
        })
    }

    /// Why a connection of a script at `path` cannot work, if it cannot.
    pub fn connection_problem(&self, path: &str, c: &SignalConnection) -> Option<String> {
        self.connection_problem_in(self.active_world(), path, c)
    }

    /// [`EditorCore::connection_problem`] for a connection of a document
    /// other than the active one (a prefab file, a scene on disk).
    pub fn connection_problem_in(
        &self,
        world: &World,
        path: &str,
        c: &SignalConnection,
    ) -> Option<String> {
        let Some(interface) = self.script_interface(path) else {
            return Some(format!("{path} does not compile"));
        };
        let Some(sig) = interface.signal(&c.signal) else {
            return Some(format!("the script has no signal `{}`", c.signal));
        };
        if !c.target.is_valid() || !world.contains(c.target) {
            return Some("pick a target entity".to_string());
        }
        let name = world.name(c.target);
        let Some(target) = world.get::<Script>(c.target).map(|s| (*s).clone()) else {
            return Some(format!("\"{name}\" has no script"));
        };
        if c.function.is_empty() {
            return Some("pick a function".to_string());
        }
        let bound: Vec<Type> = c.args.iter().map(field_type).collect();
        let signal = sig.param_types();
        let mut found = false;
        for slot in target.slots() {
            if slot.path.is_empty() || (!c.script.is_empty() && slot.path != c.script) {
                continue;
            }
            let Some(i) = self.script_interface(slot.path) else {
                continue;
            };
            if let Some(f) = i.function(&c.function) {
                found = true;
                if spark::connectable(&signal, &bound, &f.param_types()) {
                    return None;
                }
            }
        }
        Some(if found {
            format!(
                "`{}` takes neither the signal's values {} plus the arguments nor the arguments alone",
                c.function,
                sig.signature()
            )
        } else {
            format!("no script of \"{name}\" has a `pub fn {}`", c.function)
        })
    }

    /// Every connection of an entity's scripts that cannot work:
    /// `(script position, connection position, why)`.
    pub fn connection_problems(&self, id: EntityId) -> Vec<(usize, usize, String)> {
        let Some(script) = self.active_world().get::<Script>(id).map(|s| (*s).clone()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for slot in script.slots() {
            for (i, c) in slot.connections.iter().enumerate() {
                if let Some(p) = self.connection_problem(slot.path, c) {
                    out.push((slot.index, i, p));
                }
            }
        }
        out
    }

    /// The entities and functions an entity's signal connections point at,
    /// for drawing lines in the scene view: `(target, signal, function)`.
    pub fn connection_targets(&self, id: EntityId) -> Vec<(EntityId, String, String)> {
        let w = self.active_world();
        let Some(script) = w.get::<Script>(id) else {
            return Vec::new();
        };
        script
            .slots()
            .flat_map(|s| s.connections.iter())
            .filter(|c| c.target.is_valid() && w.contains(c.target))
            .map(|c| (c.target, c.signal.clone(), c.function.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOOR: &str =
        "signal opened(by: entity)\nsignal closed()\nexport var speed: float = 1.0\n";
    const LAMP: &str = "export var lit: bool = false\n\
        pub fn turn_on() {\n    lit = true\n}\n\
        pub fn shine(by: entity) {\n}\n\
        pub fn set_level(by: entity, level: int) {\n}\n\
        pub fn dim(level: float) {\n}\n\
        pub fn take_list(items: [int]) {\n}\n";
    const SPIN: &str = "export var speed: float = 2.0\nfn on_update(dt: float) {\n}\n";

    fn project() -> (tempfile::TempDir, EditorCore, EntityId, EntityId) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        for (p, s) in [
            ("scripts/door.spk", DOOR),
            ("scripts/lamp.spk", LAMP),
            ("scripts/spin.spk", SPIN),
        ] {
            core.write_script(p, s, false).unwrap();
        }
        let door = core.create_entity("Door", None, None).unwrap();
        let lamp = core.create_entity("Lamp", None, None).unwrap();
        core.attach_script(door, "scripts/door.spk").unwrap();
        core.attach_script(lamp, "scripts/lamp.spk").unwrap();
        (dir, core, door, lamp)
    }

    fn paths(core: &EditorCore, id: EntityId) -> Vec<String> {
        core.world
            .get::<Script>(id)
            .map(|s| s.slots().map(|s| s.path.to_string()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn scripts_are_added_moved_switched_off_and_removed_as_undo_steps() {
        let (_dir, mut core, door, _) = project();
        let (index, _) = core.add_script(door, "scripts/spin.spk").unwrap();
        assert_eq!(index, 1);
        assert_eq!(paths(&core, door), ["scripts/door.spk", "scripts/spin.spk"]);
        for bad in ["scripts/missing.spk", "../x.spk", "scenes/main.scene.ron"] {
            assert!(core.add_script(door, bad).is_err(), "{bad}");
        }
        assert!(
            core.add_script(EntityId(999_999), "scripts/spin.spk")
                .is_err()
        );
        core.move_script(door, 1, 0).unwrap();
        assert_eq!(paths(&core, door), ["scripts/spin.spk", "scripts/door.spk"]);
        assert!(core.move_script(door, 0, 2).is_err());
        core.set_script_enabled(door, 1, false).unwrap();
        assert!(
            core.world
                .get::<Script>(door)
                .unwrap()
                .slot(1)
                .unwrap()
                .disabled
        );
        core.remove_script(door, 0).unwrap();
        assert_eq!(paths(&core, door), ["scripts/door.spk"]);
        assert!(core.remove_script(door, 1).is_err());
        core.remove_script(door, 0).unwrap();
        assert!(
            !core.world.has::<Script>(door),
            "the last script takes the component"
        );
        for _ in 0..5 {
            core.undo().unwrap();
        }
        assert_eq!(
            paths(&core, door),
            ["scripts/door.spk"],
            "every step undoes alone"
        );
        // A list of more than the limit is refused.
        for _ in 1..MAX_SCRIPTS_PER_ENTITY {
            core.add_script(door, "scripts/spin.spk").unwrap();
        }
        assert!(core.add_script(door, "scripts/spin.spk").is_err());
    }

    #[test]
    fn the_function_picker_offers_only_functions_that_fit() {
        let (_dir, core, _, lamp) = project();
        let names = |signal: &[Type]| -> Vec<(String, bool)> {
            core.signal_function_choices(lamp, signal)
                .into_iter()
                .map(|f| (f.function.name, f.takes_signal_values))
                .collect()
        };
        assert_eq!(
            names(&[Type::Entity]),
            [
                ("turn_on".to_string(), false),
                ("shine".to_string(), true),
                ("set_level".to_string(), true),
                ("dim".to_string(), false),
            ],
            "an array parameter cannot be a constant argument"
        );
        // A signal without values: every function whose parameters can be
        // constants fits (its arguments follow the signal's no values).
        assert_eq!(
            names(&[]),
            [
                ("turn_on".to_string(), true),
                ("shine".to_string(), true),
                ("set_level".to_string(), true),
                ("dim".to_string(), true),
            ]
        );
        // With an int constant: the signal's entity and the int, or the int
        // alone (an int argument fits a float parameter).
        let fits: Vec<(String, bool)> = core
            .connectable_functions(lamp, &[Type::Entity], &[Type::Int])
            .into_iter()
            .map(|f| (f.function.name, f.takes_signal_values))
            .collect();
        assert_eq!(
            fits,
            [("set_level".to_string(), true), ("dim".to_string(), false)]
        );
    }

    #[test]
    fn connections_are_checked_when_made_and_explain_why_they_broke() {
        let (_dir, mut core, door, lamp) = project();
        let conn = |function: &str, args: Vec<FieldValue>| SignalConnection {
            signal: "opened".into(),
            target: lamp,
            script: String::new(),
            function: function.into(),
            args,
        };
        assert_eq!(
            core.connect_signal(door, 0, conn("shine", vec![])).unwrap(),
            0
        );
        assert_eq!(
            core.connect_signal(door, 0, conn("set_level", vec![FieldValue::Int(3)]))
                .unwrap(),
            1
        );
        let err = |core: &mut EditorCore, c: SignalConnection| {
            core.connect_signal(door, 0, c).unwrap_err().to_string()
        };
        assert!(
            err(&mut core, conn("explode", vec![]))
                .contains("no script of \"Lamp\" has a `pub fn explode`")
        );
        assert!(
            err(&mut core, conn("shine", vec![FieldValue::Str("x".into())]))
                .contains("takes neither")
        );
        assert!(
            err(
                &mut core,
                SignalConnection {
                    signal: "slammed".into(),
                    ..conn("shine", vec![])
                }
            )
            .contains("no signal `slammed`")
        );
        assert!(
            err(
                &mut core,
                SignalConnection {
                    target: EntityId::INVALID,
                    ..conn("shine", vec![])
                }
            )
            .contains("pick a target entity")
        );
        assert!(core.connect_signal(door, 3, conn("shine", vec![])).is_err());
        assert!(core.connection_problems(door).is_empty());
        assert_eq!(
            core.connection_targets(door),
            [
                (lamp, "opened".to_string(), "shine".to_string()),
                (lamp, "opened".to_string(), "set_level".to_string()),
            ]
        );
        // The lamp's script changes: the connection says why it broke.
        core.write_script(
            "scripts/lamp.spk",
            "pub fn set_level(by: entity, level: int) {\n}\n",
            false,
        )
        .unwrap();
        let problems = core.connection_problems(door);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!((problems[0].0, problems[0].1), (0, 0));
        assert!(problems[0].2.contains("`pub fn shine`"), "{problems:?}");
        // The target is deleted: nothing to point at.
        core.delete_entity(lamp).unwrap();
        assert_eq!(core.connection_problems(door).len(), 2);
        assert!(core.connection_targets(door).is_empty());
        core.undo().unwrap();
        core.disconnect_signal(door, 0, 0).unwrap();
        assert!(core.connection_problems(door).is_empty());
        assert!(core.disconnect_signal(door, 0, 5).is_err());
        // Saved with the scene and loaded back.
        core.save_scene(Some("scenes/wired.scene.ron")).unwrap();
        core.open_scene("scenes/wired.scene.ron").unwrap();
        let s = core.world.get::<Script>(door).unwrap().clone();
        assert_eq!(s.connections.len(), 1);
        assert_eq!(s.connections[0].function, "set_level");
        assert_eq!(s.connections[0].args, [FieldValue::Int(3)]);
    }
}

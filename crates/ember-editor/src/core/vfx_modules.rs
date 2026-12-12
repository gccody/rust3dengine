//! The particle module stack in the editor core: listing an emitter's stack and editing it
//! (add, remove, reorder, switch on/off, stackable module settings) as undoable steps, for
//! the `particles.modules*` RPC methods and anything else that is not the inspector.
//!
//! The rules live on [`ParticleEmitter`] (`ember_core::particle_modules`); this file only
//! turns them into JSON and wraps each edit in [`EditorCore::edit`], so an RPC client and
//! the inspector change the same data the same way and each change is one undo step. A
//! built-in module keeps its settings on the emitter (`component.patch` edits them); a
//! stackable module's settings are the stack entry's, so they are edited here.

use ember_runtime::core::particle_modules::{ModuleStage, ParticleModule};
use ember_runtime::core::{EntityId, ParticleEmitter};
use serde_json::{Map, Value, json};

use super::{EditorCore, EditorResult, invalid};

/// What a client needs to show and choose a module kind: `{id, label, stage, description,
/// stackable, required}`.
#[must_use]
pub fn module_kind_json(m: &ParticleModule) -> Value {
    let info = m.info();
    json!({
        "id": info.id,
        "label": info.label,
        "stage": info.stage.id(),
        "description": info.description,
        "stackable": m.is_stackable(),
        "required": info.required,
    })
}

/// A stackable module's own settings as a JSON object (`null` for built-ins, whose
/// settings are the emitter's fields).
#[must_use]
pub fn module_settings(m: &ParticleModule) -> Value {
    match serde_json::to_value(m) {
        Ok(Value::Object(map)) => map.into_iter().next().map_or(Value::Null, |(_, v)| v),
        _ => Value::Null,
    }
}

/// Changes the settings of stackable module `m` by the keys of `settings` (others keep
/// their values).
///
/// # Errors
/// `m` is a built-in, `settings` is not an object, names an unknown key, has the wrong type
/// or a non-finite number.
pub fn apply_module_settings(m: &mut ParticleModule, settings: &Value) -> EditorResult<()> {
    let label = m.info().label;
    let Ok(Value::Object(outer)) = serde_json::to_value(&*m) else {
        return Err(invalid(format!(
            "{label} keeps its settings on the emitter: change them with component.patch on particle_emitter"
        )));
    };
    let Some((variant, Value::Object(mut inner))) = outer.into_iter().next() else {
        return Err(invalid(format!("{label} has no settings of its own")));
    };
    let Value::Object(changes) = settings else {
        return Err(invalid("`settings` must be an object"));
    };
    for (key, value) in changes {
        if !inner.contains_key(key) {
            let known: Vec<&str> = inner.keys().map(String::as_str).collect();
            return Err(invalid(format!(
                "{label} has no setting `{key}` (it has {})",
                known.join(", ")
            )));
        }
        inner.insert(key.clone(), value.clone());
    }
    let mut wrapped = Map::new();
    wrapped.insert(variant, Value::Object(inner));
    let next: ParticleModule = serde_json::from_value(Value::Object(wrapped))
        .map_err(|e| invalid(format!("bad {label} settings: {e}")))?;
    if !next.settings_finite() {
        return Err(invalid(format!("{label} settings must be finite numbers")));
    }
    *m = next;
    Ok(())
}

/// The module kind called `id`, with `settings` applied when given.
///
/// # Errors
/// Unknown id, or bad settings (see [`apply_module_settings`]).
pub fn module_from_params(id: &str, settings: Option<&Value>) -> EditorResult<ParticleModule> {
    let mut m = ParticleModule::from_id(id).ok_or_else(|| {
        let ids: Vec<&str> = ParticleModule::catalog()
            .iter()
            .map(|m| m.info().id)
            .collect();
        invalid(format!("unknown module `{id}` (one of {})", ids.join(", ")))
    })?;
    if let Some(s) = settings.filter(|s| !s.is_null()) {
        apply_module_settings(&mut m, s)?;
    }
    Ok(m)
}

/// The stage called `id` (`emitter`, `spawn`, `update`, `events`, `render`).
///
/// # Errors
/// Unknown stage.
pub fn stage_from_id(id: &str) -> EditorResult<ModuleStage> {
    ModuleStage::ALL
        .into_iter()
        .find(|s| s.id() == id)
        .ok_or_else(|| {
            invalid(format!(
                "unknown stage `{id}` (emitter, spawn, update, events or render)"
            ))
        })
}

/// The module kinds matching `query` (words; empty matches all) in `stage` (any when
/// `None`) that can still be added to `e` (built-ins only once), in catalog order; with a
/// query, kinds whose name holds every word come first ("speed over" finds Speed over
/// Life before Drag, whose description mentions speed over time).
#[must_use]
pub fn addable_modules(
    e: Option<&ParticleEmitter>,
    query: &str,
    stage: Option<ModuleStage>,
) -> Vec<ParticleModule> {
    let stack = e.map(ParticleEmitter::module_stack).unwrap_or_default();
    let mut found: Vec<ParticleModule> = ParticleModule::catalog()
        .into_iter()
        .filter(|m| stage.is_none_or(|s| m.stage() == s))
        .filter(|m| m.matches(query))
        .filter(|m| m.is_stackable() || !stack.iter().any(|s| s.module.same_kind(m)))
        .collect();
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let in_name = |m: &ParticleModule| {
        let name = m.info().label.to_lowercase();
        words.iter().all(|w| name.contains(w.as_str()))
    };
    if !words.is_empty() {
        // Stable: catalog order within each group.
        found.sort_by_key(|m| !in_name(m));
    }
    found
}

/// `{id, plain, gpu_unsupported, modules: [{index, id, label, stage, enabled, required,
/// stackable, settings}]}` of an emitter.
#[must_use]
pub fn modules_json(id: EntityId, e: &ParticleEmitter) -> Value {
    let modules: Vec<Value> = e
        .module_stack()
        .iter()
        .enumerate()
        .map(|(index, slot)| {
            let mut v = module_kind_json(&slot.module);
            v["index"] = json!(index);
            v["enabled"] = json!(slot.enabled);
            v["settings"] = module_settings(&slot.module);
            v
        })
        .collect();
    json!({
        "id": id.0,
        "plain": e.has_plain_stack(),
        "gpu_unsupported": e.gpu_unsupported_reason(),
        "modules": modules,
    })
}

impl EditorCore {
    /// The module stack of `id`'s particle emitter in the active world ([`modules_json`]).
    ///
    /// # Errors
    /// The entity has no particle emitter.
    pub fn particle_modules(&self, id: EntityId) -> EditorResult<Value> {
        let world = self.active_world();
        let e = world
            .get::<ParticleEmitter>(id)
            .ok_or_else(|| invalid(format!("entity {id} has no particle emitter")))?;
        Ok(modules_json(id, &e))
    }

    /// Edits `id`'s module stack with `f` as one undo step called `label` (a refused edit
    /// changes nothing). Returns the new [`Self::particle_modules`].
    ///
    /// # Errors
    /// The entity has no particle emitter, or `f` refuses the edit.
    pub fn edit_particle_modules(
        &mut self,
        id: EntityId,
        label: &str,
        f: impl FnOnce(&mut ParticleEmitter) -> EditorResult<()>,
    ) -> EditorResult<Value> {
        self.edit(label, |w, _| {
            let mut e = w
                .get_mut::<ParticleEmitter>(id)
                .ok_or_else(|| invalid(format!("entity {id} has no particle emitter")))?;
            f(&mut e)
        })?;
        self.particle_modules(id)
    }

    /// Adds a module (see [`ParticleEmitter::add_module`]). One undo step.
    ///
    /// # Errors
    /// No emitter, or the stack refuses it (a second built-in, a full stack).
    pub fn add_particle_module(
        &mut self,
        id: EntityId,
        module: ParticleModule,
    ) -> EditorResult<Value> {
        let label = format!("Add {} module", module.info().label);
        self.edit_particle_modules(id, &label, |e| {
            e.add_module(module)
                .map(drop)
                .map_err(|err| invalid(err.to_string()))
        })
    }

    /// Removes the module at `index` of the stack. One undo step.
    ///
    /// # Errors
    /// No emitter, no such entry, or a required module.
    pub fn remove_particle_module(&mut self, id: EntityId, index: usize) -> EditorResult<Value> {
        self.edit_particle_modules(id, "Remove particle module", |e| {
            e.remove_module(index)
                .map(drop)
                .map_err(|err| invalid(err.to_string()))
        })
    }

    /// Moves the module at `from` to `to` within its stage. One undo step.
    ///
    /// # Errors
    /// No emitter, no such entry, or another stage.
    pub fn move_particle_module(
        &mut self,
        id: EntityId,
        from: usize,
        to: usize,
    ) -> EditorResult<Value> {
        self.edit_particle_modules(id, "Reorder particle modules", |e| {
            e.move_module(from, to)
                .map_err(|err| invalid(err.to_string()))
        })
    }

    /// Switches the module at `index` on or off. One undo step.
    ///
    /// # Errors
    /// No emitter, no such entry, or turning a required module off.
    pub fn enable_particle_module(
        &mut self,
        id: EntityId,
        index: usize,
        enabled: bool,
    ) -> EditorResult<Value> {
        let label = if enabled {
            "Turn particle module on"
        } else {
            "Turn particle module off"
        };
        self.edit_particle_modules(id, label, |e| {
            e.set_module_enabled(index, enabled)
                .map_err(|err| invalid(err.to_string()))
        })
    }

    /// Changes settings of the stackable module at `index` ([`apply_module_settings`]).
    /// One undo step.
    ///
    /// # Errors
    /// No emitter, no such entry, a built-in, or bad settings.
    pub fn set_particle_module(
        &mut self,
        id: EntityId,
        index: usize,
        settings: &Value,
    ) -> EditorResult<Value> {
        self.edit_particle_modules(id, "Edit particle module", |e| {
            e.materialize_modules();
            let slot = e
                .modules
                .get_mut(index)
                .ok_or_else(|| invalid(format!("no module at index {index}")))?;
            apply_module_settings(&mut slot.module, settings)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Vec3;
    use ember_runtime::core::particle_modules::{ForceModule, ModuleSlot};

    fn core_with_emitter() -> (tempfile::TempDir, EditorCore, EntityId) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let id = core.create_entity("Sparks", None, None).unwrap();
        core.edit("Add emitter", |w, _| {
            w.insert(
                id,
                ParticleEmitter {
                    gravity: Vec3::new(0.0, -9.81, 0.0),
                    ..ParticleEmitter::default()
                },
            )
            .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        (dir, core, id)
    }

    fn ids(v: &Value) -> Vec<String> {
        v["modules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn settings_merge_by_key_and_refuse_bad_input() {
        let mut m = module_from_params("force", Some(&json!({"acceleration": [0, 3, 0]}))).unwrap();
        assert_eq!(
            m,
            ParticleModule::Force(ForceModule {
                acceleration: Vec3::new(0.0, 3.0, 0.0),
                local: false,
            })
        );
        assert_eq!(module_settings(&m)["acceleration"], json!([0.0, 3.0, 0.0]));
        apply_module_settings(&mut m, &json!({"local": true})).unwrap();
        assert_eq!(module_settings(&m)["local"], json!(true));
        for bad in [
            json!({"accel": 1}),
            json!({"local": "yes"}),
            json!({"acceleration": [1e39, 0, 0]}),
            json!(3),
        ] {
            assert!(apply_module_settings(&mut m, &bad).is_err(), "{bad}");
        }
        assert_eq!(module_settings(&m)["local"], json!(true), "unchanged");
        let mut gravity = ParticleModule::Gravity;
        assert!(apply_module_settings(&mut gravity, &json!({})).is_err());
        assert_eq!(module_settings(&gravity), Value::Null);
        assert!(module_from_params("antigravity", None).is_err());
        assert!(stage_from_id("update").is_ok() && stage_from_id("later").is_err());
    }

    #[test]
    fn addable_modules_skip_built_ins_already_there() {
        let e = ParticleEmitter {
            gravity: Vec3::Y,
            ..ParticleEmitter::default()
        };
        let update: Vec<&str> = addable_modules(Some(&e), "", Some(ModuleStage::Update))
            .iter()
            .map(|m| m.info().id)
            .collect();
        assert!(!update.contains(&"gravity"), "{update:?}");
        assert!(update.contains(&"drag") && update.contains(&"force"));
        assert!(
            update
                .iter()
                .all(|id| { ParticleModule::from_id(id).unwrap().stage() == ModuleStage::Update })
        );
        let swirl: Vec<&str> = addable_modules(Some(&e), "swirl", None)
            .iter()
            .map(|m| m.info().id)
            .collect();
        assert_eq!(swirl, ["turbulence", "vortex"]);
        let speed: Vec<&str> = addable_modules(Some(&e), "speed over", None)
            .iter()
            .map(|m| m.info().id)
            .collect();
        assert_eq!(speed[0], "speed_over_life", "name matches first: {speed:?}");
        assert!(
            speed.contains(&"drag"),
            "description matches follow: {speed:?}"
        );
        assert_eq!(
            addable_modules(None, "", None).len(),
            ParticleModule::catalog().len()
        );
    }

    #[test]
    fn stack_edits_are_single_undo_steps() {
        let (_dir, mut core, id) = core_with_emitter();
        let start = core.particle_modules(id).unwrap();
        assert_eq!(start["plain"], json!(true));
        assert!(ids(&start).contains(&"gravity".to_string()));

        let v = core
            .add_particle_module(id, ParticleModule::Force(ForceModule::default()))
            .unwrap();
        assert_eq!(v["plain"], json!(false));
        assert!(
            v["gpu_unsupported"]
                .as_str()
                .unwrap()
                .contains("module stack")
        );
        let force = ids(&v).iter().position(|m| m == "force").unwrap();
        let gravity = ids(&v).iter().position(|m| m == "gravity").unwrap();
        assert_eq!(force, gravity + 1, "added at the end of its stage");

        let v = core.move_particle_module(id, force, gravity).unwrap();
        assert_eq!(ids(&v)[gravity], "force");
        let v = core
            .set_particle_module(id, gravity, &json!({"acceleration": [0, 1, 0]}))
            .unwrap();
        assert_eq!(
            v["modules"][gravity]["settings"]["acceleration"],
            json!([0.0, 1.0, 0.0])
        );
        let v = core.enable_particle_module(id, gravity, false).unwrap();
        assert_eq!(v["modules"][gravity]["enabled"], json!(false));

        // Refusals change nothing and record nothing.
        let shape = ids(&v).iter().position(|m| m == "shape").unwrap();
        let before = core.particle_modules(id).unwrap();
        assert!(core.remove_particle_module(id, shape).is_err());
        assert!(core.enable_particle_module(id, shape, false).is_err());
        assert!(core.move_particle_module(id, shape, gravity).is_err());
        assert!(
            core.add_particle_module(id, ParticleModule::Gravity)
                .is_err()
        );
        assert!(core.set_particle_module(id, shape, &json!({})).is_err());
        assert!(core.remove_particle_module(id, 999).is_err());
        assert_eq!(core.particle_modules(id).unwrap(), before);

        let g = ids(&before).iter().position(|m| m == "gravity").unwrap();
        core.remove_particle_module(id, g).unwrap();
        let e = (*core.active_world().get::<ParticleEmitter>(id).unwrap()).clone();
        assert_eq!(e.gravity, Vec3::ZERO, "removing a built-in neutralizes it");
        assert!(
            !e.modules
                .iter()
                .any(|s: &ModuleSlot| s.module == ParticleModule::Gravity)
        );

        // Five edits, five undo steps, back to the old (empty) stack.
        for _ in 0..5 {
            assert!(core.undo().is_ok());
        }
        let e = (*core.active_world().get::<ParticleEmitter>(id).unwrap()).clone();
        assert!(e.modules.is_empty());
        assert_eq!(core.particle_modules(id).unwrap(), start);

        let none = core.create_entity("Plain", None, None).unwrap();
        assert!(core.particle_modules(none).is_err());
        assert!(core.remove_particle_module(none, 0).is_err());
    }
}

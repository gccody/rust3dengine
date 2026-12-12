//! JSON-RPC methods for the beginner authoring shortcuts: ready-made particle
//! effects (**Create → Effects**), ready-to-play gameplay pieces (**Create → Gameplay**), putting a model on a player character, and
//! the trigger checks (triggers nothing can touch, flat pads made to reach up) and the
//! static-mover check (a script moving a Static object).
//! Kept separate from [`super::methods`] so each subsystem owns its table;
//! `rpc.methods` and `docs/rpc.md` list both.

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EffectPreset, EntityId};
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{EditorCore, EditorError};

/// The authoring methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "effects.presets",
        params: "",
        doc: "The ready-made particle effects of Create > Effects: [{name, emitter}] (emitter: the particle_emitter component it creates).",
    },
    MethodDoc {
        name: "effects.create",
        params: "preset?: string, asset?: string, position?: [x, y, z] ([0, 0, 0]), parent?: int",
        doc: "Create an entity named after a preset (Sparkles, Sparkle Burst, Fire, Smoke, Dust, Magic Swirl; case and spaces ignored) with its particle emitter at a world position, under `parent` if given. With `asset` (a *.vfx.ron effect asset) instead of `preset`, the emitter follows that shared effect. Undoable. Returns {id}.",
    },
    MethodDoc {
        name: "effects.assets",
        params: "",
        doc: "The project's shared effect assets: [{path, instances: [ids of emitters in the active world following it]}].",
    },
    MethodDoc {
        name: "effects.asset",
        params: "path: string",
        doc: "The particle_emitter settings stored in a shared effect asset (*.vfx.ron).",
    },
    MethodDoc {
        name: "effects.save_asset",
        params: "id: int, path?: string",
        doc: "Save an entity's particle emitter as a new shared effect asset (default: effects/<entity name>.vfx.ron, numbered when taken; an explicit path must be free and end in .vfx.ron) and make the emitter follow it. One undo step, the file included. Returns {path}.",
    },
    MethodDoc {
        name: "effects.link",
        params: "id: int, path: string",
        doc: "Make an entity's particle emitter (added when missing) use a shared effect asset: it takes every setting of the asset and follows its changes. Undoable.",
    },
    MethodDoc {
        name: "effects.unlink",
        params: "id: int",
        doc: "Stop an emitter following its shared effect; it keeps its current settings. Undoable.",
    },
    MethodDoc {
        name: "effects.overrides",
        params: "id: int",
        doc: "An emitter's link: {effect (path or null), overrides: [field names it keeps its own values for]}. Editing a linked emitter's field (entity.set_component) makes it an override; setting it back to the asset's value removes it.",
    },
    MethodDoc {
        name: "effects.apply",
        params: "id: int",
        doc: "Write a linked emitter's settings (overrides included) to its effect asset and update every other emitter following it (they keep their own overrides). One undo step, the file included. Returns {updated: [ids]}.",
    },
    MethodDoc {
        name: "effects.revert",
        params: "id: int, field?: string",
        doc: "Give a linked emitter the asset's value back for one overridden field, or for every override without `field`. Undoable.",
    },
    MethodDoc {
        name: "gameplay.presets",
        params: "",
        doc: "The ready-to-play pieces of Create > Gameplay: [{name, label, description, template, script}] (template: the script template it carries; script: the file it is written to the first time).",
    },
    MethodDoc {
        name: "gameplay.create",
        params: "preset: string, position?: [x, y, z] ([0, 0, 0]), parent?: int",
        doc: "Create a gameplay piece (spawn_point, checkpoint, kill_zone, jump_pad, goal, coin, moving_platform, enemy, game_rules, title_screen, multiplayer; or its label) standing at a world position, with its physics and its script template attached (written to its script file when that file does not exist yet; game_rules also makes a HUD canvas with Score Text, Timer Text and Message Text, connected to the rules' score_label, timer_label and message_label; multiplayer makes the host/join menu on a screen canvas and writes the networked character prefab prefabs/network_player.prefab.ron; an enemy stands at least 8 m from the player). One undo step. Returns {id, script}.",
    },
    MethodDoc {
        name: "starter.list",
        params: "filter?: string, category?: string",
        doc: "The built-in Starter Content library (CC0 models, materials, sounds and music that work offline): [{id, name, category (models, materials, sounds, music), description, path (where adding puts it in the project), added}]. `filter` matches names and descriptions.",
    },
    MethodDoc {
        name: "starter.add",
        params: "id: string",
        doc: "Copy a Starter Content item (and the textures a material needs) into the project at assets/starter/<id>, keeping files that are already there. Returns {path, written: [paths]}.",
    },
    MethodDoc {
        name: "starter.preview_sound",
        params: "id: string",
        doc: "Play a Starter Content sound or music loop in the editor without adding it (stop it with asset.stop_preview). Returns {duration} in seconds.",
    },
    MethodDoc {
        name: "character.set_model",
        params: "id: int, model: string",
        doc: "Put a glTF/GLB model on a character (an entity with a character controller, or a moving rigid body tagged `player`, like a rolling ball), in edit mode: the model becomes its visual child, standing on the collider's feet (or the entity's mesh's, without a collider), scaled to its height and keeping its proportions on a stretched character, the entity's own mesh is removed, a previous model is replaced, and an animated model gets the Character animation script with its idle/walk/run/jump/fall clips picked by name. One undo step. Returns {model, clips: {idle, walk, run, jump, fall}, scale (the model's uniform world scale), script}.",
    },
    MethodDoc {
        name: "script.attach",
        params: "id: int, path: string",
        doc: "Attach the script at `path` to an entity (replacing its first script, see script.add for more than one; field overrides are kept when it is the same script). A script made from a template adds the tags the template needs (Player controller and Rolling ball: `player`, which hazards, pickups and the follow camera look for), and a template that moves its entity (Moving platform, Rotator, Door, enemies) gives a physical entity (one with a rigid body or a collider) the Kinematic body it needs. One undo step. Returns {tags_added, body_type} (body_type: the body type set, e.g. \"kinematic_position\", or null).",
    },
    MethodDoc {
        name: "physics.static_movers",
        params: "",
        doc: "Entities of the active world whose script moves them (assigns self.position / self.rotation, calls self.translate / rotate / look_at) while their body is Static (a fixed rigid body, or a collider without one): such objects teleport instead of moving and carry nothing. In id order: [{id, name, script, body (\"fixed\" or \"none\"), message}]. The inspector shows the same note; the running game warns once per entity.",
    },
    MethodDoc {
        name: "physics.make_kinematic",
        params: "id: int",
        doc: "Give an entity a Kinematic Position body (changing its body type, keeping the other settings, or adding a body to a bare collider): the fix for physics.static_movers. One undo step. Returns {changed} (false: it already was kinematic).",
    },
    MethodDoc {
        name: "triggers.check",
        params: "",
        doc: "Triggers of the active world that can never fire, in id order: [{id, name, kind, never_fires, fixable, message}]. Kinds: no_size (scaled flat), no_layers, buried (deep inside a solid box, ball, capsule or cylinder), under_feet (its top within a character controller's skin of the floor it lies on, or sunk into it: a character walking on the floor never touches it; fixable with triggers.reach_up), no_target (its script reacts to a tag that no entity, prefab or script has). Play mode logs the same list when it starts.",
    },
    MethodDoc {
        name: "triggers.reach_up",
        params: "id: int, height?: number (0.25)",
        doc: "Stretch a trigger so it reaches `height` metres above the floor it lies on at its highest (its lower end stays; the mesh is unchanged): a box, turned or tilted any way, along its axis closest to vertical; a capsule or cylinder along its own axis (refused when it leans more than 55° from vertical); a ball becomes an upright capsule of the same radius, so characters walking over it touch it. One undo step. Returns {changed} (false: it already reached that high).",
    },
];

fn param<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|v| !v.is_null())
}

fn from_editor(e: EditorError) -> RpcError {
    match e {
        EditorError::Invalid(m) => RpcError::invalid_params(m),
        other => RpcError::app(other.to_string()),
    }
}

fn req_str<'a>(p: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    param(p, name)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("missing string parameter `{name}`")))
}

fn entity(p: &Value, name: &str) -> Result<Option<EntityId>, RpcError> {
    match param(p, name) {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|n| Some(EntityId(n)))
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be an entity id"))),
    }
}

/// The required `id` parameter.
fn req_entity(p: &Value) -> Result<EntityId, RpcError> {
    entity(p, "id")?.ok_or_else(|| RpcError::invalid_params("missing `id`"))
}

fn vec3(p: &Value, name: &str) -> Result<Option<Vec3>, RpcError> {
    let Some(v) = param(p, name) else {
        return Ok(None);
    };
    let bad = || RpcError::invalid_params(format!("`{name}` must be [x, y, z] of finite numbers"));
    let a = v.as_array().filter(|a| a.len() == 3).ok_or_else(bad)?;
    let mut out = [0.0_f32; 3];
    for (o, x) in out.iter_mut().zip(a) {
        *o = x
            .as_f64()
            .map(|f| f as f32)
            .filter(|f| f.is_finite())
            .ok_or_else(bad)?;
    }
    Ok(Some(Vec3::from_array(out)))
}

/// Executes one authoring method, or returns `None` if `method` is not one
/// of [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    Some(match method {
        "effects.presets" => Ok(Value::Array(
            EffectPreset::ALL
                .iter()
                .map(|e| {
                    json!({
                        "name": e.label(),
                        "emitter": serde_json::to_value(e.emitter()).unwrap_or(Value::Null),
                    })
                })
                .collect(),
        )),
        "effects.create" => (|| {
            if let Some(asset) = param(p, "asset").and_then(Value::as_str) {
                let position = vec3(p, "position")?.unwrap_or(Vec3::ZERO);
                let parent = entity(p, "parent")?;
                let id = core
                    .create_effect_from_asset(asset, position, parent)
                    .map_err(from_editor)?;
                return Ok(json!({"id": id.0}));
            }
            let name = req_str(p, "preset")?;
            let preset = EffectPreset::from_label(name).ok_or_else(|| {
                RpcError::invalid_params(format!(
                    "unknown effect preset `{name}`; expected one of {}",
                    EffectPreset::ALL
                        .iter()
                        .map(|e| e.label())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?;
            let position = vec3(p, "position")?.unwrap_or(Vec3::ZERO);
            let parent = entity(p, "parent")?;
            let id = core
                .create_effect(preset, position, parent)
                .map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        })(),
        "effects.assets" => Ok(Value::Array(
            core.effect_assets()
                .into_iter()
                .map(|path| {
                    let ids: Vec<u64> = core.effect_instances(&path).iter().map(|i| i.0).collect();
                    json!({"path": path, "instances": ids})
                })
                .collect(),
        )),
        "effects.asset" => (|| {
            let e = core
                .effect_asset(req_str(p, "path")?)
                .map_err(from_editor)?;
            serde_json::to_value(e).map_err(|e| RpcError::app(e.to_string()))
        })(),
        "effects.save_asset" => (|| {
            let id = req_entity(p)?;
            let path = param(p, "path").and_then(Value::as_str);
            let path = core.save_effect_asset(id, path).map_err(from_editor)?;
            Ok(json!({"path": path}))
        })(),
        "effects.link" => (|| {
            let id = req_entity(p)?;
            core.link_effect(id, req_str(p, "path")?)
                .map_err(from_editor)?;
            Ok(Value::Null)
        })(),
        "effects.unlink" => (|| {
            core.unlink_effect(req_entity(p)?).map_err(from_editor)?;
            Ok(Value::Null)
        })(),
        "effects.overrides" => (|| {
            let id = req_entity(p)?;
            let world = core.active_world();
            let e = world
                .get::<ember_runtime::core::ParticleEmitter>(id)
                .ok_or_else(|| {
                    RpcError::invalid_params(format!("entity {id} has no particle emitter"))
                })?;
            Ok(json!({"effect": e.effect, "overrides": e.overrides}))
        })(),
        "effects.apply" => (|| {
            let ids = core.apply_effect(req_entity(p)?).map_err(from_editor)?;
            Ok(json!({"updated": ids.iter().map(|i| i.0).collect::<Vec<_>>()}))
        })(),
        "effects.revert" => (|| {
            let id = req_entity(p)?;
            let field = param(p, "field").and_then(Value::as_str);
            core.revert_effect(id, field).map_err(from_editor)?;
            Ok(Value::Null)
        })(),
        "gameplay.presets" => Ok(Value::Array(
            crate::core::GameplayPreset::ALL
                .iter()
                .map(|g| {
                    let (template, script) = g.template();
                    json!({
                        "name": g.name(),
                        "label": g.label(),
                        "description": g.description(),
                        "template": template,
                        "script": script,
                    })
                })
                .collect(),
        )),
        "gameplay.create" => (|| {
            let name = req_str(p, "preset")?;
            let preset = crate::core::GameplayPreset::from_name(name).ok_or_else(|| {
                RpcError::invalid_params(format!(
                    "unknown gameplay preset `{name}`; expected one of {}",
                    crate::core::GameplayPreset::ALL
                        .iter()
                        .map(|g| g.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?;
            let position = vec3(p, "position")?.unwrap_or(Vec3::ZERO);
            let parent = entity(p, "parent")?;
            let id = core
                .create_gameplay(preset, position, parent)
                .map_err(from_editor)?;
            let script = core
                .active_world()
                .get::<ember_runtime::core::Script>(id)
                .map(|s| s.path.clone())
                .unwrap_or_else(|| preset.template().1.to_string());
            Ok(json!({"id": id.0, "script": script}))
        })(),
        "starter.list" => (|| {
            use crate::starter_content::{self, Category};
            let filter = param(p, "filter").and_then(Value::as_str).unwrap_or("");
            let category = match param(p, "category").and_then(Value::as_str) {
                None => None,
                Some(c) => Some(
                    Category::ALL
                        .into_iter()
                        .find(|k| k.label().eq_ignore_ascii_case(c))
                        .ok_or_else(|| {
                            RpcError::invalid_params(
                                "`category` must be models, materials, sounds or music",
                            )
                        })?,
                ),
            };
            Ok(Value::Array(
                starter_content::search(filter, category)
                    .into_iter()
                    .map(|i| {
                        json!({
                            "id": i.id,
                            "name": i.name,
                            "category": i.category.label().to_lowercase(),
                            "description": i.description,
                            "path": i.project_path(),
                            "added": core.project_dir.join(i.project_path()).is_file(),
                        })
                    })
                    .collect(),
            ))
        })(),
        "starter.add" => (|| {
            let id = req_str(p, "id")?;
            let added = core.add_starter_content(id).map_err(from_editor)?;
            Ok(json!({"path": added.path, "written": added.written}))
        })(),
        "starter.preview_sound" => (|| {
            let id = req_str(p, "id")?;
            let duration = core.preview_starter_sound(id).map_err(from_editor)?;
            Ok(json!({"duration": duration}))
        })(),
        "character.set_model" => (|| {
            let id = entity(p, "id")?
                .ok_or_else(|| RpcError::invalid_params("missing entity parameter `id`"))?;
            let model = req_str(p, "model")?;
            let result = core.set_character_model(id, model).map_err(from_editor)?;
            Ok(result.to_json())
        })(),
        "script.attach" => (|| {
            let id = entity(p, "id")?
                .ok_or_else(|| RpcError::invalid_params("missing entity parameter `id`"))?;
            let path = req_str(p, "path")?;
            let out = core.attach_script(id, path).map_err(from_editor)?;
            Ok(json!({
                "tags_added": out.tags_added,
                "body_type": out.body_changed.map(|(_, b)| crate::core::body_name(b)),
            }))
        })(),
        "triggers.check" => {
            let world = core.active_world();
            Ok(Value::Array(
                core.trigger_problems()
                    .iter()
                    .map(|t| t.to_json(world))
                    .collect(),
            ))
        }
        "physics.static_movers" => {
            let world = core.active_world();
            Ok(Value::Array(
                core.static_movers()
                    .iter()
                    .map(|m| m.to_json(world))
                    .collect(),
            ))
        }
        "physics.make_kinematic" => (|| {
            let id = entity(p, "id")?
                .ok_or_else(|| RpcError::invalid_params("missing entity parameter `id`"))?;
            let changed = core.make_kinematic(id).map_err(from_editor)?;
            Ok(json!({"changed": changed}))
        })(),
        "triggers.reach_up" => (|| {
            let id = entity(p, "id")?
                .ok_or_else(|| RpcError::invalid_params("missing entity parameter `id`"))?;
            let height = match param(p, "height") {
                None => crate::core::trigger_check::DEFAULT_REACH,
                Some(v) => v
                    .as_f64()
                    .map(|h| h as f32)
                    .filter(|h| h.is_finite() && *h > 0.0)
                    .ok_or_else(|| {
                        RpcError::invalid_params("`height` must be a positive number of metres")
                    })?,
            };
            let changed = core.trigger_reach_up(id, height).map_err(from_editor)?;
            Ok(json!({"changed": changed}))
        })(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::super::methods::{Effects, dispatch as rpc};
    use super::*;

    fn call(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
        rpc(core, None, method, &params, &mut Effects::default())
    }

    #[test]
    fn shared_effects_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let fire = call(&mut core, "effects.create", json!({"preset": "Fire"})).unwrap()["id"]
            .as_u64()
            .unwrap();
        let saved = call(&mut core, "effects.save_asset", json!({"id": fire})).unwrap();
        let path = saved["path"].as_str().unwrap().to_string();
        assert_eq!(path, "effects/fire.vfx.ron");
        let torch = call(
            &mut core,
            "effects.create",
            json!({"asset": path, "position": [4, 0, 0]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let listed = call(&mut core, "effects.assets", json!({})).unwrap();
        assert_eq!(listed, json!([{"path": path, "instances": [fire, torch]}]));
        // An edit over RPC becomes an override; apply spreads it.
        call(
            &mut core,
            "component.patch",
            json!({"id": fire, "component": "particle_emitter", "value": {"duration": 4.0}}),
        )
        .unwrap();
        let link = call(&mut core, "effects.overrides", json!({"id": fire})).unwrap();
        assert_eq!(link, json!({"effect": path, "overrides": ["duration"]}));
        let applied = call(&mut core, "effects.apply", json!({"id": fire})).unwrap();
        assert_eq!(applied, json!({"updated": [torch]}));
        let asset = call(&mut core, "effects.asset", json!({"path": path})).unwrap();
        assert_eq!(asset["duration"], json!(4.0));
        assert!(asset.get("effect").is_none());
        // Revert and unlink; errors are invalid params, not crashes.
        assert!(
            call(
                &mut core,
                "effects.revert",
                json!({"id": torch, "field": "seed"})
            )
            .is_err()
        );
        call(&mut core, "effects.revert", json!({"id": torch})).unwrap();
        call(&mut core, "effects.unlink", json!({"id": torch})).unwrap();
        let link = call(&mut core, "effects.overrides", json!({"id": torch})).unwrap();
        assert_eq!(link, json!({"effect": null, "overrides": []}));
        call(
            &mut core,
            "effects.link",
            json!({"id": torch, "path": path}),
        )
        .unwrap();
        assert!(
            call(
                &mut core,
                "effects.link",
                json!({"id": torch, "path": "x.ron"})
            )
            .is_err()
        );
        assert!(call(&mut core, "effects.apply", json!({})).is_err());
        assert!(
            call(
                &mut core,
                "effects.asset",
                json!({"path": "effects/none.vfx.ron"})
            )
            .is_err()
        );
    }
}

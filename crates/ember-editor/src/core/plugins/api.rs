//! The Spark API of editor plugins (see `docs/editor-plugins.md`).
//!
//! Every function here receives the whole [`EditorCore`], so the rules
//! that keep a plugin from damaging the project live in one place:
//!
//! * functions that change the scene call
//!   [`EditorCore::plugin_begin_change`] first, which refuses in play mode
//!   and in draw-only calls and opens the call's single undo step;
//! * entities are checked to exist in the edited scene, numbers to be
//!   finite, texts to be bounded;
//! * files are reached through normalized project paths only, never the
//!   scene being edited or the project manifest, and are written
//!   atomically.

use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::{EntityId, FieldValue, MeshRenderer, Name, Script, Tags, Transform};
use spark::{HostRegistry, INVALID_ENTITY, Type, Value};

use super::{EventValue, MAX_TEXT, PluginWidget};
use crate::core::EditorCore;

type R = Result<Value, String>;

/// Largest text file `assets.read_text` / `assets.write_text` handle.
const MAX_FILE_TEXT: usize = 4 << 20;
/// Most entries `assets.list` returns.
const MAX_LISTED: usize = 10_000;
/// Most entities one call may create.
const MAX_CREATED: usize = 100_000;

// ------------------------------------------------------------ arguments

fn ent(a: &[Value], i: usize) -> Result<EntityId, String> {
    a.get(i)
        .and_then(Value::as_entity)
        .map(EntityId)
        .ok_or_else(|| format!("argument {i} must be an entity"))
}

fn text(a: &[Value], i: usize) -> Result<&str, String> {
    let s = a
        .get(i)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("argument {i} must be a str"))?;
    if s.len() > MAX_TEXT {
        return Err(format!(
            "text too long ({} bytes; at most {MAX_TEXT})",
            s.len()
        ));
    }
    Ok(s)
}

fn float(a: &[Value], i: usize, what: &str) -> Result<f64, String> {
    let v = a
        .get(i)
        .and_then(Value::as_float)
        .ok_or_else(|| format!("argument {i} must be a float"))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("{what} must be finite, got {v}"))
    }
}

fn int(a: &[Value], i: usize) -> Result<i64, String> {
    a.get(i)
        .and_then(Value::as_int)
        .ok_or_else(|| format!("argument {i} must be an int"))
}

fn boolean(a: &[Value], i: usize) -> Result<bool, String> {
    a.get(i)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("argument {i} must be a bool"))
}

fn vec3(a: &[Value], i: usize, what: &str) -> Result<Vec3, String> {
    let v = a
        .get(i)
        .and_then(Value::as_vec3)
        .ok_or_else(|| format!("argument {i} must be a vec3"))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("{what} must be finite, got {v}"))
    }
}

fn quat(a: &[Value], i: usize) -> Result<Quat, String> {
    let q = a
        .get(i)
        .and_then(Value::as_quat)
        .ok_or_else(|| format!("argument {i} must be a quat"))?;
    if q.is_finite() && q.length_squared() > 1e-12 {
        Ok(q.normalize())
    } else {
        Err("rotation must be a finite, non-zero quaternion".into())
    }
}

fn entity_value(id: Option<EntityId>) -> Value {
    Value::Entity(id.map_or(INVALID_ENTITY, |e| e.0))
}

fn unit() -> R {
    Ok(Value::Unit)
}

/// The entity `a[i]`, which must exist in the edited scene.
fn alive(c: &EditorCore, a: &[Value], i: usize) -> Result<EntityId, String> {
    let id = ent(a, i)?;
    if id.0 == INVALID_ENTITY {
        return Err("invalid entity (check `e.valid()` first)".into());
    }
    if c.world.contains(id) {
        Ok(id)
    } else {
        Err(format!("entity {id} does not exist (deleted?)"))
    }
}

/// The running plugin's file.
fn plugin_path(c: &EditorCore) -> String {
    c.plugins
        .call
        .as_ref()
        .and_then(|call| c.plugins.list.get(call.plugin))
        .map_or_else(|| "plugins".to_string(), |p| p.path.clone())
}

/// A function of the running plugin that takes no parameters.
fn plugin_function(c: &EditorCore, name: &str) -> Result<String, String> {
    let ok = c
        .plugins
        .call
        .as_ref()
        .and_then(|call| call.module.as_ref())
        .and_then(|m| m.function_params(name))
        .is_some_and(<[Type]>::is_empty);
    if ok {
        Ok(name.to_string())
    } else {
        Err(format!(
            "the plugin has no function `{name}()` without parameters"
        ))
    }
}

fn transform(c: &EditorCore, id: EntityId) -> Transform {
    c.world.get::<Transform>(id).map(|t| *t).unwrap_or_default()
}

fn set_transform(c: &mut EditorCore, id: EntityId, f: impl FnOnce(&mut Transform)) -> R {
    c.plugin_begin_change()?;
    let mut t = transform(c, id);
    f(&mut t);
    c.world.insert(id, t).map_err(|e| e.to_string())?;
    c.world.update_global_transforms();
    unit()
}

fn note_created(c: &mut EditorCore) -> Result<(), String> {
    let call = c.plugins.call.as_mut().ok_or("no plugin is running")?;
    call.created += 1;
    if call.created > MAX_CREATED {
        return Err(format!(
            "too many entities created in one call (at most {MAX_CREATED})"
        ));
    }
    Ok(())
}

// ------------------------------------------------------------ script fields

/// The script slot of `id` that exports `name`, its type, and the current
/// value (override or the script's default).
fn script_field(c: &EditorCore, id: EntityId, name: &str) -> Result<(usize, Type, Value), String> {
    let script = c
        .world
        .get::<Script>(id)
        .map(|s| (*s).clone())
        .ok_or_else(|| format!("entity {id} has no script"))?;
    for slot in script.slots() {
        if let Some(export) = c
            .script_exports(slot.path)
            .into_iter()
            .find(|e| e.name == name)
        {
            let value = slot
                .fields
                .get(name)
                .and_then(|f| field_to_value(f, &export.ty))
                .unwrap_or(export.default);
            return Ok((slot.index, export.ty, value));
        }
    }
    Err(format!("no script of entity {id} exports a field `{name}`"))
}

fn field_to_value(f: &FieldValue, ty: &Type) -> Option<Value> {
    let v = match f {
        FieldValue::Bool(b) => Value::Bool(*b),
        FieldValue::Int(i) => Value::Int(*i),
        FieldValue::Float(x) => Value::Float(*x),
        FieldValue::Str(s) => Value::str(s),
        FieldValue::Vec2(v) => Value::Vec2(*v),
        FieldValue::Vec3(v) => Value::Vec3(*v),
        FieldValue::Quat(q) => Value::Quat((*q).into()),
        FieldValue::Entity(e) => Value::Entity(e.0),
    };
    v.coerce_to(ty)
}

fn get_field(c: &EditorCore, a: &[Value], ty: &Type) -> R {
    let id = alive(c, a, 0)?;
    let name = text(a, 1)?;
    let (_, field_ty, value) = script_field(c, id, name)?;
    if field_ty != *ty {
        return Err(format!("field `{name}` is a {field_ty}, not a {ty}"));
    }
    Ok(value)
}

fn set_field(c: &mut EditorCore, a: &[Value], value: FieldValue, ty: &Type) -> R {
    let id = alive(c, a, 0)?;
    let name = text(a, 1)?.to_string();
    let (slot, field_ty, _) = script_field(c, id, &name)?;
    if field_ty != *ty && !(field_ty == Type::Float && *ty == Type::Int) {
        return Err(format!("field `{name}` is a {field_ty}, not a {ty}"));
    }
    let value = match (value, &field_ty) {
        (FieldValue::Int(i), Type::Float) => FieldValue::Float(i as f64),
        (v, _) => v,
    };
    c.plugin_begin_change()?;
    let mut script = c
        .world
        .get::<Script>(id)
        .map(|s| (*s).clone())
        .ok_or_else(|| format!("entity {id} has no script"))?;
    if let Some(s) = script.slot_mut(slot) {
        s.fields.insert(name, value);
    }
    c.world.insert(id, script).map_err(|e| e.to_string())?;
    unit()
}

// ------------------------------------------------------------ files

/// A project file path a plugin may touch.
fn project_path(path: &str) -> Result<String, String> {
    let p = normalize_path(path).map_err(|e| e.to_string())?;
    if p.split('/').any(|s| s.starts_with('.')) {
        return Err(format!("`{p}` is inside a hidden folder"));
    }
    Ok(p)
}

/// Registers the plugin API on a new registry.
pub(super) fn build() -> Result<HostRegistry<EditorCore>, String> {
    let mut r: HostRegistry<EditorCore> = HostRegistry::new();
    register(&mut r).map_err(|e| e.to_string())?;
    Ok(r)
}

#[allow(clippy::too_many_lines)]
fn register(r: &mut HostRegistry<EditorCore>) -> Result<(), spark::RegistryError> {
    let arr = |t: Type| Type::Array(Box::new(t));

    // ------------------------------------------------------------ editor
    for (name, level) in [("log", 0), ("warn", 1), ("error", 2)] {
        r.function("editor", name, &[Type::Str], Type::Unit, move |c, a| {
            let msg = text(a, 0)?.to_string();
            let src = plugin_path(c);
            match level {
                0 => c.log.info(src, msg),
                1 => c.log.warn(src, msg),
                _ => c.log.error(src, msg),
            };
            unit()
        })?;
    }
    r.function("editor", "status", &[Type::Str], Type::Unit, |c, a| {
        let msg = text(a, 0)?.to_string();
        c.plugin_notice(&msg);
        unit()
    })?;
    r.function(
        "editor",
        "add_menu_item",
        &[Type::Str, Type::Str],
        Type::Unit,
        |c, a| {
            let f = plugin_function(c, text(a, 1)?)?;
            c.plugin_add_action(text(a, 0)?, &f, true)?;
            unit()
        },
    )?;
    r.function(
        "editor",
        "add_command",
        &[Type::Str, Type::Str],
        Type::Unit,
        |c, a| {
            let f = plugin_function(c, text(a, 1)?)?;
            c.plugin_add_action(text(a, 0)?, &f, false)?;
            unit()
        },
    )?;
    r.function("editor", "selection", &[], arr(Type::Entity), |c, _| {
        Ok(Value::array(
            c.selection
                .ids()
                .iter()
                .map(|e| Value::Entity(e.0))
                .collect(),
        ))
    })?;
    r.function("editor", "selected", &[], Type::Entity, |c, _| {
        Ok(entity_value(c.selection.primary()))
    })?;
    r.function("editor", "select", &[Type::Entity], Type::Unit, |c, a| {
        let id = alive(c, a, 0)?;
        c.selection.set(Some(id));
        unit()
    })?;
    r.function(
        "editor",
        "set_selection",
        &[arr(Type::Entity)],
        Type::Unit,
        |c, a| {
            let items = a
                .first()
                .and_then(Value::as_array)
                .ok_or("argument 0 must be an array")?
                .borrow()
                .to_vec();
            let mut ids = Vec::with_capacity(items.len());
            for (i, v) in items.iter().enumerate() {
                let id = v.as_entity().map(EntityId).ok_or("expected entities")?;
                if !c.world.contains(id) {
                    return Err(format!("entity {id} (item {i}) does not exist"));
                }
                ids.push(id);
            }
            c.selection.set_many(ids);
            unit()
        },
    )?;
    r.function("editor", "clear_selection", &[], Type::Unit, |c, _| {
        c.selection.clear();
        unit()
    })?;
    r.function(
        "editor",
        "message",
        &[Type::Str, Type::Str],
        Type::Unit,
        |c, a| {
            let (title, body) = (text(a, 0)?.to_string(), text(a, 1)?.to_string());
            c.plugin_dialog(&title, &body, None)?;
            unit()
        },
    )?;
    r.function(
        "editor",
        "confirm",
        &[Type::Str, Type::Str, Type::Str],
        Type::Unit,
        |c, a| {
            let f = plugin_function(c, text(a, 2)?)?;
            let (title, body) = (text(a, 0)?.to_string(), text(a, 1)?.to_string());
            c.plugin_dialog(&title, &body, Some(f))?;
            unit()
        },
    )?;
    r.function("editor", "is_playing", &[], Type::Bool, |c, _| {
        Ok(Value::Bool(c.play.is_some()))
    })?;
    r.function("editor", "scene_path", &[], Type::Str, |c, _| {
        Ok(Value::str(&c.scene_path))
    })?;

    // ------------------------------------------------------------ scene
    r.function("scene", "create", &[Type::Str], Type::Entity, |c, a| {
        let name = text(a, 0)?.trim().to_string();
        c.plugin_begin_change()?;
        note_created(c)?;
        let id = c.world.spawn_named(name);
        c.world
            .insert(id, Transform::default())
            .map_err(|e| e.to_string())?;
        Ok(Value::Entity(id.0))
    })?;
    r.function(
        "scene",
        "create_primitive",
        &[Type::Str, Type::Str, Type::Vec3],
        Type::Entity,
        |c, a| {
            let kind = ember_runtime::bindings::parse_primitive(text(a, 0)?)?;
            let name = text(a, 1)?.trim().to_string();
            let pos = vec3(a, 2, "position")?;
            c.plugin_begin_change()?;
            note_created(c)?;
            let id = c.world.spawn_named(name);
            c.world
                .insert(id, Transform::from_translation(pos))
                .map_err(|e| e.to_string())?;
            c.world
                .insert(
                    id,
                    MeshRenderer::primitive(kind, ember_runtime::core::Material::default()),
                )
                .map_err(|e| e.to_string())?;
            c.world.update_global_transforms();
            Ok(Value::Entity(id.0))
        },
    )?;
    r.function(
        "scene",
        "instantiate",
        &[Type::Str, Type::Vec3],
        Type::Entity,
        |c, a| {
            let path = project_path(text(a, 0)?)?;
            let pos = vec3(a, 1, "position")?;
            if !path.ends_with(".prefab.ron") {
                return Err(format!("`{path}` is not a prefab (.prefab.ron)"));
            }
            if !c.assets.exists(&path) {
                return Err(format!("prefab `{path}` not found"));
            }
            c.plugin_begin_change()?;
            note_created(c)?;
            let exp = c.prefabs.expand(&path).map_err(|e| e.to_string())?;
            let mut t = exp
                .root()
                .and_then(|r| r.record.transform)
                .unwrap_or_default();
            t.translation = pos;
            let id = c
                .prefabs
                .instantiate(&mut c.world, &path, None, Some(t), true)
                .map_err(|e| e.to_string())?;
            c.world.update_global_transforms();
            Ok(Value::Entity(id.0))
        },
    )?;
    r.function("scene", "delete", &[Type::Entity], Type::Unit, |c, a| {
        let id = alive(c, a, 0)?;
        c.plugin_begin_change()?;
        let removed = c.world.despawn(id).map_err(|e| e.to_string())?;
        for e in removed {
            c.selection.remove(e);
        }
        unit()
    })?;
    r.function("scene", "find", &[Type::Str], Type::Entity, |c, a| {
        Ok(entity_value(c.world.find_by_name(text(a, 0)?)))
    })?;
    r.function(
        "scene",
        "find_tagged",
        &[Type::Str],
        arr(Type::Entity),
        |c, a| {
            let tag = text(a, 0)?;
            let ids = c
                .world
                .entities()
                .into_iter()
                .filter(|&e| c.world.get::<Tags>(e).is_some_and(|t| t.contains(tag)))
                .map(|e| Value::Entity(e.0))
                .collect();
            Ok(Value::array(ids))
        },
    )?;
    r.function("scene", "entities", &[], arr(Type::Entity), |c, _| {
        Ok(Value::array(
            c.world
                .entities()
                .into_iter()
                .map(|e| Value::Entity(e.0))
                .collect(),
        ))
    })?;

    // ------------------------------------------------------------ entity
    r.method(Type::Entity, "valid", &[], Type::Bool, |c, a| {
        let id = ent(a, 0)?;
        Ok(Value::Bool(id.0 != INVALID_ENTITY && c.world.contains(id)))
    })?;
    r.readonly_property(Type::Entity, "id", Type::Int, |c, a| {
        let id = alive(c, a, 0)?;
        Ok(Value::Int(i64::try_from(id.0).unwrap_or(i64::MAX)))
    })?;
    r.property(
        Type::Entity,
        "name",
        Type::Str,
        |c, a| {
            let id = alive(c, a, 0)?;
            Ok(Value::str(&c.world.name(id)))
        },
        |c, a| {
            let id = alive(c, a, 0)?;
            let name = text(a, 1)?.trim().to_string();
            c.plugin_begin_change()?;
            c.world.insert(id, Name(name)).map_err(|e| e.to_string())?;
            unit()
        },
    )?;
    r.property(
        Type::Entity,
        "position",
        Type::Vec3,
        |c, a| Ok(Value::Vec3(transform(c, alive(c, a, 0)?).translation)),
        |c, a| {
            let id = alive(c, a, 0)?;
            let p = vec3(a, 1, "position")?;
            set_transform(c, id, |t| t.translation = p)
        },
    )?;
    r.property(
        Type::Entity,
        "rotation",
        Type::Quat,
        |c, a| Ok(Value::Quat(transform(c, alive(c, a, 0)?).rotation.into())),
        |c, a| {
            let id = alive(c, a, 0)?;
            let q = quat(a, 1)?;
            set_transform(c, id, |t| t.rotation = q)
        },
    )?;
    r.property(
        Type::Entity,
        "scale",
        Type::Vec3,
        |c, a| Ok(Value::Vec3(transform(c, alive(c, a, 0)?).scale)),
        |c, a| {
            let id = alive(c, a, 0)?;
            let s = vec3(a, 1, "scale")?;
            set_transform(c, id, |t| t.scale = s)
        },
    )?;
    r.readonly_property(Type::Entity, "world_position", Type::Vec3, |c, a| {
        let id = alive(c, a, 0)?;
        Ok(Value::Vec3(c.world.global_transform(id).translation()))
    })?;
    r.property(
        Type::Entity,
        "parent",
        Type::Entity,
        |c, a| Ok(entity_value(c.world.parent(alive(c, a, 0)?))),
        |c, a| {
            let id = alive(c, a, 0)?;
            let p = ent(a, 1)?;
            let parent = if p.0 == INVALID_ENTITY {
                None
            } else if c.world.contains(p) {
                Some(p)
            } else {
                return Err(format!("entity {p} does not exist"));
            };
            c.plugin_begin_change()?;
            c.world
                .set_parent_keep_world(id, parent)
                .map_err(|e| e.to_string())?;
            c.world.update_global_transforms();
            unit()
        },
    )?;
    r.property(
        Type::Entity,
        "active",
        Type::Bool,
        |c, a| Ok(Value::Bool(!c.world.is_inactive_self(alive(c, a, 0)?))),
        |c, a| {
            let id = alive(c, a, 0)?;
            let on = boolean(a, 1)?;
            c.plugin_begin_change()?;
            c.world.set_active(id, on).map_err(|e| e.to_string())?;
            unit()
        },
    )?;
    r.readonly_property(Type::Entity, "active_in_hierarchy", Type::Bool, |c, a| {
        Ok(Value::Bool(c.world.is_active(alive(c, a, 0)?)))
    })?;
    r.property(
        Type::Entity,
        "color",
        Type::Vec3,
        |c, a| {
            let id = alive(c, a, 0)?;
            let m = c
                .world
                .get::<MeshRenderer>(id)
                .ok_or_else(|| format!("entity {id} has no mesh renderer"))?;
            Ok(Value::Vec3(m.material.base_color.truncate()))
        },
        |c, a| {
            let id = alive(c, a, 0)?;
            let col = vec3(a, 1, "color")?;
            if c.world.get::<MeshRenderer>(id).is_none() {
                return Err(format!("entity {id} has no mesh renderer"));
            }
            c.plugin_begin_change()?;
            if let Some(mut m) = c.world.get_mut::<MeshRenderer>(id) {
                m.material.base_color = col.extend(m.material.base_color.w);
            }
            unit()
        },
    )?;
    r.method(Type::Entity, "children", &[], arr(Type::Entity), |c, a| {
        let id = alive(c, a, 0)?;
        Ok(Value::array(
            c.world
                .children(id)
                .into_iter()
                .map(|e| Value::Entity(e.0))
                .collect(),
        ))
    })?;
    r.method(Type::Entity, "has_tag", &[Type::Str], Type::Bool, |c, a| {
        let id = alive(c, a, 0)?;
        let tag = text(a, 1)?;
        Ok(Value::Bool(
            c.world.get::<Tags>(id).is_some_and(|t| t.contains(tag)),
        ))
    })?;
    r.method(Type::Entity, "add_tag", &[Type::Str], Type::Unit, |c, a| {
        let id = alive(c, a, 0)?;
        let tag = text(a, 1)?.trim().to_string();
        if tag.is_empty() || tag.len() > 64 {
            return Err("a tag has 1 to 64 characters".into());
        }
        let mut tags = c
            .world
            .get::<Tags>(id)
            .map(|t| (*t).clone())
            .unwrap_or_default();
        if tags.contains(&tag) {
            return unit();
        }
        c.plugin_begin_change()?;
        tags.0.push(tag);
        c.world.insert(id, tags).map_err(|e| e.to_string())?;
        unit()
    })?;
    r.method(
        Type::Entity,
        "remove_tag",
        &[Type::Str],
        Type::Unit,
        |c, a| {
            let id = alive(c, a, 0)?;
            let tag = text(a, 1)?;
            let Some(mut tags) = c.world.get::<Tags>(id).map(|t| (*t).clone()) else {
                return unit();
            };
            if !tags.contains(tag) {
                return unit();
            }
            c.plugin_begin_change()?;
            tags.0.retain(|t| t != tag);
            c.world.insert(id, tags).map_err(|e| e.to_string())?;
            unit()
        },
    )?;
    r.method(
        Type::Entity,
        "has_script",
        &[Type::Str],
        Type::Bool,
        |c, a| {
            let id = alive(c, a, 0)?;
            let path = project_path(text(a, 1)?)?;
            Ok(Value::Bool(
                c.world
                    .get::<Script>(id)
                    .is_some_and(|s| s.slots().any(|x| x.path == path)),
            ))
        },
    )?;
    r.method(
        Type::Entity,
        "add_script",
        &[Type::Str],
        Type::Unit,
        |c, a| {
            let id = alive(c, a, 0)?;
            let path = project_path(text(a, 1)?)?;
            if !path.ends_with(".spk") || !c.assets.exists(&path) {
                return Err(format!("`{path}` is not a script of the project"));
            }
            if super::is_plugin_path(&path) || ember_runtime::export::is_editor_only(&path) {
                return Err(format!("`{path}` is an editor script; games cannot run it"));
            }
            c.plugin_begin_change()?;
            let mut entries = c
                .world
                .get::<Script>(id)
                .map(|s| s.entries())
                .unwrap_or_default();
            if entries.len() >= 16 {
                return Err("too many scripts on one entity".into());
            }
            entries.push(ember_runtime::core::ScriptEntry {
                path,
                ..Default::default()
            });
            match Script::from_entries(entries) {
                Some(s) => c.world.insert(id, s).map_err(|e| e.to_string())?,
                None => return Err("could not build the script list".into()),
            }
            unit()
        },
    )?;
    r.method(
        Type::Entity,
        "get_float",
        &[Type::Str],
        Type::Float,
        |c, a| get_field(c, a, &Type::Float),
    )?;
    r.method(Type::Entity, "get_int", &[Type::Str], Type::Int, |c, a| {
        get_field(c, a, &Type::Int)
    })?;
    r.method(
        Type::Entity,
        "get_bool",
        &[Type::Str],
        Type::Bool,
        |c, a| get_field(c, a, &Type::Bool),
    )?;
    r.method(Type::Entity, "get_str", &[Type::Str], Type::Str, |c, a| {
        get_field(c, a, &Type::Str)
    })?;
    r.method(
        Type::Entity,
        "set_float",
        &[Type::Str, Type::Float],
        Type::Unit,
        |c, a| {
            let v = float(a, 2, "value")?;
            set_field(c, a, FieldValue::Float(v), &Type::Float)
        },
    )?;
    r.method(
        Type::Entity,
        "set_int",
        &[Type::Str, Type::Int],
        Type::Unit,
        |c, a| {
            let v = int(a, 2)?;
            set_field(c, a, FieldValue::Int(v), &Type::Int)
        },
    )?;
    r.method(
        Type::Entity,
        "set_bool",
        &[Type::Str, Type::Bool],
        Type::Unit,
        |c, a| {
            let v = boolean(a, 2)?;
            set_field(c, a, FieldValue::Bool(v), &Type::Bool)
        },
    )?;
    r.method(
        Type::Entity,
        "set_str",
        &[Type::Str, Type::Str],
        Type::Unit,
        |c, a| {
            let v = text(a, 2)?.to_string();
            set_field(c, a, FieldValue::Str(v), &Type::Str)
        },
    )?;

    // ------------------------------------------------------------ gui
    r.function("gui", "section", &[Type::Str], Type::Unit, |c, a| {
        let title = text(a, 0)?.to_string();
        c.plugin_section(&title)?;
        unit()
    })?;
    r.function("gui", "label", &[Type::Str], Type::Unit, |c, a| {
        let t = text(a, 0)?.to_string();
        c.plugin_widget(&t, |_| PluginWidget::Label { text: t.clone() })?;
        unit()
    })?;
    r.function("gui", "separator", &[], Type::Unit, |c, _| {
        c.plugin_widget("\u{1f}sep", |_| PluginWidget::Separator)?;
        unit()
    })?;
    r.function("gui", "button", &[Type::Str], Type::Bool, |c, a| {
        let label = text(a, 0)?.to_string();
        let ev = c.plugin_widget(&label, |key| PluginWidget::Button {
            key,
            label: label.clone(),
        })?;
        Ok(Value::Bool(matches!(ev, Some(EventValue::Click))))
    })?;
    r.function(
        "gui",
        "checkbox",
        &[Type::Str, Type::Bool],
        Type::Bool,
        |c, a| {
            let label = text(a, 0)?.to_string();
            let mut value = boolean(a, 1)?;
            if let Some(EventValue::Bool(b)) =
                c.plugin_widget(&label, |key| PluginWidget::Checkbox {
                    key,
                    label: label.clone(),
                    value,
                })?
            {
                value = b;
                c.plugin_update_last_widget(EventValue::Bool(b));
            }
            Ok(Value::Bool(value))
        },
    )?;
    r.function(
        "gui",
        "float_field",
        &[Type::Str, Type::Float],
        Type::Float,
        |c, a| {
            let label = text(a, 0)?.to_string();
            let mut value = float(a, 1, "value")?;
            let ev = c.plugin_widget(&label, |key| PluginWidget::Float {
                key,
                label: label.clone(),
                value,
            })?;
            match ev {
                Some(EventValue::Float(v)) if v.is_finite() => value = v,
                #[allow(clippy::cast_precision_loss)]
                Some(EventValue::Int(v)) => value = v as f64,
                _ => return Ok(Value::Float(value)),
            }
            c.plugin_update_last_widget(EventValue::Float(value));
            Ok(Value::Float(value))
        },
    )?;
    r.function(
        "gui",
        "int_field",
        &[Type::Str, Type::Int],
        Type::Int,
        |c, a| {
            let label = text(a, 0)?.to_string();
            let mut value = int(a, 1)?;
            let ev = c.plugin_widget(&label, |key| PluginWidget::Int {
                key,
                label: label.clone(),
                value,
            })?;
            if let Some(EventValue::Int(v)) = ev {
                value = v;
                c.plugin_update_last_widget(EventValue::Int(v));
            }
            Ok(Value::Int(value))
        },
    )?;
    r.function(
        "gui",
        "text_field",
        &[Type::Str, Type::Str],
        Type::Str,
        |c, a| {
            let label = text(a, 0)?.to_string();
            let mut value = text(a, 1)?.to_string();
            let ev = c.plugin_widget(&label, |key| PluginWidget::Text {
                key,
                label: label.clone(),
                value: value.clone(),
            })?;
            if let Some(EventValue::Text(t)) = ev
                && t.len() <= MAX_TEXT
            {
                value = t;
                c.plugin_update_last_widget(EventValue::Text(value.clone()));
            }
            Ok(Value::str(&value))
        },
    )?;

    // ------------------------------------------------------------ gizmo
    r.function(
        "gizmo",
        "line",
        &[Type::Vec3, Type::Vec3, Type::Vec3],
        Type::Unit,
        |c, a| {
            let (p, q) = (vec3(a, 0, "start")?, vec3(a, 1, "end")?);
            let col = vec3(a, 2, "color")?.extend(1.0);
            c.plugin_gizmo(p, q, col)?;
            unit()
        },
    )?;
    r.function(
        "gizmo",
        "box",
        &[Type::Vec3, Type::Vec3, Type::Vec3],
        Type::Unit,
        |c, a| {
            let center = vec3(a, 0, "center")?;
            let half = vec3(a, 1, "size")?.abs() * 0.5;
            let col = vec3(a, 2, "color")?.extend(1.0);
            let corner = |i: u8| {
                center
                    + Vec3::new(
                        if i & 1 == 0 { -half.x } else { half.x },
                        if i & 2 == 0 { -half.y } else { half.y },
                        if i & 4 == 0 { -half.z } else { half.z },
                    )
            };
            for (i, j) in [
                (0, 1),
                (2, 3),
                (4, 5),
                (6, 7),
                (0, 2),
                (1, 3),
                (4, 6),
                (5, 7),
                (0, 4),
                (1, 5),
                (2, 6),
                (3, 7),
            ] {
                c.plugin_gizmo(corner(i), corner(j), col)?;
            }
            unit()
        },
    )?;
    r.function(
        "gizmo",
        "circle",
        &[Type::Vec3, Type::Float, Type::Vec3],
        Type::Unit,
        |c, a| {
            let center = vec3(a, 0, "center")?;
            #[allow(clippy::cast_possible_truncation)]
            let radius = float(a, 1, "radius")?.abs() as f32;
            let col = vec3(a, 2, "color")?.extend(1.0);
            const SEGMENTS: usize = 48;
            let point = |i: usize| {
                #[allow(clippy::cast_precision_loss)]
                let t = i as f32 / SEGMENTS as f32 * std::f32::consts::TAU;
                center + Vec3::new(t.cos() * radius, 0.0, t.sin() * radius)
            };
            for i in 0..SEGMENTS {
                c.plugin_gizmo(point(i), point(i + 1), col)?;
            }
            unit()
        },
    )?;

    // ------------------------------------------------------------ assets
    r.function("assets", "exists", &[Type::Str], Type::Bool, |c, a| {
        let path = project_path(text(a, 0)?)?;
        Ok(Value::Bool(c.assets.exists(&path)))
    })?;
    r.function("assets", "list", &[Type::Str], arr(Type::Str), |c, a| {
        let folder = text(a, 0)?.trim_matches('/');
        let prefix = if folder.is_empty() {
            String::new()
        } else {
            format!("{}/", project_path(folder)?)
        };
        let mut out: Vec<String> = c
            .assets
            .list()
            .into_iter()
            .filter(|p| p.starts_with(&prefix) && !p.split('/').any(|s| s.starts_with('.')))
            .take(MAX_LISTED)
            .collect();
        out.sort();
        Ok(Value::array(out.iter().map(|p| Value::str(p)).collect()))
    })?;
    r.function("assets", "read_text", &[Type::Str], Type::Str, |c, a| {
        let path = project_path(text(a, 0)?)?;
        let s = c.assets.read_string(&path).map_err(|e| e.to_string())?;
        if s.len() > MAX_FILE_TEXT {
            return Err(format!("`{path}` is too large ({} bytes)", s.len()));
        }
        Ok(Value::str(&s))
    })?;
    r.function(
        "assets",
        "write_text",
        &[Type::Str, Type::Str],
        Type::Unit,
        |c, a| {
            if c.play.is_some() {
                return Err("plugins write files in edit mode only".into());
            }
            let path = project_path(text(a, 0)?)?;
            let body = a
                .get(1)
                .and_then(Value::as_str)
                .ok_or("argument 1 must be a str")?;
            if body.len() > MAX_FILE_TEXT {
                return Err(format!("text too large ({} bytes)", body.len()));
            }
            if path == c.scene_path || path == ember_runtime::core::project::PROJECT_FILE {
                return Err(format!(
                    "`{path}` is edited by the editor itself; change the scene through `scene` and entities"
                ));
            }
            if c.plugins.call.as_ref().is_some_and(|call| {
                !matches!(
                    call.kind,
                    super::CallKind::Action
                        | super::CallKind::Hook
                        | super::CallKind::Inspector { events: true }
                )
            }) {
                return Err("files are written from menu items, commands, tools, event hooks and inspector widgets only (not from on_load, on_unload, on_draw_gizmos or an inspector redraw)".into());
            }
            c.write_asset_text(&path, body).map_err(|e| e.to_string())?;
            unit()
        },
    )?;
    Ok(())
}

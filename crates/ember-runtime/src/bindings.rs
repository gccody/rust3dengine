//! The Spark scripting API of the engine.
//!
//! Every binding is registered with a static signature so the compiler
//! resolves calls to direct indices. Host functions receive the
//! [`GameState`] and report failures (e.g. a destroyed entity) as `Err`,
//! which Spark turns into a located runtime error.
//!
//! See `docs/scripting-api.md` for the user-facing reference.

use ember_audio::{PlayParams, VoiceId};
use ember_core::glam::{Quat, Vec2, Vec3, Vec4};
use ember_core::input::{Key, MouseButton};
use ember_core::lighting::AreaLight;
use ember_core::{
    AlphaMode, BodyType, CharacterController, Collider, ColliderShape, ComponentKind,
    DirectionalLight, EntityId, FieldValue, MeshRenderer, MeshSource, Name, PointLight, Primitive,
    RigidBody, Script, SpotLight, Tags, Transform, Velocity,
};
use spark::{HostRegistry, StandardHooks, Type, Value};

use crate::hud::{MAX_UI_COMMANDS, MAX_UI_TEXT, TextAlign, UiCommand};
use crate::render::{live_game_camera, screen_ray, world_to_screen};
use crate::state::{DebugLine, GameState};

pub(crate) type R = Result<Value, String>;

// ---------------------------------------------------------------- arguments

pub(crate) fn entity(args: &[Value], i: usize) -> Result<EntityId, String> {
    args.get(i)
        .and_then(Value::as_entity)
        .map(EntityId)
        .ok_or_else(|| format!("argument {i} must be an entity"))
}

pub(crate) fn float(args: &[Value], i: usize) -> Result<f64, String> {
    args.get(i)
        .and_then(Value::as_float)
        .ok_or_else(|| format!("argument {i} must be a float"))
}

pub(crate) fn int(args: &[Value], i: usize) -> Result<i64, String> {
    args.get(i)
        .and_then(Value::as_int)
        .ok_or_else(|| format!("argument {i} must be an int"))
}

pub(crate) fn boolean(args: &[Value], i: usize) -> Result<bool, String> {
    args.get(i)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("argument {i} must be a bool"))
}

pub(crate) fn string(args: &[Value], i: usize) -> Result<&str, String> {
    args.get(i)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("argument {i} must be a str"))
}

pub(crate) fn vec3(args: &[Value], i: usize) -> Result<Vec3, String> {
    args.get(i)
        .and_then(Value::as_vec3)
        .ok_or_else(|| format!("argument {i} must be a vec3"))
}

pub(crate) fn quat(args: &[Value], i: usize) -> Result<Quat, String> {
    args.get(i)
        .and_then(Value::as_quat)
        .ok_or_else(|| format!("argument {i} must be a quat"))
}

pub(crate) fn finite3(v: Vec3, what: &str) -> Result<Vec3, String> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("{what} must be finite, got {v}"))
    }
}

pub(crate) fn finite_f32(v: f64, what: &str) -> Result<f32, String> {
    let f = v as f32;
    if f.is_finite() {
        Ok(f)
    } else {
        Err(format!("{what} must be finite, got {v}"))
    }
}

pub(crate) fn finite_quat(q: Quat, what: &str) -> Result<Quat, String> {
    if q.is_finite() && q.length_squared() > 1e-12 {
        Ok(q.normalize())
    } else {
        Err(format!("{what} must be a finite, non-zero quaternion"))
    }
}

pub(crate) fn ent_value(id: EntityId) -> Value {
    Value::Entity(id.0)
}

pub(crate) fn unit() -> R {
    Ok(Value::Unit)
}

// ---------------------------------------------------------------- helpers

/// Current world position of an entity. Computed from its ancestors alone
/// (O(depth)) rather than by recomputing every global transform, which made
/// each position query O(entities) and dominated busy scenes.
fn world_pos(state: &GameState, id: EntityId) -> Vec3 {
    state.world.compute_global_transform(id).translation()
}

/// The game camera with an up-to-date transform (only the active camera's
/// global transform is refreshed, not the whole hierarchy).
fn current_camera(state: &mut GameState) -> ember_renderer::CameraDesc {
    live_game_camera(&state.world)
}

/// The error of an engine call on the null entity: what usually left it
/// unset (when an earlier `on_start` failed, the runtime adds which
/// variable it never set).
pub(crate) const UNSET_ENTITY_ERROR: &str = "the entity is not set (a variable that was never assigned, an `export var` with no entity assigned in the inspector, or a `world.find` that found nothing)";

pub(crate) fn alive(state: &GameState, id: EntityId) -> Result<(), String> {
    if state.world.contains(id) {
        Ok(())
    } else if id.is_valid() {
        Err(format!("entity {id} does not exist (it was destroyed)"))
    } else {
        Err(UNSET_ENTITY_ERROR.to_string())
    }
}

fn transform(state: &GameState, id: EntityId) -> Result<Transform, String> {
    alive(state, id)?;
    Ok(state
        .world
        .get::<Transform>(id)
        .map(|t| *t)
        .unwrap_or_default())
}

fn edit_transform(state: &mut GameState, id: EntityId, f: impl FnOnce(&mut Transform)) -> R {
    alive(state, id)?;
    // Edit in place: scripts write transforms of hundreds of entities per
    // frame, and re-inserting the component costs an archetype lookup.
    if let Some(mut t) = state.world.get_mut::<Transform>(id) {
        f(&mut t);
        return unit();
    }
    let mut t = Transform::default();
    f(&mut t);
    state.world.insert(id, t).map_err(|e| e.to_string())?;
    unit()
}

/// The renderer a look property reads: the entity's own, or the first of its
/// parts' (a blockout piece's "Deck", a coin's "Disc"; see
/// [`ember_core::parts`]).
fn mesh_renderer(state: &GameState, id: EntityId) -> Result<MeshRenderer, String> {
    alive(state, id)?;
    let parts = ember_core::parts::mesh_parts(&state.world, id);
    parts
        .first()
        .and_then(|&p| state.world.get::<MeshRenderer>(p).map(|m| (*m).clone()))
        .ok_or_else(|| no_mesh_renderer(state, id))
}

/// The error of a look property on an entity that draws nothing, naming it.
pub(crate) fn no_mesh_renderer(state: &GameState, id: EntityId) -> String {
    format!(
        "entity {id} (\"{}\") has no mesh_renderer, and none of its parts draws a mesh",
        state.world.name(id)
    )
}

/// Applies `f` to the renderer of the entity, or of every one of its parts
/// when it is built of parts (see [`mesh_renderer`]).
fn edit_mesh(state: &mut GameState, id: EntityId, f: impl Fn(&mut MeshRenderer)) -> R {
    alive(state, id)?;
    let parts = ember_core::parts::mesh_parts(&state.world, id);
    if parts.is_empty() {
        return Err(no_mesh_renderer(state, id));
    }
    for p in parts {
        // In place, without cloning the material (which owns texture paths).
        if let Some(mut m) = state.world.get_mut::<MeshRenderer>(p) {
            f(&mut m);
        }
    }
    unit()
}

/// Parses a primitive name (`cube`, `sphere`, `plane`, `cylinder`, `capsule`, `cone`,
/// `wedge`).
pub fn parse_primitive(name: &str) -> Result<Primitive, String> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "cube" | "box" => Primitive::Cube,
        "sphere" | "ball" => Primitive::Sphere,
        "plane" => Primitive::Plane,
        "cylinder" => Primitive::Cylinder,
        "capsule" => Primitive::Capsule,
        "cone" => Primitive::Cone,
        "wedge" | "ramp" => Primitive::Wedge,
        other => {
            return Err(format!(
                "unknown primitive `{other}` (expected cube, sphere, plane, cylinder, capsule, cone or wedge)"
            ));
        }
    })
}

fn parse_body_type(name: &str) -> Result<BodyType, String> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "dynamic" => BodyType::Dynamic,
        "fixed" | "static" => BodyType::Fixed,
        "kinematic" | "kinematic_position" => BodyType::KinematicPosition,
        "kinematic_velocity" => BodyType::KinematicVelocity,
        other => {
            return Err(format!(
                "unknown body type `{other}` (expected dynamic, fixed, kinematic or kinematic_velocity)"
            ));
        }
    })
}

fn key(name: &str) -> Result<Key, String> {
    Key::from_name(name).ok_or_else(|| format!("unknown key `{name}`"))
}

fn mouse(index: i64) -> Result<MouseButton, String> {
    MouseButton::from_index(index)
        .ok_or_else(|| format!("unknown mouse button {index} (expected 0-4)"))
}

fn field_to_value(f: &FieldValue) -> Value {
    match f {
        FieldValue::Bool(b) => Value::Bool(*b),
        FieldValue::Int(i) => Value::Int(*i),
        FieldValue::Float(x) => Value::Float(*x),
        FieldValue::Str(s) => Value::str(s),
        FieldValue::Vec2(v) => Value::Vec2(*v),
        FieldValue::Vec3(v) => Value::Vec3(*v),
        FieldValue::Quat(q) => Value::from(*q),
        FieldValue::Entity(e) => Value::Entity(e.0),
    }
}

/// Converts a script value to a storable field value (arrays and unit are
/// not storable; payload-free enum values are stored as their variant's
/// name, which [`spark::Value::coerce_export`] reads back).
pub fn value_to_field(v: &Value) -> Option<FieldValue> {
    Some(match v {
        Value::Bool(b) => FieldValue::Bool(*b),
        Value::Int(i) => FieldValue::Int(*i),
        Value::Float(x) => FieldValue::Float(*x),
        Value::Str(s) => FieldValue::Str(s.to_string()),
        Value::Vec2(v) => FieldValue::Vec2(*v),
        Value::Vec3(v) => FieldValue::Vec3(*v),
        Value::Quat(q) => FieldValue::Quat(q.get()),
        Value::Entity(e) => FieldValue::Entity(EntityId(*e)),
        // Payload-free enum exports are stored by variant name.
        Value::Enum(_) => FieldValue::Str(v.export_variant_name()?.to_string()),
        Value::Unit | Value::Array(_) | Value::Map(_) | Value::Struct(_) => {
            return None;
        }
    })
}

/// Converts a field value to a script value.
pub fn field_value(f: &FieldValue) -> Value {
    field_to_value(f)
}

fn get_field(state: &GameState, id: EntityId, name: &str, ty: &Type) -> R {
    alive(state, id)?;
    let value = if let Some(slots) = state.instances.get(&id) {
        // The first of the entity's scripts that exports `name`.
        let mut running = false;
        let mut found = None;
        for slot in slots {
            match &slot.instance {
                Some(inst) => {
                    if let Some(v) = inst.get_export(name) {
                        found = Some(v.clone());
                        break;
                    }
                }
                None => running |= !slot.failed,
            }
        }
        if found.is_none() && running {
            return Err(format!(
                "cannot read field `{name}` of the script that is currently running; use the variable directly"
            ));
        }
        found
    } else {
        state.world.get::<Script>(id).and_then(|s| {
            s.slots()
                .find_map(|x| x.fields.get(name).map(field_to_value))
        })
    };
    let value = value.ok_or_else(|| format!("entity {id} has no script field `{name}`"))?;
    value
        .coerce_to(ty)
        .ok_or_else(|| format!("script field `{name}` is not of type {ty}"))
}

/// Does one of the entity's scripts export a field `name`? (Its scripts'
/// field overrides when they do not run yet.)
fn has_field(state: &GameState, id: EntityId, name: &str) -> bool {
    if !state.is_alive(id) {
        return false;
    }
    let running = state.instances.get(&id).is_some_and(|slots| {
        slots.iter().any(|slot| {
            slot.instance
                .as_ref()
                .is_some_and(|inst| inst.module().exports().iter().any(|e| e.name == name))
        })
    });
    running
        || state
            .world
            .get::<Script>(id)
            .is_some_and(|s| s.slots().any(|x| x.fields.contains_key(name)))
}

fn set_field(state: &mut GameState, id: EntityId, name: &str, value: Value) -> R {
    alive(state, id)?;
    if state.instances.contains_key(&id) {
        state.set_script_export(id, name, value)?;
    } else {
        let field = value_to_field(&value)
            .ok_or_else(|| "value cannot be stored in a field".to_string())?;
        let mut script = state
            .world
            .get::<Script>(id)
            .map(|s| (*s).clone())
            .ok_or_else(|| format!("entity {id} has no script"))?;
        let index = script
            .slots()
            .position(|x| x.fields.contains_key(name))
            .unwrap_or(0);
        if let Some(slot) = script.slot_mut(index) {
            slot.fields.insert(name.to_string(), field);
        }
        state.world.insert(id, script).map_err(|e| e.to_string())?;
    }
    unit()
}

fn play_entity_sound(state: &mut GameState, id: EntityId) -> R {
    alive(state, id)?;
    let voice = crate::bindings_audio::play_from_entity(
        state,
        id,
        crate::bindings_audio::EntitySound::Source,
    )?;
    Ok(voice_value(voice))
}

/// Loads an audio clip into the audio system if needed (streaming long
/// clips, see [`crate::bindings_audio::ensure_clip_mode`]) and returns its
/// cache key, the normalized asset path. The file is watched for hot reload
/// even when loading fails, so fixing it retries the load.
pub fn ensure_clip(state: &mut GameState, path: &str) -> Result<String, String> {
    if let Ok(key) = ember_core::assets::normalize_path(path) {
        state.watch_asset(&key);
    }
    crate::bindings_audio::ensure_clip_mode(state, path, ember_audio::LoadMode::Auto)
}

pub(crate) fn voice_value(v: VoiceId) -> Value {
    Value::Int(v.0 as i64)
}

pub(crate) fn voice(args: &[Value], i: usize) -> Result<VoiceId, String> {
    let raw = int(args, i)?;
    u64::try_from(raw)
        .map(VoiceId)
        .map_err(|_| format!("invalid voice id {raw}"))
}

// ---------------------------------------------------------------- registry

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// The asset types scripts can declare exported paths with
/// (`export var enemy: prefab = "prefabs/grunt.prefab.ron"`) and the file
/// extensions each accepts. In scripts they are `str`; the editor shows
/// such a field as a file picker limited to these files, with drag and
/// drop from Assets and a warning when the file is gone.
pub const ASSET_TYPES: &[(&str, &[&str])] = &[
    ("prefab", &[".prefab.ron"]),
    ("scene", &[".scene.ron"]),
    ("material", &[ember_core::lookdev::MATERIAL_EXTENSION]),
    ("sound", &[".wav", ".ogg", ".mp3", ".flac"]),
    ("texture", &[".png", ".jpg", ".jpeg"]),
    ("model", &[".glb", ".gltf"]),
    ("data", &[ember_core::data_asset::DATA_EXTENSION]),
];

/// The file extensions of asset type `name` (see [`ASSET_TYPES`]).
#[must_use]
pub fn asset_type_extensions(name: &str) -> Option<&'static [&'static str]> {
    ASSET_TYPES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, exts)| *exts)
}

/// The value types scripts can declare exports with (see
/// [`spark::HostRegistry::value_type`]): `color` is a `vec3` of red, green
/// and blue (0 to 1) that the editor edits with a colour picker.
pub const VALUE_TYPES: &[(&str, Type)] = &[("color", Type::Vec3)];

/// Is `name` one of the [`VALUE_TYPES`]?
#[must_use]
pub fn is_value_type(name: &str) -> bool {
    VALUE_TYPES.iter().any(|(n, _)| *n == name)
}

/// Builds the registry with the full engine API and the standard hooks.
///
/// # Errors
/// Only fails if the binding table itself is inconsistent (a programming
/// error caught by the unit tests).
pub fn build_registry() -> Result<(HostRegistry<GameState>, StandardHooks), String> {
    let mut r: HostRegistry<GameState> = HostRegistry::new();
    let hooks = reg!(r.register_standard_hooks());
    for (name, exts) in ASSET_TYPES {
        reg!(r.asset_type(name, exts));
    }
    for (name, base) in VALUE_TYPES {
        reg!(r.value_type(name, base.clone()));
    }
    register_entity(&mut r)?;
    register_world(&mut r)?;
    register_input(&mut r)?;
    register_time(&mut r)?;
    register_physics(&mut r)?;
    register_physics_solver(&mut r)?;
    register_audio(&mut r)?;
    register_misc(&mut r)?;
    register_ui(&mut r)?;
    register_camera(&mut r)?;
    register_voice_control(&mut r)?;
    register_camera_fov(&mut r)?;
    register_mesh_flags(&mut r)?;
    register_environment(&mut r)?;
    crate::bindings_input::register(&mut r)?;
    crate::bindings_rebind::register(&mut r)?;
    crate::bindings_players::register(&mut r)?;
    crate::bindings_save::register(&mut r)?;
    crate::bindings_data::register(&mut r)?;
    crate::bindings_steam::register(&mut r)?;
    crate::bindings_net::register(&mut r)?;
    crate::bindings_platform::register(&mut r)?;
    crate::bindings_physics::register(&mut r)?;
    crate::bindings_mesh::register(&mut r)?;
    crate::bindings_character::register(&mut r)?;
    crate::bindings_vehicle::register(&mut r)?;
    crate::bindings_animation::register(&mut r)?;
    crate::bindings_lookdev::register(&mut r)?;
    crate::bindings_audio::register(&mut r)?;
    crate::bindings_nav::register(&mut r)?;
    crate::bindings_paths::register(&mut r)?;
    crate::bindings_sequence::register(&mut r)?;
    crate::bindings_particles::register(&mut r)?;
    crate::bindings_shaders::register(&mut r)?;
    crate::bindings_lighting::register(&mut r)?;
    crate::messages::register(&mut r)?;
    crate::signals::register(&mut r);
    crate::bindings_ui::register(&mut r)?;
    crate::bindings_scene::register(&mut r)?;
    crate::bindings_names::register(&mut r)?;
    Ok((r, hooks))
}

fn register_entity(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "valid",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(s.is_alive(entity(a, 0)?))) }
    ));
    reg!(r.method(
        e.clone(),
        "id",
        &[],
        Type::Int,
        |_s: &mut GameState, a: &[Value]| { Ok(Value::Int(entity(a, 0)?.0 as i64)) }
    ));
    reg!(r.property(
        e.clone(),
        "name",
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::str(&s.world.name(id)))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            s.world
                .insert(id, Name(string(a, 1)?.to_string()))
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.property(
        e.clone(),
        "position",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| Ok(Value::Vec3(transform(s, entity(a, 0)?)?.translation)),
        |s: &mut GameState, a: &[Value]| {
            let v = finite3(vec3(a, 1)?, "position")?;
            edit_transform(s, entity(a, 0)?, |t| t.translation = v)
        }
    ));
    reg!(r.property(
        e.clone(),
        "rotation",
        Type::Quat,
        |s: &mut GameState, a: &[Value]| Ok(Value::from(transform(s, entity(a, 0)?)?.rotation)),
        |s: &mut GameState, a: &[Value]| {
            let q = quat(a, 1)?;
            if !q.is_finite() || q.length_squared() < 1e-12 {
                return Err("rotation must be a finite, non-zero quaternion".into());
            }
            edit_transform(s, entity(a, 0)?, |t| t.rotation = q.normalize())
        }
    ));
    reg!(r.property(
        e.clone(),
        "scale",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| Ok(Value::Vec3(transform(s, entity(a, 0)?)?.scale)),
        |s: &mut GameState, a: &[Value]| {
            let v = finite3(vec3(a, 1)?, "scale")?;
            edit_transform(s, entity(a, 0)?, |t| t.scale = v)
        }
    ));
    reg!(r.readonly_property(
        e.clone(),
        "world_position",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Vec3(world_pos(s, id)))
        }
    ));
    for (name, dir) in [
        ("forward", Vec3::NEG_Z),
        ("right", Vec3::X),
        ("up", Vec3::Y),
    ] {
        reg!(r.readonly_property(
            e.clone(),
            name,
            Type::Vec3,
            move |s: &mut GameState, a: &[Value]| {
                let id = entity(a, 0)?;
                alive(s, id)?;
                let rot = s.world.compute_global_transform(id).to_transform().rotation;
                Ok(Value::Vec3((rot * dir).normalize_or_zero()))
            }
        ));
    }
    reg!(r.method(
        e.clone(),
        "look_at",
        &[Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let target = finite3(vec3(a, 1)?, "target")?;
            let id = entity(a, 0)?;
            edit_transform(s, id, |t| *t = t.looking_at(target, Vec3::Y))
        }
    ));
    reg!(r.method(
        e.clone(),
        "translate",
        &[Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let d = finite3(vec3(a, 1)?, "offset")?;
            edit_transform(s, entity(a, 0)?, |t| t.translation += d)
        }
    ));
    reg!(r.method(
        e.clone(),
        "rotate",
        &[Type::Quat],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let q = finite_quat(quat(a, 1)?, "rotation")?;
            edit_transform(s, entity(a, 0)?, |t| {
                t.rotation = (q * t.rotation).normalize()
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "parent",
        Type::Entity,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(ent_value(s.world.parent(id).unwrap_or(EntityId::INVALID)))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let p = entity(a, 1)?;
            let parent = if p.is_valid() {
                alive(s, p)?;
                Some(p)
            } else {
                None
            };
            s.world
                .set_parent_keep_world(id, parent)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "children",
        &[],
        Type::array(Type::Entity),
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::array(
                s.world.children(id).into_iter().map(ent_value).collect(),
            ))
        }
    ));

    // Tags
    reg!(r.method(
        e.clone(),
        "has_tag",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let tag = string(a, 1)?;
            Ok(Value::Bool(
                s.world.get::<Tags>(id).is_some_and(|t| t.contains(tag)),
            ))
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_tag",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let tag = string(a, 1)?.to_string();
            let mut tags = s
                .world
                .get::<Tags>(id)
                .map(|t| (*t).clone())
                .unwrap_or_default();
            if !tags.contains(&tag) {
                tags.0.push(tag);
            }
            s.world.insert(id, tags).map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "remove_tag",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let tag = string(a, 1)?;
            if let Some(mut tags) = s.world.get_mut::<Tags>(id) {
                tags.0.retain(|t| t != tag);
            }
            unit()
        }
    ));

    // Physics on entities
    reg!(r.property(
        e.clone(),
        "velocity",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            // A walking character's velocity is its motor's (`character_velocity`):
            // its kinematic body reports none.
            if let Some(up) = s.world.get::<CharacterController>(id).map(|c| c.up) {
                return Ok(Value::Vec3(s.physics.character_velocity(id, up)));
            }
            let v = s
                .physics
                .linear_velocity(id)
                .or_else(|| s.world.get::<Velocity>(id).map(|v| v.linear))
                .unwrap_or(Vec3::ZERO);
            Ok(Value::Vec3(v))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let v = finite3(vec3(a, 1)?, "velocity")?;
            // On a character controller, setting the body's velocity would do nothing
            // (the motor moves it): `velocity` means the character's velocity, so a jump
            // pad written `other.velocity = vec3(0, 14, 0)` launches it, as in Roblox
            // and Unity.
            if let Some(up) = s.world.get::<CharacterController>(id).map(|c| c.up) {
                crate::bindings_character::set_character_velocity(s, id, up, v)?;
                return unit();
            }
            s.physics.set_velocity(&mut s.world, id, Some(v), None);
            unit()
        }
    ));
    reg!(r.property(
        e.clone(),
        "angular_velocity",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let v = s
                .physics
                .angular_velocity(id)
                .or_else(|| s.world.get::<Velocity>(id).map(|v| v.angular))
                .unwrap_or(Vec3::ZERO);
            Ok(Value::Vec3(v))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let v = finite3(vec3(a, 1)?, "angular_velocity")?;
            s.physics.set_velocity(&mut s.world, id, None, Some(v));
            unit()
        }
    ));
    for (name, kind) in [
        ("apply_force", 0u8),
        ("apply_impulse", 1),
        ("apply_torque", 2),
        ("apply_torque_impulse", 3),
    ] {
        reg!(r.method(
            e.clone(),
            name,
            &[Type::Vec3],
            Type::Unit,
            move |s: &mut GameState, a: &[Value]| {
                let id = entity(a, 0)?;
                alive(s, id)?;
                if !s.world.has::<RigidBody>(id) {
                    return Err(format!("entity {id} has no rigid_body"));
                }
                let v = finite3(vec3(a, 1)?, "vector")?;
                match kind {
                    0 => s.physics.add_force(id, v),
                    1 => s.physics.apply_impulse(id, v),
                    2 => s.physics.add_torque(id, v),
                    _ => s.physics.apply_torque_impulse(id, v),
                }
                unit()
            }
        ));
    }
    for (name, impulse) in [
        ("apply_force_at_point", false),
        ("apply_impulse_at_point", true),
    ] {
        reg!(r.method(
            e.clone(),
            name,
            &[Type::Vec3, Type::Vec3],
            Type::Unit,
            move |s: &mut GameState, a: &[Value]| {
                let id = entity(a, 0)?;
                alive(s, id)?;
                if !s.world.has::<RigidBody>(id) {
                    return Err(format!("entity {id} has no rigid_body"));
                }
                let v = finite3(vec3(a, 1)?, "vector")?;
                let p = finite3(vec3(a, 2)?, "point")?;
                if impulse {
                    s.physics.apply_impulse_at_point(id, v, p);
                } else {
                    s.physics.add_force_at_point(id, v, p);
                }
                unit()
            }
        ));
    }
    reg!(r.method(
        e.clone(),
        "velocity_at_point",
        &[Type::Vec3],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let p = finite3(vec3(a, 1)?, "point")?;
            Ok(Value::Vec3(
                s.physics.velocity_at_point(id, p).unwrap_or(Vec3::ZERO),
            ))
        }
    ));
    reg!(r.readonly_property(
        e.clone(),
        "mass",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Float(f64::from(s.physics.mass(id).unwrap_or(0.0))))
        }
    ));

    // Material / rendering
    reg!(r.property(
        e.clone(),
        "color",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Vec3(
                mesh_renderer(s, entity(a, 0)?)?
                    .material
                    .base_color
                    .truncate(),
            ))
        },
        |s: &mut GameState, a: &[Value]| {
            let c = finite3(vec3(a, 1)?, "color")?;
            edit_mesh(s, entity(a, 0)?, |m| {
                m.material.base_color = c.extend(m.material.base_color.w);
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "alpha",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Float(f64::from(
                mesh_renderer(s, entity(a, 0)?)?.material.base_color.w,
            )))
        },
        |s: &mut GameState, a: &[Value]| {
            let v = finite_f32(float(a, 1)?, "value")?;
            edit_mesh(s, entity(a, 0)?, |m| {
                m.material.base_color.w = v.clamp(0.0, 1.0)
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "transparent",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(
                mesh_renderer(s, entity(a, 0)?)?.material.alpha_mode == AlphaMode::Blend,
            ))
        },
        |s: &mut GameState, a: &[Value]| {
            let v = boolean(a, 1)?;
            edit_mesh(s, entity(a, 0)?, |m| {
                m.material.alpha_mode = if v {
                    AlphaMode::Blend
                } else {
                    AlphaMode::Opaque
                };
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "alpha_mode",
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::str(
                mesh_renderer(s, entity(a, 0)?)?.material.alpha_mode.name(),
            ))
        },
        |s: &mut GameState, a: &[Value]| {
            let mode = match string(a, 1)? {
                "opaque" => AlphaMode::Opaque,
                "mask" => AlphaMode::Mask(AlphaMode::DEFAULT_CUTOFF),
                "blend" => AlphaMode::Blend,
                other => {
                    return Err(format!(
                        "unknown alpha_mode '{other}' (expected \"opaque\", \"mask\" or \"blend\")"
                    ));
                }
            };
            edit_mesh(s, entity(a, 0)?, |m| {
                // Keep an existing mask cutoff when re-selecting "mask".
                if !matches!(
                    (m.material.alpha_mode, mode),
                    (AlphaMode::Mask(_), AlphaMode::Mask(_))
                ) {
                    m.material.alpha_mode = mode;
                }
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "metallic",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Float(f64::from(
                mesh_renderer(s, entity(a, 0)?)?.material.metallic,
            )))
        },
        |s: &mut GameState, a: &[Value]| {
            let v = finite_f32(float(a, 1)?, "value")?;
            edit_mesh(s, entity(a, 0)?, |m| {
                m.material.metallic = v.clamp(0.0, 1.0)
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "roughness",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Float(f64::from(
                mesh_renderer(s, entity(a, 0)?)?.material.roughness,
            )))
        },
        |s: &mut GameState, a: &[Value]| {
            let v = finite_f32(float(a, 1)?, "value")?;
            edit_mesh(s, entity(a, 0)?, |m| {
                m.material.roughness = v.clamp(0.0, 1.0)
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "emissive",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| Ok(Value::Vec3(
            mesh_renderer(s, entity(a, 0)?)?.material.emissive
        )),
        |s: &mut GameState, a: &[Value]| {
            let c = finite3(vec3(a, 1)?, "emissive")?;
            edit_mesh(s, entity(a, 0)?, |m| {
                m.material.emissive = c.max(Vec3::ZERO)
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "visible",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| Ok(Value::Bool(mesh_renderer(s, entity(a, 0)?)?.visible)),
        |s: &mut GameState, a: &[Value]| {
            let v = boolean(a, 1)?;
            edit_mesh(s, entity(a, 0)?, |m| m.visible = v)
        }
    ));
    reg!(r.property(
        e.clone(),
        "fade",
        Type::Float,
        |s: &mut GameState, a: &[Value]| Ok(Value::Float(f64::from(
            mesh_renderer(s, entity(a, 0)?)?.fade
        ))),
        |s: &mut GameState, a: &[Value]| {
            let v = finite_f32(float(a, 1)?, "fade")?.clamp(-1.0, 1.0);
            edit_mesh(s, entity(a, 0)?, |m| m.fade = v)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_mesh",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let p = parse_primitive(string(a, 1)?)?;
            let mut m = s
                .world
                .get::<MeshRenderer>(id)
                .map(|m| (*m).clone())
                .unwrap_or_default();
            m.mesh = MeshSource::Primitive(p);
            s.world.insert(id, m).map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.property(
        e.clone(),
        "light_color",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            if let Some(l) = s.world.get::<PointLight>(id) {
                return Ok(Value::Vec3(l.color));
            }
            if let Some(l) = s.world.get::<SpotLight>(id) {
                return Ok(Value::Vec3(l.color));
            }
            if let Some(l) = s.world.get::<DirectionalLight>(id) {
                return Ok(Value::Vec3(l.color));
            }
            if let Some(l) = s.world.get::<AreaLight>(id) {
                return Ok(Value::Vec3(l.color));
            }
            Err(format!("entity {id} has no light"))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let c = finite3(vec3(a, 1)?, "light_color")?.max(Vec3::ZERO);
            let mut found = false;
            if let Some(mut l) = s.world.get_mut::<PointLight>(id) {
                l.color = c;
                found = true;
            }
            if let Some(mut l) = s.world.get_mut::<SpotLight>(id) {
                l.color = c;
                found = true;
            }
            if let Some(mut l) = s.world.get_mut::<DirectionalLight>(id) {
                l.color = c;
                found = true;
            }
            if let Some(mut l) = s.world.get_mut::<AreaLight>(id) {
                l.color = c;
                found = true;
            }
            if found {
                unit()
            } else {
                Err(format!("entity {id} has no light"))
            }
        }
    ));
    reg!(r.property(
        e.clone(),
        "light_intensity",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            if let Some(l) = s.world.get::<PointLight>(id) {
                return Ok(Value::Float(f64::from(l.intensity)));
            }
            if let Some(l) = s.world.get::<SpotLight>(id) {
                return Ok(Value::Float(f64::from(l.intensity)));
            }
            if let Some(l) = s.world.get::<DirectionalLight>(id) {
                return Ok(Value::Float(f64::from(l.intensity)));
            }
            if let Some(l) = s.world.get::<AreaLight>(id) {
                return Ok(Value::Float(f64::from(l.intensity)));
            }
            Err(format!("entity {id} has no light"))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let v = finite_f32(float(a, 1)?, "intensity")?.max(0.0);
            let mut found = false;
            if let Some(mut l) = s.world.get_mut::<PointLight>(id) {
                l.intensity = v;
                found = true;
            }
            if let Some(mut l) = s.world.get_mut::<SpotLight>(id) {
                l.intensity = v;
                found = true;
            }
            if let Some(mut l) = s.world.get_mut::<DirectionalLight>(id) {
                l.intensity = v;
                found = true;
            }
            if let Some(mut l) = s.world.get_mut::<AreaLight>(id) {
                l.intensity = v;
                found = true;
            }
            if found {
                unit()
            } else {
                Err(format!("entity {id} has no light"))
            }
        }
    ));

    // Components
    reg!(r.method(
        e.clone(),
        "has_component",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let name = string(a, 1)?;
            let kind = ComponentKind::from_name(name)
                .ok_or_else(|| format!("unknown component `{name}`"))?;
            Ok(Value::Bool(s.world.has_component(id, kind)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "remove_component",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let name = string(a, 1)?;
            let kind = ComponentKind::from_name(name)
                .ok_or_else(|| format!("unknown component `{name}`"))?;
            if kind == ComponentKind::Transform {
                return Err("the transform component cannot be removed".into());
            }
            let _ = s.world.remove_component(id, kind);
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_rigid_body",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let body_type = parse_body_type(string(a, 1)?)?;
            s.world
                .insert(
                    id,
                    RigidBody {
                        body_type,
                        ..RigidBody::default()
                    },
                )
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_box_collider",
        &[Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let half_extents = finite3(vec3(a, 1)?, "half extents")?.abs();
            s.world
                .insert(
                    id,
                    Collider {
                        shape: ColliderShape::Box { half_extents },
                        ..Collider::default()
                    },
                )
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_sphere_collider",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let radius = finite_f32(float(a, 1)?, "radius")?.abs();
            s.world
                .insert(
                    id,
                    Collider {
                        shape: ColliderShape::Sphere { radius },
                        ..Collider::default()
                    },
                )
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_capsule_collider",
        &[Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let half_height = finite_f32(float(a, 1)?, "half height")?.abs();
            let radius = finite_f32(float(a, 2)?, "radius")?.abs();
            s.world
                .insert(
                    id,
                    Collider {
                        shape: ColliderShape::Capsule {
                            half_height,
                            radius,
                        },
                        ..Collider::default()
                    },
                )
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_sensor",
        &[Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let flag = boolean(a, 1)?;
            crate::bindings_physics::edit_collider(s, id, |c| c.is_sensor = flag)
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_script",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let path = string(a, 1)?;
            if !s.assets.exists(path) {
                return Err(format!("script `{path}` does not exist"));
            }
            // Like Unity's AddComponent: the script joins the entity's list.
            let script = match s.world.get::<Script>(id).map(|x| (*x).clone()) {
                Some(mut list) => {
                    list.push(ember_core::ScriptEntry::new(path));
                    list
                }
                None => Script::new(path),
            };
            s.world.insert(id, script).map_err(|e| e.to_string())?;
            unit()
        }
    ));

    // Script fields of (other) entities
    reg!(r.method(
        e.clone(),
        "has_field",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(has_field(s, entity(a, 0)?, string(a, 1)?)))
        }
    ));
    let field_types = [
        ("float", Type::Float),
        ("int", Type::Int),
        ("bool", Type::Bool),
        ("str", Type::Str),
        ("vec2", Type::Vec2),
        ("vec3", Type::Vec3),
        ("quat", Type::Quat),
        ("entity", Type::Entity),
    ];
    for (suffix, ty) in field_types {
        let get_ty = ty.clone();
        reg!(r.method(
            e.clone(),
            &format!("get_{suffix}"),
            &[Type::Str],
            ty.clone(),
            move |s: &mut GameState, a: &[Value]| {
                get_field(s, entity(a, 0)?, string(a, 1)?, &get_ty)
            }
        ));
        let set_ty = ty.clone();
        reg!(r.method(
            e.clone(),
            &format!("set_{suffix}"),
            &[Type::Str, ty],
            Type::Unit,
            move |s: &mut GameState, a: &[Value]| {
                let v = a
                    .get(2)
                    .cloned()
                    .and_then(|v| v.coerce_to(&set_ty))
                    .ok_or_else(|| format!("argument 2 must be a {set_ty}"))?;
                set_field(s, entity(a, 0)?, string(a, 1)?, v)
            }
        ));
    }

    // Audio on entities
    reg!(r.method(
        e.clone(),
        "play_sound",
        &[],
        Type::Int,
        |s: &mut GameState, a: &[Value]| { play_entity_sound(s, entity(a, 0)?) }
    ));
    reg!(r.method(
        e.clone(),
        "stop_sound",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            crate::bindings_audio::stop_entity_voices(s, id, 0.0);
            unit()
        }
    ));
    reg!(r.method(
        e,
        "is_playing_sound",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            Ok(Value::Bool(
                !crate::bindings_audio::entity_voices(s, id).is_empty(),
            ))
        }
    ));
    Ok(())
}

fn register_world(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "world",
        "spawn",
        &[Type::Str],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| { Ok(ent_value(s.world.spawn_named(string(a, 0)?))) }
    ));
    reg!(r.function(
        "world",
        "spawn_primitive",
        &[Type::Str, Type::Vec3],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| {
            let p = parse_primitive(string(a, 0)?)?;
            let pos = finite3(vec3(a, 1)?, "position")?;
            let id = s.world.spawn_named(format!("{p:?}"));
            s.world
                .insert(id, Transform::from_translation(pos))
                .map_err(|e| e.to_string())?;
            s.world
                .insert(
                    id,
                    MeshRenderer::primitive(p, ember_core::Material::default()),
                )
                .map_err(|e| e.to_string())?;
            Ok(ent_value(id))
        }
    ));
    reg!(r.function(
        "world",
        "instantiate",
        &[Type::Str, Type::Vec3],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| {
            let path = string(a, 0)?.to_string();
            let pos = finite3(vec3(a, 1)?, "position")?;
            let id = s.instantiate_prefab(&path, pos)?;
            Ok(ent_value(id))
        }
    ));
    reg!(r.function(
        "world",
        "spawn_model",
        &[Type::Str, Type::Vec3],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| {
            let path = string(a, 0)?.to_string();
            let pos = finite3(vec3(a, 1)?, "position")?;
            if !s.model_cache.contains_key(&path) {
                s.watch_asset(&path);
                let layout = crate::render::load_model_nodes(s.assets.as_ref(), &path)?;
                s.model_cache.insert(path.clone(), layout);
            }
            let nodes = s.model_cache.get(&path).cloned().unwrap_or_default();
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            let root = crate::render::instantiate_model(&mut s.world, &nodes, &path, &name);
            s.world
                .insert(root, Transform::from_translation(pos))
                .map_err(|e| e.to_string())?;
            s.world.update_subtree_transforms(root);
            Ok(ent_value(root))
        }
    ));
    reg!(r.function(
        "world",
        "destroy",
        &[Type::Entity],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            s.destroy(id);
            unit()
        }
    ));
    reg!(r.function(
        "world",
        "find",
        &[Type::Str],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| {
            let name = string(a, 0)?;
            let found = s
                .world
                .find_by_name(name)
                .filter(|id| s.is_alive(*id))
                .unwrap_or(EntityId::INVALID);
            Ok(ent_value(found))
        }
    ));
    reg!(r.function(
        "world",
        "find_all",
        &[Type::Str],
        Type::array(Type::Entity),
        |s: &mut GameState, a: &[Value]| {
            let tag = string(a, 0)?;
            let ids = s.world.find_by_tag(tag);
            Ok(Value::array(
                ids.into_iter()
                    .filter(|id| s.is_alive(*id))
                    .map(ent_value)
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        "world",
        "find_tagged",
        &[Type::Str],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| {
            // The tag says what an entity is for ("player"), so scripts keep
            // working when it is renamed; the lowest id wins, as for `find`.
            let tag = string(a, 0)?;
            let found = s
                .world
                .find_by_tag(tag)
                .into_iter()
                .find(|id| s.is_alive(*id))
                .unwrap_or(EntityId::INVALID);
            Ok(ent_value(found))
        }
    ));
    reg!(r.function(
        "world",
        "count",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Int((s.world.len() - s.pending_destroy.len()) as i64))
        }
    ));
    Ok(())
}

fn register_input(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "key_down",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let k = key(string(a, 0)?)?;
            Ok(Value::Bool(
                s.input.key_down(k) && !s.ui_system.keyboard_captured(),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "key_pressed",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let k = key(string(a, 0)?)?;
            Ok(Value::Bool(
                s.input.key_pressed(k) && !s.ui_system.keyboard_captured(),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "key_released",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let k = key(string(a, 0)?)?;
            Ok(Value::Bool(
                s.input.key_released(k) && !s.ui_system.keyboard_captured(),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "axis",
        &[Type::Str, Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let neg = key(string(a, 0)?)?;
            let pos = key(string(a, 1)?)?;
            if s.ui_system.keyboard_captured() {
                return Ok(Value::Float(0.0));
            }
            Ok(Value::Float(f64::from(s.input.axis(neg, pos))))
        }
    ));
    reg!(r.function(
        "input",
        "mouse_down",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let b = mouse(int(a, 0)?)?;
            Ok(Value::Bool(
                s.input.mouse_down(b) && !s.ui_system.mouse_captured(b),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "mouse_pressed",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let b = mouse(int(a, 0)?)?;
            Ok(Value::Bool(
                s.input.mouse_pressed(b) && !s.ui_system.mouse_captured(b),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "mouse_released",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let b = mouse(int(a, 0)?)?;
            Ok(Value::Bool(
                s.input.mouse_released(b) && !s.ui_system.mouse_captured(b),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "mouse_position",
        &[],
        Type::Vec2,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Vec2(s.input.mouse_position())) }
    ));
    reg!(r.function(
        "input",
        "mouse_delta",
        &[],
        Type::Vec2,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Vec2(s.input.mouse_delta())) }
    ));
    reg!(r.function(
        "input",
        "lock_cursor",
        &[Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            s.cursor_locked = boolean(a, 0)?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "cursor_locked",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Bool(s.cursor_locked)) }
    ));
    reg!(r.function(
        "input",
        "scroll",
        &[],
        Type::Vec2,
        |s: &mut GameState, _a: &[Value]| {
            // Wheel movement that scrolled a UI scroll view is not seen by the game.
            if s.ui_system.scroll_consumed() {
                return Ok(Value::Vec2(Vec2::ZERO));
            }
            Ok(Value::Vec2(s.input.scroll()))
        }
    ));
    Ok(())
}

fn register_time(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "time",
        "delta",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.time.delta)) }
    ));
    reg!(r.function(
        "time",
        "elapsed",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.time.elapsed)) }
    ));
    reg!(r.function(
        "time",
        "frame",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Int(s.time.frame as i64)) }
    ));
    reg!(r.function(
        "time",
        "fixed_delta",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.time.fixed_delta)) }
    ));
    reg!(r.function(
        "time",
        "fixed_alpha",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.time.fixed_alpha)) }
    ));
    reg!(r.function(
        "time",
        "scale",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.time.time_scale)) }
    ));
    reg!(r.function(
        "time",
        "set_scale",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = float(a, 0)?;
            let max = ember_core::time::MAX_TIME_SCALE;
            if !v.is_finite() || !(0.0..=max).contains(&v) {
                return Err(format!("time scale must be in 0..={max}, got {v}"));
            }
            s.time.time_scale = v;
            unit()
        }
    ));
    Ok(())
}

fn register_physics(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "physics",
        "raycast",
        &[Type::Vec3, Type::Vec3, Type::Float],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let hit = s
                .physics
                .raycast(vec3(a, 0)?, vec3(a, 1)?, float(a, 2)? as f32, None);
            s.set_hit(hit);
            Ok(Value::Bool(hit.is_some()))
        }
    ));
    reg!(r.function(
        "physics",
        "raycast_from",
        &[Type::Entity, Type::Vec3, Type::Vec3, Type::Float],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let ignore = entity(a, 0)?;
            let hit =
                s.physics
                    .raycast(vec3(a, 1)?, vec3(a, 2)?, float(a, 3)? as f32, Some(ignore));
            s.set_hit(hit);
            Ok(Value::Bool(hit.is_some()))
        }
    ));
    reg!(r.function(
        "physics",
        "hit_entity",
        &[],
        Type::Entity,
        |s: &mut GameState, _a: &[Value]| {
            Ok(ent_value(
                s.last_hit.map(|h| h.body).unwrap_or(EntityId::INVALID),
            ))
        }
    ));
    reg!(r.function(
        "physics",
        "hit_point",
        &[],
        Type::Vec3,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Vec3(
                s.last_hit.map(|h| h.point).unwrap_or(Vec3::ZERO),
            ))
        }
    ));
    reg!(r.function(
        "physics",
        "hit_normal",
        &[],
        Type::Vec3,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Vec3(
                s.last_hit.map(|h| h.normal).unwrap_or(Vec3::ZERO),
            ))
        }
    ));
    reg!(r.function(
        "physics",
        "hit_distance",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Float(
                s.last_hit.map(|h| f64::from(h.distance)).unwrap_or(-1.0),
            ))
        }
    ));
    reg!(r.function(
        "physics",
        "overlap_sphere",
        &[Type::Vec3, Type::Float],
        Type::array(Type::Entity),
        |s: &mut GameState, a: &[Value]| {
            let ids = s.physics.overlap_sphere(vec3(a, 0)?, float(a, 1)? as f32);
            Ok(Value::array(ids.into_iter().map(ent_value).collect()))
        }
    ));
    reg!(r.function(
        "physics",
        "gravity",
        &[],
        Type::Vec3,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Vec3(s.physics.gravity())) }
    ));
    reg!(r.function(
        "physics",
        "set_gravity",
        &[Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let g = finite3(vec3(a, 0)?, "gravity")?;
            s.physics.set_gravity(g);
            s.settings.gravity = g;
            unit()
        }
    ));
    Ok(())
}

/// Solver introspection, so scripts that predict motion (trajectory
/// previews) can mirror exactly how the physics step integrates forces.
fn register_physics_solver(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "physics",
        "substeps",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Int(i64::from(s.physics.solver_substeps())))
        }
    ));
    register_physics_stats(r)
}

/// Cost and load of the simulation, the counterparts of Godot's physics
/// monitors: benchmark scripts and debug HUDs read them, and a game can
/// thin out its debris when the step gets expensive.
fn register_physics_stats(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "physics",
        "step_ms",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.physics_step_seconds * 1000.0)) }
    ));
    let counts: [(&str, fn(&GameState) -> usize); 3] = [
        ("body_count", |s| s.physics.body_count()),
        ("awake_body_count", |s| s.physics.awake_body_count()),
        ("contact_pair_count", |s| s.physics.contact_pair_count()),
    ];
    for (name, count) in counts {
        reg!(r.function(
            "physics",
            name,
            &[],
            Type::Int,
            move |s: &mut GameState, _a: &[Value]| {
                Ok(Value::Int(i64::try_from(count(s)).unwrap_or(i64::MAX)))
            }
        ));
    }
    Ok(())
}

fn register_audio(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "audio",
        "play",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let path = ensure_clip(s, string(a, 0)?)?;
            let v = s
                .audio
                .play(&path, PlayParams::default())
                .map_err(|e| e.to_string())?;
            s.track_voice(v);
            Ok(voice_value(v))
        }
    ));
    reg!(r.function(
        "audio",
        "play_at",
        &[Type::Str, Type::Vec3],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let pos = finite3(vec3(a, 1)?, "position")?;
            let path = ensure_clip(s, string(a, 0)?)?;
            let v = s
                .audio
                .play(
                    &path,
                    PlayParams {
                        position: Some(pos),
                        ..PlayParams::default()
                    },
                )
                .map_err(|e| e.to_string())?;
            s.track_voice(v);
            Ok(voice_value(v))
        }
    ));
    reg!(r.function(
        "audio",
        "play_looped",
        &[Type::Str, Type::Float],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let volume = finite_f32(float(a, 1)?, "volume")?.max(0.0);
            let path = ensure_clip(s, string(a, 0)?)?;
            let v = s
                .audio
                .play(
                    &path,
                    PlayParams {
                        looping: true,
                        volume,
                        ..PlayParams::default()
                    },
                )
                .map_err(|e| e.to_string())?;
            s.track_voice(v);
            Ok(voice_value(v))
        }
    ));
    reg!(r.function(
        "audio",
        "stop",
        &[Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            s.audio.stop(v);
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "is_playing",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            Ok(Value::Bool(s.audio.is_playing(v)))
        }
    ));
    reg!(r.function(
        "audio",
        "set_volume",
        &[Type::Int, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let volume = finite_f32(float(a, 1)?, "volume")?;
            if volume < 0.0 {
                return Err(format!("volume must be >= 0, got {volume}"));
            }
            s.audio.set_voice_volume(v, volume);
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "set_master_volume",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let volume = finite_f32(float(a, 0)?, "master volume")?;
            if volume < 0.0 {
                return Err(format!("volume must be >= 0, got {volume}"));
            }
            s.audio.set_master_volume(volume);
            unit()
        }
    ));
    Ok(())
}

fn register_misc(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "scene",
        "load",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let path = string(a, 0)?;
            if !s.assets.exists(path) && s.scenes.override_for(path).is_none() {
                return Err(format!("scene `{path}` does not exist"));
            }
            s.requested_scene = Some(path.to_string());
            unit()
        }
    ));
    reg!(r.function(
        "game",
        "quit",
        &[],
        Type::Unit,
        |s: &mut GameState, _a: &[Value]| {
            s.quit_requested = true;
            unit()
        }
    ));
    reg!(r.function(
        "game",
        "play_from_here",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Bool(s.play_from.is_some())) }
    ));
    reg!(r.function(
        "debug",
        "line",
        &[Type::Vec3, Type::Vec3, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let (p0, p1) = (finite3(vec3(a, 0)?, "start")?, finite3(vec3(a, 1)?, "end")?);
            let color = finite3(vec3(a, 2)?, "color")?;
            if s.debug_lines.len() < 100_000 {
                s.debug_lines.push(DebugLine {
                    a: p0,
                    b: p1,
                    color: color.extend(1.0),
                });
            }
            unit()
        }
    ));
    reg!(r.function(
        "debug",
        "warn",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let msg = string(a, 0)?.to_string();
            s.log.warn("script", msg);
            unit()
        }
    ));
    Ok(())
}

pub(crate) fn vec2(args: &[Value], i: usize) -> Result<Vec2, String> {
    let v = args
        .get(i)
        .and_then(Value::as_vec2)
        .ok_or_else(|| format!("argument {i} must be a vec2"))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("argument {i} must be finite, got {v}"))
    }
}

pub(crate) fn color4(args: &[Value], i: usize, alpha: f32) -> Result<Vec4, String> {
    Ok(finite3(vec3(args, i)?, "color")?.extend(alpha))
}

pub(crate) fn push_ui(s: &mut GameState, cmd: UiCommand) -> R {
    if s.ui.len() < MAX_UI_COMMANDS {
        s.ui.push(cmd);
    }
    unit()
}

fn ui_text(s: &mut GameState, a: &[Value], align: TextAlign) -> R {
    ui_text_with_alpha(s, a, align, 1.0)
}

fn ui_text_with_alpha(s: &mut GameState, a: &[Value], align: TextAlign, alpha: f32) -> R {
    let mut text = string(a, 0)?.to_string();
    if text.len() > MAX_UI_TEXT {
        let mut cut = MAX_UI_TEXT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    let cmd = UiCommand::Text {
        text,
        pos: vec2(a, 1)?,
        size: finite_f32(float(a, 2)?, "size")?,
        color: color4(a, 3, alpha)?,
        align,
    };
    push_ui(s, cmd)
}

fn register_ui(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "ui",
        "screen_size",
        &[],
        Type::Vec2,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Vec2(s.screen_size)) }
    ));
    let text_params = [Type::Str, Type::Vec2, Type::Float, Type::Vec3];
    reg!(r.function(
        "ui",
        "text",
        &text_params,
        Type::Unit,
        |s: &mut GameState, a: &[Value]| { ui_text(s, a, TextAlign::Left) }
    ));
    reg!(r.function(
        "ui",
        "text_alpha",
        &[Type::Str, Type::Vec2, Type::Float, Type::Vec3, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let alpha = finite_f32(float(a, 4)?, "alpha")?.clamp(0.0, 1.0);
            ui_text_with_alpha(s, a, TextAlign::Left, alpha)
        }
    ));
    reg!(r.function(
        "ui",
        "text_centered_alpha",
        &[Type::Str, Type::Vec2, Type::Float, Type::Vec3, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let alpha = finite_f32(float(a, 4)?, "alpha")?.clamp(0.0, 1.0);
            ui_text_with_alpha(s, a, TextAlign::Center, alpha)
        }
    ));
    reg!(r.function(
        "ui",
        "text_centered",
        &text_params,
        Type::Unit,
        |s: &mut GameState, a: &[Value]| { ui_text(s, a, TextAlign::Center) }
    ));
    reg!(r.function(
        "ui",
        "text_right",
        &text_params,
        Type::Unit,
        |s: &mut GameState, a: &[Value]| { ui_text(s, a, TextAlign::Right) }
    ));
    reg!(r.function(
        "ui",
        "rect",
        &[Type::Vec2, Type::Vec2, Type::Vec3, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let alpha = finite_f32(float(a, 3)?, "alpha")?;
            let cmd = UiCommand::Rect {
                pos: vec2(a, 0)?,
                size: vec2(a, 1)?,
                color: color4(a, 2, alpha)?,
            };
            push_ui(s, cmd)
        }
    ));
    reg!(r.function(
        "ui",
        "line",
        &[Type::Vec2, Type::Vec2, Type::Float, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let cmd = UiCommand::Line {
                a: vec2(a, 0)?,
                b: vec2(a, 1)?,
                width: finite_f32(float(a, 2)?, "width")?,
                color: color4(a, 3, 1.0)?,
            };
            push_ui(s, cmd)
        }
    ));
    reg!(r.function(
        "ui",
        "circle",
        &[Type::Vec2, Type::Float, Type::Vec3, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let alpha = finite_f32(float(a, 3)?, "alpha")?;
            let cmd = UiCommand::Circle {
                center: vec2(a, 0)?,
                radius: finite_f32(float(a, 1)?, "radius")?,
                color: color4(a, 2, alpha)?,
                outline: None,
            };
            push_ui(s, cmd)
        }
    ));
    reg!(r.function(
        "ui",
        "ring",
        &[Type::Vec2, Type::Float, Type::Float, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let cmd = UiCommand::Circle {
                center: vec2(a, 0)?,
                radius: finite_f32(float(a, 1)?, "radius")?,
                color: color4(a, 3, 1.0)?,
                outline: Some(finite_f32(float(a, 2)?, "width")?),
            };
            push_ui(s, cmd)
        }
    ));
    Ok(())
}

fn register_camera(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "camera",
        "position",
        &[],
        Type::Vec3,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Vec3(current_camera(s).position)) }
    ));
    reg!(r.function(
        "camera",
        "forward",
        &[],
        Type::Vec3,
        |s: &mut GameState, _a: &[Value]| {
            let cam = current_camera(s);
            Ok(Value::Vec3(
                cam.view
                    .inverse()
                    .transform_vector3(Vec3::NEG_Z)
                    .normalize_or_zero(),
            ))
        }
    ));
    reg!(r.function(
        "camera",
        "screen_ray",
        &[Type::Vec2],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let p = vec2(a, 0)?;
            let (_, dir) = screen_ray(&current_camera(s), p, s.screen_size);
            Ok(Value::Vec3(dir))
        }
    ));
    reg!(r.function(
        "camera",
        "world_to_screen",
        &[Type::Vec3],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let p = finite3(vec3(a, 0)?, "point")?;
            let v =
                world_to_screen(&current_camera(s), p, s.screen_size).unwrap_or(Vec2::splat(-1.0));
            Ok(Value::Vec2(v))
        }
    ));
    reg!(r.function(
        "camera",
        "is_visible",
        &[Type::Vec3],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let p = finite3(vec3(a, 0)?, "point")?;
            let size = s.screen_size;
            let visible = world_to_screen(&current_camera(s), p, size)
                .is_some_and(|q| q.x >= 0.0 && q.y >= 0.0 && q.x <= size.x && q.y <= size.y);
            Ok(Value::Bool(visible))
        }
    ));
    Ok(())
}

/// Voice control for continuous sounds whose parameters follow gameplay
/// (engine loops whose pitch tracks the RPM, spatial loops that follow a
/// moving vehicle). Kept separate from `register_audio` so the one-shot API
/// stays small.
fn register_voice_control(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "audio",
        "set_pitch",
        &[Type::Int, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let pitch = finite_f32(float(a, 1)?, "pitch")?;
            if pitch <= 0.0 {
                return Err(format!("pitch must be > 0, got {pitch}"));
            }
            s.audio.set_voice_pitch(v, pitch);
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "set_position",
        &[Type::Int, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let pos = finite3(vec3(a, 1)?, "position")?;
            s.audio.set_voice_position(v, pos);
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "play_looped_at",
        &[Type::Str, Type::Vec3, Type::Float],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let pos = finite3(vec3(a, 1)?, "position")?;
            let volume = finite_f32(float(a, 2)?, "volume")?.max(0.0);
            let path = ensure_clip(s, string(a, 0)?)?;
            let v = s
                .audio
                .play(
                    &path,
                    PlayParams {
                        looping: true,
                        volume,
                        position: Some(pos),
                        ..PlayParams::default()
                    },
                )
                .map_err(|e| e.to_string())?;
            s.track_voice(v);
            Ok(voice_value(v))
        }
    ));
    Ok(())
}

/// Smallest vertical field of view accepted by the `fov` property (degrees).
pub const MIN_FOV_DEGREES: f32 = 1.0;
/// Largest vertical field of view accepted by the `fov` property (degrees).
pub const MAX_FOV_DEGREES: f32 = 170.0;

/// `fov`: the vertical field of view of an entity's camera, so games can
/// widen the view with speed (racing) or zoom in (aiming).
fn register_camera_fov(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.property(
        Type::Entity,
        "fov",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            s.world
                .get::<ember_core::Camera>(id)
                .map(|c| Value::Float(f64::from(c.fov_y_degrees)))
                .ok_or_else(|| format!("entity {id} has no camera"))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let fov = finite_f32(float(a, 1)?, "fov")?.clamp(MIN_FOV_DEGREES, MAX_FOV_DEGREES);
            let mut cam = s
                .world
                .get_mut::<ember_core::Camera>(id)
                .ok_or_else(|| format!("entity {id} has no camera"))?;
            cam.fov_y_degrees = fov;
            unit()
        }
    ));
    Ok(())
}

/// `cast_shadows`, `double_sided_shadows` and `decal_layers`: lets scripts
/// that build geometry at run time (roads, decals, ground tiles) keep flat
/// pieces out of the shadow maps or away from decals, as the scene file can.
fn register_mesh_flags(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.property(
        Type::Entity,
        "cast_shadows",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| Ok(Value::Bool(
            mesh_renderer(s, entity(a, 0)?)?.cast_shadows
        )),
        |s: &mut GameState, a: &[Value]| {
            let v = boolean(a, 1)?;
            edit_mesh(s, entity(a, 0)?, |m| m.cast_shadows = v)
        }
    ));
    reg!(r.property(
        Type::Entity,
        "double_sided_shadows",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| Ok(Value::Bool(
            mesh_renderer(s, entity(a, 0)?)?.double_sided_shadows
        )),
        |s: &mut GameState, a: &[Value]| {
            let v = boolean(a, 1)?;
            edit_mesh(s, entity(a, 0)?, |m| m.double_sided_shadows = v)
        }
    ));
    reg!(r.property(
        Type::Entity,
        "decal_layers",
        Type::Int,
        |s: &mut GameState, a: &[Value]| Ok(Value::Int(i64::from(
            mesh_renderer(s, entity(a, 0)?)?.decal_layers
        ))),
        |s: &mut GameState, a: &[Value]| {
            let v = int(a, 1)?;
            let layers = u8::try_from(v)
                .map_err(|_| format!("decal_layers is a mask of 8 layers (0–255), got {v}"))?;
            edit_mesh(s, entity(a, 0)?, |m| m.decal_layers = layers)
        }
    ));
    Ok(())
}

/// Point light range and the scene environment (`env.*`): what a day/night
/// cycle needs to animate the mood of a scene from a script. Environment
/// changes made while playing affect the running game only.
fn register_environment(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.property(
        Type::Entity,
        "light_range",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            s.world
                .get::<PointLight>(id)
                .map(|l| l.range)
                .or_else(|| s.world.get::<SpotLight>(id).map(|l| l.range))
                .or_else(|| s.world.get::<AreaLight>(id).map(|l| l.sanitized().range))
                .map(|r| Value::Float(f64::from(r)))
                .ok_or_else(|| format!("entity {id} has no point_light, spot_light or area_light"))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let v = finite_f32(float(a, 1)?, "light_range")?.max(0.0);
            // Same order as the getter: point, spot, area.
            if let Some(mut light) = s.world.get_mut::<PointLight>(id) {
                light.range = v;
                return unit();
            }
            if let Some(mut light) = s.world.get_mut::<SpotLight>(id) {
                light.range = v;
                return unit();
            }
            let mut light = s.world.get_mut::<AreaLight>(id).ok_or_else(|| {
                format!("entity {id} has no point_light, spot_light or area_light")
            })?;
            light.range = v;
            unit()
        }
    ));
    reg!(r.function(
        "env",
        "clear_color",
        &[],
        Type::Vec3,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Vec3(s.settings.environment.clear_color)) }
    ));
    reg!(r.function(
        "env",
        "set_clear_color",
        &[Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let c = finite3(vec3(a, 0)?, "clear color")?.max(Vec3::ZERO);
            s.settings.environment.clear_color = c;
            unit()
        }
    ));
    reg!(r.function(
        "env",
        "ibl_intensity",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Float(f64::from(
                s.settings.environment.ibl_intensity,
            )))
        }
    ));
    reg!(r.function(
        "env",
        "set_ibl_intensity",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = finite_f32(float(a, 0)?, "ibl intensity")?.max(0.0);
            s.settings.environment.ibl_intensity = v;
            unit()
        }
    ));
    reg!(r.function(
        "env",
        "exposure",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Float(f64::from(
                s.settings.environment.exposure_multiplier(),
            )))
        }
    ));
    reg!(r.function(
        "env",
        "set_exposure",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            // The linear multiplier of older scripts, stored as stops.
            let v = finite_f32(float(a, 0)?, "exposure")?;
            let env = &mut s.settings.environment;
            env.exposure_ev = if v > 0.0 {
                v.log2().clamp(
                    -ember_core::lookdev::MAX_EXPOSURE_EV,
                    ember_core::lookdev::MAX_EXPOSURE_EV,
                )
            } else {
                -ember_core::lookdev::MAX_EXPOSURE_EV
            };
            env.legacy_exposure = None;
            unit()
        }
    ));
    reg!(r.function(
        "env",
        "exposure_ev",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Float(f64::from(
                s.settings.environment.effective_exposure_ev(),
            )))
        }
    ));
    reg!(r.function(
        "env",
        "set_exposure_ev",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = finite_f32(float(a, 0)?, "exposure_ev")?;
            let env = &mut s.settings.environment;
            env.exposure_ev = v.clamp(
                -ember_core::lookdev::MAX_EXPOSURE_EV,
                ember_core::lookdev::MAX_EXPOSURE_EV,
            );
            env.legacy_exposure = None;
            unit()
        }
    ));
    reg!(r.function(
        "env",
        "bloom_intensity",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Float(f64::from(
                s.settings.environment.bloom.intensity,
            )))
        }
    ));
    reg!(r.function(
        "env",
        "set_bloom_intensity",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = finite_f32(float(a, 0)?, "bloom intensity")?.max(0.0);
            s.settings.environment.bloom.intensity = v;
            unit()
        }
    ));
    Ok(())
}

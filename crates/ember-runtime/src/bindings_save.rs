//! Spark bindings for save games (`save.*`) and preferences (`prefs.*`).
//!
//! Both modules expose the same typed key/value API (`set_int`,
//! `get_int(key, default)`, ... for int, float, bool, str, vec2 and vec3).
//! `save.*` edits a working document that is written to a named slot with
//! `save.commit(slot)` and replaced with `save.load(slot)`; `prefs.*` edits
//! the player's preferences, written with `prefs.save()`.
//!
//! Programming mistakes (invalid slot names or keys, non-finite floats) are
//! script errors. Problems with the player's disk or files (I/O failure, a
//! corrupt or truncated save) are not the script's fault: the call returns
//! `false` and the reason is logged, so a game can show "save failed" or
//! fall back to a new game.
//!
//! Reading a key as the wrong type returns the default and logs a warning
//! once per key: the stored type is file data, not code. A game update that
//! changes a value's type (a score that became a float) must not abort the
//! hook that loads an old save; the documented migration pattern is to
//! check `save.schema_version()` after `save.load` and convert keys
//! explicitly.
//!
//! Slots also carry metadata (`save.set_meta`: display name, level, play
//! time) and a commit timestamp that a load screen reads with
//! `save.slot_meta`/`save.slot_time` without loading the slot.
//!
//! Structured values are typed the same way: `set_ints(key, [int])` /
//! `get_ints(key, default)` store an array and `set_int_map(key, {str:
//! int})` / `get_int_map` a string-keyed map, for each scalar type.
//! `set_value(key, v)` / `get_value(key, default)` take a value of any
//! savable type (script structs, enums, nested arrays and maps): they are
//! generic host functions instantiated at the argument's type, converted by
//! [`crate::save_values`].

use std::collections::BTreeMap;

use ember_core::glam::{Vec2, Vec3};
use ember_core::save::{
    MAX_CONTAINER_LEN, SaveError, SaveValue, SlotInfo, StoreKind, validate_slot_name,
};
use spark::{HostRegistry, MapKey, Type, Value};

use crate::bindings::{boolean, float, int, string, unit, vec2, vec3};
use crate::save_values::{from_save, savable, to_save};
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Store {
    Save,
    Prefs,
}

impl Store {
    fn module(self) -> &'static str {
        match self {
            Store::Save => "save",
            Store::Prefs => "prefs",
        }
    }

    fn kind(self) -> StoreKind {
        match self {
            Store::Save => StoreKind::Saves,
            Store::Prefs => StoreKind::Prefs,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Int,
    Float,
    Bool,
    Str,
    Vec2,
    Vec3,
}

impl Kind {
    const ALL: [Kind; 6] = [
        Kind::Int,
        Kind::Float,
        Kind::Bool,
        Kind::Str,
        Kind::Vec2,
        Kind::Vec3,
    ];

    fn suffix(self) -> &'static str {
        match self {
            Kind::Int => "int",
            Kind::Float => "float",
            Kind::Bool => "bool",
            Kind::Str => "str",
            Kind::Vec2 => "vec2",
            Kind::Vec3 => "vec3",
        }
    }

    fn ty(self) -> Type {
        match self {
            Kind::Int => Type::Int,
            Kind::Float => Type::Float,
            Kind::Bool => Type::Bool,
            Kind::Str => Type::Str,
            Kind::Vec2 => Type::Vec2,
            Kind::Vec3 => Type::Vec3,
        }
    }

    fn read_arg(self, a: &[Value], i: usize) -> Result<SaveValue, String> {
        Ok(match self {
            Kind::Int => SaveValue::Int(int(a, i)?),
            Kind::Float => SaveValue::Float(float(a, i)?),
            Kind::Bool => SaveValue::Bool(boolean(a, i)?),
            Kind::Str => SaveValue::Str(string(a, i)?.to_string()),
            Kind::Vec2 => SaveValue::Vec2(vec2(a, i)?.to_array()),
            Kind::Vec3 => SaveValue::Vec3(vec3(a, i)?.to_array()),
        })
    }

    /// A script value of this kind as a save value (`None` for another
    /// kind).
    fn script_to_save(self, v: &Value) -> Option<SaveValue> {
        Some(match (self, v) {
            (Kind::Int, Value::Int(i)) => SaveValue::Int(*i),
            (Kind::Float, Value::Float(f)) => SaveValue::Float(*f),
            (Kind::Float, Value::Int(i)) => SaveValue::Float(*i as f64),
            (Kind::Bool, Value::Bool(b)) => SaveValue::Bool(*b),
            (Kind::Str, Value::Str(s)) => SaveValue::Str(s.to_string()),
            (Kind::Vec2, Value::Vec2(v)) => SaveValue::Vec2(v.to_array()),
            (Kind::Vec3, Value::Vec3(v)) => SaveValue::Vec3(v.to_array()),
            _ => return None,
        })
    }

    fn to_value(self, v: &SaveValue) -> Option<Value> {
        Some(match (self, v) {
            (Kind::Int, SaveValue::Int(i)) => Value::Int(*i),
            (Kind::Float, SaveValue::Float(f)) => Value::Float(*f),
            (Kind::Bool, SaveValue::Bool(b)) => Value::Bool(*b),
            (Kind::Str, SaveValue::Str(s)) => Value::str(s),
            (Kind::Vec2, SaveValue::Vec2(v)) => Value::Vec2(Vec2::from_array(*v)),
            (Kind::Vec3, SaveValue::Vec3(v)) => Value::Vec3(Vec3::from_array(*v)),
            _ => return None,
        })
    }
}

/// Which container a structured accessor reads and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// `[T]` (`set_ints`).
    List,
    /// `{str: T}` (`set_int_map`).
    Map,
}

impl Shape {
    fn name(self, kind: Kind) -> String {
        match self {
            Shape::List => format!("{}s", kind.suffix()),
            Shape::Map => format!("{}_map", kind.suffix()),
        }
    }

    fn ty(self, kind: Kind) -> Type {
        match self {
            Shape::List => Type::array(kind.ty()),
            Shape::Map => Type::map(Type::Str, kind.ty()),
        }
    }

    /// Converts a script array or map argument.
    fn read_arg(self, kind: Kind, a: &[Value], i: usize) -> Result<SaveValue, String> {
        let bad = |j: String| format!("element {j} is not a {}", kind.suffix());
        let value = a.get(i).ok_or("missing argument")?;
        match self {
            Shape::List => {
                let array = value.as_array().ok_or("expected an array")?;
                let array = array
                    .try_borrow()
                    .map_err(|_| "the array is in use".to_string())?;
                if array.len() > MAX_CONTAINER_LEN {
                    return Err(format!(
                        "a saved array holds at most {MAX_CONTAINER_LEN} elements, got {}",
                        array.len()
                    ));
                }
                let mut items = Vec::with_capacity(array.len());
                for (j, v) in array.iter().enumerate() {
                    items.push(kind.script_to_save(&v).ok_or_else(|| bad(j.to_string()))?);
                }
                Ok(SaveValue::List(items))
            }
            Shape::Map => {
                let map = value.as_map().ok_or("expected a map")?;
                let map = map
                    .try_borrow()
                    .map_err(|_| "the map is in use".to_string())?;
                if map.len() > MAX_CONTAINER_LEN {
                    return Err(format!(
                        "a saved map holds at most {MAX_CONTAINER_LEN} entries, got {}",
                        map.len()
                    ));
                }
                let mut entries = BTreeMap::new();
                for (k, v) in map.iter() {
                    let MapKey::Str(key) = k else {
                        return Err("saved maps have str keys".into());
                    };
                    let item = kind
                        .script_to_save(v)
                        .ok_or_else(|| bad(format!("{key:?}")))?;
                    entries.insert(key.to_string(), item);
                }
                Ok(SaveValue::Map(entries))
            }
        }
    }

    /// The stored value as a script value of this shape and kind (`None`
    /// if it is something else).
    fn to_value(self, kind: Kind, v: &SaveValue) -> Option<Value> {
        match (self, v) {
            (Shape::List, SaveValue::List(items)) => Some(Value::array(
                items
                    .iter()
                    .map(|i| kind.to_value(i))
                    .collect::<Option<Vec<_>>>()?,
            )),
            (Shape::Map, SaveValue::Map(entries)) => {
                let pairs = entries
                    .iter()
                    .map(|(k, v)| Some((Value::str(k), kind.to_value(v)?)))
                    .collect::<Option<Vec<_>>>()?;
                Some(Value::map(pairs))
            }
            _ => None,
        }
    }
}

fn data(s: &GameState, store: Store) -> &ember_core::save::SaveData {
    match store {
        Store::Save => &s.saves.data,
        Store::Prefs => &s.saves.prefs,
    }
}

/// A slot's summary for `save.slot_*`; I/O problems are logged and read as
/// a missing slot.
fn slot_info(s: &mut GameState, a: &[Value], what: &str) -> Result<Option<SlotInfo>, String> {
    let slot = slot(a)?.to_string();
    match s.saves.slot_info(&slot) {
        Ok(info) => Ok(info),
        Err(e) => {
            s.log
                .error("save", format!("save.{what}(\"{slot}\") failed: {e}"));
            Ok(None)
        }
    }
}

/// A typed read: the stored value converted by `convert`, or the default
/// argument when the key is missing or holds another type (with a warning
/// once per key, see the module docs).
fn get(
    s: &mut GameState,
    store: Store,
    a: &[Value],
    wanted: &str,
    convert: impl Fn(&SaveValue) -> Option<Value>,
) -> Result<Value, String> {
    let key = string(a, 0)?;
    let default = || {
        a.get(1)
            .cloned()
            .ok_or_else(|| "missing default".to_string())
    };
    let mismatch = match data(s, store).get(key) {
        None => return default(),
        Some(v) => match convert(v) {
            Some(value) => return Ok(value),
            None => describe(v),
        },
    };
    // The stored type is file data (an old save, a changed game): use the
    // default and tell the developer once.
    let key = key.to_string();
    if s.saves.first_warning_for(store.kind(), &key) {
        let m = store.module();
        s.log.warn(
            "save",
            format!(
                "{m}: key `{key}` holds a {mismatch}, not a {wanted}; using the default (migrate it, see {m}.schema_version)"
            ),
        );
    }
    default()
}

/// `get_value(key, default)`: the stored value converted to the default's
/// type, the default when the key is missing or does not match. Struct
/// fields of the wrong type are replaced by the default's and reported once
/// per key, like a mismatch of the whole value.
fn get_value(s: &mut GameState, store: Store, a: &[Value], ty: &Type) -> Result<Value, String> {
    let key = string(a, 0)?;
    let default = a.get(1).ok_or("missing default")?;
    let Some(stored) = data(s, store).get(key) else {
        return Ok(default.clone());
    };
    let (value, problem) = match from_save(stored, ty, default) {
        Some((value, replaced)) if replaced.is_empty() => return Ok(value),
        Some((value, replaced)) => (
            value,
            format!(
                "field{} {} held the wrong type; using the default's",
                if replaced.len() == 1 { "" } else { "s" },
                replaced.join(", ")
            ),
        ),
        None => (
            default.clone(),
            format!(
                "holds a {}, not a {ty}; using the default",
                describe(stored)
            ),
        ),
    };
    let key = key.to_string();
    if s.saves.first_warning_for(store.kind(), &key) {
        let m = store.module();
        s.log.warn(
            "save",
            format!("{m}: key `{key}` {problem} (migrate it, see {m}.schema_version)"),
        );
    }
    Ok(value)
}

/// A stored value's type for messages: `int`, `list of str`, `map`, ...
fn describe(v: &SaveValue) -> String {
    let element = |items: &mut dyn Iterator<Item = &SaveValue>| {
        let mut kinds: Vec<&str> = items.map(SaveValue::type_name).collect();
        kinds.sort_unstable();
        kinds.dedup();
        match kinds.as_slice() {
            [one] => format!(" of {one}"),
            [] => String::new(),
            _ => " of mixed types".to_string(),
        }
    };
    match v {
        SaveValue::List(items) => format!("list{}", element(&mut items.iter())),
        SaveValue::Map(entries) => format!("map{}", element(&mut entries.values())),
        other => other.type_name().to_string(),
    }
}

fn set(s: &mut GameState, store: Store, key: &str, value: SaveValue) -> Result<(), String> {
    match store {
        Store::Save => s.saves.data.set(key, value),
        Store::Prefs => s.saves.set_pref(key, value),
    }
    .map_err(|e| e.to_string())
}

fn slot(a: &[Value]) -> Result<&str, String> {
    let name = string(a, 0)?;
    validate_slot_name(name).map_err(|e| e.to_string())?;
    Ok(name)
}

/// Turns a storage result into the script-facing `bool`, logging failures.
fn reported(s: &mut GameState, what: &str, result: Result<bool, SaveError>) -> Value {
    match result {
        Ok(b) => Value::Bool(b),
        Err(e) => {
            s.log.error("save", format!("{what} failed: {e}"));
            Value::Bool(false)
        }
    }
}

/// Registers the bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    for store in [Store::Save, Store::Prefs] {
        register_values(r, store)?;
    }
    register_slots(r)?;
    register_prefs(r)?;
    Ok(())
}

fn register_values(r: &mut HostRegistry<GameState>, store: Store) -> Result<(), String> {
    let m = store.module();
    for kind in Kind::ALL {
        reg!(r.function(
            m,
            &format!("set_{}", kind.suffix()),
            &[Type::Str, kind.ty()],
            Type::Unit,
            move |s: &mut GameState, a: &[Value]| {
                let key = string(a, 0)?.to_string();
                let value = kind.read_arg(a, 1)?;
                set(s, store, &key, value)?;
                unit()
            }
        ));
        reg!(r.function(
            m,
            &format!("get_{}", kind.suffix()),
            &[Type::Str, kind.ty()],
            kind.ty(),
            move |s: &mut GameState, a: &[Value]| {
                get(s, store, a, kind.suffix(), |v| kind.to_value(v))
            }
        ));
        for shape in [Shape::List, Shape::Map] {
            let name = shape.name(kind);
            reg!(r.function(
                m,
                &format!("set_{name}"),
                &[Type::Str, shape.ty(kind)],
                Type::Unit,
                move |s: &mut GameState, a: &[Value]| {
                    let key = string(a, 0)?.to_string();
                    let value = shape.read_arg(kind, a, 1)?;
                    set(s, store, &key, value)?;
                    unit()
                }
            ));
            let wanted = match shape {
                Shape::List => format!("list of {}", kind.suffix()),
                Shape::Map => format!("map of {}", kind.suffix()),
            };
            reg!(r.function(
                m,
                &format!("get_{name}"),
                &[Type::Str, shape.ty(kind)],
                shape.ty(kind),
                move |s: &mut GameState, a: &[Value]| {
                    get(s, store, a, &wanted, |v| shape.to_value(kind, v))
                }
            ));
        }
    }
    reg!(r.generic_function(
        m,
        "set_value",
        &[Some(Type::Str), None],
        Some(Type::Unit),
        savable,
        move |s: &mut GameState, a: &[Value], ty: &Type| {
            let key = string(a, 0)?.to_string();
            let value = to_save(a.get(1).ok_or("missing value")?, ty)
                .map_err(|e| format!("{}.set_value(\"{key}\"): {e}", store.module()))?;
            set(s, store, &key, value)?;
            unit()
        }
    ));
    reg!(r.generic_function(
        m,
        "get_value",
        &[Some(Type::Str), None],
        None,
        savable,
        move |s: &mut GameState, a: &[Value], ty: &Type| { get_value(s, store, a, ty) }
    ));
    reg!(r.function(
        m,
        "has",
        &[Type::Str],
        Type::Bool,
        move |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(data(s, store).get(string(a, 0)?).is_some()))
        }
    ));
    reg!(r.function(
        m,
        "type_of",
        &[Type::Str],
        Type::Str,
        move |s: &mut GameState, a: &[Value]| {
            Ok(Value::str(
                data(s, store)
                    .get(string(a, 0)?)
                    .map_or("", |v| v.type_name()),
            ))
        }
    ));
    reg!(r.function(
        m,
        "remove",
        &[Type::Str],
        Type::Bool,
        move |s: &mut GameState, a: &[Value]| {
            let key = string(a, 0)?.to_string();
            Ok(Value::Bool(match store {
                Store::Save => s.saves.data.remove(&key),
                Store::Prefs => s.saves.remove_pref(&key),
            }))
        }
    ));
    reg!(r.function(
        m,
        "keys",
        &[],
        Type::array(Type::Str),
        move |s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                data(s, store)
                    .keys()
                    .iter()
                    .map(|k| Value::str(k))
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        m,
        "schema_version",
        &[],
        Type::Int,
        move |s: &mut GameState, _a: &[Value]| { Ok(Value::Int(data(s, store).schema_version())) }
    ));
    reg!(r.function(
        m,
        "set_schema_version",
        &[Type::Int],
        Type::Unit,
        move |s: &mut GameState, a: &[Value]| {
            let version = int(a, 0)?;
            match store {
                Store::Save => s.saves.data.set_schema_version(version),
                Store::Prefs => {
                    let r = s.saves.prefs.set_schema_version(version);
                    s.saves.mark_prefs_dirty();
                    r
                }
            }
            .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        m,
        "clear",
        &[],
        Type::Unit,
        move |s: &mut GameState, _a: &[Value]| {
            match store {
                Store::Save => s.saves.data.clear(),
                Store::Prefs => {
                    for k in s.saves.prefs.keys() {
                        s.saves.remove_pref(&k);
                    }
                }
            }
            unit()
        }
    ));
    Ok(())
}

fn register_slots(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "save",
        "commit",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let slot = slot(a)?.to_string();
            let result = s.saves.commit(&slot).map(|()| true);
            // `save.last_error` covers synchronous commits too.
            match &result {
                Ok(_) => s.save_error.clear(),
                Err(e) => s.save_error = format!("{slot}: {e}"),
            }
            Ok(reported(s, &format!("save.commit(\"{slot}\")"), result))
        }
    ));
    reg!(r.function(
        "save",
        "commit_async",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let slot = slot(a)?.to_string();
            let result = s.saves.commit_async(&slot).map(|()| true);
            Ok(reported(
                s,
                &format!("save.commit_async(\"{slot}\")"),
                result,
            ))
        }
    ));
    reg!(r.function(
        "save",
        "is_saving",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Bool(s.saves.pending_commits() > 0)) }
    ));
    reg!(r.function(
        "save",
        "is_committing",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let slot = slot(a)?.to_string();
            let result = s.saves.is_committing(&slot);
            Ok(reported(
                s,
                &format!("save.is_committing(\"{slot}\")"),
                result,
            ))
        }
    ));
    reg!(r.function(
        "save",
        "last_error",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::str(&s.save_error)) }
    ));
    reg!(r.function(
        "save",
        "set_meta",
        &[Type::Str, Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let (key, value) = (string(a, 0)?.to_string(), string(a, 1)?.to_string());
            s.saves
                .data
                .set_meta(&key, &value)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "save",
        "get_meta",
        &[Type::Str, Type::Str],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let key = string(a, 0)?;
            Ok(Value::str(s.saves.data.meta(key).unwrap_or(string(a, 1)?)))
        }
    ));
    reg!(r.function(
        "save",
        "remove_meta",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let key = string(a, 0)?.to_string();
            Ok(Value::Bool(s.saves.data.remove_meta(&key)))
        }
    ));
    reg!(r.function(
        "save",
        "slot_meta",
        &[Type::Str, Type::Str, Type::Str],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let info = slot_info(s, a, "slot_meta")?;
            let key = string(a, 1)?;
            let value = info.as_ref().and_then(|i| i.meta.get(key));
            Ok(Value::str(value.map_or(string(a, 2)?, String::as_str)))
        }
    ));
    reg!(r.function(
        "save",
        "slot_time",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let info = slot_info(s, a, "slot_time")?;
            Ok(Value::Int(info.map_or(0, |i| {
                i64::try_from(i.saved_at).unwrap_or(i64::MAX)
            })))
        }
    ));
    reg!(r.function(
        "save",
        "slot_size",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let info = slot_info(s, a, "slot_size")?;
            Ok(Value::Int(
                info.map_or(0, |i| i64::try_from(i.size).unwrap_or(i64::MAX)),
            ))
        }
    ));
    reg!(r.function(
        "save",
        "slot_version",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let info = slot_info(s, a, "slot_version")?;
            Ok(Value::Int(info.map_or(-1, |i| i.schema_version)))
        }
    ));
    reg!(r.function(
        "save",
        "load",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let slot = slot(a)?.to_string();
            let result = s.saves.load(&slot);
            Ok(reported(s, &format!("save.load(\"{slot}\")"), result))
        }
    ));
    reg!(r.function(
        "save",
        "exists",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let slot = slot(a)?.to_string();
            let result = s.saves.exists(&slot);
            Ok(reported(s, &format!("save.exists(\"{slot}\")"), result))
        }
    ));
    reg!(r.function(
        "save",
        "delete",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let slot = slot(a)?.to_string();
            let result = s.saves.delete(&slot);
            Ok(reported(s, &format!("save.delete(\"{slot}\")"), result))
        }
    ));
    reg!(r.function(
        "save",
        "list",
        &[],
        Type::array(Type::Str),
        |s: &mut GameState, _a: &[Value]| {
            match s.saves.list() {
                Ok(slots) => Ok(Value::array(slots.iter().map(|n| Value::str(n)).collect())),
                Err(e) => {
                    s.log.error("save", format!("save.list() failed: {e}"));
                    Ok(Value::array(Vec::new()))
                }
            }
        }
    ));
    Ok(())
}

fn register_prefs(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "prefs",
        "save",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| {
            let result = s.saves.save_prefs().map(|()| true);
            Ok(reported(s, "prefs.save()", result))
        }
    ));
    reg!(r.function(
        "prefs",
        "reload",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| {
            let result = s.saves.reload_prefs().map(|()| true);
            Ok(reported(s, "prefs.reload()", result))
        }
    ));
    Ok(())
}

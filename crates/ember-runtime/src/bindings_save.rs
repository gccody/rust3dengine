//! Spark bindings for save games (`save.*`) and preferences (`prefs.*`).
//!
//! Both modules expose the same typed key/value API (`set_int`,
//! `get_int(key, default)`, ... for int, float, bool, str, vec2 and vec3).
//! `save.*` edits a working document that is written to a named slot with
//! `save.commit(slot)` and replaced with `save.load(slot)`; `prefs.*` edits
//! the player's preferences, written with `prefs.save()`.
//!
//! Programming mistakes (invalid slot names or keys, non-finite floats,
//! reading a key as the wrong type) are script errors. Problems with the
//! player's disk or files (I/O failure, a corrupt or truncated save) are
//! not the script's fault: the call returns `false` and the reason is
//! logged, so a game can show "save failed" or fall back to a new game.

use ember_core::glam::{Vec2, Vec3};
use ember_core::save::{SaveError, SaveValue, validate_slot_name};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{boolean, float, int, string, unit, vec2, vec3};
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

fn data(s: &GameState, store: Store) -> &ember_core::save::SaveData {
    match store {
        Store::Save => &s.saves.data,
        Store::Prefs => &s.saves.prefs,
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
                let key = string(a, 0)?;
                match data(s, store).get(key) {
                    None => a
                        .get(1)
                        .cloned()
                        .ok_or_else(|| "missing default".to_string()),
                    Some(v) => kind.to_value(v).ok_or_else(|| {
                        format!(
                            "{}: key `{key}` holds a {}, not a {} (use {}.get_{})",
                            store.module(),
                            v.type_name(),
                            kind.suffix(),
                            store.module(),
                            v.type_name()
                        )
                    }),
                }
            }
        ));
    }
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
            Ok(reported(s, &format!("save.commit(\"{slot}\")"), result))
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

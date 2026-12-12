//! Data assets in scripts (`data.*`) and the conversion between their
//! plain file values and script values.
//!
//! A data asset (`.data.ron`, see [`ember_core::data_asset`]) holds the
//! values of a script `struct`; `data.load<Item>("items/sword.data.ron")`
//! returns them as an `Item`. The call names the struct (a generic host
//! function whose `T` is only in its result), so the compiler checks every
//! use of the result, and the host builds the value from the struct type it
//! receives. Values are read leniently, like save games
//! ([`crate::save_values`]): a field the file lacks, or holds with the wrong
//! type, takes the struct's declared default (the second is logged once per
//! file), extra fields are ignored, so a struct can change after its data
//! exists.
//!
//! Parsed files are cached per game and watched: when a file changes during
//! Play (the editor's inspector, a text editor, a tool), the cache drops it
//! and every script's `on_data_changed(path)` hook runs, so a script that
//! keeps an item's values loads them again and a designer sees the change
//! without restarting. Packed games never change.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use ember_core::data_asset::{DataAsset, DataValue, data_path, is_data_path, parse_data_asset};
use ember_core::save::SaveValue;
use spark::types::StructType;
use spark::{HostRegistry, Type, Value};

use crate::bindings::string;
use crate::save_values::{from_save, savable, to_save};
use crate::state::GameState;

/// The hook scripts get when a data asset they loaded changed.
pub const DATA_CHANGED_HOOK: &str = "on_data_changed";

/// Most data assets one game keeps parsed.
const MAX_CACHED: usize = 4096;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// Parsed data assets of a running game (see the module docs).
#[derive(Debug, Default)]
pub struct DataCache {
    files: BTreeMap<String, Rc<DataAsset>>,
    /// Files whose wrong-typed fields were already reported.
    warned: BTreeSet<String>,
}

impl DataCache {
    /// Forgets `path` (it changed); returns whether it was loaded.
    pub fn invalidate(&mut self, path: &str) -> bool {
        self.warned.remove(path);
        self.files.remove(path).is_some()
    }

    /// Whether `path` was loaded by a script.
    #[must_use]
    pub fn is_loaded(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }
}

/// `generic_function` filter of `data.load`: a struct that data can hold.
fn loadable(ty: &Type) -> Result<(), String> {
    match ty {
        Type::Struct(_) => savable(ty).map_err(|why| format!("a data asset cannot hold it: {why}")),
        _ => Err("a data asset holds a struct: name the struct its file follows (`data.load<Item>(path)`)".into()),
    }
}

/// The value of struct `ty` with every field at its declared default.
#[must_use]
pub fn default_struct(ty: &Rc<StructType>) -> Value {
    let fields: Vec<Value> = ty
        .fields()
        .iter()
        .map(|f| f.default().deep_clone())
        .collect();
    Value::new_struct(ty, &fields).unwrap_or(Value::Unit)
}

/// The values of a data asset as a script value of struct `ty`: missing
/// fields, and fields holding the wrong type, take their declared defaults.
/// Returns the value and the fields (paths like `.stats.hp`) that were
/// replaced because of their type.
#[must_use]
pub fn to_script(
    values: &BTreeMap<String, DataValue>,
    ty: &Rc<StructType>,
) -> (Value, Vec<String>) {
    let default = default_struct(ty);
    let mut map = BTreeMap::new();
    let mut bad = Vec::new();
    for (k, v) in values {
        match v.to_save() {
            Ok(s) => {
                map.insert(k.clone(), s);
            }
            Err(_) => bad.push(format!(".{k}")),
        }
    }
    match from_save(&SaveValue::Map(map), &Type::Struct(Rc::clone(ty)), &default) {
        Some((v, replaced)) => {
            bad.extend(replaced);
            (v, bad)
        }
        None => (default, bad),
    }
}

/// One value of type `ty` from its plain form, or `None` when it does not
/// fit the type (an int field given text, a vec3 given two numbers).
#[must_use]
pub fn value_from_data(v: &DataValue, ty: &Type) -> Option<Value> {
    let stored = v.to_save().ok()?;
    let default = ty.default_value();
    let (value, replaced) = from_save(&stored, ty, &default)?;
    replaced.is_empty().then_some(value)
}

/// A script value of type `ty` in its plain form (vectors as lists of
/// numbers, enums by variant name).
///
/// # Errors
/// The value holds an entity or a function, or is too large.
pub fn value_to_data(v: &Value, ty: &Type) -> Result<DataValue, String> {
    to_save(v, ty).map(|s| DataValue::from_save(&s))
}

/// Reads (or takes from the cache) the data asset at `path`.
fn read_asset(s: &mut GameState, path: &str) -> Result<Rc<DataAsset>, String> {
    if let Some(a) = s.data.files.get(path) {
        return Ok(Rc::clone(a));
    }
    let text = s
        .assets
        .read_string(path)
        .map_err(|e| format!("data asset `{path}`: {e}"))?;
    let asset = Rc::new(parse_data_asset(&text).map_err(|e| format!("data asset `{path}`: {e}"))?);
    if s.data.files.len() >= MAX_CACHED {
        s.data.files.clear();
    }
    s.data.files.insert(path.to_string(), Rc::clone(&asset));
    let assets = s.assets.clone();
    s.asset_watch.watch(assets.as_ref(), path);
    Ok(asset)
}

fn load(s: &mut GameState, a: &[Value], ty: &Type) -> Result<Value, String> {
    let Type::Struct(st) = ty else {
        return Err("data.load needs a struct type".into());
    };
    let path = data_path(string(a, 0)?).map_err(|e| e.to_string())?;
    let asset = read_asset(s, &path)?;
    if asset.schema != st.name() {
        return Err(format!(
            "`{path}` holds a `{}` (declared in {}), not a `{}`",
            asset.schema,
            asset.script,
            st.name()
        ));
    }
    let (value, replaced) = to_script(&asset.values, st);
    if !replaced.is_empty() && s.data.warned.insert(path.clone()) {
        s.log.warn(
            &path,
            format!(
                "{} {} not of the type `{}` declares, so {} the default: {}",
                if replaced.len() == 1 {
                    "field"
                } else {
                    "fields"
                },
                if replaced.len() == 1 { "is" } else { "are" },
                st.name(),
                if replaced.len() == 1 {
                    "it takes"
                } else {
                    "they take"
                },
                replaced.join(", ")
            ),
        );
    }
    Ok(value)
}

/// Registers `data.load`, `data.exists`, `data.list` and the
/// `on_data_changed` hook.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.generic_function("data", "load", &[Some(Type::Str)], None, loadable, load));
    reg!(r.function(
        "data",
        "exists",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let ok = data_path(string(a, 0)?).is_ok_and(|p| s.assets.exists(&p));
            Ok(Value::Bool(ok))
        }
    ));
    reg!(r.function(
        "data",
        "list",
        &[Type::Str],
        Type::array(Type::Str),
        |s: &mut GameState, a: &[Value]| {
            let folder = string(a, 0)?.trim_matches('/');
            let prefix = if folder.is_empty() {
                String::new()
            } else {
                let f = ember_core::assets::normalize_path(folder)
                    .map_err(|_| format!("`{folder}` is not a project folder"))?;
                format!("{f}/")
            };
            let list: Vec<Value> = s
                .assets
                .list()
                .into_iter()
                .filter(|p| p.starts_with(&prefix) && is_data_path(p))
                .map(|p| Value::str(&p))
                .collect();
            Ok(Value::array(list))
        }
    ));
    reg!(r.hook(DATA_CHANGED_HOOK, &[Type::Str]));
    Ok(())
}

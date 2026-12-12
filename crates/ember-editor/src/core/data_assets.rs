//! Data assets in the editor: the structs that can be their schema, new
//! files from a struct, and typed field edits (see
//! [`ember_runtime::core::data_asset`] for the file and `data.load` for the
//! game side).
//!
//! The editor never trusts a file's values: every edit is converted to the
//! field's type through the same reader the game uses
//! ([`ember_runtime::bindings_data::value_from_data`]) and written back in
//! its plain form, so what the inspector shows is what `data.load` returns.
//! A field set to its declared default is removed from the file (it then
//! follows the struct's default, like an unmodified prefab property), and
//! edits of one field made in quick succession (a dragged number) are one
//! undo step.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ember_runtime::bindings_data::{default_struct, to_script, value_from_data, value_to_data};
use ember_runtime::core::data_asset::{
    DataAsset, DataValue, data_asset_to_ron, data_path, parse_data_asset,
};
use serde_json::{Value as Json, json};
use spark::Type;
use spark::types::StructType;

use super::{EditorCore, EditorResult, invalid};
use crate::history::{Change, FileChange};

/// Edits of one field this close together are one undo step.
pub const COALESCE: Duration = Duration::from_millis(1000);

/// The last coalescable data edit: its undo step, file, field and time.
#[derive(Clone, Debug)]
pub(crate) struct LastDataEdit {
    step: u64,
    path: String,
    field: String,
    at: Instant,
}

/// A data asset as the inspector shows it.
#[derive(Clone, Debug)]
pub struct DataAssetView {
    /// The file.
    pub asset: DataAsset,
    /// The schema struct, when its script compiles and declares it.
    pub schema: Option<Rc<StructType>>,
    /// The values as `data.load` returns them (defaults filled in).
    pub value: Option<spark::Value>,
    /// What is wrong: a missing schema, fields of the wrong type, values for
    /// fields the struct no longer has.
    pub problems: Vec<String>,
}

/// Whether values of `ty` can be stored in a data asset (no entities or
/// function values).
pub fn storable(ty: &Type) -> bool {
    match ty {
        Type::Entity | Type::Unit | Type::Func(_) => false,
        Type::Array(e) => storable(e),
        Type::Map(kv) => storable(&kv.0) && storable(&kv.1),
        Type::Struct(s) => s.fields().iter().all(|f| storable(f.ty())),
        Type::Enum(e) => e.variants().iter().all(|v| v.fields().iter().all(storable)),
        _ => true,
    }
}

/// A type described for RPC clients: `{"type": "int"}`, enums with their
/// variants, structs with their fields, arrays with their element.
pub fn type_json(ty: &Type, asset: Option<&str>) -> Json {
    let mut j = json!({"type": ty.to_string()});
    if let Some(a) = asset {
        j["asset"] = json!(a);
    }
    match ty {
        Type::Enum(e) => {
            j["variants"] = e
                .variants()
                .iter()
                .map(|v| {
                    json!({
                        "name": v.name(),
                        "values": v.fields().iter().map(|t| type_json(t, None)).collect::<Vec<_>>(),
                    })
                })
                .collect();
        }
        Type::Struct(s) => j["fields"] = fields_json(s),
        Type::Array(e) => j["element"] = type_json(e, None),
        Type::Map(kv) => {
            j["key"] = type_json(&kv.0, None);
            j["value"] = type_json(&kv.1, None);
        }
        _ => {}
    }
    j
}

/// The fields of a struct for RPC clients, with their defaults.
pub fn fields_json(s: &StructType) -> Json {
    s.fields()
        .iter()
        .map(|f| {
            let mut j = type_json(f.ty(), f.asset());
            j["name"] = json!(f.name());
            j["default"] = value_to_data(f.default(), f.ty()).map_or(Json::Null, |d| d.to_json());
            j
        })
        .collect()
}

impl EditorCore {
    /// The structs of the project's game scripts that data assets can
    /// follow (script path, struct), by script and name. Structs holding
    /// entities or functions are left out (they cannot be stored), and so
    /// are editor plugins' (they do not ship with the game).
    pub fn data_schemas(&self) -> Vec<(String, Rc<StructType>)> {
        use ember_runtime::core::assets::AssetSource;
        let mut out = Vec::new();
        for path in self.assets.list() {
            if !path.ends_with(".spk")
                || !ember_runtime::export::is_packable(&path)
                || path.split('/').any(|s| s.starts_with('.'))
            {
                continue;
            }
            for s in self.script_structs(&path) {
                if storable(&Type::Struct(Rc::clone(&s))) {
                    out.push((path.clone(), s));
                }
            }
        }
        out
    }

    /// The struct types script `path` declares (none when it does not
    /// compile). Cached with [`EditorCore::script_exports`].
    pub fn script_structs(&self, path: &str) -> Vec<Rc<StructType>> {
        let _ = self.script_exports(path);
        self.export_cache
            .borrow()
            .get(path)
            .map(|c| c.structs.clone())
            .unwrap_or_default()
    }

    /// The struct `name` of script `script`.
    ///
    /// # Errors
    /// The script does not compile or declares no such struct.
    pub fn data_schema(&self, script: &str, name: &str) -> EditorResult<Rc<StructType>> {
        let structs = self.script_structs(script);
        if let Some(s) = structs.iter().find(|s| s.name() == name) {
            return Ok(Rc::clone(s));
        }
        use ember_runtime::core::assets::AssetSource;
        if !self.assets.exists(script) {
            return Err(invalid(format!("script `{script}` does not exist")));
        }
        if structs.is_empty() && !self.check_script_file(script) {
            return Err(invalid(format!(
                "`{script}` has errors: fix them to edit its data"
            )));
        }
        let names: Vec<&str> = structs.iter().map(|s| s.name()).collect();
        Err(invalid(if names.is_empty() {
            format!("`{script}` declares no struct `{name}`")
        } else {
            format!(
                "`{script}` declares no struct `{name}` (it has {})",
                names.join(", ")
            )
        }))
    }

    /// Whether `script` compiles.
    fn check_script_file(&self, script: &str) -> bool {
        use ember_runtime::core::assets::AssetSource;
        self.assets
            .read_string(script)
            .is_ok_and(|src| self.check_script_source(script, &src).is_empty())
    }

    /// Reads a data asset file.
    ///
    /// # Errors
    /// A bad path, a missing or malformed file.
    pub fn read_data_asset(&self, path: &str) -> EditorResult<DataAsset> {
        use ember_runtime::core::assets::AssetSource;
        let path = data_path(path).map_err(|e| invalid(e.to_string()))?;
        let text = self
            .assets
            .read_string(&path)
            .map_err(|e| invalid(format!("{path}: {e}")))?;
        parse_data_asset(&text).map_err(|e| invalid(format!("{path}: {e}")))
    }

    /// A data asset with its schema, its values as the game reads them and
    /// what is wrong with it.
    ///
    /// # Errors
    /// The file cannot be read.
    pub fn data_asset_view(&self, path: &str) -> EditorResult<DataAssetView> {
        let asset = self.read_data_asset(path)?;
        let mut problems = Vec::new();
        let schema = match self.data_schema(&asset.script, &asset.schema) {
            Ok(s) => Some(s),
            Err(e) => {
                problems.push(e.to_string());
                None
            }
        };
        let value = schema.as_ref().map(|s| {
            let (v, replaced) = to_script(&asset.values, s);
            for r in replaced {
                problems.push(format!(
                    "`{}` does not hold a value of its type; it reads as the default",
                    r.trim_start_matches('.')
                ));
            }
            for k in asset.values.keys() {
                if !s.fields().iter().any(|f| f.name() == k) {
                    problems.push(format!(
                        "`{k}` is not a field of `{}` (any more); it is ignored",
                        s.name()
                    ));
                }
            }
            v
        });
        Ok(DataAssetView {
            asset,
            schema,
            value,
            problems,
        })
    }

    /// Creates a data asset of struct `schema` in `script` with every field
    /// at its default. Returns the normalized path.
    ///
    /// # Errors
    /// A bad path, an existing file, a script without that struct, or a
    /// struct holding entities or functions.
    pub fn create_data_asset(
        &mut self,
        path: &str,
        script: &str,
        schema: &str,
    ) -> EditorResult<String> {
        use ember_runtime::core::assets::AssetSource;
        let path = data_path(path).map_err(|e| invalid(e.to_string()))?;
        if self.assets.exists(&path) {
            return Err(invalid(format!("`{path}` already exists")));
        }
        let script = ember_runtime::core::assets::normalize_path(script)
            .map_err(|e| invalid(e.to_string()))?;
        let st = self.data_schema(&script, schema)?;
        if !storable(&Type::Struct(Rc::clone(&st))) {
            return Err(invalid(format!(
                "`{schema}` holds entities or functions, which data assets cannot store"
            )));
        }
        let asset = DataAsset::new(&script, schema);
        let text = data_asset_to_ron(&asset).map_err(|e| invalid(e.to_string()))?;
        self.write_asset_text(&path, &text)?;
        self.log
            .info("editor", format!("created data asset {path} ({schema})"));
        Ok(path)
    }

    /// Sets fields of a data asset: each value is converted to its field's
    /// type (an int field takes `3`, a vec3 field `[1, 2, 3]`, an enum
    /// field the variant's name); `None` resets a field to its declared
    /// default, as does a value equal to it. One undo step; with
    /// `coalesce`, quick successive edits of the same single field extend
    /// the previous step. Returns the field values as written.
    ///
    /// # Errors
    /// The file or its schema cannot be read, a field does not exist, or a
    /// value does not fit its field (nothing is written then).
    pub fn set_data_fields(
        &mut self,
        path: &str,
        fields: &BTreeMap<String, Option<DataValue>>,
        coalesce: bool,
    ) -> EditorResult<BTreeMap<String, DataValue>> {
        use ember_runtime::core::assets::AssetSource;
        let path = data_path(path).map_err(|e| invalid(e.to_string()))?;
        let mut asset = self.read_data_asset(&path)?;
        let st = self.data_schema(&asset.script, &asset.schema)?;
        for (name, value) in fields {
            let Some(f) = st.fields().iter().find(|f| f.name() == name) else {
                let names: Vec<&str> = st.fields().iter().map(|f| f.name()).collect();
                return Err(invalid(format!(
                    "`{}` has no field `{name}` (its fields: {})",
                    st.name(),
                    names.join(", ")
                )));
            };
            let Some(value) = value else {
                asset.values.remove(name);
                continue;
            };
            let typed = value_from_data(value, f.ty()).ok_or_else(|| {
                invalid(format!(
                    "`{name}` is a `{}`: {} is not one",
                    f.asset().map_or_else(|| f.ty().to_string(), str::to_string),
                    serde_json::to_string(&value.to_json()).unwrap_or_default()
                ))
            })?;
            if &typed == f.default() {
                asset.values.remove(name);
            } else {
                let plain = value_to_data(&typed, f.ty()).map_err(invalid)?;
                asset.values.insert(name.clone(), plain);
            }
        }
        let text = data_asset_to_ron(&asset).map_err(|e| invalid(e.to_string()))?;
        let before = self.assets.read(&path).ok();
        if before.as_deref() == Some(text.as_bytes()) {
            return Ok(asset.values);
        }
        self.write_asset_text(&path, &text)?;
        // A running game uses the new values at once.
        if let Some(play) = &mut self.play {
            play.sim.data_asset_changed(&path);
        }
        let single = (fields.len() == 1)
            .then(|| fields.keys().next().cloned())
            .flatten();
        let amended = coalesce
            && single.as_ref().is_some_and(|field| {
                self.last_data_edit.as_ref().is_some_and(|l| {
                    l.path == path && &l.field == field && l.at.elapsed() < COALESCE
                })
            })
            && self.last_data_edit.as_ref().is_some_and(|l| {
                self.history
                    .amend_last_file(l.step, &path, Some(text.clone().into_bytes()))
            });
        if !amended {
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            let label = match &single {
                Some(f) => format!("Edit {f} of {name}"),
                None => format!("Edit {name}"),
            };
            let file = FileChange {
                path: path.clone(),
                before,
                after: Some(text.into_bytes()),
            };
            if let Some(change) = Change::files_only(label, vec![file]) {
                self.history.push(change);
            }
        }
        self.last_data_edit = match (single, self.history.last_id()) {
            (Some(field), Some(step)) if coalesce => {
                let at = Instant::now();
                Some(LastDataEdit {
                    step,
                    path: path.clone(),
                    field,
                    at,
                })
            }
            _ => None,
        };
        Ok(asset.values)
    }

    /// The JSON of a data asset for RPC clients: schema, fields with types
    /// and defaults, the stored values, the values as the game reads them,
    /// and problems.
    ///
    /// # Errors
    /// The file cannot be read.
    pub fn data_asset_json(&self, path: &str) -> EditorResult<Json> {
        let view = self.data_asset_view(path)?;
        let stored: serde_json::Map<String, Json> = view
            .asset
            .values
            .iter()
            .map(|(k, v)| (k.clone(), v.to_json()))
            .collect();
        let (fields, values) = match (&view.schema, &view.value) {
            (Some(s), Some(v)) => (
                fields_json(s),
                value_to_data(v, &Type::Struct(Rc::clone(s))).map_or(Json::Null, |d| d.to_json()),
            ),
            _ => (Json::Null, Json::Null),
        };
        Ok(json!({
            "path": data_path(path).map_err(|e| invalid(e.to_string()))?,
            "script": view.asset.script,
            "schema": view.asset.schema,
            "fields": fields,
            "stored": stored,
            "values": values,
            "problems": view.problems,
        }))
    }
}

/// The default value of struct `s` (every field at its declared default).
pub fn defaults(s: &Rc<StructType>) -> spark::Value {
    default_struct(s)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ember_runtime::core::data_asset::DataValue;

    use crate::core::EditorCore;

    #[test]
    fn quick_edits_of_one_field_are_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script(
            "scripts/s.spk",
            "struct Stats { hp: int = 1, speed: float = 2.0 }",
            false,
        )
        .unwrap();
        let path = core
            .create_data_asset("data/a.data.ron", "scripts/s.spk", "Stats")
            .unwrap();
        let before = core.history.undo_len();
        let set = |core: &mut EditorCore, f: &str, v: DataValue, coalesce: bool| {
            core.set_data_fields(&path, &BTreeMap::from([(f.to_string(), Some(v))]), coalesce)
                .unwrap()
        };
        for hp in 2..6 {
            set(&mut core, "hp", DataValue::Int(hp), true);
        }
        assert_eq!(core.history.undo_len(), before + 1, "a drag is one step");
        set(&mut core, "speed", DataValue::Int(3), true);
        assert_eq!(
            core.history.undo_len(),
            before + 2,
            "another field, another step"
        );
        let stored = set(&mut core, "speed", DataValue::Float(4.5), false);
        assert_eq!(
            core.history.undo_len(),
            before + 3,
            "RPC edits are steps of their own"
        );
        assert_eq!(stored["speed"], DataValue::Float(4.5));
        core.undo().unwrap();
        core.undo().unwrap();
        core.undo().unwrap();
        let asset = core.read_data_asset(&path).unwrap();
        assert!(asset.values.is_empty(), "{asset:?}");
        // Redo of the drag gives its last value.
        core.redo().unwrap();
        let asset = core.read_data_asset(&path).unwrap();
        assert_eq!(asset.values["hp"], DataValue::Int(5));
    }
}

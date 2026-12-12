//! Data assets: typed data files whose shape is a Spark `struct` (Unity's
//! ScriptableObject, Godot's custom `Resource`).
//!
//! Games keep item definitions, enemy stats, level tables and dialogue in
//! data rather than in code, so designers can tune them in the editor
//! without touching scripts. A data asset names the struct that is its
//! schema (`schema` in the script `script`) and holds a value per field:
//!
//! ```ron
//! (
//!   script: "scripts/items.spk",
//!   schema: "Item",
//!   values: {
//!     "name": "Sword",
//!     "damage": 12,
//!     "tint": [1.0, 0.8, 0.2],
//!     "rarity": "Rare",
//!   },
//! )
//! ```
//!
//! Values are plain RON (numbers, strings, booleans, lists, maps) so the
//! files read well in a diff and can be written by hand or by tools; the
//! struct gives them their types when a script loads the file
//! (`data.load<Item>("items/sword.data.ron")`) or the editor shows it.
//! This module only stores the file; the conversion by type lives with the
//! script runtime. Fields a file lacks take the struct's declared
//! defaults, so a struct can gain fields after its data files exist.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::save::{MAX_CONTAINER_LEN, MAX_STRING_VALUE, MAX_VALUE_DEPTH, SaveValue};

/// File name ending of data assets.
pub const DATA_EXTENSION: &str = ".data.ron";

/// Largest data asset file read.
pub const MAX_DATA_BYTES: usize = 4 * 1024 * 1024;

/// What can go wrong reading or writing a data asset.
#[derive(Debug, Error, PartialEq)]
pub enum DataAssetError {
    /// The path is not a project path ending in `.data.ron`.
    #[error("`{0}` is not a data asset path (a project path ending in {DATA_EXTENSION})")]
    BadPath(String),
    /// The file is larger than [`MAX_DATA_BYTES`].
    #[error("the data file is too large ({0} bytes, at most {MAX_DATA_BYTES})")]
    TooLarge(usize),
    /// The text is not a data asset.
    #[error("not a data asset: {0}")]
    Parse(String),
    /// The schema names no struct, or the values break a limit.
    #[error("{0}")]
    Invalid(String),
}

/// A field value as the file holds it: plain data, typed by the schema.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DataValue {
    /// `true` / `false`.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A number with a fraction (`2.0`).
    Float(f64),
    /// Text, also enum variants without values, file paths.
    Str(String),
    /// Arrays, vectors (`[x, y, z]`), quaternions (`[x, y, z, w]`).
    List(Vec<DataValue>),
    /// Nested structs, maps, enum variants with values (`{"variant":
    /// "Hit", "values": [3]}`).
    Map(BTreeMap<String, DataValue>),
}

impl DataValue {
    /// The value as a save value (the form the script runtime converts by
    /// type).
    ///
    /// # Errors
    /// The value nests deeper than [`MAX_VALUE_DEPTH`], or a list, map or
    /// string is too long, or a float is not finite.
    pub fn to_save(&self) -> Result<SaveValue, DataAssetError> {
        self.to_save_at(1)
    }

    fn to_save_at(&self, depth: usize) -> Result<SaveValue, DataAssetError> {
        let invalid = |m: String| Err(DataAssetError::Invalid(m));
        Ok(match self {
            DataValue::Bool(b) => SaveValue::Bool(*b),
            DataValue::Int(i) => SaveValue::Int(*i),
            DataValue::Float(f) if f.is_finite() => SaveValue::Float(*f),
            DataValue::Float(f) => return invalid(format!("{f} is not a finite number")),
            DataValue::Str(s) if s.len() <= MAX_STRING_VALUE => SaveValue::Str(s.clone()),
            DataValue::Str(s) => {
                return invalid(format!(
                    "a text of {} bytes (at most {MAX_STRING_VALUE})",
                    s.len()
                ));
            }
            DataValue::List(_) | DataValue::Map(_) if depth > MAX_VALUE_DEPTH => {
                return invalid(format!("values nest deeper than {MAX_VALUE_DEPTH} levels"));
            }
            DataValue::List(items) if items.len() <= MAX_CONTAINER_LEN => SaveValue::List(
                items
                    .iter()
                    .map(|v| v.to_save_at(depth + 1))
                    .collect::<Result<_, _>>()?,
            ),
            DataValue::Map(entries) if entries.len() <= MAX_CONTAINER_LEN => SaveValue::Map(
                entries
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), v.to_save_at(depth + 1)?)))
                    .collect::<Result<_, DataAssetError>>()?,
            ),
            DataValue::List(_) | DataValue::Map(_) => {
                return invalid(format!(
                    "a list or map of more than {MAX_CONTAINER_LEN} entries"
                ));
            }
        })
    }

    /// The plain form of a save value: vectors become lists of numbers.
    #[must_use]
    pub fn from_save(v: &SaveValue) -> DataValue {
        match v {
            SaveValue::Int(i) => DataValue::Int(*i),
            SaveValue::Float(f) => DataValue::Float(*f),
            SaveValue::Bool(b) => DataValue::Bool(*b),
            SaveValue::Str(s) => DataValue::Str(s.clone()),
            SaveValue::Vec2(c) => {
                DataValue::List(c.iter().map(|&x| DataValue::Float(f64::from(x))).collect())
            }
            SaveValue::Vec3(c) => {
                DataValue::List(c.iter().map(|&x| DataValue::Float(f64::from(x))).collect())
            }
            SaveValue::List(items) => DataValue::List(items.iter().map(Self::from_save).collect()),
            SaveValue::Map(entries) => DataValue::Map(
                entries
                    .iter()
                    .map(|(k, v)| (k.clone(), Self::from_save(v)))
                    .collect(),
            ),
        }
    }

    /// The value as JSON (for RPC and the inspector).
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// A JSON value as a data value (`null` is not one).
    ///
    /// # Errors
    /// [`DataAssetError::Invalid`] for `null`, numbers that fit no `i64`
    /// or `f64`.
    pub fn from_json(v: &serde_json::Value) -> Result<DataValue, DataAssetError> {
        use serde_json::Value as J;
        Ok(match v {
            J::Null => return Err(DataAssetError::Invalid("a value is missing (null)".into())),
            J::Bool(b) => DataValue::Bool(*b),
            J::Number(n) => match (n.as_i64(), n.as_f64()) {
                (Some(i), _) => DataValue::Int(i),
                (None, Some(f)) => DataValue::Float(f),
                _ => return Err(DataAssetError::Invalid(format!("{n} is not a number"))),
            },
            J::String(s) => DataValue::Str(s.clone()),
            J::Array(items) => DataValue::List(
                items
                    .iter()
                    .map(Self::from_json)
                    .collect::<Result<_, _>>()?,
            ),
            J::Object(entries) => DataValue::Map(
                entries
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), Self::from_json(v)?)))
                    .collect::<Result<_, DataAssetError>>()?,
            ),
        })
    }
}

/// A data asset file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DataAsset {
    /// The script declaring the schema struct (a project path).
    pub script: String,
    /// The struct the values follow.
    pub schema: String,
    /// The field values by field name; missing fields take the struct's
    /// declared defaults.
    pub values: BTreeMap<String, DataValue>,
}

impl DataAsset {
    /// A data asset of struct `schema` in `script` with no values yet (every
    /// field at its declared default).
    #[must_use]
    pub fn new(script: &str, schema: &str) -> Self {
        Self {
            script: script.to_string(),
            schema: schema.to_string(),
            values: BTreeMap::new(),
        }
    }

    /// Checks the schema names a struct of a script.
    ///
    /// # Errors
    /// [`DataAssetError::Invalid`] naming what is wrong.
    pub fn check(&self) -> Result<(), DataAssetError> {
        let script = crate::assets::normalize_path(&self.script).map_err(|_| {
            DataAssetError::Invalid(format!("`{}` is not a script path", self.script))
        })?;
        if !script.ends_with(".spk") {
            return Err(DataAssetError::Invalid(format!(
                "`{}` is not a script (a .spk file)",
                self.script
            )));
        }
        let ident = |s: &str| {
            let mut c = s.chars();
            c.next()
                .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
                && c.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        };
        if !ident(&self.schema) {
            return Err(DataAssetError::Invalid(format!(
                "`{}` is not a struct name",
                self.schema
            )));
        }
        Ok(())
    }
}

/// Normalizes `path` and checks it names a `.data.ron` file.
///
/// # Errors
/// [`DataAssetError::BadPath`] otherwise.
pub fn data_path(path: &str) -> Result<String, DataAssetError> {
    let p = crate::assets::normalize_path(path)
        .map_err(|_| DataAssetError::BadPath(path.to_string()))?;
    let file = p.rsplit('/').next().unwrap_or("");
    if is_data_path(file) && file.len() > DATA_EXTENSION.len() {
        Ok(p)
    } else {
        Err(DataAssetError::BadPath(path.to_string()))
    }
}

/// Whether `path` names a data asset (by extension).
#[must_use]
pub fn is_data_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(DATA_EXTENSION)
}

/// Reads a data asset from RON text.
///
/// # Errors
/// [`DataAssetError`] for oversized or malformed files and bad schemas.
pub fn parse_data_asset(text: &str) -> Result<DataAsset, DataAssetError> {
    if text.len() > MAX_DATA_BYTES {
        return Err(DataAssetError::TooLarge(text.len()));
    }
    let asset: DataAsset = ron::from_str(text).map_err(|e| DataAssetError::Parse(e.to_string()))?;
    asset.check()?;
    Ok(asset)
}

/// The RON text of a data asset (pretty, fields in name order).
///
/// # Errors
/// [`DataAssetError::Parse`] when serialization fails (it does not for
/// finite values).
pub fn data_asset_to_ron(asset: &DataAsset) -> Result<String, DataAssetError> {
    let config = ron::ser::PrettyConfig::default()
        .struct_names(false)
        .indentor("  ".to_string());
    let mut text = ron::ser::to_string_pretty(asset, config)
        .map_err(|e| DataAssetError::Parse(e.to_string()))?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_round_trip_as_plain_values() {
        let mut a = DataAsset::new("scripts/items.spk", "Item");
        a.values
            .insert("name".into(), DataValue::Str("Sword".into()));
        a.values.insert("damage".into(), DataValue::Int(12));
        a.values.insert("weight".into(), DataValue::Float(2.0));
        a.values.insert(
            "tint".into(),
            DataValue::List(vec![
                DataValue::Float(1.0),
                DataValue::Float(0.5),
                DataValue::Float(0.25),
            ]),
        );
        a.values.insert("magic".into(), DataValue::Bool(true));
        let text = data_asset_to_ron(&a).unwrap();
        assert!(text.contains("\"damage\": 12,"), "{text}");
        assert!(text.contains("\"weight\": 2.0,"), "{text}");
        assert!(text.contains("\"name\": \"Sword\""), "{text}");
        assert_eq!(parse_data_asset(&text).unwrap(), a);
        // Hand-written files: any spacing, fields in any order.
        let hand = "(schema: \"Item\", script: \"scripts/items.spk\", values: {\"tags\": [\"a\", \"b\"], \"stats\": {\"hp\": 3}})";
        let b = parse_data_asset(hand).unwrap();
        assert_eq!(
            b.values["tags"],
            DataValue::List(vec![DataValue::Str("a".into()), DataValue::Str("b".into())])
        );
        assert_eq!(
            b.values["stats"].to_save().unwrap(),
            SaveValue::Map([("hp".to_string(), SaveValue::Int(3))].into())
        );
    }

    #[test]
    fn bad_files_and_paths_are_errors() {
        assert!(matches!(
            parse_data_asset("(script: \"a.spk\", schema: \"1x\")"),
            Err(DataAssetError::Invalid(_))
        ));
        assert!(matches!(
            parse_data_asset("(script: \"../a.spk\", schema: \"X\")"),
            Err(DataAssetError::Invalid(_))
        ));
        assert!(matches!(
            parse_data_asset("(script: \"a.png\", schema: \"X\")"),
            Err(DataAssetError::Invalid(_))
        ));
        assert!(matches!(
            parse_data_asset("not ron"),
            Err(DataAssetError::Parse(_))
        ));
        let big = " ".repeat(MAX_DATA_BYTES + 1);
        assert!(matches!(
            parse_data_asset(&big),
            Err(DataAssetError::TooLarge(_))
        ));
        assert_eq!(
            data_path("items\\Sword.DATA.RON").unwrap(),
            "items/Sword.DATA.RON"
        );
        for bad in ["items/sword.ron", ".data.ron", "../x.data.ron", ""] {
            assert!(data_path(bad).is_err(), "{bad}");
        }
        assert!(is_data_path("a/b.data.ron"));
    }

    #[test]
    fn values_convert_within_limits() {
        let mut deep = DataValue::Int(1);
        for _ in 0..MAX_VALUE_DEPTH + 1 {
            deep = DataValue::List(vec![deep]);
        }
        assert!(deep.to_save().is_err());
        assert!(DataValue::Float(f64::NAN).to_save().is_err());
        let v = SaveValue::Vec3([1.0, 2.0, 3.0]);
        assert_eq!(
            DataValue::from_save(&v),
            DataValue::List(vec![
                DataValue::Float(1.0),
                DataValue::Float(2.0),
                DataValue::Float(3.0)
            ])
        );
        let j = serde_json::json!({"a": [1, 2.5, "x", true]});
        let d = DataValue::from_json(&j).unwrap();
        assert_eq!(d.to_json(), j);
        assert!(DataValue::from_json(&serde_json::Value::Null).is_err());
    }
}

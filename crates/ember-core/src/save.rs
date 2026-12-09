//! Save games and player preferences.
//!
//! Games keep two kinds of persistent data: *save games* (progress, in named
//! slots the player chooses between) and *preferences* (volume, key
//! bindings, display mode — one set per player, shared by every slot). Both
//! are typed key/value documents ([`SaveData`]) stored through a
//! [`SaveBackend`]:
//!
//! * [`FsSaveBackend`] — files under the per-user data directory of the
//!   game ([`crate::userdata::game_data_dir`]), written atomically (temp
//!   file + `fsync` + rename, see [`crate::fsutil`]) so a crash or power
//!   loss mid-save keeps the previous save intact.
//! * [`MemorySaveBackend`] — in memory, for tests and for the editor's play
//!   mode, so playing a game in the editor never touches the player-facing
//!   saves unless the developer opts in.
//!
//! ## File format
//!
//! A save file is a header line followed by a JSON body:
//!
//! ```text
//! EMBERSAVE 2 <fnv1a-64 of the body, 16 hex digits> <body length>\n
//! {"values":{"coins":{"t":"int","v":12},"spawn":{"t":"vec3","v":[0.0,1.0,0.0]}},
//!  "meta":{"name":"Forest"},"schema":3,"saved_at":1767225600}
//! ```
//!
//! Besides the values, a document carries string *metadata* for load
//! screens (display name, level, play time; read without loading the slot,
//! see [`SaveSystem::slot_info`]), the commit time, and the game's own
//! *schema version*: a number the game bumps when the meaning of its keys
//! changes, so the code that loads an old save knows which migration to
//! run. All three are optional in the file, so saves from before they
//! existed load unchanged.
//!
//! The checksum and length catch truncated and corrupted files, which load
//! as an error (scripts see `false` and the reason is logged) instead of as
//! garbage. The version allows migrations: version 1 — the untyped JSON
//! document `{"format":"ember-save","version":1,"values":{...}}` used before
//! typed values existed — is still read and converted on load. Version 3
//! adds structured values (`list` and `map`, see [`SaveValue`]); a document
//! without them is still written as version 2, so engines from before
//! structured values keep reading the saves they can understand, and a
//! save that needs them is rejected by such an engine as a newer version
//! instead of being misread.
//!
//! Slot names are case-insensitive (see [`backend`]); the previous version
//! of every slot is kept as a backup and loaded automatically when the
//! newest one is damaged; commits can run on a background thread (see
//! [`system`]).
//!
//! Every input is untrusted: slot names are validated ([`validate_slot_name`]
//! rejects path tricks such as `../x`, Windows device names such as `CON`,
//! control characters and absurd lengths), keys and string values are
//! bounded, floats must be finite and whole files are capped at
//! [`MAX_SAVE_BYTES`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::pak::fnv1a64;

pub mod backend;
pub mod mirror;
pub mod system;

pub use backend::{
    BACKUP_EXTENSION, FsSaveBackend, MemorySaveBackend, SaveBackend, SlotVersion, StoreKind,
    canonical_slot_name,
};
pub use mirror::MirroredSaveBackend;
pub use system::{SaveSystem, SlotInfo};

/// Magic at the start of every current-format save file.
pub const SAVE_MAGIC: &str = "EMBERSAVE";
/// The newest format version this engine reads and writes (documents
/// without structured values are written as version 2, see the module
/// docs).
pub const SAVE_FORMAT_VERSION: u32 = 3;
/// Deepest nesting of structured values (a list inside a map is depth 2).
pub const MAX_VALUE_DEPTH: usize = 16;
/// Most elements of one list or entries of one map.
pub const MAX_CONTAINER_LEN: usize = 65_536;
/// Longest slot name.
pub const MAX_SLOT_NAME: usize = 64;
/// Longest key.
pub const MAX_KEY_LEN: usize = 256;
/// Most keys in one document.
pub const MAX_KEYS: usize = 4096;
/// Longest string value, in bytes.
pub const MAX_STRING_VALUE: usize = 64 * 1024;
/// Largest encoded document (and largest file accepted on load).
pub const MAX_SAVE_BYTES: usize = 4 * 1024 * 1024;
/// Most save slots listed (and therefore usable) per game.
pub const MAX_SLOTS: usize = 1000;
/// File extension of save files.
pub const SAVE_EXTENSION: &str = "sav";
/// The slot name preferences are stored under (in the prefs store).
pub const PREFS_SLOT: &str = "prefs";
/// Most metadata entries per document.
pub const MAX_META_ENTRIES: usize = 32;
/// Longest metadata key, in bytes.
pub const MAX_META_KEY: usize = 64;
/// Longest metadata value, in bytes.
pub const MAX_META_VALUE: usize = 1024;

/// Seconds since the Unix epoch (0 if the clock is before 1970).
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Errors from save-game operations.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SaveError {
    /// The slot name is not allowed.
    #[error("invalid save slot name `{name}`: {reason}")]
    InvalidSlot {
        /// The rejected name (control characters escaped).
        name: String,
        /// Why.
        reason: &'static str,
    },
    /// The key is not allowed.
    #[error("invalid save key: {0}")]
    InvalidKey(String),
    /// A value is not storable (non-finite float, oversized string).
    #[error("invalid save value for `{key}`: {reason}")]
    InvalidValue {
        /// The key being written.
        key: String,
        /// Why.
        reason: String,
    },
    /// The document has too many keys.
    #[error("a save holds at most {MAX_KEYS} keys")]
    TooManyKeys,
    /// The encoded document or file exceeds [`MAX_SAVE_BYTES`].
    #[error("save data is larger than {MAX_SAVE_BYTES} bytes")]
    TooLarge,
    /// Too many slots exist.
    #[error("at most {MAX_SLOTS} save slots are supported")]
    TooManySlots,
    /// The file is damaged or not a save file.
    #[error("save is corrupt: {0}")]
    Corrupt(String),
    /// The file was written by a newer engine.
    #[error("save format version {0} is newer than this game supports ({SAVE_FORMAT_VERSION})")]
    UnsupportedVersion(u32),
    /// Filesystem failure.
    #[error("{0}")]
    Io(String),
}

/// Returns `true` for names Windows reserves for devices (`CON`, `PRN`,
/// `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`), case-insensitively and with
/// or without an extension. Such files cannot be created on Windows, so
/// they are rejected everywhere to keep saves portable.
pub fn is_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end();
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            (upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper.len() == 4
                && upper.as_bytes()[3].is_ascii_digit()
                && upper.as_bytes()[3] != b'0'
        }
    }
}

/// Validates a slot name: 1-[`MAX_SLOT_NAME`] characters from ASCII
/// letters, digits, `_` and `-`, and not a Windows device name. Everything
/// else (separators, `..`, dots, spaces, NUL and other control characters,
/// non-ASCII) is rejected, so a slot name can never address a file outside
/// the save directory. Names are case-insensitive: backends store the
/// lowercase form ([`canonical_slot_name`]). A display name the player
/// types belongs in the save's metadata ([`SaveData::set_meta`]), which
/// accepts any text.
pub fn validate_slot_name(name: &str) -> Result<(), SaveError> {
    let invalid = |reason| SaveError::InvalidSlot {
        name: name.chars().take(80).flat_map(char::escape_debug).collect(),
        reason,
    };
    if name.is_empty() {
        return Err(invalid("it is empty"));
    }
    if name.len() > MAX_SLOT_NAME {
        return Err(invalid("it is longer than 64 characters"));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(invalid(
            "only ASCII letters, digits, `_` and `-` are allowed",
        ));
    }
    if is_reserved_name(name) {
        return Err(invalid("it is a reserved device name"));
    }
    Ok(())
}

fn check_key(key: &str) -> Result<(), String> {
    if key.is_empty() || key.len() > MAX_KEY_LEN {
        return Err(format!("keys must be 1-{MAX_KEY_LEN} bytes"));
    }
    if key.chars().any(char::is_control) {
        return Err("keys may not contain control characters".into());
    }
    Ok(())
}

fn validate_key(key: &str) -> Result<(), SaveError> {
    check_key(key).map_err(SaveError::InvalidKey)
}

/// A typed value in a save document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum SaveValue {
    /// Integer.
    Int(i64),
    /// Finite float.
    Float(f64),
    /// Boolean.
    Bool(bool),
    /// UTF-8 string of at most [`MAX_STRING_VALUE`] bytes.
    Str(String),
    /// 2D vector (finite components).
    Vec2([f32; 2]),
    /// 3D vector (finite components).
    Vec3([f32; 3]),
    /// An ordered list of values (any types, nested up to
    /// [`MAX_VALUE_DEPTH`], at most [`MAX_CONTAINER_LEN`] elements).
    List(Vec<SaveValue>),
    /// A map from string keys (as save keys: 1-256 bytes, no control
    /// characters) to values, in key order.
    Map(BTreeMap<String, SaveValue>),
}

impl SaveValue {
    /// The type name used in messages and over RPC.
    pub fn type_name(&self) -> &'static str {
        match self {
            SaveValue::Int(_) => "int",
            SaveValue::Float(_) => "float",
            SaveValue::Bool(_) => "bool",
            SaveValue::Str(_) => "str",
            SaveValue::Vec2(_) => "vec2",
            SaveValue::Vec3(_) => "vec3",
            SaveValue::List(_) => "list",
            SaveValue::Map(_) => "map",
        }
    }

    /// Is this a list or a map?
    pub fn is_structured(&self) -> bool {
        matches!(self, SaveValue::List(_) | SaveValue::Map(_))
    }

    fn check(&self) -> Result<(), String> {
        self.check_at(1)
    }

    fn check_at(&self, depth: usize) -> Result<(), String> {
        let container = |len: usize| {
            if depth > MAX_VALUE_DEPTH {
                Err(format!(
                    "lists and maps nest at most {MAX_VALUE_DEPTH} deep"
                ))
            } else if len > MAX_CONTAINER_LEN {
                Err(format!(
                    "a list or map holds at most {MAX_CONTAINER_LEN} elements (got {len})"
                ))
            } else {
                Ok(())
            }
        };
        match self {
            SaveValue::List(items) => {
                container(items.len())?;
                for (i, v) in items.iter().enumerate() {
                    v.check_at(depth + 1).map_err(|e| format!("[{i}]: {e}"))?;
                }
                Ok(())
            }
            SaveValue::Map(entries) => {
                container(entries.len())?;
                for (k, v) in entries {
                    check_key(k).map_err(|e| format!("map key: {e}"))?;
                    v.check_at(depth + 1).map_err(|e| format!("[{k:?}]: {e}"))?;
                }
                Ok(())
            }
            other => other.check_scalar(),
        }
    }

    fn check_scalar(&self) -> Result<(), String> {
        match self {
            SaveValue::Float(f) if !f.is_finite() => Err(format!("{f} is not finite")),
            SaveValue::Vec2(v) if !v.iter().all(|c| c.is_finite()) => {
                Err("vector components must be finite".into())
            }
            SaveValue::Vec3(v) if !v.iter().all(|c| c.is_finite()) => {
                Err("vector components must be finite".into())
            }
            SaveValue::Str(s) if s.len() > MAX_STRING_VALUE => Err(format!(
                "strings are limited to {MAX_STRING_VALUE} bytes (got {})",
                s.len()
            )),
            _ => Ok(()),
        }
    }
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// A key/value document (one save slot, or the preferences), with optional
/// metadata, schema version and commit time (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SaveData {
    values: BTreeMap<String, SaveValue>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    meta: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    schema: i64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    saved_at: u64,
}

fn validate_meta(key: &str, value: &str) -> Result<(), SaveError> {
    let bad = |reason: String| SaveError::InvalidValue {
        key: key.to_string(),
        reason,
    };
    if key.is_empty() || key.len() > MAX_META_KEY || key.chars().any(char::is_control) {
        return Err(SaveError::InvalidKey(format!(
            "metadata keys must be 1-{MAX_META_KEY} bytes without control characters"
        )));
    }
    if value.len() > MAX_META_VALUE {
        return Err(bad(format!(
            "metadata values are limited to {MAX_META_VALUE} bytes (got {})",
            value.len()
        )));
    }
    if value.chars().any(|c| c.is_control() && c != '\n') {
        return Err(bad(
            "metadata values may not contain control characters".into()
        ));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct LegacyV1 {
    format: String,
    version: u32,
    values: BTreeMap<String, serde_json::Value>,
}

impl SaveData {
    /// An empty document.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets a value after validating the key and the value.
    pub fn set(&mut self, key: &str, value: SaveValue) -> Result<(), SaveError> {
        validate_key(key)?;
        value.check().map_err(|reason| SaveError::InvalidValue {
            key: key.to_string(),
            reason,
        })?;
        if !self.values.contains_key(key) && self.values.len() >= MAX_KEYS {
            return Err(SaveError::TooManyKeys);
        }
        self.values.insert(key.to_string(), value);
        Ok(())
    }

    /// The value of a key.
    pub fn get(&self, key: &str) -> Option<&SaveValue> {
        self.values.get(key)
    }

    /// Removes a key; returns whether it existed.
    pub fn remove(&mut self, key: &str) -> bool {
        self.values.remove(key).is_some()
    }

    /// Keys, sorted.
    pub fn keys(&self) -> Vec<String> {
        self.values.keys().cloned().collect()
    }

    /// Number of keys.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Does the document hold no keys?
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Removes every key and every metadata entry (the schema version is
    /// kept: it describes the game, not the progress).
    pub fn clear(&mut self) {
        self.values.clear();
        self.meta.clear();
    }

    /// Sets a metadata entry (any text up to [`MAX_META_VALUE`] bytes, no
    /// control characters except newlines; at most [`MAX_META_ENTRIES`]).
    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<(), SaveError> {
        validate_meta(key, value)?;
        if !self.meta.contains_key(key) && self.meta.len() >= MAX_META_ENTRIES {
            return Err(SaveError::InvalidKey(format!(
                "a save holds at most {MAX_META_ENTRIES} metadata entries"
            )));
        }
        self.meta.insert(key.to_string(), value.to_string());
        Ok(())
    }

    /// A metadata entry.
    pub fn meta(&self, key: &str) -> Option<&str> {
        self.meta.get(key).map(String::as_str)
    }

    /// Removes a metadata entry; returns whether it existed.
    pub fn remove_meta(&mut self, key: &str) -> bool {
        self.meta.remove(key).is_some()
    }

    /// All metadata entries in key order.
    pub fn meta_entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.meta.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// The game's schema version of this document (0 if never set).
    pub fn schema_version(&self) -> i64 {
        self.schema
    }

    /// Sets the game's schema version (must be >= 0).
    pub fn set_schema_version(&mut self, version: i64) -> Result<(), SaveError> {
        if version < 0 {
            return Err(SaveError::InvalidValue {
                key: "schema version".into(),
                reason: format!("must be >= 0, got {version}"),
            });
        }
        self.schema = version;
        Ok(())
    }

    /// When the document was last committed (Unix seconds; 0 if never).
    pub fn saved_at(&self) -> u64 {
        self.saved_at
    }

    /// Records the commit time (done by [`SaveSystem::commit`]).
    pub fn set_saved_at(&mut self, unix_secs: u64) {
        self.saved_at = unix_secs;
    }

    /// All entries in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &SaveValue)> {
        self.values.iter()
    }

    /// Does the document hold lists or maps (and so need format version 3)?
    pub fn has_structured_values(&self) -> bool {
        self.values.values().any(SaveValue::is_structured)
    }

    /// Encodes the document in the current file format (version 2 when it
    /// holds no structured values, see the module docs).
    pub fn encode(&self) -> Result<Vec<u8>, SaveError> {
        let body = serde_json::to_vec(self).map_err(|e| SaveError::Io(e.to_string()))?;
        if body.len() > MAX_SAVE_BYTES {
            return Err(SaveError::TooLarge);
        }
        let version = if self.has_structured_values() {
            SAVE_FORMAT_VERSION
        } else {
            2
        };
        let mut out = format!(
            "{SAVE_MAGIC} {version} {:016x} {}\n",
            fnv1a64(&body),
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Decodes a save file of any supported version, verifying its length
    /// and checksum and validating every key and value.
    pub fn decode(bytes: &[u8]) -> Result<SaveData, SaveError> {
        if bytes.len() > MAX_SAVE_BYTES + 128 {
            return Err(SaveError::TooLarge);
        }
        let data = if bytes.starts_with(SAVE_MAGIC.as_bytes()) {
            Self::decode_current(bytes)?
        } else {
            Self::decode_v1(bytes)?
        };
        // Re-validate: the file is untrusted even when its checksum matches.
        let corrupt = |e: SaveError| SaveError::Corrupt(e.to_string());
        let mut checked = SaveData::new();
        for (k, v) in data.values {
            checked.set(&k, v).map_err(corrupt)?;
        }
        for (k, v) in &data.meta {
            checked.set_meta(k, v).map_err(corrupt)?;
        }
        checked.set_schema_version(data.schema).map_err(corrupt)?;
        checked.saved_at = data.saved_at;
        Ok(checked)
    }

    fn decode_current(bytes: &[u8]) -> Result<SaveData, SaveError> {
        let newline = bytes
            .iter()
            .position(|b| *b == b'\n')
            .filter(|p| *p <= 128)
            .ok_or_else(|| SaveError::Corrupt("missing header".into()))?;
        let header = std::str::from_utf8(&bytes[..newline])
            .map_err(|_| SaveError::Corrupt("header is not text".into()))?;
        let parts: Vec<&str> = header.split(' ').collect();
        let [magic, version, checksum, len] = parts.as_slice() else {
            return Err(SaveError::Corrupt("malformed header".into()));
        };
        if *magic != SAVE_MAGIC {
            return Err(SaveError::Corrupt("not an Ember save".into()));
        }
        let version: u32 = version
            .parse()
            .map_err(|_| SaveError::Corrupt("malformed version".into()))?;
        if version > SAVE_FORMAT_VERSION {
            return Err(SaveError::UnsupportedVersion(version));
        }
        if version < 2 {
            return Err(SaveError::Corrupt(format!(
                "version {version} saves have no header"
            )));
        }
        let checksum = u64::from_str_radix(checksum, 16)
            .map_err(|_| SaveError::Corrupt("malformed checksum".into()))?;
        let len: usize = len
            .parse()
            .map_err(|_| SaveError::Corrupt("malformed length".into()))?;
        let body = &bytes[newline + 1..];
        if body.len() != len {
            return Err(SaveError::Corrupt(format!(
                "expected {len} bytes of data, found {} (truncated?)",
                body.len()
            )));
        }
        if fnv1a64(body) != checksum {
            return Err(SaveError::Corrupt("checksum mismatch".into()));
        }
        serde_json::from_slice(body).map_err(|e| SaveError::Corrupt(e.to_string()))
    }

    /// Migrates the version-1 document (untyped JSON values) to typed values.
    fn decode_v1(bytes: &[u8]) -> Result<SaveData, SaveError> {
        let legacy: LegacyV1 = serde_json::from_slice(bytes)
            .map_err(|_| SaveError::Corrupt("not an Ember save file".into()))?;
        if legacy.format != "ember-save" {
            return Err(SaveError::Corrupt("not an Ember save file".into()));
        }
        if legacy.version != 1 {
            return Err(if legacy.version > SAVE_FORMAT_VERSION {
                SaveError::UnsupportedVersion(legacy.version)
            } else {
                SaveError::Corrupt(format!("unexpected headerless version {}", legacy.version))
            });
        }
        let mut out = SaveData::new();
        for (key, v) in legacy.values {
            let value = migrate_v1_value(&v).ok_or_else(|| {
                SaveError::Corrupt(format!(
                    "version 1 value of `{key}` has no typed equivalent"
                ))
            })?;
            out.values.insert(key, value);
        }
        Ok(out)
    }
}

fn migrate_v1_value(v: &serde_json::Value) -> Option<SaveValue> {
    use serde_json::Value as J;
    let floats = |a: &Vec<J>| -> Option<Vec<f32>> {
        a.iter().map(|x| x.as_f64().map(|f| f as f32)).collect()
    };
    Some(match v {
        J::Bool(b) => SaveValue::Bool(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => SaveValue::Int(i),
            None => SaveValue::Float(n.as_f64()?),
        },
        J::String(s) => SaveValue::Str(s.clone()),
        J::Array(a) if a.len() == 2 => {
            let f = floats(a)?;
            SaveValue::Vec2([f[0], f[1]])
        }
        J::Array(a) if a.len() == 3 => {
            let f = floats(a)?;
            SaveValue::Vec3([f[0], f[1], f[2]])
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn every_type() -> SaveData {
        let mut d = SaveData::new();
        d.set("int", SaveValue::Int(-42)).unwrap();
        d.set("big", SaveValue::Int(i64::MAX)).unwrap();
        d.set("float", SaveValue::Float(0.1 + 0.2)).unwrap();
        d.set("bool", SaveValue::Bool(true)).unwrap();
        d.set("str", SaveValue::Str("héllo \"world\"\n".into()))
            .unwrap();
        d.set("vec2", SaveValue::Vec2([1.5, -2.0])).unwrap();
        d.set("vec3", SaveValue::Vec3([1.0, 2.5, -3.25])).unwrap();
        d
    }

    #[test]
    fn round_trip_every_type() {
        let d = every_type();
        let bytes = d.encode().unwrap();
        assert!(bytes.starts_with(b"EMBERSAVE 2 "));
        let back = SaveData::decode(&bytes).unwrap();
        assert_eq!(back, d);
        assert_eq!(
            back.get("float"),
            Some(&SaveValue::Float(0.1 + 0.2)),
            "exact"
        );
        assert_eq!(back.keys().len(), 7);
        assert_eq!(
            SaveData::decode(&SaveData::new().encode().unwrap()).unwrap(),
            SaveData::new()
        );
    }

    #[test]
    fn corrupt_and_truncated_files_are_errors() {
        let bytes = every_type().encode().unwrap();
        for cut in [0, 5, 20, bytes.len() / 2, bytes.len() - 1] {
            assert!(
                SaveData::decode(&bytes[..cut]).is_err(),
                "truncated at {cut} must fail"
            );
        }
        let mut flipped = bytes.clone();
        let last = flipped.len() - 3;
        flipped[last] ^= 0x01;
        assert!(matches!(
            SaveData::decode(&flipped),
            Err(SaveError::Corrupt(m)) if m.contains("checksum")
        ));
        let mut bad_header = bytes.clone();
        bad_header[10] = b'9';
        assert!(SaveData::decode(&bad_header).is_err());
        assert!(SaveData::decode(b"EMBERSAVE 4 0000000000000000 2\n{}").is_err());
        assert_eq!(
            SaveData::decode(b"EMBERSAVE 4 0000000000000000 2\n{}"),
            Err(SaveError::UnsupportedVersion(4))
        );
        assert!(SaveData::decode(b"random garbage").is_err());
        assert!(SaveData::decode(&[0xff; 64]).is_err());
        assert_eq!(
            SaveData::decode(&vec![b' '; MAX_SAVE_BYTES + 1000]),
            Err(SaveError::TooLarge)
        );
        // A valid checksum over hostile content is still validated.
        let body = br#"{"values":{"x":{"t":"float","v":null}}}"#;
        let mut hostile =
            format!("EMBERSAVE 2 {:016x} {}\n", fnv1a64(body), body.len()).into_bytes();
        hostile.extend_from_slice(body);
        assert!(SaveData::decode(&hostile).is_err());
        let body = format!(
            r#"{{"values":{{"{}":{{"t":"int","v":1}}}}}}"#,
            "k".repeat(300)
        );
        let mut hostile = format!(
            "EMBERSAVE 2 {:016x} {}\n",
            fnv1a64(body.as_bytes()),
            body.len()
        )
        .into_bytes();
        hostile.extend_from_slice(body.as_bytes());
        assert!(SaveData::decode(&hostile).is_err(), "oversized key");
    }

    fn list(items: Vec<SaveValue>) -> SaveValue {
        SaveValue::List(items)
    }

    #[test]
    fn structured_values_round_trip_as_version_3() {
        let mut d = every_type();
        assert!(
            d.encode().unwrap().starts_with(b"EMBERSAVE 2 "),
            "no lists: v2"
        );
        let mut inventory = BTreeMap::new();
        inventory.insert("sword".to_string(), SaveValue::Int(1));
        inventory.insert(
            "potions".to_string(),
            list(vec![
                SaveValue::Str("red".into()),
                SaveValue::Str("blue".into()),
            ]),
        );
        d.set("inventory", SaveValue::Map(inventory)).unwrap();
        d.set(
            "path",
            list(vec![
                SaveValue::Vec3([1.0, 2.0, 3.0]),
                SaveValue::Vec3([4.0, 5.0, 6.0]),
            ]),
        )
        .unwrap();
        d.set("empty", list(Vec::new())).unwrap();
        let bytes = d.encode().unwrap();
        assert!(bytes.starts_with(b"EMBERSAVE 3 "));
        assert_eq!(SaveData::decode(&bytes).unwrap(), d);
        assert_eq!(d.get("inventory").unwrap().type_name(), "map");
        assert_eq!(d.get("path").unwrap().type_name(), "list");
        // A version 2 file written by an older engine still loads.
        let old = every_type().encode().unwrap();
        assert_eq!(SaveData::decode(&old).unwrap(), every_type());
    }

    #[test]
    fn structured_values_are_validated() {
        let mut d = SaveData::new();
        assert!(d.set("x", list(vec![SaveValue::Float(f64::NAN)])).is_err());
        let mut bad_key = BTreeMap::new();
        bad_key.insert("a\nb".to_string(), SaveValue::Int(1));
        assert!(d.set("x", SaveValue::Map(bad_key)).is_err());
        let mut empty_key = BTreeMap::new();
        empty_key.insert(String::new(), SaveValue::Int(1));
        assert!(d.set("x", SaveValue::Map(empty_key)).is_err());
        // Depth.
        let mut v = SaveValue::Int(0);
        for _ in 0..MAX_VALUE_DEPTH {
            v = list(vec![v]);
        }
        d.set("deep", v.clone()).unwrap();
        assert!(d.set("deeper", list(vec![v])).is_err());
        // Length.
        assert!(
            d.set(
                "long",
                list(vec![SaveValue::Bool(true); MAX_CONTAINER_LEN + 1])
            )
            .is_err()
        );
        // Hostile files with a valid checksum are rejected too.
        let body = br#"{"values":{"x":{"t":"list","v":[{"t":"float","v":null}]}}}"#;
        let mut hostile =
            format!("EMBERSAVE 3 {:016x} {}\n", fnv1a64(body), body.len()).into_bytes();
        hostile.extend_from_slice(body);
        assert!(SaveData::decode(&hostile).is_err());
        let nested = format!(
            r#"{{"values":{{"x":{}{{"t":"int","v":1}}{}}}}}"#,
            r#"{"t":"list","v":["#.repeat(40),
            "]}".repeat(40)
        );
        let mut hostile = format!(
            "EMBERSAVE 3 {:016x} {}\n",
            fnv1a64(nested.as_bytes()),
            nested.len()
        )
        .into_bytes();
        hostile.extend_from_slice(nested.as_bytes());
        assert!(SaveData::decode(&hostile).is_err(), "too deep");
    }

    #[test]
    fn version_1_saves_migrate() {
        let fixture = br#"{
            "format": "ember-save",
            "version": 1,
            "values": {
                "level": 3,
                "best_time": 61.25,
                "music": false,
                "name": "Ada",
                "aim": [0.5, -0.5],
                "checkpoint": [10, 0.5, -4]
            }
        }"#;
        let d = SaveData::decode(fixture).unwrap();
        assert_eq!(d.get("level"), Some(&SaveValue::Int(3)));
        assert_eq!(d.get("best_time"), Some(&SaveValue::Float(61.25)));
        assert_eq!(d.get("music"), Some(&SaveValue::Bool(false)));
        assert_eq!(d.get("name"), Some(&SaveValue::Str("Ada".into())));
        assert_eq!(d.get("aim"), Some(&SaveValue::Vec2([0.5, -0.5])));
        assert_eq!(
            d.get("checkpoint"),
            Some(&SaveValue::Vec3([10.0, 0.5, -4.0]))
        );
        // Re-encoding writes the current version.
        assert!(d.encode().unwrap().starts_with(b"EMBERSAVE 2 "));
        assert!(
            SaveData::decode(br#"{"format":"ember-save","version":1,"values":{"x":{"a":1}}}"#)
                .is_err()
        );
        assert!(SaveData::decode(br#"{"format":"other","version":1,"values":{}}"#).is_err());
        assert_eq!(
            SaveData::decode(br#"{"format":"ember-save","version":7,"values":{}}"#),
            Err(SaveError::UnsupportedVersion(7))
        );
    }

    #[test]
    fn hostile_slot_names() {
        for bad in [
            "",
            "../x",
            "..",
            ".",
            "a/b",
            "a\\b",
            "C:x",
            "CON",
            "con",
            "Nul",
            "COM1",
            "lpt9",
            "AUX",
            "nul\0",
            "a\0b",
            "line\nbreak",
            "space here",
            "dot.sav",
            "ünïcode",
            &"x".repeat(MAX_SLOT_NAME + 1),
            &"y".repeat(100_000),
        ] {
            assert!(validate_slot_name(bad).is_err(), "{bad:?} must be rejected");
        }
        for good in [
            "slot1",
            "auto-save",
            "SLOT_2",
            "COM0",
            "COM10",
            "console",
            &"z".repeat(64),
        ] {
            assert!(
                validate_slot_name(good).is_ok(),
                "{good:?} must be accepted"
            );
        }
        let backend = MemorySaveBackend::new();
        assert!(backend.write(StoreKind::Saves, "../escape", b"x").is_err());
        let dir = tempfile::tempdir().unwrap();
        let fs = FsSaveBackend::new(dir.path());
        assert!(fs.write(StoreKind::Saves, "../escape", b"x").is_err());
        assert!(fs.read(StoreKind::Saves, "CON").is_err());
        assert!(fs.delete(StoreKind::Saves, "a/../../b").is_err());
        assert!(!dir.path().join("escape.sav").exists());
    }

    #[test]
    fn value_and_size_caps() {
        let mut d = SaveData::new();
        assert!(matches!(
            d.set("f", SaveValue::Float(f64::NAN)),
            Err(SaveError::InvalidValue { .. })
        ));
        assert!(
            d.set("v", SaveValue::Vec3([0.0, f32::INFINITY, 0.0]))
                .is_err()
        );
        assert!(d.set("v", SaveValue::Vec2([f32::NAN, 0.0])).is_err());
        assert!(
            d.set("s", SaveValue::Str("x".repeat(MAX_STRING_VALUE + 1)))
                .is_err()
        );
        assert!(d.set("", SaveValue::Int(1)).is_err());
        assert!(
            d.set(&"k".repeat(MAX_KEY_LEN + 1), SaveValue::Int(1))
                .is_err()
        );
        assert!(d.set("tab\there", SaveValue::Int(1)).is_err());
        for i in 0..MAX_KEYS {
            d.set(&format!("k{i}"), SaveValue::Int(i as i64)).unwrap();
        }
        assert_eq!(
            d.set("one more", SaveValue::Int(0)),
            Err(SaveError::TooManyKeys)
        );
        d.set("k0", SaveValue::Int(7)).unwrap();
        // Total size cap: 70 strings of 64 KiB exceed 4 MiB.
        let mut big = SaveData::new();
        for i in 0..70 {
            big.set(
                &format!("s{i}"),
                SaveValue::Str("x".repeat(MAX_STRING_VALUE)),
            )
            .unwrap();
        }
        assert_eq!(big.encode(), Err(SaveError::TooLarge));
    }

    fn exercise_backend(backend: Arc<dyn SaveBackend>) {
        let (mut saves, warning) = SaveSystem::new(backend.clone());
        assert!(warning.is_none());
        assert!(saves.list().unwrap().is_empty());
        assert!(!saves.load("slot1").unwrap(), "missing slot");
        saves.data = every_type();
        saves.commit("slot1").unwrap();
        // Several commits in one frame: deterministic, last one wins.
        saves.data.set("int", SaveValue::Int(1)).unwrap();
        saves.commit("slot2").unwrap();
        saves.data.set("int", SaveValue::Int(2)).unwrap();
        saves.commit("slot2").unwrap();
        assert_eq!(saves.list().unwrap(), vec!["slot1", "slot2"]);
        assert!(saves.exists("slot2").unwrap() && !saves.exists("slot3").unwrap());
        assert!(saves.load("slot1").unwrap());
        assert!(saves.data.iter().eq(every_type().iter()));
        assert!(saves.load("slot2").unwrap());
        assert_eq!(saves.data.get("int"), Some(&SaveValue::Int(2)));
        assert!(saves.delete("slot2").unwrap());
        assert!(!saves.delete("slot2").unwrap());
        assert_eq!(saves.list().unwrap(), vec!["slot1"]);

        // Preferences are a separate store.
        saves.set_pref("volume", SaveValue::Float(0.5)).unwrap();
        assert!(saves.prefs_dirty());
        saves.flush_prefs().unwrap();
        assert!(!saves.prefs_dirty());
        assert_eq!(saves.list().unwrap(), vec!["slot1"], "prefs are not slots");
        let (again, warning) = SaveSystem::new(backend.clone());
        assert!(warning.is_none());
        assert_eq!(again.prefs.get("volume"), Some(&SaveValue::Float(0.5)));
        assert!(again.data.is_empty(), "saves load only on request");
        assert_eq!(backend.list(StoreKind::Prefs).unwrap(), vec![PREFS_SLOT]);

        // Corrupt slot: load fails and keeps the working document.
        backend
            .write(StoreKind::Saves, "broken", b"EMBERSAVE 2 00 1\nx")
            .unwrap();
        let before = saves.data.clone();
        assert!(matches!(saves.load("broken"), Err(SaveError::Corrupt(_))));
        assert_eq!(saves.data, before);
        // Corrupt prefs: the previous version from the backup if the
        // backend keeps one, else defaults plus an error.
        backend
            .write(StoreKind::Prefs, PREFS_SLOT, b"nonsense")
            .unwrap();
        let has_backup = backend
            .read_backup(StoreKind::Prefs, PREFS_SLOT)
            .unwrap()
            .is_some();
        let (mut fresh, warning) = SaveSystem::new(backend);
        if has_backup {
            assert!(warning.is_none(), "{warning:?}");
            assert_eq!(fresh.prefs.get("volume"), Some(&SaveValue::Float(0.5)));
            assert_eq!(fresh.take_warnings().len(), 1);
        } else {
            assert!(warning.is_some());
            assert!(fresh.prefs.is_empty());
        }
    }

    #[test]
    fn memory_backend() {
        let backend = MemorySaveBackend::new();
        exercise_backend(Arc::new(backend.clone()));
        assert!(!backend.list(StoreKind::Saves).unwrap().is_empty());
        backend.clear();
        assert!(backend.list(StoreKind::Saves).unwrap().is_empty());
        assert_eq!(backend.location(), "memory");
    }

    #[test]
    fn filesystem_backend() {
        let dir = tempfile::tempdir().unwrap();
        let backend = FsSaveBackend::new(dir.path().join("game"));
        exercise_backend(Arc::new(backend.clone()));
        assert!(dir.path().join("game/saves/slot1.sav").is_file());
        assert!(dir.path().join("game/prefs/prefs.sav").is_file());
        // Stray files are not slots.
        std::fs::write(dir.path().join("game/saves/notes.txt"), "x").unwrap();
        std::fs::write(dir.path().join("game/saves/bad name.sav"), "x").unwrap();
        std::fs::write(
            dir.path().join(format!(
                "game/saves/{}1-0-slot1.sav",
                crate::fsutil::TEMP_PREFIX
            )),
            "partial",
        )
        .unwrap();
        assert_eq!(
            backend.list(StoreKind::Saves).unwrap(),
            vec!["broken", "slot1"]
        );
        // Oversized files are refused without reading them whole.
        std::fs::write(
            dir.path().join("game/saves/huge.sav"),
            vec![b'x'; MAX_SAVE_BYTES + 4096],
        )
        .unwrap();
        assert_eq!(
            backend.read(StoreKind::Saves, "huge"),
            Err(SaveError::TooLarge)
        );
    }

    #[test]
    fn crash_mid_write_keeps_previous_save() {
        let dir = tempfile::tempdir().unwrap();
        let backend = FsSaveBackend::new(dir.path());
        let (mut saves, _) = SaveSystem::new(Arc::new(backend.clone()));
        saves.data = every_type();
        saves.commit("slot").unwrap();
        let path = dir.path().join("saves/slot.sav");
        let good = std::fs::read(&path).unwrap();
        // The process dies halfway through writing the next version: the
        // atomic writer never renames the partial temporary into place.
        let next = {
            let mut d = every_type();
            d.set("int", SaveValue::Int(99)).unwrap();
            d.encode().unwrap()
        };
        let result = crate::fsutil::atomic_write_with(&path, |f| {
            use std::io::Write;
            f.write_all(&next[..next.len() / 2])?;
            Err(std::io::Error::other("power loss"))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), good);
        assert!(saves.load("slot").unwrap());
        assert!(saves.data.iter().eq(every_type().iter()));
        // A torn file written by a non-atomic tool is detected, not loaded.
        std::fs::write(&path, &next[..next.len() - 7]).unwrap();
        // Without an intact backup it is an error...
        assert!(matches!(saves.load("slot"), Err(SaveError::Corrupt(_))));
        // ...with one, the previous version loads and a warning says so.
        saves.commit("slot").unwrap();
        saves.commit("slot").unwrap();
        std::fs::write(&path, &next[..next.len() - 7]).unwrap();
        assert!(saves.load("slot").unwrap());
        assert!(saves.data.iter().eq(every_type().iter()));
        assert_eq!(saves.take_warnings().len(), 1);
    }

    #[test]
    fn reserved_names() {
        assert!(is_reserved_name("CON"));
        assert!(is_reserved_name("con.txt"));
        assert!(is_reserved_name("Com3"));
        assert!(!is_reserved_name("COM0"));
        assert!(!is_reserved_name("COMX"));
        assert!(!is_reserved_name("CONSOLE"));
        assert!(!is_reserved_name(""));
    }

    #[test]
    fn store_names() {
        assert_eq!(StoreKind::from_name("save"), Some(StoreKind::Saves));
        assert_eq!(StoreKind::from_name("prefs"), Some(StoreKind::Prefs));
        assert_eq!(StoreKind::from_name("x"), None);
        assert_eq!(SaveValue::Vec3([0.0; 3]).type_name(), "vec3");
    }
}

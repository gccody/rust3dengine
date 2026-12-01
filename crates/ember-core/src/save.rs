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
//! {"values":{"coins":{"t":"int","v":12},"spawn":{"t":"vec3","v":[0.0,1.0,0.0]}}}
//! ```
//!
//! The checksum and length catch truncated and corrupted files, which load
//! as an error (scripts see `false` and the reason is logged) instead of as
//! garbage. The version allows migrations: version 1 — the untyped JSON
//! document `{"format":"ember-save","version":1,"values":{...}}` used before
//! typed values existed — is still read and converted on load.
//!
//! Every input is untrusted: slot names are validated ([`validate_slot_name`]
//! rejects path tricks such as `../x`, Windows device names such as `CON`,
//! control characters and absurd lengths), keys and string values are
//! bounded, floats must be finite and whole files are capped at
//! [`MAX_SAVE_BYTES`].

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::pak::fnv1a64;

/// Magic at the start of every current-format save file.
pub const SAVE_MAGIC: &str = "EMBERSAVE";
/// The format version written by this engine.
pub const SAVE_FORMAT_VERSION: u32 = 2;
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
/// the save directory.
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

fn validate_key(key: &str) -> Result<(), SaveError> {
    if key.is_empty() || key.len() > MAX_KEY_LEN {
        return Err(SaveError::InvalidKey(format!(
            "keys must be 1-{MAX_KEY_LEN} bytes"
        )));
    }
    if key.chars().any(char::is_control) {
        return Err(SaveError::InvalidKey(
            "keys may not contain control characters".into(),
        ));
    }
    Ok(())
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
        }
    }

    fn check(&self) -> Result<(), String> {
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

/// A key/value document (one save slot, or the preferences).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SaveData {
    values: BTreeMap<String, SaveValue>,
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

    /// Removes every key.
    pub fn clear(&mut self) {
        self.values.clear();
    }

    /// All entries in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &SaveValue)> {
        self.values.iter()
    }

    /// Encodes the document in the current file format.
    pub fn encode(&self) -> Result<Vec<u8>, SaveError> {
        let body = serde_json::to_vec(self).map_err(|e| SaveError::Io(e.to_string()))?;
        if body.len() > MAX_SAVE_BYTES {
            return Err(SaveError::TooLarge);
        }
        let mut out = format!(
            "{SAVE_MAGIC} {SAVE_FORMAT_VERSION} {:016x} {}\n",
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
        let mut checked = SaveData::new();
        for (k, v) in data.values {
            checked
                .set(&k, v)
                .map_err(|e| SaveError::Corrupt(e.to_string()))?;
        }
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

/// Which store a slot lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StoreKind {
    /// Save games (named slots).
    Saves,
    /// Preferences (one slot, [`PREFS_SLOT`]).
    Prefs,
}

impl StoreKind {
    /// Directory / display name.
    pub fn name(self) -> &'static str {
        match self {
            StoreKind::Saves => "saves",
            StoreKind::Prefs => "prefs",
        }
    }

    /// Parses `"saves"`/`"save"` or `"prefs"`.
    pub fn from_name(name: &str) -> Option<StoreKind> {
        match name {
            "saves" | "save" => Some(StoreKind::Saves),
            "prefs" => Some(StoreKind::Prefs),
            _ => None,
        }
    }
}

/// Where save files are kept. Implementations validate slot names
/// themselves, so callers cannot bypass [`validate_slot_name`].
pub trait SaveBackend: Send + Sync + fmt::Debug {
    /// Reads a slot (`None` if it does not exist).
    fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError>;
    /// Replaces a slot atomically.
    fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError>;
    /// Deletes a slot; returns whether it existed.
    fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError>;
    /// Slot names of a store, sorted.
    fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError>;
    /// Human-readable location (for logs and the editor).
    fn location(&self) -> String;
}

/// Saves as files under a directory: `<root>/saves/<slot>.sav` and
/// `<root>/prefs/prefs.sav`.
#[derive(Debug, Clone)]
pub struct FsSaveBackend {
    root: PathBuf,
}

impl FsSaveBackend {
    /// A backend rooted at `root` (created on first write).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, store: StoreKind) -> PathBuf {
        self.root.join(store.name())
    }

    fn path(&self, store: StoreKind, slot: &str) -> Result<PathBuf, SaveError> {
        validate_slot_name(slot)?;
        Ok(self.dir(store).join(format!("{slot}.{SAVE_EXTENSION}")))
    }
}

fn io_err(path: &Path, e: std::io::Error) -> SaveError {
    SaveError::Io(format!("{}: {e}", path.display()))
}

impl SaveBackend for FsSaveBackend {
    fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
        let path = self.path(store, slot)?;
        let file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_err(&path, e)),
        };
        // Never read more than a valid save can be (a hostile or damaged
        // file could be gigabytes).
        let limit = (MAX_SAVE_BYTES + 129) as u64;
        let mut bytes = Vec::new();
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(|e| io_err(&path, e))?;
        if bytes.len() as u64 >= limit {
            return Err(SaveError::TooLarge);
        }
        Ok(Some(bytes))
    }

    fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
        let path = self.path(store, slot)?;
        if bytes.len() > MAX_SAVE_BYTES + 128 {
            return Err(SaveError::TooLarge);
        }
        let dir = self.dir(store);
        std::fs::create_dir_all(&dir).map_err(|e| io_err(&dir, e))?;
        if !path.exists() && self.list(store)?.len() >= MAX_SLOTS {
            return Err(SaveError::TooManySlots);
        }
        crate::fsutil::atomic_write(&path, bytes).map_err(|e| io_err(&path, e))
    }

    fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
        let path = self.path(store, slot)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io_err(&path, e)),
        }
    }

    fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError> {
        let dir = self.dir(store);
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io_err(&dir, e)),
        };
        crate::fsutil::remove_stale_temp_files(&dir);
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(stem) = name.strip_suffix(&format!(".{SAVE_EXTENSION}")) else {
                continue;
            };
            if validate_slot_name(stem).is_ok() && entry.file_type().is_ok_and(|t| t.is_file()) {
                out.push(stem.to_string());
            }
        }
        out.sort();
        Ok(out)
    }

    fn location(&self) -> String {
        self.root.display().to_string()
    }
}

/// Saves kept in memory (tests, editor play mode). Clones share the same
/// storage, so a store outlives the simulation that wrote it.
#[derive(Debug, Clone, Default)]
pub struct MemorySaveBackend {
    files: Arc<Mutex<BTreeMap<(StoreKind, String), Vec<u8>>>>,
}

impl MemorySaveBackend {
    /// An empty in-memory store.
    pub fn new() -> Self {
        Self::default()
    }

    fn files(&self) -> std::sync::MutexGuard<'_, BTreeMap<(StoreKind, String), Vec<u8>>> {
        // A panic while holding the lock cannot leave the map half-updated
        // (every operation is a single insert/remove), so poisoning is
        // safe to ignore.
        self.files.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Removes every slot of every store.
    pub fn clear(&self) {
        self.files().clear();
    }
}

impl SaveBackend for MemorySaveBackend {
    fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
        validate_slot_name(slot)?;
        Ok(self.files().get(&(store, slot.to_string())).cloned())
    }

    fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
        validate_slot_name(slot)?;
        if bytes.len() > MAX_SAVE_BYTES + 128 {
            return Err(SaveError::TooLarge);
        }
        let mut files = self.files();
        let key = (store, slot.to_string());
        if !files.contains_key(&key)
            && files.keys().filter(|(s, _)| *s == store).count() >= MAX_SLOTS
        {
            return Err(SaveError::TooManySlots);
        }
        files.insert(key, bytes.to_vec());
        Ok(())
    }

    fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
        validate_slot_name(slot)?;
        Ok(self.files().remove(&(store, slot.to_string())).is_some())
    }

    fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError> {
        Ok(self
            .files()
            .keys()
            .filter(|(s, _)| *s == store)
            .map(|(_, n)| n.clone())
            .collect())
    }

    fn location(&self) -> String {
        "memory".to_string()
    }
}

/// The running game's save state: the working save document, the
/// preferences and the backend they persist to. All operations are
/// synchronous, so several commits in one frame happen in call order and
/// the last one wins.
#[derive(Debug)]
pub struct SaveSystem {
    backend: Arc<dyn SaveBackend>,
    /// The working save game (`save.*` in scripts).
    pub data: SaveData,
    /// The preferences (`prefs.*` in scripts).
    pub prefs: SaveData,
    prefs_dirty: bool,
}

impl Default for SaveSystem {
    fn default() -> Self {
        Self::new(Arc::new(MemorySaveBackend::new())).0
    }
}

impl SaveSystem {
    /// A save system on `backend`. Preferences are loaded immediately; if
    /// they cannot be read the defaults are used and the error is returned
    /// alongside (for the log).
    pub fn new(backend: Arc<dyn SaveBackend>) -> (Self, Option<SaveError>) {
        let mut s = Self {
            backend,
            data: SaveData::new(),
            prefs: SaveData::new(),
            prefs_dirty: false,
        };
        let warning = s.reload_prefs().err();
        (s, warning)
    }

    /// The backend in use.
    pub fn backend(&self) -> &Arc<dyn SaveBackend> {
        &self.backend
    }

    /// Writes the working save document to `slot`.
    pub fn commit(&mut self, slot: &str) -> Result<(), SaveError> {
        validate_slot_name(slot)?;
        let bytes = self.data.encode()?;
        self.backend.write(StoreKind::Saves, slot, &bytes)
    }

    /// Replaces the working document with `slot`. Returns `Ok(false)` if the
    /// slot does not exist; corrupt slots are errors and leave the working
    /// document unchanged.
    pub fn load(&mut self, slot: &str) -> Result<bool, SaveError> {
        match self.backend.read(StoreKind::Saves, slot)? {
            None => Ok(false),
            Some(bytes) => {
                self.data = SaveData::decode(&bytes)?;
                Ok(true)
            }
        }
    }

    /// Does the slot exist?
    pub fn exists(&self, slot: &str) -> Result<bool, SaveError> {
        validate_slot_name(slot)?;
        Ok(self
            .backend
            .list(StoreKind::Saves)?
            .iter()
            .any(|s| s == slot))
    }

    /// Deletes a slot; returns whether it existed.
    pub fn delete(&mut self, slot: &str) -> Result<bool, SaveError> {
        self.backend.delete(StoreKind::Saves, slot)
    }

    /// Existing slot names, sorted.
    pub fn list(&self) -> Result<Vec<String>, SaveError> {
        self.backend.list(StoreKind::Saves)
    }

    /// Sets a preference (persisted by [`SaveSystem::save_prefs`]).
    pub fn set_pref(&mut self, key: &str, value: SaveValue) -> Result<(), SaveError> {
        self.prefs.set(key, value)?;
        self.prefs_dirty = true;
        Ok(())
    }

    /// Removes a preference.
    pub fn remove_pref(&mut self, key: &str) -> bool {
        let removed = self.prefs.remove(key);
        self.prefs_dirty |= removed;
        removed
    }

    /// Were preferences changed since they were last saved or loaded?
    pub fn prefs_dirty(&self) -> bool {
        self.prefs_dirty
    }

    /// Writes the preferences.
    pub fn save_prefs(&mut self) -> Result<(), SaveError> {
        let bytes = self.prefs.encode()?;
        self.backend.write(StoreKind::Prefs, PREFS_SLOT, &bytes)?;
        self.prefs_dirty = false;
        Ok(())
    }

    /// Writes the preferences if they changed (e.g. when the game exits).
    pub fn flush_prefs(&mut self) -> Result<(), SaveError> {
        if self.prefs_dirty {
            self.save_prefs()
        } else {
            Ok(())
        }
    }

    /// Re-reads the preferences, discarding unsaved changes. On error the
    /// preferences are reset to empty defaults.
    pub fn reload_prefs(&mut self) -> Result<(), SaveError> {
        self.prefs_dirty = false;
        let result = self
            .backend
            .read(StoreKind::Prefs, PREFS_SLOT)
            .and_then(|bytes| bytes.map(|b| SaveData::decode(&b)).transpose());
        match result {
            Ok(Some(prefs)) => {
                self.prefs = prefs;
                Ok(())
            }
            Ok(None) => {
                self.prefs = SaveData::new();
                Ok(())
            }
            Err(e) => {
                self.prefs = SaveData::new();
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(SaveData::decode(b"EMBERSAVE 3 0000000000000000 2\n{}").is_err());
        assert_eq!(
            SaveData::decode(b"EMBERSAVE 3 0000000000000000 2\n{}"),
            Err(SaveError::UnsupportedVersion(3))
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
        assert_eq!(saves.data, every_type());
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
        // Corrupt prefs: defaults plus a warning.
        backend
            .write(StoreKind::Prefs, PREFS_SLOT, b"nonsense")
            .unwrap();
        let (fresh, warning) = SaveSystem::new(backend);
        assert!(warning.is_some());
        assert!(fresh.prefs.is_empty());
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
        assert_eq!(saves.data, every_type());
        // A torn file written by a non-atomic tool is detected, not loaded.
        std::fs::write(&path, &next[..next.len() - 7]).unwrap();
        assert!(matches!(saves.load("slot"), Err(SaveError::Corrupt(_))));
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

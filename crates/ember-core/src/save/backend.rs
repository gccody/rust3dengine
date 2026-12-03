//! Where save files live: the filesystem for shipped games, memory for tests
//! and the editor's play mode.
//!
//! Slot names are case-insensitive everywhere (`Slot1` and `slot1` are the
//! same slot) because they are on Windows and on default macOS volumes but
//! not on Linux: a game that relied on case would behave differently per
//! platform. Backends store the lowercase form ([`canonical_slot_name`]);
//! files written with another case by an older engine are still found.
//!
//! Several processes may share a save directory (two instances of a game,
//! the editor's `user` save mode next to a running player, a cloud-sync
//! tool), so a backend never deletes a temporary file another process may be
//! writing: orphans of crashed writes are removed once, when the backend is
//! created, and only when they are older than
//! [`crate::fsutil::STALE_TEMP_AGE`].

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::{MAX_SAVE_BYTES, MAX_SLOTS, SAVE_EXTENSION, SaveError, validate_slot_name};

/// Extension appended to a save file's name for its backup copy
/// (`slot1.sav.bak`).
pub const BACKUP_EXTENSION: &str = "bak";

/// Validates a slot name ([`validate_slot_name`]) and returns the form it is
/// stored under: lowercase.
pub fn canonical_slot_name(name: &str) -> Result<String, SaveError> {
    validate_slot_name(name)?;
    Ok(name.to_ascii_lowercase())
}

/// Which store a slot lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StoreKind {
    /// Save games (named slots).
    Saves,
    /// Preferences (one slot, [`super::PREFS_SLOT`]).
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
/// themselves, so callers cannot bypass [`validate_slot_name`], and treat
/// them case-insensitively (see the module docs).
pub trait SaveBackend: Send + Sync + fmt::Debug {
    /// Reads a slot (`None` if it does not exist).
    fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError>;
    /// Replaces a slot atomically.
    fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError>;
    /// Deletes a slot (and its backup); returns whether it existed.
    fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError>;
    /// Slot names of a store (lowercase), sorted.
    fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError>;
    /// Human-readable location (for logs and the editor).
    fn location(&self) -> String;
    /// Reads the previous version of a slot, kept by the last write, if the
    /// backend keeps backups (the default does not).
    fn read_backup(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
        validate_slot_name(slot)?;
        let _ = store;
        Ok(None)
    }
}

/// Saves as files under a directory: `<root>/saves/<slot>.sav` and
/// `<root>/prefs/prefs.sav`, each with the previous version kept as
/// `<slot>.sav.bak`.
#[derive(Debug, Clone)]
pub struct FsSaveBackend {
    root: PathBuf,
}

impl FsSaveBackend {
    /// A backend rooted at `root` (created on first write). Temporaries
    /// orphaned there by crashed writes long ago are removed.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let backend = Self { root: root.into() };
        for store in [StoreKind::Saves, StoreKind::Prefs] {
            crate::fsutil::remove_stale_temp_files(
                &backend.dir(store),
                crate::fsutil::STALE_TEMP_AGE,
            );
        }
        backend
    }

    /// The root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, store: StoreKind) -> PathBuf {
        self.root.join(store.name())
    }

    fn path(&self, store: StoreKind, slot: &str) -> Result<PathBuf, SaveError> {
        let slot = canonical_slot_name(slot)?;
        Ok(self.dir(store).join(format!("{slot}.{SAVE_EXTENSION}")))
    }

    fn backup_path(path: &Path) -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{BACKUP_EXTENSION}"));
        path.with_file_name(name)
    }

    /// Save files of `slot` whose name differs from the canonical one only
    /// by case (written on a case-sensitive filesystem by an older engine).
    fn case_variants(&self, store: StoreKind, slot: &str) -> Vec<PathBuf> {
        let Ok(canonical) = canonical_slot_name(slot) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(self.dir(store)) else {
            return Vec::new();
        };
        let suffix = format!(".{SAVE_EXTENSION}");
        let mut out: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_string();
                let stem = name.strip_suffix(&suffix)?;
                (stem != canonical && stem.eq_ignore_ascii_case(&canonical)).then(|| e.path())
            })
            .collect();
        out.sort();
        out
    }
}

fn io_err(path: &Path, e: std::io::Error) -> SaveError {
    SaveError::Io(format!("{}: {e}", path.display()))
}

/// Reads a file of at most a valid save's size (a hostile or damaged file
/// could be gigabytes); `None` if it does not exist.
fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, SaveError> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(path, e)),
    };
    let limit = (MAX_SAVE_BYTES + 129) as u64;
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|e| io_err(path, e))?;
    if bytes.len() as u64 >= limit {
        return Err(SaveError::TooLarge);
    }
    Ok(Some(bytes))
}

impl SaveBackend for FsSaveBackend {
    fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
        let path = self.path(store, slot)?;
        match read_bounded(&path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => match self.case_variants(store, slot).first() {
                Some(legacy) => read_bounded(legacy),
                None => Ok(None),
            },
        }
    }

    fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
        let path = self.path(store, slot)?;
        if bytes.len() > MAX_SAVE_BYTES + 128 {
            return Err(SaveError::TooLarge);
        }
        let dir = self.dir(store);
        std::fs::create_dir_all(&dir).map_err(|e| io_err(&dir, e))?;
        let variants = self.case_variants(store, slot);
        if !path.exists() && variants.is_empty() && self.list(store)?.len() >= MAX_SLOTS {
            return Err(SaveError::TooManySlots);
        }
        // A file of another case would shadow or duplicate the slot: its
        // content becomes the backup of the first canonical write.
        if !path.exists()
            && let Some(legacy) = variants.first()
        {
            let _ = std::fs::rename(legacy, Self::backup_path(&path));
        }
        crate::fsutil::atomic_write_with_backup(&path, &Self::backup_path(&path), bytes)
            .map_err(|e| io_err(&path, e))?;
        for v in self.case_variants(store, slot) {
            let _ = std::fs::remove_file(v);
        }
        Ok(())
    }

    fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
        let path = self.path(store, slot)?;
        let mut existed = false;
        for p in std::iter::once(path.clone()).chain(self.case_variants(store, slot)) {
            match std::fs::remove_file(&p) {
                Ok(()) => existed = true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_err(&p, e)),
            }
        }
        let backup = Self::backup_path(&path);
        match std::fs::remove_file(&backup) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(&backup, e)),
        }
        Ok(existed)
    }

    fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError> {
        let dir = self.dir(store);
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io_err(&dir, e)),
        };
        let suffix = format!(".{SAVE_EXTENSION}");
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(stem) = name.strip_suffix(&suffix) else {
                continue;
            };
            if validate_slot_name(stem).is_ok() && entry.file_type().is_ok_and(|t| t.is_file()) {
                out.push(stem.to_ascii_lowercase());
            }
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    fn location(&self) -> String {
        self.root.display().to_string()
    }

    fn read_backup(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
        let path = self.path(store, slot)?;
        read_bounded(&Self::backup_path(&path))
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
        let slot = canonical_slot_name(slot)?;
        Ok(self.files().get(&(store, slot)).cloned())
    }

    fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
        let slot = canonical_slot_name(slot)?;
        if bytes.len() > MAX_SAVE_BYTES + 128 {
            return Err(SaveError::TooLarge);
        }
        let mut files = self.files();
        let key = (store, slot);
        if !files.contains_key(&key)
            && files.keys().filter(|(s, _)| *s == store).count() >= MAX_SLOTS
        {
            return Err(SaveError::TooManySlots);
        }
        files.insert(key, bytes.to_vec());
        Ok(())
    }

    fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
        let slot = canonical_slot_name(slot)?;
        Ok(self.files().remove(&(store, slot)).is_some())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_never_deletes_another_writers_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let writer = FsSaveBackend::new(dir.path());
        let lister = FsSaveBackend::new(dir.path());
        writer.write(StoreKind::Saves, "slot", b"v1").unwrap();
        // Another process is half-way through writing the next version.
        let in_flight = dir.path().join(format!(
            "saves/{}999-0-slot.sav",
            crate::fsutil::TEMP_PREFIX
        ));
        std::fs::write(&in_flight, b"partial").unwrap();
        for _ in 0..10 {
            assert!(
                lister
                    .list(StoreKind::Saves)
                    .unwrap()
                    .contains(&"slot".to_string())
            );
            assert!(lister.read(StoreKind::Saves, "slot").unwrap().is_some());
            lister.write(StoreKind::Saves, "other", b"x").unwrap();
        }
        assert!(in_flight.exists(), "the other writer can still rename it");
        // A backend created later does not touch a fresh temporary either...
        let _ = FsSaveBackend::new(dir.path());
        assert!(in_flight.exists());
        // ...but removes one orphaned by a crash long ago.
        std::fs::File::options()
            .write(true)
            .open(&in_flight)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - 2 * crate::fsutil::STALE_TEMP_AGE)
            .unwrap();
        let _ = FsSaveBackend::new(dir.path());
        assert!(!in_flight.exists());
    }

    #[test]
    fn concurrent_writers_and_listers_never_fail() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let writer = std::thread::spawn({
            let root = root.clone();
            move || {
                let b = FsSaveBackend::new(&root);
                (0..40)
                    .filter(|i| {
                        b.write(StoreKind::Saves, "slot", format!("v{i}").as_bytes())
                            .is_err()
                    })
                    .count()
            }
        });
        let lister = std::thread::spawn(move || {
            let b = FsSaveBackend::new(&root);
            for _ in 0..200 {
                let _ = b.list(StoreKind::Saves);
                let _ = b.write(StoreKind::Saves, "other", b"x");
            }
        });
        lister.join().unwrap();
        assert_eq!(writer.join().unwrap(), 0, "no write may fail");
    }

    #[test]
    fn slot_names_are_case_insensitive() {
        let dir = tempfile::tempdir().unwrap();
        let fs = FsSaveBackend::new(dir.path());
        let mem = MemorySaveBackend::new();
        for backend in [&fs as &dyn SaveBackend, &mem] {
            backend.write(StoreKind::Saves, "Slot1", b"a").unwrap();
            backend.write(StoreKind::Saves, "slot1", b"b").unwrap();
            assert_eq!(backend.list(StoreKind::Saves).unwrap(), vec!["slot1"]);
            assert_eq!(
                backend.read(StoreKind::Saves, "SLOT1").unwrap(),
                Some(b"b".to_vec())
            );
            assert!(backend.delete(StoreKind::Saves, "sLoT1").unwrap());
            assert!(backend.list(StoreKind::Saves).unwrap().is_empty());
        }
        assert!(
            dir.path()
                .join("saves")
                .read_dir()
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn files_of_another_case_from_older_engines_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let backend = FsSaveBackend::new(dir.path());
        std::fs::create_dir_all(dir.path().join("saves")).unwrap();
        std::fs::write(dir.path().join("saves/Hero.sav"), b"old").unwrap();
        assert_eq!(backend.list(StoreKind::Saves).unwrap(), vec!["hero"]);
        assert_eq!(
            backend.read(StoreKind::Saves, "hero").unwrap(),
            Some(b"old".to_vec())
        );
        // The first write replaces it with the canonical file; the old
        // content becomes the backup.
        backend.write(StoreKind::Saves, "HERO", b"new").unwrap();
        assert!(!dir.path().join("saves/Hero.sav").exists());
        assert_eq!(
            std::fs::read(dir.path().join("saves/hero.sav")).unwrap(),
            b"new"
        );
        assert_eq!(
            backend.read_backup(StoreKind::Saves, "hero").unwrap(),
            Some(b"old".to_vec())
        );
        assert!(backend.delete(StoreKind::Saves, "hero").unwrap());
        assert_eq!(backend.read_backup(StoreKind::Saves, "hero").unwrap(), None);
    }
}

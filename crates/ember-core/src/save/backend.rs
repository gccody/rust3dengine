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
//!
//! A legacy file whose name differs only by case is never simply deleted:
//! on a case-sensitive filesystem it may be a distinct old save, and on a
//! case-insensitive one it may be the very file just written under its old
//! spelling. It is kept as a backup (`<name>.sav.bak`) unless it is the
//! same file as the canonical one.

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

/// Identifies one stored version of a slot, so summaries can be cached
/// until the slot changes on disk (also when another process rewrites it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotVersion {
    /// Size in bytes.
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch (or a write
    /// counter for in-memory stores).
    pub modified: u128,
    /// A file identity that changes with every atomic replacement where the
    /// platform has one (the inode on Unix), else 0.
    pub file_id: u64,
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
    /// Replaces a slot atomically without replacing its backup: used when
    /// the current version is known to be damaged, so the intact backup it
    /// was recovered from is not overwritten by it. The default is
    /// [`SaveBackend::write`] (for backends without backups).
    fn write_keeping_backup(
        &self,
        store: StoreKind,
        slot: &str,
        bytes: &[u8],
    ) -> Result<(), SaveError> {
        self.write(store, slot, bytes)
    }
    /// The stored version of a slot (`None` if it does not exist or the
    /// backend cannot tell; callers then must not cache what they read).
    fn version(&self, store: StoreKind, slot: &str) -> Result<Option<SlotVersion>, SaveError> {
        validate_slot_name(slot)?;
        let _ = store;
        Ok(None)
    }
    /// Problems the backend recovered from since the last call (a cloud
    /// mirror that could not be reached while the local write succeeded),
    /// for the game's log; [`super::SaveSystem::take_warnings`] includes
    /// them. The default has none.
    fn take_warnings(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Are `a` and `b` the same file (also through another spelling on a
/// case-insensitive filesystem)? Unknown counts as the same, so callers
/// never remove a file they cannot tell apart.
fn same_file(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return true;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ma.dev() == mb.dev() && ma.ino() == mb.ino()
    }
    #[cfg(not(unix))]
    {
        // Without a portable file identity, two names in one directory
        // that differ only by case are assumed to be one file (the
        // default on Windows and macOS).
        let _ = (ma, mb);
        true
    }
}

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> u64 {
    0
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
        self.case_variants_with(store, slot, &format!(".{SAVE_EXTENSION}"))
    }

    /// Files named `<slot><suffix>` with the slot spelled in another case.
    fn case_variants_with(&self, store: StoreKind, slot: &str, suffix: &str) -> Vec<PathBuf> {
        let Ok(canonical) = canonical_slot_name(slot) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(self.dir(store)) else {
            return Vec::new();
        };
        let mut out: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_string();
                let stem = name.strip_suffix(suffix)?;
                (stem != canonical && stem.eq_ignore_ascii_case(&canonical)).then(|| e.path())
            })
            .collect();
        out.sort();
        out
    }
}

impl FsSaveBackend {
    /// Writes a slot, replacing its backup with the current version when
    /// `keep_backup` is set (see [`SaveBackend::write_keeping_backup`]).
    fn write_impl(
        &self,
        store: StoreKind,
        slot: &str,
        bytes: &[u8],
        keep_backup: bool,
    ) -> Result<(), SaveError> {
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
        if keep_backup
            && !path.exists()
            && let Some(legacy) = variants.first()
        {
            let _ = std::fs::rename(legacy, Self::backup_path(&path));
        }
        if keep_backup {
            crate::fsutil::atomic_write_with_backup(&path, &Self::backup_path(&path), bytes)
        } else {
            crate::fsutil::atomic_write(&path, bytes)
        }
        .map_err(|e| io_err(&path, e))?;
        // Other spellings left over: keep each as its own backup so no data
        // is lost, unless it is the file just written (a case-insensitive
        // filesystem that kept the old spelling).
        for v in self.case_variants(store, slot) {
            if !same_file(&v, &path) {
                let _ = std::fs::rename(&v, Self::backup_path(&v));
            }
        }
        Ok(())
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
        self.write_impl(store, slot, bytes, true)
    }

    fn write_keeping_backup(
        &self,
        store: StoreKind,
        slot: &str,
        bytes: &[u8],
    ) -> Result<(), SaveError> {
        self.write_impl(store, slot, bytes, false)
    }

    fn version(&self, store: StoreKind, slot: &str) -> Result<Option<SlotVersion>, SaveError> {
        let path = self.path(store, slot)?;
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match self.case_variants(store, slot).first() {
                    Some(legacy) => std::fs::metadata(legacy).map_err(|e| io_err(legacy, e))?,
                    None => return Ok(None),
                }
            }
            Err(e) => return Err(io_err(&path, e)),
        };
        let Some(modified) = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        else {
            return Ok(None);
        };
        Ok(Some(SlotVersion {
            size: meta.len(),
            modified: modified.as_nanos(),
            file_id: file_id(&meta),
        }))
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
        let backup_suffix = format!(".{SAVE_EXTENSION}.{BACKUP_EXTENSION}");
        let backups = std::iter::once(Self::backup_path(&path)).chain(self.case_variants_with(
            store,
            slot,
            &backup_suffix,
        ));
        for backup in backups {
            match std::fs::remove_file(&backup) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_err(&backup, e)),
            }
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
    files: Arc<Mutex<MemoryFiles>>,
}

/// The contents of a [`MemorySaveBackend`].
#[derive(Debug, Default)]
struct MemoryFiles {
    /// Bytes and write number per slot.
    slots: BTreeMap<(StoreKind, String), (Vec<u8>, u64)>,
    /// Writes so far (versions slots for [`SaveBackend::version`]).
    writes: u64,
}

impl MemorySaveBackend {
    /// An empty in-memory store.
    pub fn new() -> Self {
        Self::default()
    }

    fn files(&self) -> std::sync::MutexGuard<'_, MemoryFiles> {
        // A panic while holding the lock cannot leave the map half-updated
        // (every operation is a single insert/remove), so poisoning is
        // safe to ignore.
        self.files.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Removes every slot of every store.
    pub fn clear(&self) {
        self.files().slots.clear();
    }
}

impl SaveBackend for MemorySaveBackend {
    fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
        let slot = canonical_slot_name(slot)?;
        Ok(self
            .files()
            .slots
            .get(&(store, slot))
            .map(|(bytes, _)| bytes.clone()))
    }

    fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
        let slot = canonical_slot_name(slot)?;
        if bytes.len() > MAX_SAVE_BYTES + 128 {
            return Err(SaveError::TooLarge);
        }
        let mut files = self.files();
        let key = (store, slot);
        if !files.slots.contains_key(&key)
            && files.slots.keys().filter(|(s, _)| *s == store).count() >= MAX_SLOTS
        {
            return Err(SaveError::TooManySlots);
        }
        files.writes += 1;
        let n = files.writes;
        files.slots.insert(key, (bytes.to_vec(), n));
        Ok(())
    }

    fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
        let slot = canonical_slot_name(slot)?;
        Ok(self.files().slots.remove(&(store, slot)).is_some())
    }

    fn version(&self, store: StoreKind, slot: &str) -> Result<Option<SlotVersion>, SaveError> {
        let slot = canonical_slot_name(slot)?;
        Ok(self
            .files()
            .slots
            .get(&(store, slot))
            .map(|(bytes, n)| SlotVersion {
                size: bytes.len() as u64,
                modified: u128::from(*n),
                file_id: 0,
            }))
    }

    fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError> {
        Ok(self
            .files()
            .slots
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

    /// Does the filesystem holding `dir` treat names that differ only by
    /// case as one file (the default on Windows and macOS)?
    fn ignores_case(dir: &Path) -> bool {
        std::fs::write(dir.join("case_probe"), b"").unwrap();
        let found = dir.join("CASE_PROBE").exists();
        std::fs::remove_file(dir.join("case_probe")).unwrap();
        found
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
        if !ignores_case(dir.path()) {
            // Elsewhere both spellings name the canonical file.
            assert!(!dir.path().join("saves/Hero.sav").exists());
        }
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

    #[test]
    fn writing_never_deletes_another_spelling() {
        // A case-sensitive filesystem with a distinct old save under
        // another spelling next to the canonical file: it is kept as a
        // backup, not deleted.
        let dir = tempfile::tempdir().unwrap();
        if ignores_case(dir.path()) {
            // Two such files cannot exist side by side here.
            return;
        }
        let backend = FsSaveBackend::new(dir.path());
        let saves = dir.path().join("saves");
        std::fs::create_dir_all(&saves).unwrap();
        std::fs::write(saves.join("slot1.sav"), b"current").unwrap();
        std::fs::write(saves.join("Slot1.sav"), b"distinct old save").unwrap();
        backend.write(StoreKind::Saves, "slot1", b"new").unwrap();
        assert_eq!(std::fs::read(saves.join("slot1.sav")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(saves.join("Slot1.sav.bak")).unwrap(),
            b"distinct old save"
        );
        assert_eq!(backend.list(StoreKind::Saves).unwrap(), vec!["slot1"]);
        // Deleting the slot removes those backups too.
        assert!(backend.delete(StoreKind::Saves, "slot1").unwrap());
        assert!(saves.read_dir().unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn writing_keeps_the_old_spelling_of_the_same_file() {
        // A case-insensitive filesystem that kept the old spelling: the
        // directory entry `Slot1.sav` names the file just written (modelled
        // with a symbolic link where names are case-sensitive, as is where
        // they are not). It must not be removed.
        let dir = tempfile::tempdir().unwrap();
        let backend = FsSaveBackend::new(dir.path());
        let saves = dir.path().join("saves");
        backend.write(StoreKind::Saves, "slot1", b"v1").unwrap();
        if !ignores_case(dir.path()) {
            std::os::unix::fs::symlink(saves.join("slot1.sav"), saves.join("Slot1.sav")).unwrap();
        }
        backend.write(StoreKind::Saves, "slot1", b"v2").unwrap();
        assert_eq!(std::fs::read(saves.join("Slot1.sav")).unwrap(), b"v2");
    }

    #[test]
    fn versions_change_with_every_write() {
        let dir = tempfile::tempdir().unwrap();
        let fs = FsSaveBackend::new(dir.path());
        let mem = MemorySaveBackend::new();
        for backend in [&fs as &dyn SaveBackend, &mem] {
            assert_eq!(backend.version(StoreKind::Saves, "a").unwrap(), None);
            backend.write(StoreKind::Saves, "a", b"same").unwrap();
            let v1 = backend.version(StoreKind::Saves, "A").unwrap().unwrap();
            assert_eq!(v1.size, 4);
            backend.write(StoreKind::Saves, "a", b"same").unwrap();
            let v2 = backend.version(StoreKind::Saves, "a").unwrap().unwrap();
            assert_ne!(v1, v2, "same size and content, new version");
        }
    }

    #[test]
    fn writing_a_damaged_slot_can_keep_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let backend = FsSaveBackend::new(dir.path());
        backend.write(StoreKind::Saves, "a", b"good").unwrap();
        backend.write(StoreKind::Saves, "a", b"damaged").unwrap();
        backend
            .write_keeping_backup(StoreKind::Saves, "a", b"fixed")
            .unwrap();
        assert_eq!(
            backend.read_backup(StoreKind::Saves, "a").unwrap(),
            Some(b"good".to_vec())
        );
        assert_eq!(
            backend.read(StoreKind::Saves, "a").unwrap(),
            Some(b"fixed".to_vec())
        );
    }
}

//! The running game's save state: the working document, the preferences,
//! slot summaries, backups and background commits.
//!
//! A synchronous commit encodes, writes and `fsync`s on the calling thread;
//! a multi-megabyte save on a slow disk (or behind an antivirus scanner)
//! takes longer than a frame. [`SaveSystem::commit_async`] therefore
//! encodes a snapshot on the calling thread (so later edits of the working
//! document do not leak into it) and hands the bytes to one background
//! writer thread, which writes jobs in submission order. Loads, deletes and
//! synchronous commits first wait for queued writes of the same system, so
//! they always observe the order the game asked for, and dropping the
//! system waits for queued writes to finish. Summaries for load screens
//! ([`SaveSystem::slot_info`]) never wait: a slot with a queued commit is
//! summarized from the snapshot being written, other slots from disk,
//! cached until the file changes. A background commit counts as pending
//! ([`SaveSystem::pending_commits`]) until its result has been taken, so a
//! game never sees "not saving any more" before it can see the outcome.
//!
//! When a slot (or the preferences) turns out to be damaged on load, the
//! backup the backend kept of its previous version (see
//! [`super::SaveBackend::read_backup`]) is loaded instead and a warning is
//! queued ([`SaveSystem::take_warnings`]). The next write of that slot then
//! leaves the backup alone, so the damaged version never replaces the
//! intact one.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use super::{
    MemorySaveBackend, PREFS_SLOT, SaveBackend, SaveData, SaveError, SlotVersion, StoreKind,
    canonical_slot_name,
};

/// What a load screen shows about a slot without loading it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SlotInfo {
    /// Slot name (lowercase).
    pub slot: String,
    /// When the slot was committed, in seconds since the Unix epoch (0 if
    /// the save predates timestamps).
    pub saved_at: u64,
    /// Size of the save file in bytes.
    pub size: usize,
    /// The game's schema version stored with the save.
    pub schema_version: i64,
    /// The save's metadata (display name, level, play time, ...).
    pub meta: BTreeMap<String, String>,
}

enum Job {
    Write {
        store: StoreKind,
        slot: String,
        bytes: Vec<u8>,
        /// Leave the backup alone (the current version is damaged).
        keep_backup: bool,
    },
    Flush(mpsc::Sender<()>),
}

/// State shared with the writer thread.
#[derive(Default)]
struct Shared {
    /// Queued or running writes per slot.
    in_flight: BTreeMap<String, usize>,
    /// Results not yet taken by [`SaveSystem::take_commit_results`].
    finished: Vec<(String, Result<(), SaveError>)>,
}

/// The background writer (see the module docs).
struct AsyncWriter {
    jobs: Option<mpsc::Sender<Job>>,
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
}

fn lock(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    // Every critical section is a few map operations that cannot leave the
    // state inconsistent, so a poisoned lock is still usable.
    shared.lock().unwrap_or_else(|p| p.into_inner())
}

impl AsyncWriter {
    fn spawn(backend: Arc<dyn SaveBackend>) -> std::io::Result<AsyncWriter> {
        let (tx, rx) = mpsc::channel::<Job>();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let worker_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("ember-save".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        Job::Write {
                            store,
                            slot,
                            bytes,
                            keep_backup,
                        } => {
                            let result = if keep_backup {
                                backend.write_keeping_backup(store, &slot, &bytes)
                            } else {
                                backend.write(store, &slot, &bytes)
                            };
                            let mut s = lock(&worker_shared);
                            if let Some(n) = s.in_flight.get_mut(&slot) {
                                *n -= 1;
                                if *n == 0 {
                                    s.in_flight.remove(&slot);
                                }
                            }
                            s.finished.push((slot, result));
                        }
                        Job::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })?;
        Ok(AsyncWriter {
            jobs: Some(tx),
            shared,
            thread: Some(thread),
        })
    }

    fn submit(
        &self,
        store: StoreKind,
        slot: String,
        bytes: Vec<u8>,
        keep_backup: bool,
    ) -> Result<(), SaveError> {
        let Some(jobs) = &self.jobs else {
            return Err(SaveError::Io("the save writer has stopped".into()));
        };
        *lock(&self.shared)
            .in_flight
            .entry(slot.clone())
            .or_default() += 1;
        jobs.send(Job::Write {
            store,
            slot: slot.clone(),
            bytes,
            keep_backup,
        })
        .map_err(|_| {
            let mut s = lock(&self.shared);
            s.in_flight.remove(&slot);
            SaveError::Io("the save writer has stopped".into())
        })
    }

    /// Blocks until every job submitted so far has run.
    fn flush(&self) {
        if lock(&self.shared).in_flight.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        if let Some(jobs) = &self.jobs
            && jobs.send(Job::Flush(tx)).is_ok()
        {
            let _ = rx.recv();
        }
    }
}

impl Drop for AsyncWriter {
    fn drop(&mut self) {
        // Closing the channel lets the thread finish the queue and exit.
        self.jobs.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The running game's save state: the working save document, the
/// preferences and the backend they persist to. Operations happen in call
/// order: several commits in one frame (synchronous or not) are written in
/// that order and the last one wins.
pub struct SaveSystem {
    backend: Arc<dyn SaveBackend>,
    /// The working save game (`save.*` in scripts).
    pub data: SaveData,
    /// The preferences (`prefs.*` in scripts).
    pub prefs: SaveData,
    prefs_dirty: bool,
    writer: Option<AsyncWriter>,
    /// Summaries read from disk, with the version they were read from.
    info_cache: BTreeMap<String, (SlotVersion, SlotInfo)>,
    /// Summaries of the latest commit per slot (used while it is queued).
    committed_info: BTreeMap<String, SlotInfo>,
    /// Slots loaded from their backup because the current version is
    /// damaged: their next write keeps the backup.
    damaged: BTreeSet<(StoreKind, String)>,
    warnings: Vec<String>,
    warned: BTreeSet<(StoreKind, String)>,
    /// Outcomes of commits finished on a backend replaced by
    /// [`SaveSystem::set_backend`], not taken yet.
    carried: Vec<(String, Result<(), SaveError>)>,
}

impl std::fmt::Debug for SaveSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveSystem")
            .field("backend", &self.backend)
            .field("keys", &self.data.len())
            .field("prefs", &self.prefs.len())
            .field("prefs_dirty", &self.prefs_dirty)
            .finish_non_exhaustive()
    }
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
            writer: None,
            info_cache: BTreeMap::new(),
            committed_info: BTreeMap::new(),
            damaged: BTreeSet::new(),
            warnings: Vec::new(),
            warned: BTreeSet::new(),
            carried: Vec::new(),
        };
        let warning = s.reload_prefs().err();
        (s, warning)
    }

    /// Moves to another backend while the game runs (the editor's "save
    /// games while playing" changed mid-play). The game keeps its working
    /// save document and its preferences as they are (unsaved preference
    /// changes are written to the new backend by the next save); commits
    /// queued on the old backend finish there first and their outcomes are
    /// still reported by [`SaveSystem::take_commit_results`]. Slots and
    /// summaries are read from the new backend from now on.
    pub fn set_backend(&mut self, backend: Arc<dyn SaveBackend>) {
        self.flush_commits();
        let finished = self.take_commit_results();
        self.carried.extend(finished);
        // Finished: dropping it joins an idle thread.
        self.writer = None;
        self.backend = backend;
        self.info_cache.clear();
        self.committed_info.clear();
        self.damaged.clear();
        self.warned.clear();
    }

    /// The backend in use.
    pub fn backend(&self) -> &Arc<dyn SaveBackend> {
        &self.backend
    }

    /// Waits for every queued background commit.
    pub fn flush_commits(&self) {
        if let Some(w) = &self.writer {
            w.flush();
        }
    }

    /// Encodes the working document for `slot`, stamping the commit time,
    /// and remembers its summary.
    fn encode_for(&mut self, slot: &str) -> Result<(String, Vec<u8>), SaveError> {
        let slot = canonical_slot_name(slot)?;
        self.data.set_saved_at(super::unix_now());
        let bytes = self.data.encode()?;
        self.info_cache.remove(&slot);
        let info = summary(&slot, &self.data, bytes.len());
        self.committed_info.insert(slot.clone(), info);
        Ok((slot, bytes))
    }

    /// Does the next write of `slot` have to keep its backup? (Clears the
    /// mark: one write replaces the damaged version.)
    fn take_damaged(&mut self, store: StoreKind, slot: &str) -> bool {
        self.damaged.remove(&(store, slot.to_string()))
    }

    /// Writes synchronously, keeping the backup of a damaged slot.
    fn write_now(&mut self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
        if self.take_damaged(store, slot) {
            self.backend.write_keeping_backup(store, slot, bytes)
        } else {
            self.backend.write(store, slot, bytes)
        }
    }

    /// Writes the working save document to `slot` and waits for the disk.
    pub fn commit(&mut self, slot: &str) -> Result<(), SaveError> {
        let (slot, bytes) = self.encode_for(slot)?;
        self.flush_commits();
        self.write_now(StoreKind::Saves, &slot, &bytes)
    }

    /// Queues a write of the working save document to `slot` and returns
    /// at once (see the module docs). Validation and encoding errors are
    /// returned immediately; the outcome of the write is reported by
    /// [`SaveSystem::take_commit_results`]. If no background thread can be
    /// started the write happens synchronously.
    pub fn commit_async(&mut self, slot: &str) -> Result<(), SaveError> {
        let (slot, bytes) = self.encode_for(slot)?;
        if self.writer.is_none() {
            match AsyncWriter::spawn(Arc::clone(&self.backend)) {
                Ok(w) => self.writer = Some(w),
                Err(e) => {
                    self.warnings.push(format!(
                        "cannot start the background save writer ({e}); saving synchronously"
                    ));
                    return self.write_now(StoreKind::Saves, &slot, &bytes);
                }
            }
        }
        let keep_backup = self.take_damaged(StoreKind::Saves, &slot);
        match &self.writer {
            Some(w) => w.submit(StoreKind::Saves, slot, bytes, keep_backup),
            None => Ok(()),
        }
    }

    /// Background commits whose outcome has not been taken yet with
    /// [`SaveSystem::take_commit_results`] (queued, running or finished).
    pub fn pending_commits(&self) -> usize {
        self.carried.len()
            + self.writer.as_ref().map_or(0, |w| {
                let s = lock(&w.shared);
                s.in_flight.values().sum::<usize>() + s.finished.len()
            })
    }

    /// Is a background commit of `slot` queued or running?
    fn commit_queued(&self, slot: &str) -> bool {
        self.writer
            .as_ref()
            .is_some_and(|w| lock(&w.shared).in_flight.contains_key(slot))
    }

    /// Outcomes of finished background commits since the last call, in
    /// completion order, as `(slot, result)`.
    pub fn take_commit_results(&mut self) -> Vec<(String, Result<(), SaveError>)> {
        let mut out = std::mem::take(&mut self.carried);
        if let Some(w) = &self.writer {
            out.append(&mut lock(&w.shared).finished);
        }
        out
    }

    /// Warnings about recovered problems (a damaged slot loaded from its
    /// backup, a mirror the backend could not reach, see
    /// [`SaveBackend::take_warnings`]) since the last call.
    pub fn take_warnings(&mut self) -> Vec<String> {
        let mut out = std::mem::take(&mut self.warnings);
        out.extend(self.backend.take_warnings());
        out
    }

    /// Returns `true` the first time it is called for `(store, key)`: lets
    /// callers warn once per key about values of an unexpected type.
    pub fn first_warning_for(&mut self, store: StoreKind, key: &str) -> bool {
        self.warned.insert((store, key.to_string()))
    }

    /// Reads and decodes a stored document, falling back to its backup
    /// when it is damaged (and marking it so its next write keeps the
    /// backup). `None` if it does not exist.
    fn read_document(
        &mut self,
        store: StoreKind,
        slot: &str,
    ) -> Result<Option<(SaveData, usize)>, SaveError> {
        let primary = match self.backend.read(store, slot)? {
            None => return Ok(None),
            Some(bytes) => SaveData::decode(&bytes).map(|d| (d, bytes.len())),
        };
        match primary {
            Ok(found) => Ok(Some(found)),
            Err(e @ (SaveError::Corrupt(_) | SaveError::TooLarge)) => {
                let backup = self
                    .backend
                    .read_backup(store, slot)
                    .ok()
                    .flatten()
                    .and_then(|b| SaveData::decode(&b).ok().map(|d| (d, b.len())));
                match backup {
                    Some(found) => {
                        let what = match store {
                            StoreKind::Saves => format!("save slot `{slot}`"),
                            StoreKind::Prefs => "the preferences file".to_string(),
                        };
                        self.warnings.push(format!(
                            "{what} is damaged ({e}); loaded the previous version from its backup"
                        ));
                        self.damaged.insert((store, slot.to_string()));
                        Ok(Some(found))
                    }
                    None => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Reads a save slot after the queued commits (see
    /// [`SaveSystem::read_document`]).
    fn read_slot(&mut self, slot: &str) -> Result<Option<(SaveData, usize)>, SaveError> {
        let slot = canonical_slot_name(slot)?;
        self.flush_commits();
        self.read_document(StoreKind::Saves, &slot)
    }

    /// Replaces the working document with `slot`. Returns `Ok(false)` if the
    /// slot does not exist. A damaged slot loads its backup (with a warning)
    /// if one is intact; otherwise the error is returned and the working
    /// document is unchanged.
    pub fn load(&mut self, slot: &str) -> Result<bool, SaveError> {
        match self.read_slot(slot)? {
            None => Ok(false),
            Some((data, _)) => {
                self.data = data;
                Ok(true)
            }
        }
    }

    /// A summary of `slot` (commit time, size, schema version, metadata)
    /// without touching the working document and without waiting for
    /// queued commits: a slot being written is summarized from the queued
    /// snapshot. Summaries read from disk are cached until the stored file
    /// changes (by this system or another process).
    pub fn slot_info(&mut self, slot: &str) -> Result<Option<SlotInfo>, SaveError> {
        let slot = canonical_slot_name(slot)?;
        if self.commit_queued(&slot)
            && let Some(info) = self.committed_info.get(&slot)
        {
            return Ok(Some(info.clone()));
        }
        let version = self.backend.version(StoreKind::Saves, &slot)?;
        if let (Some(v), Some((cached, info))) = (version, self.info_cache.get(&slot))
            && v == *cached
        {
            return Ok(Some(info.clone()));
        }
        let Some((data, size)) = self.read_document(StoreKind::Saves, &slot)? else {
            self.info_cache.remove(&slot);
            return Ok(None);
        };
        let info = summary(&slot, &data, size);
        match version {
            Some(v) => {
                self.info_cache.insert(slot, (v, info.clone()));
            }
            None => {
                self.info_cache.remove(&slot);
            }
        }
        Ok(Some(info))
    }

    /// Does the slot exist in the store? A slot whose first background
    /// commit is still queued is not guessed at: the call waits for the
    /// queued commits (as a load does), so the answer is `false` if that
    /// commit fails. Slots already stored answer at once.
    pub fn exists(&self, slot: &str) -> Result<bool, SaveError> {
        let slot = canonical_slot_name(slot)?;
        if self.backend.list(StoreKind::Saves)?.contains(&slot) {
            return Ok(true);
        }
        if !self.commit_queued(&slot) {
            return Ok(false);
        }
        self.flush_commits();
        Ok(self.backend.list(StoreKind::Saves)?.contains(&slot))
    }

    /// Is a background commit of `slot` queued or running (see
    /// [`SaveSystem::commit_async`])?
    pub fn is_committing(&self, slot: &str) -> Result<bool, SaveError> {
        Ok(self.commit_queued(&canonical_slot_name(slot)?))
    }

    /// Deletes a slot (and its backup); returns whether it existed.
    pub fn delete(&mut self, slot: &str) -> Result<bool, SaveError> {
        let slot = canonical_slot_name(slot)?;
        self.flush_commits();
        self.info_cache.remove(&slot);
        self.committed_info.remove(&slot);
        self.damaged.remove(&(StoreKind::Saves, slot.clone()));
        self.backend.delete(StoreKind::Saves, &slot)
    }

    fn list_uncached(&self) -> Result<Vec<String>, SaveError> {
        let mut slots = self.backend.list(StoreKind::Saves)?;
        if let Some(w) = &self.writer {
            slots.extend(lock(&w.shared).in_flight.keys().cloned());
            slots.sort();
            slots.dedup();
        }
        Ok(slots)
    }

    /// Existing slot names (lowercase, sorted), including slots whose first
    /// background commit is still queued. Cheap enough to call every frame:
    /// summaries stay cached until their files change.
    pub fn list(&mut self) -> Result<Vec<String>, SaveError> {
        let slots = self.list_uncached()?;
        // Forget summaries of slots that disappeared.
        self.info_cache
            .retain(|k, _| slots.binary_search(k).is_ok());
        Ok(slots)
    }

    /// Sets a preference (persisted by [`SaveSystem::save_prefs`]).
    pub fn set_pref(&mut self, key: &str, value: super::SaveValue) -> Result<(), SaveError> {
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

    /// Marks the preferences as changed (after editing [`SaveSystem::prefs`]
    /// directly, e.g. its schema version).
    pub fn mark_prefs_dirty(&mut self) {
        self.prefs_dirty = true;
    }

    /// Were preferences changed since they were last saved or loaded?
    pub fn prefs_dirty(&self) -> bool {
        self.prefs_dirty
    }

    /// Writes the preferences.
    pub fn save_prefs(&mut self) -> Result<(), SaveError> {
        let bytes = self.prefs.encode()?;
        self.write_now(StoreKind::Prefs, PREFS_SLOT, &bytes)?;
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

    /// Re-reads the preferences, discarding unsaved changes. A damaged file
    /// falls back to its backup (with a warning); if that fails too the
    /// preferences are reset to empty defaults and the error is returned.
    pub fn reload_prefs(&mut self) -> Result<(), SaveError> {
        self.prefs_dirty = false;
        let result = self
            .read_document(StoreKind::Prefs, PREFS_SLOT)
            .map(|found| found.map(|(prefs, _)| prefs));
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

/// The summary of a decoded save.
fn summary(slot: &str, data: &SaveData, size: usize) -> SlotInfo {
    SlotInfo {
        slot: slot.to_string(),
        saved_at: data.saved_at(),
        size,
        schema_version: data.schema_version(),
        meta: data
            .meta_entries()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{FsSaveBackend, SaveValue};
    use super::*;
    use std::sync::Condvar;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn system(dir: &std::path::Path) -> SaveSystem {
        SaveSystem::new(Arc::new(FsSaveBackend::new(dir))).0
    }

    #[test]
    fn switching_backends_mid_game_keeps_the_game_state() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let mut s = system(a.path());
        s.data.set("coins", SaveValue::Int(7)).unwrap();
        s.set_pref("volume", SaveValue::Float(0.5)).unwrap();
        s.commit_async("one").unwrap();
        s.set_backend(Arc::new(FsSaveBackend::new(b.path())));
        // The queued commit finished on the old backend and is reported.
        assert!(a.path().join("saves/one.sav").is_file());
        assert_eq!(s.pending_commits(), 1);
        let results = s.take_commit_results();
        assert_eq!(results.len(), 1);
        assert!(results[0].1.is_ok());
        assert_eq!(s.pending_commits(), 0);
        // The working document and the preferences are the game's.
        assert_eq!(s.data.get("coins"), Some(&SaveValue::Int(7)));
        assert_eq!(s.prefs.get("volume"), Some(&SaveValue::Float(0.5)));
        assert!(s.prefs_dirty(), "unsaved preferences stay unsaved");
        // Slots come from the new backend now.
        assert!(!s.exists("one").unwrap());
        s.commit("two").unwrap();
        assert!(b.path().join("saves/two.sav").is_file());
        assert!(!a.path().join("saves/two.sav").exists());
        s.flush_prefs().unwrap();
        assert!(b.path().join("prefs/prefs.sav").is_file());
    }

    #[test]
    fn async_commits_keep_order_and_report_results() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = system(dir.path());
        for i in 0..20 {
            s.data.set("i", SaveValue::Int(i)).unwrap();
            s.commit_async("Slot").unwrap();
        }
        // Edits after queueing do not leak into the queued snapshots.
        s.data.set("i", SaveValue::Int(-1)).unwrap();
        assert!(s.exists("slot").unwrap(), "queued slots are listed");
        s.flush_commits();
        // Written, but pending until the outcome has been taken.
        assert_eq!(s.pending_commits(), 20);
        let results = s.take_commit_results();
        assert_eq!(s.pending_commits(), 0);
        assert_eq!(results.len(), 20);
        assert!(results.iter().all(|(slot, r)| slot == "slot" && r.is_ok()));
        assert!(s.take_commit_results().is_empty());
        assert!(s.load("slot").unwrap());
        assert_eq!(s.data.get("i"), Some(&SaveValue::Int(19)), "last one wins");
        // A synchronous commit after async ones is written last.
        s.data.set("i", SaveValue::Int(100)).unwrap();
        s.commit_async("slot").unwrap();
        s.data.set("i", SaveValue::Int(200)).unwrap();
        s.commit("slot").unwrap();
        assert!(s.load("slot").unwrap());
        assert_eq!(s.data.get("i"), Some(&SaveValue::Int(200)));
        // Validation errors are immediate.
        assert!(s.commit_async("../x").is_err());
    }

    #[test]
    fn exists_waits_for_a_queued_first_commit_and_sees_its_failure() {
        // A backend whose writes of `bad` fail.
        #[derive(Debug, Default)]
        struct Failing(MemorySaveBackend);
        impl SaveBackend for Failing {
            fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
                self.0.read(store, slot)
            }
            fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
                if slot == "bad" {
                    return Err(SaveError::Io("disk full".into()));
                }
                self.0.write(store, slot, bytes)
            }
            fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
                self.0.delete(store, slot)
            }
            fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError> {
                self.0.list(store)
            }
            fn location(&self) -> String {
                "failing".into()
            }
        }
        let (mut s, _) = SaveSystem::new(Arc::new(Failing::default()));
        s.commit_async("bad").unwrap();
        s.commit_async("good").unwrap();
        assert!(!s.exists("bad").unwrap(), "the failed first commit");
        assert!(s.exists("GOOD").unwrap());
        assert!(!s.is_committing("good").unwrap());
        let results = s.take_commit_results();
        assert!(results.iter().any(|(slot, r)| slot == "bad" && r.is_err()));
        assert!(s.exists("bad").is_ok_and(|e| !e));
        assert!(s.exists("../x").is_err());
    }

    #[test]
    fn dropping_the_system_finishes_queued_writes() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = system(dir.path());
            s.data
                .set("big", SaveValue::Str("x".repeat(60_000)))
                .unwrap();
            for i in 0..5 {
                s.data.set("n", SaveValue::Int(i)).unwrap();
                s.commit_async("slot").unwrap();
            }
        }
        let mut s = system(dir.path());
        assert!(s.load("slot").unwrap());
        assert_eq!(s.data.get("n"), Some(&SaveValue::Int(4)));
    }

    #[test]
    fn a_damaged_slot_loads_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = system(dir.path());
        s.data.set("level", SaveValue::Int(1)).unwrap();
        s.commit("slot").unwrap();
        s.data.set("level", SaveValue::Int(2)).unwrap();
        s.commit("slot").unwrap();
        // The disk damages the newest version.
        let path = dir.path().join("saves/slot.sav");
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 3;
        bytes[last] ^= 0x20;
        std::fs::write(&path, &bytes).unwrap();
        s.data.clear();
        assert!(s.load("slot").unwrap());
        assert_eq!(s.data.get("level"), Some(&SaveValue::Int(1)));
        let warnings = s.take_warnings();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("backup"), "{warnings:?}");
        // Both damaged: an error, the working document is kept.
        std::fs::write(dir.path().join("saves/slot.sav.bak"), b"junk").unwrap();
        s.data.set("keep", SaveValue::Bool(true)).unwrap();
        assert!(matches!(s.load("slot"), Err(SaveError::Corrupt(_))));
        assert_eq!(s.data.get("keep"), Some(&SaveValue::Bool(true)));
        // Damaged again with an intact backup, then saved.
        s.commit("slot").unwrap();
        s.data.set("level", SaveValue::Int(1)).unwrap();
        s.commit("slot").unwrap();
        std::fs::write(&path, b"junk").unwrap();
        assert!(s.load("slot").unwrap());
        assert_eq!(s.data.get("level"), Some(&SaveValue::Int(1)));
        // Saving again replaces the damaged version but keeps the intact
        // backup (the damaged file must not become the backup).
        s.data.set("level", SaveValue::Int(3)).unwrap();
        s.commit("slot").unwrap();
        let backup = std::fs::read(dir.path().join("saves/slot.sav.bak")).unwrap();
        assert_eq!(
            SaveData::decode(&backup).unwrap().get("level"),
            Some(&SaveValue::Int(1))
        );
        // Later writes rotate the backup as usual.
        s.commit("slot").unwrap();
        let backup = std::fs::read(dir.path().join("saves/slot.sav.bak")).unwrap();
        assert_eq!(
            SaveData::decode(&backup).unwrap().get("level"),
            Some(&SaveValue::Int(3))
        );
    }

    #[test]
    fn slot_info_reads_metadata_without_loading() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = system(dir.path());
        s.data.set("hp", SaveValue::Int(7)).unwrap();
        s.data.set_meta("name", "Forest – day 3").unwrap();
        s.data.set_schema_version(3).unwrap();
        s.commit("a").unwrap();
        s.data.clear();
        s.data.set_schema_version(0).unwrap();
        let info = s.slot_info("A").unwrap().unwrap();
        assert_eq!(info.slot, "a");
        assert_eq!(
            info.meta.get("name").map(String::as_str),
            Some("Forest – day 3")
        );
        assert_eq!(info.schema_version, 3);
        assert!(info.saved_at > 1_600_000_000, "{}", info.saved_at);
        assert!(info.size > 20);
        assert!(s.data.is_empty(), "the working document is untouched");
        assert_eq!(s.slot_info("missing").unwrap(), None);
        // Committing refreshes the cached summary.
        s.data.set_meta("name", "Cave").unwrap();
        s.commit("a").unwrap();
        assert_eq!(
            s.slot_info("a")
                .unwrap()
                .unwrap()
                .meta
                .get("name")
                .map(String::as_str),
            Some("Cave")
        );
        assert!(s.delete("a").unwrap());
        assert_eq!(s.slot_info("a").unwrap(), None);
    }

    /// A backend that counts reads and can hold writes back.
    #[derive(Debug, Default)]
    struct Probe {
        inner: MemorySaveBackend,
        reads: AtomicUsize,
        writes_done: AtomicUsize,
        /// Writes wait while this is `true` (at most 5 s, so a regression
        /// fails instead of hanging).
        held: Mutex<bool>,
        released: Condvar,
    }

    impl Probe {
        fn hold(&self, on: bool) {
            *self.held.lock().unwrap() = on;
            self.released.notify_all();
        }
    }

    impl SaveBackend for Probe {
        fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.inner.read(store, slot)
        }
        fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
            let mut held = self.held.lock().unwrap();
            while *held {
                let (guard, wait) = self
                    .released
                    .wait_timeout(held, std::time::Duration::from_secs(5))
                    .unwrap();
                held = guard;
                if wait.timed_out() {
                    break;
                }
            }
            drop(held);
            let result = self.inner.write(store, slot, bytes);
            self.writes_done.fetch_add(1, Ordering::SeqCst);
            result
        }
        fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
            self.inner.delete(store, slot)
        }
        fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError> {
            self.inner.list(store)
        }
        fn location(&self) -> String {
            "probe".into()
        }
        fn version(&self, store: StoreKind, slot: &str) -> Result<Option<SlotVersion>, SaveError> {
            self.inner.version(store, slot)
        }
    }

    #[test]
    fn summaries_never_wait_for_commits_and_stay_cached() {
        let probe = Arc::new(Probe::default());
        let (mut s, _) = SaveSystem::new(probe.clone());
        s.data.set_meta("name", "Forest").unwrap();
        s.commit("a").unwrap();
        // A slow background commit is running: the load screen still gets
        // the summary at once, from the snapshot being written.
        probe.hold(true);
        s.data.set_meta("name", "Cave").unwrap();
        s.commit_async("a").unwrap();
        let info = s.slot_info("a").unwrap().unwrap();
        assert_eq!(
            probe.writes_done.load(Ordering::SeqCst),
            1,
            "slot_info waited for the commit"
        );
        assert_eq!(info.meta.get("name").map(String::as_str), Some("Cave"));
        assert!(s.pending_commits() > 0);
        probe.hold(false);
        s.flush_commits();
        assert!(s.take_commit_results().iter().all(|(_, r)| r.is_ok()));
        // A menu calling list() and slot_info() every frame decodes the
        // slot once.
        let before = probe.reads.load(Ordering::SeqCst);
        for _ in 0..10 {
            assert_eq!(s.list().unwrap(), vec!["a"]);
            assert_eq!(
                s.slot_info("a")
                    .unwrap()
                    .unwrap()
                    .meta
                    .get("name")
                    .map(String::as_str),
                Some("Cave")
            );
        }
        assert_eq!(probe.reads.load(Ordering::SeqCst) - before, 1);
        // Another process rewriting the slot invalidates the summary.
        let mut other = SaveData::new();
        other.set_meta("name", "Peak").unwrap();
        probe
            .inner
            .write(StoreKind::Saves, "a", &other.encode().unwrap())
            .unwrap();
        assert_eq!(
            s.slot_info("a")
                .unwrap()
                .unwrap()
                .meta
                .get("name")
                .map(String::as_str),
            Some("Peak")
        );
    }

    #[test]
    fn damaged_prefs_load_their_backup_and_keep_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = system(dir.path());
        s.set_pref("volume", SaveValue::Float(0.5)).unwrap();
        s.save_prefs().unwrap();
        s.set_pref("volume", SaveValue::Float(0.7)).unwrap();
        s.save_prefs().unwrap();
        let path = dir.path().join("prefs/prefs.sav");
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 3;
        bytes[last] ^= 0x20;
        std::fs::write(&path, &bytes).unwrap();
        // Restarting the game: the previous preferences, not the defaults.
        let (mut s, err) = SaveSystem::new(Arc::new(FsSaveBackend::new(dir.path())));
        assert!(err.is_none(), "{err:?}");
        assert_eq!(s.prefs.get("volume"), Some(&SaveValue::Float(0.5)));
        assert!(s.take_warnings()[0].contains("preferences"));
        // Saving does not turn the damaged file into the backup.
        s.set_pref("volume", SaveValue::Float(0.9)).unwrap();
        s.save_prefs().unwrap();
        let backup = std::fs::read(dir.path().join("prefs/prefs.sav.bak")).unwrap();
        assert_eq!(
            SaveData::decode(&backup).unwrap().get("volume"),
            Some(&SaveValue::Float(0.5))
        );
        s.reload_prefs().unwrap();
        assert_eq!(s.prefs.get("volume"), Some(&SaveValue::Float(0.9)));
    }
}

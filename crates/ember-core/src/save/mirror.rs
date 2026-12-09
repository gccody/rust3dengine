//! Cloud and platform save storage: a [`SaveBackend`] that keeps every
//! slot in a primary store and mirrors it to a second one.
//!
//! Platforms keep saves in their own storage (Steam Cloud, console save
//! data, a game's own server). The engine reaches every store through
//! [`SaveBackend`], which a host implements for its platform and installs
//! with `Simulation::set_save_backend`; scripts and the save format do not
//! change. Most cloud services are *mirrors* of a local copy rather than
//! the only copy: a game must keep working offline, and a slow upload must
//! not make a save fail. [`MirroredSaveBackend`] is that composition:
//!
//! * writes and deletes go to the primary (the local files) first; its
//!   result is the result of the operation. They are then repeated on the
//!   mirror, whose failures are warnings ([`SaveBackend::take_warnings`],
//!   logged by the game) and never fail the save;
//! * reads come from the primary; a slot only the mirror has (the first
//!   start on a new machine) is read from the mirror and copied to the
//!   primary;
//! * listings are the union of both stores.
//!
//! The primary is authoritative: when both hold a slot, the primary's
//! version is used. Services that need conflict resolution between devices
//! implement [`SaveBackend`] directly. Writes run on the save system's
//! background thread when a game commits asynchronously, so a mirror that
//! blocks on the network does not stall frames.

use std::sync::{Arc, Mutex};

use super::backend::{SaveBackend, SlotVersion, StoreKind};
use super::{MAX_SLOTS, SaveError};

/// Most mirror warnings kept between two [`SaveBackend::take_warnings`]
/// calls (older ones are dropped, so an unreachable mirror cannot grow
/// memory without bound).
const MAX_WARNINGS: usize = 64;

/// A primary store mirrored to a second one (see the module docs).
#[derive(Debug)]
pub struct MirroredSaveBackend {
    primary: Arc<dyn SaveBackend>,
    mirror: Arc<dyn SaveBackend>,
    warnings: Mutex<Vec<String>>,
}

impl MirroredSaveBackend {
    /// Mirrors `primary` (authoritative, usually local files) to `mirror`.
    pub fn new(primary: Arc<dyn SaveBackend>, mirror: Arc<dyn SaveBackend>) -> Self {
        Self {
            primary,
            mirror,
            warnings: Mutex::new(Vec::new()),
        }
    }

    /// The authoritative store.
    pub fn primary(&self) -> &Arc<dyn SaveBackend> {
        &self.primary
    }

    /// The mirrored store.
    pub fn mirror(&self) -> &Arc<dyn SaveBackend> {
        &self.mirror
    }

    fn warn(&self, what: &str, store: StoreKind, slot: &str, e: &SaveError) {
        // A poisoned lock only means another thread panicked while pushing
        // a string; the list is still usable.
        let mut w = self.warnings.lock().unwrap_or_else(|p| p.into_inner());
        if w.len() >= MAX_WARNINGS {
            w.remove(0);
        }
        w.push(format!(
            "save mirror ({}): {what} of {} `{slot}` failed: {e}",
            self.mirror.location(),
            store.name()
        ));
    }
}

impl SaveBackend for MirroredSaveBackend {
    fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
        if let Some(bytes) = self.primary.read(store, slot)? {
            return Ok(Some(bytes));
        }
        match self.mirror.read(store, slot) {
            Ok(Some(bytes)) => {
                // Restore the local copy so the next start works offline.
                if let Err(e) = self.primary.write(store, slot, &bytes) {
                    self.warn("restoring", store, slot, &e);
                }
                Ok(Some(bytes))
            }
            Ok(None) => Ok(None),
            Err(e) => {
                self.warn("reading", store, slot, &e);
                Ok(None)
            }
        }
    }

    fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
        self.primary.write(store, slot, bytes)?;
        if let Err(e) = self.mirror.write(store, slot, bytes) {
            self.warn("writing", store, slot, &e);
        }
        Ok(())
    }

    fn write_keeping_backup(
        &self,
        store: StoreKind,
        slot: &str,
        bytes: &[u8],
    ) -> Result<(), SaveError> {
        self.primary.write_keeping_backup(store, slot, bytes)?;
        if let Err(e) = self.mirror.write(store, slot, bytes) {
            self.warn("writing", store, slot, &e);
        }
        Ok(())
    }

    fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
        let local = self.primary.delete(store, slot)?;
        let remote = match self.mirror.delete(store, slot) {
            Ok(existed) => existed,
            Err(e) => {
                self.warn("deleting", store, slot, &e);
                false
            }
        };
        Ok(local || remote)
    }

    fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError> {
        let mut slots = self.primary.list(store)?;
        match self.mirror.list(store) {
            Ok(remote) => {
                slots.extend(remote);
                slots.sort();
                slots.dedup();
                slots.truncate(MAX_SLOTS);
            }
            Err(e) => self.warn("listing", store, "*", &e),
        }
        Ok(slots)
    }

    fn location(&self) -> String {
        format!(
            "{} (mirrored to {})",
            self.primary.location(),
            self.mirror.location()
        )
    }

    fn read_backup(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
        self.primary.read_backup(store, slot)
    }

    fn version(&self, store: StoreKind, slot: &str) -> Result<Option<SlotVersion>, SaveError> {
        // Only the primary's copy is cached by version; a slot that only
        // the mirror has reports none, so it is not cached until restored.
        self.primary.version(store, slot)
    }

    fn take_warnings(&self) -> Vec<String> {
        let mut out = std::mem::take(&mut *self.warnings.lock().unwrap_or_else(|p| p.into_inner()));
        out.extend(self.primary.take_warnings());
        out.extend(self.mirror.take_warnings());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save::{MemorySaveBackend, SaveData, SaveSystem, SaveValue};

    /// A mirror that is offline (every call fails) until switched on.
    #[derive(Debug, Default)]
    struct Flaky {
        inner: MemorySaveBackend,
        online: std::sync::atomic::AtomicBool,
    }

    impl Flaky {
        fn check(&self) -> Result<(), SaveError> {
            if self.online.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(())
            } else {
                Err(SaveError::Io("offline".into()))
            }
        }
    }

    impl SaveBackend for Flaky {
        fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
            self.check()?;
            self.inner.read(store, slot)
        }
        fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
            self.check()?;
            self.inner.write(store, slot, bytes)
        }
        fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
            self.check()?;
            self.inner.delete(store, slot)
        }
        fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError> {
            self.check()?;
            self.inner.list(store)
        }
        fn location(&self) -> String {
            "flaky".into()
        }
    }

    fn doc(coins: i64) -> Vec<u8> {
        let mut d = SaveData::new();
        d.set("coins", SaveValue::Int(coins)).unwrap();
        d.encode().unwrap()
    }

    #[test]
    fn writes_reach_both_and_a_new_machine_restores_from_the_mirror() {
        let cloud = Arc::new(MemorySaveBackend::new());
        let local = Arc::new(MemorySaveBackend::new());
        let m = MirroredSaveBackend::new(local.clone(), cloud.clone());
        m.write(StoreKind::Saves, "slot1", &doc(3)).unwrap();
        assert_eq!(cloud.read(StoreKind::Saves, "slot1").unwrap(), Some(doc(3)));
        assert!(m.take_warnings().is_empty());
        // A second machine: empty local store, same cloud.
        let local2 = Arc::new(MemorySaveBackend::new());
        let m2 = MirroredSaveBackend::new(local2.clone(), cloud.clone());
        assert_eq!(m2.list(StoreKind::Saves).unwrap(), vec!["slot1"]);
        assert_eq!(m2.read(StoreKind::Saves, "slot1").unwrap(), Some(doc(3)));
        assert_eq!(
            local2.read(StoreKind::Saves, "slot1").unwrap(),
            Some(doc(3)),
            "restored locally"
        );
        // The primary wins when both have the slot.
        local2.write(StoreKind::Saves, "slot1", &doc(9)).unwrap();
        assert_eq!(m2.read(StoreKind::Saves, "slot1").unwrap(), Some(doc(9)));
        // Deleting removes it from both.
        assert!(m2.delete(StoreKind::Saves, "slot1").unwrap());
        assert_eq!(cloud.read(StoreKind::Saves, "slot1").unwrap(), None);
        assert!(m2.location().contains("mirrored"));
    }

    #[test]
    fn an_offline_mirror_never_fails_a_save() {
        let local = Arc::new(MemorySaveBackend::new());
        let cloud = Arc::new(Flaky::default());
        let backend = Arc::new(MirroredSaveBackend::new(local.clone(), cloud.clone()));
        let (mut saves, warning) = SaveSystem::new(backend.clone());
        assert!(warning.is_none(), "an offline mirror is no error");
        saves.data.set("coins", SaveValue::Int(5)).unwrap();
        saves.commit("slot1").unwrap();
        saves.commit_async("slot2").unwrap();
        saves.flush_commits();
        assert_eq!(saves.take_commit_results().len(), 1);
        assert!(saves.exists("slot1").unwrap() && saves.exists("slot2").unwrap());
        assert_eq!(saves.list().unwrap(), vec!["slot1", "slot2"]);
        let warnings = saves.take_warnings();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("writing") && w.contains("offline")),
            "{warnings:?}"
        );
        assert!(saves.take_warnings().is_empty(), "taken");
        // Back online: the next commit reaches the cloud.
        cloud
            .online
            .store(true, std::sync::atomic::Ordering::SeqCst);
        saves.commit("slot1").unwrap();
        assert!(
            cloud
                .inner
                .read(StoreKind::Saves, "slot1")
                .unwrap()
                .is_some()
        );
        // Warnings are bounded while offline for long.
        cloud
            .online
            .store(false, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..200 {
            backend.write(StoreKind::Saves, "slot1", &doc(1)).unwrap();
        }
        assert_eq!(backend.take_warnings().len(), MAX_WARNINGS);
    }
}

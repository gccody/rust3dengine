//! Tells the editor when other programs change project files on disk.
//!
//! The GUI only repaints when something happens (input, a timer, a worker finishing), so a
//! file saved by another program (a paint program exporting a texture, a modeller
//! re-exporting a `.glb`, `git checkout`) used to show up in the asset browser and its
//! thumbnails only once the user moved the mouse again; and without the GUI (headless
//! mode, RPC clients) the script checker's names and tags trusted a project snapshot for
//! up to five seconds. The watcher listens to the operating system's file notifications
//! (inotify, FSEvents, ReadDirectoryChangesW through `notify`) for both: it collects the
//! changed project paths and calls a wake function (the GUI repaints; the next frame takes
//! them with [`ProjectWatcher::take`], refreshes the file list and lets the previews check
//! their files right away), and it counts changes ([`ProjectWatcher::changes`]) so the
//! name index ([`super::find_lint`]) reads the project again exactly when something in it
//! changed. [`EditorCore::watch_disk`](super::EditorCore::watch_disk) starts the one
//! watcher of an editor, in the GUI and in headless mode alike.
//!
//! Only changes count: opening or reading a file (the editor reads files all the time,
//! which would wake it again) is ignored, as are hidden paths (the `.ember` cache, `.git`,
//! the temporary files of atomic saves). Build output folders are not reported as
//! changed files, but still counted (scripts and scenes in them are part of the listing
//! the name index reads).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use notify::event::{AccessKind, AccessMode, EventKind, MetadataKind, ModifyKind};
use notify::{RecursiveMode, Watcher};

/// Changed paths remembered between two frames; more than this reports "everything".
const MAX_PATHS: usize = 4096;

/// What changed since the last [`ProjectWatcher::take`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileChanges {
    /// Changed, created or removed files and folders (project paths, `/`-separated).
    pub paths: BTreeSet<String>,
    /// Too many changes (or the system dropped events): treat every file as changed.
    pub everything: bool,
}

impl FileChanges {
    /// Whether a change to `path` is reported.
    pub fn contains(&self, path: &str) -> bool {
        self.everything || self.paths.contains(path)
    }
}

/// Watches a project folder (see the module docs). Stops when dropped.
pub struct ProjectWatcher {
    _watcher: notify::RecommendedWatcher,
    changes: Arc<Mutex<FileChanges>>,
    count: Arc<AtomicU64>,
}

impl std::fmt::Debug for ProjectWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectWatcher").finish_non_exhaustive()
    }
}

impl ProjectWatcher {
    /// Watches `root` and everything below it; `wake` is called (on the watcher's thread)
    /// whenever a new change is recorded.
    pub fn start(root: &Path, wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        let root: PathBuf = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let changes = Arc::new(Mutex::new(FileChanges::default()));
        let count = Arc::new(AtomicU64::new(0));
        let sink = changes.clone();
        let counter = count.clone();
        let base = root.clone();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let mut changes = sink.lock().unwrap_or_else(PoisonError::into_inner);
            let new = match res {
                Ok(event) => {
                    if touches(&base, &event) {
                        // Counted before the wake, so whoever it wakes sees the count.
                        counter.fetch_add(1, Ordering::Release);
                    }
                    record(&base, &event, &mut changes)
                }
                // The system dropped events: anything may have changed.
                Err(_) => {
                    counter.fetch_add(1, Ordering::Release);
                    !std::mem::replace(&mut changes.everything, true)
                }
            };
            drop(changes);
            if new {
                wake();
            }
        })
        .map_err(|e| e.to_string())?;
        watcher
            .watch(&root, RecursiveMode::Recursive)
            .map_err(|e| format!("{}: {e}", root.display()))?;
        Ok(Self {
            _watcher: watcher,
            changes,
            count,
        })
    }

    /// A counter that moves on with every change to a visible project path (build output
    /// included) and whenever the system dropped events. Shared: it keeps counting while
    /// the watcher lives and stops moving once it is dropped.
    pub fn changes(&self) -> Arc<AtomicU64> {
        self.count.clone()
    }

    /// The changes since the last call (`None` when nothing changed).
    pub fn take(&self) -> Option<FileChanges> {
        let mut changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        if changes.paths.is_empty() && !changes.everything {
            return None;
        }
        Some(std::mem::take(&mut *changes))
    }
}

/// Whether an event kind changes a file (reading, opening and access-time updates do not).
fn is_change(kind: &EventKind) -> bool {
    match kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) => false,
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)) => false,
        _ => true,
    }
}

/// Build output folders (never part of the game, see `export::is_packable`).
pub fn is_build_output(path: &str) -> bool {
    matches!(
        path.split('/').next(),
        Some("target" | "dist" | "build" | "export")
    )
}

/// The project path of `path` below `root`, unless it is hidden.
fn visible_path(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<&str> = rel
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<_>>()?;
    if parts.is_empty() || parts.iter().any(|p| p.starts_with('.')) {
        return None;
    }
    Some(parts.join("/"))
}

/// The project path of `path` below `root`, unless it is hidden or build output.
fn project_path(root: &Path, path: &Path) -> Option<String> {
    visible_path(root, path).filter(|rel| !is_build_output(rel))
}

/// Whether `event` changes a visible path below `root` (build output included).
fn touches(root: &Path, event: &notify::Event) -> bool {
    is_change(&event.kind) && event.paths.iter().any(|p| visible_path(root, p).is_some())
}

/// Adds the project paths `event` changed to `changes`; returns whether anything new was
/// recorded.
fn record(root: &Path, event: &notify::Event, changes: &mut FileChanges) -> bool {
    if !is_change(&event.kind) {
        return false;
    }
    let mut new = false;
    for path in &event.paths {
        let Some(rel) = project_path(root, path) else {
            continue;
        };
        if changes.everything {
            continue;
        }
        if changes.paths.len() >= MAX_PATHS {
            changes.paths.clear();
            changes.everything = true;
            return true;
        }
        new |= changes.paths.insert(rel);
    }
    new
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange};
    use std::sync::mpsc;
    use std::time::Duration;

    fn event(kind: EventKind, path: &Path) -> notify::Event {
        notify::Event::new(kind).add_path(path.to_path_buf())
    }

    #[test]
    fn only_changes_to_visible_project_files_count() {
        let root = Path::new("/p");
        let mut c = FileChanges::default();
        let write = EventKind::Modify(ModifyKind::Data(DataChange::Any));
        assert!(record(
            root,
            &event(write, Path::new("/p/tex/a.png")),
            &mut c
        ));
        assert!(
            !record(root, &event(write, Path::new("/p/tex/a.png")), &mut c),
            "known"
        );
        let open = EventKind::Access(AccessKind::Open(AccessMode::Read));
        assert!(!record(root, &event(open, Path::new("/p/b.png")), &mut c));
        let close = EventKind::Access(AccessKind::Close(AccessMode::Write));
        assert!(record(root, &event(close, Path::new("/p/b.png")), &mut c));
        let created = EventKind::Create(CreateKind::File);
        for hidden in [
            "/p/.ember/cache/x.bin",
            "/p/.git/index",
            "/p/mats/.ember-tmp-1-2-m.material.ron",
            "/p/target/debug/x",
            "/elsewhere/x.png",
        ] {
            assert!(
                !record(root, &event(created, Path::new(hidden)), &mut c),
                "{hidden}"
            );
        }
        assert_eq!(
            c.paths.iter().map(String::as_str).collect::<Vec<_>>(),
            ["b.png", "tex/a.png"]
        );
        assert!(c.contains("b.png") && !c.contains("c.png"));
        // Counted (for the name index): visible changes, build output included.
        assert!(touches(root, &event(write, Path::new("/p/tex/a.png"))));
        assert!(touches(root, &event(created, Path::new("/p/export/x.spk"))));
        assert!(!touches(root, &event(created, Path::new("/p/.git/index"))));
        assert!(!touches(root, &event(open, Path::new("/p/b.png"))));
        assert!(!touches(root, &event(created, Path::new("/elsewhere/x"))));
    }

    #[test]
    fn a_flood_of_changes_reports_everything() {
        let root = Path::new("/p");
        let mut c = FileChanges::default();
        let created = EventKind::Create(CreateKind::File);
        for i in 0..=MAX_PATHS {
            record(root, &event(created, &root.join(format!("f{i}"))), &mut c);
        }
        assert!(c.everything && c.paths.is_empty());
        assert!(c.contains("anything"));
    }

    /// A real watcher on a temporary project: a file written by "another program" wakes
    /// the editor and is reported once.
    #[test]
    fn writes_wake_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("mats")).unwrap();
        let (tx, rx) = mpsc::channel();
        let watcher = ProjectWatcher::start(dir.path(), move || {
            let _ = tx.send(());
        })
        .unwrap();
        let count = watcher.changes();
        assert_eq!(count.load(Ordering::Acquire), 0);
        std::fs::write(dir.path().join(".hidden"), b"x").unwrap();
        std::fs::write(dir.path().join("mats/a.material.ron"), b"()").unwrap();
        // Blocks until the notification arrives (no sleeps).
        rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let mut seen = FileChanges::default();
        while !seen.contains("mats/a.material.ron") {
            if let Some(c) = watcher.take() {
                seen.paths.extend(c.paths);
                seen.everything |= c.everything;
            } else {
                rx.recv_timeout(Duration::from_secs(30)).unwrap();
            }
        }
        assert!(!seen.paths.iter().any(|p| p.starts_with('.')));
        assert!(count.load(Ordering::Acquire) > 0);
    }
}

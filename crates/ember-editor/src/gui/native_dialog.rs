//! The system's file dialog for File → Import, with the built-in browser as the fallback.
//!
//! Users expect the desktop's own file chooser (its bookmarks, recent files, search,
//! sandbox permissions), so the Import dialog opens it when one is available, through
//! `rfd`: the xdg-desktop-portal on Linux (libdbus is loaded at run time, no GTK; `zenity`
//! when no portal answers), the platform dialogs on Windows and macOS. On a bare X session
//! without a portal or `zenity`, or with `EMBER_FILE_DIALOG=builtin`, only the built-in
//! browser of [`super::import_dialog`] is offered, and it always stays usable next to the
//! system dialog.
//!
//! The system dialog runs while the editor keeps drawing: [`NativeDialogs::request`] only
//! records what to open; the app opens it at the end of the frame with its window as the
//! parent ([`NativeDialogs::launch`], the dialog is created on the main thread as macOS
//! requires and waited for on a worker thread), and the Import dialog collects the chosen
//! paths with [`NativeDialogs::take_result`].

use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// What a system dialog picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickKind {
    /// One or more files.
    Files,
    /// One folder (imported whole).
    Folder,
}

/// Opens a system dialog on the calling (main) thread and returns the blocking wait for
/// its result, run on a worker thread. `None` from the wait: cancelled or failed.
pub type Opener =
    Box<dyn FnMut(PickKind, &Path, Option<&winit::window::Window>) -> PendingPick + Send + 'static>;

/// The blocking wait for an open system dialog's paths.
pub type PendingPick = Box<dyn FnOnce() -> Option<Vec<PathBuf>> + Send + 'static>;

/// Which file dialog the editor uses (the `EMBER_FILE_DIALOG` environment variable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogSetting {
    /// The system dialog when one is available (the default).
    Auto,
    /// Always offer the system dialog.
    System,
    /// Only the built-in browser.
    Builtin,
}

impl DialogSetting {
    /// Parses `EMBER_FILE_DIALOG` (`system`, `builtin`; anything else is `Auto`).
    #[must_use]
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("system" | "native") => Self::System,
            Some("builtin" | "built-in" | "none" | "0") => Self::Builtin,
            _ => Self::Auto,
        }
    }
}

/// What the probe found on a Linux desktop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinuxProbe {
    /// A D-Bus session bus can be reached (address set, or the user bus socket exists).
    pub session_bus: bool,
    /// An xdg-desktop-portal backend implementing the file chooser is installed.
    pub file_chooser_portal: bool,
    /// `zenity` is on `PATH` (rfd's fallback when the portal does not answer).
    pub zenity: bool,
}

impl LinuxProbe {
    /// Whether rfd can show a dialog.
    #[must_use]
    pub fn available(&self) -> bool {
        (self.session_bus && self.file_chooser_portal) || self.zenity
    }

    /// Probes the running desktop (environment and installed files only; nothing is
    /// started).
    #[must_use]
    pub fn detect() -> Self {
        let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
        let session_bus = match env("DBUS_SESSION_BUS_ADDRESS") {
            Some(address) => bus_reachable(&address.to_string_lossy()),
            None => env("XDG_RUNTIME_DIR").is_some_and(|d| Path::new(&d).join("bus").exists()),
        };
        let data_dirs = env("XDG_DATA_DIRS")
            .map(|d| std::env::split_paths(&d).collect::<Vec<_>>())
            .unwrap_or_else(|| vec!["/usr/local/share".into(), "/usr/share".into()]);
        let path_dirs = env("PATH")
            .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .unwrap_or_default();
        Self {
            session_bus,
            file_chooser_portal: file_chooser_portal(&data_dirs),
            zenity: path_dirs.iter().any(|d| d.join("zenity").is_file()),
        }
    }
}

/// Whether a D-Bus address may lead to a bus: a `unix:path=` socket must exist (a dead one
/// is how sandboxes such as `tools/vdesk` cut programs off the user's session); other
/// transports (abstract sockets, TCP) are assumed reachable.
#[must_use]
pub fn bus_reachable(address: &str) -> bool {
    address.split(';').any(|a| {
        let Some(params) = a.strip_prefix("unix:") else {
            return !a.trim().is_empty();
        };
        match params.split(',').find_map(|p| p.strip_prefix("path=")) {
            Some(path) => Path::new(path).exists(),
            None => true,
        }
    })
}

/// Whether one of `data_dirs` has an xdg-desktop-portal backend (`.portal` file) listing
/// the file chooser interface.
#[must_use]
pub fn file_chooser_portal(data_dirs: &[PathBuf]) -> bool {
    data_dirs.iter().any(|dir| {
        std::fs::read_dir(dir.join("xdg-desktop-portal/portals"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "portal"))
            .any(|e| {
                // A portal description is a few hundred bytes; skip anything odd.
                e.metadata().is_ok_and(|m| m.len() < 64 * 1024)
                    && std::fs::read_to_string(e.path())
                        .is_ok_and(|s| s.contains("org.freedesktop.impl.portal.FileChooser"))
            })
    })
}

/// Whether the system dialog is offered, from the setting and (on Linux) the probe.
#[must_use]
pub fn dialog_available(setting: DialogSetting, linux: Option<LinuxProbe>) -> bool {
    match setting {
        DialogSetting::Builtin => false,
        DialogSetting::System => true,
        DialogSetting::Auto => linux.is_none_or(|p| p.available()),
    }
}

/// The system file dialogs of the editor: whether they are offered, the dialog to open at
/// the end of the frame, and the one open now.
pub struct NativeDialogs {
    available: bool,
    opener: Option<Opener>,
    requested: Option<(PickKind, PathBuf)>,
    pending: Option<mpsc::Receiver<Option<Vec<PathBuf>>>>,
    /// Paths of a finished dialog not collected yet.
    finished: Option<Vec<PathBuf>>,
}

impl std::fmt::Debug for NativeDialogs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeDialogs")
            .field("available", &self.available)
            .field("requested", &self.requested)
            .field("pending", &self.pending.is_some())
            .finish_non_exhaustive()
    }
}

/// Unavailable (tests, the harness): only the built-in browser.
impl Default for NativeDialogs {
    fn default() -> Self {
        Self {
            available: false,
            opener: None,
            requested: None,
            pending: None,
            finished: None,
        }
    }
}

impl NativeDialogs {
    /// The system dialogs of this desktop through `rfd` (see the module docs), or
    /// unavailable ones.
    #[must_use]
    pub fn detect() -> Self {
        let setting = DialogSetting::parse(std::env::var("EMBER_FILE_DIALOG").ok().as_deref());
        let linux = cfg!(all(unix, not(target_os = "macos"))).then(LinuxProbe::detect);
        let available = dialog_available(setting, linux);
        log::info!(
            "file dialogs: {} ({setting:?}{})",
            if available {
                "system, with the built-in browser"
            } else {
                "built-in browser only"
            },
            linux.map_or(String::new(), |p| format!(", {p:?}"))
        );
        if available {
            Self::with_opener(Box::new(rfd_open))
        } else {
            Self::default()
        }
    }

    /// Dialogs opened by `opener` (tests use a fake one).
    #[must_use]
    pub fn with_opener(opener: Opener) -> Self {
        Self {
            available: true,
            opener: Some(opener),
            ..Self::default()
        }
    }

    /// Whether a system dialog can be opened.
    #[must_use]
    pub fn available(&self) -> bool {
        self.available
    }

    /// Whether a system dialog is requested or open (another one waits for it).
    #[must_use]
    pub fn busy(&self) -> bool {
        self.requested.is_some() || self.pending.is_some()
    }

    /// Asks for a system dialog starting in `dir`, opened by [`Self::launch`] at the end
    /// of the frame. Ignored while one is open or when none is available.
    pub fn request(&mut self, kind: PickKind, dir: &Path) {
        if self.available && !self.busy() {
            self.requested = Some((kind, dir.to_path_buf()));
        }
    }

    /// Opens the requested dialog (main thread, once per frame) with `parent` as its
    /// parent window, and waits for it on a worker thread.
    pub fn launch(&mut self, parent: Option<&winit::window::Window>) {
        let Some((kind, dir)) = self.requested.take() else {
            return;
        };
        let Some(opener) = self.opener.as_mut() else {
            return;
        };
        let wait = opener(kind, &dir, parent);
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("ember-file-dialog".into())
            .spawn(move || {
                // The receiver may be gone (editor closed); nothing to report then.
                let _ = tx.send(wait());
            });
        match spawned {
            Ok(_) => self.pending = Some(rx),
            Err(e) => log::warn!("could not wait for the system file dialog: {e}"),
        }
    }

    /// Collects a finished dialog's paths (empty: cancelled or failed). `None` while it is
    /// open or when none was opened.
    pub fn take_result(&mut self) -> Option<Vec<PathBuf>> {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(paths) => {
                    self.pending = None;
                    self.finished = Some(paths.unwrap_or_default());
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.finished = Some(Vec::new());
                }
            }
        }
        self.finished.take()
    }

    /// Waits until the open dialog finishes; [`Self::take_result`] then has its paths
    /// (tests).
    #[cfg(test)]
    pub fn wait(&mut self) {
        if let Some(rx) = self.pending.take() {
            self.finished = Some(rx.recv().ok().flatten().unwrap_or_default());
        }
    }
}

/// Opens `rfd`'s dialog (created here, on the main thread; awaited by the returned wait).
fn rfd_open(kind: PickKind, dir: &Path, parent: Option<&winit::window::Window>) -> PendingPick {
    let mut dialog = rfd::AsyncFileDialog::new().set_directory(dir);
    if let Some(window) = parent {
        dialog = dialog.set_parent(window);
    }
    match kind {
        PickKind::Files => {
            let future = dialog.set_title("Import files").pick_files();
            Box::new(move || {
                pollster::block_on(future)
                    .map(|files| files.iter().map(|f| f.path().to_path_buf()).collect())
            })
        }
        PickKind::Folder => {
            let future = dialog.set_title("Import a folder").pick_folder();
            Box::new(move || pollster::block_on(future).map(|f| vec![f.path().to_path_buf()]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_parses_and_decides_with_the_probe() {
        assert_eq!(DialogSetting::parse(None), DialogSetting::Auto);
        assert_eq!(
            DialogSetting::parse(Some(" Builtin ")),
            DialogSetting::Builtin
        );
        assert_eq!(DialogSetting::parse(Some("system")), DialogSetting::System);
        assert_eq!(DialogSetting::parse(Some("whatever")), DialogSetting::Auto);
        let bare = LinuxProbe::default();
        let portal = LinuxProbe {
            session_bus: true,
            file_chooser_portal: true,
            zenity: false,
        };
        let portal_without_bus = LinuxProbe {
            session_bus: false,
            ..portal
        };
        let zenity = LinuxProbe {
            zenity: true,
            ..bare
        };
        assert!(!dialog_available(DialogSetting::Auto, Some(bare)));
        assert!(dialog_available(DialogSetting::Auto, Some(portal)));
        assert!(!dialog_available(
            DialogSetting::Auto,
            Some(portal_without_bus)
        ));
        assert!(dialog_available(DialogSetting::Auto, Some(zenity)));
        assert!(
            dialog_available(DialogSetting::Auto, None),
            "Windows, macOS"
        );
        assert!(dialog_available(DialogSetting::System, Some(bare)));
        assert!(!dialog_available(DialogSetting::Builtin, None));
    }

    #[test]
    fn dead_bus_sockets_are_not_a_session_bus() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus");
        std::fs::write(&socket, b"").unwrap();
        assert!(bus_reachable(&format!("unix:path={}", socket.display())));
        assert!(bus_reachable(&format!(
            "unix:path={},guid=1",
            socket.display()
        )));
        assert!(!bus_reachable("unix:path=/nonexistent/bus"));
        assert!(bus_reachable("unix:abstract=/tmp/dbus-x"));
        assert!(bus_reachable(
            "unix:path=/nonexistent/bus;tcp:host=localhost,port=1"
        ));
        assert!(!bus_reachable(""));
    }

    #[test]
    fn portals_are_found_by_their_file_chooser_interface() {
        let dir = tempfile::tempdir().unwrap();
        let portals = dir.path().join("xdg-desktop-portal/portals");
        std::fs::create_dir_all(&portals).unwrap();
        std::fs::write(
            portals.join("keyring.portal"),
            "[portal]\nDBusName=org.freedesktop.secrets\nInterfaces=org.freedesktop.impl.portal.Secret;\n",
        )
        .unwrap();
        let dirs = [PathBuf::from("/nonexistent"), dir.path().to_path_buf()];
        assert!(!file_chooser_portal(&dirs));
        std::fs::write(
            portals.join("gtk.portal"),
            "[portal]\nInterfaces=org.freedesktop.impl.portal.FileChooser;org.freedesktop.impl.portal.AppChooser;\n",
        )
        .unwrap();
        assert!(file_chooser_portal(&dirs));
        assert!(!file_chooser_portal(&[]));
    }

    #[test]
    fn a_requested_dialog_opens_once_and_hands_over_its_paths() {
        let (tx, rx) = mpsc::channel();
        let mut dialogs = NativeDialogs::with_opener(Box::new(move |kind, dir, parent| {
            assert!(parent.is_none());
            tx.send((kind, dir.to_path_buf())).unwrap();
            Box::new(move || match kind {
                PickKind::Files => Some(vec![PathBuf::from("/m/a.glb"), "/m/b.png".into()]),
                PickKind::Folder => None,
            })
        }));
        assert!(dialogs.available());
        assert_eq!(dialogs.take_result(), None, "nothing opened");
        dialogs.request(PickKind::Files, Path::new("/m"));
        // A second request while the first is pending is ignored.
        dialogs.request(PickKind::Folder, Path::new("/x"));
        assert!(dialogs.busy());
        dialogs.launch(None);
        dialogs.launch(None);
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [(PickKind::Files, "/m".into())]
        );
        dialogs.wait();
        assert_eq!(
            dialogs.take_result(),
            Some(vec![PathBuf::from("/m/a.glb"), "/m/b.png".into()])
        );
        assert!(!dialogs.busy());
        // Cancelled: an empty result, once.
        dialogs.request(PickKind::Folder, Path::new("/x"));
        dialogs.launch(None);
        dialogs.wait();
        assert_eq!(dialogs.take_result(), Some(Vec::new()));
        assert_eq!(dialogs.take_result(), None);
        // Unavailable dialogs never open.
        let mut none = NativeDialogs::default();
        none.request(PickKind::Files, Path::new("/"));
        assert!(!none.busy());
    }
}

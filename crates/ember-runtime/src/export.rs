//! Game export: a standalone player executable plus a packed asset bundle.
//!
//! An exported game directory contains, for Linux and Windows:
//!
//! ```text
//! <out>/<game-name>[.exe]   copy of the `ember-player` binary
//! <out>/<game-name>.pak     every project asset (see `ember_core::pak`)
//! ```
//!
//! and for macOS an application bundle (the layout Finder, Gatekeeper and
//! code signing expect: code in `MacOS/`, data in `Resources/`):
//!
//! ```text
//! <out>/<game-name>.app/Contents/Info.plist
//! <out>/<game-name>.app/Contents/MacOS/<game-name>
//! <out>/<game-name>.app/Contents/Resources/<game-name>.pak
//! ```
//!
//! The player looks for `<its own file stem>.pak` next to itself (or in the
//! app bundle's `Resources/`), so the executable and bundle can be renamed
//! together. The bundle is the same for every system; only the player
//! differs, see [`crate::export_targets`] for finding one per target.

use std::path::{Path, PathBuf};

use ember_core::assets::{AssetSource, FsAssetSource};
use ember_core::pak::PakWriter;
use ember_core::project::{PROJECT_FILE, ProjectManifest};
use ember_core::scene::SceneFile;

pub use crate::export_targets::ExportTarget;
use crate::export_targets::{BinaryFormat, binary_format_of, info_plist};

/// Errors produced while exporting.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// The project manifest is missing or invalid.
    #[error("cannot load project: {0}")]
    Project(String),
    /// The startup scene is missing or invalid.
    #[error("startup scene `{path}` is invalid: {message}")]
    StartupScene {
        /// Scene path.
        path: String,
        /// Reason.
        message: String,
    },
    /// Project validation (e.g. script compilation) failed.
    #[error("project validation failed:\n{}", .0.join("\n"))]
    Validation(Vec<String>),
    /// The player binary could not be found.
    #[error("no {target} player at {} (see the export dialog or docs/getting-started.md for how to get one)", path.display())]
    MissingPlayer {
        /// The target exported for.
        target: ExportTarget,
        /// Where the player was expected.
        path: PathBuf,
    },
    /// The player binary is not an executable for the target.
    #[error("{} is {found}, not a {target} player", path.display(), found = found.map_or("not an executable", BinaryFormat::describe))]
    WrongPlayer {
        /// The target exported for.
        target: ExportTarget,
        /// The chosen player.
        path: PathBuf,
        /// What the file is.
        found: Option<BinaryFormat>,
    },
    /// Filesystem failure.
    #[error("{path}: {message}")]
    Io {
        /// Path involved.
        path: PathBuf,
        /// Error description.
        message: String,
    },
}

fn io_err(path: &Path, e: impl std::fmt::Display) -> ExportError {
    ExportError::Io {
        path: path.to_path_buf(),
        message: e.to_string(),
    }
}

/// Options for [`export_game`].
#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// Project directory containing `ember.project.ron`.
    pub project_dir: PathBuf,
    /// Output directory (created if needed).
    pub out_dir: PathBuf,
    /// The `ember-player` executable to ship (built for `target`).
    pub player_binary: PathBuf,
    /// The operating system the game is exported for.
    pub target: ExportTarget,
}

/// Summary of a successful export.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ExportReport {
    /// The operating system the game was exported for.
    pub target: ExportTarget,
    /// What to ship: the output folder, or the `.app` for macOS.
    pub package: PathBuf,
    /// Path of the game executable.
    pub executable: PathBuf,
    /// Path of the asset bundle.
    pub bundle: PathBuf,
    /// Number of assets packed.
    pub asset_count: usize,
    /// Bundle size in bytes.
    pub bundle_bytes: u64,
}

/// Turns a game name into a safe file stem (`"My Game!"` → `"my-game"`).
pub fn sanitize_file_stem(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "game".to_string()
    } else {
        out
    }
}

/// Returns `true` for project files that belong in the bundle.
pub fn is_packable(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or("");
    // Build output and authoring tools never ship with the game.
    let excluded_dirs = ["target", "dist", "export", "build", "tools"];
    if excluded_dirs.contains(&first) || path.split('/').any(|seg| seg.starts_with('.')) {
        return false;
    }
    let excluded_ext = [".pak", ".tmp", ".py", ".sh", ".ps1", ".bat"];
    !(excluded_ext.iter().any(|e| path.ends_with(e)) || path.ends_with('~'))
}

/// Validates the project, packs its assets and copies the player.
///
/// `validate` receives the project asset source and returns a list of
/// problems (for example script compile errors); any problem aborts the
/// export so broken games are never shipped.
pub fn export_game(
    options: &ExportOptions,
    validate: impl FnOnce(&FsAssetSource) -> Vec<String>,
) -> Result<ExportReport, ExportError> {
    let manifest = ProjectManifest::load(&options.project_dir)
        .map_err(|e| ExportError::Project(e.to_string()))?;
    let source = FsAssetSource::new(&options.project_dir);
    let scene_text = ember_core::scene::read_scene_text(&source, &manifest.startup_scene).map_err(
        |message| ExportError::StartupScene {
            path: manifest.startup_scene.clone(),
            message,
        },
    )?;
    SceneFile::from_ron(&scene_text).map_err(|e| ExportError::StartupScene {
        path: manifest.startup_scene.clone(),
        message: e.to_string(),
    })?;
    let mut problems = validate(&source);
    // A malformed action map would stop the shipped game at startup.
    if let Err(e) =
        crate::simulation::load_input_actions(&source, &manifest.simulation.input_actions)
    {
        problems.push(e);
    }
    if !problems.is_empty() {
        return Err(ExportError::Validation(problems));
    }
    let target = options.target;
    if !options.player_binary.is_file() {
        return Err(ExportError::MissingPlayer {
            target,
            path: options.player_binary.clone(),
        });
    }
    // A Linux player in a Windows export would only fail on the player's
    // machine; refuse it before anything is written.
    let found =
        binary_format_of(&options.player_binary).map_err(|e| io_err(&options.player_binary, e))?;
    if found != Some(target.binary_format()) {
        return Err(ExportError::WrongPlayer {
            target,
            path: options.player_binary.clone(),
            found,
        });
    }

    let mut pak = PakWriter::new();
    let count = pak
        .add_source(&source, is_packable)
        .map_err(|e| io_err(&options.project_dir, e))?;
    if !source.exists(PROJECT_FILE) {
        return Err(ExportError::Project(format!("{PROJECT_FILE} missing")));
    }

    let stem = sanitize_file_stem(&manifest.name);
    let (package, exe_dir, data_dir) = match target {
        ExportTarget::MacOs => {
            let app = options.out_dir.join(format!("{stem}.app"));
            let contents = app.join("Contents");
            (app, contents.join("MacOS"), contents.join("Resources"))
        }
        ExportTarget::Linux | ExportTarget::Windows => (
            options.out_dir.clone(),
            options.out_dir.clone(),
            options.out_dir.clone(),
        ),
    };
    for dir in [&exe_dir, &data_dir] {
        std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    let bundle = data_dir.join(format!("{stem}.pak"));
    let executable = exe_dir.join(format!("{stem}{}", target.exe_suffix()));
    // Copying a file onto itself would truncate it.
    let same_file = match (
        options.player_binary.canonicalize(),
        executable.canonicalize(),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if same_file {
        return Err(ExportError::Io {
            path: executable,
            message: "the output executable would overwrite the player binary; choose another output directory"
                .into(),
        });
    }
    pak.write_to_file(&bundle).map_err(|e| io_err(&bundle, e))?;
    std::fs::copy(&options.player_binary, &executable).map_err(|e| io_err(&executable, e))?;
    if target != ExportTarget::Windows {
        make_executable(&executable)?;
    }
    if target == ExportTarget::MacOs {
        let plist = package.join("Contents").join("Info.plist");
        let text = info_plist(&manifest.name, &stem, &manifest.version);
        ember_core::fsutil::atomic_write(&plist, text.as_bytes()).map_err(|e| io_err(&plist, e))?;
    }
    let bundle_bytes = std::fs::metadata(&bundle)
        .map_err(|e| io_err(&bundle, e))?
        .len();
    Ok(ExportReport {
        target,
        package,
        executable,
        bundle,
        asset_count: count,
        bundle_bytes,
    })
}

/// Marks a copied player executable as runnable (a player taken from a zip
/// or another machine may have lost the bit; Unix hosts only, elsewhere the
/// receiving system's unpacker decides).
fn make_executable(path: &Path) -> Result<(), ExportError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)
            .map_err(|e| io_err(path, e))?
            .permissions();
        perms.set_mode(perms.mode() | 0o755);
        std::fs::set_permissions(path, perms).map_err(|e| io_err(path, e))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Locates the bundle for a player executable: `<stem>.pak` next to it,
/// `game.pak` as a fallback, or the same names in `../Resources` inside a
/// macOS app bundle.
pub fn bundle_for_executable(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let stem = exe.file_stem()?.to_str()?;
    let mut candidates = vec![dir.join(format!("{stem}.pak")), dir.join("game.pak")];
    if dir.file_name().is_some_and(|n| n == "MacOS")
        && let Some(contents) = dir.parent()
    {
        let resources = contents.join("Resources");
        candidates.push(resources.join(format!("{stem}.pak")));
        candidates.push(resources.join("game.pak"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export_targets::tests::fake_binary;
    use ember_core::pak::PakAssetSource;
    use ember_core::project::create_project;

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_file_stem("My Game!"), "my-game");
        assert_eq!(sanitize_file_stem("  Tetris 2  "), "tetris-2");
        assert_eq!(sanitize_file_stem("***"), "game");
        assert_eq!(sanitize_file_stem("a__b"), "a-b");
    }

    #[test]
    fn packable_filter() {
        assert!(is_packable("scripts/a.spk"));
        assert!(is_packable("ember.project.ron"));
        assert!(!is_packable("target/debug/x"));
        assert!(!is_packable(".git/HEAD"));
        assert!(!is_packable("assets/.cache/x"));
        assert!(!is_packable("old.pak"));
        assert!(!is_packable("dist/game"));
        assert!(!is_packable("tools/gen_sfx.py"));
        assert!(!is_packable("scripts/helper.py"));
        assert!(is_packable("assets/tools.png"));
    }

    /// A file that looks like a player for `target`.
    fn fake_player_for(dir: &Path, target: ExportTarget) -> PathBuf {
        let p = dir.join(format!("ember-player-{}", target.name()));
        std::fs::write(&p, fake_binary(target.binary_format())).unwrap();
        p
    }

    fn fake_player(dir: &Path) -> PathBuf {
        fake_player_for(dir, ExportTarget::Linux)
    }

    fn options(project_dir: PathBuf, out_dir: PathBuf, player_binary: PathBuf) -> ExportOptions {
        ExportOptions {
            project_dir,
            out_dir,
            player_binary,
            target: ExportTarget::Linux,
        }
    }

    #[test]
    fn exports_bundle_and_executable() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "Space Game").unwrap();
        std::fs::write(proj.join("scripts/a.spk"), "fn on_start() {}").unwrap();
        std::fs::create_dir_all(proj.join("target")).unwrap();
        std::fs::write(proj.join("target/junk"), "x").unwrap();
        let out = tmp.path().join("out");
        let report = export_game(
            &options(proj.clone(), out.clone(), fake_player(tmp.path())),
            |_| Vec::new(),
        )
        .unwrap();
        assert_eq!(report.bundle, out.join("space-game.pak"));
        assert!(report.executable.is_file());
        assert!(report.bundle_bytes > 0);
        let pak = PakAssetSource::open(&report.bundle).unwrap();
        let list = pak.list();
        assert!(list.contains(&"ember.project.ron".to_string()));
        assert!(list.contains(&"scripts/a.spk".to_string()));
        assert!(list.contains(&"scenes/main.scene.ron".to_string()));
        assert!(!list.iter().any(|p| p.starts_with("target")));
        assert_eq!(report.asset_count, list.len());
        assert_eq!(
            bundle_for_executable(&report.executable),
            Some(report.bundle.clone())
        );
    }

    #[test]
    fn export_fails_on_validation_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "G").unwrap();
        let err = export_game(
            &options(proj, tmp.path().join("out"), fake_player(tmp.path())),
            |_| vec!["scripts/a.spk:1:1: error".into()],
        )
        .unwrap_err();
        assert!(matches!(err, ExportError::Validation(ref v) if v.len() == 1));
        assert!(
            !tmp.path().join("out").exists(),
            "nothing written on failure"
        );
    }

    #[test]
    fn export_fails_on_malformed_input_actions() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "G").unwrap();
        std::fs::write(
            proj.join("input.ron"),
            "(actions: {\"jump\": (bindings: [Key(Nope)])})",
        )
        .unwrap();
        let err = export_game(
            &options(proj, tmp.path().join("out"), fake_player(tmp.path())),
            |_| Vec::new(),
        )
        .unwrap_err();
        match err {
            ExportError::Validation(v) => {
                assert!(v[0].starts_with("input.ron:1:"), "{v:?}");
            }
            other => panic!("{other:?}"),
        }
        assert!(!tmp.path().join("out").exists());
    }

    #[test]
    fn export_fails_without_player_or_project() {
        let tmp = tempfile::tempdir().unwrap();
        let err = export_game(
            &options(
                tmp.path().to_path_buf(),
                tmp.path().join("out"),
                tmp.path().join("missing"),
            ),
            |_| Vec::new(),
        )
        .unwrap_err();
        assert!(matches!(err, ExportError::Project(_)));

        let proj = tmp.path().join("proj");
        create_project(&proj, "G").unwrap();
        let err = export_game(
            &options(proj, tmp.path().join("out"), tmp.path().join("missing")),
            |_| Vec::new(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ExportError::MissingPlayer {
                target: ExportTarget::Linux,
                ..
            }
        ));
    }

    #[test]
    fn export_refuses_to_overwrite_the_player() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "Ember Player").unwrap();
        let out = tmp.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let player = out.join("ember-player");
        let elf = fake_binary(BinaryFormat::Elf);
        std::fs::write(&player, &elf).unwrap();
        let err = export_game(&options(proj, out, player.clone()), |_| Vec::new()).unwrap_err();
        assert!(matches!(err, ExportError::Io { .. }));
        assert_eq!(std::fs::read(&player).unwrap(), elf, "player untouched");
    }

    #[test]
    fn exports_for_windows_and_macos() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let mut m = create_project(&proj, "Space Game").unwrap();
        m.version = "1.2.0".into();
        m.save(&proj).unwrap();

        let out = tmp.path().join("win");
        let report = export_game(
            &ExportOptions {
                target: ExportTarget::Windows,
                ..options(
                    proj.clone(),
                    out.clone(),
                    fake_player_for(tmp.path(), ExportTarget::Windows),
                )
            },
            |_| Vec::new(),
        )
        .unwrap();
        assert_eq!(report.target, ExportTarget::Windows);
        assert_eq!(report.package, out);
        assert_eq!(report.executable, out.join("space-game.exe"));
        assert_eq!(report.bundle, out.join("space-game.pak"));
        assert_eq!(
            bundle_for_executable(&report.executable),
            Some(report.bundle.clone())
        );

        let out = tmp.path().join("mac");
        let report = export_game(
            &ExportOptions {
                target: ExportTarget::MacOs,
                ..options(
                    proj.clone(),
                    out.clone(),
                    fake_player_for(tmp.path(), ExportTarget::MacOs),
                )
            },
            |_| Vec::new(),
        )
        .unwrap();
        let app = out.join("space-game.app");
        assert_eq!(report.package, app);
        assert_eq!(report.executable, app.join("Contents/MacOS/space-game"));
        assert_eq!(report.bundle, app.join("Contents/Resources/space-game.pak"));
        let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("<string>Space Game</string>"));
        assert!(plist.contains("<string>1.2.0</string>"));
        // The player inside the app finds the bundle in Resources.
        assert_eq!(
            bundle_for_executable(&report.executable),
            Some(report.bundle.clone())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&report.executable)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "the macOS player is executable");
        }
        assert!(PakAssetSource::open(&report.bundle).is_ok());
    }

    #[test]
    fn export_refuses_a_player_for_another_system() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "G").unwrap();
        let out = tmp.path().join("out");
        let linux_player = fake_player_for(tmp.path(), ExportTarget::Linux);
        let err = export_game(
            &ExportOptions {
                target: ExportTarget::Windows,
                ..options(proj.clone(), out.clone(), linux_player.clone())
            },
            |_| Vec::new(),
        )
        .unwrap_err();
        match &err {
            ExportError::WrongPlayer { target, found, .. } => {
                assert_eq!(*target, ExportTarget::Windows);
                assert_eq!(*found, Some(BinaryFormat::Elf));
            }
            other => panic!("{other:?}"),
        }
        assert!(err.to_string().contains("Linux (ELF)"), "{err}");
        assert!(!out.exists(), "nothing written");
        // A script is not a player either.
        let script = tmp.path().join("player.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        let err = export_game(&options(proj, out.clone(), script), |_| Vec::new()).unwrap_err();
        assert!(
            matches!(err, ExportError::WrongPlayer { found: None, .. }),
            "{err}"
        );
        assert!(err.to_string().contains("not an executable"));
        assert!(!out.exists());
    }

    #[test]
    fn export_fails_on_broken_startup_scene() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let m = create_project(&proj, "G").unwrap();
        std::fs::write(proj.join(&m.startup_scene), "(version: oops").unwrap();
        let err = export_game(
            &options(proj, tmp.path().join("out"), fake_player(tmp.path())),
            |_| Vec::new(),
        )
        .unwrap_err();
        assert!(matches!(err, ExportError::StartupScene { .. }));
    }
}

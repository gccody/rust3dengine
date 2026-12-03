//! Game export: a standalone player executable plus a packed asset bundle.
//!
//! An exported game directory contains:
//!
//! ```text
//! <out>/<game-name>[.exe]   copy of the `ember-player` binary
//! <out>/<game-name>.pak     every project asset (see `ember_core::pak`)
//! ```
//!
//! The player looks for `<its own file stem>.pak` next to itself, so the
//! executable and bundle can be renamed together.
//!
//! Exporting also freezes the game's save identifier. Without an explicit
//! `identifier` in the manifest the per-user data directory (saves,
//! preferences, logs) is derived from the game's *name*, so renaming the
//! game after release would silently orphan every player's saves. The
//! first export therefore writes the identifier the game uses right now
//! into `ember.project.ron` (keeping existing players' data where it is)
//! and reports it; from then on renaming the game is safe.

use std::path::{Path, PathBuf};

use ember_core::assets::{AssetSource, FsAssetSource};
use ember_core::pak::PakWriter;
use ember_core::project::{PROJECT_FILE, ProjectManifest};
use ember_core::scene::SceneFile;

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
    #[error(
        "player binary not found at {0} (build it with `python3 tools/build_dist.py`, or `cargo build --release -p ember-runtime`)"
    )]
    MissingPlayer(PathBuf),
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
    /// The `ember-player` executable to ship.
    pub player_binary: PathBuf,
}

/// Summary of a successful export.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ExportReport {
    /// Path of the game executable.
    pub executable: PathBuf,
    /// Path of the asset bundle.
    pub bundle: PathBuf,
    /// Number of assets packed.
    pub asset_count: usize,
    /// Bundle size in bytes.
    pub bundle_bytes: u64,
    /// The save identifier this export wrote into the project manifest,
    /// when the manifest had none (see the module docs).
    pub identifier_assigned: Option<String>,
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

/// Default location of the player binary: next to the running executable.
pub fn default_player_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join(format!("ember-player{}", std::env::consts::EXE_SUFFIX));
    candidate.is_file().then_some(candidate)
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
    let mut manifest = ProjectManifest::load(&options.project_dir)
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
    if !options.player_binary.is_file() {
        return Err(ExportError::MissingPlayer(options.player_binary.clone()));
    }
    // Freeze the save identifier before packing, so the bundle carries it.
    let identifier_assigned = if manifest.identifier.trim().is_empty() {
        let identity = manifest.data_identity();
        manifest.identifier = identity.clone();
        manifest
            .save(&options.project_dir)
            .map_err(|e| ExportError::Project(e.to_string()))?;
        Some(identity)
    } else {
        None
    };

    let mut pak = PakWriter::new();
    let count = pak
        .add_source(&source, is_packable)
        .map_err(|e| io_err(&options.project_dir, e))?;
    if !source.exists(PROJECT_FILE) {
        return Err(ExportError::Project(format!("{PROJECT_FILE} missing")));
    }

    std::fs::create_dir_all(&options.out_dir).map_err(|e| io_err(&options.out_dir, e))?;
    let stem = sanitize_file_stem(&manifest.name);
    let bundle = options.out_dir.join(format!("{stem}.pak"));
    let executable = options
        .out_dir
        .join(format!("{stem}{}", std::env::consts::EXE_SUFFIX));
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
    let bundle_bytes = std::fs::metadata(&bundle)
        .map_err(|e| io_err(&bundle, e))?
        .len();
    Ok(ExportReport {
        executable,
        bundle,
        asset_count: count,
        bundle_bytes,
        identifier_assigned,
    })
}

/// Locates the bundle for a player executable: `<stem>.pak` next to it, or
/// `game.pak` as a fallback.
pub fn bundle_for_executable(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let stem = exe.file_stem()?.to_str()?;
    [dir.join(format!("{stem}.pak")), dir.join("game.pak")]
        .into_iter()
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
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

    fn fake_player(dir: &Path) -> PathBuf {
        let p = dir.join("ember-player-test");
        std::fs::write(&p, b"#!/bin/sh\n").unwrap();
        p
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
            &ExportOptions {
                project_dir: proj.clone(),
                out_dir: out.clone(),
                player_binary: fake_player(tmp.path()),
            },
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
    fn export_freezes_the_save_identifier() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "Space Game").unwrap();
        let export = |out: &str| {
            export_game(
                &ExportOptions {
                    project_dir: proj.clone(),
                    out_dir: tmp.path().join(out),
                    player_binary: fake_player(tmp.path()),
                },
                |_| Vec::new(),
            )
            .unwrap()
        };
        let first = export("out1");
        assert_eq!(first.identifier_assigned.as_deref(), Some("space-game"));
        let manifest = ProjectManifest::load(&proj).unwrap();
        assert_eq!(manifest.identifier, "space-game");
        // The shipped bundle carries it too.
        let pak = PakAssetSource::open(&first.bundle).unwrap();
        let shipped = ProjectManifest::from_ron(&pak.read_string(PROJECT_FILE).unwrap()).unwrap();
        assert_eq!(shipped.identifier, "space-game");
        // Renaming the game later keeps the players' data directory.
        let mut renamed = manifest;
        renamed.name = "Space Game II: Remastered".into();
        renamed.save(&proj).unwrap();
        let second = export("out2");
        assert_eq!(second.identifier_assigned, None);
        assert_eq!(
            ProjectManifest::load(&proj).unwrap().data_identity(),
            "space-game"
        );
    }

    #[test]
    fn export_fails_on_validation_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "G").unwrap();
        let err = export_game(
            &ExportOptions {
                project_dir: proj,
                out_dir: tmp.path().join("out"),
                player_binary: fake_player(tmp.path()),
            },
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
            &ExportOptions {
                project_dir: proj,
                out_dir: tmp.path().join("out"),
                player_binary: fake_player(tmp.path()),
            },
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
            &ExportOptions {
                project_dir: tmp.path().to_path_buf(),
                out_dir: tmp.path().join("out"),
                player_binary: tmp.path().join("missing"),
            },
            |_| Vec::new(),
        )
        .unwrap_err();
        assert!(matches!(err, ExportError::Project(_)));

        let proj = tmp.path().join("proj");
        create_project(&proj, "G").unwrap();
        let err = export_game(
            &ExportOptions {
                project_dir: proj,
                out_dir: tmp.path().join("out"),
                player_binary: tmp.path().join("missing"),
            },
            |_| Vec::new(),
        )
        .unwrap_err();
        assert!(matches!(err, ExportError::MissingPlayer(_)));
    }

    #[test]
    fn export_refuses_to_overwrite_the_player() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "Ember Player").unwrap();
        let out = tmp.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let player = out.join(format!("ember-player{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&player, b"binary").unwrap();
        let err = export_game(
            &ExportOptions {
                project_dir: proj,
                out_dir: out,
                player_binary: player.clone(),
            },
            |_| Vec::new(),
        )
        .unwrap_err();
        assert!(matches!(err, ExportError::Io { .. }));
        assert_eq!(
            std::fs::read(&player).unwrap(),
            b"binary",
            "player untouched"
        );
    }

    #[test]
    fn export_fails_on_broken_startup_scene() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let m = create_project(&proj, "G").unwrap();
        std::fs::write(proj.join(&m.startup_scene), "(version: oops").unwrap();
        let err = export_game(
            &ExportOptions {
                project_dir: proj,
                out_dir: tmp.path().join("out"),
                player_binary: fake_player(tmp.path()),
            },
            |_| Vec::new(),
        )
        .unwrap_err();
        assert!(matches!(err, ExportError::StartupScene { .. }));
    }
}

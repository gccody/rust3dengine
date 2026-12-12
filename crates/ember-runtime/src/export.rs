//! Game export: a standalone player executable plus a packed asset bundle.
//!
//! An exported game directory contains, for Linux and Windows:
//!
//! ```text
//! <out>/<game-name>[.exe]   copy of the `ember-player` binary
//! <out>/<game-name>.pak     every project asset (see `ember_core::pak`)
//! <out>/<game-name>.png      Linux only: the game's icon (256 px)
//! <out>/<game-name>.desktop  Linux only: a menu entry starting the game
//! ```
//!
//! and for macOS an application bundle (the layout Finder, Gatekeeper and
//! code signing expect: code in `MacOS/`, data in `Resources/`):
//!
//! ```text
//! <out>/<game-name>.app/Contents/Info.plist
//! <out>/<game-name>.app/Contents/MacOS/<game-name>
//! <out>/<game-name>.app/Contents/Resources/<game-name>.pak
//! <out>/<game-name>.app/Contents/Resources/<game-name>.icns
//! ```
//!
//! A game is recognised by its icon and publisher before anyone plays it,
//! so the export carries them the way each system looks for them: the
//! Windows copy of the player gets the icon and version details (company,
//! copyright, version) written into its resources
//! ([`crate::pe_resources`], pure Rust, so a Linux or macOS machine can
//! brand a Windows game), the macOS app an `.icns` named by its
//! `Info.plist`, and a Linux game a PNG and `.desktop` entry. The image
//! comes from `player.icon` in the manifest ([`crate::game_icon`]; Ember's
//! flame without one); the running game also sets it as its window icon.
//!
//! The player looks for `<its own file stem>.pak` next to itself (or in the
//! app bundle's `Resources/`), so the executable and bundle can be renamed
//! together. The bundle is the same for every system; only the player
//! differs, see [`crate::export_targets`] for finding one per target.
//!
//! What happens to the files after export matters as much as the files:
//! macOS refuses downloaded apps that are not signed, and Windows does not
//! record Unix permissions. On a Mac the app is signed ad hoc with
//! `codesign`; everything that cannot be fixed here comes back as
//! [`ExportReport::notes`] (see [`shipping_notes`]) so the editor, the
//! command line and RPC clients tell the user before players find out.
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
use ember_core::import_settings::TextureUse;
use ember_core::pak::PakWriter;
use ember_core::project::{PROJECT_FILE, ProjectManifest};
use ember_core::scene::SceneFile;

pub use crate::export_scripts::NativeScripts;
pub use crate::export_targets::ExportTarget;
use crate::export_targets::{
    BinaryFormat, NOT_A_PLAYER, binary_format_of, branded_info_plist, player_details,
};
use crate::game_icon::{GameIcon, LINUX_ICON_SIZE, RECOMMENDED_ICON_SIZE};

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
    #[error("{} is {found}, not a {target} player", path.display(), found = found.map_or(NOT_A_PLAYER, BinaryFormat::describe))]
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
    /// Compile the scripts to native code and ship the library with the
    /// game (see [`crate::export_scripts`]). Without it, or without a C
    /// compiler for the target, the game's scripts run in the interpreter
    /// and the JIT.
    pub native_scripts: bool,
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
    /// Models whose processed geometry (import settings: normals, optimisation, levels of
    /// detail) was baked into the bundle, so the game does not process them on load.
    pub baked_models: usize,
    /// Block-compressed textures baked into the bundle (images and the images embedded in
    /// models; see [`crate::texture_cache`]), so the game neither compresses them nor
    /// decodes their files.
    pub baked_textures: usize,
    /// Bundle size in bytes.
    pub bundle_bytes: u64,
    /// Size of the shipped executable in bytes.
    pub executable_bytes: u64,
    /// The macOS app was code-signed (ad hoc, on a Mac).
    pub signed: bool,
    /// What to do before sharing the game: warnings about the player (a
    /// debug build, see [`crate::export_targets::player_details`]) and
    /// [`shipping_notes`].
    pub notes: Vec<String>,
    /// The save identifier this export wrote into the project manifest,
    /// when the manifest had none (see the module docs).
    pub identifier_assigned: Option<String>,
    /// What Escape does in the exported game and why (the built-in pause
    /// menu, or left to the game because of a named script line; see
    /// [`crate::pause_menu::escape_choice`]).
    pub escape: String,
    /// The library with the scripts' native code shipped with the game, if
    /// any (see [`crate::export_scripts`]).
    pub native_scripts: Option<NativeScripts>,
    /// The project image the game's icon was made from (`""`: Ember's
    /// icon). Windows executables carry it with the version details, macOS
    /// apps as `<name>.icns`, Linux games as `<name>.png` with a
    /// `<name>.desktop` entry.
    pub icon: String,
}

/// Advice for sharing an export, given what could not be done on the
/// exporting machine:
///
/// * macOS apps need a signature: an ad-hoc one (`signed`) still makes
///   Gatekeeper ask players once; without one macOS refuses the download
///   until it is signed on a Mac or the quarantine flag is removed.
/// * A host that does not record Unix permissions (`host_keeps_exec_bit`
///   false, i.e. Windows) produces Linux and macOS executables that will
///   not start until the bit is set again.
///
/// `package` and `executable` are the names shown in commands (relative to
/// the output folder).
pub fn shipping_notes(
    target: ExportTarget,
    signed: bool,
    host_keeps_exec_bit: bool,
    package: &str,
    executable: &str,
) -> Vec<String> {
    let mut notes = Vec::new();
    if target == ExportTarget::MacOs {
        notes.push(if signed {
            format!(
                "{package} is signed ad hoc, not with an Apple Developer ID: players who download it confirm it once (Control-click the app and choose Open, or System Settings → Privacy & Security → Open Anyway)."
            )
        } else {
            format!(
                "{package} is not code-signed (signing needs a Mac), and macOS refuses unsigned downloaded apps. Sign it on a Mac with `codesign --force --deep -s - {package}`, or players run `xattr -dr com.apple.quarantine {package}` and then choose Open Anyway in System Settings → Privacy & Security."
            )
        });
    }
    if target != ExportTarget::Windows && !host_keeps_exec_bit {
        notes.push(format!(
            "This computer does not record the executable permission {target} needs. Zip the export on Linux or macOS (or in WSL) after `chmod +x {executable}`, or tell players to run `chmod +x {executable}` once."
        ));
    }
    notes
}

/// What the report says when scripts could not be compiled to native code:
/// the game still works (interpreter and JIT), and how to get native
/// scripts next time. macOS games exported from another system say that a
/// Mac (or osxcross) compiles them, rather than asking for a compiler that
/// does not exist for Linux or Windows.
pub fn native_scripts_note(target: ExportTarget, error: &str) -> String {
    let fix = if target == ExportTarget::MacOs && ExportTarget::host() != Some(ExportTarget::MacOs)
    {
        "Native macOS scripts are compiled on a Mac: export there, or install osxcross \
         (see docs/spark/aot.md)"
            .to_string()
    } else {
        format!(
            "Install a C compiler for {} (see docs/spark/aot.md) and export again",
            target.label()
        )
    };
    format!(
        "scripts were not compiled to native code ({error}); the game works, with its scripts \
         in the interpreter and JIT, which is slower. {fix}"
    )
}

/// Signs a macOS app ad hoc with `codesign` (only on a Mac, where the tool
/// exists); a failure is logged and leaves the app unsigned.
fn sign_app(app: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        match std::process::Command::new("codesign")
            .args(["--force", "--deep", "--sign", "-"])
            .arg(app)
            .output()
        {
            Ok(o) if o.status.success() => true,
            Ok(o) => {
                log::warn!(
                    "codesign failed for {}: {}",
                    app.display(),
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                false
            }
            Err(e) => {
                log::warn!("cannot run codesign for {}: {e}", app.display());
                false
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        false
    }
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

/// The shipped data assets (`.data.ron`) that cannot be read, one line each.
fn data_asset_problems(source: &FsAssetSource) -> Vec<String> {
    source
        .list()
        .into_iter()
        .filter(|p| ember_core::data_asset::is_data_path(p) && is_packable(p))
        .filter_map(|p| {
            let text = match source.read_string(&p) {
                Ok(t) => t,
                Err(e) => return Some(format!("{p}: {e}")),
            };
            ember_core::data_asset::parse_data_asset(&text)
                .err()
                .map(|e| format!("{p}: {e}"))
        })
        .collect()
}

/// Returns `true` for project files that belong in the bundle.
pub fn is_packable(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or("");
    // Build output and authoring tools never ship with the game.
    let excluded_dirs = ["target", "dist", "export", "build", "tools"];
    if excluded_dirs.contains(&first)
        || is_editor_only(path)
        || path.split('/').any(|seg| seg.starts_with('.'))
    {
        return false;
    }
    let excluded_ext = [".pak", ".tmp", ".py", ".sh", ".ps1", ".bat"];
    !(excluded_ext.iter().any(|e| path.ends_with(e)) || path.ends_with('~'))
}

/// Folders of editor extensions (`editor/` and `addons/`): plugins and tool
/// scripts that run in the editor against its own API. They are never
/// packed into exported games, and the game's script checks skip them.
pub const EDITOR_ONLY_DIRS: [&str; 2] = ["editor", "addons"];

/// Is `path` (a normalized project path) inside an editor-only folder
/// ([`EDITOR_ONLY_DIRS`])?
pub fn is_editor_only(path: &str) -> bool {
    path.split_once('/')
        .is_some_and(|(first, _)| EDITOR_ONLY_DIRS.contains(&first))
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
    // A missing or broken icon or splash image would only show on the players'
    // machines (a generic icon, no splash).
    let icon = match GameIcon::load(&source, &manifest.player.icon) {
        Ok(icon) => Some(icon),
        Err(e) => {
            problems.push(format!("{e} (File → Project Settings → Icon)"));
            None
        }
    };
    if let Err(e) = crate::splash::Splash::load(&source, &manifest.player.splash) {
        problems.push(format!(
            "the splash image cannot be shown: {e} (File → Project Settings → Splash)"
        ));
    }
    // A malformed action map would stop the shipped game at startup.
    if let Err(e) =
        crate::simulation::load_input_actions(&source, &manifest.simulation.input_actions)
    {
        problems.push(e);
    }
    // A broken data asset would stop the script that loads it.
    problems.extend(data_asset_problems(&source));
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
    // A Steam game ships the Steam variant of the player and Valve's
    // library (see `crate::export_steam`).
    let steam = crate::export_steam::plan(&manifest.steam, &options.player_binary, target)
        .map_err(|e| io_err(&options.player_binary, e))?;
    let player_binary = steam.player.clone();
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
    let (baked_models, bake_notes) = bake_model_geometry(&source, &mut pak);
    let (baked_textures, texture_notes) = bake_textures(&source, &mut pak);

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
    let same_file = match (player_binary.canonicalize(), executable.canonicalize()) {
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
    let icon = icon.unwrap_or(GameIcon::Ember);
    if target == ExportTarget::Windows {
        // The copy carries the game's icon and version details.
        let player = std::fs::read(&player_binary).map_err(|e| io_err(&player_binary, e))?;
        let info = crate::pe_resources::VersionInfo {
            product_name: manifest.name.clone(),
            version: manifest.version.clone(),
            company: manifest.player.company.clone(),
            copyright: manifest.player.copyright.clone(),
            file_name: format!("{stem}.exe"),
        };
        let branded = crate::pe_resources::brand_executable(&player, &icon.windows_images(), &info)
            .map_err(|e| io_err(&player_binary, e))?;
        ember_core::fsutil::atomic_write(&executable, &branded)
            .map_err(|e| io_err(&executable, e))?;
    } else {
        std::fs::copy(&player_binary, &executable).map_err(|e| io_err(&executable, e))?;
        make_executable(&executable)?;
    }
    if target == ExportTarget::Linux {
        // The icon and a menu entry that starts the game next to it.
        let png = exe_dir.join(format!("{stem}.png"));
        ember_core::fsutil::atomic_write(&png, &icon.png(LINUX_ICON_SIZE))
            .map_err(|e| io_err(&png, e))?;
        let desktop = exe_dir.join(format!("{stem}.desktop"));
        let entry = crate::game_icon::desktop_entry(&manifest.name, &stem, "");
        ember_core::fsutil::atomic_write(&desktop, entry.as_bytes())
            .map_err(|e| io_err(&desktop, e))?;
        make_executable(&desktop)?;
    }
    // Before signing: Valve's library is part of the signed app.
    crate::export_steam::install(&steam, &exe_dir, target).map_err(|e| io_err(&exe_dir, e))?;
    // Before signing: the library is part of the signed app.
    let library = crate::export_scripts::library_path(&exe_dir, &stem, target);
    let (native_scripts, script_note) = if options.native_scripts {
        match crate::export_scripts::build(&source, &player_binary, &library) {
            Ok(n) => (n, None),
            Err(e) => (None, Some(native_scripts_note(target, &e.to_string()))),
        }
    } else {
        if library.exists() {
            std::fs::remove_file(&library).map_err(|e| io_err(&library, e))?;
        }
        (None, None)
    };
    let mut signed = false;
    if target == ExportTarget::MacOs {
        let icns_name = format!("{stem}.icns");
        let icns = data_dir.join(&icns_name);
        ember_core::fsutil::atomic_write(&icns, &crate::game_icon::icns_bytes(&icon))
            .map_err(|e| io_err(&icns, e))?;
        let plist = package.join("Contents").join("Info.plist");
        let text = branded_info_plist(
            &manifest.name,
            &stem,
            &manifest.version,
            &manifest.identifier,
            &manifest.player.copyright,
            Some(&icns_name),
        );
        ember_core::fsutil::atomic_write(&plist, text.as_bytes()).map_err(|e| io_err(&plist, e))?;
        signed = sign_app(&package);
    }
    let bundle_bytes = std::fs::metadata(&bundle)
        .map_err(|e| io_err(&bundle, e))?
        .len();
    let relative = |p: &Path| {
        p.strip_prefix(&options.out_dir)
            .unwrap_or(p)
            .display()
            .to_string()
    };
    let executable_bytes = std::fs::metadata(&executable)
        .map_err(|e| io_err(&executable, e))?
        .len();
    let escape = crate::pause_menu::escape_choice(
        &source,
        &manifest.simulation.input_actions,
        manifest.player.escape_menu,
    )
    .note;
    let mut notes = player_details(&player_binary).warnings;
    if let Some(size) = icon.source_size()
        && size < RECOMMENDED_ICON_SIZE
    {
        notes.push(format!(
            "The icon {} is only {size}×{size} pixels, so it looks blurry in large views (Explorer, the Dock, store pages). Use a square PNG of {RECOMMENDED_ICON_SIZE}×{RECOMMENDED_ICON_SIZE} or larger.",
            manifest.player.icon
        ));
    }
    notes.extend(steam.notes);
    notes.extend(bake_notes);
    notes.extend(texture_notes);
    notes.extend(script_note);
    notes.extend(shipping_notes(
        target,
        signed,
        cfg!(unix),
        &relative(&package),
        &relative(&executable),
    ));
    Ok(ExportReport {
        target,
        package,
        executable,
        bundle,
        asset_count: count,
        baked_models,
        baked_textures,
        bundle_bytes,
        executable_bytes,
        signed,
        notes,
        identifier_assigned,
        escape,
        native_scripts,
        icon: manifest.player.icon.trim().to_string(),
    })
}

/// Bakes the processed geometry of every packed model whose import settings process it
/// into the bundle ([`crate::asset_import::baked_geometry_path`]): a packed bundle has no
/// geometry cache, so without it the game would normalise, optimise and simplify those
/// models on every start. Models are baked on the import pool, in parallel; the project's
/// geometry cache is reused where it is current. A model that cannot be baked is reported
/// and ships unbaked (it processes on load, as before). Returns the number baked and the
/// notes.
fn bake_model_geometry(source: &FsAssetSource, pak: &mut PakWriter) -> (usize, Vec<String>) {
    use rayon::prelude::*;
    let models: Vec<String> = source
        .list()
        .into_iter()
        .filter(|p| is_packable(p) && ember_core::import_settings::is_model_path(p))
        .collect();
    let baked: Vec<(String, Result<Option<Vec<u8>>, String>)> =
        crate::asset_import::on_import_pool(|| {
            models
                .into_par_iter()
                .map(|path| {
                    let entry = crate::asset_import::bake_geometry(source, &path);
                    (path, entry)
                })
                .collect()
        });
    let mut count = 0;
    let mut notes = Vec::new();
    for (path, entry) in baked {
        match entry {
            Ok(Some(entry)) => {
                match pak.add(&crate::asset_import::baked_geometry_path(&path), entry) {
                    Ok(()) => count += 1,
                    Err(e) => notes.push(format!("{path}: geometry not baked ({e})")),
                }
            }
            Ok(None) => {}
            Err(e) => notes.push(format!(
                "{e} (the model's geometry is processed when the game loads it)"
            )),
        }
    }
    (count, notes)
}

/// Bakes the block-compressed version of every texture the game samples compressed
/// ([`crate::texture_cache`]): a bundle has no cache directory, so without it the game
/// would load those textures uncompressed. Images are baked for each use found in the
/// project's scenes, prefabs and material assets (colour, data, normal map; the use decides
/// the format), images nothing references for the use their name suggests
/// ([`TextureUse::from_name`]), and models for their embedded images. Runs on the import
/// pool, in parallel, reusing current cache entries. Returns the number of entries baked
/// and notes for images that could not be.
fn bake_textures(source: &FsAssetSource, pak: &mut PakWriter) -> (usize, Vec<String>) {
    use rayon::prelude::*;
    let files: Vec<String> = source
        .list()
        .into_iter()
        .filter(|p| is_packable(p))
        .collect();
    let uses = texture_uses(source, &files);
    let models: Vec<&String> = files
        .iter()
        .filter(|p| ember_core::import_settings::is_model_path(p))
        .collect();
    let (images, models) = crate::asset_import::on_import_pool(|| {
        let images: Vec<_> = uses
            .par_iter()
            .map(|(path, usage)| {
                crate::texture_cache::bake_texture(source, path, *usage)
                    .map(|e| e.into_iter().collect::<Vec<_>>())
            })
            .collect();
        let models: Vec<_> = models
            .par_iter()
            .map(|path| crate::texture_cache::bake_model_textures(source, path))
            .collect();
        (images, models)
    });
    let mut seen = std::collections::BTreeSet::new();
    let mut notes = Vec::new();
    for result in images.into_iter().chain(models) {
        match result {
            Ok(entries) => {
                for (path, entry) in entries {
                    if !seen.insert(path.clone()) {
                        continue;
                    }
                    if let Err(e) = pak.add(&path, entry) {
                        notes.push(format!("{path}: texture not baked ({e})"));
                        seen.remove(&path);
                    }
                }
            }
            Err(e) => notes.push(format!(
                "{e} (the texture is loaded uncompressed by the game)"
            )),
        }
    }
    (seen.len(), notes)
}

/// Every image of `files` with the ways the project samples it (see [`bake_textures`]).
fn texture_uses(
    source: &FsAssetSource,
    files: &[String],
) -> std::collections::BTreeSet<(String, TextureUse)> {
    use crate::scene_manager::{material_asset_textures, scene_assets};
    let shared: std::sync::Arc<dyn AssetSource> = std::sync::Arc::new(source.clone());
    let mut uses = std::collections::BTreeSet::new();
    let mut materials: std::collections::BTreeSet<String> = files
        .iter()
        .filter(|p| p.ends_with(ember_core::lookdev::MATERIAL_EXTENSION))
        .cloned()
        .collect();
    for path in files {
        let world = if path.ends_with(".scene.ron") {
            match crate::scene_manager::prepare_scene(&shared, path, None, &|_| {}) {
                Ok(prepared) => prepared.world,
                Err(_) => continue,
            }
        } else if path.ends_with(".prefab.ron") {
            let Ok(text) = source.read_string(path) else {
                continue;
            };
            let Ok(prefab) = ember_core::scene::Prefab::from_ron(&text) else {
                continue;
            };
            let mut world = ember_core::World::new();
            if prefab.instantiate(&mut world, None, None).is_err() {
                continue;
            }
            world
        } else {
            continue;
        };
        let used = scene_assets(&world);
        uses.extend(used.textures);
        uses.extend(crate::scene_manager::shader_texture_assets(
            shared.as_ref(),
            &world,
        ));
        materials.extend(used.materials);
    }
    uses.extend(material_asset_textures(source, &materials));
    let referenced: std::collections::BTreeSet<String> =
        uses.iter().map(|(p, _)| p.clone()).collect();
    for path in files {
        if ember_core::import_settings::is_texture_path(path) && !referenced.contains(path) {
            uses.insert((path.clone(), TextureUse::from_name(path)));
        }
    }
    // Only images of the project (a reference to a missing file has nothing to bake).
    let present: std::collections::BTreeSet<&String> = files.iter().collect();
    uses.retain(|(p, _)| present.contains(p));
    uses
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
    use ember_renderer::texture_options::BlockCompression;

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
        assert!(!is_packable("editor/ring_tool.spk"));
        assert!(!is_packable("addons/door_tools/door_tools.spk"));
        assert!(is_packable("scripts/editor/x.spk"));
        assert!(is_editor_only("addons/a/b.spk") && !is_editor_only("editor.spk"));
        assert!(is_packable("ember.project.ron"));
        // Baked lighting ships with the game: probes, their surface captures, lightmaps.
        assert!(is_packable("scenes/level.7.irradiance"));
        assert!(is_packable("scenes/level.7.surfaces"));
        assert!(is_packable("scenes/level.lightmap"));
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
            native_scripts: false,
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

    /// A game with a Steam App ID ships the Steam player next to the plain
    /// one and Valve's library inside the app (macOS: `Contents/MacOS`).
    #[test]
    fn steam_games_ship_the_steam_player_and_library() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "Steam Game").unwrap();
        let mut m = ProjectManifest::load(&proj).unwrap();
        m.steam.app_id = 480;
        m.save(&proj).unwrap();
        let players = tmp.path().join("players/macos");
        let plain = players.join("ember-player");
        std::fs::create_dir_all(players.join("steam")).unwrap();
        let mut steam = fake_binary(BinaryFormat::MachO);
        steam.extend_from_slice(
            format!(
                "{}version=1;profile=dist;target=aarch64-apple-darwin;opt=3;debuginfo=false;assertions=false;source=0011223344556677;steam=true}}",
                crate::build_info::MARKER_PREFIX
            )
            .as_bytes(),
        );
        std::fs::write(&plain, fake_binary(BinaryFormat::MachO)).unwrap();
        std::fs::write(players.join("steam/ember-player"), &steam).unwrap();
        std::fs::write(players.join("steam/libsteam_api.dylib"), b"dylib").unwrap();
        let out = tmp.path().join("out");
        let mut opts = options(proj, out.clone(), plain);
        opts.target = ExportTarget::MacOs;
        let report = export_game(&opts, |_| Vec::new()).unwrap();
        let macos = out.join("steam-game.app/Contents/MacOS");
        assert_eq!(std::fs::read(macos.join("steam-game")).unwrap(), steam);
        assert_eq!(
            std::fs::read(macos.join("libsteam_api.dylib")).unwrap(),
            b"dylib"
        );
        assert!(
            report.notes.iter().any(|n| n.contains("App ID 480")),
            "{:?}",
            report.notes
        );
    }

    /// Models whose import settings process their geometry ship it processed: the bundle
    /// holds the result, the game reads it instead of processing (nothing is reported to
    /// the progress), and it equals what the editor produces.
    #[test]
    fn exports_bake_processed_geometry() {
        use crate::asset_import::{
            ModelDetail, baked_geometry_path, parse_model, parse_model_with_progress,
        };
        use ember_core::import_settings::{ModelImportSettings, settings_text};
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "Rocks").unwrap();
        std::fs::create_dir_all(proj.join("models")).unwrap();
        let glb = ember_renderer::samples::crate_glb().unwrap();
        std::fs::write(proj.join("models/crate.glb"), &glb).unwrap();
        std::fs::write(proj.join("models/plain.glb"), &glb).unwrap();
        let settings = ModelImportSettings {
            lod_count: 2,
            optimize: true,
            ..ModelImportSettings::default()
        };
        std::fs::write(
            proj.join("models/crate.glb.import.ron"),
            settings_text("test", &settings).unwrap(),
        )
        .unwrap();
        // A model that cannot be parsed is reported and ships as it is.
        std::fs::write(proj.join("models/broken.glb"), b"not a model").unwrap();
        std::fs::write(
            proj.join("models/broken.glb.import.ron"),
            settings_text("test", &settings).unwrap(),
        )
        .unwrap();
        let report = export_game(
            &options(
                proj.clone(),
                tmp.path().join("out"),
                fake_player(tmp.path()),
            ),
            |_| Vec::new(),
        )
        .unwrap();
        assert_eq!(report.baked_models, 1);
        assert!(
            report.notes.iter().any(|n| n.contains("models/broken.glb")),
            "{:?}",
            report.notes
        );
        let pak = PakAssetSource::open(&report.bundle).unwrap();
        let baked = baked_geometry_path("models/crate.glb");
        assert!(pak.exists(&baked));
        assert!(!pak.exists(&baked_geometry_path("models/plain.glb")));
        let progress = ember_renderer::mesh_process::ProcessProgress::default();
        let shipped =
            parse_model_with_progress(&pak, "models/crate.glb", ModelDetail::Full, Some(&progress))
                .unwrap();
        assert_eq!(progress.fraction(), 0.0, "processed again instead of read");
        let editor = parse_model(
            &FsAssetSource::new(&proj),
            "models/crate.glb",
            ModelDetail::Full,
        )
        .unwrap();
        assert_eq!(shipped.scene.meshes, editor.scene.meshes);
        assert_eq!(shipped.scene.nodes, editor.scene.nodes);

        // A damaged entry is refused and the model is processed instead.
        let mut writer = PakWriter::new();
        for path in pak.list() {
            let mut data = pak.read(&path).unwrap();
            if path == baked {
                let mid = data.len() / 2;
                data.truncate(mid);
            }
            writer.add(&path, data).unwrap();
        }
        let damaged = PakAssetSource::from_bytes(writer.to_bytes()).unwrap();
        let progress = ember_renderer::mesh_process::ProcessProgress::default();
        let reprocessed = parse_model_with_progress(
            &damaged,
            "models/crate.glb",
            ModelDetail::Full,
            Some(&progress),
        )
        .unwrap();
        assert!(progress.fraction() > 0.0);
        assert_eq!(reprocessed.scene.meshes, editor.scene.meshes);
    }

    /// Exports bake the compressed textures the game samples: images for each use the
    /// project gives them (the use picks BC7 or BC5), images nothing references for the use
    /// their name suggests, and models' embedded images. The game reads them without a
    /// cache; a bundle without an entry loads the image uncompressed.
    #[test]
    fn exports_bake_compressed_textures() {
        use crate::asset_import::{ModelDetail, parse_model, texture_options};
        use crate::texture_cache::{TexturePixels, load_texture};
        use ember_core::import_settings::{TextureImportSettings, settings_text};
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "Textures").unwrap();
        let png = |w: u32, h: u32| {
            let img = image::RgbaImage::from_fn(w, h, |x, y| {
                image::Rgba([(x * 7) as u8, (y * 5) as u8, 200, 255])
            });
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let write = |path: &str, bytes: &[u8]| {
            let full = proj.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, bytes).unwrap();
        };
        write("textures/wall.png", &png(64, 32));
        write("textures/bump.png", &png(32, 32));
        write("textures/rock_normal.png", &png(16, 16));
        write("textures/ui.png", &png(16, 16));
        let exact = TextureImportSettings {
            mipmaps: false,
            ..TextureImportSettings::default()
        };
        write(
            "textures/ui.png.import.ron",
            settings_text("test", &exact).unwrap().as_bytes(),
        );
        write(
            "materials/bumpy.material.ron",
            br#"(base_color_texture: "textures/wall.png", normal_texture: "textures/bump.png")"#,
        );
        write(
            "models/crate.glb",
            &ember_renderer::samples::crate_glb().unwrap(),
        );
        let report = export_game(
            &options(
                proj.clone(),
                tmp.path().join("out"),
                fake_player(tmp.path()),
            ),
            |_| Vec::new(),
        )
        .unwrap();
        // wall (colour), bump and rock_normal (BC5), the crate's four images.
        assert!(report.baked_textures >= 7, "{report:?}");
        let pak = PakAssetSource::open(&report.bundle).unwrap();
        assert!(pak.cache_dir().is_none());
        let fs = FsAssetSource::new(&proj);
        let load = |assets: &dyn AssetSource, path: &str, usage| {
            let (options, _) = texture_options(assets, path, usage);
            load_texture(assets, path, &options).unwrap()
        };
        for (path, usage, format) in [
            (
                "textures/wall.png",
                TextureUse::Color,
                BlockCompression::Bc7,
            ),
            (
                "textures/bump.png",
                TextureUse::Normal,
                BlockCompression::Bc5,
            ),
            (
                "textures/rock_normal.png",
                TextureUse::Normal,
                BlockCompression::Bc5,
            ),
        ] {
            let TexturePixels::Compressed(shipped) = load(&pak, path, usage) else {
                panic!("{path} was not baked");
            };
            assert_eq!(shipped.format, format, "{path}");
            let TexturePixels::Compressed(editor) = load(&fs, path, usage) else {
                panic!("{path} not compressed in the editor");
            };
            assert_eq!(shipped, editor, "{path}");
        }
        // Without mipmaps nothing is compressed, so there is nothing to bake.
        assert!(matches!(
            load(&pak, "textures/ui.png", TextureUse::Color),
            TexturePixels::Rgba(_)
        ));
        let model = parse_model(&pak, "models/crate.glb", ModelDetail::Full).unwrap();
        assert!(model.scene.textures.iter().all(|t| t.compressed.is_some()));

        // A bundle without the entries loads images uncompressed instead of compressing them
        // at every start.
        let mut writer = PakWriter::new();
        for path in pak.list() {
            if !path.starts_with(crate::texture_cache::BAKED_TEXTURE_DIR) {
                writer.add(&path, pak.read(&path).unwrap()).unwrap();
            }
        }
        let bare = PakAssetSource::from_bytes(writer.to_bytes()).unwrap();
        assert!(matches!(
            load(&bare, "textures/wall.png", TextureUse::Color),
            TexturePixels::Rgba(_)
        ));
        let model = parse_model(&bare, "models/crate.glb", ModelDetail::Full).unwrap();
        assert!(model.scene.textures.iter().all(|t| t.compressed.is_none()));
    }

    #[test]
    fn exporting_a_debug_player_warns_in_the_report() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "Space Game").unwrap();
        // Cargo's debug folder, recognised by its lock file.
        let debug = tmp.path().join("target/debug");
        std::fs::create_dir_all(&debug).unwrap();
        std::fs::write(debug.join(".cargo-lock"), b"").unwrap();
        let player = fake_player(&debug);
        let report = export_game(
            &options(proj.clone(), tmp.path().join("out"), player),
            |_| Vec::new(),
        )
        .unwrap();
        assert_eq!(report.executable_bytes, 128);
        assert!(report.notes[0].contains("debug"), "{:?}", report.notes);
        // A release-looking player elsewhere: no warning (a Windows host still notes the
        // executable permission it cannot record).
        let report = export_game(
            &options(proj, tmp.path().join("out2"), fake_player(tmp.path())),
            |_| Vec::new(),
        )
        .unwrap();
        assert!(
            !report.notes.iter().any(|n| n.contains("debug")),
            "{:?}",
            report.notes
        );
    }

    #[test]
    fn the_report_says_what_escape_does() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "Space Game").unwrap();
        let export = |out: &str| {
            export_game(
                &options(proj.clone(), tmp.path().join(out), fake_player(tmp.path())),
                |_| Vec::new(),
            )
            .unwrap()
            .escape
        };
        let starter = export("a");
        assert!(starter.contains("built-in pause menu"), "{starter}");
        std::fs::create_dir_all(proj.join("scripts")).unwrap();
        std::fs::write(
            proj.join("scripts/pause.spk"),
            "fn on_update(dt: float) {\n    if input.key_pressed(\"escape\") { }\n}\n",
        )
        .unwrap();
        let game = export("b");
        assert!(
            game.contains("left to the game because scripts/pause.spk line 2"),
            "{game}"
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
                    target: ExportTarget::Linux,
                    native_scripts: false,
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
    fn export_fails_on_broken_data_assets_and_ships_good_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        create_project(&proj, "G").unwrap();
        std::fs::create_dir_all(proj.join("items")).unwrap();
        std::fs::write(
            proj.join("items/sword.data.ron"),
            "(script: \"scripts/items.spk\", schema: \"Item\", values: {\"damage\": 3})",
        )
        .unwrap();
        assert!(is_packable("items/sword.data.ron"));
        std::fs::write(proj.join("items/bad.data.ron"), "(script: ").unwrap();
        let err = export_game(
            &options(
                proj.clone(),
                tmp.path().join("out"),
                fake_player(tmp.path()),
            ),
            |_| Vec::new(),
        )
        .unwrap_err();
        match err {
            ExportError::Validation(v) => {
                assert_eq!(v.len(), 1, "{v:?}");
                assert!(
                    v[0].starts_with("items/bad.data.ron: not a data asset"),
                    "{v:?}"
                );
            }
            other => panic!("{other:?}"),
        }
        std::fs::remove_file(proj.join("items/bad.data.ron")).unwrap();
        let report = export_game(
            &options(proj, tmp.path().join("out"), fake_player(tmp.path())),
            |_| Vec::new(),
        )
        .unwrap();
        let pak = PakAssetSource::open(&report.bundle).unwrap();
        assert!(
            pak.read_string("items/sword.data.ron")
                .unwrap()
                .contains("damage")
        );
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
    fn exports_carry_the_games_icon_and_publisher() {
        use crate::pe_resources::{
            RT_GROUP_ICON, RT_ICON, RT_VERSION, ResName, read_resources, read_version_strings,
        };
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let mut m = create_project(&proj, "Slime Quest").unwrap();
        m.version = "1.4.2".into();
        // A small red icon: exported, with a note that it is small.
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(64, 64, image::Rgba([200, 30, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(proj.join("assets/icon.png"), &png).unwrap();
        m.player.icon = "assets/icon.png".into();
        m.player.company = "Slime Studio".into();
        m.player.copyright = "© 2026 Slime Studio".into();
        m.save(&proj).unwrap();

        // Windows: the executable's resources hold every icon size and the
        // version details Explorer shows.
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
        assert_eq!(report.icon, "assets/icon.png");
        assert!(
            report.notes.iter().any(|n| n.contains("64×64")),
            "{:?}",
            report.notes
        );
        let exe = std::fs::read(&report.executable).unwrap();
        assert_eq!(
            binary_format_of(&report.executable).unwrap(),
            Some(BinaryFormat::Pe)
        );
        let res = read_resources(&exe).unwrap();
        let icons = res
            .iter()
            .filter(|r| r.kind == ResName::Id(RT_ICON))
            .count();
        assert_eq!(icons, crate::game_icon::WINDOWS_ICON_SIZES.len());
        assert!(res.iter().any(|r| r.kind == ResName::Id(RT_GROUP_ICON)));
        let version = res
            .iter()
            .find(|r| r.kind == ResName::Id(RT_VERSION))
            .unwrap();
        let (strings, numbers) = read_version_strings(&version.data).unwrap();
        assert_eq!(numbers, [1, 4, 2, 0]);
        assert_eq!(strings["ProductName"], "Slime Quest");
        assert_eq!(strings["CompanyName"], "Slime Studio");
        assert_eq!(strings["LegalCopyright"], "© 2026 Slime Studio");
        assert_eq!(strings["OriginalFilename"], "slime-quest.exe");
        assert_eq!(strings["ProductVersion"], "1.4.2");

        // Linux: a PNG and a menu entry beside the game.
        let out = tmp.path().join("linux");
        let report = export_game(
            &options(proj.clone(), out.clone(), fake_player(tmp.path())),
            |_| Vec::new(),
        )
        .unwrap();
        let dir = report.executable.parent().unwrap();
        let icon = image::load_from_memory(&std::fs::read(dir.join("slime-quest.png")).unwrap())
            .unwrap()
            .to_rgba8();
        assert_eq!(icon.dimensions(), (256, 256));
        assert_eq!(icon.get_pixel(128, 128).0, [200, 30, 30, 255]);
        let entry = std::fs::read_to_string(dir.join("slime-quest.desktop")).unwrap();
        assert!(entry.contains("Name=Slime Quest"), "{entry}");
        assert!(entry.contains("slime-quest"), "{entry}");

        // macOS: an .icns in Resources, named by the Info.plist with the
        // copyright.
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
        let app = &report.package;
        let icns = std::fs::read(app.join("Contents/Resources/slime-quest.icns")).unwrap();
        assert_eq!(&icns[..4], b"icns");
        let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        assert!(
            plist.contains("<string>slime-quest.icns</string>"),
            "{plist}"
        );
        assert!(plist.contains("© 2026 Slime Studio"), "{plist}");

        // A missing icon stops the export with directions.
        m.player.icon = "assets/nope.png".into();
        m.save(&proj).unwrap();
        let err = export_game(
            &options(proj, tmp.path().join("bad"), fake_player(tmp.path())),
            |_| Vec::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Project Settings"), "{err}");
    }

    #[test]
    fn exports_for_windows_and_macos() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let mut m = create_project(&proj, "Space Game").unwrap();
        m.version = "1.2.0".into();
        m.identifier = "com.example.space".into();
        m.save(&proj).unwrap();

        let out = tmp.path().join("win");
        let report = export_game(
            &ExportOptions {
                target: ExportTarget::Windows,
                native_scripts: false,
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
                native_scripts: false,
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
        assert!(
            plist.contains("<string>com.example.space</string>"),
            "{plist}"
        );
        if !cfg!(target_os = "macos") {
            assert!(!report.signed, "only a Mac signs");
        }
        assert!(
            report.notes.iter().any(|n| n.contains("space-game.app")),
            "{:?}",
            report.notes
        );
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
    fn native_script_notes_say_the_game_still_works_and_what_to_do() {
        let mac = native_scripts_note(ExportTarget::MacOs, "no C compiler");
        assert!(
            mac.contains("the game works") && mac.contains("no C compiler"),
            "{mac}"
        );
        if ExportTarget::host() != Some(ExportTarget::MacOs) {
            assert!(mac.contains("compiled on a Mac"), "{mac}");
        }
        let win = native_scripts_note(ExportTarget::Windows, "x");
        assert!(win.contains("Install a C compiler for Windows"), "{win}");
    }

    #[test]
    fn shipping_notes_explain_signing_and_permissions() {
        let unsigned = shipping_notes(
            ExportTarget::MacOs,
            false,
            true,
            "g.app",
            "g.app/Contents/MacOS/g",
        );
        assert_eq!(unsigned.len(), 1);
        assert!(unsigned[0].contains("codesign --force --deep -s - g.app"));
        assert!(unsigned[0].contains("xattr -dr com.apple.quarantine g.app"));
        assert!(unsigned[0].contains("Open Anyway"));
        let signed = shipping_notes(ExportTarget::MacOs, true, true, "g.app", "x");
        assert!(signed[0].contains("signed ad hoc"), "{signed:?}");
        assert!(!signed[0].contains("xattr"));
        // Exported from Windows: the executable bit is lost.
        let from_windows = shipping_notes(ExportTarget::Linux, false, false, "out", "game");
        assert_eq!(from_windows.len(), 1);
        assert!(from_windows[0].contains("chmod +x game"));
        let mac_from_windows = shipping_notes(
            ExportTarget::MacOs,
            false,
            false,
            "g.app",
            "g.app/Contents/MacOS/g",
        );
        assert_eq!(mac_from_windows.len(), 2);
        assert!(mac_from_windows[1].contains("chmod +x g.app/Contents/MacOS/g"));
        assert!(shipping_notes(ExportTarget::Windows, false, false, "out", "g.exe").is_empty());
        assert!(shipping_notes(ExportTarget::Linux, false, true, "out", "g").is_empty());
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
                native_scripts: false,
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
        assert!(err.to_string().contains(NOT_A_PLAYER));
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

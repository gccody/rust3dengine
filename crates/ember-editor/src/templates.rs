//! Project templates: what a new project starts with.
//!
//! A newcomer's first minutes decide whether they keep going, so the default
//! template is a small finished game rather than a test scene: the starter
//! level of `projects/starter` (a lit island, a player you move with WASD,
//! a follow camera, coins to collect, a HUD, win / fall-off messages and a
//! restart key). Its files are embedded here verbatim, so the project in the
//! repository — which tests play headless and anyone can open — is exactly
//! what "New Project" creates; nothing is generated in code that could drift
//! from it.
//!
//! **Every way a user creates a project starts from the starter game**
//! unless they pick the empty template: the launcher's New Project dialog,
//! `ember-editor new <dir>` and `ember-editor --project <dir> --new`
//! (`--template empty` for a blank scene). They all go through
//! [`create_from_template`], [`create_project_in`] or [`ensure_project`],
//! and the command line parses `--template` with [`parse_template`], so
//! the default lives in one place: `ProjectTemplate::default()`.
//! `EditorCore::open(dir, true)` is the programmatic API (tests and
//! embedders that build a scene themselves) and creates the bare project
//! skeleton.

use std::path::{Path, PathBuf};

use ember_runtime::core::fsutil::atomic_write;
use ember_runtime::core::project::{PROJECT_FILE, ProjectError, create_project};

/// Errors creating a project from a template.
#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    /// The project name is empty or too long.
    #[error("{0}")]
    InvalidName(String),
    /// The target folder already has files in it.
    #[error("{} already exists and is not empty", .0.display())]
    NotEmpty(PathBuf),
    /// Unknown template name (command line).
    #[error("unknown template `{0}` (expected one of: {names})", names = ProjectTemplate::names().join(", "))]
    Unknown(String),
    /// The project skeleton could not be created.
    #[error(transparent)]
    Project(#[from] ProjectError),
    /// A template file could not be written.
    #[error("{}: {source}", path.display())]
    Io {
        /// File or folder involved.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
}

/// The templates offered for new projects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectTemplate {
    /// A camera, a sun, a floor and a cube.
    Empty,
    /// The starter level: a small finished game to learn from.
    #[default]
    Starter,
}

/// Longest accepted project name (bytes).
pub const MAX_PROJECT_NAME: usize = 120;

/// Files of the starter template: (project path, contents).
const STARTER_FILES: &[(&str, &str)] = &[
    (
        "scenes/main.scene.ron",
        include_str!("../../../projects/starter/scenes/main.scene.ron"),
    ),
    (
        "scripts/player.spk",
        include_str!("../../../projects/starter/scripts/player.spk"),
    ),
    (
        "scripts/follow_camera.spk",
        include_str!("../../../projects/starter/scripts/follow_camera.spk"),
    ),
    (
        "scripts/coin.spk",
        include_str!("../../../projects/starter/scripts/coin.spk"),
    ),
    (
        "scripts/game.spk",
        include_str!("../../../projects/starter/scripts/game.spk"),
    ),
];

impl ProjectTemplate {
    /// Every template, in the order the launcher lists them.
    pub const ALL: [ProjectTemplate; 2] = [ProjectTemplate::Starter, ProjectTemplate::Empty];

    /// Name used on the command line (`--template starter`).
    pub fn name(self) -> &'static str {
        match self {
            ProjectTemplate::Empty => "empty",
            ProjectTemplate::Starter => "starter",
        }
    }

    /// Title shown in the launcher.
    pub fn label(self) -> &'static str {
        match self {
            ProjectTemplate::Empty => "Empty 3D",
            ProjectTemplate::Starter => "Starter game",
        }
    }

    /// One-line description shown in the launcher.
    pub fn description(self) -> &'static str {
        match self {
            ProjectTemplate::Empty => "A camera, a sun, a floor and a cube. Start from scratch.",
            ProjectTemplate::Starter => {
                "A small finished game: run around an island with WASD, jump with Space, collect every coin — and don't fall off. Press Play to try it, then change anything."
            }
        }
    }

    /// Parses [`ProjectTemplate::name`] or the label (case-insensitive).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|t| t.name().eq_ignore_ascii_case(name) || t.label().eq_ignore_ascii_case(name))
    }

    /// Every command-line name.
    pub fn names() -> Vec<&'static str> {
        Self::ALL.iter().map(|t| t.name()).collect()
    }

    /// The files this template adds to (or replaces in) a fresh project.
    pub fn files(self) -> &'static [(&'static str, &'static str)] {
        match self {
            ProjectTemplate::Empty => &[],
            ProjectTemplate::Starter => STARTER_FILES,
        }
    }
}

/// Folder name for a project called `name` (`"My Game!"` → `"my_game"`).
pub fn folder_name(name: &str) -> String {
    // The same rule names script files after entities.
    crate::gui::commands::file_stem(name)
}

fn validate_name(name: &str) -> Result<&str, TemplateError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(TemplateError::InvalidName("enter a project name".into()));
    }
    if name.len() > MAX_PROJECT_NAME {
        return Err(TemplateError::InvalidName(
            "the project name is too long".into(),
        ));
    }
    Ok(name)
}

fn is_empty_dir(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false)
}

/// Writes the template's files into the project in `dir` (created with
/// [`create_project`]), replacing the default scene.
pub fn apply_template(dir: &Path, template: ProjectTemplate) -> Result<(), TemplateError> {
    for (rel, contents) in template.files() {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| TemplateError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        atomic_write(&path, contents.as_bytes())
            .map_err(|source| TemplateError::Io { path, source })?;
    }
    Ok(())
}

/// Creates a project called `name` in `dir` (which must not exist or be
/// empty) from a template.
pub fn create_project_in(
    dir: &Path,
    name: &str,
    template: ProjectTemplate,
) -> Result<(), TemplateError> {
    let name = validate_name(name)?;
    if dir.exists() && !is_empty_dir(dir) {
        return Err(TemplateError::NotEmpty(dir.to_path_buf()));
    }
    std::fs::create_dir_all(dir).map_err(|source| TemplateError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    create_project(dir, name)?;
    apply_template(dir, template)
}

/// Parses a `--template` value; none means the default template
/// ([`ProjectTemplate::Starter`]).
pub fn parse_template(name: Option<&str>) -> Result<ProjectTemplate, TemplateError> {
    match name {
        Some(n) => ProjectTemplate::from_name(n).ok_or_else(|| TemplateError::Unknown(n.into())),
        None => Ok(ProjectTemplate::default()),
    }
}

/// Creates a project called `name` in `dir` from a template unless `dir`
/// already has one (`--new`); returns whether it created one. Unlike
/// [`create_project_in`], the folder may already hold other files (a
/// fresh git checkout, a README).
pub fn ensure_project(
    dir: &Path,
    name: &str,
    template: ProjectTemplate,
) -> Result<bool, TemplateError> {
    if dir.join(PROJECT_FILE).is_file() {
        return Ok(false);
    }
    let name = validate_name(name)?;
    std::fs::create_dir_all(dir).map_err(|source| TemplateError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    create_project(dir, name)?;
    apply_template(dir, template)?;
    Ok(true)
}

/// Creates a project called `name` in a new folder under `location` (named
/// with [`folder_name`]) from a template. Returns the project folder.
pub fn create_from_template(
    location: &Path,
    name: &str,
    template: ProjectTemplate,
) -> Result<PathBuf, TemplateError> {
    let dir = location.join(folder_name(validate_name(name)?));
    create_project_in(&dir, name, template)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::EditorCore;
    use ember_runtime::core::project::ProjectManifest;

    #[test]
    fn names_round_trip() {
        for t in ProjectTemplate::ALL {
            assert_eq!(ProjectTemplate::from_name(t.name()), Some(t));
            assert_eq!(ProjectTemplate::from_name(t.label()), Some(t));
            assert!(!t.description().is_empty());
        }
        assert_eq!(
            ProjectTemplate::from_name("STARTER"),
            Some(ProjectTemplate::Starter)
        );
        assert_eq!(ProjectTemplate::from_name("nope"), None);
        assert_eq!(ProjectTemplate::default(), ProjectTemplate::Starter);
        assert_eq!(
            ProjectTemplate::ALL[0],
            ProjectTemplate::Starter,
            "listed first"
        );
        let e = TemplateError::Unknown("x".into()).to_string();
        assert!(e.contains("starter") && e.contains("empty"), "{e}");
    }

    #[test]
    fn command_line_projects_default_to_the_starter_game() {
        assert_eq!(parse_template(None).unwrap(), ProjectTemplate::Starter);
        assert_eq!(
            parse_template(Some("empty")).unwrap(),
            ProjectTemplate::Empty
        );
        assert!(matches!(
            parse_template(Some("tetris")),
            Err(TemplateError::Unknown(_))
        ));

        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("README.md"), "mine").unwrap();
        assert!(ensure_project(&game, "Game", parse_template(None).unwrap()).unwrap());
        assert!(game.join("scripts/coin.spk").is_file(), "starter files");
        assert_eq!(
            std::fs::read_to_string(game.join("README.md")).unwrap(),
            "mine"
        );
        // A second `--new` keeps the project as it is.
        std::fs::write(game.join("scripts/coin.spk"), "// edited").unwrap();
        assert!(!ensure_project(&game, "Game", ProjectTemplate::Starter).unwrap());
        assert_eq!(
            std::fs::read_to_string(game.join("scripts/coin.spk")).unwrap(),
            "// edited"
        );
        let blank = dir.path().join("blank");
        assert!(ensure_project(&blank, "Blank", ProjectTemplate::Empty).unwrap());
        assert!(!blank.join("scripts/coin.spk").exists());
        assert!(EditorCore::open(&blank, false).is_ok());
        assert!(matches!(
            ensure_project(&dir.path().join("x"), "  ", ProjectTemplate::Starter),
            Err(TemplateError::InvalidName(_))
        ));
    }

    #[test]
    fn folder_names() {
        assert_eq!(folder_name("My Game!"), "my_game");
        assert_eq!(folder_name("  Tetris 2 "), "tetris_2");
        assert_eq!(folder_name("***"), "untitled");
    }

    /// The embedded files are the repository's `projects/starter`, byte for
    /// byte, so the example project and "New Project" never drift apart.
    #[test]
    fn starter_files_match_the_example_project() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/starter");
        for (rel, contents) in ProjectTemplate::Starter.files() {
            let on_disk = std::fs::read_to_string(root.join(rel)).unwrap();
            assert_eq!(&on_disk, contents, "{rel}");
        }
        // Every script of the example ships.
        let scripts = std::fs::read_dir(root.join("scripts")).unwrap().count();
        let shipped = ProjectTemplate::Starter
            .files()
            .iter()
            .filter(|(p, _)| p.starts_with("scripts/"))
            .count();
        assert_eq!(scripts, shipped);
    }

    /// The starter's player and camera are the script templates a newcomer
    /// attaches in the tutorial, so what they learn is what they shipped.
    #[test]
    fn starter_player_and_camera_are_the_script_templates() {
        let file = |rel: &str| {
            ProjectTemplate::Starter
                .files()
                .iter()
                .find(|(p, _)| *p == rel)
                .map(|(_, c)| *c)
                .unwrap()
        };
        assert_eq!(
            file("scripts/player.spk"),
            crate::script_templates::source("Player controller")
        );
        assert_eq!(
            file("scripts/follow_camera.spk"),
            crate::script_templates::source("Follow camera")
        );
    }

    #[test]
    fn creates_projects_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let empty = create_from_template(dir.path(), "Empty One", ProjectTemplate::Empty).unwrap();
        assert_eq!(empty.file_name().unwrap(), "empty_one");
        assert_eq!(ProjectManifest::load(&empty).unwrap().name, "Empty One");
        assert!(!empty.join("scripts/game.spk").exists());

        let starter =
            create_from_template(dir.path(), "  My Game ", ProjectTemplate::Starter).unwrap();
        let m = ProjectManifest::load(&starter).unwrap();
        assert_eq!(m.name, "My Game", "the user's name, not the example's");
        assert_eq!(m.window.title, "My Game");
        for (rel, _) in ProjectTemplate::Starter.files() {
            assert!(starter.join(rel).is_file(), "{rel}");
        }
        let core = EditorCore::open(&starter, false).unwrap();
        assert!(
            core.check_all_scripts().is_empty(),
            "starter scripts compile"
        );

        // Refuses to overwrite and validates names.
        assert!(matches!(
            create_from_template(dir.path(), "My Game", ProjectTemplate::Empty),
            Err(TemplateError::NotEmpty(_))
        ));
        assert!(matches!(
            create_from_template(dir.path(), "   ", ProjectTemplate::Empty),
            Err(TemplateError::InvalidName(_))
        ));
        assert!(matches!(
            create_from_template(dir.path(), &"x".repeat(121), ProjectTemplate::Empty),
            Err(TemplateError::InvalidName(_))
        ));
        // An existing empty folder is fine.
        let pre = dir.path().join("pre");
        std::fs::create_dir(&pre).unwrap();
        create_project_in(&pre, "Pre", ProjectTemplate::Starter).unwrap();
    }
}
